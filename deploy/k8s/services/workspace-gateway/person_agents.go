package main

// A person's own agent sign-ins (Quark Cloud's You page): someone gives Quark Cloud a Claude token (`claude
// setup-token`), a Kiro key or a Bob key once, and every project runtime they own uses it at its egress. Like the org's
// agents (org_agents.go) the key never enters a runtime and Quark Cloud keeps none: Quark Cloud hands it to this
// gateway, which seals it with KMS into the users table (PERSON#<user>), and github-credential-provider unseals it for
// an actor of a runtime whose owner it is (CLUSTER#<dp> {owner}). A runtime is its owner's alone, so the key is never
// added to anyone else's requests. quarkd learns the kinds from Quark Cloud and keeps a placeholder account for each.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// personAgentKinds are the sign-ins a person can keep here: agents, each with its own rules file, and issue trackers
// (trackers.go), whose rules a runtime gets only where its org has the tracker on. "chatgpt" is Codex signed in with
// a ChatGPT plan (person_chatgpt.go): a token pair the credential provider refreshes, not a key. "anthropic" is Claude
// Code with an Anthropic API key (x-api-key), where "claude" is a subscription's token. "kiro-sso" is Kiro signed in
// with a Builder ID (person_kiro_sso.go), refreshed like "chatgpt", where "kiro" is a key. Keep in step with
// github-credential-provider's personAgentKinds, quark-control's PERSON_AGENT_KINDS and quarkd's person_agents.
var personAgentKinds = []string{"anthropic", "bob", "chatgpt", "claude", "codex", "jira", "kiro", "kiro-sso", "linear"}

// personID is quark-control's user id: usr_ and lowercase hex.
var personID = regexp.MustCompile(`^usr_[a-z0-9]{1,58}$`)

func personAgentRulesFile(kind string) string { return "egress-rules-person-agent-" + kind + ".yaml" }

// personAgentStore keeps people's agent keys and whose each runtime is.
type personAgentStore interface {
	// SetClusterOwner records whose runtime dp is (Quark Cloud says so when it makes it, and when the owner's keys change).
	SetClusterOwner(ctx context.Context, dp, person string) error
	// ReleaseCluster forgets that dp is person's (they left its org), if it still is.
	ReleaseCluster(ctx context.Context, dp, person string) error
	// ClusterOwner is the runtime's owner; "" when not recorded.
	ClusterOwner(ctx context.Context, dp string) (string, error)
	SaveAgent(ctx context.Context, person, kind, key string) error
	// SaveChatGPT keeps a ChatGPT sign-in's tokens as a new version, for github-credential-provider to refresh.
	SaveChatGPT(ctx context.Context, person string, t chatgptTokens) error
	// SaveKiroSSO keeps a Builder ID sign-in's tokens as a new version, for github-credential-provider to refresh.
	SaveKiroSSO(ctx context.Context, person string, t kiroSSOTokens) error
	DeleteAgent(ctx context.Context, person, kind string) error
	// Agents are the kinds the person keeps, sorted.
	Agents(ctx context.Context, person string) ([]string, error)
}

// awsPersonAgents keeps PERSON#<user> {agent_<kind>: ciphertext} and CLUSTER#<dp> {owner} in the users table. The
// encryption context names the purpose, the person and the kind: a ciphertext copied to someone else does not decrypt.
type awsPersonAgents struct {
	ddb          orgAgentDDB
	kms          clusterKMS
	table, keyID string
}

func personAgentContext(person, kind string) map[string]string {
	return map[string]string{"purpose": "person-agent-key", "person": person, "kind": kind}
}

func (a *awsPersonAgents) SetClusterOwner(ctx context.Context, dp, person string) error {
	// Only a runtime this gateway made (its secrets key makes the item).
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp),
		ConditionExpression:       aws.String("attribute_exists(pk) AND attribute_not_exists(deleting_at)"),
		UpdateExpression:          aws.String("SET #o = :o"),
		ExpressionAttributeNames:  map[string]string{"#o": "owner"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":o": &types.AttributeValueMemberS{Value: person}}})
	return err
}

func (a *awsPersonAgents) ReleaseCluster(ctx context.Context, dp, person string) error {
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp),
		ConditionExpression:       aws.String("#o = :o"),
		UpdateExpression:          aws.String("REMOVE #o"),
		ExpressionAttributeNames:  map[string]string{"#o": "owner"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":o": &types.AttributeValueMemberS{Value: person}}})
	var cond *types.ConditionalCheckFailedException
	if errors.As(err, &cond) {
		return nil // someone else's, or nobody's
	}
	return err
}

