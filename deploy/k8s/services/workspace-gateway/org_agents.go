package main

// Org-provided agents (Quark Cloud's org setting, spec K19): an org admin gives the org one model key per agent kind,
// and every Cluster of the org uses it at its egress, so the key never enters a Cluster's sandbox and Quark Cloud keeps
// none either. Quark Cloud hands the key to this gateway, which seals it with KMS into the users table (ORG#<org>), and
// github-credential-provider unseals it for a Cluster's actor (CLUSTER#<dp> names the Cluster's org). The core's
// egress policy gets the kind's rules (egress-rules-org-agent-<kind>.yaml). quarkd learns the kinds from Quark Cloud
// and gives the harness a placeholder key instead of asking anyone to sign in.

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

// orgAgentKinds are the agents an org can provide, each with its own rules file. Keep in step with
// github-credential-provider's orgAgentKinds and quarkd's org agents.
var orgAgentKinds = []string{"anthropic", "bob", "kiro"}

// orgID is quark-control's org id: org_ and lowercase hex or base32.
var orgID = regexp.MustCompile(`^org_[a-z0-9]{1,58}$`)

// orgAgentKeyMax bounds a key's size: model keys are a few hundred bytes.
const orgAgentKeyMax = 4096

func orgAgentRulesFile(kind string) string { return "egress-rules-org-agent-" + kind + ".yaml" }

// orgAgentStore keeps org-provided agent keys and which org each Cluster belongs to.
type orgAgentStore interface {
	// SetClusterOrg records the org a Cluster belongs to (Quark Cloud says so when it makes the Cluster).
	SetClusterOrg(ctx context.Context, dp, org string) error
	// ClusterOrg is the Cluster's org; "" when not recorded.
	ClusterOrg(ctx context.Context, dp string) (string, error)
	SaveAgent(ctx context.Context, org, kind, key string) error
	DeleteAgent(ctx context.Context, org, kind string) error
	// Agents are the kinds the org provides, sorted.
	Agents(ctx context.Context, org string) ([]string, error)
	// SetTracker turns the org's tracker of kind on at host ("" turns it off): trackers.go.
	SetTracker(ctx context.Context, org, kind, host string) error
	// Trackers are the trackers the org has on: kind -> host.
	Trackers(ctx context.Context, org string) (map[string]string, error)
}

// awsOrgAgents keeps ORG#<org> {agent_<kind>: ciphertext} and CLUSTER#<dp> {org} in the users table. The encryption
// context names the purpose, the org and the kind: a ciphertext copied to another org or kind does not decrypt.
type awsOrgAgents struct {
	ddb          orgAgentDDB
	kms          clusterKMS
	table, keyID string
}

type orgAgentDDB interface {
	clusterDDB
	UpdateItem(context.Context, *dynamodb.UpdateItemInput, ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
}

func orgAgentContext(org, kind string) map[string]string {
	return map[string]string{"purpose": "org-agent-key", "org": org, "kind": kind}
}

func pkValue(pk string) map[string]types.AttributeValue {
	return map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: pk}}
}

func (a *awsOrgAgents) SetClusterOrg(ctx context.Context, dp, org string) error {
	// Only a Cluster this gateway made (its secrets key makes the item): an item made here first would block SaveKey.
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp),
		ConditionExpression:       aws.String("attribute_exists(pk) AND attribute_not_exists(deleting_at)"),
		UpdateExpression:          aws.String("SET #o = :o"),
		ExpressionAttributeNames:  map[string]string{"#o": "org"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":o": &types.AttributeValueMemberS{Value: org}}})
	return err
}

func (a *awsOrgAgents) ClusterOrg(ctx context.Context, dp string) (string, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp),
		ProjectionExpression: aws.String("#o"), ExpressionAttributeNames: map[string]string{"#o": "org"}})
	if err != nil {
		return "", err
	}
	if v, ok := out.Item["org"].(*types.AttributeValueMemberS); ok {
		return v.Value, nil
	}
	return "", nil
}

func (a *awsOrgAgents) SaveAgent(ctx context.Context, org, kind, key string) error {
	out, err := a.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &a.keyID, Plaintext: []byte(key), EncryptionContext: orgAgentContext(org, kind)})
	if err != nil {
		return err
	}
	_, err = a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("ORG#" + org),
		UpdateExpression:          aws.String("SET #k = :k"),
		ExpressionAttributeNames:  map[string]string{"#k": "agent_" + kind},
		ExpressionAttributeValues: map[string]types.AttributeValue{":k": &types.AttributeValueMemberB{Value: out.CiphertextBlob}}})
	return err
}

func (a *awsOrgAgents) DeleteAgent(ctx context.Context, org, kind string) error {
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("ORG#" + org),
		UpdateExpression: aws.String("REMOVE #k"), ExpressionAttributeNames: map[string]string{"#k": "agent_" + kind}})
	return err
}

func (a *awsOrgAgents) Agents(ctx context.Context, org string) ([]string, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("ORG#" + org), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return nil, err
	}
	var kinds []string
	for attr := range out.Item {
		if k, ok := strings.CutPrefix(attr, "agent_"); ok && slices.Contains(orgAgentKinds, k) {
			kinds = append(kinds, k)
		}
	}
	slices.Sort(kinds)
	return kinds, nil
}

