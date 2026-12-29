package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// memProjectSecrets is projectSecretStore in memory; values are kept to check what was sealed.
type memProjectSecrets struct {
	// mu guards every field below: the sweep's tests call the methods
	// from two goroutines at once.
	mu     sync.Mutex
	meta   map[string]map[string]projectSecretMeta // dp#project -> id -> meta
	values map[string]string                       // dp#project#id -> value
	pins   map[string]string                       // dp#machine -> project
	policy map[string]secretPolicy                 // dp -> policy
	// forgetErrOnce is returned by the next ForgetCluster, then cleared.
	forgetErrOnce error
}

func newMemProjectSecrets() *memProjectSecrets {
	return &memProjectSecrets{meta: map[string]map[string]projectSecretMeta{}, values: map[string]string{}, pins: map[string]string{}}
}

// setForgetErrOnce arms ForgetCluster's one-shot error, under the same
// lock as the methods, for tests that set it while a sweep may run.
func (m *memProjectSecrets) setForgetErrOnce(err error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.forgetErrOnce = err
}

func (m *memProjectSecrets) SaveSecret(_ context.Context, dp, project string, meta projectSecretMeta, value *string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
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
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.meta[dp+"#"+project], id)
	delete(m.values, dp+"#"+project+"#"+id)
	return nil
}
func (m *memProjectSecrets) Secrets(_ context.Context, dp, project string) ([]projectSecretMeta, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	var all []projectSecretMeta
	for _, s := range m.meta[dp+"#"+project] {
		all = append(all, s)
	}
	slices.SortFunc(all, func(a, b projectSecretMeta) int { return strings.Compare(a.ID, b.ID) })
	return all, nil
}
func (m *memProjectSecrets) PinMachine(_ context.Context, dp, machine, project string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if project == "" {
		delete(m.pins, dp+"#"+machine)
	} else {
		m.pins[dp+"#"+machine] = project
	}
	return nil
}
func (m *memProjectSecrets) Policy(_ context.Context, dp string) (secretPolicy, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if p, ok := m.policy[dp]; ok {
		return p, nil
	}
	return defaultSecretPolicy, nil
}
func (m *memProjectSecrets) SetPolicy(_ context.Context, dp string, p secretPolicy) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.policy == nil {
		m.policy = map[string]secretPolicy{}
	}
	m.policy[dp] = p
	return nil
}
func (m *memProjectSecrets) ForgetCluster(_ context.Context, dp string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.forgetErrOnce != nil {
		err := m.forgetErrOnce
		m.forgetErrOnce = nil
		return err
	}
	prefix := dp + "#"
	for k := range m.meta {
		if strings.HasPrefix(k, prefix) {
			delete(m.meta, k)
		}
	}
	for k := range m.values {
		if strings.HasPrefix(k, prefix) {
			delete(m.values, k)
		}
	}
	return nil
}
func (m *memProjectSecrets) MachineProject(_ context.Context, dp, machine string) (string, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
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

// fakeSecretKMS seals by prefixing, and unseals only what it sealed.
type fakeSecretKMS struct{}

func (fakeSecretKMS) Encrypt(_ context.Context, in *kms.EncryptInput, _ ...func(*kms.Options)) (*kms.EncryptOutput, error) {
	return &kms.EncryptOutput{CiphertextBlob: append([]byte("ct:"), in.Plaintext...)}, nil
}

func (fakeSecretKMS) Decrypt(_ context.Context, in *kms.DecryptInput, _ ...func(*kms.Options)) (*kms.DecryptOutput, error) {
	return &kms.DecryptOutput{Plaintext: bytes.TrimPrefix(in.CiphertextBlob, []byte("ct:"))}, nil
}

// fakeSecretDDB is a DynamoDB in memory that pages and filters like the real one: Scan evaluates
// pageSize keys at a time, returns only those matching begins_with(pk, :p), reads only pk, and
// sets LastEvaluatedKey while unevaluated keys remain (so a page can be empty).
type fakeSecretDDB struct {
	mu           sync.Mutex
	items        map[string]map[string]types.AttributeValue
	pageSize     int
	scanCalls    int
	failScanOn   int // scan call number (1-based) to fail once; 0: never
	failDelete   map[string]error
	scanInputs   []*dynamodb.ScanInput
	conflictOnce bool   // cancel the next transaction with a conflict, once
	cancelOnce   string // cancel the next transaction with this code, once
}

func (f *fakeSecretDDB) Scan(_ context.Context, in *dynamodb.ScanInput, _ ...func(*dynamodb.Options)) (*dynamodb.ScanOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.scanCalls++
	f.scanInputs = append(f.scanInputs, in)
	if f.failScanOn == f.scanCalls {
		f.failScanOn = 0
		return nil, errors.New("scan failed")
	}
	prefix, _ := in.ExpressionAttributeValues[":p"].(*types.AttributeValueMemberS)
	var keys []string
	for k := range f.items {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	start := 0
	if in.ExclusiveStartKey != nil {
		if last, ok := in.ExclusiveStartKey["pk"].(*types.AttributeValueMemberS); ok {
			start = slices.Index(keys, last.Value) + 1
		}
	}
	end := min(len(keys), start+f.pageSize)
	out := &dynamodb.ScanOutput{}
	for _, k := range keys[start:end] {
		if prefix != nil && strings.HasPrefix(k, prefix.Value) {
			out.Items = append(out.Items, map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: k}})
		}
	}
	if end < len(keys) {
		out.LastEvaluatedKey = map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: keys[end-1]}}
	}
	return out, nil
}

