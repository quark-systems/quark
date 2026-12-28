package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

const (
	// Test only: kid "test1", seed bytes 0..31. Never a real key.
	identityTestSecret = "test1.AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
	identityTestPub    = "A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg"
	// Golden note for iss=https://id.example, sub=sub_9, aud=ws_1, iat=nbf=1800000000, exp=+60,
	// jti=01a2bb0fc1137452aeeaa4971e0f738a, name=Ada, email=ada@example.com (verified). The same string
	// is asserted in crates/quark-auth/src/token.rs, so Go and Rust agree byte for byte.
	identityGolden = "eyJhbGciOiJFZERTQSIsInR5cCI6InF1YXJrLWdhdGV3YXktaWRlbnRpdHkiLCJraWQiOiJ0ZXN0MSJ9.eyJpc3MiOiJodHRwczovL2lkLmV4YW1wbGUiLCJzdWIiOiJzdWJfOSIsImF1ZCI6IndzXzEiLCJpYXQiOjE4MDAwMDAwMDAsIm5iZiI6MTgwMDAwMDAwMCwiZXhwIjoxODAwMDAwMDYwLCJqdGkiOiIwMWEyYmIwZmMxMTM3NDUyYWVlYWE0OTcxZTBmNzM4YSIsImtpbmQiOiJnYXRld2F5IiwibmFtZSI6IkFkYSIsImVtYWlsIjoiYWRhQGV4YW1wbGUuY29tIn0.7X2Zrv4sjHH0C1hnaGELixZTkxVxx7k4aONn9Yjo3uoxrYjB0HCyxl5sih8vTPuRCoIjojIO4v7AjXMLFnuwAw"
)

func testIdentitySigner(t *testing.T) *gatewayIdentitySigner {
	t.Helper()
	s, err := parseGatewayIdentitySigner(identityTestSecret)
	if err != nil {
		t.Fatal(err)
	}
	s.now = func() time.Time { return time.Unix(1800000000, 0) }
	s.jti = func() string { return "01a2bb0fc1137452aeeaa4971e0f738a" }
	return s
}

func decodeClaims(t *testing.T, note string) gatewayIdentityClaims {
	t.Helper()
	parts := strings.Split(note, ".")
	if len(parts) != 3 {
		t.Fatalf("note has %d parts", len(parts))
	}
	raw, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		t.Fatal(err)
	}
	var c gatewayIdentityClaims
	if err := json.Unmarshal(raw, &c); err != nil {
		t.Fatal(err)
	}
	return c
}

func TestGatewayIdentityGoldenVector(t *testing.T) {
	note, err := testIdentitySigner(t).issue(verifiedToken{
		Issuer: "https://id.example", Sub: "sub_9", Name: "Ada", Email: "ada@example.com", EmailVerified: true,
	}, "ws_1")
	if err != nil {
		t.Fatal(err)
	}
	if note != identityGolden {
		t.Fatalf("note =\n%s\nwant\n%s", note, identityGolden)
	}
}

func TestGatewayIdentityFields(t *testing.T) {
	s := testIdentitySigner(t)
	// Unverified email is left out; subject and issuer are verbatim.
	note, err := s.issue(verifiedToken{
		Issuer: "https://id.example/", Sub: "perm-123", Name: "", Email: "ada@example.com", EmailVerified: false,
	}, "ws_2#extra")
	if err != nil {
		t.Fatal(err)
	}
	c := decodeClaims(t, note)
	if c.Iss != "https://id.example/" || c.Sub != "perm-123" || c.Aud != "ws_2#extra" || c.Kind != "gateway" ||
		c.Name != "" || c.Email != "" || c.Exp-c.Iat != 60 || c.Nbf != c.Iat {
		t.Errorf("claims = %+v", c)
	}
	if _, err := s.issue(verifiedToken{Sub: "x"}, ""); err == nil {
		t.Error("empty workspace must not sign")
	}
	if _, err := s.issue(verifiedToken{}, "ws_1"); err == nil {
		t.Error("empty subject must not sign")
	}
}

