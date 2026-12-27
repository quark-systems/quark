package main

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/protobuf/proto"
	"slices"
)

type memClusterKeys struct {
	mu   sync.Mutex
	keys map[string][]byte
}

func (m *memClusterKeys) Key(_ context.Context, dp string) ([]byte, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.keys[dp], nil
}
func (m *memClusterKeys) SaveKey(_ context.Context, dp string, key []byte) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.keys[dp] = key
	return nil
}
func (m *memClusterKeys) DeleteKey(_ context.Context, dp string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.keys, dp)
	return nil
}

type recPusher struct {
	mu     sync.Mutex
	bodies []map[string]any
	refs   []actorRef
}

func (p *recPusher) CoreConfig(_ context.Context, ref actorRef, body []byte) error {
	var m map[string]any
	_ = json.Unmarshal(body, &m)
	p.mu.Lock()
	defer p.mu.Unlock()
	p.bodies, p.refs = append(p.bodies, m), append(p.refs, ref)
	return nil
}

func (p *recPusher) count() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return len(p.bodies)
}

const testCloud = "http://quark.localhost:8091"

type clusterFixture struct {
	c    *clusters
	prov *fakeProv
	push *recPusher
	keys *memClusterKeys
	priv ed25519.PrivateKey
	core *httptest.Server // stands in for every core actor
	seen chan *http.Request
}

func newClusterFixture(t *testing.T, coreStatus int) *clusterFixture {
	t.Helper()
	pub, priv, _ := ed25519.GenerateKey(rand.Reader)
	jwks := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{"keys": []map[string]string{
			{"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": base64.RawURLEncoding.EncodeToString(pub)}}})
	}))
	t.Cleanup(jwks.Close)
	f := &clusterFixture{prov: &fakeProv{}, push: &recPusher{}, keys: &memClusterKeys{keys: map[string][]byte{}}, priv: priv,
		seen: make(chan *http.Request, 4)}
	f.core = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		f.seen <- r
		w.WriteHeader(coreStatus)
		_, _ = io.WriteString(w, "core "+r.URL.Path)
	}))
	t.Cleanup(f.core.Close)
	g := newGateway("X-Forwarded-Email", newMemRegistry(nil), f.prov, 8080, &routerDialer{})
	toCore := &http.Transport{DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, "tcp", f.core.Listener.Addr().String())
	}}
	f.c = newClusters(g, toCore, "svc-token", testCloud, "http://quark-control.quark-cloud.svc.cluster.local:8080", f.keys, f.push)
	f.c.verify.jwksURL = jwks.URL
	return f
}

func (f *clusterFixture) token(t *testing.T, claims map[string]any) string {
	t.Helper()
	now := time.Now().Unix()
	base := map[string]any{"iss": testCloud, "sub": "usr_1", "aud": "dp_abc", "iat": now, "nbf": now, "exp": now + 600,
		"jti": "j", "kind": "user", "org": "org_1", "role": "admin"}
	for k, v := range claims {
		if v == nil {
			delete(base, k)
		} else {
			base[k] = v
		}
	}
	enc := func(v any) string { b, _ := json.Marshal(v); return base64.RawURLEncoding.EncodeToString(b) }
	input := enc(map[string]string{"alg": "EdDSA", "typ": "JWT", "kid": "k1"}) + "." + enc(base)
	return input + "." + base64.RawURLEncoding.EncodeToString(ed25519.Sign(f.priv, []byte(input)))
}

func (f *clusterFixture) do(method, path, auth, body string) *httptest.ResponseRecorder {
	r := httptest.NewRequest(method, path, strings.NewReader(body))
	if auth != "" {
		r.Header.Set("Authorization", "Bearer "+auth)
	}
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	return w
}

