package main

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github-credential-provider/credprovider"
)

const dpHex = "01a26c4eef2d75fdab0a92bbc208e366"

func TestClusterFromActorSPIFFEID(t *testing.T) {
	if dp, ok := clusterFromActorSPIFFEID("spiffe://substrate-actor.local/actor/dp-" + dpHex + "/core"); !ok || dp != "dp_"+dpHex {
		t.Fatalf("core: %q %v", dp, ok)
	}
	for _, id := range []string{
		"spiffe://substrate-actor.local/actor/dp-abc/core",            // not 32 hex digits
		"spiffe://substrate-actor.local/actor/dp-" + dpHex + "x/core", // too long
		"spiffe://substrate-actor.local/actor/dp-" + dpHex + "/core/x",
		"spiffe://cluster.local/actor/dp-" + dpHex + "/core",
		"spiffe://substrate-actor.local/actor/u-jesse/workspace",
	} {
		if dp, ok := clusterFromActorSPIFFEID(id); ok {
			t.Errorf("%q: accepted as %q", id, dp)
		}
	}
}

func TestQuarkCloudTokens(t *testing.T) {
	var calls atomic.Int32
	expires := time.Now().Add(time.Hour)
	cloud := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Method != http.MethodPost || r.Header.Get("Authorization") != "Bearer svc" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		switch r.URL.Path {
		case "/v1/data-planes/dp_" + dpHex + "/github-token":
			_ = json.NewEncoder(w).Encode(map[string]any{"token": "ghs_real", "expires_at": expires, "account": "acme"})
		case "/v1/data-planes/dp_unlinked/github-token":
			w.WriteHeader(http.StatusConflict)
		default:
			w.WriteHeader(http.StatusInternalServerError)
			_, _ = w.Write([]byte(`{"token":"ghs_leak"}`))
		}
	}))
	t.Cleanup(cloud.Close)
	now := time.Now()
	q := newQuarkCloudTokens(cloud.URL+"/", "svc")
	q.now = func() time.Time { return now }
	ctx := context.Background()
	for range 3 {
		if tok, err := q.Access(ctx, "dp_"+dpHex); err != nil || tok != "ghs_real" {
			t.Fatalf("access: %q %v", tok, err)
		}
	}
	if n := calls.Load(); n != 1 {
		t.Fatalf("Quark Cloud asked %d times, want once (cached)", n)
	}
	now = expires.Add(-tokenMargin + time.Second) // near expiry: a fresh one
	_, _ = q.Access(ctx, "dp_"+dpHex)
	if n := calls.Load(); n != 2 {
		t.Fatalf("near expiry: asked %d times", n)
	}
	if _, err := q.Access(ctx, "dp_unlinked"); err != errNotConnected {
		t.Fatalf("unlinked: %v", err)
	}
	if _, err := q.Access(ctx, "dp_broken"); err == nil || err == errNotConnected || strings.Contains(err.Error(), "ghs_leak") {
		t.Fatalf("broken: %v", err)
	}
}

type fakeClusters map[string]string

func (f fakeClusters) Access(_ context.Context, dp string) (string, error) {
	if t, ok := f[dp]; ok {
		return t, nil
	}
	return "", errNotConnected
}

func TestFetchSecretForACluster(t *testing.T) {
	s := &server{tokens: fakeTokens{}, keys: fakeKeys{}, clusters: fakeClusters{"dp_" + dpHex: "ghs_real"}}
	fetch := func(actor, uri string) (string, codes.Code) {
		r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: uri, ActorSpiffeId: actor})
		return string(r.GetOpaqueBytes()), status.Code(err)
	}
	core := "spiffe://substrate-actor.local/actor/dp-" + dpHex + "/core"
	if got, c := fetch(core, uriAPI); c != codes.OK || got != "ghs_real" {
		t.Fatalf("api: %q %v", got, c)
	}
	got, c := fetch(core, uriGitBasic)
	dec, _ := base64.StdEncoding.DecodeString(got)
	if c != codes.OK || string(dec) != "x-access-token:ghs_real" {
		t.Fatalf("git-basic: %q %v", dec, c)
	}
	for _, tc := range []struct {
		actor, uri string
		want       codes.Code
	}{
		{core, uriBob, codes.NotFound},
		{core, uriKiro, codes.NotFound},
		{"spiffe://substrate-actor.local/actor/dp-" + "ffffffffffffffffffffffffffffffff" + "/core", uriAPI, codes.NotFound},
	} {
		if got, c := fetch(tc.actor, tc.uri); c != tc.want || got != "" {
			t.Errorf("%s %s: %q %v, want %v", tc.actor, tc.uri, got, c, tc.want)
		}
	}
	// Without Quark Cloud, a Cluster's actor gets nothing.
	s.clusters = noClusterTokens{}
	if _, c := fetch(core, uriAPI); c != codes.NotFound {
		t.Fatalf("no Quark Cloud: %v", c)
	}
}