func (f *fakeSecretDDB) GetItem(_ context.Context, in *dynamodb.GetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	it := map[string]types.AttributeValue{}
	if v, ok := f.items[k.Value]; ok {
		if in.ProjectionExpression != nil && *in.ProjectionExpression == "pk" {
			it["pk"] = v["pk"]
		} else {
			it = v
		}
	}
	return &dynamodb.GetItemOutput{Item: it}, nil
}

func (f *fakeSecretDDB) PutItem(_ context.Context, in *dynamodb.PutItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	k, _ := in.Item["pk"].(*types.AttributeValueMemberS)
	f.items[k.Value] = in.Item
	return &dynamodb.PutItemOutput{}, nil
}

func (f *fakeSecretDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	it, ok := f.items[k.Value]
	if !ok {
		it = map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: k.Value}}
		f.items[k.Value] = it
	}
	expr := aws.ToString(in.UpdateExpression)
	if in.ConditionExpression != nil && strings.Contains(*in.ConditionExpression, "attribute_exists(#c)") {
		if _, ok := it[in.ExpressionAttributeNames["#c"]]; !ok {
			return nil, &types.ConditionalCheckFailedException{}
		}
	}
	if strings.Contains(expr, "#m") {
		it[in.ExpressionAttributeNames["#m"]] = in.ExpressionAttributeValues[":m"]
	}
	if strings.Contains(expr, "#c") {
		it[in.ExpressionAttributeNames["#c"]] = in.ExpressionAttributeValues[":c"]
	}
	return &dynamodb.UpdateItemOutput{}, nil
}

// condOK evaluates the two condition shapes this package writes: attribute_exists(<name>)
// and attribute_not_exists(<name>), joined by AND, with #names resolved.
func condOK(item map[string]types.AttributeValue, cond string, names map[string]string) bool {
	for _, part := range strings.Split(cond, " AND ") {
		part = strings.TrimSpace(part)
		attr := strings.TrimSuffix(strings.TrimPrefix(part, "attribute_exists("), ")")
		attr = strings.TrimSuffix(strings.TrimPrefix(attr, "attribute_not_exists("), ")")
		if name, ok := names[attr]; ok {
			attr = name
		}
		_, has := item[attr]
		if strings.HasPrefix(part, "attribute_exists") && !has {
			return false
		}
		if strings.HasPrefix(part, "attribute_not_exists") && has {
			return false
		}
	}
	return true
}