func TestClusterProvisionMakesCoreAndPushesSettings(t *testing.T) {
	f := newClusterFixture(t, 200)
	if w := f.do("PUT", "/_clusters/dp_abc", "", `{}`); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	if w := f.do("PUT", "/_clusters/dp_abc", "wrong", `{}`); w.Code != 401 {
		t.Fatalf("wrong token: %d", w.Code)
	}
	if w := f.do("PUT", "/_clusters/../x", "svc-token", `{}`); w.Code != 400 {
		t.Fatalf("bad id: %d", w.Code)
	}
	w := f.do("PUT", "/_clusters/dp_abc", "svc-token", `{"registration_code":"reg_aaaaaaaaaaaaaaaaaaaa"}`)
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"address":"http://quark.localhost:8091/dp/dp_abc"`) {
		t.Fatalf("provision: %d %s", w.Code, w.Body)
	}
	if got := f.prov.provision; len(got) != 1 || got[0] != (actorRef{"dp-abc", "core"}) || f.prov.personas[0] != coreTemplate {
		t.Fatalf("provisioned %v %v", got, f.prov.personas)
	}
	b := f.push.bodies[0]
	key, _ := base64.StdEncoding.DecodeString(b["secrets_key"].(string))
	if len(key) != 32 || b["registration_code"] != "reg_aaaaaaaaaaaaaaaaaaaa" || b["data_plane"] != "dp_abc" ||
		b["control_plane_internal"] != "http://quark-control.quark-cloud.svc.cluster.local:8080" {
		t.Fatalf("pushed %v", b)
	}
	// Again (a retry): the same key, never a second one.
	f.do("PUT", "/_clusters/dp_abc", "svc-token", `{}`)
	if f.push.bodies[1]["secrets_key"] != b["secrets_key"] || f.push.bodies[1]["registration_code"] != nil {
		t.Fatalf("second push %v", f.push.bodies[1])
	}
	if w := f.do("DELETE", "/_clusters/dp_abc", "svc-token", ""); w.Code != 204 || len(f.prov.deleted) != 1 {
		t.Fatalf("delete: %d %v", w.Code, f.prov.deleted)
	}
	if k, _ := f.keys.Key(context.Background(), "dp_abc"); k != nil {
		t.Fatal("key kept after delete")
	}
}

func TestClusterRequestsNeedATokenForThatCluster(t *testing.T) {
	f := newClusterFixture(t, 200)
	for name, tok := range map[string]string{
		"none":         "",
		"other dp":     f.token(t, map[string]any{"aud": "dp_other"}),
		"other issuer": f.token(t, map[string]any{"iss": "https://evil.example"}),
		"core token":   f.token(t, map[string]any{"kind": "core"}),
		"no role":      f.token(t, map[string]any{"role": nil}),
		"expired":      f.token(t, map[string]any{"exp": time.Now().Add(-time.Hour).Unix()}),
		"tampered":     f.token(t, nil)[:40] + "x" + f.token(t, nil)[41:],
	} {
		if w := f.do("GET", "/dp/dp_abc/v1/health", tok, ""); w.Code != 401 {
			t.Errorf("%s: %d", name, w.Code)
		}
	}
	select {
	case r := <-f.seen:
		t.Fatalf("reached the core: %s", r.URL.Path)
	default:
	}
}

// The app's event stream carries its token in the URL. The core must get it as a header only: the router between the
// gateway and the core logs every URL.
func TestClusterTokenInTheURLStopsAtTheGateway(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.keys.keys["dp_abc"] = make([]byte, 32)
	tok := f.token(t, nil)
	r := httptest.NewRequest("GET", "/dp/dp_abc/v1/events?cursor=7&access_token="+tok, nil)
	r.Header.Set("Upgrade", "websocket")
	r.Header.Set("Connection", "Upgrade")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 200 {
		t.Fatalf("stream: %d %s", w.Code, w.Body)
	}
	got := <-f.seen
	if got.RequestURI != "/v1/events?cursor=7" || got.Header.Get("Authorization") != "Bearer "+tok {
		t.Fatalf("core saw %q, Authorization set: %v", got.RequestURI, got.Header.Get("Authorization") != "")
	}
	for in, want := range map[string]string{
		"": "", "access_token=t": "", "a=1&access_token=t&b=%2F": "a=1&b=%2F", "access%5Ftoken=t&a": "a", "x_access_token=1": "x_access_token=1",
	} {
		if got := withoutToken(in); got != want {
			t.Errorf("withoutToken(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestClusterTokenAsASubprotocol(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.keys.keys["dp_abc"] = make([]byte, 32)
	tok := f.token(t, nil)
	seen := make(chan http.Header, 1)
	f.core.Config.Handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { // a core that upgrades
		seen <- r.Header.Clone()
		conn, _, err := w.(http.Hijacker).Hijack()
		if err != nil {
			t.Error(err)
			return
		}
		defer conn.Close()
		_, _ = io.WriteString(conn, "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"+
			"X-Quark-Socket-Auth: core\r\nAccess-Control-Allow-Origin: tauri://localhost\r\n\r\n")
	})
	gw := httptest.NewServer(f.c)
	defer gw.Close()
	req, _ := http.NewRequest("GET", gw.URL+"/dp/dp_abc/v1/events?cursor=7", nil)
	req.Header.Set("Connection", "Upgrade")
	req.Header.Set("Upgrade", "websocket")
	req.Header.Set("Origin", "tauri://localhost")
	req.Header.Set("Sec-WebSocket-Protocol", "quark.v1, bearer."+tok+", other")
	resp, err := http.DefaultTransport.RoundTrip(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != 101 || resp.Header.Get("Sec-WebSocket-Protocol") != "quark.v1" {
		t.Fatalf("answer: %d %v", resp.StatusCode, resp.Header)
	}
	if v := resp.Header.Values("X-Quark-Socket-Auth"); len(v) != 1 || v[0] != "gateway" ||
		!strings.Contains(strings.Join(resp.Header.Values("Access-Control-Expose-Headers"), ","), "X-Quark-Socket-Auth") {
		t.Fatalf("the app can't tell: %v", resp.Header)
	}
	got := <-seen
	if got.Get("Authorization") != "Bearer "+tok || got.Get("Sec-WebSocket-Protocol") != "other" {
		t.Fatalf("core saw protocols %q, Authorization set: %v", got.Get("Sec-WebSocket-Protocol"), got.Get("Authorization") != "")
	}
}

func TestClusterRequestReachesCoreWithoutPrefix(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.keys.keys["dp_abc"] = make([]byte, 32)
	tok := f.token(t, nil)
	if w := f.do("GET", "/dp/dp_abc", tok, ""); w.Code != 301 || w.Header().Get("Location") != "/dp/dp_abc/" {
		t.Fatalf("no slash: %d %s", w.Code, w.Header().Get("Location"))
	}
	r := httptest.NewRequest("GET", "/dp/dp_abc/v1/projects?x=1", nil)
	r.Header.Set("Authorization", "Bearer "+tok)
	r.AddCookie(&http.Cookie{Name: "quark_cloud_session", Value: "s"})
	r.AddCookie(&http.Cookie{Name: "keep", Value: "k"})
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 200 || w.Body.String() != "core /v1/projects" {
		t.Fatalf("proxied: %d %s", w.Code, w.Body)
	}
	got := <-f.seen
	if got.URL.RawQuery != "x=1" || got.Header.Get("Authorization") != "Bearer "+tok ||
		got.Header.Get("X-Forwarded-Prefix") != "/dp/dp_abc" || got.Header.Get("Cookie") != "keep=k" {
		t.Fatalf("core saw %q %q %q %q", got.URL.RawQuery, got.Header.Get("Authorization"), got.Header.Get("X-Forwarded-Prefix"), got.Header.Get("Cookie"))
	}
}

func TestClusterCoreWithoutSettingsGetsThemAgain(t *testing.T) {
	f := newClusterFixture(t, http.StatusBadGateway) // workspace-web: quarkd not up, waiting for core.env
	f.keys.keys["dp_abc"] = make([]byte, 32)
	tok := f.token(t, nil)
	f.do("GET", "/dp/dp_abc/", tok, "")
	f.do("GET", "/dp/dp_abc/", tok, "")
	deadline := time.Now().Add(2 * time.Second)
	for f.push.count() == 0 && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	time.Sleep(50 * time.Millisecond)
	if n := f.push.count(); n != 1 {
		t.Fatalf("pushes after two 502s: %d", n)
	}
	if f.push.bodies[0]["registration_code"] != nil {
		t.Fatal("a repush must not carry a registration code")
	}
}

func TestClusterPath(t *testing.T) {
	for in, want := range map[string]string{"/dp/dp_a1/x/y": "dp_a1 /x/y", "/dp/dp_a1": "dp_a1 /", "/dp/dp_a1/": "dp_a1 /"} {
		dp, rest, ok := clusterPath(in)
		if !ok || dp+" "+rest != want {
			t.Errorf("%s: %s %s %v", in, dp, rest, ok)
		}
	}
	for _, in := range []string{"/dp/", "/dp/DP_A", "/dp/x", "/dpx/dp_a"} {
		if _, _, ok := clusterPath(in); ok {
			t.Errorf("%s accepted", in)
		}
	}
}

func TestClusterBrowserSessionIsTradedForAToken(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.keys.keys["dp_abc"] = make([]byte, 32)
	tok := f.token(t, nil)
	var trades int
	var mu sync.Mutex
	cloud := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/auth/web/token" {
			_, _ = io.WriteString(w, "cloud "+r.URL.Path+" "+r.Host)
			return
		}
		ck, err := r.Cookie("quark_cloud_session")
		var body struct {
			DataPlane string `json:"data_plane"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		if err != nil || ck.Value != "rt_good" || body.DataPlane != "dp_abc" {
			w.WriteHeader(401)
			return
		}
		mu.Lock()
		trades++
		mu.Unlock()
		_ = json.NewEncoder(w).Encode(map[string]any{"token": tok, "expires_in": 900})
	}))
	t.Cleanup(cloud.Close)
	f.c.sessions.url = cloud.URL + "/v1/auth/web/token"

	get := func(path, cookie, accept string) *httptest.ResponseRecorder {
		r := httptest.NewRequest("GET", path, nil)
		if cookie != "" {
			r.AddCookie(&http.Cookie{Name: "quark_cloud_session", Value: cookie})
		}
		if accept != "" {
			r.Header.Set("Accept", accept)
		}
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w
	}
	for i := 0; i < 2; i++ {
		if w := get("/dp/dp_abc/", "rt_good", "text/html"); w.Code != 200 {
			t.Fatalf("signed in: %d %s", w.Code, w.Body)
		}
		got := <-f.seen
		if got.Header.Get("Authorization") != "Bearer "+tok || strings.Contains(got.Header.Get("Cookie"), "quark_cloud_session") {
			t.Fatalf("core saw %q %q", got.Header.Get("Authorization"), got.Header.Get("Cookie"))
		}
	}
	if trades != 1 {
		t.Fatalf("trades: %d, want one (cached)", trades)
	}
	if w := get("/dp/dp_abc/", "rt_bad", "text/html"); w.Code != 303 || w.Header().Get("Location") != "/" {
		t.Fatalf("bad session, page: %d %s", w.Code, w.Header().Get("Location"))
	}
	if w := get("/dp/dp_abc/v1/projects", "rt_bad", "application/json"); w.Code != 401 {
		t.Fatalf("bad session, api: %d", w.Code)
	}
	// From the desktop app's origin the session cookie counts for nothing: the app sends its bearer token.
	r := httptest.NewRequest("GET", "/dp/dp_abc/v1/projects", nil)
	r.Header.Set("Origin", "tauri://localhost")
	r.AddCookie(&http.Cookie{Name: "quark_cloud_session", Value: "rt_good"})
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 401 {
		t.Fatalf("good session from the app's origin: %d", w.Code)
	}
}

