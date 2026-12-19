package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

// A Builder ID sign-in refreshes at AWS SSO OIDC with the client it carries, keeps that client in the new refresh
// value, and a refused refresh asks the person to sign in again.
func TestKiroSSORefresh(t *testing.T) {
	var got map[string]string
	answer := func(w http.ResponseWriter) {
		_, _ = io.WriteString(w, `{"accessToken":"aoa-2","refreshToken":"aor-2","expiresIn":3600,"tokenType":"Bearer"}`)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/token" {
			http.NotFound(w, r)
			return
		}
		_ = json.NewDecoder(r.Body).Decode(&got)
		if got["refreshToken"] == "dead" {
			w.WriteHeader(http.StatusBadRequest)
			_, _ = io.WriteString(w, `{"error":"invalid_grant"}`)
			return
		}
		answer(w)
	}))
	defer srv.Close()
	o := &awsOIDC{base: srv.URL, client: srv.Client()}
	sealed, _ := json.Marshal(kiroRefresh{RefreshToken: "aor-1", ClientID: "cid", ClientSecret: "cs", Region: "us-east-1"})
	p, err := o.Refresh(context.Background(), string(sealed))
	if err != nil {
		t.Fatal(err)
	}
	if got["grantType"] != "refresh_token" || got["refreshToken"] != "aor-1" || got["clientId"] != "cid" || got["clientSecret"] != "cs" {
		t.Fatalf("asked %v", got)
	}
	var next kiroRefresh
	if p.Access != "aoa-2" || p.AccessExpiresIn != time.Hour || json.Unmarshal([]byte(p.Refresh), &next) != nil ||
		next != (kiroRefresh{RefreshToken: "aor-2", ClientID: "cid", ClientSecret: "cs", Region: "us-east-1"}) {
		t.Fatalf("got %+v", p)
	}
	dead, _ := json.Marshal(kiroRefresh{RefreshToken: "dead", ClientID: "cid", ClientSecret: "cs", Region: "us-east-1"})
	if _, err := o.Refresh(context.Background(), string(dead)); !errors.Is(err, errBadRefresh) {
		t.Fatalf("refused: %v", err)
	}
	// A value that is no Builder ID sign-in, or names no region, never reaches a host.
	for _, bad := range []string{"not json", `{"refresh_token":"r","client_id":"c","region":"evil.com/x"}`} {
		if _, err := o.Refresh(context.Background(), bad); !errors.Is(err, errBadRefresh) {
			t.Errorf("%s: %v", bad, err)
		}
	}
	// AWS keeping the refresh token as it is.
	p, err = parseKiroRefresh(200, []byte(`{"accessToken":"a","expiresIn":60}`), kiroRefresh{RefreshToken: "keep", ClientID: "c", Region: "us-east-1"})
	if err != nil || json.Unmarshal([]byte(p.Refresh), &next) != nil || next.RefreshToken != "keep" {
		t.Fatalf("%v %+v", err, p)
	}
}
