package main

// Quark Clusters (Quark Cloud on this cluster, services/workspace-gateway/clusters.go): a Cluster's actors live in
// atespace dp-<id> and act as their org's GitHub App installation, whose token Quark Cloud mints. The core holds only
// a placeholder (quark-control's EGRESS_GITHUB_TOKEN); this provider takes the real token from Quark Cloud with the
// cluster API token and hands it to atenet-egress.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
)

// clusterAtespace is a Cluster's atespace: dp- and the data plane id's 32 hex digits (workspace-gateway clusterRef).
var clusterAtespace = regexp.MustCompile(`^dp-([0-9a-f]{32})$`)

// tokenMargin: a cached installation token (an hour long) is replaced this long before it expires.
const tokenMargin = 10 * time.Minute

type clusterTokens interface {
	// Access is the installation token for data plane dp (dp_<hex>); errNotConnected while its org has none linked.
	Access(ctx context.Context, dp string) (string, error)
}

// quarkCloudTokens asks Quark Cloud's POST /v1/data-planes/<dp>/github-token, as the Quark Cluster.
type quarkCloudTokens struct {
	url, token string // QUARK_CLOUD_INTERNAL_URL, CLUSTER_API_TOKEN
	client     *http.Client
	now        func() time.Time

	mu    sync.Mutex
	cache map[string]*clusterToken
}

type clusterToken struct {
	mu      sync.Mutex // one fetch per Cluster at a time
	token   string
	expires time.Time
}

func newQuarkCloudTokens(url, token string) *quarkCloudTokens {
	return &quarkCloudTokens{url: strings.TrimRight(url, "/"), token: token, client: &http.Client{Timeout: 15 * time.Second},
		now: time.Now, cache: map[string]*clusterToken{}}
}

func (q *quarkCloudTokens) Access(ctx context.Context, dp string) (string, error) {
	q.mu.Lock()
	e, ok := q.cache[dp]
	if !ok {
		e = &clusterToken{}
		q.cache[dp] = e
	}
	q.mu.Unlock()
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.token != "" && q.now().Before(e.expires.Add(-tokenMargin)) {
		return e.token, nil
	}
	tok, exp, err := q.fetch(ctx, dp)
	if err != nil {
		return "", err
	}
	e.token, e.expires = tok, exp
	return tok, nil
}

func (q *quarkCloudTokens) fetch(ctx context.Context, dp string) (string, time.Time, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, q.url+"/v1/data-planes/"+dp+"/github-token", nil)
	if err != nil {
		return "", time.Time{}, err
	}
	req.Header.Set("Authorization", "Bearer "+q.token)
	resp, err := q.client.Do(req)
	if err != nil {
		return "", time.Time{}, fmt.Errorf("quark cloud: %w", err)
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 64<<10))
	switch resp.StatusCode {
	case http.StatusOK:
	case http.StatusConflict: // not_linked: the org has no installation
		return "", time.Time{}, errNotConnected
	default: // never the body: it may carry a token
		return "", time.Time{}, fmt.Errorf("quark cloud github-token: HTTP %d", resp.StatusCode)
	}
	var r struct {
		Token     string    `json:"token"`
		ExpiresAt time.Time `json:"expires_at"`
	}
	if err := json.Unmarshal(body, &r); err != nil || r.Token == "" || r.ExpiresAt.IsZero() {
		return "", time.Time{}, errors.New("quark cloud github-token: unexpected response")
	}
	return r.Token, r.ExpiresAt, nil
}

// noUserTokens: no quark8s GitHub App here, so a workspace's user has no token.
type noUserTokens struct{}

func (noUserTokens) Access(context.Context, string) (string, error) { return "", errNotConnected }

// noClusterTokens: Quark Cloud isn't configured here, so a Cluster's actor gets nothing.
type noClusterTokens struct{}

func (noClusterTokens) Access(context.Context, string) (string, error) { return "", errNotConnected }

// orgAgentKinds are the agents an org can provide (workspace-gateway org_agents.go): served to a Cluster's actors at
// ate-secret://github.quark8s.internal/org-agent/<kind>.
var orgAgentKinds = []string{"anthropic", "bob", "kiro"}

const orgAgentURIPrefix = "ate-secret://" + providerName + "/org-agent/"

var errNoOrgAgent = errors.New("the org provides no such agent")

