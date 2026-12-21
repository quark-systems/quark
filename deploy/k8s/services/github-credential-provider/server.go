package main

import (
	"context"
	"encoding/base64"
	"errors"
	"log/slog"
	"net/url"
	"slices"
	"strings"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github-credential-provider/credprovider"
)

// providerName is the host of the ate-secret:// URIs this provider serves and the `name` in atenet-egress's
// --credential-provider (scripts/install_substrate.py).
const providerName = "github.quark8s.internal"

// Credential URIs (k8s/workspaces/egress-policy.yaml). The URI never names a user: the user always comes from the
// actor SPIFFE ID the egress gateway verified, so an actor can only ever get its own user's token.
const (
	uriGitBasic = "ate-secret://" + providerName + "/user-token/git-basic" // github.com, policy prefix "Basic "
	uriAPI      = "ate-secret://" + providerName + "/user-token/api"       // api.github.com, policy prefix "token "
	// The user's Bob API key (workspace-gateway bob.go), api.us-east.bob.ibm.com, policy prefix "apikey ".
	// Served here, not by a provider of its own, so atenet-egress keeps a single --credential-provider.
	uriBob = "ate-secret://" + providerName + "/bob/api-key"
	// The user's Kiro API key (workspace-gateway kiro.go), Kiro's hosts in k8s/workspaces/egress-rules-kiro-api-key.yaml,
	// policy prefix "Bearer ". Only users who saved one have that rule.
	uriKiro = "ate-secret://" + providerName + "/kiro/api-key"
)

// apiKeyURIs are the per-user API keys served, by URI: returned as saved, the policy adds the prefix.
var apiKeyURIs = map[string]apiKeyKind{
	uriBob:  bobAPIKey,
	uriKiro: kiroAPIKey,
}

// actorTrustDomain is Substrate's resources.ActorSPIFFETrustDomain: spiffe://substrate-actor.local/actor/<atespace>/<name>.
const actorTrustDomain = "substrate-actor.local"

type server struct {
	credprovider.UnimplementedCredentialProviderServer
	tokens   accessTokens
	keys     apiKeys
	clusters clusterTokens // a Quark Cluster's actors (cluster.go)
	agents   orgAgents     // their org-provided agents (cluster.go); nil serves none
	people   orgAgents     // their owners' own agents (cluster.go); nil serves none
	// secrets: projects' custom secrets, for worker hosts pinned to their project (cluster.go). nil serves none.
	secrets projectSecrets
	// owners and ownerTokens: a runtime's GitHub requests act as its owner, with the GitHub App user token they gave
	// Quark Cloud by signing in (workspace-gateway person_github.go), refreshed with Quark Cloud's App. A runtime whose
	// owner has none falls back to its org's installation token (clusters). nil serves no owner tokens.
	owners      clusterOwners
	ownerTokens accessTokens
	// chatgpt: an owner's ChatGPT sign-in for Codex (chatgpt.go), refreshed with OpenAI. nil serves none.
	chatgpt accessTokens
	// kiroSSO: an owner's Builder ID sign-in for Kiro (kiro_sso.go), refreshed at AWS SSO OIDC. nil serves none.
	kiroSSO accessTokens
}

type apiKeys interface {
	APIKey(ctx context.Context, user string, kind apiKeyKind) (string, error) // errNoAPIKey: none saved
}

type accessTokens interface {
	Access(ctx context.Context, user string) (string, error)
}

// userFromActorSPIFFEID maps an actor to its user the same way bedrock-finops-proxy does: atespace u-<id> -> <id>.
func userFromActorSPIFFEID(id string) (string, error) {
	u, err := url.Parse(id)
	if err != nil || u.Scheme != "spiffe" || u.Host != actorTrustDomain {
		return "", errors.New("not an actor SPIFFE ID")
	}
	parts := strings.Split(strings.TrimPrefix(u.Path, "/"), "/")
	if len(parts) != 3 || parts[0] != "actor" || parts[2] == "" {
		return "", errors.New("not an actor SPIFFE ID")
	}
	user, ok := strings.CutPrefix(parts[1], "u-")
	if !ok || !dnsLabel.MatchString(parts[1]) || user == "" {
		return "", errors.New("actor is not in a user atespace (u-<id>)")
	}
	return user, nil
}