func TestParseGatewayIdentitySigner(t *testing.T) {
	if _, err := parseGatewayIdentitySigner(""); err == nil {
		t.Error("empty secret must fail")
	}
	if _, err := parseGatewayIdentitySigner("no-dot"); err == nil {
		t.Error("no dot must fail")
	}
	if _, err := parseGatewayIdentitySigner("k.AAAA"); err == nil {
		t.Error("short seed must fail")
	}
	if _, err := parseGatewayIdentitySigner("bad kid.AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"); err == nil {
		t.Error("kid with a space must fail")
	}
	s, err := parseGatewayIdentitySigner(identityTestSecret)
	if err != nil {
		t.Fatal(err)
	}
	if s.kid != "test1" {
		t.Errorf("kid = %q", s.kid)
	}
	pub, ok := s.key.Public().(ed25519.PublicKey)
	if !ok || base64.RawURLEncoding.EncodeToString(pub) != identityTestPub {
		t.Errorf("public key mismatch")
	}
}

func TestStripIdentityHeaders(t *testing.T) {
	h := http.Header{}
	h.Set("X-Quark-Gateway-Identity", "client")
	h["x-quark-gateway-identity"] = []string{"client"}
	h.Set("X-Quark-Gateway-Other", "client")
	h.Set("X-Gateway-Identity", "client")
	h.Set("X-Forwarded-Identity", "client")
	h.Set("X-Other", "client")
	h.Set("X-Request-Id", "keep")
	stripIdentityHeaders(h)
	for k := range h {
		if k != "X-Request-Id" && k != "X-Other" {
			t.Errorf("header %s survived", k)
		}
	}
	if h.Get("X-Other") != "client" {
		t.Error("unrelated header dropped")
	}
}

func TestGatewayIdentityName(t *testing.T) {
	if got := gatewayIdentityName(&workspace{User: "jane"}); got != "jane" {
		t.Errorf("main: %q", got)
	}
	if got := gatewayIdentityName(&workspace{User: "jane", Name: "labs"}); got != "jane#labs" {
		t.Errorf("extra: %q", got)
	}
}

func TestConfirmIdentityPushesOnceAndRetriesAfterFailure(t *testing.T) {
	prov := &fakeProv{identityErr: errors.New("actor down")}
	g := newGateway("X-Forwarded-Email", newMemRegistry(nil), prov, 8080, nil)
	ws := &workspace{User: "jane", Ref: actorRef{"u-jane", "jane"}}
	if err := g.confirmIdentity(context.Background(), ws); err == nil {
		t.Fatal("failed push must be reported")
	}
	prov.identityErr = nil
	if err := g.confirmIdentity(context.Background(), ws); err != nil {
		t.Fatal(err)
	}
	if err := g.confirmIdentity(context.Background(), ws); err != nil {
		t.Fatal(err)
	}
	if len(prov.identities) != 1 || prov.identities[0] != "u-jane jane jane" {
		t.Fatalf("pushes = %v, want one", prov.identities)
	}
	// A different actor ref (migration) pushes again; an extra workspace is keyed separately.
	ws.Ref = actorRef{"u-jane", "jane-new"}
	if err := g.confirmIdentity(context.Background(), ws); err != nil {
		t.Fatal(err)
	}
	extra := &workspace{User: "jane", Name: "labs", Ref: actorRef{"u-jane", "labs"}}
	if err := g.confirmIdentity(context.Background(), extra); err != nil {
		t.Fatal(err)
	}
	if len(prov.identities) != 3 || prov.identities[2] != "u-jane labs jane#labs" {
		t.Fatalf("pushes = %v, want three including the extra", prov.identities)
	}
}