func TestFrontDoorSendsOtherPathsToQuarkCloud(t *testing.T) {
	cloud := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, "cloud "+r.URL.Path+" "+r.Host)
	}))
	t.Cleanup(cloud.Close)
	g := newGateway("X-Forwarded-Email", newMemRegistry(nil), &fakeProv{}, 8080, &routerDialer{})
	c := newClusters(g, http.DefaultTransport, "svc-token", testCloud, cloud.URL, &memClusterKeys{keys: map[string][]byte{}}, &recPusher{})
	r := httptest.NewRequest("GET", "/auth/web/start", nil)
	r.Host = "quark.localhost:8091"
	w := httptest.NewRecorder()
	c.ServeHTTP(w, r)
	if w.Code != 200 || w.Body.String() != "cloud /auth/web/start quark.localhost:8091" {
		t.Fatalf("front door: %d %q", w.Code, w.Body)
	}
	r = httptest.NewRequest("POST", "/v1/auth/web/token", strings.NewReader(`{"data_plane":"dp_abc"}`))
	w = httptest.NewRecorder()
	c.ServeHTTP(w, r)
	if w.Code != 404 {
		t.Fatalf("session trade through the front door: %d", w.Code)
	}
	for _, p := range []string{"/v1/data-planes/dp_abc/github-token", "/v1//data-planes/dp_abc/./github-token"} {
		w = httptest.NewRecorder()
		c.ServeHTTP(w, httptest.NewRequest("POST", p, nil))
		if w.Code != 404 {
			t.Fatalf("installation token through the front door (%s): %d", p, w.Code)
		}
	}
}