// clusterFromActorSPIFFEID maps a Quark Cluster's actor to its data plane: atespace dp-<hex> -> dp_<hex>.
func clusterFromActorSPIFFEID(id string) (string, bool) {
	dp, _, ok := clusterActorFromSPIFFEID(id)
	return dp, ok
}

// clusterActorFromSPIFFEID is clusterFromActorSPIFFEID with the actor's name too.
func clusterActorFromSPIFFEID(id string) (string, string, bool) {
	u, err := url.Parse(id)
	if err != nil || u.Scheme != "spiffe" || u.Host != actorTrustDomain {
		return "", "", false
	}
	parts := strings.Split(strings.TrimPrefix(u.Path, "/"), "/")
	if len(parts) != 3 || parts[0] != "actor" || parts[2] == "" {
		return "", "", false
	}
	m := clusterAtespace.FindStringSubmatch(parts[1])
	if m == nil {
		return "", "", false
	}
	return "dp_" + m[1], parts[2], true
}

func (s *server) FetchSecret(ctx context.Context, req *credprovider.FetchSecretRequest) (*credprovider.FetchSecretResponse, error) {
	if dp, actor, ok := clusterActorFromSPIFFEID(req.GetActorSpiffeId()); ok {
		if id, ok := strings.CutPrefix(req.GetUri(), projectSecretURIPrefix); ok {
			return s.fetchProjectSecret(ctx, dp, actor, id)
		}
		return s.fetchForCluster(ctx, dp, req.GetUri())
	}
	user, err := userFromActorSPIFFEID(req.GetActorSpiffeId())
	if err != nil {
		slog.Warn("fetch denied", "actor", req.GetActorSpiffeId(), "err", err)
		return nil, status.Error(codes.PermissionDenied, err.Error())
	}
	uri := req.GetUri()
	var tok string
	if kind, ok := apiKeyURIs[uri]; ok {
		tok, err = s.keys.APIKey(ctx, user, kind)
	} else if uri == uriGitBasic || uri == uriAPI {
		tok, err = s.tokens.Access(ctx, user)
	} else {
		slog.Warn("fetch denied: unknown uri", "user", user, "uri", uri)
		return nil, status.Error(codes.NotFound, "unknown credential URI")
	}
	switch {
	case errors.Is(err, errNotConnected), errors.Is(err, errReauth), errors.Is(err, errNoAPIKey):
		slog.Info("fetch denied", "user", user, "uri", uri, "reason", err.Error())
		return nil, status.Error(codes.NotFound, err.Error()) // egress answers 403
	case err != nil:
		slog.Error("fetch failed", "user", user, "uri", uri, "err", err)
		return nil, status.Error(codes.Unavailable, "token unavailable") // egress answers 503 (retryable)
	}
	slog.Debug("fetch", "user", user, "uri", uri)
	return githubSecret(uri, tok), nil
}

