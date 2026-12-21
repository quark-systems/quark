package main

// A project's custom secrets (Quark's project Settings > Secrets): keys a project's tools read from an environment
// variable, such as HF_TOKEN, for services Quark has no connection for. Each project keeps its own, so two projects of
// one runtime can hold different values for the same variable. The project's workers hold a stand-in; the egress
// swaps in the real value on requests to the hosts the secret allows, in the header it names.
//
// The edge decides per actor, not per worker, so a project with secrets runs its workers on worker hosts of its own:
// the core says which project a worker host is for when it makes one (PUT .../machines/<name> {"project"}), and only
// that host's egress policy carries the project's rules. The core itself never gets them.
//
// Quark Cloud hands the value to this gateway, which seals it with KMS into the users table (PSECRETS#<dp>#<project>
// {ct_<id>, meta_<id>}) under a context that names the runtime, the project and the secret; Quark Cloud keeps none.
// github-credential-provider unseals it for an actor only when that actor is a worker host pinned to the project
// (CLUSTER#<dp> {machine_<name>: project}).
//
//	GET    /_clusters/<dp>/projects/<project>/secrets          {"secrets": [{"id", "hosts", "header", "prefix"}]}
//	PUT    /_clusters/<dp>/projects/<project>/secrets/<id>     {"value"?, "hosts", "header", "prefix"}: no value keeps it
//	DELETE /_clusters/<dp>/projects/<project>/secrets/<id>
//	GET|PUT /_clusters/<dp>/secret-policy                      {"allowed", "hosts" (null: any), "blocked"}
//
// The org's policy (Quark Cloud's console, Connections > Custom secrets) is kept here too and applied at the edge: with
// secrets off no worker host's egress carries any, and a host the policy doesn't allow is left out of every secret.

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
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

// projectSecretURIPrefix is where github-credential-provider serves a project's secret (its server.go).
const projectSecretURIPrefix = "ate-secret://github.quark8s.internal/project-secret/"

var (
	// projectID is a quarkd project id.
	projectID = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`)
	// projectSecretID is quarkd's id for a project's secret.
	projectSecretID = regexp.MustCompile(`^sec_[a-z0-9]{6,40}$`)
	// headerName is an HTTP header name a secret may travel in.
	headerName = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9-]{0,63}$`)
	// hostPattern is a lowercase DNS name, or one with "*" as its whole leftmost label, with at least two labels after.
	hostPattern = regexp.MustCompile(`^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$`)
)

// projectSecretMax bounds a secret's value; most are tokens well under a kilobyte.
const projectSecretMax = 8 * 1024

// projectSecretHostsMax bounds how many host patterns one secret allows.
const projectSecretHostsMax = 16

// reservedSecretHosts are hosts Quark already signs in to, whose rules a secret must not take over: GitHub, the agents'
// APIs, the trackers and Quark's own.
var reservedSecretHosts = []string{
	"github.com", "api.github.com", "githubusercontent.com", "api.anthropic.com", "anthropic.com", "api.openai.com",
	"openai.com", "chatgpt.com", "auth.openai.com", "api.us-east.bob.ibm.com", "atlassian.net", "api.linear.app",
	"amazonaws.com", "kiro.dev", "quark8s.internal", "quark-systems.cloud",
}

// reservedHeaders are headers a secret must not replace: the edge would then speak for the request itself.
var reservedHeaders = []string{"host", "cookie", "content-length", "content-type", "transfer-encoding", "connection"}

// secretHostProblem is why host may not carry a secret, or "".
func secretHostProblem(host string) string {
	if !hostPattern.MatchString(host) {
		return host + " is not a host name"
	}
	bare := strings.TrimPrefix(host, "*.")
	if !strings.Contains(bare, ".") {
		return host + " is too broad"
	}
	for _, r := range reservedSecretHosts {
		if bare == r || strings.HasSuffix(bare, "."+r) || strings.HasSuffix(r, "."+bare) {
			return "Quark already signs in to " + bare
		}
	}
	return ""
}

// projectSecretMeta is what the edge needs of a secret: where it goes and how. Never the value.
type projectSecretMeta struct {
	ID     string   `json:"id"`
	Hosts  []string `json:"hosts"`
	Header string   `json:"header"`
	Prefix string   `json:"prefix"`
}

