package main

import (
	"context"
	"maps"
	"slices"
	"strings"
	"testing"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// memOrgAgents is orgAgentStore in memory.
type memOrgAgents struct {
	orgs     map[string]string            // dp -> org
	agents   map[string]map[string]string // org -> kind -> key
	trackers map[string]map[string]string // org -> kind -> host
}

func newMemOrgAgents() *memOrgAgents {
	return &memOrgAgents{orgs: map[string]string{}, agents: map[string]map[string]string{}, trackers: map[string]map[string]string{}}
}

func (m *memOrgAgents) SetTracker(_ context.Context, org, kind, host string) error {
	if host == "" {
		delete(m.trackers[org], kind)
		return nil
	}
	if m.trackers[org] == nil {
		m.trackers[org] = map[string]string{}
	}
	m.trackers[org][kind] = host
	return nil
}
func (m *memOrgAgents) Trackers(_ context.Context, org string) (map[string]string, error) {
	return maps.Clone(m.trackers[org]), nil
}
func (m *memOrgAgents) SetClusterOrg(_ context.Context, dp, org string) error {
	m.orgs[dp] = org
	return nil
}
func (m *memOrgAgents) ClusterOrg(_ context.Context, dp string) (string, error) {
	return m.orgs[dp], nil
}
func (m *memOrgAgents) SaveAgent(_ context.Context, org, kind, key string) error {
	if m.agents[org] == nil {
		m.agents[org] = map[string]string{}
	}
	m.agents[org][kind] = key
	return nil
}
func (m *memOrgAgents) DeleteAgent(_ context.Context, org, kind string) error {
	delete(m.agents[org], kind)
	return nil
}
func (m *memOrgAgents) Agents(_ context.Context, org string) ([]string, error) {
	var ks []string
	for k := range m.agents[org] {
		ks = append(ks, k)
	}
	slices.Sort(ks)
	return ks, nil
}

// Quark Cloud records a Cluster's org when it makes it; an org agent saved later records the org's listed Clusters
// as its own (older ones included) and gives them the kind's egress rules.
func TestOrgAgentsReachTheOrgsClusters(t *testing.T) {
	f := newClusterFixture(t, 200)
	store := newMemOrgAgents()
	f.c.agents = store
	if w := f.do("PUT", "/_clusters/dp_abc", "svc-token", `{"org":"org_1"}`); w.Code != 200 {
		t.Fatalf("provision: %d %s", w.Code, w.Body)
	}
	if w := f.do("PUT", "/_clusters/dp_abc", "svc-token", `{"org":"Org 1"}`); w.Code != 400 {
		t.Fatalf("bad org: %d", w.Code)
	}
	if store.orgs["dp_abc"] != "org_1" || f.keys.keys["dp_abc"] == nil {
		t.Fatalf("org %q, key %v", store.orgs["dp_abc"], f.keys.keys["dp_abc"] != nil)
	}
	store.orgs["dp_old"] = "" // made before Quark Cloud named orgs

	for _, c := range []struct{ method, path, token, body string }{
		{"PUT", "/_orgs/org_1/agents/anthropic", "", `{"key":"k"}`},
		{"PUT", "/_orgs/org_1/agents/anthropic", "wrong", `{"key":"k"}`},
	} {
		if w := f.do(c.method, c.path, c.token, c.body); w.Code != 401 {
			t.Fatalf("%v: %d", c, w.Code)
		}
	}
	for _, c := range []struct {
		method, path, body string
		want               int
	}{
		{"PUT", "/_orgs/org_1/agents/openai", `{"key":"k"}`, 404},
		{"PUT", "/_orgs/ORG/agents/anthropic", `{"key":"k"}`, 404},
		{"PUT", "/_orgs/org_1/agents/anthropic", `{"key":""}`, 400},
		{"PUT", "/_orgs/org_1/agents/anthropic", `{"key":"a\nb"}`, 400},
		{"PUT", "/_orgs/org_1/agents/anthropic", `{"key":"k","clusters":["../x"]}`, 400},
		{"POST", "/_orgs/org_1/agents/anthropic", `{"key":"k"}`, 405},
	} {
		if w := f.do(c.method, c.path, "svc-token", c.body); w.Code != c.want {
			t.Fatalf("%v: %d %s", c, w.Code, w.Body)
		}
	}
	f.prov.egress = nil
	w := f.do("PUT", "/_orgs/org_1/agents/anthropic", "svc-token", `{"key":" sk-ant-1 ","clusters":["dp_abc","dp_old"]}`)
	if w.Code != 204 {
		t.Fatalf("save: %d %s", w.Code, w.Body)
	}
	if store.agents["org_1"]["anthropic"] != "sk-ant-1" {
		t.Fatalf("stored %v", store.agents)
	}
	if !slices.Equal(f.prov.egress, []string{"dp-abc/core quark-core kiro=false agents=anthropic",
		"dp-old/core quark-core kiro=false agents=anthropic"}) || store.orgs["dp_old"] != "org_1" {
		t.Fatalf("egress puts %v, orgs %v", f.prov.egress, store.orgs)
	}
	if w := f.do("GET", "/_orgs/org_1/agents", "svc-token", ""); w.Code != 200 || w.Body.String() != "{\"agents\":[\"anthropic\"]}\n" {
		t.Fatalf("list: %d %s", w.Code, w.Body)
	}
	if w := f.do("GET", "/_orgs/org_2/agents", "svc-token", ""); w.Body.String() != "{\"agents\":[]}\n" {
		t.Fatalf("empty list: %s", w.Body)
	}
	f.prov.egress = nil
	if w := f.do("DELETE", "/_orgs/org_1/agents/anthropic", "svc-token", `{"clusters":["dp_abc"]}`); w.Code != 204 {
		t.Fatalf("delete: %d", w.Code)
	}
	if len(store.agents["org_1"]) != 0 || !slices.Equal(f.prov.egress, []string{"dp-abc/core quark-core kiro=false"}) {
		t.Fatalf("after delete: %v %v", store.agents, f.prov.egress)
	}
	// No store: the routes don't exist.
	f.c.agents = nil
	if w := f.do("GET", "/_orgs/org_1/agents", "svc-token", ""); w.Code != 404 {
		t.Fatalf("no store: %d", w.Code)
	}
}

// Each kind's rules put the org's key on its own hosts only, in the core's policy only.
func TestOrgAgentEgressRules(t *testing.T) {
	p, ref := realManifests(), clusterRef("dp_abc")
	want := map[string][]string{
		"anthropic": {"api.anthropic.com"},
		"bob":       {"api.us-east.bob.ibm.com"},
		"kiro":      kiroHosts,
	}
	for _, kind := range orgAgentKinds {
		pol, err := p.egressPolicy(ref, coreTemplate, egressOptions{OrgAgents: []string{kind}})
		if err != nil {
			t.Fatal(err)
		}
		var got []*ateapi.HttpsRule
		for _, r := range pol.GetRules() {
			for _, h := range r.GetHttps().GetEffects().GetReplaceHeaders() {
				if h.GetCredentialUri() == "ate-secret://github.quark8s.internal/org-agent/"+kind {
					got = append(got, r.GetHttps())
				}
			}
		}
		if len(got) != 1 || !slices.Equal(got[0].GetHostnames(), want[kind]) {
			t.Errorf("%s: rules %v", kind, got)
		}
	}
	ws, _ := p.egressPolicy(actorRef{"u-jane", "workspace"}, "base", egressOptions{OrgAgents: orgAgentKinds})
	for _, r := range ws.GetRules() {
		for _, h := range r.GetHttps().GetEffects().GetReplaceHeaders() {
			if strings.Contains(h.GetCredentialUri(), "/org-agent/") {
				t.Errorf("a workspace got an org agent rule: %v", h)
			}
		}
	}
	if _, err := p.egressPolicy(ref, coreTemplate, egressOptions{OrgAgents: []string{"nope"}}); err == nil {
		t.Error("a kind without a rules file built a policy")
	}
}
