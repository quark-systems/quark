package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
)

// Users table item USER#<id>, GitHub attributes. Keep in sync with services/workspace-gateway/github.go, which writes
// the first version on connect. Other attributes (daily_limit_usd, ...) belong to bedrock-finops-proxy: UpdateItem only.
//
//	github_ct          B  KMS ciphertext of {"access_token","refresh_token"}, context {purpose, user}
//	github_access_exp  N  unix seconds        github_refresh_exp N  unix seconds
//	github_ver         N  bumped on every token write      github_lease_until N  refresh lease (unix seconds)
//	github_status      S  "ok" | "reauth_required"         github_login S, github_updated N (unix seconds)
//	bob_ct             B  KMS ciphertext of the user's Bob API key, context {purpose: bob-api-key, user}
//	kiro_ct            B  KMS ciphertext of the user's Kiro API key, context {purpose: kiro-api-key, user}
//	                      (both written by services/workspace-gateway/apikeys.go; same KMS key; decrypt only here)
const tokenPurpose = "github-user-token"

// apiKeyKind names an API key's attribute and the KMS encryption-context purpose that seals it. The purpose keeps the
// kinds apart: a ciphertext copied from one attribute to another does not decrypt. Same as workspace-gateway's.
type apiKeyKind struct {
	attr    string // USER# attribute <attr>_ct
	purpose string
}

var (
	bobAPIKey  = apiKeyKind{attr: "bob", purpose: "bob-api-key"}
	kiroAPIKey = apiKeyKind{attr: "kiro", purpose: "kiro-api-key"}
)

var errNoAPIKey = errors.New("no api key saved")

type kmsAPI interface {
	Encrypt(context.Context, *kms.EncryptInput, ...func(*kms.Options)) (*kms.EncryptOutput, error)
	Decrypt(context.Context, *kms.DecryptInput, ...func(*kms.Options)) (*kms.DecryptOutput, error)
}

type ddbAPI interface {
	GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error)
	UpdateItem(context.Context, *dynamodb.UpdateItemInput, ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
}

type sealedPair struct {
	Access  string `json:"access_token"`
	Refresh string `json:"refresh_token"`
}

// sealer encrypts a token pair under the KMS key. The encryption context binds a ciphertext to its user, so a blob
// copied into another user's item does not decrypt.
type sealer struct {
	kms   kmsAPI
	keyID string
}

func encContext(user string) map[string]string {
	return map[string]string{"purpose": tokenPurpose, "user": user}
}

func (s *sealer) seal(ctx context.Context, user, access, refresh string) ([]byte, error) {
	return s.sealIn(ctx, encContext(user), access, refresh)
}

func (s *sealer) sealIn(ctx context.Context, ec map[string]string, access, refresh string) ([]byte, error) {
	pt, _ := json.Marshal(sealedPair{access, refresh})
	out, err := s.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &s.keyID, Plaintext: pt, EncryptionContext: ec})
	if err != nil {
		return nil, err
	}
	return out.CiphertextBlob, nil
}

func (s *sealer) open(ctx context.Context, user string, ct []byte) (sealedPair, error) {
	return s.openIn(ctx, encContext(user), ct)
}

func (s *sealer) openIn(ctx context.Context, ec map[string]string, ct []byte) (sealedPair, error) {
	out, err := s.kms.Decrypt(ctx, &kms.DecryptInput{KeyId: &s.keyID, CiphertextBlob: ct, EncryptionContext: ec})
	if err != nil {
		return sealedPair{}, err
	}
	var p sealedPair
	if err := json.Unmarshal(out.Plaintext, &p); err != nil || p.Access == "" {
		return sealedPair{}, errors.New("sealed github token is malformed")
	}
	return p, nil
}

type awsStore struct {
	ddb   ddbAPI
	seal  *sealer
	table string
	// kind names whose token pair this store keeps; the zero value is a workspace user's GitHub sign-in (USER#<id>
	// github_*). chatgptKind keeps a person's ChatGPT sign-in (PERSON#<id> chatgpt_*, workspace-gateway
	// person_chatgpt.go).
	kind pairKind

	mu    sync.Mutex
	plain map[string]cachedPair // user -> last decrypted pair, so a request costs a GetItem but no KMS call
	keys  map[string]cachedPair // "<attr>#<user>" -> last decrypted API key (in pair.Access)
}