func TestClusterAsleepStaysAsleepForAnOpenTab(t *testing.T) {
	f := newClusterFixture(t, 200)
	wk := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = wk
	tok := f.token(t, nil)
	req := func(path string, h map[string]string) *httptest.ResponseRecorder {
		r := httptest.NewRequest("GET", path, nil)
		r.Header.Set("Authorization", "Bearer "+tok)
		for k, v := range h {
			r.Header.Set(k, v)
		}
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w
	}
	// The tab's own polling: told it's asleep, and nothing wakes.
	w := req("/dp/dp_abc/v1/health", map[string]string{"Accept": "application/json"})
	if w.Code != 503 || w.Header().Get("X-Quark-Workspace-Asleep") != "1" {
		t.Fatalf("background request: %d %v", w.Code, w.Header())
	}
	if _, resumes := wk.counts(); resumes != 0 {
		t.Fatalf("background request woke it: %d", resumes)
	}
	// Resume in the app asks to wake: a resume starts, and the app is told to retry.
	w = req("/dp/dp_abc/v1/health", map[string]string{"Accept": "application/json", "X-Quark-Wake": "1"})
	if w.Code != 503 || w.Header().Get("X-Quark-Workspace-Asleep") != "" || !strings.Contains(w.Body.String(), "waking") {
		t.Fatalf("wake request: %d %s", w.Code, w.Body)
	}
	<-wk.done
	// Once it runs, requests go through.
	w = req("/dp/dp_abc/v1/health", map[string]string{"Accept": "application/json"})
	if w.Code != 200 {
		t.Fatalf("after waking: %d %s", w.Code, w.Body)
	}
	<-f.seen

	// A page load wakes it too, and shows a page that reloads.
	wk.mu.Lock()
	wk.state = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	wk.mu.Unlock()
	f.c.g.forgetRunning(clusterRef("dp_abc"))
	wk.release = make(chan struct{})
	w = req("/dp/dp_abc/", map[string]string{"Sec-Fetch-Mode": "navigate"})
	if w.Code != 503 || !strings.Contains(w.Body.String(), "Waking Quark") || !strings.Contains(w.Body.String(), `http-equiv="refresh"`) {
		t.Fatalf("page load: %d %s", w.Code, w.Body)
	}
	close(wk.release)
	<-wk.done
}

