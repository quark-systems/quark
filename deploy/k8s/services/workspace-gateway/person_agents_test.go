package main

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// memPersonAgents is personAgentStore in memory.
type memPersonAgents struct {
	owners map[string]string            // dp -> person
	agents map[string]map[string]string // person -> kind -> key
}

func newMemPersonAgents() *memPersonAgents {
	return &memPersonAgents{owners: map[string]string{}, agents: map[string]map[string]string{}}
}

func (m *memPersonAgents) SetClusterOwner(_ context.Context, dp, person string) error {
	m.owners[dp] = person
	return nil
}
func (m *memPersonAgents) ReleaseCluster(_ context.Context, dp, person string) error {
	if m.owners[dp] == person {
		delete(m.owners, dp)
	}
	return nil
}
func (m *memPersonAgents) ClusterOwner(_ context.Context, dp string) (string, error) {
	return m.owners[dp], nil
}
func (m *memPersonAgents) SaveAgent(_ context.Context, person, kind, key string) error {
	if m.agents[person] == nil {
		m.agents[person] = map[string]string{}
	}
	m.agents[person][kind] = key
	return nil
}
func (m *memPersonAgents) SaveKiroSSO(_ context.Context, person string, t kiroSSOTokens) error {
	return m.SaveAgent(context.Background(), person, kiroSSOKind, t.Access+" "+t.Refresh)
}

func (m *memPersonAgents) SaveChatGPT(_ context.Context, person string, t chatgptTokens) error {
	return m.SaveAgent(context.Background(), person, "chatgpt", t.Access+" "+t.Refresh)
}
func (m *memPersonAgents) DeleteAgent(_ context.Context, person, kind string) error {
	delete(m.agents[person], kind)
	return nil
}
func (m *memPersonAgents) Agents(_ context.Context, person string) ([]string, error) {
	var ks []string
	for k := range m.agents[person] {
		ks = append(ks, k)
	}
	slices.Sort(ks)
	return ks, nil
}

// Quark Cloud records a runtime's owner when it makes it, so a sign-in the owner saved before reaches it at once; a
// sign-in saved later reaches the runtimes Quark Cloud lists as the person's, and is taken away from them likewise.
func TestPersonAgentsReachTheirOwnersRuntimes(t *testing.T) {
	f := newClusterFixture(t, 200)
	store := newMemPersonAgents()
	f.c.people = store
	store.agents["usr_1"] = map[string]string{"kiro": "kiro-key"}
	f.prov.egress = nil
	if w := f.do("PUT", "/_clusters/dp_abc", "svc-token", `{"org":"org_1","owner":"usr_1"}`); w.Code != 200 {
		t.Fatalf("provision: %d %s", w.Code, w.Body)
	}
	if store.owners["dp_abc"] != "usr_1" {
		t.Fatalf("owner %q", store.owners["dp_abc"])
	}
	if w := f.do("PUT", "/_clusters/dp_abc", "svc-token", `{"owner":"Jane"}`); w.Code != 400 {
		t.Fatalf("bad owner: %d", w.Code)
	}
	for _, c := range []struct{ method, path, token, body string }{
		{"PUT", "/_people/usr_1/agents/claude", "", `{"key":"k"}`},
		{"PUT", "/_people/usr_1/agents/claude", "wrong", `{"key":"k"}`},
	} {
		if w := f.do(c.method, c.path, c.token, c.body); w.Code != 401 {
			t.Fatalf("%v: %d", c, w.Code)
		}
	}
	for _, c := range []struct {
		method, path, body string
		want               int
	}{
		{"PUT", "/_people/usr_1/agents/gemini", `{"key":"k"}`, 404},
		{"PUT", "/_people/USR/agents/claude", `{"key":"k"}`, 404},
		{"PUT", "/_people/usr_1/keys/claude", `{"key":"k"}`, 404},
		{"PUT", "/_people/usr_1/agents/claude", `{"key":""}`, 400},
		{"PUT", "/_people/usr_1/agents/claude", `{"key":"a\nb"}`, 400},
		{"PUT", "/_people/usr_1/agents/claude", `{"key":"k","clusters":["../x"]}`, 400},
		{"POST", "/_people/usr_1/agents/claude", `{"key":"k"}`, 405},
		{"POST", "/_people/usr_1/agents", ``, 405},
	} {
		if w := f.do(c.method, c.path, "svc-token", c.body); w.Code != c.want {
			t.Fatalf("%v: %d %s", c, w.Code, w.Body)
		}
	}
	f.prov.egress = nil
	w := f.do("PUT", "/_people/usr_1/agents/claude", "svc-token", `{"key":" sk-ant-oat01-x ","clusters":["dp_abc","dp_new"]}`)
	if w.Code != 204 {
		t.Fatalf("save: %d %s", w.Code, w.Body)
	}
	if store.agents["usr_1"]["claude"] != "sk-ant-oat01-x" {
		t.Fatalf("stored %v", store.agents)
	}
	if !slices.Equal(f.prov.egress, []string{"dp-abc/core quark-core kiro=false people=claude,kiro",
		"dp-new/core quark-core kiro=false people=claude,kiro"}) || store.owners["dp_new"] != "usr_1" {
		t.Fatalf("egress puts %v, owners %v", f.prov.egress, store.owners)
	}
	if w := f.do("GET", "/_people/usr_1/agents", "svc-token", ""); w.Code != 200 || w.Body.String() != "{\"agents\":[\"claude\",\"kiro\"]}\n" {
		t.Fatalf("list: %d %s", w.Code, w.Body)
	}
	if w := f.do("GET", "/_people/usr_2/agents", "svc-token", ""); w.Body.String() != "{\"agents\":[]}\n" {
		t.Fatalf("empty list: %s", w.Body)
	}
	f.prov.egress = nil
	if w := f.do("DELETE", "/_people/usr_1/agents/claude", "svc-token", `{"clusters":["dp_abc"]}`); w.Code != 204 {
		t.Fatalf("delete: %d", w.Code)
	}
	if _, ok := store.agents["usr_1"]["claude"]; ok || !slices.Equal(f.prov.egress, []string{"dp-abc/core quark-core kiro=false people=kiro"}) {
		t.Fatalf("after delete: %v %v", store.agents, f.prov.egress)
	}
	// They leave the org of dp_new: their sign-ins stop going into it, and nobody else's runtime is touched.
	store.owners["dp_other"] = "usr_2"
	f.prov.egress = nil
	if w := f.do("DELETE", "/_people/usr_1/clusters", "svc-token", `{"clusters":["dp_new","dp_other"]}`); w.Code != 204 {
		t.Fatalf("release: %d %s", w.Code, w.Body)
	}
	if store.owners["dp_new"] != "" || store.owners["dp_other"] != "usr_2" || store.owners["dp_abc"] != "usr_1" ||
		!slices.Equal(f.prov.egress, []string{"dp-new/core quark-core kiro=false", "dp-other/core quark-core kiro=false"}) {
		t.Fatalf("after release: %v %v", store.owners, f.prov.egress)
	}
	// They come back: the runtime they kept is theirs again.
	f.prov.egress = nil
	if w := f.do("PUT", "/_people/usr_1/clusters", "svc-token", `{"clusters":["dp_new"]}`); w.Code != 204 {
		t.Fatalf("reclaim: %d %s", w.Code, w.Body)
	}
	if store.owners["dp_new"] != "usr_1" || !slices.Equal(f.prov.egress, []string{"dp-new/core quark-core kiro=false people=kiro"}) {
		t.Fatalf("after reclaim: %v %v", store.owners, f.prov.egress)
	}
	if w := f.do("POST", "/_people/usr_1/clusters", "svc-token", `{"clusters":[]}`); w.Code != 405 {
		t.Fatalf("clusters method: %d", w.Code)
	}
	f.c.people = nil
	if w := f.do("GET", "/_people/usr_1/agents", "svc-token", ""); w.Code != 404 {
		t.Fatalf("no store: %d", w.Code)
	}
}

