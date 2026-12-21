package main

import (
	"context"
	"encoding/json"
	"slices"
	"strings"
	"testing"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// memProjectSecrets is projectSecretStore in memory; values are kept to check what was sealed.
type memProjectSecrets struct {
	meta   map[string]map[string]projectSecretMeta // dp#project -> id -> meta
	values map[string]string                       // dp#project#id -> value
	pins   map[string]string                       // dp#machine -> project
	policy map[string]secretPolicy                 // dp -> policy
}

func newMemProjectSecrets() *memProjectSecrets {
	return &memProjectSecrets{meta: map[string]map[string]projectSecretMeta{}, values: map[string]string{}, pins: map[string]string{}}
}

func (m *memProjectSecrets) SaveSecret(_ context.Context, dp, project string, meta projectSecretMeta, value *string) error {
	k := dp + "#" + project
	if value == nil {
		if _, ok := m.values[k+"#"+meta.ID]; !ok {
			return errNoSecretValue
		}
	} else {
		m.values[k+"#"+meta.ID] = *value
	}
	if m.meta[k] == nil {
		m.meta[k] = map[string]projectSecretMeta{}
	}
	m.meta[k][meta.ID] = meta
	return nil
}
func (m *memProjectSecrets) DeleteSecret(_ context.Context, dp, project, id string) error {
	delete(m.meta[dp+"#"+project], id)
	delete(m.values, dp+"#"+project+"#"+id)
	return nil
}
func (m *memProjectSecrets) Secrets(_ context.Context, dp, project string) ([]projectSecretMeta, error) {
	var all []projectSecretMeta
	for _, s := range m.meta[dp+"#"+project] {
		all = append(all, s)
	}
	slices.SortFunc(all, func(a, b projectSecretMeta) int { return strings.Compare(a.ID, b.ID) })
	return all, nil
}
func (m *memProjectSecrets) PinMachine(_ context.Context, dp, machine, project string) error {
	if project == "" {
		delete(m.pins, dp+"#"+machine)
	} else {
		m.pins[dp+"#"+machine] = project
	}
	return nil
}
func (m *memProjectSecrets) Policy(_ context.Context, dp string) (secretPolicy, error) {
	if p, ok := m.policy[dp]; ok {
		return p, nil
	}
	return defaultSecretPolicy, nil
}
func (m *memProjectSecrets) SetPolicy(_ context.Context, dp string, p secretPolicy) error {
	if m.policy == nil {
		m.policy = map[string]secretPolicy{}
	}
	m.policy[dp] = p
	return nil
}
func (m *memProjectSecrets) MachineProject(_ context.Context, dp, machine string) (string, error) {
	return m.pins[dp+"#"+machine], nil
}

// Each allow/deny boundary of where a secret may go.
func TestSecretHostProblem(t *testing.T) {
	for host, ok := range map[string]bool{
		"huggingface.co":        true,
		"*.huggingface.co":      true,
		"api.groq.com":          true,
		"*":                     false, // everything
		"*.co":                  false, // a whole top-level domain
		"localhost":             false, // no dot
		"https://example.com":   false, // a URL, not a host
		"example.com/path":      false,
		"Example.com":           false, // the edge takes lowercase names only
		"github.com":            false, // Quark's own GitHub sign-in
		"*.github.com":          false,
		"uploads.github.com":    false,
		"api.anthropic.com":     false, // the agents' APIs
		"acme.atlassian.net":    false, // the trackers
		"s3.amazonaws.com":      false, // AWS goes through the project's cloud account
		"quark-systems.cloud":   false, // Quark Cloud itself
		"x.quark8s.internal":    false,
		"notgithub.com":         true, // a suffix match is by label, not by string
		"api.example.co.uk":     true,
		"*.api.example.com":     true,
		"a..example.com":        false,
		"-bad.example.com":      false,
		"api.example.com.":      false,
		"*.*.example.com":       false,
		"a*.example.com":        false,
		"exa mple.com":          false,
		"192.168.1.1":           false,
		"api.example.com:8443":  false,
		"xn--bcher-kva.example": true, // punycode is a host name
	} {
		if got := secretHostProblem(host) == ""; got != ok {
			t.Errorf("%q allowed=%v, want %v (%s)", host, got, ok, secretHostProblem(host))
		}
	}
}

func TestProjectSecretMetaProblem(t *testing.T) {
	good := projectSecretMeta{ID: "sec_abc123", Hosts: []string{"huggingface.co"}, Header: "Authorization", Prefix: "Bearer "}
	if p := good.problem(); p != "" {
		t.Fatal(p)
	}
	for name, change := range map[string]func(*projectSecretMeta){
		"no hosts":        func(m *projectSecretMeta) { m.Hosts = nil },
		"too many hosts":  func(m *projectSecretMeta) { m.Hosts = slices.Repeat([]string{"a.example.com"}, 17) },
		"a bad host":      func(m *projectSecretMeta) { m.Hosts = []string{"github.com"} },
		"no header":       func(m *projectSecretMeta) { m.Header = "" },
		"header Host":     func(m *projectSecretMeta) { m.Header = "Host" },
		"header Cookie":   func(m *projectSecretMeta) { m.Header = "cookie" },
		"header with :":   func(m *projectSecretMeta) { m.Header = "X-Key:" },
		"prefix newline":  func(m *projectSecretMeta) { m.Prefix = "Bearer\r\nX-Evil: 1 " },
		"prefix too long": func(m *projectSecretMeta) { m.Prefix = strings.Repeat("a", 65) },
	} {
		m := good
		m.Hosts = slices.Clone(good.Hosts)
		change(&m)
		if m.problem() == "" {
			t.Errorf("%s: allowed", name)
		}
	}
}

// One rule per host pattern, every secret that goes there in it; patterns other rules decide are left alone.
func TestProjectSecretRules(t *testing.T) {
	rules := projectSecretRules([]projectSecretMeta{
		{ID: "sec_hf0001", Hosts: []string{"huggingface.co", "*.huggingface.co"}, Header: "Authorization", Prefix: "Bearer "},
		{ID: "sec_hfx002", Hosts: []string{"huggingface.co"}, Header: "X-Extra", Prefix: ""},
		{ID: "sec_dup003", Hosts: []string{"huggingface.co"}, Header: "authorization", Prefix: "token "}, // clash: first wins
		{ID: "sec_bad004", Hosts: []string{"github.com"}, Header: "Authorization"},                       // never valid
		{ID: "sec_tkn005", Hosts: []string{"taken.example.com"}, Header: "Authorization"},
	}, map[string]bool{"taken.example.com": true})
	var got []string
	for _, r := range rules {
		h := r.GetHttps()
		for _, c := range h.GetEffects().GetReplaceHeaders() {
			got = append(got, strings.Join(h.GetHostnames(), ",")+" "+c.GetHeader()+"="+c.GetPrefix()+strings.TrimPrefix(c.GetCredentialUri(), projectSecretURIPrefix))
		}
	}
	want := []string{
		"*.huggingface.co Authorization=Bearer sec_hf0001",
		"huggingface.co Authorization=Bearer sec_hf0001",
		"huggingface.co X-Extra=sec_hfx002",
	}
	if !slices.Equal(got, want) {
		t.Fatalf("rules\n got %q\nwant %q", got, want)
	}
}

// A worker host pinned to a project gets its secrets' rules; the core and other hosts never do, and Quark's own
// rules keep their hosts.
func TestWorkerEgressPolicyCarriesItsProjectsSecrets(t *testing.T) {
	p := realManifests()
	secrets := []projectSecretMeta{{ID: "sec_hf0001", Hosts: []string{"huggingface.co"}, Header: "Authorization", Prefix: "Bearer "},
		{ID: "sec_gh0002", Hosts: []string{"api.github.com"}, Header: "X-Key"}}
	hosts := func(pol *ateapi.EgressPolicy) (hs []string) {
		for _, r := range pol.GetRules() {
			for _, c := range r.GetHttps().GetEffects().GetReplaceHeaders() {
				if strings.HasPrefix(c.GetCredentialUri(), projectSecretURIPrefix) {
					hs = append(hs, r.GetHttps().GetHostnames()...)
				}
			}
		}
		return hs
	}
	worker, err := p.egressPolicy(workerRef("dp_abc", "p1"), workerTemplate, egressOptions{ClusterGitHub: true, ProjectSecrets: secrets})
	if err != nil {
		t.Fatal(err)
	}
	if hs := hosts(worker); !slices.Equal(hs, []string{"huggingface.co"}) {
		t.Fatalf("worker secret hosts %v", hs)
	}
	core, err := p.egressPolicy(clusterRef("dp_abc"), coreTemplate, egressOptions{ClusterGitHub: true, ProjectSecrets: secrets})
	if err != nil {
		t.Fatal(err)
	}
	if hs := hosts(core); len(hs) != 0 {
		t.Fatalf("the core got project secrets: %v", hs)
	}
}

func TestProjectSecretRoutes(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	store := newMemProjectSecrets()
	f.c.secrets = store
	hf := `{"value":" hf_abc ","hosts":["HuggingFace.co"],"header":"Authorization","prefix":"Bearer "}`
	if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/sec_hf0001", "", hf); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/sec_hf0001", "svc-token", hf); w.Code != 204 {
		t.Fatalf("put: %d %s", w.Code, w.Body)
	}
	if v := store.values["dp_abc#prj_1#sec_hf0001"]; v != "hf_abc" {
		t.Fatalf("sealed %q", v)
	}
	if m := store.meta["dp_abc#prj_1"]["sec_hf0001"]; !slices.Equal(m.Hosts, []string{"huggingface.co"}) {
		t.Fatalf("meta %+v", m)
	}
	// A change without a value keeps the sealed one; a new secret needs one.
	if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/sec_hf0001", "svc-token", `{"hosts":["huggingface.co","*.huggingface.co"],"header":"Authorization","prefix":"Bearer "}`); w.Code != 204 {
		t.Fatalf("change: %d %s", w.Code, w.Body)
	}
	if v := store.values["dp_abc#prj_1#sec_hf0001"]; v != "hf_abc" {
		t.Fatalf("value after change %q", v)
	}
	if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/sec_new0002", "svc-token", `{"hosts":["api.groq.com"],"header":"Authorization"}`); w.Code != 422 {
		t.Fatalf("new without a value: %d", w.Code)
	}
	for _, bad := range []string{
		`{"value":"v","hosts":["github.com"],"header":"Authorization"}`,
		`{"value":"v","hosts":["*"],"header":"Authorization"}`,
		`{"value":"v","hosts":["api.groq.com"],"header":"Host"}`,
	} {
		if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/sec_bad0003", "svc-token", bad); w.Code != 422 {
			t.Fatalf("%s: %d", bad, w.Code)
		}
	}
	if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/sec_bad0003", "svc-token", `{"value":"a\nb","hosts":["api.groq.com"],"header":"Authorization"}`); w.Code != 400 {
		t.Fatalf("two-line value: %d", w.Code)
	}
	if w := f.do("PUT", "/_clusters/dp_abc/projects/prj_1/secrets/not-an-id", "svc-token", hf); w.Code != 400 {
		t.Fatalf("bad id: %d", w.Code)
	}
	w := f.do("GET", "/_clusters/dp_abc/projects/prj_1/secrets", "svc-token", "")
	var got struct{ Secrets []projectSecretMeta }
	if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &got) != nil || len(got.Secrets) != 1 || strings.Contains(w.Body.String(), "hf_abc") {
		t.Fatalf("list: %d %s", w.Code, w.Body)
	}

	// A host the core makes for prj_1 gets its secrets; one for any project doesn't.
	actors.actors[actorRef{"dp-abc", "w-p1"}] = ateapi.ActorState_ACTOR_STATE_RUNNING // what Provision leaves
	actors.actors[actorRef{"dp-abc", "w-w1"}] = ateapi.ActorState_ACTOR_STATE_RUNNING
	if w := f.do("PUT", "/_clusters/dp_abc/machines/p1", "svc-token", `{"project":"prj_1"}`); w.Code != 200 {
		t.Fatalf("pinned machine: %d %s", w.Code, w.Body)
	}
	if w := f.do("PUT", "/_clusters/dp_abc/machines/w1", "svc-token", ""); w.Code != 200 {
		t.Fatalf("shared machine: %d %s", w.Code, w.Body)
	}
	if store.pins["dp_abc#p1"] != "prj_1" || store.pins["dp_abc#w1"] != "" {
		t.Fatalf("pins %v", store.pins)
	}
	opts := f.prov.provOpts
	if len(opts) != 2 || len(opts[0].ProjectSecrets) != 1 || len(opts[1].ProjectSecrets) != 0 {
		t.Fatalf("provision options %+v", opts)
	}
	if w := f.do("PUT", "/_clusters/dp_abc/machines/p2", "svc-token", `{"project":"../x"}`); w.Code != 400 {
		t.Fatalf("bad project: %d", w.Code)
	}

	// The org turns custom secrets off: the pinned host's next egress carries none.
	if w := f.do("PUT", "/_clusters/dp_abc/secret-policy", "svc-token", `{"allowed":false,"hosts":null,"blocked":[]}`); w.Code != 204 {
		t.Fatalf("policy: %d %s", w.Code, w.Body)
	}
	if w := f.do("PUT", "/_clusters/dp_abc/secret-policy", "svc-token", `{"allowed":true,"hosts":["*"]}`); w.Code != 422 {
		t.Fatalf("bad policy: %d", w.Code)
	}
	if w := f.do("GET", "/_clusters/dp_abc/secret-policy", "svc-token", ""); w.Code != 200 || !strings.Contains(w.Body.String(), `"allowed":false`) {
		t.Fatalf("policy read: %d %s", w.Code, w.Body)
	}
	if o, err := f.c.workerEgress(context.Background(), "dp_abc", "p1", egressOptions{}); err != nil || len(o.ProjectSecrets) != 0 {
		t.Fatalf("secrets off: %+v %v", o.ProjectSecrets, err)
	}

	if w := f.do("DELETE", "/_clusters/dp_abc/projects/prj_1/secrets/sec_hf0001", "svc-token", ""); w.Code != 204 {
		t.Fatalf("delete: %d", w.Code)
	}
	if len(store.values) != 0 {
		t.Fatalf("left %v", store.values)
	}
}