func TestClusterHookWakesTheCoreAndWaits(t *testing.T) {
	f := newClusterFixture(t, 202)
	wk := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = wk
	// No Quark Cloud token: the core checks the tracker's signature. The delivery waits for the wake, then goes through.
	r := httptest.NewRequest("POST", "/dp/dp_abc/v1/hooks/issues/p1", strings.NewReader(`{"action":"opened"}`))
	r.Header.Set("Authorization", "Bearer not-for-the-core")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 202 {
		t.Fatalf("hook: %d %s", w.Code, w.Body)
	}
	got := <-f.seen
	if got.URL.Path != "/v1/hooks/issues/p1" || got.Header.Get("Authorization") != "" {
		t.Fatalf("core saw %s auth %q", got.URL.Path, got.Header.Get("Authorization"))
	}
	if _, resumes := wk.counts(); resumes != 1 {
		t.Fatalf("resumes %d", resumes)
	}
	// Anything else without a token is still refused.
	w = httptest.NewRecorder()
	f.c.ServeHTTP(w, httptest.NewRequest("POST", "/dp/dp_abc/v1/projects", nil))
	if w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
}

// The idle controller suspends a Cluster the gateway saw running a moment ago: the open tab's next poll is told it is
// asleep, not proxied (which the router would answer by resuming it).
func TestClusterStaysAsleepRightAfterTheIdleSuspend(t *testing.T) {
	f := newClusterFixture(t, 200)
	wk := newFakeWaker(ateapi.ActorState_ACTOR_STATE_RUNNING)
	f.c.g.waker = wk
	tok := f.token(t, nil)
	poll := func() *httptest.ResponseRecorder {
		r := httptest.NewRequest("GET", "/dp/dp_abc/v1/health", nil)
		r.Header.Set("Authorization", "Bearer "+tok)
		r.Header.Set("Accept", "application/json")
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w
	}
	if w := poll(); w.Code != 200 {
		t.Fatalf("running: %d", w.Code)
	}
	<-f.seen
	actors := forgetOnSuspend{&fakeIdleActors{}, f.c.g}
	wk.mu.Lock()
	wk.state = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	wk.mu.Unlock()
	if err := actors.Suspend(context.Background(), clusterRef("dp_abc")); err != nil {
		t.Fatal(err)
	}
	if w := poll(); w.Code != 503 || w.Header().Get("X-Quark-Workspace-Asleep") != "1" {
		t.Fatalf("after the idle suspend: %d %v", w.Code, w.Header())
	}
	// Asleep only while its snapshot is made (keeper.go): the tab keeps asking.
	f.c.pauses = &fakePauses{left: 1}
	if w := poll(); w.Code != 503 || w.Header().Get("X-Quark-Workspace-Asleep") != "" || w.Header().Get("X-Quark-Saving") != "1" {
		t.Fatalf("while being saved: %d %v %s", w.Code, w.Header(), w.Body)
	}
	if _, resumes := wk.counts(); resumes != 0 {
		t.Fatalf("woke it: %d", resumes)
	}
}

// A message sent while the Cluster is paused for a snapshot waits, and reaches the core once: never an error, never twice.
func TestAMessageSentDuringASnapshotIsHeld(t *testing.T) {
	f := newClusterFixture(t, 200)
	tok := f.token(t, nil)
	send := func(method string, pauses *fakePauses) *httptest.ResponseRecorder {
		f.c.pauses = pauses
		r := httptest.NewRequest(method, "/dp/dp_abc/v1/projects/p1/coordinator/messages", strings.NewReader(`{"text":"hi"}`))
		r.Header.Set("Authorization", "Bearer "+tok)
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w
	}
	if w := send("POST", &fakePauses{left: 2}); w.Code != 200 {
		t.Fatalf("held: %d %s", w.Code, w.Body)
	}
	<-f.seen
	defer func(d time.Duration) { holdFor = d }(holdFor)
	holdFor = 0
	w := send("POST", &fakePauses{left: 1000})
	if w.Code != 503 || w.Header().Get("X-Quark-Saving") != "1" || !strings.Contains(w.Body.String(), "wasn't sent") {
		t.Fatalf("a long pause: %d %v %s", w.Code, w.Header(), w.Body)
	}
	select {
	case <-f.seen:
		t.Fatal("reached the core although the app sends it again")
	default:
	}
}

