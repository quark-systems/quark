package main

import (
	"context"
	"encoding/json"
	"errors"
	"testing"
)

type fakeRoles struct {
	got []string
	err error
}

func (f *fakeRoles) Assume(_ context.Context, role, extID, session string, seconds int32) (awsCredentials, error) {
	f.got = append(f.got, role+" "+extID+" "+session)
	if f.err != nil {
		return awsCredentials{}, f.err
	}
	return awsCredentials{AccessKeyID: "ASIA", SecretAccessKey: "s", Token: "t", Expiration: "2026-12-15T03:00:00Z"}, nil
}

// Quark Cloud asks for an org's role: the gateway assumes it with its own identity and keeps nothing; AWS refusing
// is told apart from AWS being unreachable.
func TestAssumeAnOrgsRole(t *testing.T) {
	f := newClusterFixture(t, 200)
	if w := f.do("POST", awsAssumePath, "svc-token", `{}`); w.Code != 404 {
		t.Fatalf("no roles: %d", w.Code)
	}
	roles := &fakeRoles{}
	f.c.roles = roles
	ok := `{"role_arn":"arn:aws:iam::441809324821:role/QuarkAgents","external_id":"qk-org_1-abc","session":"quark-ada"}`
	for _, c := range []struct {
		method, token, body string
		want                int
	}{
		{"POST", "", ok, 401},
		{"GET", "svc-token", ok, 405},
		{"POST", "svc-token", `{"role_arn":"arn:aws:iam::1:role/x","external_id":"qk","session":"quark-ada"}`, 400},
		{"POST", "svc-token", `{"role_arn":"arn:aws:iam::441809324821:user/x","external_id":"qk","session":"quark-ada"}`, 400},
		{"POST", "svc-token", `{"role_arn":"arn:aws:iam::441809324821:role/QuarkAgents","external_id":"qk","session":"a b"}`, 400},
		{"POST", "svc-token", `{"role_arn":"arn:aws:iam::441809324821:role/QuarkAgents","external_id":"qk","session":"quark-ada","seconds":60}`, 400},
	} {
		if w := f.do(c.method, awsAssumePath, c.token, c.body); w.Code != c.want {
			t.Fatalf("%v: %d %s", c, w.Code, w.Body)
		}
	}
	if len(roles.got) != 0 {
		t.Fatalf("assumed on a bad request: %v", roles.got)
	}
	w := f.do("POST", awsAssumePath, "svc-token", ok)
	var creds awsCredentials
	if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &creds) != nil || creds.AccessKeyID != "ASIA" || creds.Token != "t" {
		t.Fatalf("assume: %d %s", w.Code, w.Body)
	}
	if roles.got[0] != "arn:aws:iam::441809324821:role/QuarkAgents qk-org_1-abc quark-ada" {
		t.Fatalf("asked %v", roles.got)
	}
	roles.err = errRoleRefused
	if w := f.do("POST", awsAssumePath, "svc-token", ok); w.Code != 422 {
		t.Fatalf("refused: %d %s", w.Code, w.Body)
	}
	roles.err = errors.New("dial tcp: timeout")
	if w := f.do("POST", awsAssumePath, "svc-token", ok); w.Code != 502 {
		t.Fatalf("down: %d %s", w.Code, w.Body)
	}
}