func (f *fakeSecretDDB) TransactWriteItems(_ context.Context, in *dynamodb.TransactWriteItemsInput, _ ...func(*dynamodb.Options)) (*dynamodb.TransactWriteItemsOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	for _, tw := range in.TransactItems {
		var cc *types.ConditionCheck
		if tw.ConditionCheck != nil {
			cc = tw.ConditionCheck
		}
		var up *types.Update
		if tw.Update != nil {
			up = tw.Update
		}
		for _, m := range []map[string]string{ccNames(cc), upNames(up)} {
			if m != nil && len(m) == 0 {
				return nil, errors.New("ExpressionAttributeNames must not be empty")
			}
		}
		for _, m := range []map[string]types.AttributeValue{ccVals(cc), upVals(up)} {
			if m != nil && len(m) == 0 {
				return nil, errors.New("ExpressionAttributeValues must not be empty")
			}
		}
	}
	if f.conflictOnce {
		f.conflictOnce = false
		reasons := make([]types.CancellationReason, len(in.TransactItems))
		for i := range reasons {
			reasons[i] = types.CancellationReason{Code: aws.String("TransactionConflict")}
		}
		return nil, &types.TransactionCanceledException{CancellationReasons: reasons}
	}
	if f.cancelOnce != "" {
		code := f.cancelOnce
		f.cancelOnce = ""
		reasons := make([]types.CancellationReason, len(in.TransactItems))
		for i := range reasons {
			reasons[i] = types.CancellationReason{Code: aws.String(code)}
		}
		return nil, &types.TransactionCanceledException{CancellationReasons: reasons}
	}
	reasons := make([]types.CancellationReason, 0, len(in.TransactItems))
	failed := false
	for _, tw := range in.TransactItems {
		var ok bool
		switch {
		case tw.ConditionCheck != nil:
			k, _ := tw.ConditionCheck.Key["pk"].(*types.AttributeValueMemberS)
			ok = condOK(f.items[k.Value], aws.ToString(tw.ConditionCheck.ConditionExpression), tw.ConditionCheck.ExpressionAttributeNames)
		case tw.Update != nil:
			k, _ := tw.Update.Key["pk"].(*types.AttributeValueMemberS)
			ok = tw.Update.ConditionExpression == nil || condOK(f.items[k.Value], aws.ToString(tw.Update.ConditionExpression), tw.Update.ExpressionAttributeNames)
		default:
			ok = true
		}
		if ok {
			reasons = append(reasons, types.CancellationReason{})
		} else {
			failed = true
			reasons = append(reasons, types.CancellationReason{Code: aws.String("ConditionalCheckFailed"), Message: aws.String("condition failed")})
		}
	}
	if failed {
		return nil, &types.TransactionCanceledException{CancellationReasons: reasons}
	}
	for _, tw := range in.TransactItems {
		if tw.Update == nil {
			continue
		}
		k, _ := tw.Update.Key["pk"].(*types.AttributeValueMemberS)
		it, ok := f.items[k.Value]
		if !ok {
			it = map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: k.Value}}
			f.items[k.Value] = it
		}
		expr := aws.ToString(tw.Update.UpdateExpression)
		if strings.Contains(expr, "#m") {
			it[tw.Update.ExpressionAttributeNames["#m"]] = tw.Update.ExpressionAttributeValues[":m"]
		}
		if strings.Contains(expr, "#c") {
			it[tw.Update.ExpressionAttributeNames["#c"]] = tw.Update.ExpressionAttributeValues[":c"]
		}
	}
	return &dynamodb.TransactWriteItemsOutput{}, nil
}