// A phone's answer to a sleeping Cluster is one request: it wakes the Cluster, waits until quarkd there is up (not only
// the actor), and reaches it once.
func TestAnAnswerWaitsForTheClusterToWake(t *testing.T) {
	defer func(d time.Duration) { wakePoll = d }(wakePoll)
	wakePoll = 5 * time.Millisecond
	send := func(f *clusterFixture, h map[string]string) *httptest.ResponseRecorder {
		r := httptest.NewRequest("POST", "/dp/dp_abc/v1/decisions/d1:answer", strings.NewReader(`{"answer":"yes"}`))
		r.Header.Set("Authorization", "Bearer "+f.token(t, nil))
		for k, v := range h {
			r.Header.Set(k, v)
		}
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w
	}
	hold := map[string]string{"X-Quark-Wake": "1", "Prefer": "respond-async, wait=10"}

	f := newClusterFixture(t, 200)
	var mu sync.Mutex
	starting, answers := 2, 0
	f.core.Config.Handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		switch {
		case r.URL.Path == "/v1/health" && starting > 0: // workspace-web before quarkd is up
			starting--
			w.WriteHeader(http.StatusBadGateway)
		case r.URL.Path == "/v1/health":
			w.WriteHeader(http.StatusUnauthorized)
		default:
			answers++
		}
	})
	wk := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = wk
	if w := send(f, hold); w.Code != 200 {
		t.Fatalf("held: %d %s", w.Code, w.Body)
	}
	if _, resumes := wk.counts(); resumes != 1 || answers != 1 || starting != 0 {
		t.Fatalf("resumes %d, answers %d, starting %d", resumes, answers, starting)
	}

	// One that arrives during another's wake finds the actor running and quarkd still starting: it waits too.
	mu.Lock()
	starting = 2
	mu.Unlock()
	if w := send(f, hold); w.Code != 200 {
		t.Fatalf("during another wake: %d %s", w.Code, w.Body)
	}
	if _, resumes := wk.counts(); resumes != 1 || answers != 2 || starting != 0 {
		t.Fatalf("during another wake: resumes %d, answers %d, starting %d", resumes, answers, starting)
	}

	// Without X-Quark-Wake nothing wakes, however long it would wait.
	f = newClusterFixture(t, 200)
	wk = newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = wk
	if w := send(f, map[string]string{"Prefer": "wait=10"}); w.Code != 503 || w.Header().Get("X-Quark-Workspace-Asleep") != "1" {
		t.Fatalf("no wake asked: %d %v", w.Code, w.Header())
	}
	if _, resumes := wk.counts(); resumes != 0 {
		t.Fatalf("woke it: %d", resumes)
	}

	// The wait ends with the ordinary "waking" answer, and nothing reached the core: the client sends it again.
	wk.release = make(chan struct{})
	if w := send(f, map[string]string{"X-Quark-Wake": "1", "Prefer": "wait=1"}); w.Code != 503 || !strings.Contains(w.Body.String(), "waking") {
		t.Fatalf("a long wake: %d %s", w.Code, w.Body)
	}
	select {
	case <-f.seen:
		t.Fatal("reached the core after the client was told to try again")
	default:
	}
	close(wk.release)
	<-wk.done
}

func TestPreferredWait(t *testing.T) {
	for header, want := range map[string]time.Duration{
		"":                       0,
		"wait=20":                20 * time.Second,
		"respond-async, Wait=5":  5 * time.Second,
		`wait="7"; foo`:          7 * time.Second,
		"wait=600":               maxWait,
		"wait=99999999999999999": maxWait,
		"wait=-1":                0,
		"wait=soon":              0,
		"waiting=9":              0,
	} {
		r := httptest.NewRequest("POST", "/", nil)
		if header != "" {
			r.Header.Set("Prefer", header)
		}
		if got := preferredWait(r); got != want {
			t.Errorf("%q: %v, want %v", header, got, want)
		}
	}
}