func TestConfirmIdentityToleratesLegacyImages(t *testing.T) {
	prov := &fakeProv{identityNotFound: true}
	g := newGateway("X-Forwarded-Email", newMemRegistry(nil), prov, 8080, nil)
	ws := &workspace{User: "jane", Ref: actorRef{"u-jane", "jane"}}
	if err := g.confirmIdentity(context.Background(), ws); err != nil {
		t.Fatalf("legacy image must not hold requests: %v", err)
	}
	if len(prov.identities) != 0 {
		t.Fatalf("legacy push recorded: %v", prov.identities)
	}
	// Within the remembered window the same actor is not pushed again...
	if err := g.confirmIdentity(context.Background(), ws); err != nil {
		t.Fatal(err)
	}
	// ...but once the window lapses, the SAME actor ref is re-checked: a
	// migration repoints the same actor at a new image, and the new image
	// has the endpoint. (A new ref also re-checks, covered above.)
	now := time.Now()
	g.now = func() time.Time { return now.Add(2 * g.identityUnsupportedTTL) }
	prov.identityNotFound = false
	if err := g.confirmIdentity(context.Background(), ws); err != nil {
		t.Fatal(err)
	}
	if len(prov.identities) != 1 {
		t.Fatalf("pushes = %v, want one after the image upgrade on the same actor", prov.identities)
	}
}

func TestPushGatewayIdentitySigningOffPushesNothing(t *testing.T) {
	prov := &fakeProv{}
	g := newGateway("X-Forwarded-Email", newMemRegistry(nil), prov, 8080, nil)
	g.pushGatewayIdentity(context.Background(), &workspace{User: "jane", Ref: actorRef{"u-jane", "jane"}})
	if len(prov.identities) != 0 {
		t.Fatalf("signing off must push nothing, got %v", prov.identities)
	}
}

// identityStack is startStack with a gateway the test can configure (id token
// check, signer) before it serves, and a fakeProv it can observe.
func identityStack(t *testing.T, upstream http.Handler, prov *fakeProv, configure func(*gateway)) (*gateway, *httptest.Server, *memRegistry) {
	t.Helper()
	srv := &http.Server{Handler: upstream}
	fr := startFakeRouter(t, func(c net.Conn) {
		ln := &oneConnListener{c: c, done: make(chan struct{})}
		_ = srv.Serve(ln)
	})
	reg := newMemRegistry(map[string]string{"jane@example.org": "jane"})
	g := newGateway("X-Forwarded-Email", reg, prov, 8080, fr.dialer)
	if configure != nil {
		configure(g)
	}
	gw := httptest.NewServer(g)
	t.Cleanup(gw.Close)
	return g, gw, reg
}

func identityDo(t *testing.T, gw *httptest.Server, path, auth string, headers map[string]string) *http.Response {
	t.Helper()
	req, _ := http.NewRequest(http.MethodGet, gw.URL+path, nil)
	req.Header.Set("X-Forwarded-Email", "jane@example.org")
	req.Header.Set("Cookie", noticeCookie+"="+noticeVersion)
	if auth != "" {
		req.Header.Set("Authorization", auth)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = io.Copy(io.Discard, resp.Body)
	_ = resp.Body.Close()
	return resp
}

func TestServeHTTPIssuesExactlyOneNoteAndStripsClientCopies(t *testing.T) {
	var seen http.Header
	prov := &fakeProv{}
	now := time.Now().Truncate(time.Second)
	s := newTestSigner(t)
	signer := testIdentitySigner(t)
	_, gw, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen = r.Header.Clone()
		_, _ = io.WriteString(w, "ok")
	}), prov, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = signer
	})
	// Token claims carry name and a verified email.
	tok := "Bearer " + s.sign(t, claims(now, func(c map[string]any) {
		c["name"] = "Jane"
		c["email_verified"] = true
	}))
	resp := identityDo(t, gw, "/v1/projects", tok, map[string]string{
		"X-Quark-Gateway-Identity": "client-copy",
		"x-quark-gateway-identity": "client-copy",
		"X-Quark-Gateway-Other":    "client-copy",
		"X-Gateway-Identity":       "client-copy",
		"X-Forwarded-Identity":     "client-copy",
	})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status %d", resp.StatusCode)
	}
	vals := seen.Values(gatewayIdentityHeader)
	if len(vals) != 1 {
		t.Fatalf("upstream saw %d identity headers, want exactly one: %v", len(vals), vals)
	}
	for k := range seen {
		lk := strings.ToLower(k)
		if (lk == gatewayIdentityHeaderLower || strings.HasPrefix(lk, "x-quark-gateway-") ||
			strings.HasPrefix(lk, "x-gateway-identity") || lk == "x-forwarded-identity") && k != gatewayIdentityHeader {
			t.Errorf("client copy survived as %s", k)
		}
	}
	c := decodeClaims(t, vals[0])
	if c.Aud != "jane" || c.Sub != "u1" || c.Iss != testIssuer || c.Name != "Jane" || c.Email != "jane@example.org" || c.Kind != "gateway" {
		t.Errorf("note claims = %+v", c)
	}
	if seen.Get("Authorization") != "" {
		t.Error("ID token reached the workspace")
	}
}