func TestOrgAgentKeys(t *testing.T) {
	k := newFakeKMS()
	seal := func(org, kind, key string) []byte {
		out, _ := k.Encrypt(context.Background(), &kms.EncryptInput{Plaintext: []byte(key),
			EncryptionContext: map[string]string{"purpose": "org-agent-key", "org": org, "kind": kind}})
		return out.CiphertextBlob
	}
	db := &itemDDB{items: map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_a":   {"org": &types.AttributeValueMemberS{Value: "org_1"}},
		"CLUSTER#dp_b":   {"org": &types.AttributeValueMemberS{Value: "org_2"}},
		"CLUSTER#dp_new": {},
		"ORG#org_1": {
			"agent_anthropic": &types.AttributeValueMemberB{Value: seal("org_1", "anthropic", "sk-ant-org1")},
			// Copied from another org's item: its context doesn't match, so it doesn't open.
			"agent_bob": &types.AttributeValueMemberB{Value: seal("org_2", "bob", "bob-org2")},
		},
	}}
	now := time.Now()
	a := &ddbOrgAgents{ddb: db, kms: k, table: "t", keyID: "k", now: func() time.Time { return now }}
	ctx := context.Background()
	if key, err := a.Key(ctx, "dp_a", "anthropic"); err != nil || key != "sk-ant-org1" {
		t.Fatalf("anthropic: %q %v", key, err)
	}
	if _, err := a.Key(ctx, "dp_a", "bob"); err == nil || errors.Is(err, errNoOrgAgent) {
		t.Fatalf("another org's ciphertext: %v", err)
	}
	for _, c := range [][2]string{{"dp_a", "kiro"}, {"dp_b", "anthropic"}, {"dp_new", "anthropic"}, {"dp_gone", "anthropic"}} {
		if _, err := a.Key(ctx, c[0], c[1]); !errors.Is(err, errNoOrgAgent) {
			t.Errorf("%v: %v", c, err)
		}
	}
	// Cached for a minute: a removal reaches the egress after that.
	delete(db.items["ORG#org_1"], "agent_anthropic")
	if key, _ := a.Key(ctx, "dp_a", "anthropic"); key != "sk-ant-org1" {
		t.Fatalf("cached: %q", key)
	}
	now = now.Add(orgAgentTTL)
	if _, err := a.Key(ctx, "dp_a", "anthropic"); !errors.Is(err, errNoOrgAgent) {
		t.Fatalf("after the TTL: %v", err)
	}
}

type fakeOrgAgents map[string]string // dp/kind -> key

func (f fakeOrgAgents) Key(_ context.Context, dp, kind string) (string, error) {
	if k, ok := f[dp+"/"+kind]; ok {
		return k, nil
	}
	return "", errNoOrgAgent
}

func TestFetchSecretOrgAgent(t *testing.T) {
	s := &server{tokens: fakeTokens{}, keys: fakeKeys{"bob#jesse": "bob_jesse"}, clusters: fakeClusters{},
		agents: fakeOrgAgents{"dp_" + dpHex + "/anthropic": "sk-ant-org"}}
	fetch := func(actor, uri string) (string, codes.Code) {
		r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: uri, ActorSpiffeId: actor})
		return string(r.GetOpaqueBytes()), status.Code(err)
	}
	core := "spiffe://substrate-actor.local/actor/dp-" + dpHex + "/core"
	if got, c := fetch(core, orgAgentURIPrefix+"anthropic"); c != codes.OK || got != "sk-ant-org" {
		t.Fatalf("anthropic: %q %v", got, c)
	}
	for _, tc := range []struct {
		actor, uri string
		want       codes.Code
	}{
		{core, orgAgentURIPrefix + "bob", codes.NotFound},
		{core, orgAgentURIPrefix + "nope", codes.NotFound},
		// A workspace user never gets an org's key, nor a Cluster a user's.
		{"spiffe://substrate-actor.local/actor/u-jesse/workspace", orgAgentURIPrefix + "anthropic", codes.NotFound},
		{core, uriBob, codes.NotFound},
	} {
		if got, c := fetch(tc.actor, tc.uri); c != tc.want || got != "" {
			t.Errorf("%s %s: %q %v, want %v", tc.actor, tc.uri, got, c, tc.want)
		}
	}
	s.agents = nil
	if _, c := fetch(core, orgAgentURIPrefix+"anthropic"); c != codes.NotFound {
		t.Fatalf("no store: %v", c)
	}
}

