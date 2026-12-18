package main

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"
)

type fakeRoles struct {
	got []string
	err error
	// anyExternalID: the role's trust policy lets any external id in.
	anyExternalID bool
}

func (f *fakeRoles) Assume(_ context.Context, role, extID, session string, seconds int32, guard string, pass []string) (awsCredentials, error) {
	f.got = append(f.got, strings.TrimSpace(role+" "+extID+" "+session+" "+guard+" "+strings.Join(pass, ",")))
	if extID == "quark-wrong-external-id" && !f.anyExternalID {
		return awsCredentials{}, errRoleRefused
	}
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

// Roles in Quark's own account: only under /quark-agents/, only when a wrong external id is refused, and always with
// the guard as a session policy. Other accounts' roles are assumed as before.
func TestOwnAccountRoles(t *testing.T) {
	const guard = "arn:aws:iam::022707028066:policy/quark/eks-quark-agent-guard"
	own, err := ownAccountFromGuard(guard)
	if err != nil || own.id != "022707028066" {
		t.Fatalf("own %+v %v", own, err)
	}
	if _, err := ownAccountFromGuard("arn:aws:iam::0227:policy/x"); err == nil {
		t.Fatal("bad guard accepted")
	}
	for _, c := range []struct {
		role      string
		ok        bool
		withGuard bool
	}{
		{"arn:aws:iam::441809324821:role/QuarkAgents", true, false},
		{"arn:aws:iam::022707028066:role/quark-agents/data", true, true},
		{"arn:aws:iam::022707028066:role/quark-agents/team/data", true, true},
		{"arn:aws:iam::022707028066:role/eks-quark-workspace-gateway", false, false},
		{"arn:aws:iam::022707028066:role/OrganizationAccountAccessRole", false, false},
		{"arn:aws:iam::022707028066:role/x/quark-agents/data", false, false},
	} {
		g, ok, _ := ownAccountRule(own, c.role)
		if ok != c.ok || (g == guard) != c.withGuard {
			t.Errorf("%s: guard %q ok %v", c.role, g, ok)
		}
	}
	// Off: no account is "own", so the gateway's IAM decides.
	if _, ok, _ := ownAccountRule(ownAccount{}, "arn:aws:iam::022707028066:role/eks-quark-workspace-gateway"); !ok {
		t.Error("off: refused here instead of by IAM")
	}

	f := newClusterFixture(t, 200)
	roles := &fakeRoles{}
	f.c.roles, f.c.own = roles, own
	body := func(role string) string {
		return `{"role_arn":"` + role + `","external_id":"quark-org_1-abc","session":"quark-ada"}`
	}
	if w := f.do("POST", awsAssumePath, "svc-token", body("arn:aws:iam::022707028066:role/Admin")); w.Code != 422 || len(roles.got) != 0 {
		t.Fatalf("outside the path: %d %v", w.Code, roles.got)
	}
	w := f.do("POST", awsAssumePath, "svc-token", body("arn:aws:iam::022707028066:role/quark-agents/data"))
	if w.Code != 200 {
		t.Fatalf("agent role: %d %s", w.Code, w.Body)
	}
	want := []string{
		"arn:aws:iam::022707028066:role/quark-agents/data quark-wrong-external-id quark-check " + guard,
		"arn:aws:iam::022707028066:role/quark-agents/data quark-org_1-abc quark-ada " + guard,
	}
	if strings.Join(roles.got, "|") != strings.Join(want, "|") {
		t.Fatalf("asked %v", roles.got)
	}
	roles.got, roles.anyExternalID = nil, true
	if w := f.do("POST", awsAssumePath, "svc-token", body("arn:aws:iam::022707028066:role/quark-agents/data")); w.Code != 422 || len(roles.got) != 1 {
		t.Fatalf("any external id: %d %v", w.Code, roles.got)
	}
}

// Roles an admin lets agents pass reach AWS as session tags, only with an agent role in Quark's own account, and only
// roles in that account outside /quark-agents/; other accounts' roles decide for themselves.
func TestPassRoles(t *testing.T) {
	const guard = "arn:aws:iam::022707028066:policy/quark/eks-quark-agent-guard"
	own, _ := ownAccountFromGuard(guard)
	f := newClusterFixture(t, 200)
	roles := &fakeRoles{}
	f.c.roles, f.c.own = roles, own
	body := func(role string, pass ...string) string {
		b, _ := json.Marshal(map[string]any{"role_arn": role, "external_id": "quark-org_1-abc", "session": "quark-ada", "pass_roles": pass})
		return string(b)
	}
	const agents = "arn:aws:iam::022707028066:role/quark-agents/Agents"
	w := f.do("POST", awsAssumePath, "svc-token", body(agents,
		"arn:aws:iam::022707028066:role/sandbox-cfn", "arn:aws:iam::022707028066:role/team/training-instance"))
	if w.Code != 200 {
		t.Fatalf("pass roles: %d %s", w.Code, w.Body)
	}
	want := []string{
		agents + " quark-wrong-external-id quark-check " + guard,
		agents + " quark-org_1-abc quark-ada " + guard + " sandbox-cfn,team/training-instance",
	}
	if strings.Join(roles.got, "|") != strings.Join(want, "|") {
		t.Fatalf("asked %v", roles.got)
	}
	many := make([]string, 11)
	for i := range many {
		many[i] = "arn:aws:iam::022707028066:role/r" + string(rune('a'+i))
	}
	for _, bad := range [][]string{
		{"arn:aws:iam::441809324821:role/sandbox-cfn"},
		{"arn:aws:iam::022707028066:role/quark-agents/Other"},
		{"arn:aws:iam::022707028066:user/ada"},
		many,
	} {
		roles.got = nil
		if w := f.do("POST", awsAssumePath, "svc-token", body(agents, bad...)); w.Code != 400 || len(roles.got) != 0 {
			t.Fatalf("%v: %d %v", bad, w.Code, roles.got)
		}
	}
	// Another account's role: its own policies decide, so nothing is tagged.
	roles.got = nil
	if w := f.do("POST", awsAssumePath, "svc-token", body("arn:aws:iam::441809324821:role/QuarkAgents", "arn:aws:iam::441809324821:role/x")); w.Code != 200 {
		t.Fatalf("other account: %d %s", w.Code, w.Body)
	}
	if roles.got[0] != "arn:aws:iam::441809324821:role/QuarkAgents quark-org_1-abc quark-ada" {
		t.Fatalf("asked %v", roles.got)
	}
}
