package main

import (
	"slices"
	"strings"
	"testing"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// An org turns a tracker on: its runtimes whose owners signed in to it get the rule for the org's own host, and no
// one else's runtime does.
func TestOrgTrackersReachSignedInOwnersRuntimes(t *testing.T) {
	f := newClusterFixture(t, 200)
	orgs, people := newMemOrgAgents(), newMemPersonAgents()
	f.c.agents, f.c.people = orgs, people
	orgs.orgs["dp_abc"], orgs.orgs["dp_new"] = "org_1", "org_1"
	people.owners["dp_abc"], people.owners["dp_new"] = "usr_1", "usr_2"
	people.agents["usr_1"] = map[string]string{"jira": "amFuZTp0b2s=", "kiro": "k"}
	for _, c := range []struct {
		method, path, body string
		want               int
	}{
		{"PUT", "/_orgs/org_1/trackers/asana", `{"host":"x.asana.com"}`, 404},
		{"PUT", "/_orgs/org_1/trackers/jira", `{"host":"evil.example.com"}`, 400},
		{"PUT", "/_orgs/org_1/trackers/jira", `{"host":"acme.atlassian.net.evil.com"}`, 400},
		{"PUT", "/_orgs/org_1/trackers/linear", `{"host":"api.linear.app.evil.com"}`, 400},
		{"PUT", "/_orgs/org_1/trackers/jira", `{"host":"acme.atlassian.net","clusters":["../x"]}`, 400},
		{"POST", "/_orgs/org_1/trackers/jira", `{}`, 405},
	} {
		if w := f.do(c.method, c.path, "svc-token", c.body); w.Code != c.want {
			t.Fatalf("%v: %d %s", c, w.Code, w.Body)
		}
	}
	if w := f.do("PUT", "/_orgs/org_1/trackers/jira", "", `{"host":"acme.atlassian.net"}`); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	f.prov.egress = nil
	if w := f.do("PUT", "/_orgs/org_1/trackers/jira", "svc-token", `{"host":"Acme.Atlassian.net","clusters":["dp_abc","dp_new"]}`); w.Code != 204 {
		t.Fatalf("on: %d %s", w.Code, w.Body)
	}
	if orgs.trackers["org_1"]["jira"] != "acme.atlassian.net" ||
		!slices.Equal(f.prov.egress, []string{
			"dp-abc/core quark-core kiro=false people=kiro jira=acme.atlassian.net",
			"dp-new/core quark-core kiro=false",
		}) {
		t.Fatalf("after on: %v %v", orgs.trackers, f.prov.egress)
	}
	f.prov.egress = nil
	if w := f.do("DELETE", "/_orgs/org_1/trackers/jira", "svc-token", `{"clusters":["dp_abc"]}`); w.Code != 204 {
		t.Fatalf("off: %d %s", w.Code, w.Body)
	}
	if len(orgs.trackers["org_1"]) != 0 || !slices.Equal(f.prov.egress, []string{"dp-abc/core quark-core kiro=false people=kiro"}) {
		t.Fatalf("after off: %v %v", orgs.trackers, f.prov.egress)
	}
}

// A tracker's rule puts the person's sign-in on the org's host only, with the tracker's header, in a runtime's
// policies only.
func TestTrackerEgressRules(t *testing.T) {
	p, ref := realManifests(), clusterRef("dp_abc")
	want := map[string]struct{ host, prefix string }{
		"jira":   {"acme.atlassian.net", "Basic "},
		"linear": {"api.linear.app", ""},
	}
	for _, kind := range trackerKinds {
		for _, persona := range []string{coreTemplate, workerTemplate} {
			pol, err := p.egressPolicy(ref, persona, egressOptions{Trackers: map[string]string{kind: want[kind].host}})
			if err != nil {
				t.Fatal(err)
			}
			var got []*ateapi.HttpsRule
			var hdr *ateapi.CredentialHeader
			for _, r := range pol.GetRules() {
				for _, h := range r.GetHttps().GetEffects().GetReplaceHeaders() {
					if h.GetCredentialUri() == "ate-secret://github.quark8s.internal/person-agent/"+kind {
						got, hdr = append(got, r.GetHttps()), h
					}
				}
			}
			if len(got) != 1 || !slices.Equal(got[0].GetHostnames(), []string{want[kind].host}) ||
				hdr.GetHeader() != "Authorization" || hdr.GetPrefix() != want[kind].prefix {
				t.Errorf("%s %s: rules %v", kind, persona, got)
			}
		}
	}
	ws, _ := p.egressPolicy(actorRef{"u-jane", "workspace"}, "base", egressOptions{Trackers: map[string]string{"jira": "acme.atlassian.net"}})
	for _, r := range ws.GetRules() {
		for _, h := range r.GetHttps().GetEffects().GetReplaceHeaders() {
			if strings.Contains(h.GetCredentialUri(), "/person-agent/") {
				t.Errorf("a workspace got a tracker rule: %v", h)
			}
		}
	}
}