// A person's sign-in opens only for a runtime they own, and only with their own context.
func TestPersonAgentKeys(t *testing.T) {
	k := newFakeKMS()
	seal := func(person, kind, key string) []byte {
		out, _ := k.Encrypt(context.Background(), &kms.EncryptInput{Plaintext: []byte(key),
			EncryptionContext: map[string]string{"purpose": "person-agent-key", "person": person, "kind": kind}})
		return out.CiphertextBlob
	}
	db := &itemDDB{items: map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_a":   {"owner": &types.AttributeValueMemberS{Value: "usr_1"}, "org": &types.AttributeValueMemberS{Value: "org_1"}},
		"CLUSTER#dp_new": {},
		"PERSON#usr_1": {
			"agent_claude": &types.AttributeValueMemberB{Value: seal("usr_1", "claude", "sk-ant-oat01-a")},
			"agent_bob":    &types.AttributeValueMemberB{Value: seal("usr_2", "bob", "bob-2")},
		},
		// The org's own key, sealed for the org: a person's lookup never reads it.
		"ORG#org_1": {"agent_kiro": &types.AttributeValueMemberB{Value: seal("org_1", "kiro", "kiro-org")}},
	}}
	now := time.Now()
	a := &ddbOrgAgents{ddb: db, kms: k, table: "t", keyID: "k", now: func() time.Time { return now }, person: true}
	ctx := context.Background()
	if key, err := a.Key(ctx, "dp_a", "claude"); err != nil || key != "sk-ant-oat01-a" {
		t.Fatalf("claude: %q %v", key, err)
	}
	if _, err := a.Key(ctx, "dp_a", "bob"); err == nil || errors.Is(err, errNoOrgAgent) {
		t.Fatalf("another person's ciphertext: %v", err)
	}
	for _, c := range [][2]string{{"dp_a", "kiro"}, {"dp_new", "claude"}, {"dp_gone", "claude"}} {
		if _, err := a.Key(ctx, c[0], c[1]); !errors.Is(err, errNoOrgAgent) {
			t.Errorf("%v: %v", c, err)
		}
	}
}

func TestFetchSecretPersonAgent(t *testing.T) {
	s := &server{tokens: fakeTokens{}, keys: fakeKeys{}, clusters: fakeClusters{},
		people: fakeOrgAgents{"dp_" + dpHex + "/claude": "sk-ant-oat01-p"}}
	fetch := func(actor, uri string) (string, codes.Code) {
		r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: uri, ActorSpiffeId: actor})
		return string(r.GetOpaqueBytes()), status.Code(err)
	}
	for _, actor := range []string{"core", "worker-1"} {
		if got, c := fetch("spiffe://substrate-actor.local/actor/dp-"+dpHex+"/"+actor, personAgentURIPrefix+"claude"); c != codes.OK || got != "sk-ant-oat01-p" {
			t.Fatalf("%s: %q %v", actor, got, c)
		}
	}
	core := "spiffe://substrate-actor.local/actor/dp-" + dpHex + "/core"
	for _, tc := range []struct{ actor, uri string }{
		{core, personAgentURIPrefix + "kiro"},
		{core, personAgentURIPrefix + "anthropic"},
		{"spiffe://substrate-actor.local/actor/u-jesse/workspace", personAgentURIPrefix + "claude"},
	} {
		if _, c := fetch(tc.actor, tc.uri); c != codes.NotFound {
			t.Errorf("%v: %v", tc, c)
		}
	}
	s.people = nil
	if _, c := fetch(core, personAgentURIPrefix+"claude"); c != codes.NotFound {
		t.Fatalf("no store: %v", c)
	}
}

type fakeOwners map[string]string // dp -> owner

func (f fakeOwners) Owner(_ context.Context, dp string) (string, error) {
	if dp == "dp_broken" {
		return "", errors.New("dynamodb down")
	}
	return f[dp], nil
}

