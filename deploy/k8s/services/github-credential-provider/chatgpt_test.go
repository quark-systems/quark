package main

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github-credential-provider/credprovider"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func fakeJWT(exp int64) string {
	return "e30." + base64.RawURLEncoding.EncodeToString([]byte(fmt.Sprintf(`{"exp":%d}`, exp))) + ".sig"
}

func TestParseChatGPTRefresh(t *testing.T) {
	now := time.Unix(1000, 0)
	for _, c := range []struct {
		name   string
		status int
		body   string
		bad    bool // errBadRefresh: the person signs in again
		ok     bool
		life   time.Duration
		rt     string
	}{
		{"rotated", 200, `{"access_token":"a","refresh_token":"r2","expires_in":3600}`, false, true, time.Hour, "r2"},
		{"kept refresh token", 200, `{"access_token":"a","expires_in":60}`, false, true, time.Minute, "r1"},
		{"expiry from the token", 200, `{"access_token":"` + fakeJWT(1600) + `","refresh_token":"r2"}`, false, true, 600 * time.Second, "r2"},
		{"no expiry", 200, `{"access_token":"opaque","refresh_token":"r2"}`, false, false, 0, ""},
		{"no access token", 200, `{"refresh_token":"r2"}`, false, false, 0, ""},
		{"refused", 401, `{"error":{"code":"refresh_token_reused"}}`, true, false, 0, ""},
		{"expired", 400, `{"error":"invalid_grant"}`, true, false, 0, ""},
		{"outage", 503, ``, false, false, 0, ""},
	} {
		p, err := parseChatGPTRefresh(c.status, []byte(c.body), now, "r1")
		if errors.Is(err, errBadRefresh) != c.bad || (err == nil) != c.ok {
			t.Errorf("%s: %v", c.name, err)
			continue
		}
		if c.ok && (p.AccessExpiresIn != c.life || p.Refresh != c.rt || p.RefreshExpires != chatgptRefreshFor) {
			t.Errorf("%s: %+v", c.name, p)
		}
		if err != nil && strings.Contains(err.Error(), "r2") {
			t.Errorf("%s: error carries a token: %v", c.name, err)
		}
	}
}

// The refresh is Codex's own: its public client, a JSON body, the refresh token it was given.
func TestOpenAIRefreshRequest(t *testing.T) {
	var got map[string]string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		b, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(b, &got)
		if r.Method != http.MethodPost || r.Header.Get("Content-Type") != "application/json" {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		_, _ = w.Write([]byte(`{"access_token":"a2","refresh_token":"r2","expires_in":864000}`))
	}))
	defer srv.Close()
	o := &openaiOAuth{tokenURL: srv.URL, clientID: chatgptClientID, client: srv.Client()}
	p, err := o.Refresh(context.Background(), "r1")
	if err != nil || p.Access != "a2" || p.Refresh != "r2" || p.AccessExpiresIn != 240*time.Hour {
		t.Fatalf("%+v %v", p, err)
	}
	if got["client_id"] != "app_EMoamEEZ73f0CkXaXp7hrann" || got["grant_type"] != "refresh_token" || got["refresh_token"] != "r1" {
		t.Fatalf("body %v", got)
	}
}

// recordingDDB serves GetItem from a map and records UpdateItem calls.
type recordingDDB struct {
	itemDDB
	updates []*dynamodb.UpdateItemInput
}

func (d *recordingDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	d.updates = append(d.updates, in)
	return &dynamodb.UpdateItemOutput{}, nil
}