func TestServeHTTPNoteForExtraWorkspace(t *testing.T) {
	var seen http.Header
	now := time.Now().Truncate(time.Second)
	s := newTestSigner(t)
	_, gw, reg := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen = r.Header.Clone()
		_, _ = io.WriteString(w, "ok")
	}), &fakeProv{}, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = testIdentitySigner(t)
	})
	owner, _ := reg.Lookup(context.Background(), "jane@example.org")
	if _, err := reg.ClaimExtra(context.Background(), owner, "labs", "base"); err != nil {
		t.Fatal(err)
	}
	if err := reg.SetExtraStatus(context.Background(), "jane", "labs", statusReady, ""); err != nil {
		t.Fatal(err)
	}
	resp := identityDo(t, gw, "/v1/projects", "Bearer "+s.sign(t, claims(now, nil)), map[string]string{
		"Cookie":             noticeCookie + "=" + noticeVersion + "; " + extraCookie + "=labs",
		"X-Forwarded-Groups": "quark8s_admins",
	})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status %d", resp.StatusCode)
	}
	vals := seen.Values(gatewayIdentityHeader)
	if len(vals) != 1 {
		t.Fatalf("upstream saw %d identity headers", len(vals))
	}
	if c := decodeClaims(t, vals[0]); c.Aud != "jane#labs" {
		t.Errorf("extra note aud = %q, want jane#labs", c.Aud)
	}
}

func TestServeHTTPNoNoteWhenShadowOrNoKey(t *testing.T) {
	for _, enforce := range []bool{false, true} {
		var seen http.Header
		now := time.Now().Truncate(time.Second)
		s := newTestSigner(t)
		_, gw, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			seen = r.Header.Clone()
			_, _ = io.WriteString(w, "ok")
		}), &fakeProv{}, func(g *gateway) {
			g.idToken = s.check(enforce, 0, now)
			// No signer: enforce=true with no key, or shadow mode.
		})
		resp := identityDo(t, gw, "/v1/projects", "Bearer "+s.sign(t, claims(now, nil)),
			map[string]string{"X-Quark-Gateway-Identity": "client-copy", "X-Forwarded-Identity": "client-copy"})
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("enforce=%v status %d", enforce, resp.StatusCode)
		}
		if v := seen.Values(gatewayIdentityHeader); len(v) != 0 {
			t.Errorf("enforce=%v: client copy reached upstream: %v", enforce, v)
		}
	}
}