func (m projectSecretMeta) problem() string {
	if len(m.Hosts) == 0 || len(m.Hosts) > projectSecretHostsMax {
		return "a secret needs 1 to 16 hosts"
	}
	for _, h := range m.Hosts {
		if p := secretHostProblem(h); p != "" {
			return p
		}
	}
	if !headerName.MatchString(m.Header) || slices.Contains(reservedHeaders, strings.ToLower(m.Header)) {
		return "not a header a secret can travel in"
	}
	if len(m.Prefix) > 64 || strings.ContainsAny(m.Prefix, "\r\n\x00") {
		return "the prefix must be short and on one line"
	}
	return ""
}

// projectSecretStore keeps projects' secrets and which worker host is whose.
type projectSecretStore interface {
	// SaveSecret seals value (nil keeps the sealed one) and records meta; a new secret needs a value.
	SaveSecret(ctx context.Context, dp, project string, meta projectSecretMeta, value *string) error
	DeleteSecret(ctx context.Context, dp, project, id string) error
	// Secrets are the project's secrets, by id.
	Secrets(ctx context.Context, dp, project string) ([]projectSecretMeta, error)
	// PinMachine records that worker host machine runs only project's workers ("" for any project's).
	PinMachine(ctx context.Context, dp, machine, project string) error
	// MachineProject is the project machine is pinned to; "" for none.
	MachineProject(ctx context.Context, dp, machine string) (string, error)
	// Policy is the org's custom secrets policy for dp; defaultSecretPolicy when none was set.
	Policy(ctx context.Context, dp string) (secretPolicy, error)
	SetPolicy(ctx context.Context, dp string, p secretPolicy) error
}

// secretPolicy is an org's rule for custom secrets, as Quark Cloud's console sets it. Hosts nil allows any host; a
// listed domain covers its subdomains, and so does a blocked one.
type secretPolicy struct {
	Allowed bool     `json:"allowed"`
	Hosts   []string `json:"hosts"`
	Blocked []string `json:"blocked"`
}

// defaultSecretPolicy is Quark Cloud's default: secrets allowed, to any host Quark doesn't already sign in to.
var defaultSecretPolicy = secretPolicy{Allowed: true}

func (p secretPolicy) problem() string {
	if len(p.Hosts) > 256 || len(p.Blocked) > 256 {
		return "at most 256 hosts"
	}
	for _, h := range slices.Concat(p.Hosts, p.Blocked) {
		if !hostPattern.MatchString(h) {
			return h + " is not a host name"
		}
	}
	return ""
}

// coversHost is whether policy entry d covers host pattern h: a name covers itself and its subdomains, *.name only
// its subdomains.
func coversHost(d, h string) bool {
	bare := strings.TrimPrefix(h, "*.")
	if sub, ok := strings.CutPrefix(d, "*."); ok {
		return h == d || strings.HasSuffix(bare, "."+sub)
	}
	return bare == d || strings.HasSuffix(bare, "."+d)
}

// allows is whether a secret may go to host under the policy.
func (p secretPolicy) allows(host string) bool {
	if !p.Allowed || slices.ContainsFunc(p.Blocked, func(b string) bool { return coversHost(b, host) }) {
		return false
	}
	return p.Hosts == nil || slices.ContainsFunc(p.Hosts, func(d string) bool { return coversHost(d, host) })
}

// apply leaves out of secrets every host the policy doesn't allow, and every secret left with none.
func (p secretPolicy) apply(secrets []projectSecretMeta) []projectSecretMeta {
	var out []projectSecretMeta
	for _, s := range secrets {
		hosts := slices.DeleteFunc(slices.Clone(s.Hosts), func(h string) bool { return !p.allows(h) })
		if len(hosts) == 0 {
			continue
		}
		s.Hosts = hosts
		out = append(out, s)
	}
	return out
}

var errNoSecretValue = errors.New("a new secret needs its value")

// awsProjectSecrets keeps PSECRETS#<dp>#<project> {ct_<id>: ciphertext, meta_<id>: JSON} and CLUSTER#<dp>
// {machine_<name>: project} in the users table.
type awsProjectSecrets struct {
	ddb          orgAgentDDB
	kms          clusterKMS
	table, keyID string
}