// personAgentKinds are the sign-ins a person keeps, agents and issue trackers (workspace-gateway person_agents.go and
// trackers.go): served to the actors of the runtimes they own at ate-secret://github.quark8s.internal/person-agent/<kind>.
// "chatgpt" and "kiro-sso" are refreshed token pairs, not keys (chatgpt.go, kiro_sso.go). "anthropic" is an Anthropic
// API key for Claude Code.
var personAgentKinds = []string{"anthropic", "bob", "chatgpt", "claude", "codex", "jira", "kiro", "kiro-sso", "linear"}

const personAgentURIPrefix = "ate-secret://" + providerName + "/person-agent/"

type orgAgents interface {
	// Key is the key the Cluster's org provides for kind; errNoOrgAgent when it provides none.
	Key(ctx context.Context, dp, kind string) (string, error)
}

// ddbOrgAgents reads what workspace-gateway's awsOrgAgents writes: CLUSTER#<dp> {org} and ORG#<org> {agent_<kind>},
// the key sealed with context {purpose: org-agent-key, org, kind}. With person set, it reads what awsPersonAgents
// writes instead: CLUSTER#<dp> {owner} and PERSON#<user> {agent_<kind>}, sealed with {purpose: person-agent-key,
// person, kind}. Keys are cached for orgAgentTTL, so a change or a removal reaches the egress within that.
type ddbOrgAgents struct {
	ddb    ddbAPI
	kms    kmsAPI
	table  string
	keyID  string
	now    func() time.Time
	person bool

	mu    sync.Mutex
	cache map[string]cachedOrgAgent // dp + "/" + kind
}

type cachedOrgAgent struct {
	key string
	err error // errNoOrgAgent, cached too
	at  time.Time
}

const orgAgentTTL = time.Minute

// clusterOwners says whose a runtime is.
type clusterOwners interface {
	// Owner is the runtime's owner (CLUSTER#<dp> {owner}, workspace-gateway person_agents.go); "" when not recorded.
	Owner(ctx context.Context, dp string) (string, error)
}

func (d *ddbOrgAgents) Owner(ctx context.Context, dp string) (string, error) {
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, ConsistentRead: aws.Bool(true),
		Key:                  map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: "CLUSTER#" + dp}},
		ProjectionExpression: aws.String("#a"), ExpressionAttributeNames: map[string]string{"#a": "owner"}})
	if err != nil {
		return "", err
	}
	if v, ok := out.Item["owner"].(*types.AttributeValueMemberS); ok {
		return v.Value, nil
	}
	return "", nil
}

func (d *ddbOrgAgents) Key(ctx context.Context, dp, kind string) (string, error) {
	id := dp + "/" + kind
	d.mu.Lock()
	c, ok := d.cache[id]
	d.mu.Unlock()
	if ok && d.now().Sub(c.at) < orgAgentTTL {
		return c.key, c.err
	}
	key, err := d.fetch(ctx, dp, kind)
	if err != nil && !errors.Is(err, errNoOrgAgent) {
		return "", err // not cached: try again next time
	}
	d.mu.Lock()
	if d.cache == nil {
		d.cache = map[string]cachedOrgAgent{}
	}
	d.cache[id] = cachedOrgAgent{key: key, err: err, at: d.now()}
	d.mu.Unlock()
	return key, err
}

func (d *ddbOrgAgents) fetch(ctx context.Context, dp, kind string) (string, error) {
	get := func(pk string, attr string) (types.AttributeValue, error) {
		out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, ConsistentRead: aws.Bool(true),
			Key:                  map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: pk}},
			ProjectionExpression: aws.String("#a"), ExpressionAttributeNames: map[string]string{"#a": attr}})
		if err != nil {
			return nil, err
		}
		return out.Item[attr], nil
	}
	by, pk, purpose, who := "org", "ORG#", "org-agent-key", "org"
	if d.person {
		by, pk, purpose, who = "owner", "PERSON#", "person-agent-key", "person"
	}
	v, err := get("CLUSTER#"+dp, by)
	if err != nil {
		return "", err
	}
	org, ok := v.(*types.AttributeValueMemberS)
	if !ok || org.Value == "" {
		return "", errNoOrgAgent
	}
	if v, err = get(pk+org.Value, "agent_"+kind); err != nil {
		return "", err
	}
	ct, ok := v.(*types.AttributeValueMemberB)
	if !ok {
		return "", errNoOrgAgent
	}
	out, err := d.kms.Decrypt(ctx, &kms.DecryptInput{KeyId: &d.keyID, CiphertextBlob: ct.Value,
		EncryptionContext: map[string]string{"purpose": purpose, who: org.Value, "kind": kind}})
	if err != nil {
		return "", err
	}
	return string(out.Plaintext), nil
}