// clusterAgents are the agent kinds a Cluster's org provides; none without a store or a recorded org.
func (c *clusters) clusterAgents(ctx context.Context, dp string) ([]string, error) {
	if c.agents == nil {
		return nil, nil
	}
	org, err := c.agents.ClusterOrg(ctx, dp)
	if err != nil || org == "" {
		return nil, err
	}
	return c.agents.Agents(ctx, org)
}

// manageOrgAgent serves Quark Cloud's /_orgs/<org>/agents[/<kind>]:
//   - GET .../agents: {"agents": [kinds]}
//   - PUT .../agents/<kind> {"key", "clusters": [dp]}: seals the key, then records each listed Cluster as the org's
//     and gives it the kind's egress rules
//   - DELETE .../agents/<kind> {"clusters": [dp]}: removes it, likewise
func (c *clusters) manageOrgAgent(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "Quark Cloud's token is required")
		return
	}
	if c.agents == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster keeps no org agents")
		return
	}
	parts := strings.Split(strings.TrimPrefix(r.URL.Path, "/_orgs/"), "/")
	if len(parts) == 3 && orgID.MatchString(parts[0]) && parts[1] == "trackers" {
		c.manageOrgTracker(w, r, parts[0], parts[2])
		return
	}
	if len(parts) < 2 || len(parts) > 3 || !orgID.MatchString(parts[0]) || parts[1] != "agents" {
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	org := parts[0]
	if len(parts) == 2 {
		if r.Method != http.MethodGet {
			clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
			return
		}
		kinds, err := c.agents.Agents(r.Context(), org)
		if err != nil {
			slog.Error("org agents", "org", org, "err", err)
			clusterError(w, http.StatusBadGateway, "store", "the org's agents couldn't be read")
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string][]string{"agents": append([]string{}, kinds...)})
		return
	}
	kind := parts[2]
	if !slices.Contains(orgAgentKinds, kind) {
		clusterError(w, http.StatusNotFound, "not_found", "no such agent kind")
		return
	}
	var body struct {
		Key      string   `json:"key"`
		Clusters []string `json:"clusters"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, orgAgentKeyMax+64*1024)).Decode(&body); err != nil && !errors.Is(err, io.EOF) {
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
		if key == "" || len(key) > orgAgentKeyMax || strings.ContainsAny(key, "\r\n") {
			clusterError(w, http.StatusBadRequest, "bad_request", "the key must be one line")
			return
		}
		err = c.agents.SaveAgent(r.Context(), org, kind, key)
	case http.MethodDelete:
		err = c.agents.DeleteAgent(r.Context(), org, kind)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT or DELETE")
		return
	}
	if err != nil {
		slog.Error("org agent", "org", org, "kind", kind, "err", err)
		clusterError(w, http.StatusBadGateway, "store", "the org's agent couldn't be saved")
		return
	}
	slog.Info("org agent", "org", org, "kind", kind, "method", r.Method, "clusters", len(body.Clusters))
	// Quark Cloud lists the org's Clusters: each is recorded as the org's (a Cluster made before Quark Cloud named
	// orgs has none yet) and gets the rules now.
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 30*time.Second)
	defer cancel()
	for _, dp := range body.Clusters {
		if err := c.agents.SetClusterOrg(ctx, dp, org); err != nil {
			slog.Warn("cluster org", "dp", dp, "err", err)
			continue
		}
		c.resyncCore(ctx, dp)
	}
	w.WriteHeader(http.StatusNoContent)
}

// resyncCore puts the egress policies of a core and its worker hosts again after its org's agents changed. quarkd
// learns the kinds from Quark Cloud, which keeps which kinds an org provides (never the keys).
func (c *clusters) resyncCore(ctx context.Context, dp string) {
	opts, err := c.coreEgress(ctx, dp)
	if err == nil {
		err = c.g.prov.EgressPolicy(ctx, clusterRef(dp), coreTemplate, opts)
	}
	if err != nil {
		slog.Warn("cluster egress policy", "dp", dp, "err", err)
		return
	}
	if c.workers == nil {
		return
	}
	actors, err := c.workers.actors.ListActors(ctx, clusterRef(dp).atespace)
	if err != nil {
		slog.Warn("cluster worker hosts", "dp", dp, "err", err)
		return
	}
	for _, a := range actors {
		if name := a.GetMetadata().GetName(); strings.HasPrefix(name, workerPrefix) {
			ref := actorRef{atespace: clusterRef(dp).atespace, name: name}
			wopts, err := c.workerEgress(ctx, dp, strings.TrimPrefix(name, workerPrefix), opts)
			if err != nil {
				slog.Warn("worker egress", "dp", dp, "machine", name, "err", err)
				continue
			}
			if err := c.g.prov.EgressPolicy(ctx, ref, workerTemplate, wopts); err != nil {
				slog.Warn("worker egress policy", "dp", dp, "machine", name, "err", err)
			}
		}
	}
}

// orgAgentRules are the egress rules for the kinds, from the files beside egress-policy.yaml.
func (p *ateProvisioner) orgAgentRules(kinds []string) ([]*ateapi.EgressRule, error) {
	var rules []*ateapi.EgressRule
	for _, k := range kinds {
		f, err := loadProto[ateapi.EgressPolicy](filepath.Join(filepath.Dir(p.egressFile), orgAgentRulesFile(k)))
		if err != nil {
			return nil, fmt.Errorf("org agent %s rules: %w", k, err)
		}
		rules = append(rules, f.Rules...)
	}
	return rules, nil
}