func projectSecretsPK(dp, project string) string { return "PSECRETS#" + dp + "#" + project }

// projectSecretContext names the purpose, the runtime, the project and the secret: a ciphertext copied anywhere else
// does not decrypt. Keep in step with github-credential-provider's projectSecretContext.
func projectSecretContext(dp, project, id string) map[string]string {
	return map[string]string{"purpose": "project-secret", "dp": dp, "project": project, "secret": id}
}

func (a *awsProjectSecrets) SaveSecret(ctx context.Context, dp, project string, meta projectSecretMeta, value *string) error {
	m, err := json.Marshal(meta)
	if err != nil {
		return err
	}
	names := map[string]string{"#m": "meta_" + meta.ID, "#c": "ct_" + meta.ID}
	vals := map[string]types.AttributeValue{":m": &types.AttributeValueMemberS{Value: string(m)}}
	in := &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue(projectSecretsPK(dp, project)),
		ExpressionAttributeNames: names, ExpressionAttributeValues: vals}
	if value != nil {
		out, err := a.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &a.keyID, Plaintext: []byte(*value),
			EncryptionContext: projectSecretContext(dp, project, meta.ID)})
		if err != nil {
			return err
		}
		vals[":c"] = &types.AttributeValueMemberB{Value: out.CiphertextBlob}
		in.UpdateExpression = aws.String("SET #m = :m, #c = :c")
	} else {
		in.UpdateExpression = aws.String("SET #m = :m")
		in.ConditionExpression = aws.String("attribute_exists(#c)")
	}
	_, err = a.ddb.UpdateItem(ctx, in)
	var cond *types.ConditionalCheckFailedException
	if errors.As(err, &cond) {
		return errNoSecretValue
	}
	return err
}

func (a *awsProjectSecrets) DeleteSecret(ctx context.Context, dp, project, id string) error {
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue(projectSecretsPK(dp, project)),
		UpdateExpression:         aws.String("REMOVE #m, #c"),
		ExpressionAttributeNames: map[string]string{"#m": "meta_" + id, "#c": "ct_" + id}})
	return err
}

func (a *awsProjectSecrets) Secrets(ctx context.Context, dp, project string) ([]projectSecretMeta, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue(projectSecretsPK(dp, project)), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return nil, err
	}
	var all []projectSecretMeta
	for attr, v := range out.Item {
		id, ok := strings.CutPrefix(attr, "meta_")
		s, isS := v.(*types.AttributeValueMemberS)
		if !ok || !isS || !projectSecretID.MatchString(id) {
			continue
		}
		if _, sealed := out.Item["ct_"+id]; !sealed {
			continue
		}
		var m projectSecretMeta
		if json.Unmarshal([]byte(s.Value), &m) != nil || m.ID != id {
			continue
		}
		all = append(all, m)
	}
	slices.SortFunc(all, func(x, y projectSecretMeta) int { return strings.Compare(x.ID, y.ID) })
	return all, nil
}

func (a *awsProjectSecrets) PinMachine(ctx context.Context, dp, machine, project string) error {
	in := &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp),
		ConditionExpression:      aws.String("attribute_exists(pk)"),
		ExpressionAttributeNames: map[string]string{"#p": "machine_" + machine}}
	if project == "" {
		in.UpdateExpression = aws.String("REMOVE #p")
	} else {
		in.UpdateExpression = aws.String("SET #p = :p")
		in.ExpressionAttributeValues = map[string]types.AttributeValue{":p": &types.AttributeValueMemberS{Value: project}}
	}
	_, err := a.ddb.UpdateItem(ctx, in)
	return err
}

func (a *awsProjectSecrets) MachineProject(ctx context.Context, dp, machine string) (string, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp), ConsistentRead: aws.Bool(true),
		ProjectionExpression: aws.String("#p"), ExpressionAttributeNames: map[string]string{"#p": "machine_" + machine}})
	if err != nil {
		return "", err
	}
	if v, ok := out.Item["machine_"+machine].(*types.AttributeValueMemberS); ok {
		return v.Value, nil
	}
	return "", nil
}

