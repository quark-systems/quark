package main

import (
	"testing"
	"time"
)

// Quark Cloud hands a person's GitHub sign-in to the edge, which keeps it as the provider reads it (USER#<user>).
func TestPersonGitHubIsKeptAtTheEdge(t *testing.T) {
	f := newClusterFixture(t, 200)
	const ok = `{"login":"octo","id":42,"access_token":"ghu_a","refresh_token":"ghr_b","expires_in":28800,"refresh_token_expires_in":15897600}`
	if w := f.do("PUT", "/_people/usr_1/github", "svc-token", ok); w.Code != 404 {
		t.Fatalf("no store: %d", w.Code)
	}
	st := &fakeStore{}
	f.c.ghTokens = st
	for _, c := range []struct {
		method, path, token, body string
		want                      int
	}{
		{"PUT", "/_people/usr_1/github", "", ok, 401},
		{"PUT", "/_people/usr_1/github", "wrong", ok, 401},
		{"PUT", "/_people/USR/github", "svc-token", ok, 404},
		{"POST", "/_people/usr_1/github", "svc-token", ok, 405},
		{"PUT", "/_people/usr_1/github", "svc-token", `nope`, 400},
		{"PUT", "/_people/usr_1/github", "svc-token", `{"login":"octo","id":42,"access_token":"ghu_a","refresh_token":"","expires_in":28800,"refresh_token_expires_in":1}`, 400},
		{"PUT", "/_people/usr_1/github", "svc-token", `{"login":"octo","id":42,"access_token":"ghu_a","refresh_token":"ghr_b"}`, 400},
		{"PUT", "/_people/usr_1/github", "svc-token", `{"login":"-bad","id":42,"access_token":"ghu_a","refresh_token":"ghr_b","expires_in":1,"refresh_token_expires_in":1}`, 400},
		{"PUT", "/_people/usr_1/github", "svc-token", `{"login":"octo","id":42,"access_token":"gh u","refresh_token":"ghr_b","expires_in":1,"refresh_token_expires_in":1}`, 400},
	} {
		if w := f.do(c.method, c.path, c.token, c.body); w.Code != c.want {
			t.Fatalf("%v: %d %s", c, w.Code, w.Body)
		}
	}
	if len(st.saved) != 0 {
		t.Fatalf("saved a refused one: %v", st.saved)
	}
	before := time.Now()
	if w := f.do("PUT", "/_people/usr_1/github", "svc-token", ok); w.Code != 204 {
		t.Fatalf("save: %d %s", w.Code, w.Body)
	}
	if len(st.saved) != 1 {
		t.Fatalf("saved %v", st.saved)
	}
	s := st.saved[0]
	if s.user != "usr_1" || s.login != "octo" || s.ts.Access != "ghu_a" || s.ts.Refresh != "ghr_b" {
		t.Fatalf("saved %+v", s)
	}
	if d := s.ts.AccessExp.Sub(before); d < 8*time.Hour-time.Minute || d > 8*time.Hour+time.Minute {
		t.Fatalf("access expiry %v", d)
	}
	if d := s.ts.RefreshExp.Sub(before); d < 184*24*time.Hour-time.Minute || d > 184*24*time.Hour+time.Minute {
		t.Fatalf("refresh expiry %v", d)
	}
}