// fetchForCluster serves a Quark Cluster's actor its org's installation token and its org-provided agent keys. A
// workspace user's own Bob and Kiro keys aren't a Cluster's.
func (s *server) fetchForCluster(ctx context.Context, dp, uri string) (*credprovider.FetchSecretResponse, error) {
	if kind, ok := strings.CutPrefix(uri, orgAgentURIPrefix); ok && slices.Contains(orgAgentKinds, kind) {
		return s.fetchOrgAgent(ctx, dp, kind)
	}
	if uri == chatgptURI {
		return s.fetchOwnerRefreshed(ctx, dp, "chatgpt", s.chatgpt)
	}
	if uri == kiroSSOURI {
		return s.fetchOwnerRefreshed(ctx, dp, "kiro-sso", s.kiroSSO)
	}
	if kind, ok := strings.CutPrefix(uri, personAgentURIPrefix); ok && slices.Contains(personAgentKinds, kind) {
		return s.fetchPersonAgent(ctx, dp, kind)
	}
	if uri != uriGitBasic && uri != uriAPI {
		slog.Warn("fetch denied: not for a Cluster", "dp", dp, "uri", uri)
		return nil, status.Error(codes.NotFound, "no such credential for a Cluster")
	}
	if tok, ok := s.ownerGitHub(ctx, dp); ok {
		slog.Debug("fetch", "dp", dp, "uri", uri, "as", "owner")
		return githubSecret(uri, tok), nil
	}
	tok, err := s.clusters.Access(ctx, dp)
	switch {
	case errors.Is(err, errNotConnected):
		slog.Info("fetch denied", "dp", dp, "uri", uri, "reason", "no owner GitHub sign-in and no installation linked")
		return nil, status.Error(codes.NotFound, "the runtime's owner has no GitHub sign-in here and its org no installation")
	case err != nil:
		slog.Error("fetch failed", "dp", dp, "uri", uri, "err", err)
		return nil, status.Error(codes.Unavailable, "token unavailable")
	}
	slog.Debug("fetch", "dp", dp, "uri", uri)
	return githubSecret(uri, tok), nil
}

// ownerGitHub is the runtime's owner's GitHub user token, when they keep one here. It reaches every repo they can
// reach where Quark Cloud's App is installed, in any account; false falls back to the org's installation.
func (s *server) ownerGitHub(ctx context.Context, dp string) (string, bool) {
	if s.owners == nil || s.ownerTokens == nil {
		return "", false
	}
	owner, err := s.owners.Owner(ctx, dp)
	if err != nil {
		slog.Warn("runtime owner", "dp", dp, "err", err)
		return "", false
	}
	if owner == "" {
		return "", false
	}
	tok, err := s.ownerTokens.Access(ctx, owner)
	switch {
	case errors.Is(err, errNotConnected):
		return "", false
	case errors.Is(err, errReauth):
		slog.Info("owner github sign-in expired", "dp", dp, "owner", owner)
		return "", false
	case err != nil:
		slog.Warn("owner github token", "dp", dp, "owner", owner, "err", err)
		return "", false
	}
	return tok, true
}

func (s *server) fetchOrgAgent(ctx context.Context, dp, kind string) (*credprovider.FetchSecretResponse, error) {
	if s.agents == nil {
		return nil, status.Error(codes.NotFound, "no org agents here")
	}
	key, err := s.agents.Key(ctx, dp, kind)
	switch {
	case errors.Is(err, errNoOrgAgent):
		slog.Info("fetch denied", "dp", dp, "agent", kind, "reason", "the org provides none")
		return nil, status.Error(codes.NotFound, "the Cluster's org provides no such agent")
	case err != nil:
		slog.Error("fetch failed", "dp", dp, "agent", kind, "err", err)
		return nil, status.Error(codes.Unavailable, "key unavailable")
	}
	slog.Debug("fetch", "dp", dp, "agent", kind)
	return &credprovider.FetchSecretResponse{OpaqueBytes: []byte(key)}, nil
}

// fetchPersonAgent serves a runtime's actor its owner's own sign-in. A runtime is its owner's alone, so it is never
// added to anyone else's requests.
func (s *server) fetchPersonAgent(ctx context.Context, dp, kind string) (*credprovider.FetchSecretResponse, error) {
	if s.people == nil {
		return nil, status.Error(codes.NotFound, "no one's agents here")
	}
	key, err := s.people.Key(ctx, dp, kind)
	switch {
	case errors.Is(err, errNoOrgAgent):
		slog.Info("fetch denied", "dp", dp, "person_agent", kind, "reason", "the owner keeps none")
		return nil, status.Error(codes.NotFound, "the runtime's owner keeps no such sign-in")
	case err != nil:
		slog.Error("fetch failed", "dp", dp, "person_agent", kind, "err", err)
		return nil, status.Error(codes.Unavailable, "key unavailable")
	}
	slog.Debug("fetch", "dp", dp, "person_agent", kind)
	return &credprovider.FetchSecretResponse{OpaqueBytes: []byte(key)}, nil
}