func (a *awsProjectSecrets) Policy(ctx context.Context, dp string) (secretPolicy, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp), ConsistentRead: aws.Bool(true),
		ProjectionExpression: aws.String("secret_policy")})
	if err != nil {
		return secretPolicy{}, err
	}
	v, ok := out.Item["secret_policy"].(*types.AttributeValueMemberS)
	if !ok {
		return defaultSecretPolicy, nil
	}
	var p secretPolicy
	if err := json.Unmarshal([]byte(v.Value), &p); err != nil {
		return secretPolicy{}, err // fail closed: an unreadable policy serves no secrets
	}
	return p, nil
}

func (a *awsProjectSecrets) SetPolicy(ctx context.Context, dp string, p secretPolicy) error {
	b, err := json.Marshal(p)
	if err != nil {
		return err
	}
	_, err = a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("CLUSTER#" + dp),
		ConditionExpression: aws.String("attribute_exists(pk)"), UpdateExpression: aws.String("SET secret_policy = :p"),
		ExpressionAttributeValues: map[string]types.AttributeValue{":p": &types.AttributeValueMemberS{Value: string(b)}}})
	return err
}

// workerEgress is a worker host's egress: its core's, plus its project's secrets when it is pinned to one, as far as
// the org's policy allows them.
func (c *clusters) workerEgress(ctx context.Context, dp, machine string, core egressOptions) (egressOptions, error) {
	if c.secrets == nil {
		return core, nil
	}
	project, err := c.secrets.MachineProject(ctx, dp, machine)
	if err != nil || project == "" {
		return core, err
	}
	secrets, err := c.secrets.Secrets(ctx, dp, project)
	if err != nil {
		return core, err
	}
	pol, err := c.secrets.Policy(ctx, dp)
	if err != nil {
		return core, err
	}
	core.ProjectSecrets = pol.apply(secrets)
	return core, nil
}

// serveSecretPolicy is /_clusters/<dp>/secret-policy, already authorized.
func (c *clusters) serveSecretPolicy(w http.ResponseWriter, r *http.Request, dp string) {
	if c.secrets == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster keeps no project secrets")
		return
	}
	switch r.Method {
	case http.MethodGet:
		p, err := c.secrets.Policy(r.Context(), dp)
		if err != nil {
			slog.Error("secret policy", "dp", dp, "err", err)
			clusterError(w, http.StatusBadGateway, "store", "the policy couldn't be read")
			return
		}
		writeJSON(w, p)
	case http.MethodPut:
		var p secretPolicy
		if err := json.NewDecoder(io.LimitReader(r.Body, 64*1024)).Decode(&p); err != nil {
			clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"allowed\", \"hosts\", \"blocked\"}")
			return
		}
		if msg := p.problem(); msg != "" {
			clusterError(w, http.StatusUnprocessableEntity, "invalid", msg)
			return
		}
		if err := c.secrets.SetPolicy(r.Context(), dp, p); err != nil {
			slog.Error("secret policy", "dp", dp, "err", err)
			clusterError(w, http.StatusBadGateway, "store", "the policy couldn't be saved")
			return
		}
		slog.Info("secret policy", "dp", dp, "allowed", p.Allowed, "hosts", p.Hosts, "blocked", p.Blocked)
		ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 30*time.Second)
		defer cancel()
		c.resyncCore(ctx, dp)
		w.WriteHeader(http.StatusNoContent)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "GET or PUT")
	}
}