func (f *fakeSecretDDB) DeleteItem(_ context.Context, in *dynamodb.DeleteItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.DeleteItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	if err, ok := f.failDelete[k.Value]; ok {
		delete(f.failDelete, k.Value)
		return nil, err
	}
	delete(f.items, k.Value)
	return &dynamodb.DeleteItemOutput{}, nil
}

func seedSecretDDB(pageSize int) *fakeSecretDDB {
	items := map[string]map[string]types.AttributeValue{}
	for _, pk := range []string{"PSECRETS#dp_abc#prj_1", "PSECRETS#dp_abc#prj_2", "PSECRETS#dp_abc1#prj_1",
		"PSECRETS#dp_1#prj_1", "PSECRETS#dp_10#prj_1", "CLUSTER#dp_abc", "ORG#org_1", "PERSON#usr_1"} {
		items[pk] = map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: pk},
			"ct_sec_hf0001": &types.AttributeValueMemberB{Value: []byte("sealed")},
			"key_ct":        &types.AttributeValueMemberB{Value: []byte("key")}}
	}
	return &fakeSecretDDB{items: items, pageSize: pageSize, failDelete: map[string]error{}}
}

func hasKey(f *fakeSecretDDB, pk string) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	_, ok := f.items[pk]
	return ok
}