// An owner's own sign-in takes its hosts from the org's agent: the edge adds one credential per host.
func TestPersonAgentsTakeTheirHostsFromTheOrgs(t *testing.T) {
	f := newClusterFixture(t, 200)
	orgs, people := newMemOrgAgents(), newMemPersonAgents()
	f.c.agents, f.c.people = orgs, people
	orgs.orgs["dp_abc"], people.owners["dp_abc"] = "org_1", "usr_1"
	orgs.agents["org_1"] = map[string]string{"anthropic": "a", "bob": "b", "kiro": "k"}
	people.agents["usr_1"] = map[string]string{"claude": "c", "kiro": "k2"}
	opts, err := f.c.coreEgress(context.Background(), "dp_abc")
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(opts.OrgAgents, []string{"bob"}) || !slices.Equal(opts.PersonAgents, []string{"claude", "kiro"}) {
		t.Fatalf("org %v, person %v", opts.OrgAgents, opts.PersonAgents)
	}
}

// Each kind's rules put the person's sign-in on its own hosts only, in a runtime's policies only.
func TestPersonAgentEgressRules(t *testing.T) {
	p, ref := realManifests(), clusterRef("dp_abc")
	want := map[string]struct {
		hosts          []string
		header, prefix string
	}{
		"claude":    {[]string{"api.anthropic.com"}, "Authorization", "Bearer "},
		"anthropic": {[]string{"api.anthropic.com"}, "x-api-key", ""},
		"bob":       {[]string{"api.us-east.bob.ibm.com"}, "Authorization", "apikey "},
		"kiro":      {kiroHosts, "Authorization", "Bearer "},
		"codex":     {[]string{"api.openai.com"}, "Authorization", "Bearer "},
		"chatgpt":   {[]string{"chatgpt.com"}, "Authorization", "Bearer "},
		"kiro-sso":  {kiroHosts, "Authorization", "Bearer "},
	}
	for _, kind := range personAgentKinds {
		if slices.Contains(trackerKinds, kind) {
			continue // trackers_test.go
		}
		for _, persona := range []string{coreTemplate, workerTemplate} {
			pol, err := p.egressPolicy(ref, persona, egressOptions{PersonAgents: []string{kind}})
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
			w := want[kind]
			if len(got) != 1 || !slices.Equal(got[0].GetHostnames(), w.hosts) || hdr.GetHeader() != w.header || hdr.GetPrefix() != w.prefix {
				t.Errorf("%s %s: rules %v", kind, persona, got)
			}
		}
	}
	ws, _ := p.egressPolicy(actorRef{"u-jane", "workspace"}, "base", egressOptions{PersonAgents: personAgentKinds})
	for _, r := range ws.GetRules() {
		for _, h := range r.GetHttps().GetEffects().GetReplaceHeaders() {
			if strings.Contains(h.GetCredentialUri(), "/person-agent/") {
				t.Errorf("a workspace got a person agent rule: %v", h)
			}
		}
	}
}