// serveProjectSecrets is /_clusters/<dp>/projects/<project>/secrets[/<id>], already authorized; rest follows /projects/.
func (c *clusters) serveProjectSecrets(w http.ResponseWriter, r *http.Request, dp, rest string) {
	if c.secrets == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster keeps no project secrets")
		return
	}
	parts := strings.Split(rest, "/")
	if len(parts) < 2 || len(parts) > 3 || !projectID.MatchString(parts[0]) || parts[1] != "secrets" {
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	project := parts[0]
	if len(parts) == 2 {
		if r.Method != http.MethodGet {
			clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
			return
		}
		all, err := c.secrets.Secrets(r.Context(), dp, project)
		if err != nil {
			slog.Error("project secrets", "dp", dp, "project", project, "err", err)
			clusterError(w, http.StatusBadGateway, "store", "the project's secrets couldn't be read")
			return
		}
		writeJSON(w, map[string][]projectSecretMeta{"secrets": append([]projectSecretMeta{}, all...)})
		return
	}
	id := parts[2]
	if !projectSecretID.MatchString(id) {
		clusterError(w, http.StatusBadRequest, "bad_request", "not a secret id")
		return
	}
	var err error
	switch r.Method {
	case http.MethodPut:
		var body struct {
			Value  *string  `json:"value"`
			Hosts  []string `json:"hosts"`
			Header string   `json:"header"`
			Prefix string   `json:"prefix"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, projectSecretMax+16*1024)).Decode(&body); err != nil {
			clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"value\", \"hosts\", \"header\", \"prefix\"}")
			return
		}
		meta := projectSecretMeta{ID: id, Hosts: body.Hosts, Header: body.Header, Prefix: body.Prefix}
		for i, h := range meta.Hosts {
			meta.Hosts[i] = strings.ToLower(strings.TrimSpace(h))
		}
		if p := meta.problem(); p != "" {
			clusterError(w, http.StatusUnprocessableEntity, "invalid", p)
			return
		}
		if body.Value != nil {
			v := strings.TrimSpace(*body.Value)
			if v == "" || len(v) > projectSecretMax || strings.ContainsAny(v, "\r\n\x00") {
				clusterError(w, http.StatusBadRequest, "bad_request", "the value must be one line, at most 8 KiB")
				return
			}
			body.Value = &v
		}
		err = c.secrets.SaveSecret(r.Context(), dp, project, meta, body.Value)
		if errors.Is(err, errNoSecretValue) {
			clusterError(w, http.StatusUnprocessableEntity, "no_value", err.Error())
			return
		}
	case http.MethodDelete:
		err = c.secrets.DeleteSecret(r.Context(), dp, project, id)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT or DELETE")
		return
	}
	if err != nil {
		slog.Error("project secret", "dp", dp, "project", project, "id", id, "err", err)
		clusterError(w, http.StatusBadGateway, "store", "the project's secret couldn't be saved")
		return
	}
	slog.Info("project secret", "dp", dp, "project", project, "id", id, "method", r.Method)
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 30*time.Second)
	defer cancel()
	c.resyncCore(ctx, dp)
	w.WriteHeader(http.StatusNoContent)
}

// projectSecretRules are the egress rules for a worker host's project secrets: one https rule per host pattern, with
// every secret that goes there. A pattern some other rule already decides (taken) is left out: two rules with one
// pattern fail the whole policy, and Quark's own sign-ins win.
func projectSecretRules(secrets []projectSecretMeta, taken map[string]bool) []*ateapi.EgressRule {
	byHost := map[string][]*ateapi.CredentialHeader{}
	var hosts []string
	for _, s := range secrets {
		if s.problem() != "" {
			continue
		}
		for _, h := range s.Hosts {
			if taken[h] {
				slog.Warn("project secret host already decided by another rule", "secret", s.ID, "host", h)
				continue
			}
			hdrs := byHost[h]
			if slices.ContainsFunc(hdrs, func(x *ateapi.CredentialHeader) bool { return strings.EqualFold(x.Header, s.Header) }) ||
				len(hdrs) >= 16 {
				continue // one value per header and host; quarkd refuses the clash before it gets here
			}
			if hdrs == nil {
				hosts = append(hosts, h)
			}
			byHost[h] = append(hdrs, &ateapi.CredentialHeader{Header: s.Header, Prefix: s.Prefix,
				CredentialUri: projectSecretURIPrefix + s.ID})
		}
	}
	slices.Sort(hosts)
	rules := make([]*ateapi.EgressRule, 0, len(hosts))
	for _, h := range hosts {
		rules = append(rules, &ateapi.EgressRule{Https: &ateapi.HttpsRule{Hostnames: []string{h},
			Effects: &ateapi.HttpRuleEffects{ReplaceHeaders: byHost[h]}}})
	}
	return rules
}

// takenPatterns are the https and http hostname patterns rules already decide.
func takenPatterns(rules []*ateapi.EgressRule) map[string]bool {
	taken := map[string]bool{}
	for _, r := range rules {
		for _, h := range r.GetHttps().GetHostnames() {
			taken[h] = true
		}
		for _, h := range r.GetHttp().GetHostnames() {
			taken[h] = true
		}
	}
	return taken
}