func TestServeHTTPStripsClientNotesOnUpgradeAndEventStream(t *testing.T) {
	now := time.Now().Truncate(time.Second)
	s := newTestSigner(t)
	auth := "Bearer " + s.sign(t, claims(now, nil))
	// With a signer: exactly one note, for the right workspace, and the
	// client's copies gone — on a WebSocket upgrade and an event stream.
	// Without one (shadow): no note at all, and the client copy still gone.
	for _, withSigner := range []bool{true, false} {
		var seen http.Header
		_, gw, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			seen = r.Header.Clone()
			_, _ = io.WriteString(w, "ok")
		}), &fakeProv{}, func(g *gateway) {
			g.idToken = s.check(true, 0, now)
			if withSigner {
				g.identity = testIdentitySigner(t)
			}
		})
		for _, tc := range []struct {
			name    string
			path    string
			headers map[string]string
		}{
			{"upgrade", "/ws", map[string]string{
				"Upgrade": "websocket", "Connection": "Upgrade", "X-Quark-Gateway-Identity": "client-copy",
				"X-Forwarded-Identity": "client-copy"}},
			{"events", "/v1/events", map[string]string{
				"Accept": "text/event-stream", "X-Quark-Gateway-Identity": "client-copy",
				"x-quark-gateway-identity": "client-copy"}},
		} {
			resp := identityDo(t, gw, tc.path, auth, tc.headers)
			if resp.StatusCode != http.StatusOK {
				t.Fatalf("signer=%v %s: status %d", withSigner, tc.name, resp.StatusCode)
			}
			vals := seen.Values(gatewayIdentityHeader)
			if !withSigner {
				if len(vals) != 0 {
					t.Errorf("signer=%v %s: client copy reached upstream: %v", withSigner, tc.name, vals)
				}
				continue
			}
			if len(vals) != 1 {
				t.Fatalf("signer=%v %s: upstream saw %d identity headers, want exactly one: %v",
					withSigner, tc.name, len(vals), vals)
			}
			if c := decodeClaims(t, vals[0]); c.Aud != "jane" || c.Sub != "u1" || c.Kind != "gateway" {
				t.Errorf("signer=%v %s: note claims = %+v", withSigner, tc.name, c)
			}
			if got := seen.Get("X-Forwarded-Identity"); got != "" {
				t.Errorf("signer=%v %s: forwarded identity copy survived: %q", withSigner, tc.name, got)
			}
		}
	}
}

func TestServeHTTPFailedPushThenGoodOne(t *testing.T) {
	var hits int
	prov := &fakeProv{identityErr: errors.New("actor down")}
	now := time.Now().Truncate(time.Second)
	s := newTestSigner(t)
	_, gw, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits++
		_, _ = io.WriteString(w, "ok")
	}), prov, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = testIdentitySigner(t)
	})
	auth := "Bearer " + s.sign(t, claims(now, nil))
	if resp := identityDo(t, gw, "/v1/projects", auth, nil); resp.StatusCode == http.StatusOK || hits != 0 {
		t.Fatalf("failed push must hold the request: %d hits %d", resp.StatusCode, hits)
	}
	prov.identityErr = nil
	if resp := identityDo(t, gw, "/v1/projects", auth, nil); resp.StatusCode != http.StatusOK || hits != 1 {
		t.Fatalf("good push: %d hits %d", resp.StatusCode, hits)
	}
}

// captureLogs swaps slog's default handler for a buffer for the test.
// slog's default is process-wide; tests using it must not run in parallel.
func captureLogs(t *testing.T) *bytes.Buffer {
	t.Helper()
	var buf bytes.Buffer
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.NewTextHandler(&buf, nil)))
	t.Cleanup(func() { slog.SetDefault(prev) })
	return &buf
}

