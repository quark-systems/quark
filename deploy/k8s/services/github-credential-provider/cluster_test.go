package main

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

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