// fetchOwnerRefreshed serves a runtime's actor its owner's access token of a sign-in the provider refreshes (kind
// "chatgpt" or "kiro-sso"), refreshed when it is about to expire. A runtime is its owner's alone, so it is never added
// to anyone else's requests.
func (s *server) fetchOwnerRefreshed(ctx context.Context, dp, kind string, toks accessTokens) (*credprovider.FetchSecretResponse, error) {
	if toks == nil || s.owners == nil {
		return nil, status.Error(codes.NotFound, "no one's "+kind+" sign-in here")
	}
	owner, err := s.owners.Owner(ctx, dp)
	if err != nil {
		slog.Error("fetch failed", "dp", dp, "person_agent", kind, "err", err)
		return nil, status.Error(codes.Unavailable, "owner unavailable")
	}
	if owner == "" {
		return nil, status.Error(codes.NotFound, "the runtime has no owner")
	}
	tok, err := toks.Access(ctx, owner)
	switch {
	case errors.Is(err, errNotConnected):
		slog.Info("fetch denied", "dp", dp, "person_agent", kind, "reason", "the owner keeps none")
		return nil, status.Error(codes.NotFound, "the runtime's owner keeps no "+kind+" sign-in")
	case errors.Is(err, errReauth):
		slog.Info("fetch denied", "dp", dp, "person_agent", kind, "reason", "the refresh was refused: sign in again")
		return nil, status.Error(codes.NotFound, "the owner's "+kind+" sign-in has expired; they sign in again")
	case err != nil:
		slog.Error("fetch failed", "dp", dp, "person_agent", kind, "err", err)
		return nil, status.Error(codes.Unavailable, "token unavailable")
	}
	slog.Debug("fetch", "dp", dp, "person_agent", kind)
	return &credprovider.FetchSecretResponse{OpaqueBytes: []byte(tok)}, nil
}

func githubSecret(uri, tok string) *credprovider.FetchSecretResponse {
	if uri == uriGitBasic {
		// git sends HTTP Basic; GitHub takes the token as the password with any username.
		tok = base64.StdEncoding.EncodeToString([]byte("x-access-token:" + tok))
	}
	return &credprovider.FetchSecretResponse{OpaqueBytes: []byte(tok)}
}

// fetchProjectSecret serves a project's custom secret to a worker host pinned to that project, and to nothing else: not
// the core (it runs every project), not a host for any project, not another project's host.
func (s *server) fetchProjectSecret(ctx context.Context, dp, actor, id string) (*credprovider.FetchSecretResponse, error) {
	machine, isWorker := strings.CutPrefix(actor, workerActorPrefix)
	switch {
	case s.secrets == nil:
		return nil, status.Error(codes.NotFound, "no project secrets here")
	case !isWorker || machine == "":
		slog.Warn("fetch denied: project secret for an actor that is no worker host", "dp", dp, "actor", actor)
		return nil, status.Error(codes.PermissionDenied, "only a project's worker hosts get its secrets")
	case !projectSecretID.MatchString(id):
		return nil, status.Error(codes.NotFound, "not a secret id")
	}
	v, err := s.secrets.Value(ctx, dp, machine, id)
	switch {
	case errors.Is(err, errNoProjectSecret):
		slog.Info("fetch denied", "dp", dp, "machine", machine, "secret", id, "reason", err.Error())
		return nil, status.Error(codes.NotFound, err.Error())
	case err != nil:
		slog.Error("fetch failed", "dp", dp, "machine", machine, "secret", id, "err", err)
		return nil, status.Error(codes.Unavailable, "secret unavailable")
	}
	slog.Debug("fetch", "dp", dp, "machine", machine, "secret", id)
	return &credprovider.FetchSecretResponse{OpaqueBytes: []byte(v)}, nil
}