// A person's ChatGPT sign-in is read from and written to PERSON#<id> chatgpt_*, sealed for that person and purpose.
func TestChatGPTStore(t *testing.T) {
	k := newFakeKMS()
	ctx := context.Background()
	seal := &sealer{kms: k, keyID: "k"}
	mine, _ := seal.sealIn(ctx, map[string]string{"purpose": "chatgpt-token", "person": "usr_1"}, "at", "rt")
	github, _ := seal.sealIn(ctx, map[string]string{"purpose": tokenPurpose, "user": "usr_2"}, "ghu", "ghr")
	n := func(v int64) types.AttributeValue { return &types.AttributeValueMemberN{Value: fmt.Sprint(v)} }
	ddb := &recordingDDB{itemDDB: itemDDB{items: map[string]map[string]types.AttributeValue{
		"PERSON#usr_1": {"chatgpt_ct": &types.AttributeValueMemberB{Value: mine}, "chatgpt_ver": n(3),
			"chatgpt_access_exp": n(2000), "chatgpt_refresh_exp": n(9000)},
		"PERSON#usr_2": {"chatgpt_ct": &types.AttributeValueMemberB{Value: github}},
		"USER#usr_3":   {"github_ct": &types.AttributeValueMemberB{Value: mine}},
	}}}
	st := &awsStore{ddb: ddb, table: "users", seal: seal, kind: chatgptKind, plain: map[string]cachedPair{}, keys: map[string]cachedPair{}}
	r, err := st.Get(ctx, "usr_1")
	if err != nil || r == nil || r.Access != "at" || r.Refresh != "rt" || r.Version != 3 || r.AccessExp != time.Unix(2000, 0) {
		t.Fatalf("get: %+v %v", r, err)
	}
	if _, err := st.Get(ctx, "usr_2"); err == nil {
		t.Fatal("a GitHub token opened as a ChatGPT sign-in")
	}
	if r, err := st.Get(ctx, "usr_3"); r != nil || err != nil {
		t.Fatalf("a USER# item read as a person's: %+v %v", r, err)
	}
	_, _ = st.Lease(ctx, "usr_1", 3, time.Unix(100, 0), time.Unix(50, 0))
	_, _ = st.SaveRefreshed(ctx, "usr_1", 3, record{Access: "a2", Refresh: "r2", AccessExp: time.Unix(3000, 0), RefreshExp: time.Unix(9000, 0)})
	_ = st.MarkReauth(ctx, "usr_1", 4)
	if len(ddb.updates) != 3 {
		t.Fatalf("updates %d", len(ddb.updates))
	}
	for _, u := range ddb.updates {
		pk := u.Key["pk"].(*types.AttributeValueMemberS).Value
		expr := *u.UpdateExpression + " " + *u.ConditionExpression
		if pk != "PERSON#usr_1" || strings.Contains(expr, "github_") || !strings.Contains(expr, "chatgpt_ver") {
			t.Errorf("update %s: %s", pk, expr)
		}
	}
	if want := "SET chatgpt_ct = :ct, chatgpt_access_exp = :ae, chatgpt_refresh_exp = :re, chatgpt_ver = :next, " +
		"chatgpt_status = :ok, chatgpt_updated = :now REMOVE chatgpt_lease_until"; *ddb.updates[1].UpdateExpression != want {
		t.Errorf("save: %s", *ddb.updates[1].UpdateExpression)
	}
	ct := ddb.updates[1].ExpressionAttributeValues[":ct"].(*types.AttributeValueMemberB).Value
	if p, err := seal.openIn(ctx, map[string]string{"purpose": "chatgpt-token", "person": "usr_1"}, ct); err != nil || p.Access != "a2" {
		t.Fatalf("saved pair: %+v %v", p, err)
	}
}

// A runtime's Codex gets its owner's ChatGPT token, and nobody else's.
func TestFetchSecretOwnerChatGPT(t *testing.T) {
	dp := "dp_" + dpHex
	s := &server{tokens: fakeTokens{}, keys: fakeKeys{}, clusters: fakeClusters{},
		owners: fakeOwners{dp: "usr_1"}, chatgpt: fakeTokens{"usr_1": "at_owner"}}
	fetch := func() (string, codes.Code) {
		r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: chatgptURI,
			ActorSpiffeId: "spiffe://substrate-actor.local/actor/dp-" + dpHex + "/worker-1"})
		return string(r.GetOpaqueBytes()), status.Code(err)
	}
	if got, c := fetch(); c != codes.OK || got != "at_owner" {
		t.Fatalf("owner: %q %v", got, c)
	}
	s.owners = fakeOwners{dp: "usr_2"}
	if _, c := fetch(); c != codes.NotFound {
		t.Fatalf("an owner without one: %v", c)
	}
	s.owners, s.chatgpt = fakeOwners{dp: "usr_1"}, reauthTokens{}
	if _, c := fetch(); c != codes.NotFound {
		t.Fatalf("refused refresh: %v", c)
	}
	s.chatgpt = nil
	if _, c := fetch(); c != codes.NotFound {
		t.Fatalf("no store: %v", c)
	}
	// A workspace user gets nothing for it.
	r, err := s.FetchSecret(context.Background(), &credprovider.FetchSecretRequest{Uri: chatgptURI,
		ActorSpiffeId: "spiffe://substrate-actor.local/actor/u-jesse/workspace"})
	if err == nil || r != nil {
		t.Fatalf("workspace: %v", err)
	}
}