// A core keeps only the open internet from a workspace's policy (no user token, Bob or Kiro rules, which are for u-<id>
// actors), plus its own rules, and GitHub's only when Quark Cloud adds tokens at egress.
func TestCoreEgressPolicy(t *testing.T) {
	p, ref := realManifests(), clusterRef("dp_abc")
	credHosts := func(pol *ateapi.EgressPolicy) []string {
		var hs []string
		for _, r := range pol.GetRules() {
			if r.GetHttps().GetEffects().GetReplaceHeaders() != nil {
				hs = append(hs, r.GetHttps().GetHostnames()...)
			}
		}
		slices.Sort(hs)
		return hs
	}
	without, err := p.egressPolicy(ref, coreTemplate, egressOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if hs := credHosts(without); len(hs) != 0 {
		t.Fatalf("credential rules without GitHub at egress: %v", hs)
	}
	internal := false
	for _, r := range without.GetRules() {
		internal = internal || slices.Contains(r.GetHttp().GetHostnames(), "quark-control.quark-cloud.svc.cluster.local")
	}
	if !internal || without.GetRules()[0].GetTlsPassthrough() == nil {
		t.Fatalf("core rules %v", without.GetRules())
	}
	with, err := p.egressPolicy(ref, coreTemplate, egressOptions{ClusterGitHub: true})
	if err != nil {
		t.Fatal(err)
	}
	if hs := credHosts(with); !slices.Equal(hs, []string{"api.github.com", "github.com"}) {
		t.Fatalf("credential rules with GitHub at egress: %v", hs)
	}
	if m := with.GetMetadata(); m.GetAtespace() != ref.atespace || m.GetName() != actorEgressPolicyName {
		t.Fatalf("metadata %v", m)
	}
	// A worker host gets the core's GitHub rules, but no way to Quark Cloud: it talks only to its core, over the link.
	worker, err := p.egressPolicy(workerRef("dp_abc", "w1"), workerTemplate, egressOptions{ClusterGitHub: true})
	if err != nil {
		t.Fatal(err)
	}
	if hs := credHosts(worker); !slices.Equal(hs, []string{"api.github.com", "github.com"}) {
		t.Fatalf("worker credential rules: %v", hs)
	}
	for _, r := range worker.GetRules() {
		if r.GetHttp() != nil {
			t.Fatalf("worker has a cleartext rule: %v", r)
		}
	}
	// A workspace's policy is unchanged by the option.
	ws, _ := p.egressPolicy(actorRef{"u-jane", "workspace"}, "base", egressOptions{})
	ws2, _ := p.egressPolicy(actorRef{"u-jane", "workspace"}, "base", egressOptions{ClusterGitHub: true})
	if !proto.Equal(ws, ws2) {
		t.Fatal("ClusterGitHub changed a workspace's policy")
	}
}

// A core's first request after the gateway starts puts its egress policy once.
func TestClusterSyncsItsEgressPolicyOnce(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.c.githubEgress = true
	tok := f.token(t, nil)
	for range 2 {
		r := httptest.NewRequest("GET", "/dp/dp_abc/v1/health", nil)
		r.Header.Set("Authorization", "Bearer "+tok)
		f.c.ServeHTTP(httptest.NewRecorder(), r)
		<-f.seen
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		f.prov.mu.Lock()
		n := len(f.prov.egress)
		got := slices.Clone(f.prov.egress)
		f.prov.mu.Unlock()
		if n > 0 || time.Now().After(deadline) {
			if !slices.Equal(got, []string{"dp-abc/core quark-core kiro=false"}) {
				t.Fatalf("egress puts %v", got)
			}
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestClusterPageLoadWhileQuarkStartsShowsTheWakingPage(t *testing.T) {
	f := newClusterFixture(t, http.StatusBadGateway) // the pod is up, Quark in it isn't yet
	f.keys.keys["dp_abc"] = make([]byte, 32)
	tok := f.token(t, nil)
	r := httptest.NewRequest("GET", "/dp/dp_abc/", nil)
	r.Header.Set("Authorization", "Bearer "+tok)
	r.Header.Set("Sec-Fetch-Mode", "navigate")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 503 || !strings.Contains(w.Body.String(), "Waking Quark") || w.Header().Get("Retry-After") == "" {
		t.Fatalf("page load: %d %s", w.Code, w.Body)
	}
	// The page asks again by itself, waking as it goes.
	if !strings.Contains(w.Body.String(), `"X-Quark-Wake":"1"`) {
		t.Fatal("the waking page doesn't ask whether Quark is up")
	}
	// The app's own requests still see the 502.
	if w := f.do("GET", "/dp/dp_abc/v1/health", tok, ""); w.Code != http.StatusBadGateway {
		t.Fatalf("api request: %d", w.Code)
	}
}

func TestClusterPageLoadToAnUnreachableCoreShowsTheWakingPage(t *testing.T) {
	f := newClusterFixture(t, http.StatusOK)
	f.keys.keys["dp_abc"] = make([]byte, 32)
	f.core.Close() // nothing listening: just resumed
	tok := f.token(t, nil)
	r := httptest.NewRequest("GET", "/dp/dp_abc/", nil)
	r.Header.Set("Authorization", "Bearer "+tok)
	r.Header.Set("Accept", "text/html")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 503 || !strings.Contains(w.Body.String(), "Waking Quark") {
		t.Fatalf("page load: %d %s", w.Code, w.Body)
	}
}

func TestClusterPageLoadWhileTheRouterStillResumesShowsTheWakingPage(t *testing.T) {
	f := newClusterFixture(t, http.StatusServiceUnavailable) // the router: "actor … is still resuming, retry"
	f.keys.keys["dp_abc"] = make([]byte, 32)
	r := httptest.NewRequest("GET", "/dp/dp_abc/", nil)
	r.Header.Set("Authorization", "Bearer "+f.token(t, nil))
	r.Header.Set("Sec-Fetch-Mode", "navigate")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 503 || !strings.Contains(w.Body.String(), "Waking Quark") {
		t.Fatalf("page load: %d %s", w.Code, w.Body)
	}
}

type recActivity struct {
	mu  sync.Mutex
	dps []string
}

func (a *recActivity) Seen(_ context.Context, dp string, _ time.Time) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.dps = append(a.dps, dp)
	return nil
}

// The app's activity ping is recorded (once per activeEvery), never proxied, and never wakes an asleep Cluster; it
// needs a token like anything else.
func TestClusterActivityPingIsRecordedWithoutWaking(t *testing.T) {
	f := newClusterFixture(t, 200)
	wk := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = wk
	act := &recActivity{}
	f.c.active = act
	tok := f.token(t, nil)
	ping := func(tok string) int {
		r := httptest.NewRequest("POST", "/dp/dp_abc/_gateway/active", nil)
		if tok != "" {
			r.Header.Set("Authorization", "Bearer "+tok)
		}
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w.Code
	}
	if code := ping(""); code != 401 {
		t.Fatalf("no token: %d", code)
	}
	if a, b := ping(tok), ping(tok); a != 204 || b != 204 {
		t.Fatalf("pings: %d %d", a, b)
	}
	if !slices.Equal(act.dps, []string{"dp_abc"}) {
		t.Fatalf("recorded %v, want once", act.dps)
	}
	if _, resumes := wk.counts(); resumes != 0 {
		t.Fatalf("woke it: %d", resumes)
	}
	select {
	case r := <-f.seen:
		t.Fatalf("proxied %s", r.URL.Path)
	default:
	}
}

// The desktop app calls a Cluster from its own origin: its preflight (no token) and this gateway's own errors must
// carry CORS headers, and the core's answers only quarkd's.
func TestClusterAnswersTheDesktopAppsCORS(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.keys.keys["dp_abc"] = make([]byte, 32)
	req := func(method, origin, auth string) *httptest.ResponseRecorder {
		r := httptest.NewRequest(method, "/dp/dp_abc/v1/projects", nil)
		r.Header.Set("Origin", origin)
		if method == http.MethodOptions {
			r.Header.Set("Access-Control-Request-Method", "GET")
			r.Header.Set("Access-Control-Request-Headers", "authorization")
		}
		if auth != "" {
			r.Header.Set("Authorization", "Bearer "+auth)
		}
		w := httptest.NewRecorder()
		f.c.ServeHTTP(w, r)
		return w
	}

	w := req(http.MethodOptions, "tauri://localhost", "")
	if w.Code != 204 || w.Header().Get("Access-Control-Allow-Origin") != "tauri://localhost" ||
		!strings.Contains(w.Header().Get("Access-Control-Allow-Headers"), "authorization") {
		t.Fatalf("preflight: %d %v", w.Code, w.Header())
	}
	select {
	case r := <-f.seen:
		t.Fatalf("preflight reached the core: %s", r.URL.Path)
	default:
	}

	w = req(http.MethodGet, "http://localhost:1420", "")
	if w.Code != 401 || w.Header().Get("Access-Control-Allow-Origin") != "http://localhost:1420" ||
		!strings.Contains(w.Header().Get("Access-Control-Expose-Headers"), asleepHeader) {
		t.Fatalf("401: %d %v", w.Code, w.Header())
	}

	if w = req(http.MethodOptions, "https://evil.example", ""); w.Code != 401 || w.Header().Get("Access-Control-Allow-Origin") != "" {
		t.Fatalf("other origin's preflight: %d %v", w.Code, w.Header())
	}

	w = req(http.MethodGet, "tauri://localhost", f.token(t, nil))
	<-f.seen
	if w.Code != 200 || len(w.Header().Values("Access-Control-Allow-Origin")) != 0 {
		t.Fatalf("proxied answer keeps only the core's CORS: %d %v", w.Code, w.Header())
	}
}