func (a *awsPersonAgents) ClusterOwner(ctx context.Context, dp string) (string, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp), ConsistentRead: aws.Bool(true),
		ProjectionExpression: aws.String("#o"), ExpressionAttributeNames: map[string]string{"#o": "owner"}})
	if err != nil {
		return "", err
	}
	if v, ok := out.Item["owner"].(*types.AttributeValueMemberS); ok {
		return v.Value, nil
	}
	return "", nil
}

func (a *awsPersonAgents) SaveAgent(ctx context.Context, person, kind, key string) error {
	out, err := a.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &a.keyID, Plaintext: []byte(key), EncryptionContext: personAgentContext(person, kind)})
	if err != nil {
		return err
	}
	_, err = a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person),
		UpdateExpression:          aws.String("SET #k = :k"),
		ExpressionAttributeNames:  map[string]string{"#k": "agent_" + kind},
		ExpressionAttributeValues: map[string]types.AttributeValue{":k": &types.AttributeValueMemberB{Value: out.CiphertextBlob}}})
	return err
}

func (a *awsPersonAgents) DeleteAgent(ctx context.Context, person, kind string) error {
	if kind == "chatgpt" {
		return a.deleteChatGPT(ctx, person)
	}
	if kind == kiroSSOKind {
		return a.deleteKiroSSO(ctx, person)
	}
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person),
		UpdateExpression: aws.String("REMOVE #k"), ExpressionAttributeNames: map[string]string{"#k": "agent_" + kind}})
	return err
}

func (a *awsPersonAgents) Agents(ctx context.Context, person string) ([]string, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return nil, err
	}
	var kinds []string
	for attr := range out.Item {
		if k, ok := strings.CutPrefix(attr, "agent_"); ok && slices.Contains(personAgentKinds, k) {
			kinds = append(kinds, k)
		}
	}
	if _, ok := out.Item[chatgptAttr+"_ct"]; ok {
		kinds = append(kinds, "chatgpt")
	}
	if _, ok := out.Item[kiroSSOAttr+"_ct"]; ok {
		kinds = append(kinds, kiroSSOKind)
	}
	slices.Sort(kinds)
	return kinds, nil
}

// clusterPersonAgents are the sign-ins a runtime's owner keeps; none without a store or a recorded owner.
func (c *clusters) clusterPersonAgents(ctx context.Context, dp string) ([]string, error) {
	if c.people == nil {
		return nil, nil
	}
	owner, err := c.people.ClusterOwner(ctx, dp)
	if err != nil || owner == "" {
		return nil, err
	}
	return c.people.Agents(ctx, owner)
}

