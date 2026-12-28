package main

import (
	"bufio"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestEditorOriginPolicy(t *testing.T) {
	for _, tc := range []struct {
		name    string
		method  string
		origins []string
		upgrade string
		allowed bool
	}{
		{name: "navigation", method: "GET", allowed: true},
		{name: "same origin", method: "GET", origins: []string{"https://workspace.example:8443"}, allowed: true},
		{name: "same origin websocket", method: "GET", origins: []string{"https://workspace.example:8443"}, upgrade: "websocket", allowed: true},
		{name: "websocket without origin", method: "GET", upgrade: "websocket"},
		{name: "post without origin", method: "POST"},
		{name: "same origin post", method: "POST", origins: []string{"https://workspace.example:8443"}, allowed: true},
		{name: "cross origin", method: "GET", origins: []string{"https://another.example:8443"}},
		{name: "different port", method: "GET", origins: []string{"https://workspace.example:8080"}},
		{name: "opaque origin", method: "GET", origins: []string{"null"}},
		{name: "invalid origin URL", method: "GET", origins: []string{"https://workspace.example:8443/path"}},
		{name: "multiple origins", method: "GET", origins: []string{"https://workspace.example:8443", "https://another.example"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := httptest.NewRequest(tc.method, "http://workspace.example:8443/code/", nil)
			for _, origin := range tc.origins {
				r.Header.Add("Origin", origin)
			}
			if tc.upgrade != "" {
				r.Header.Set("Upgrade", tc.upgrade)
			}
			if got := allowsEditorOrigin(r); got != tc.allowed {
				t.Fatalf("allowsEditorOrigin = %t, want %t", got, tc.allowed)
			}
		})
	}
}

func TestStripIdentityHeader(t *testing.T) {
	h := http.Header{}
	h.Set("X-Quark-Gateway-Identity", "note")
	h["x-quark-gateway-identity"] = []string{"note"}
	h.Set("X-Quark-Gateway-Other", "note")
	h.Set("X-Gateway-Identity", "note")
	h.Set("X-Forwarded-Identity", "note")
	h.Set("X-Request-Id", "keep")
	stripIdentityHeader(h)
	for k := range h {
		if k != "X-Request-Id" {
			t.Errorf("header %s survived", k)
		}
	}
}

// The real chain: workspaceWeb in front of loopbackProxy for both ports,
// with test servers behind them. Host must equal the Origin host, or the
// origin check refuses before the editor is reached — so fail loudly if
// the editor was not reached.
func TestWorkspaceWebEditorNeverSeesTheNote(t *testing.T) {
	var editorSeen, quarkSeen http.Header
	var editorHits, quarkHits int
	editorSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		editorHits++
		editorSeen = r.Header.Clone()
		w.WriteHeader(http.StatusOK)
	}))
	defer editorSrv.Close()
	quarkSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		quarkHits++
		quarkSeen = r.Header.Clone()
		w.WriteHeader(http.StatusNoContent)
	}))
	defer quarkSrv.Close()
	gw := httptest.NewServer(workspaceWeb(
		loopbackProxyTo(strings.TrimPrefix(quarkSrv.URL, "http://"), true),
		loopbackProxyTo(strings.TrimPrefix(editorSrv.URL, "http://"), false),
	))
	defer gw.Close()

	for _, path := range []string{"/code", "/code/?folder=%2Fhome%2Fdev"} {
		// Host must equal the Origin host, or the origin check refuses
		// before the editor is reached.
		req, _ := http.NewRequest(http.MethodGet, gw.URL+path, nil)
		req.Host = "workspace.example:8443"
		req.Header.Set("Origin", "https://workspace.example:8443")
		req.Header.Set("X-Quark-Gateway-Identity", "note")
		req.Header["x-quark-gateway-identity"] = []string{"note"}
		req.Header.Set("X-Quark-Gateway-Other", "note")
		req.Header.Set("X-Gateway-Identity", "note")
		req.Header.Set("X-Forwarded-Identity", "note")
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		_, _ = io.Copy(io.Discard, resp.Body)
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("%s: status %d, want 200 (editor must be reached)", path, resp.StatusCode)
		}
	}
	if editorHits != 2 {
		t.Fatalf("editor reached %d times, want 2", editorHits)
	}
	for _, name := range []string{"X-Quark-Gateway-Identity", "X-Quark-Gateway-Other", "X-Gateway-Identity", "X-Forwarded-Identity"} {
		if got := editorSeen.Get(name); got != "" {
			t.Errorf("editor saw %s: %q", name, got)
		}
	}
	// The quarkd half keeps the note.
	req, _ := http.NewRequest(http.MethodGet, gw.URL+"/v1/projects", nil)
	req.Header.Set("X-Quark-Gateway-Identity", "note")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = io.Copy(io.Discard, resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusNoContent || quarkHits != 1 {
		t.Fatalf("quarkd: status %d hits %d", resp.StatusCode, quarkHits)
	}
	if quarkSeen == nil || quarkSeen.Get("X-Quark-Gateway-Identity") != "note" {
		t.Errorf("quarkd must see the note, got %v", quarkSeen)
	}
}