// A ChatGPT sign-in is a token pair, kept only when it can be refreshed and has a known expiry.
func TestPersonChatGPTSignIn(t *testing.T) {
	f := newClusterFixture(t, 200)
	store := newMemPersonAgents()
	f.c.people = store
	jwt := func(exp int64) string {
		return "e30." + base64.RawURLEncoding.EncodeToString([]byte(fmt.Sprintf(`{"exp":%d}`, exp))) + ".sig"
	}
	future, past := time.Now().Add(time.Hour).Unix(), time.Now().Add(-time.Hour).Unix()
	body := func(v map[string]any) string {
		k, _ := json.Marshal(v)
		b, _ := json.Marshal(map[string]any{"key": string(k), "clusters": []string{"dp_abc"}})
		return string(b)
	}
	for _, c := range []struct {
		name string
		v    map[string]any
	}{
		{"no refresh token", map[string]any{"access_token": jwt(future)}},
		{"no expiry", map[string]any{"access_token": "opaque", "refresh_token": "r"}},
		{"expired", map[string]any{"access_token": jwt(past), "refresh_token": "r"}},
		{"spaces", map[string]any{"access_token": "a b", "refresh_token": "r", "expires_in": 60}},
	} {
		if w := f.do("PUT", "/_people/usr_1/agents/chatgpt", "svc-token", body(c.v)); w.Code != 400 {
			t.Fatalf("%s: %d %s", c.name, w.Code, w.Body)
		}
	}
	if w := f.do("PUT", "/_people/usr_1/agents/chatgpt", "svc-token", `{"key":"not json"}`); w.Code != 400 {
		t.Fatalf("not json: %d", w.Code)
	}
	f.prov.egress = nil
	if w := f.do("PUT", "/_people/usr_1/agents/chatgpt", "svc-token",
		body(map[string]any{"access_token": jwt(future), "refresh_token": "rt_1"})); w.Code != 204 {
		t.Fatalf("save: %d %s", w.Code, w.Body)
	}
	if store.agents["usr_1"]["chatgpt"] != jwt(future)+" rt_1" ||
		!slices.Equal(f.prov.egress, []string{"dp-abc/core quark-core kiro=false people=chatgpt"}) {
		t.Fatalf("stored %v, egress %v", store.agents, f.prov.egress)
	}
	got, ok := parseChatGPTTokens(`{"access_token":"a","refresh_token":"r","expires_in":60}`, time.Unix(1000, 0))
	if !ok || got.AccessExp != time.Unix(1060, 0) {
		t.Fatalf("expires_in: %v %v", got, ok)
	}
}

// A Builder ID sign-in for Kiro is kept with the client that refreshes it, and only when it can be refreshed.
func TestKiroSSOTokens(t *testing.T) {
	now := time.Unix(1000, 0)
	ok := `{"access_token":"aoa","refresh_token":"aor","client_id":"cid","client_secret":"cs","region":"us-east-1","expires_in":3600}`
	got, good := parseKiroSSOTokens(ok, now)
	if !good || got.Access != "aoa" || !got.AccessExp.Equal(now.Add(time.Hour)) {
		t.Fatalf("%v %v", got, good)
	}
	var r map[string]string
	if json.Unmarshal([]byte(got.Refresh), &r) != nil || r["refresh_token"] != "aor" || r["client_id"] != "cid" ||
		r["client_secret"] != "cs" || r["region"] != "us-east-1" {
		t.Fatalf("refresh value %q", got.Refresh)
	}
	for _, bad := range []string{
		`{"access_token":"aoa","client_id":"cid","client_secret":"cs","region":"us-east-1","expires_in":3600}`,
		`{"access_token":"aoa","refresh_token":"aor","client_secret":"cs","region":"us-east-1","expires_in":3600}`,
		`{"access_token":"aoa","refresh_token":"aor","client_id":"cid","client_secret":"cs","region":"evil.com/x","expires_in":3600}`,
		`{"access_token":"aoa","refresh_token":"aor","client_id":"cid","client_secret":"cs","region":"us-east-1"}`,
		`not json`,
	} {
		if _, good := parseKiroSSOTokens(bad, now); good {
			t.Errorf("took %s", bad)
		}
	}
}