// The org's policy: off serves none, a host it doesn't allow or blocks is left out, a secret left with none is dropped.
func TestSecretPolicyApply(t *testing.T) {
	hf := projectSecretMeta{ID: "sec_hf0001", Hosts: []string{"huggingface.co", "*.huggingface.co"}, Header: "Authorization", Prefix: "Bearer "}
	groq := projectSecretMeta{ID: "sec_gq0001", Hosts: []string{"api.groq.com"}, Header: "Authorization", Prefix: "Bearer "}
	all := []projectSecretMeta{hf, groq}
	hosts := func(ss []projectSecretMeta) []string {
		var out []string
		for _, s := range ss {
			out = append(out, s.ID+":"+strings.Join(s.Hosts, ","))
		}
		return out
	}
	for name, tc := range map[string]struct {
		p    secretPolicy
		want []string
	}{
		"default":        {defaultSecretPolicy, []string{"sec_hf0001:huggingface.co,*.huggingface.co", "sec_gq0001:api.groq.com"}},
		"off":            {secretPolicy{Allowed: false}, nil},
		"no hosts":       {secretPolicy{Allowed: true, Hosts: []string{}}, nil},
		"listed domain":  {secretPolicy{Allowed: true, Hosts: []string{"huggingface.co"}}, []string{"sec_hf0001:huggingface.co,*.huggingface.co"}},
		"listed sub":     {secretPolicy{Allowed: true, Hosts: []string{"*.huggingface.co"}}, []string{"sec_hf0001:*.huggingface.co"}},
		"blocked domain": {secretPolicy{Allowed: true, Blocked: []string{"groq.com"}}, []string{"sec_hf0001:huggingface.co,*.huggingface.co"}},
		"blocked sub":    {secretPolicy{Allowed: true, Blocked: []string{"cdn.huggingface.co"}}, []string{"sec_hf0001:huggingface.co,*.huggingface.co", "sec_gq0001:api.groq.com"}},
		"lookalike":      {secretPolicy{Allowed: true, Hosts: []string{"face.co"}}, nil},
	} {
		if got := hosts(tc.p.apply(all)); !slices.Equal(got, tc.want) {
			t.Errorf("%s: %v, want %v", name, got, tc.want)
		}
	}
	if hf.Hosts[0] != "huggingface.co" || len(hf.Hosts) != 2 {
		t.Fatalf("apply changed its input: %v", hf.Hosts)
	}
	for _, bad := range []secretPolicy{{Allowed: true, Hosts: []string{"*"}}, {Allowed: true, Blocked: []string{"Bad Host"}}} {
		if bad.problem() == "" {
			t.Errorf("%+v passed", bad)
		}
	}
}