// managePersonAgent serves Quark Cloud's /_people/<user>/agents[/<kind>]:
//   - GET .../agents: {"agents": [kinds]}
//   - PUT .../agents/<kind> {"key", "clusters": [dp]}: seals the key, then records each listed runtime as the
//     person's and gives it the kind's egress rules
//   - DELETE .../agents/<kind> {"clusters": [dp]}: removes it, likewise
//   - DELETE .../clusters {"clusters": [dp]}: the person left those runtimes' org, so their sign-ins stop going into
//     them
//   - PUT .../clusters {"clusters": [dp]}: they came back, so the runtimes they kept are theirs again
//   - PUT .../github: their GitHub sign-in (person_github.go)
func (c *clusters) managePersonAgent(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "Quark Cloud's token is required")
		return
	}
	parts := strings.Split(strings.TrimPrefix(r.URL.Path, "/_people/"), "/")
	if len(parts) == 2 && personID.MatchString(parts[0]) && parts[1] == "github" {
		c.putPersonGitHub(w, r, parts[0]) // person_github.go
		return
	}
	if c.people == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster keeps no one's agents")
		return
	}
	if len(parts) == 2 && personID.MatchString(parts[0]) && parts[1] == "clusters" {
		c.releasePersonClusters(w, r, parts[0])
		return
	}
	if len(parts) < 2 || len(parts) > 3 || !personID.MatchString(parts[0]) || parts[1] != "agents" {
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	person := parts[0]
	if len(parts) == 2 {
		if r.Method != http.MethodGet {
			clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
			return
		}
		kinds, err := c.people.Agents(r.Context(), person)
		if err != nil {
			slog.Error("person agents", "person", person, "err", err)
			clusterError(w, http.StatusBadGateway, "store", "the person's agents couldn't be read")
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string][]string{"agents": append([]string{}, kinds...)})
		return
	}
	kind := parts[2]
	if !slices.Contains(personAgentKinds, kind) {
		clusterError(w, http.StatusNotFound, "not_found", "no such agent kind")
		return
	}
	var body struct {
		Key      string   `json:"key"`
		Clusters []string `json:"clusters"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, chatgptTokensMax+64*1024)).Decode(&body); err != nil && !errors.Is(err, io.EOF) {
		clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"key\": ..., \"clusters\": [...]}")
		return
	}
	for _, dp := range body.Clusters {
		if !dataPlaneID.MatchString(dp) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not a data plane id: "+dp)
			return
		}
	}
	var err error
	switch r.Method {
	case http.MethodPut:
		key := strings.TrimSpace(body.Key)
		if kind == "chatgpt" {
			t, ok := parseChatGPTTokens(key, time.Now())
			if !ok {
				clusterError(w, http.StatusBadRequest, "bad_request", "expected a ChatGPT access and refresh token")
				return
			}
			err = c.people.SaveChatGPT(r.Context(), person, t)
			break
		}
		if kind == kiroSSOKind {
			t, ok := parseKiroSSOTokens(key, time.Now())
			if !ok {
				clusterError(w, http.StatusBadRequest, "bad_request", "expected a Builder ID access and refresh token and their client")
				return
			}
			err = c.people.SaveKiroSSO(r.Context(), person, t)
			break
		}
		if key == "" || len(key) > orgAgentKeyMax || strings.ContainsAny(key, "\r\n") {
			clusterError(w, http.StatusBadRequest, "bad_request", "the key must be one line")
			return
		}
		err = c.people.SaveAgent(r.Context(), person, kind, key)
	case http.MethodDelete:
		err = c.people.DeleteAgent(r.Context(), person, kind)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT or DELETE")
		return
	}
	if err != nil {
		slog.Error("person agent", "person", person, "kind", kind, "err", err)
		clusterError(w, http.StatusBadGateway, "store", "the person's agent couldn't be saved")
		return
	}
	slog.Info("person agent", "person", person, "kind", kind, "method", r.Method, "clusters", len(body.Clusters))
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 30*time.Second)
	defer cancel()
	for _, dp := range body.Clusters {
		if err := c.people.SetClusterOwner(ctx, dp, person); err != nil {
			slog.Warn("cluster owner", "dp", dp, "err", err)
			continue
		}
		c.resyncCore(ctx, dp)
	}
	w.WriteHeader(http.StatusNoContent)
}

func (c *clusters) releasePersonClusters(w http.ResponseWriter, r *http.Request, person string) {
	if r.Method != http.MethodDelete && r.Method != http.MethodPut {
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT or DELETE")
		return
	}
	var body struct {
		Clusters []string `json:"clusters"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 64*1024)).Decode(&body); err != nil {
		clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"clusters\": [...]}")
		return
	}
	for _, dp := range body.Clusters {
		if !dataPlaneID.MatchString(dp) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not a data plane id: "+dp)
			return
		}
	}
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 30*time.Second)
	defer cancel()
	for _, dp := range body.Clusters {
		var err error
		if r.Method == http.MethodPut {
			err = c.people.SetClusterOwner(ctx, dp, person)
		} else {
			err = c.people.ReleaseCluster(ctx, dp, person)
		}
		if err != nil {
			slog.Error("person cluster", "dp", dp, "method", r.Method, "err", err)
			clusterError(w, http.StatusBadGateway, "store", "the runtime's owner couldn't be recorded")
			return
		}
		c.resyncCore(ctx, dp)
	}
	slog.Info("person clusters", "person", person, "method", r.Method, "clusters", len(body.Clusters))
	w.WriteHeader(http.StatusNoContent)
}

// personAgentRules are the egress rules for the kinds, from the files beside egress-policy.yaml.
func (p *ateProvisioner) personAgentRules(kinds []string) ([]*ateapi.EgressRule, error) {
	var rules []*ateapi.EgressRule
	for _, k := range kinds {
		f, err := loadProto[ateapi.EgressPolicy](filepath.Join(filepath.Dir(p.egressFile), personAgentRulesFile(k)))
		if err != nil {
			return nil, fmt.Errorf("person agent %s rules: %w", k, err)
		}
		rules = append(rules, f.Rules...)
	}
	return rules, nil
}

// personOverOrg names, for each person kind, the org kind whose hosts it shares. The edge adds one credential per
// host and doesn't look at the placeholder, so a runtime gets the owner's own sign-in and not the org's there.
var personOverOrg = map[string]string{"anthropic": "anthropic", "claude": "anthropic", "bob": "bob", "kiro": "kiro", "kiro-sso": "kiro"}

// withoutOverlap is the org kinds whose hosts none of the person kinds use.
func withoutOverlap(org, person []string) []string {
	var keep []string
	for _, o := range org {
		if !slices.ContainsFunc(person, func(p string) bool { return personOverOrg[p] == o }) {
			keep = append(keep, o)
		}
	}
	return keep
}