// A runtime acts as its owner on GitHub when they keep a sign-in here, and as its org's installation otherwise.
func TestFetchSecretOwnerGitHub(t *testing.T) {
	dp, other := "dp_"+dpHex, "dp_ffffffffffffffffffffffffffffffff"
	s := &server{tokens: fakeTokens{}, keys: fakeKeys{},
		clusters:    fakeClusters{dp: "ghs_install", other: "ghs_other"},
		owners:      fakeOwners{dp: "usr_1", other: "usr_2"},
		ownerTokens: fakeTokens{"usr_1": "ghu_owner"}}
	fetch := func(hexid, uri string) (string, codes.Code) {
		r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: uri,
			ActorSpiffeId: "spiffe://substrate-actor.local/actor/dp-" + hexid + "/core"})
		return string(r.GetOpaqueBytes()), status.Code(err)
	}
	if got, c := fetch(dpHex, uriAPI); c != codes.OK || got != "ghu_owner" {
		t.Fatalf("owner api: %q %v", got, c)
	}
	got, c := fetch(dpHex, uriGitBasic)
	if dec, _ := base64.StdEncoding.DecodeString(got); c != codes.OK || string(dec) != "x-access-token:ghu_owner" {
		t.Fatalf("owner git-basic: %q %v", dec, c)
	}
	// usr_2 keeps no sign-in: the installation.
	if got, c := fetch(strings.Repeat("f", 32), uriAPI); c != codes.OK || got != "ghs_other" {
		t.Fatalf("fallback: %q %v", got, c)
	}
	// A token store that fails falls back too, and so does an expired sign-in.
	s.ownerTokens = fakeTokens{"usr_1": "ghu_owner", "broken": ""}
	s.owners = fakeOwners{dp: "broken"}
	if got, c := fetch(dpHex, uriAPI); c != codes.OK || got != "ghs_install" {
		t.Fatalf("broken store: %q %v", got, c)
	}
	s.ownerTokens = reauthTokens{}
	if got, c := fetch(dpHex, uriAPI); c != codes.OK || got != "ghs_install" {
		t.Fatalf("reauth: %q %v", got, c)
	}
	// Neither: nothing.
	s.clusters = fakeClusters{}
	if _, c := fetch(dpHex, uriAPI); c != codes.NotFound {
		t.Fatalf("neither: %v", c)
	}
}

type reauthTokens struct{}

func (reauthTokens) Access(context.Context, string) (string, error) { return "", errReauth }

func TestClusterOwner(t *testing.T) {
	db := &itemDDB{items: map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_a": {"owner": &types.AttributeValueMemberS{Value: "usr_1"}},
		"CLUSTER#dp_b": {},
	}}
	a := &ddbOrgAgents{ddb: db, table: "t", now: time.Now, person: true}
	for dp, want := range map[string]string{"dp_a": "usr_1", "dp_b": "", "dp_gone": ""} {
		if got, err := a.Owner(context.Background(), dp); err != nil || got != want {
			t.Errorf("%s: %q %v", dp, got, err)
		}
	}
}