type cachedPair struct {
	ct   []byte
	pair sealedPair
}

// pairKind is where a token pair lives: the item, its attributes' prefix and the KMS encryption context.
type pairKind struct {
	pk, attr, purpose, who string
}

var (
	githubKind  = pairKind{pk: "USER#", attr: "github", purpose: tokenPurpose, who: "user"}
	chatgptKind = pairKind{pk: "PERSON#", attr: "chatgpt", purpose: "chatgpt-token", who: "person"}
	kiroSSOKind = pairKind{pk: "PERSON#", attr: "kirosso", purpose: "kiro-sso-token", who: "person"}
)

func (a *awsStore) pair() pairKind {
	if a.kind.pk == "" {
		return githubKind
	}
	return a.kind
}

func (a *awsStore) itemKey(user string) map[string]types.AttributeValue {
	return map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: a.pair().pk + user}}
}

// at names attribute <attr>_<name>, as github_ct or chatgpt_ver.
func (a *awsStore) at(name string) string { return a.pair().attr + "_" + name }

func (a *awsStore) encContext(user string) map[string]string {
	k := a.pair()
	return map[string]string{"purpose": k.purpose, k.who: user}
}

func key(user string) map[string]types.AttributeValue {
	return map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: "USER#" + user}}
}

func num(v int64) types.AttributeValue {
	return &types.AttributeValueMemberN{Value: strconv.FormatInt(v, 10)}
}

func getNum(item map[string]types.AttributeValue, k string) int64 {
	if v, ok := item[k].(*types.AttributeValueMemberN); ok {
		n, _ := strconv.ParseInt(v.Value, 10, 64)
		return n
	}
	return 0
}

func (a *awsStore) Get(ctx context.Context, user string) (*record, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{
		TableName: &a.table, Key: a.itemKey(user), ConsistentRead: aws.Bool(true),
		ProjectionExpression: aws.String(strings.Join([]string{a.at("ct"), a.at("access_exp"), a.at("refresh_exp"),
			a.at("ver"), a.at("lease_until"), a.at("status")}, ", ")),
	})
	if err != nil {
		return nil, err
	}
	ctAttr, ok := out.Item[a.at("ct")].(*types.AttributeValueMemberB)
	if !ok {
		return nil, nil
	}
	pair, err := a.decrypt(ctx, user, ctAttr.Value)
	if err != nil {
		return nil, err
	}
	st, _ := out.Item[a.at("status")].(*types.AttributeValueMemberS)
	return &record{
		Version: getNum(out.Item, a.at("ver")), Access: pair.Access, Refresh: pair.Refresh,
		AccessExp:  time.Unix(getNum(out.Item, a.at("access_exp")), 0),
		RefreshExp: time.Unix(getNum(out.Item, a.at("refresh_exp")), 0),
		LeaseUntil: time.Unix(getNum(out.Item, a.at("lease_until")), 0),
		Reauth:     st != nil && st.Value == "reauth_required",
	}, nil
}

func (a *awsStore) decrypt(ctx context.Context, user string, ct []byte) (sealedPair, error) {
	a.mu.Lock()
	c, ok := a.plain[user]
	a.mu.Unlock()
	if ok && bytes.Equal(c.ct, ct) {
		return c.pair, nil
	}
	p, err := a.seal.openIn(ctx, a.encContext(user), ct)
	if err != nil {
		return sealedPair{}, err
	}
	a.mu.Lock()
	a.plain[user] = cachedPair{ct: bytes.Clone(ct), pair: p}
	a.mu.Unlock()
	return p, nil
}

// expr spells out the #names in an update or condition expression as this store's attributes: #ct is github_ct
// for a GitHub sign-in and chatgpt_ct for a ChatGPT one.
func (a *awsStore) expr(e string) string {
	for _, n := range []string{"lease", "ver", "status", "updated", "ct", "ae", "re"} {
		attr := map[string]string{"ae": "access_exp", "re": "refresh_exp", "lease": "lease_until"}[n]
		if attr == "" {
			attr = n
		}
		e = strings.ReplaceAll(e, "#"+n, a.at(attr))
	}
	return e
}