func TestServeHTTPLogsNoNoteKeyOrToken(t *testing.T) {
	now := time.Now().Truncate(time.Second)
	s := newTestSigner(t)
	tok := s.sign(t, claims(now, func(c map[string]any) {
		c["name"] = "Jane"
		c["email_verified"] = true
	}))
	auth := "Bearer " + tok

	// Success: the upstream records the real note; the log must contain
	// neither it, nor the signing key, nor the ID token.
	var seen http.Header
	prov := &fakeProv{}
	buf := captureLogs(t)
	_, gw, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen = r.Header.Clone()
		_, _ = io.WriteString(w, "ok")
	}), prov, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = testIdentitySigner(t)
	})
	if resp := identityDo(t, gw, "/v1/projects", auth, nil); resp.StatusCode != http.StatusOK {
		t.Fatalf("success: %d", resp.StatusCode)
	}
	vals := seen.Values(gatewayIdentityHeader)
	if len(vals) != 1 {
		t.Fatalf("upstream saw %d notes", len(vals))
	}
	for _, secret := range []string{vals[0], identityTestSecret, identityTestPub, tok} {
		if strings.Contains(buf.String(), secret) {
			t.Errorf("log contains a secret (%d chars):\n%s", len(secret), buf.String())
		}
	}

	// Failed push: exactly one "gateway identity push" line, with the
	// status only — not the provider's error text. Fresh stack: the first
	// one already confirmed the push.
	prov2 := &fakeProv{identityErr: errors.New("actor down")}
	_, gwFail, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, "ok")
	}), prov2, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = testIdentitySigner(t)
	})
	buf.Reset()
	if resp := identityDo(t, gwFail, "/v1/projects", auth, nil); resp.StatusCode == http.StatusOK {
		t.Fatal("failed push must hold the request")
	}
	if n := strings.Count(buf.String(), "gateway identity push"); n != 1 {
		t.Errorf("failed push logged %d times, want 1:\n%s", n, buf.String())
	}
	if strings.Contains(buf.String(), "actor down") {
		t.Errorf("log carries the provider error text:\n%s", buf.String())
	}

	// Failed note issue: the Rewrite log carries a fixed word only.
	signer := testIdentitySigner(t)
	signer.issueErr = errors.New("boom")
	_, gw2, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, "ok")
	}), &fakeProv{}, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = signer
	})
	buf.Reset()
	if resp := identityDo(t, gw2, "/v1/projects", auth, nil); resp.StatusCode != http.StatusOK {
		t.Fatalf("issue failure still proxies: %d", resp.StatusCode)
	}
	if !strings.Contains(buf.String(), "gateway identity note") || strings.Contains(buf.String(), "boom") ||
		strings.Contains(buf.String(), identityTestSecret) || strings.Contains(buf.String(), tok) {
		t.Errorf("issue-failure log wrong:\n%s", buf.String())
	}

	// Failed ID token check: the log names the person (expected, restored
	// in C) but never the token itself.
	buf.Reset()
	_, gw3, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, "ok")
	}), &fakeProv{}, func(g *gateway) { g.idToken = s.check(true, 0, now) })
	if resp := identityDo(t, gw3, "/v1/projects", "Bearer forged-token-value", nil); resp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("bad token: %d", resp.StatusCode)
	}
	if !strings.Contains(buf.String(), "id token check failed") || !strings.Contains(buf.String(), "jane@example.org") {
		t.Errorf("failure log missing reason/email:\n%s", buf.String())
	}
	if strings.Contains(buf.String(), "forged-token-value") {
		t.Errorf("log contains the ID token:\n%s", buf.String())
	}
}

func TestServeHTTPNotConfiguredHeaderForgetsConfirmation(t *testing.T) {
	var first bool
	prov := &fakeProv{}
	now := time.Now().Truncate(time.Second)
	s := newTestSigner(t)
	_, gw, _ := identityStack(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !first {
			first = true
			w.Header().Set(gatewayIdentityNotConfiguredHeader, "1")
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		_, _ = io.WriteString(w, "ok")
	}), prov, func(g *gateway) {
		g.idToken = s.check(true, 0, now)
		g.identity = testIdentitySigner(t)
	})
	auth := "Bearer " + s.sign(t, claims(now, nil))
	identityDo(t, gw, "/v1/projects", auth, nil)
	identityDo(t, gw, "/v1/projects", auth, nil)
	if len(prov.identities) != 2 {
		t.Fatalf("503 header must forget the confirmation so the name is pushed again: %v", prov.identities)
	}
}