// projectSecretURIPrefix serves a project's custom secret (workspace-gateway project_secrets.go) to a Cluster's worker
// host pinned to that project: ate-secret://github.quark8s.internal/project-secret/<id>.
const projectSecretURIPrefix = "ate-secret://" + providerName + "/project-secret/"

// projectSecretID is quarkd's id for a project's secret.
var projectSecretID = regexp.MustCompile(`^sec_[a-z0-9]{6,40}$`)

// workerActorPrefix starts a Cluster's worker host's actor name (workspace-gateway workerPrefix): only those may get a
// project's secrets, never the core, which runs every project.
const workerActorPrefix = "w-"

var errNoProjectSecret = errors.New("no such secret for this worker host's project")

type projectSecrets interface {
	// Value is secret id of the project worker host machine of dp is pinned to; errNoProjectSecret when the host is
	// pinned to no project or that project keeps no such secret.
	Value(ctx context.Context, dp, machine, id string) (string, error)
}

// projectSecretContext is workspace-gateway's: the purpose, the runtime, the project and the secret.
func projectSecretContext(dp, project, id string) map[string]string {
	return map[string]string{"purpose": "project-secret", "dp": dp, "project": project, "secret": id}
}

// ddbProjectSecrets reads what workspace-gateway's awsProjectSecrets writes: CLUSTER#<dp> {machine_<name>: project}
// and PSECRETS#<dp>#<project> {ct_<id>}. Values are cached for orgAgentTTL, so a change, a removal or a host's new
// project reaches the egress within that.
type ddbProjectSecrets struct {
	ddb   ddbAPI
	kms   kmsAPI
	table string
	keyID string
	now   func() time.Time

	mu    sync.Mutex
	cache map[string]cachedOrgAgent // dp/machine/id
}

func (d *ddbProjectSecrets) Value(ctx context.Context, dp, machine, id string) (string, error) {
	k := dp + "/" + machine + "/" + id
	d.mu.Lock()
	c, ok := d.cache[k]
	d.mu.Unlock()
	if ok && d.now().Sub(c.at) < orgAgentTTL {
		return c.key, c.err
	}
	v, err := d.fetch(ctx, dp, machine, id)
	if err != nil && !errors.Is(err, errNoProjectSecret) {
		return "", err
	}
	d.mu.Lock()
	if d.cache == nil {
		d.cache = map[string]cachedOrgAgent{}
	}
	d.cache[k] = cachedOrgAgent{key: v, err: err, at: d.now()}
	d.mu.Unlock()
	return v, err
}

func (d *ddbProjectSecrets) get(ctx context.Context, pk, attr string) (types.AttributeValue, error) {
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, ConsistentRead: aws.Bool(true),
		Key:                  map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: pk}},
		ProjectionExpression: aws.String("#a"), ExpressionAttributeNames: map[string]string{"#a": attr}})
	if err != nil {
		return nil, err
	}
	return out.Item[attr], nil
}

func (d *ddbProjectSecrets) fetch(ctx context.Context, dp, machine, id string) (string, error) {
	v, err := d.get(ctx, "CLUSTER#"+dp, "machine_"+machine)
	if err != nil {
		return "", err
	}
	project, ok := v.(*types.AttributeValueMemberS)
	if !ok || project.Value == "" {
		return "", errNoProjectSecret // a host for any project: no project's secrets
	}
	if v, err = d.get(ctx, "PSECRETS#"+dp+"#"+project.Value, "ct_"+id); err != nil {
		return "", err
	}
	ct, ok := v.(*types.AttributeValueMemberB)
	if !ok {
		return "", errNoProjectSecret
	}
	out, err := d.kms.Decrypt(ctx, &kms.DecryptInput{KeyId: &d.keyID, CiphertextBlob: ct.Value,
		EncryptionContext: projectSecretContext(dp, project.Value, id)})
	if err != nil {
		return "", err
	}
	return string(out.Plaintext), nil
}