// conditional runs an UpdateItem and reports false (not an error) when its condition fails.
func (a *awsStore) conditional(ctx context.Context, in *dynamodb.UpdateItemInput) (bool, error) {
	in.TableName = &a.table
	_, err := a.ddb.UpdateItem(ctx, in)
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return false, nil
	}
	return err == nil, err
}

func (a *awsStore) Lease(ctx context.Context, user string, version int64, until, now time.Time) (bool, error) {
	return a.conditional(ctx, &dynamodb.UpdateItemInput{
		Key:                 a.itemKey(user),
		UpdateExpression:    aws.String(a.expr("SET #lease = :until")),
		ConditionExpression: aws.String(a.expr("#ver = :v AND (attribute_not_exists(#lease) OR #lease < :now)")),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":until": num(until.Unix()), ":v": num(version), ":now": num(now.Unix()),
		},
	})
}

func (a *awsStore) SaveRefreshed(ctx context.Context, user string, version int64, r record) (bool, error) {
	ct, err := a.seal.sealIn(ctx, a.encContext(user), r.Access, r.Refresh)
	if err != nil {
		return false, err
	}
	return a.conditional(ctx, &dynamodb.UpdateItemInput{
		Key: a.itemKey(user),
		UpdateExpression: aws.String(a.expr("SET #ct = :ct, #ae = :ae, #re = :re, " +
			"#ver = :next, #status = :ok, #updated = :now REMOVE #lease")),
		ConditionExpression: aws.String(a.expr("#ver = :v")),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":ct": &types.AttributeValueMemberB{Value: ct}, ":ae": num(r.AccessExp.Unix()), ":re": num(r.RefreshExp.Unix()),
			":next": num(version + 1), ":v": num(version), ":ok": &types.AttributeValueMemberS{Value: "ok"},
			":now": num(time.Now().Unix()),
		},
	})
}

func (a *awsStore) MarkReauth(ctx context.Context, user string, version int64) error {
	_, err := a.conditional(ctx, &dynamodb.UpdateItemInput{
		Key:                 a.itemKey(user),
		UpdateExpression:    aws.String(a.expr("SET #status = :s REMOVE #lease")),
		ConditionExpression: aws.String(a.expr("#ver = :v")),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":s": &types.AttributeValueMemberS{Value: "reauth_required"}, ":v": num(version),
		},
	})
	return err
}

// APIKey returns user's API key of kind, decrypting only when its ciphertext changed.
func (a *awsStore) APIKey(ctx context.Context, user string, kind apiKeyKind) (string, error) {
	attr := kind.attr + "_ct"
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{
		TableName: &a.table, Key: key(user), ConsistentRead: aws.Bool(true), ProjectionExpression: aws.String(attr),
	})
	if err != nil {
		return "", err
	}
	ct, ok := out.Item[attr].(*types.AttributeValueMemberB)
	if !ok {
		return "", errNoAPIKey
	}
	cacheKey := kind.attr + "#" + user
	a.mu.Lock()
	c, hit := a.keys[cacheKey]
	a.mu.Unlock()
	if hit && bytes.Equal(c.ct, ct.Value) {
		return c.pair.Access, nil
	}
	k, err := a.seal.openAPIKey(ctx, user, kind, ct.Value)
	if err != nil {
		return "", err
	}
	a.mu.Lock()
	a.keys[cacheKey] = cachedPair{ct: bytes.Clone(ct.Value), pair: sealedPair{Access: k}}
	a.mu.Unlock()
	return k, nil
}

func (s *sealer) openAPIKey(ctx context.Context, user string, kind apiKeyKind, ct []byte) (string, error) {
	out, err := s.kms.Decrypt(ctx, &kms.DecryptInput{KeyId: &s.keyID, CiphertextBlob: ct,
		EncryptionContext: map[string]string{"purpose": kind.purpose, "user": user}})
	if err != nil {
		return "", err
	}
	if len(out.Plaintext) == 0 {
		return "", errors.New("sealed " + kind.attr + " api key is empty")
	}
	return string(out.Plaintext), nil
}