// A project's secret opens only for a worker host pinned to that project, sealed for that runtime, project and secret.
func TestProjectSecretValues(t *testing.T) {
	k := newFakeKMS()
	seal := func(dp, project, id, v string) []byte {
		out, _ := k.Encrypt(context.Background(), &kms.EncryptInput{Plaintext: []byte(v),
			EncryptionContext: projectSecretContext(dp, project, id)})
		return out.CiphertextBlob
	}
	s := func(v string) types.AttributeValue { return &types.AttributeValueMemberS{Value: v} }
	db := &itemDDB{items: map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_a": {"machine_p1": s("prj_1"), "machine_p2": s("prj_2"), "machine_w1": s("")},
		"PSECRETS#dp_a#prj_1": {
			"ct_sec_hf0001": &types.AttributeValueMemberB{Value: seal("dp_a", "prj_1", "sec_hf0001", "hf_one")},
			// Copied from project 2's item: its context doesn't match, so it doesn't open.
			"ct_sec_hf0002": &types.AttributeValueMemberB{Value: seal("dp_a", "prj_2", "sec_hf0002", "hf_two")},
		},
		"PSECRETS#dp_a#prj_2": {
			"ct_sec_hf0002": &types.AttributeValueMemberB{Value: seal("dp_a", "prj_2", "sec_hf0002", "hf_two")},
		},
	}}
	now := time.Now()
	p := &ddbProjectSecrets{ddb: db, kms: k, table: "t", keyID: "k", now: func() time.Time { return now }}
	ctx := context.Background()
	if v, err := p.Value(ctx, "dp_a", "p1", "sec_hf0001"); err != nil || v != "hf_one" {
		t.Fatalf("p1: %q %v", v, err)
	}
	if v, err := p.Value(ctx, "dp_a", "p2", "sec_hf0002"); err != nil || v != "hf_two" {
		t.Fatalf("p2: %q %v", v, err)
	}
	if _, err := p.Value(ctx, "dp_a", "p1", "sec_hf0002"); err == nil || errors.Is(err, errNoProjectSecret) {
		t.Fatalf("another project's ciphertext: %v", err)
	}
	for _, c := range [][2]string{
		{"p2", "sec_hf0001"}, // another project's secret
		{"w1", "sec_hf0001"}, // a host for any project
		{"zz", "sec_hf0001"}, // no such host
	} {
		if _, err := p.Value(ctx, "dp_a", c[0], c[1]); !errors.Is(err, errNoProjectSecret) {
			t.Errorf("%v: %v", c, err)
		}
	}
	if _, err := p.Value(ctx, "dp_b", "p1", "sec_hf0001"); !errors.Is(err, errNoProjectSecret) {
		t.Errorf("another runtime: %v", err)
	}
	// Cached for a minute: a removal reaches the egress after that.
	delete(db.items["PSECRETS#dp_a#prj_1"], "ct_sec_hf0001")
	if v, _ := p.Value(ctx, "dp_a", "p1", "sec_hf0001"); v != "hf_one" {
		t.Fatalf("cached: %q", v)
	}
	now = now.Add(orgAgentTTL)
	if _, err := p.Value(ctx, "dp_a", "p1", "sec_hf0001"); !errors.Is(err, errNoProjectSecret) {
		t.Fatalf("after the TTL: %v", err)
	}
}

type fakeProjectSecrets map[string]string // dp/machine/id -> value

func (f fakeProjectSecrets) Value(_ context.Context, dp, machine, id string) (string, error) {
	if v, ok := f[dp+"/"+machine+"/"+id]; ok {
		return v, nil
	}
	if machine == "broken" {
		return "", errors.New("ddb down")
	}
	return "", errNoProjectSecret
}

func TestFetchSecretProjectSecret(t *testing.T) {
	dp := "dp_" + dpHex
	s := &server{tokens: fakeTokens{}, keys: fakeKeys{}, clusters: fakeClusters{},
		secrets: fakeProjectSecrets{dp + "/p1/sec_hf0001": "hf_one"}}
	fetch := func(actor, uri string) (string, codes.Code) {
		r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: uri, ActorSpiffeId: actor})
		return string(r.GetOpaqueBytes()), status.Code(err)
	}
	actor := func(name string) string { return "spiffe://substrate-actor.local/actor/dp-" + dpHex + "/" + name }
	if got, c := fetch(actor("w-p1"), projectSecretURIPrefix+"sec_hf0001"); c != codes.OK || got != "hf_one" {
		t.Fatalf("pinned host: %q %v", got, c)
	}
	for _, tc := range []struct {
		actor, uri string
		want       codes.Code
	}{
		// The core runs every project: never a project's secret.
		{actor("core"), projectSecretURIPrefix + "sec_hf0001", codes.PermissionDenied},
		{actor("w-"), projectSecretURIPrefix + "sec_hf0001", codes.PermissionDenied},
		{actor("w-w1"), projectSecretURIPrefix + "sec_hf0001", codes.NotFound},
		{actor("w-p1"), projectSecretURIPrefix + "sec_nope00", codes.NotFound},
		{actor("w-p1"), projectSecretURIPrefix + "../sec_hf0001", codes.NotFound},
		{actor("w-broken"), projectSecretURIPrefix + "sec_hf0001", codes.Unavailable},
		// A workspace user never gets a project's secret.
		{"spiffe://substrate-actor.local/actor/u-jesse/workspace", projectSecretURIPrefix + "sec_hf0001", codes.NotFound},
	} {
		if got, c := fetch(tc.actor, tc.uri); c != tc.want || got != "" {
			t.Errorf("%s %s: %q %v, want %v", tc.actor, tc.uri, got, c, tc.want)
		}
	}
	s.secrets = nil
	if _, c := fetch(actor("w-p1"), projectSecretURIPrefix+"sec_hf0001"); c != codes.NotFound {
		t.Fatalf("no store: %v", c)
	}
}