func TestForgetClusterRemovesOnlyItsProjects(t *testing.T) {
	d := seedSecretDDB(2) // pages of two evaluated keys: several pages, some empty after the filter
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	if err := st.ForgetCluster(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if d.scanCalls < 3 {
		t.Fatalf("scan calls %d, want paging", d.scanCalls)
	}
	for _, in := range d.scanInputs {
		if in.ConsistentRead == nil || !*in.ConsistentRead || *in.ProjectionExpression != "pk" ||
			*in.FilterExpression != "begins_with(pk, :p)" {
			t.Fatalf("scan input %+v", in)
		}
		if got := in.ExpressionAttributeValues[":p"].(*types.AttributeValueMemberS).Value; got != "PSECRETS#dp_abc#" {
			t.Fatalf("filter prefix %q", got)
		}
	}
	for _, gone := range []string{"PSECRETS#dp_abc#prj_1", "PSECRETS#dp_abc#prj_2"} {
		if hasKey(d, gone) {
			t.Fatalf("%s kept", gone)
		}
	}
	for _, kept := range []string{"PSECRETS#dp_abc1#prj_1", "PSECRETS#dp_1#prj_1", "PSECRETS#dp_10#prj_1",
		"CLUSTER#dp_abc", "ORG#org_1", "PERSON#usr_1"} {
		if !hasKey(d, kept) {
			t.Fatalf("%s removed", kept)
		}
	}
	// dp_1 is not dp_10.
	if err := st.ForgetCluster(context.Background(), "dp_1"); err != nil {
		t.Fatal(err)
	}
	if hasKey(d, "PSECRETS#dp_1#prj_1") || !hasKey(d, "PSECRETS#dp_10#prj_1") {
		t.Fatal("dp_1/dp_10 crossed")
	}
}

func TestForgetClusterFailureOnSecondPage(t *testing.T) {
	d := seedSecretDDB(2)
	d.failScanOn = 2
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	if err := st.ForgetCluster(context.Background(), "dp_abc"); err == nil {
		t.Fatal("scan failure not returned")
	}
	if !hasKey(d, "PSECRETS#dp_abc#prj_1") || !hasKey(d, "PSECRETS#dp_abc#prj_2") {
		t.Fatal("a page failed, but keys already went")
	}
	if err := st.ForgetCluster(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if hasKey(d, "PSECRETS#dp_abc#prj_1") || hasKey(d, "PSECRETS#dp_abc#prj_2") {
		t.Fatal("second call did not finish")
	}
}

func TestForgetClusterFailureOnOneDelete(t *testing.T) {
	d := seedSecretDDB(100)
	d.failDelete = map[string]error{"PSECRETS#dp_abc#prj_2": errors.New("delete failed")}
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	if err := st.ForgetCluster(context.Background(), "dp_abc"); err == nil {
		t.Fatal("delete failure not returned")
	}
	if hasKey(d, "PSECRETS#dp_abc#prj_1") || !hasKey(d, "PSECRETS#dp_abc#prj_2") {
		t.Fatal("the failed delete should leave only its own key behind")
	}
	if err := st.ForgetCluster(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if hasKey(d, "PSECRETS#dp_abc#prj_1") || hasKey(d, "PSECRETS#dp_abc#prj_2") {
		t.Fatal("second call did not finish")
	}
}

func TestForgetClusterRefusesABadDataPlane(t *testing.T) {
	d := seedSecretDDB(2)
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	for _, dp := range []string{"", "abc", "dp_ABC", "dp_"} {
		if err := st.ForgetCluster(context.Background(), dp); err == nil {
			t.Errorf("dp %q accepted", dp)
		}
	}
	if d.scanCalls != 0 || len(d.items) != 8 {
		t.Fatalf("bad dp reached the store: %d scans, %d items", d.scanCalls, len(d.items))
	}
}

func TestSaveSecretRefusesAGoneCluster(t *testing.T) {
	d := seedSecretDDB(2)
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	v := "hf_abc"
	meta := projectSecretMeta{ID: "sec_hf0001", Hosts: []string{"huggingface.co"}, Header: "Authorization"}
	if err := st.SaveSecret(context.Background(), "dp_abc", "prj_9", meta, &v); err != nil {
		t.Fatal(err)
	}
	d.items["CLUSTER#dp_abc"]["deleting_at"] = &types.AttributeValueMemberN{Value: "1"}
	if err := st.SaveSecret(context.Background(), "dp_abc", "prj_9", meta, &v); !errors.Is(err, errNoClusterEntry) {
		t.Fatalf("save after the entry went: %v", err)
	}
}

func TestSaveOnSecondReplicaAfterMarkIsRefused(t *testing.T) {
	d := seedSecretDDB(100)
	a := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	b := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	v := "hf_abc"
	meta := projectSecretMeta{ID: "sec_hf0001", Hosts: []string{"huggingface.co"}, Header: "Authorization"}
	if err := b.SaveSecret(context.Background(), "dp_abc", "prj_1", meta, &v); err != nil {
		t.Fatal(err)
	}
	// Replica A marks the Cluster; B's next save is refused, and A's scan finds B's earlier save.
	d.items["CLUSTER#dp_abc"]["deleting_at"] = &types.AttributeValueMemberN{Value: "1"}
	if err := b.SaveSecret(context.Background(), "dp_abc", "prj_1", meta, &v); !errors.Is(err, errNoClusterEntry) {
		t.Fatalf("save after the mark: %v", err)
	}
	if err := a.ForgetCluster(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if hasKey(d, "PSECRETS#dp_abc#prj_1") {
		t.Fatal("the earlier save survived the deletion")
	}
}

func TestSaveSecretRetriesATransactionConflict(t *testing.T) {
	d := seedSecretDDB(100)
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	d.conflictOnce = true
	v := "hf_abc"
	meta := projectSecretMeta{ID: "sec_hf0001", Hosts: []string{"huggingface.co"}, Header: "Authorization"}
	if err := st.SaveSecret(context.Background(), "dp_abc", "prj_1", meta, &v); err != nil {
		t.Fatalf("save after one conflict: %v", err)
	}
	if _, ok := d.items["PSECRETS#dp_abc#prj_1"]["ct_sec_hf0001"]; !ok {
		t.Fatal("no secret saved")
	}
}

func TestSaveSecretMarkedBetweenTriesIsRefused(t *testing.T) {
	d := seedSecretDDB(100)
	// The first transaction conflicts; the mark lands before the retry.
	d.conflictOnce = true
	orig := d
	_ = orig
	st := &awsProjectSecrets{ddb: &markAfterConflict{d: d}, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	v := "hf_abc"
	meta := projectSecretMeta{ID: "sec_hf0001", Hosts: []string{"huggingface.co"}, Header: "Authorization"}
	if err := st.SaveSecret(context.Background(), "dp_abc", "prj_1", meta, &v); !errors.Is(err, errNoClusterEntry) {
		t.Fatalf("save marked between tries: %v", err)
	}
}

// markAfterConflict marks the entry on the first transaction attempt, so the
// retry sees the mark.
type markAfterConflict struct{ d *fakeSecretDDB }

func (m *markAfterConflict) GetItem(ctx context.Context, in *dynamodb.GetItemInput, o ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
	return m.d.GetItem(ctx, in, o...)
}
func (m *markAfterConflict) PutItem(ctx context.Context, in *dynamodb.PutItemInput, o ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error) {
	return m.d.PutItem(ctx, in, o...)
}
func (m *markAfterConflict) UpdateItem(ctx context.Context, in *dynamodb.UpdateItemInput, o ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	return m.d.UpdateItem(ctx, in, o...)
}
func (m *markAfterConflict) DeleteItem(ctx context.Context, in *dynamodb.DeleteItemInput, o ...func(*dynamodb.Options)) (*dynamodb.DeleteItemOutput, error) {
	return m.d.DeleteItem(ctx, in, o...)
}
func (m *markAfterConflict) Scan(ctx context.Context, in *dynamodb.ScanInput, o ...func(*dynamodb.Options)) (*dynamodb.ScanOutput, error) {
	return m.d.Scan(ctx, in, o...)
}
func (m *markAfterConflict) TransactWriteItems(ctx context.Context, in *dynamodb.TransactWriteItemsInput, o ...func(*dynamodb.Options)) (*dynamodb.TransactWriteItemsOutput, error) {
	m.d.mu.Lock()
	_, seen := m.d.items["CLUSTER#dp_abc"]["deleting_at"]
	m.d.mu.Unlock()
	if !seen {
		m.d.items["CLUSTER#dp_abc"]["deleting_at"] = &types.AttributeValueMemberN{Value: "1"}
		m.d.conflictOnce = true
	}
	return m.d.TransactWriteItems(ctx, in, o...)
}

func ccNames(c *types.ConditionCheck) map[string]string {
	if c == nil {
		return nil
	}
	return c.ExpressionAttributeNames
}
func ccVals(c *types.ConditionCheck) map[string]types.AttributeValue {
	if c == nil {
		return nil
	}
	return c.ExpressionAttributeValues
}
func upNames(u *types.Update) map[string]string {
	if u == nil {
		return nil
	}
	return u.ExpressionAttributeNames
}
func upVals(u *types.Update) map[string]types.AttributeValue {
	if u == nil {
		return nil
	}
	return u.ExpressionAttributeValues
}

func TestSaveSecretOtherCancellationCodeIsNotRetried(t *testing.T) {
	d := seedSecretDDB(100)
	d.cancelOnce = "SomeOtherCode"
	st := &awsProjectSecrets{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
	v := "hf_abc"
	meta := projectSecretMeta{ID: "sec_hf0001", Hosts: []string{"huggingface.co"}, Header: "Authorization"}
	err := st.SaveSecret(context.Background(), "dp_abc", "prj_1", meta, &v)
	var tc *types.TransactionCanceledException
	if !errors.As(err, &tc) {
		t.Fatalf("want the cancellation as it came, got %v", err)
	}
	if v := d.items["PSECRETS#dp_abc#prj_1"]["ct_sec_hf0001"].(*types.AttributeValueMemberB).Value; string(v) != "sealed" {
		t.Fatalf("a cancelled save changed the secret: %q", v)
	}
}