// A WebSocket upgrade to the editor through the real chain: the editor
// hijacks and answers 101, and must still see no note.
func TestWorkspaceWebEditorWebSocketNeverSeesTheNote(t *testing.T) {
	var editorSeen http.Header
	var hits int
	editorSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits++
		editorSeen = r.Header.Clone()
		c, brw, err := http.NewResponseController(w).Hijack()
		if err != nil {
			return
		}
		defer c.Close()
		_, _ = io.WriteString(c, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
		_, _ = io.Copy(c, brw)
	}))
	defer editorSrv.Close()
	quarkSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusNoContent)
	}))
	defer quarkSrv.Close()
	gw := httptest.NewServer(workspaceWeb(
		loopbackProxyTo(strings.TrimPrefix(quarkSrv.URL, "http://"), true),
		loopbackProxyTo(strings.TrimPrefix(editorSrv.URL, "http://"), false),
	))
	defer gw.Close()

	c, err := net.Dial("tcp", strings.TrimPrefix(gw.URL, "http://"))
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	_, _ = io.WriteString(c, "GET /code/socket HTTP/1.1\r\nHost: workspace.example:8443\r\n"+
		"Origin: https://workspace.example:8443\r\n"+
		"Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"+
		"X-Quark-Gateway-Identity: note\r\nX-Forwarded-Identity: note\r\n\r\n")
	resp, err := http.ReadResponse(bufio.NewReader(c), nil)
	if err != nil || resp.StatusCode != http.StatusSwitchingProtocols {
		t.Fatalf("upgrade: %v %v", resp, err)
	}
	if hits != 1 {
		t.Fatalf("editor reached %d times, want 1", hits)
	}
	if got := editorSeen.Get("X-Quark-Gateway-Identity"); got != "" {
		t.Errorf("editor saw the note on upgrade: %q", got)
	}
	if got := editorSeen.Get("X-Forwarded-Identity"); got != "" {
		t.Errorf("editor saw a forwarded identity copy on upgrade: %q", got)
	}
}

func TestWorkspaceRoutes(t *testing.T) {
	quark := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusNoContent) })
	editor := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusOK) })
	for path, want := range map[string]int{
		"/": 204, "/v1/health": 204, "/codebase": 204, "/code": 200, "/code/?folder=%2Fhome%2Fdev": 200,
	} {
		w := httptest.NewRecorder()
		workspaceWeb(quark, editor).ServeHTTP(w, httptest.NewRequest("GET", path, nil))
		if w.Code != want {
			t.Errorf("%s returned %d, want %d", path, w.Code, want)
		}
	}
}
