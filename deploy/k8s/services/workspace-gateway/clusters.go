package main

// Quark Clusters: Quark Cloud's data planes on Kubernetes (Quark on Kubernetes, phase 2). Each Cluster is atespace
// dp-<id> with one actor, core, from template quark-core: quarkd as the Cluster's core (workspace-entrypoint), reached
// only through this API. Quark Cloud (quark-control) calls it on its own listener (CLUSTER_LISTEN_ADDR, :8090), which
// the NetworkPolicy opens to namespace quark-cloud only; nothing here trusts oauth2-proxy's headers.
//
//	PUT    /_clusters/<dp>  {"registration_code": "..."}  Bearer CLUSTER_API_TOKEN
//	       Create (or find) the core actor and hand it its settings (workspace-pairing /core-config).
//	GET    /_clusters/<dp>  Bearer CLUSTER_API_TOKEN: {"state": "running" | "suspended" | ..., "current": bool,
//	                         "wake_error": why its last wake failed, within the last minute}
//	       current: whether the core runs its template's newest image (absent when that can't be told)
//	DELETE /_clusters/<dp>  Bearer CLUSTER_API_TOKEN; its worker hosts go too.
//	       It marks the entry first and tombstones it last; a deletion that
//	       stops half-way is finished by the sweep (sweep.go).
//	POST   /_clusters/<dp>/suspend  put its worker hosts and core to sleep; it wakes on its next use
//	POST   /_clusters/<dp>/wake     start waking its core: 202, or 409 no_room when there's no room for it
//	       (GET's wake_error_since: when its run of failed wakes began)
//	POST   /_clusters/<dp>/upgrade  move its core and worker hosts to the newest image (each cold-boots next)
//	PUT    /_clusters/<dp>/memory   {"gib": 32}, 0 for the template's: give its core that much (core_memory.go)
//	ANY    /_clusters/<dp>/machines/...  its worker hosts (cluster_workers.go)
//	ANY    /dp/<dp>/...     A person's request with a Quark Cloud user token for <dp> (Authorization, or
//	       access_token on a WebSocket upgrade), or a browser's Quark Cloud session cookie, which is traded with
//	       Quark Cloud for such a token: checked, prefix stripped, proxied to the core, token included. The core
//	       checks it again with its route policy, so this check only keeps junk from waking actors.
//	ANY    anything else    Quark Cloud itself (QUARK_CLOUD_INTERNAL_URL): this listener is the front door at
//	       Quark Cloud's URL, so one origin serves Quark Cloud's pages and API and every Cluster's app.
//
// The core's sealed-secrets key is made here, kept KMS-encrypted on CLUSTER#<dp> in the users table, and pushed on
// provisioning and again whenever the core answers 502 (a cold boot drops it with /tmp): it never reaches the actor's
// durable home.

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"html"
	"io"
	"log/slog"
	"net/http"
	"net/http/httputil"
	"net/url"
	"path"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// coreTemplate is the persona name of the core's template (template-quark-core.yaml). loadPersonas leaves it out, so
// nobody can pick it for a workspace.
const coreTemplate = "quark-core"

// coreActor is the core's actor name in its Cluster's atespace.
const coreActor = "core"

// dataPlaneID is quark-control's data plane id: dp_ and lowercase hex or base32.
var dataPlaneID = regexp.MustCompile(`^dp_[a-z0-9]{1,58}$`)

func clusterRef(dp string) actorRef {
	return actorRef{atespace: "dp-" + strings.TrimPrefix(dp, "dp_"), name: coreActor}
}

// dataPlaneOf is the data plane whose core ref is; false for any other actor.
func dataPlaneOf(ref actorRef) (string, bool) {
	id, ok := strings.CutPrefix(ref.atespace, "dp-")
	return "dp_" + id, ok && ref.name == coreActor
}

// clusterKeyStore keeps each Cluster's 32-byte sealed-secrets key outside its actor.
type clusterKeyStore interface {
	Key(ctx context.Context, dp string) ([]byte, error) // nil, nil: none yet
	SaveKey(ctx context.Context, dp string, key []byte) error
	// Entry reads the Cluster's own CLUSTER#<dp> entry: exists, and marked
	// (deleting_at set, or a tombstone with no key). A missing entry is not
	// proof of a deletion: a live Cluster made or changed by older code has
	// none. Only provision's post-make check treats a missing entry as gone.
	Entry(ctx context.Context, dp string) (exists, marked bool, err error)
	// MarkDeleting sets deleting_at on the entry, making a bare entry when
	// there is none: a PUT racing this DELETE must find the mark, not a key.
	MarkDeleting(ctx context.Context, dp string) error
	// Tombstone removes key_ct and every other attribute, keeping the entry with
	// deleting_at and adding deleted_at: SaveKey refuses an existing entry, so a
	// late provision cannot make a new key for a deleted Cluster.
	Tombstone(ctx context.Context, dp string) error
}

// errClusterDeleting: the Cluster is marked deleting.
var errClusterDeleting = errors.New("this Cluster is being deleted")

// gone reads the Cluster's entry after a step that may have raced a deletion:
// marked or missing means gone. Only provision uses it, after ensureKey has
// just read or made the entry in the same request, so a missing entry there
// means an older replica removed it. Everywhere else a missing entry is a
// live Cluster made or changed by older code: marked is what counts.
func (c *clusters) gone(ctx context.Context, dp string) (bool, error) {
	exists, marked, err := c.keys.Entry(ctx, dp)
	if err != nil {
		return false, err
	}
	return marked || !exists, nil
}

// marked reads only the mark, for a wake: a missing entry is a live Cluster
// made or changed by older code, and a finished tombstone counts as marked.
func (c *clusters) marked(ctx context.Context, dp string) (bool, error) {
	_, marked, err := c.keys.Entry(ctx, dp)
	return marked, err
}

// corePusher hands a core its settings over workspace-pairing (ateProvisioner.post).
type corePusher interface {
	CoreConfig(ctx context.Context, ref actorRef, body []byte) error
}

func (p *ateProvisioner) CoreConfig(ctx context.Context, ref actorRef, body []byte) error {
	return p.post(ctx, ref, "/core-config", body)
}

type clusters struct {
	g             *gateway
	token         string // CLUSTER_API_TOKEN
	keys          clusterKeyStore
	push          corePusher
	cloudURL      string // QUARK_CLOUD_URL: the issuer of people's tokens, and where clients reach /dp/<id>
	cloudInternal string // QUARK_CLOUD_INTERNAL_URL: where cores and this gateway reach Quark Cloud
	verify        *cloudVerifier
	proxy         *httputil.ReverseProxy
	cloud         *httputil.ReverseProxy // the front door's other paths: Quark Cloud
	sessions      *sessionTokens

	mu     sync.Mutex
	pushed map[string]time.Time // dp -> last settings push after a 502, so a down core isn't pushed every request
	// githubEgress: Quark Cloud gives cores a placeholder GitHub token and the egress adds the real one
	// (CLUSTER_GITHUB_EGRESS), so cores get egress-rules-cluster-github.yaml.
	githubEgress bool
	agents       orgAgentStore      // org-provided agents (org_agents.go); nil keeps none
	people       personAgentStore   // people's own agents (person_agents.go); nil keeps none
	secrets      projectSecretStore // projects' custom secrets (project_secrets.go); nil keeps none
	ghTokens     tokenStore         // people's GitHub sign-ins from Quark Cloud (person_github.go); nil keeps none
	roles        roleAssumer        // orgs' AWS roles (aws_roles.go); nil assumes none
	own          ownAccount         // roles in this Quark Cluster's own account (aws_roles.go); zero allows none
	workers      *clusterWorkers    // worker hosts (cluster_workers.go); nil runs none
	nodes        *nodeHolds         // nodes that take no new wakes (nodes.go); nil holds none
	capacity     *capacity          // what the worker autoscaler asks (capacity.go); nil: no autoscaler
	egressSynced map[string]bool    // dp -> its egress policy was put since this gateway started
	upgrading    map[string]bool    // dp -> an upgrade of it is running (upgrade)
	// active records that someone is using a Cluster's app (activePath); nil records nothing. activeAt throttles it.
	active   clusterActivity
	activeAt map[string]time.Time
	memory   coreMemoryStore // cores with memory of their own (core_memory.go); nil: all have the template's
	maxGiB   int64           // the most an admin may give one
	state    *stateCopies    // copies of cores' state in object storage (statecopy.go); nil: none are kept
	pauses   clusterPauses   // Clusters being paused for a snapshot (keeper.go); nil: none are
}

// clusterActivity keeps when someone last used a Cluster's app, which the idle controller counts as activity
// (idle.go, idle_seen), so a Cluster doesn't sleep under a person who is reading or typing in it.
type clusterActivity interface {
	Seen(ctx context.Context, dp string, at time.Time) error
}

// activePath: the app's "someone is using me" ping (app/src/activity.ts), sent each minute while its tab is visible and
// had input recently. Polls and reconnects are not activity (an open, forgotten tab must not keep a Cluster awake);
// this is. It never wakes a Cluster.
const activePath = "/_gateway/active"

// activeEvery: at most one write per Cluster per this long, whatever the number of tabs.
const activeEvery = 30 * time.Second

// clusterRepushEvery spaces settings pushes to a core that keeps answering 502.
const clusterRepushEvery = 20 * time.Second

func newClusters(g *gateway, transport http.RoundTripper, token, cloudURL, cloudInternal string, keys clusterKeyStore, push corePusher) *clusters {
	c := &clusters{g: g, token: token, keys: keys, push: push,
		cloudURL: strings.TrimRight(cloudURL, "/"), cloudInternal: strings.TrimRight(cloudInternal, "/"),
		pushed: map[string]time.Time{}, egressSynced: map[string]bool{}, upgrading: map[string]bool{}, activeAt: map[string]time.Time{}}
	c.verify = newCloudVerifier(c.cloudURL, c.cloudInternal+"/.well-known/jwks.json", &http.Client{Timeout: 10 * time.Second})
	c.sessions = &sessionTokens{url: c.cloudInternal + sessionTokenPath, http: &http.Client{Timeout: 10 * time.Second},
		now: time.Now, cache: map[[32]byte]sessionToken{}}
	if internal, err := url.Parse(c.cloudInternal); err == nil {
		c.cloud = &httputil.ReverseProxy{
			Rewrite: func(r *httputil.ProxyRequest) {
				r.SetURL(internal)
				r.Out.Host = r.In.Host // Quark Cloud's pages and redirects are for the address the browser used
				r.SetXForwarded()
				stripIdentityHeaders(r.Out.Header)
			},
			ErrorHandler: func(w http.ResponseWriter, r *http.Request, err error) {
				slog.Warn("quark cloud upstream", "err", err, "path", r.URL.Path)
				clusterError(w, http.StatusBadGateway, "unreachable", "Quark Cloud didn't answer. Try again in a moment.")
			},
		}
	}
	c.proxy = &httputil.ReverseProxy{
		Rewrite: func(r *httputil.ProxyRequest) {
			a := r.In.Context().Value(actorKey{}).(actorRef)
			r.Out.URL.Scheme = "http"
			r.Out.URL.Host = upstreamHost(a.atespace, a.name, g.actorPort)
			r.Out.Host = r.In.Host
			r.SetXForwarded()
			r.Out.Header.Set("X-Forwarded-Prefix", r.In.Context().Value(prefixKey{}).(string))
			// The core reads the token from Authorization (serveCluster sets it). In the URL it would end up in the
			// access log of the router between here and the core.
			r.Out.URL.RawQuery = withoutToken(r.Out.URL.RawQuery)
			withoutSocketAuth(r.Out.Header)
			stripIdentityHeaders(r.Out.Header)
			// Quark Cloud's own session cookie stays with Quark Cloud.
			var keep []string
			for _, ck := range r.In.Cookies() {
				if !strings.HasPrefix(ck.Name, "quark_cloud") {
					keep = append(keep, ck.String())
				}
			}
			r.Out.Header.Del("Cookie")
			if len(keep) > 0 {
				r.Out.Header.Set("Cookie", strings.Join(keep, "; "))
			}
		},
		Transport: transport,
		ModifyResponse: func(resp *http.Response) error {
			resp.Header.Set(socketAuthHeader, "gateway")
			if resp.Header.Get("Access-Control-Allow-Origin") != "" {
				resp.Header.Add("Access-Control-Expose-Headers", socketAuthHeader)
			}
			// The core never saw the offer, and a browser refuses a socket that picks none of what it offered.
			if resp.StatusCode == http.StatusSwitchingProtocols && resp.Request.Context().Value(socketProtocolKey{}) != nil {
				resp.Header.Set("Sec-WebSocket-Protocol", socketProtocol)
			}
			// workspace-web answers 502 while quarkd isn't up: after a cold boot it waits for its settings.
			if resp.StatusCode == http.StatusBadGateway {
				dp := resp.Request.Context().Value(dataPlaneKey{}).(string)
				go c.repush(dp)
			}
			// A page load shows the waking page until Quark answers: never the 502 of a Quark that isn't up yet,
			// nor the router's "still resuming" 503 or its 504.
			if resp.StatusCode >= 502 && resp.StatusCode <= 504 && wantsPage(resp.Request) {
				return errCoreStarting
			}
			return nil
		},
		ErrorHandler: func(w http.ResponseWriter, r *http.Request, err error) {
			if r.Context().Err() != nil {
				return
			}
			if !errors.Is(err, errCoreStarting) {
				slog.Warn("cluster upstream", "err", err, "path", r.URL.Path)
				g.forgetRunning(r.Context().Value(actorKey{}).(actorRef))
			}
			// A pause cuts what only reads (keeper.go drain waits for the rest): it can be asked again.
			if dp, _ := r.Context().Value(dataPlaneKey{}).(string); (r.Method == http.MethodGet || r.Method == http.MethodHead) &&
				c.pauses != nil && c.pauses.Pausing(r.Context(), dp) {
				saving(w, r)
				return
			}
			// Just resumed, its pod is up but Quark isn't listening yet: a page load keeps waiting.
			if wantsPage(r) {
				w.Header().Set("Retry-After", wakeRetry)
				w.Header().Set("Cache-Control", "no-store")
				wakingPage(w, wake{})
				return
			}
			clusterError(w, http.StatusBadGateway, "unreachable", "The Cluster didn't answer. Try again in a moment.")
		},
	}
	return c
}

type prefixKey struct{}
type socketProtocolKey struct{} // set when the client offered socketProtocol
type dataPlaneKey struct{}

func clusterError(w http.ResponseWriter, status int, code, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{"error": map[string]string{"code": code, "message": message}})
}

func (c *clusters) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	// Identity notes are for workspaces only; a client copy must never reach Quark Cloud or a core.
	stripIdentityHeaders(r.Header)
	switch {
	case r.URL.Path == healthPath:
		w.WriteHeader(http.StatusOK)
	case strings.HasPrefix(r.URL.Path, "/_orgs/"):
		c.manageOrgAgent(w, r)
	case strings.HasPrefix(r.URL.Path, "/_people/"):
		c.managePersonAgent(w, r)
	case r.URL.Path == awsAssumePath:
		c.assumeRole(w, r)
	case r.URL.Path == fleetPath || r.URL.Path == fleetHistoryPath:
		c.serveFleet(w, r)
	case r.URL.Path == nodesPath || strings.HasPrefix(r.URL.Path, nodesPath+"/"):
		c.serveNodes(w, r)
	case c.capacity != nil && (r.URL.Path == capacityPath || strings.HasPrefix(r.URL.Path, capacityPath+"/")):
		c.capacity.ServeHTTP(w, r)
	case strings.HasPrefix(r.URL.Path, "/_clusters/"):
		c.manage(w, r)
	case strings.HasPrefix(r.URL.Path, "/dp/"):
		c.serveCluster(w, r)
	case r.URL.Path == sessionTokenPath:
		// Only the gateway trades sessions for tokens, straight at Quark Cloud: a page on this origin (any
		// Cluster's app) must not mint itself a bearer token from the cookie.
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
	case isGitHubTokenPath(r.URL.Path):
		// Installation tokens are for cores and this Quark Cluster's credential provider, which reach Quark Cloud
		// inside the cluster; the front door never hands one out.
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
	case c.cloud != nil:
		c.cloud.ServeHTTP(w, r)
	default:
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
	}
}

func (c *clusters) authorized(r *http.Request) bool {
	got, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
	return ok && c.token != "" && subtle.ConstantTimeCompare([]byte(got), []byte(c.token)) == 1
}

func (c *clusters) manage(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "Quark Cloud's token is required")
		return
	}
	dp, sub, _ := strings.Cut(strings.TrimPrefix(r.URL.Path, "/_clusters/"), "/")
	if !dataPlaneID.MatchString(dp) {
		clusterError(w, http.StatusBadRequest, "bad_request", "not a data plane id")
		return
	}
	if sub == "secret-policy" {
		c.serveSecretPolicy(w, r, dp)
		return
	}
	if strings.HasPrefix(sub, "projects/") {
		c.serveProjectSecrets(w, r, dp, strings.TrimPrefix(sub, "projects/"))
		return
	}
	if sub == "machines" || strings.HasPrefix(sub, "machines/") {
		c.serveMachines(w, r, dp, strings.TrimPrefix(sub, "machines"))
		return
	} else if sub == "memory" {
		c.setMemory(w, r, dp)
		return
	} else if sub == "suspend" || sub == "upgrade" || sub == "wake" {
		if r.Method != http.MethodPost {
			clusterError(w, http.StatusMethodNotAllowed, "method", "POST")
			return
		}
		switch sub {
		case "suspend":
			c.suspend(w, r, dp)
		case "upgrade":
			c.upgrade(w, r, dp)
		default:
			c.wake(w, r, dp)
		}
		return
	} else if sub != "" {
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	ref := clusterRef(dp)
	switch r.Method {
	case http.MethodPut:
		var body struct {
			RegistrationCode string `json:"registration_code"`
			Org              string `json:"org"`   // for the org's agents (org_agents.go); older Quark Clouds send none
			Owner            string `json:"owner"` // for the owner's agents (person_agents.go); older Quark Clouds send none
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil {
			clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"registration_code\": ...}")
			return
		}
		if body.Org != "" && !orgID.MatchString(body.Org) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not an org id")
			return
		}
		if body.Owner != "" && !personID.MatchString(body.Owner) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not a user id")
			return
		}
		if err := c.provision(r.Context(), dp, body.RegistrationCode, body.Org, body.Owner); err != nil {
			if errors.Is(err, errClusterDeleting) {
				clusterError(w, http.StatusConflict, "deleting", err.Error())
				return
			}
			slog.Error("cluster provision", "dp", dp, "err", err)
			clusterError(w, http.StatusBadGateway, "provision_failed", err.Error())
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]string{"state": "running", "address": c.cloudURL + "/dp/" + dp})
	case http.MethodGet:
		state := "unknown"
		if c.g.waker != nil {
			s, err := c.g.waker.ActorState(r.Context(), ref)
			if err != nil {
				clusterError(w, http.StatusNotFound, "not_found", "no such Cluster")
				return
			}
			state = strings.ToLower(strings.TrimPrefix(s.String(), "ACTOR_STATE_"))
		}
		out := map[string]any{"state": state}
		if p, since, _ := c.g.wakeFailureDetail(ref); p != "" && state != "running" {
			out["wake_error"] = p // the console shows it as a runtime that can't wake
			if !since.IsZero() {
				out["wake_error_since"] = since.UTC().Format(time.RFC3339)
			}
		}
		if c.workers != nil {
			if a, err := c.workers.actors.Actor(r.Context(), ref); err == nil {
				if current, memory, ok := c.coreTemplateState(r.Context(), dp, a); ok {
					out["current"] = current
					if memory != nil {
						out["memory"] = memory
					}
				}
				if node := a.GetStatus().GetWorkerAssignment().GetNodeName(); node != "" {
					out["node"] = node
				}
				if state == "crashed" { // the keeper is waiting to restart it, or about to
					crash := a.GetStatus().GetCrash()
					out["wake_error"] = crashProblem(crash.GetMessage())
					if t := crash.GetCrashTime(); t != nil {
						out["wake_error_since"] = t.AsTime().UTC().Format(time.RFC3339)
					}
				}
			}
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(out)
	case http.MethodDelete:
		// The mark first, on this Cluster's own entry, before the claim: an
		// upgrade running on this replica then stops before its next actor,
		// and every other replica sees the deletion at once. A marked entry
		// with no entry at all is made, so a PUT racing this DELETE is refused
		// rather than making a key and a core nobody knows of.
		if err := c.keys.MarkDeleting(r.Context(), dp); err != nil {
			clusterError(w, http.StatusBadGateway, "delete_failed", "its entry: "+err.Error())
			return
		}
		// The same claim as an upgrade or a memory change: while one runs on this
		// replica, a deletion waits rather than taking its actors out from under it.
		// Every step below is repeatable, so a second DELETE finishes the rest.
		if !c.beginUpgrade(dp) {
			clusterError(w, http.StatusConflict, "busy", "it is being upgraded, its memory is being changed, or it is being deleted; try again in a few minutes")
			return
		}
		defer c.endUpgrade(dp)
		if _, err := c.deleteCluster(r.Context(), dp); err != nil {
			clusterError(w, http.StatusBadGateway, "delete_failed", err.Error())
			return
		}
		w.WriteHeader(http.StatusNoContent)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT, GET or DELETE")
	}
}

// deleteStepTimeout bounds one step of deleteCluster.
var deleteStepTimeout = 5 * time.Minute

// deleteCluster runs the deletion's steps in order, for DELETE and for the sweep
// (sweep.go): the core first (a running core can ask for a new worker host, so
// the hosts are listed only once it is gone), then worker hosts, project
// secrets, state copy, and the key last, as a tombstone: the entry stays,
// marked, so a late provision cannot make a new key for a deleted Cluster.
// Every step is repeatable. It returns the step that failed (core, worker
// hosts, project secrets, state copy, entry), or "" on success; the error is
// worded as DELETE answers it.
func (c *clusters) deleteCluster(ctx context.Context, dp string) (string, error) {
	step := func(name string, err error, prefix string) (string, error) {
		if err == nil {
			return "", nil
		}
		if prefix != "" {
			err = errors.New(prefix + ": " + err.Error())
		}
		return name, err
	}
	ref := clusterRef(dp)
	sctx, cancel := context.WithTimeout(ctx, deleteStepTimeout)
	err := c.g.prov.Delete(sctx, ref)
	cancel()
	if s, e := step("core", err, ""); e != nil {
		return s, e
	}
	sctx, cancel = context.WithTimeout(ctx, deleteStepTimeout)
	err = c.deleteWorkers(sctx, dp)
	cancel()
	if s, e := step("worker hosts", err, "its worker hosts"); e != nil {
		return s, e
	}
	if c.secrets != nil {
		sctx, cancel = context.WithTimeout(ctx, deleteStepTimeout)
		err = c.secrets.ForgetCluster(sctx, dp)
		cancel()
		if s, e := step("project secrets", err, "its project secrets"); e != nil {
			return s, e
		}
	}
	if c.state != nil {
		sctx, cancel = context.WithTimeout(ctx, deleteStepTimeout)
		err = c.state.Forget(sctx, dp)
		cancel()
		if s, e := step("state copy", err, "its state copy"); e != nil {
			return s, e
		}
	}
	sctx, cancel = context.WithTimeout(ctx, deleteStepTimeout)
	err = c.keys.Tombstone(sctx, dp)
	cancel()
	if s, e := step("entry", err, "its key"); e != nil {
		return s, e
	}
	return "", nil
}

// suspend puts a Cluster to sleep: its worker hosts, then its core. Asleep already is fine; it wakes on its next use.
func (c *clusters) suspend(w http.ResponseWriter, r *http.Request, dp string) {
	if c.workers == nil {
		clusterError(w, http.StatusNotImplemented, "not_supported", "this Quark Cluster can't put Clusters to sleep")
		return
	}
	refs, err := c.clusterActors(r.Context(), dp)
	if err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	for _, ref := range refs {
		suspend := c.workers.actors.Suspend
		if ref.name != clusterRef(dp).name {
			c.workers.drop(ref)
			suspend = c.workers.actors.SuspendAsync
		}
		err := suspend(r.Context(), ref)
		if code := status.Code(err); err != nil && code != codes.FailedPrecondition && code != codes.NotFound {
			clusterError(w, http.StatusBadGateway, "suspend_failed", err.Error())
			return
		}
	}
	w.WriteHeader(http.StatusNoContent)
}

// wake starts waking a Cluster's core and answers at once: 202, or 409 no_room while the Quark Cluster has no room
// for it (its last wake, within the last minute, failed for that; it keeps trying on its own).
func (c *clusters) wake(w http.ResponseWriter, r *http.Request, dp string) {
	if marked, err := c.marked(r.Context(), dp); err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	} else if marked {
		clusterError(w, http.StatusConflict, "deleting", errClusterDeleting.Error())
		return
	}
	ref := clusterRef(dp)
	c.g.check(r.Context(), ref, true)
	if _, _, noRoom := c.g.wakeFailureDetail(ref); noRoom {
		clusterError(w, http.StatusConflict, "no_room", "the Quark Cluster has no room for it right now: other runtimes are awake")
		return
	}
	w.WriteHeader(http.StatusAccepted)
}

// isUpgrading: this gateway is upgrading the Cluster.
func (c *clusters) isUpgrading(dp string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.upgrading[dp]
}

// beginUpgrade claims the Cluster for an upgrade here; false while one runs.
func (c *clusters) beginUpgrade(dp string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.upgrading[dp] {
		return false
	}
	c.upgrading[dp] = true
	return true
}

func (c *clusters) endUpgrade(dp string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	delete(c.upgrading, dp)
}

// upgradeTimeout bounds one actor's upgrade: a 24 GiB worker host's snapshot alone takes about 7 minutes.
var upgradeTimeout = 30 * time.Minute

// upgrade moves a Cluster's core and worker hosts to their templates' newest image, as `kind-migrate` does: each is
// suspended (a snapshot first), repointed and cold-boots on its next use; their files are kept.
//
// It answers 202 and runs on apart from the request: snapshots take minutes, longer than Quark Cloud waits, and an
// upgrade cut off part-way left the Cluster half-moved. The core goes first, and a worker host that can't be moved
// (stuck, crashed again) doesn't hold the rest back: it is logged, and the core's own repair (quarkd worker_hosts.rs
// Doctor) replaces a host that stays down, on the new template. Quark Cloud sees the result in the core's state
// (current).
func (c *clusters) upgrade(w http.ResponseWriter, r *http.Request, dp string) {
	if c.workers == nil || c.g.upgrader == nil {
		clusterError(w, http.StatusNotImplemented, "not_supported", "this Quark Cluster can't upgrade Clusters")
		return
	}
	if marked, err := c.marked(r.Context(), dp); err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	} else if marked {
		clusterError(w, http.StatusConflict, "deleting", errClusterDeleting.Error())
		return
	}
	opts, err := c.coreEgress(r.Context(), dp)
	if err != nil {
		clusterError(w, http.StatusBadGateway, "upgrade_failed", "the org's agents: "+err.Error())
		return
	}
	refs, err := c.clusterActors(r.Context(), dp)
	if err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	if !c.beginUpgrade(dp) {
		w.WriteHeader(http.StatusAccepted)
		return
	}
	core := refs[len(refs)-1]
	order := append([]actorRef{core}, refs[:len(refs)-1]...)
	base := context.WithoutCancel(r.Context())
	go func() {
		defer c.endUpgrade(dp)
		for _, ref := range order {
			// Re-read before each further actor: a deletion on the other
			// replica stops the rest. An upgrade makes no actor, so there is
			// nothing to take back; it may leave an egress policy or a template.
			if marked, err := c.marked(base, dp); err != nil || marked {
				if err != nil {
					slog.Warn("cluster upgrade: reading its entry", "dp", dp, "err", err)
				}
				return
			}
			persona := workerTemplate
			if ref == core {
				persona = coreTemplate
			} else {
				c.workers.drop(ref)
			}
			ctx, cancel := context.WithTimeout(base, upgradeTimeout)
			err := c.moveToTemplate(ctx, dp, ref, persona, opts)
			cancel()
			if err != nil {
				slog.Error("cluster upgrade", "dp", dp, "actor", ref.name, "err", err)
				if ref == core {
					return // its worker hosts stay as they are until the next upgrade
				}
				continue
			}
			slog.Info("cluster upgrade", "dp", dp, "actor", ref.name, "template", persona)
		}
	}()
	w.WriteHeader(http.StatusAccepted)
}

// clusterActors is a Cluster's worker hosts, then its core.
func (c *clusters) clusterActors(ctx context.Context, dp string) ([]actorRef, error) {
	actors, err := c.workers.actors.ListActors(ctx, clusterRef(dp).atespace)
	if status.Code(err) == codes.NotFound {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	var refs []actorRef
	for _, a := range actors {
		if name := a.GetMetadata().GetName(); strings.HasPrefix(name, workerPrefix) {
			refs = append(refs, workerRef(dp, strings.TrimPrefix(name, workerPrefix)))
		}
	}
	return append(refs, clusterRef(dp)), nil
}

// coreEgress is what a core's egress policy is made from (provision.go egressPolicy).
func (c *clusters) coreEgress(ctx context.Context, dp string) (egressOptions, error) {
	agents, err := c.clusterAgents(ctx, dp)
	if err != nil {
		return egressOptions{}, err
	}
	people, err := c.clusterPersonAgents(ctx, dp)
	if err != nil {
		return egressOptions{}, err
	}
	trackers, err := c.clusterTrackers(ctx, dp, people)
	if err != nil {
		return egressOptions{}, err
	}
	// A tracker sign-in has no rules of its own: the org's tracker says where it goes.
	signIns := slices.DeleteFunc(slices.Clone(people), func(k string) bool { return slices.Contains(trackerKinds, k) })
	return egressOptions{ClusterGitHub: c.githubEgress, OrgAgents: withoutOverlap(agents, signIns), PersonAgents: signIns,
		Trackers: trackers}, nil
}

// syncEgress gives a running core the egress policy this gateway makes, once per Cluster per gateway start: a core
// made before CLUSTER_GITHUB_EGRESS changed (or the rules did) gets the current one at its first request.
func (c *clusters) syncEgress(dp string) {
	c.mu.Lock()
	if c.egressSynced[dp] {
		c.mu.Unlock()
		return
	}
	c.egressSynced[dp] = true
	c.mu.Unlock()
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		if marked, err := c.marked(ctx, dp); err != nil {
			slog.Warn("cluster egress policy: reading its entry", "dp", dp, "err", err)
			c.mu.Lock()
			delete(c.egressSynced, dp)
			c.mu.Unlock()
			return
		} else if marked {
			return
		}
		opts, err := c.coreEgress(ctx, dp)
		if err == nil {
			err = c.g.prov.EgressPolicy(ctx, clusterRef(dp), coreTemplate, opts)
		}
		if err != nil {
			slog.Warn("cluster egress policy", "dp", dp, "err", err)
			c.mu.Lock()
			delete(c.egressSynced, dp) // try again at its next request
			c.mu.Unlock()
		}
	}()
}

// provision makes the Cluster's actor (or finds it), then hands it its settings with the registration code.
func (c *clusters) provision(ctx context.Context, dp, code, org, owner string) error {
	// Only a first read may find no entry: a marked one is being deleted, and a
	// tombstone (which also has no key) is already gone.
	if _, marked, err := c.keys.Entry(ctx, dp); err != nil {
		return fmt.Errorf("reading the Cluster's entry: %w", err)
	} else if marked {
		return errClusterDeleting
	}
	if _, err := c.ensureKey(ctx, dp); err != nil {
		// A mark landing between the Entry read above and SaveKey refuses it:
		// the Cluster is being deleted, and no core is made.
		if _, marked, merr := c.keys.Entry(ctx, dp); merr == nil && marked {
			return errClusterDeleting
		}
		return fmt.Errorf("the Cluster's secrets key: %w", err)
	}
	// After the key: SaveKey makes the CLUSTER# item and refuses one that exists.
	if org != "" && c.agents != nil {
		if err := c.agents.SetClusterOrg(ctx, dp, org); err != nil {
			return fmt.Errorf("the Cluster's org: %w", err)
		}
	}
	if owner != "" && c.people != nil {
		if err := c.people.SetClusterOwner(ctx, dp, owner); err != nil {
			return fmt.Errorf("the Cluster's owner: %w", err)
		}
	}
	ref := clusterRef(dp)
	opts, err := c.coreEgress(ctx, dp)
	if err != nil {
		return fmt.Errorf("the org's agents: %w", err)
	}
	if err := c.g.prov.Provision(ctx, ref, coreTemplate, opts); err != nil {
		return err
	}
	// A deletion may have marked the entry while the actor was being made: it
	// goes again, and the provision is refused. gone, not marked, here:
	// ensureKey has just read or made the entry in this same request, so a
	// missing entry means an older replica removed it while the core was
	// being made.
	if gone, err := c.gone(ctx, dp); err != nil {
		slog.Warn("cluster provision: reading its entry after making it", "dp", dp, "err", err)
		return fmt.Errorf("reading the Cluster's entry: %w", err)
	} else if gone {
		// Taking it back outlives the caller: a caller that hangs up must not
		// leave the core behind.
		dctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Minute)
		defer cancel()
		if err := c.g.prov.Delete(dctx, ref); err != nil {
			slog.Error("cluster provision: taking back the core of a deleted Cluster", "dp", dp, "err", err)
		}
		return errClusterDeleting
	}
	return c.pushSettings(ctx, dp, code)
}

func (c *clusters) ensureKey(ctx context.Context, dp string) ([]byte, error) {
	key, err := c.keys.Key(ctx, dp)
	if err != nil || key != nil {
		return key, err
	}
	key = make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		return nil, err
	}
	return key, c.keys.SaveKey(ctx, dp, key)
}

func (c *clusters) pushSettings(ctx context.Context, dp, code string) error {
	if marked, err := c.marked(ctx, dp); err != nil {
		return fmt.Errorf("reading the Cluster's entry: %w", err)
	} else if marked {
		return errClusterDeleting
	}
	key, err := c.keys.Key(ctx, dp)
	if err != nil {
		return err
	}
	if key == nil {
		return errors.New("no secrets key for this Cluster")
	}
	if c.state != nil {
		if err := c.state.BringBack(ctx, dp, clusterRef(dp)); err != nil {
			return err
		}
	}
	body := map[string]any{
		"data_plane":             dp,
		"control_plane":          c.cloudURL,
		"control_plane_internal": c.cloudInternal,
		"address":                c.cloudURL + "/dp/" + dp,
		"secrets_key":            base64.StdEncoding.EncodeToString(key),
	}
	if code != "" {
		body["registration_code"] = code
	}
	if c.workers != nil && c.workers.hosts > 0 { // the core runs no workers itself then (workspace-pairing)
		body["worker_hosts"] = c.workers.hosts
		if c.workers.idleMinutes > 0 {
			body["worker_idle_minutes"] = c.workers.idleMinutes
		}
	}
	b, _ := json.Marshal(body)
	return c.push.CoreConfig(ctx, clusterRef(dp), b)
}

// repush hands a core that answered 502 its settings again, at most every clusterRepushEvery.
func (c *clusters) repush(dp string) {
	now := time.Now()
	c.mu.Lock()
	if last, ok := c.pushed[dp]; ok && now.Sub(last) < clusterRepushEvery {
		c.mu.Unlock()
		return
	}
	c.pushed[dp] = now
	c.mu.Unlock()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := c.pushSettings(ctx, dp, ""); err != nil {
		slog.Warn("cluster settings push", "dp", dp, "err", err)
	}
}

// clusterPath splits /dp/<dp>/<rest> into the data plane and the core's path; ok is false for anything else.
func clusterPath(p string) (dp, rest string, ok bool) {
	tail, found := strings.CutPrefix(p, "/dp/")
	if !found {
		return "", "", false
	}
	dp, rest, _ = strings.Cut(tail, "/")
	if !dataPlaneID.MatchString(dp) {
		return "", "", false
	}
	return dp, "/" + rest, true
}

// withoutToken is a query string less its access_token, everything else as the client wrote it.
func withoutToken(query string) string {
	if query == "" {
		return ""
	}
	var keep []string
	for _, pair := range strings.Split(query, "&") {
		name, _, _ := strings.Cut(pair, "=")
		if n, err := url.QueryUnescape(name); err == nil && n == "access_token" {
			continue
		}
		keep = append(keep, pair)
	}
	return strings.Join(keep, "&")
}

// A webview can't set headers on a WebSocket, but it can offer subprotocols: the app offers socketProtocol, which is
// answered, and socketBearer+<token>, which goes no further than here. Unlike a URL, no access log has them.
const (
	socketProtocol = "quark.v1"
	socketBearer   = "bearer."
	// socketAuthHeader tells the app this gateway reads the token there. Cores say "core", which an older gateway
	// passes on although it reads only the URL, so the app goes by "gateway" on a Cluster.
	socketAuthHeader = "X-Quark-Socket-Auth"
)

func socketProtocols(h http.Header) []string {
	var out []string
	for _, v := range h.Values("Sec-WebSocket-Protocol") {
		for _, p := range strings.Split(v, ",") {
			if p = strings.TrimSpace(p); p != "" {
				out = append(out, p)
			}
		}
	}
	return out
}

// withoutSocketAuth drops the app's own subprotocols from h, keeping any others.
func withoutSocketAuth(h http.Header) {
	var keep []string
	for _, p := range socketProtocols(h) {
		if p != socketProtocol && !strings.HasPrefix(p, socketBearer) {
			keep = append(keep, p)
		}
	}
	h.Del("Sec-WebSocket-Protocol")
	if len(keep) > 0 {
		h.Set("Sec-WebSocket-Protocol", strings.Join(keep, ", "))
	}
}

// requestToken is the token on a request. Only a WebSocket may carry it outside Authorization: as a subprotocol, or
// from apps older than that in its URL.
func requestToken(r *http.Request) string {
	if t, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer "); ok {
		return strings.TrimSpace(t)
	}
	if strings.EqualFold(r.Header.Get("Upgrade"), "websocket") {
		for _, p := range socketProtocols(r.Header) {
			if t, ok := strings.CutPrefix(p, socketBearer); ok {
				return t
			}
		}
		return r.URL.Query().Get("access_token")
	}
	return ""
}

func (c *clusters) serveCluster(w http.ResponseWriter, r *http.Request) {
	dp, rest, ok := clusterPath(r.URL.Path)
	if !ok {
		clusterError(w, http.StatusNotFound, "not_found", "no such Cluster")
		return
	}
	if rest == "/" && !strings.HasSuffix(r.URL.Path, "/") { // /dp/<dp>: the app's relative URLs need the slash
		http.Redirect(w, r, r.URL.Path+"/", http.StatusMovedPermanently)
		return
	}
	// The desktop app calls a Cluster from its own origin (tauri://localhost and the like). Its CORS preflight carries
	// no token, so it is answered here, and so are this gateway's own errors (401, asleep, waking), which the app must
	// read. The core's answers carry quarkd's own CORS headers.
	if origin := appOrigin(r); origin != "" {
		if r.Method == http.MethodOptions && r.Header.Get("Access-Control-Request-Method") != "" {
			appPreflight(w, origin)
			return
		}
		appCORS(w, origin)
	}
	if rest == "/code" || strings.HasPrefix(rest, "/code/") { // a core runs no editor (workspace-entrypoint)
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	if r.Method == http.MethodPost && strings.HasPrefix(rest, issueHookPath) {
		c.serveHook(w, r, dp, rest)
		return
	}
	token := requestToken(r)
	// The desktop app always sends its bearer token; from its origins the session cookie counts for nothing, so the
	// core can let those origins in without letting in an ambient credential.
	if token == "" && appOrigin(r) == "" {
		if ck, err := r.Cookie(sessionCookie); err == nil && ck.Value != "" {
			token, _ = c.sessions.token(r.Context(), ck.Value, dp)
		}
	}
	if _, err := c.verify.check(r.Context(), token, dp); err != nil {
		if r.Method == http.MethodGet && wantsPage(r) { // a browser that isn't signed in: Quark Cloud signs it in
			http.Redirect(w, r, "/", http.StatusSeeOther)
			return
		}
		clusterError(w, http.StatusUnauthorized, "unauthorized", "a Quark Cloud token for this Cluster is required")
		return
	}
	if rest == activePath {
		c.seen(w, r, dp)
		return
	}
	arrived := time.Now()
	if !c.hold(w, r, dp, rest) {
		return
	}
	ref := clusterRef(dp)
	// Asleep stays asleep for an open tab's own traffic (its polls and reconnects), so the idle controller can put a
	// Cluster to sleep under it: only a page load or a request that asks (X-Quark-Wake: 1, the app's Resume) wakes it.
	page := wantsPage(r)
	mayWake := page || r.Header.Get(wakeHeader) == "1"
	ok, asleep, wk := c.g.check(r.Context(), ref, mayWake)
	// The actor of a Cluster that another request is waking runs before quarkd in it answers, so running is not enough.
	if wait := preferredWait(r); wait > 0 && mayWake && !page && !(ok && c.answers(r.Context(), dp, ref)) {
		wk, ok = c.waitAwake(r.Context(), dp, ref, wait-time.Since(arrived), wk)
	}
	if asleep {
		w.Header().Set(asleepHeader, "1")
		w.Header().Set("Cache-Control", "no-store")
		clusterError(w, http.StatusServiceUnavailable, "asleep", "Quark is asleep. Resume to wake it.")
		return
	}
	if !ok {
		if wk.deleting {
			w.Header().Set("Cache-Control", "no-store")
			if page {
				deletingPage(w)
				return
			}
			clusterError(w, http.StatusConflict, "deleting", errClusterDeleting.Error())
			return
		}
		w.Header().Set("Retry-After", wakeRetry)
		w.Header().Set("Cache-Control", "no-store")
		if page {
			wakingPage(w, wk)
			return
		}
		msg := "Quark is waking up."
		if wk.err != nil {
			msg = "Quark couldn't wake: " + shortErr(wk.err)
			w.Header().Set(wakeHeaderErr, wakeProblem(wk.err))
		}
		clusterError(w, http.StatusServiceUnavailable, "waking", msg)
		return
	}
	c.syncEgress(dp)
	ctx := context.WithValue(r.Context(), actorKey{}, ref)
	ctx = context.WithValue(ctx, dataPlaneKey{}, dp)
	ctx = context.WithValue(ctx, prefixKey{}, "/dp/"+dp)
	if slices.Contains(socketProtocols(r.Header), socketProtocol) {
		ctx = context.WithValue(ctx, socketProtocolKey{}, true)
	}
	r2 := r.Clone(ctx)
	r2.URL.Path = rest
	r2.URL.RawPath = ""
	r2.Header.Set("Authorization", "Bearer "+token)
	// quarkd sets its own CORS headers; two Access-Control-Allow-Origin values would make the browser refuse both.
	for _, h := range appCORSHeaders {
		w.Header().Del(h)
	}
	c.proxy.ServeHTTP(w, r2)
}

// savingHeader is on a 503 for a request that went no further than here, because the Cluster is being paused for a
// snapshot (keeper.go): the app sends it again by itself (app/src/api/client.ts).
const savingHeader = "X-Quark-Saving"

// holdFor is how long a request waits here for the end of a pause: well under the 60 s that CloudFront and browsers give
// an answer. A pause takes seconds; past this the app does the waiting.
var holdFor = 20 * time.Second

const holdPoll = 250 * time.Millisecond

// hold keeps a request here while its Cluster is being paused for a snapshot, so that it is neither lost nor answered
// with an error, and is true when it may go on. The app's health check is answered at once: that is how it learns of the
// pause.
func (c *clusters) hold(w http.ResponseWriter, r *http.Request, dp, rest string) bool {
	if c.pauses == nil {
		return true
	}
	for until := time.Now().Add(holdFor); c.pauses.Pausing(r.Context(), dp); {
		if rest == "/v1/health" || time.Now().After(until) {
			saving(w, r)
			return false
		}
		select {
		case <-r.Context().Done():
			return false
		case <-time.After(holdPoll):
		}
	}
	return true
}

func saving(w http.ResponseWriter, r *http.Request) {
	w.Header().Set(savingHeader, "1")
	w.Header().Set("Retry-After", "1")
	w.Header().Set("Cache-Control", "no-store")
	if wantsPage(r) {
		wakingPage(w, wake{})
		return
	}
	clusterError(w, http.StatusServiceUnavailable, "saving", "Quark is saving a snapshot. This wasn't sent; try again in a moment.")
}

// maxWait is the longest a request asks to be held while its Cluster wakes: CloudFront drops one that is silent for 60 s.
const maxWait = 50 * time.Second

// wakePoll is how often a held request looks whether its Cluster is up yet.
var wakePoll = 500 * time.Millisecond

// preferredWait is how long the client asks to be held (RFC 7240 `Prefer: wait=<seconds>`), at most maxWait; 0 when it
// doesn't ask.
func preferredWait(r *http.Request) time.Duration {
	for _, line := range r.Header.Values("Prefer") {
		for _, p := range strings.FieldsFunc(line, func(c rune) bool { return c == ',' || c == ';' }) {
			name, value, _ := strings.Cut(strings.TrimSpace(p), "=")
			if !strings.EqualFold(strings.TrimSpace(name), "wait") {
				continue
			}
			if n, err := strconv.Atoi(strings.Trim(strings.TrimSpace(value), `"`)); err == nil && n > 0 {
				return time.Duration(min(n, int(maxWait/time.Second))) * time.Second
			}
		}
	}
	return 0
}

// waitAwake holds a request that asks to wake its Cluster (X-Quark-Wake: 1) and to wait for it (Prefer: wait), until
// Quark there answers or the wait is over. A phone answering from its lock screen gets seconds from iOS, too few to poll
// for the wake itself, so it hands over one request and this holds it. wk is the wake already under way.
func (c *clusters) waitAwake(ctx context.Context, dp string, ref actorRef, wait time.Duration, wk wake) (wake, bool) {
	ctx, cancel := context.WithTimeout(ctx, wait)
	defer cancel()
	for {
		select {
		case <-ctx.Done():
			return wk, false
		case <-time.After(wakePoll):
		}
		if c.pauses != nil && c.pauses.Pausing(ctx, dp) {
			continue // the keeper resumes it
		}
		var ok bool
		if ok, wk = c.g.awake(ctx, ref); wk.deleting {
			return wk, false // being deleted: the caller answers at once, not at the wait's end
		} else if ok && c.answers(ctx, dp, ref) {
			return wk, true
		}
	}
}

// answers is whether quarkd in a Cluster is up: a resumed actor runs before it is, and a request sent then is lost to a
// 502. A core that waits for its settings gets them, as a proxied 502 would see to.
func (c *clusters) answers(ctx context.Context, dp string, ref actorRef) bool {
	c.syncEgress(dp)
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	u := url.URL{Scheme: "http", Host: upstreamHost(ref.atespace, ref.name, c.g.actorPort), Path: "/v1/health"}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u.String(), nil)
	if err != nil {
		return false
	}
	resp, err := c.proxy.Transport.RoundTrip(req)
	if err != nil {
		return false
	}
	defer resp.Body.Close()
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 64<<10))
	if resp.StatusCode == http.StatusBadGateway {
		go c.repush(dp)
	}
	// Any answer of quarkd's own will do: without a token that is a 401.
	return resp.StatusCode < 500
}

// appOrigins are the desktop app's origins, as quarkd allows them (crates/quarkd/src/api/mod.rs APP_ORIGINS).
var appOrigins = map[string]bool{
	"tauri://localhost":      true,
	"http://tauri.localhost": true,
	"http://localhost:1420":  true,
	"http://127.0.0.1:1420":  true,
}

var appCORSHeaders = []string{"Access-Control-Allow-Origin", "Access-Control-Expose-Headers", "Vary", socketAuthHeader}

// appOrigin is the request's Origin when it is the desktop app's, else "".
func appOrigin(r *http.Request) string {
	if o := r.Header.Get("Origin"); appOrigins[o] {
		return o
	}
	return ""
}

func appCORS(w http.ResponseWriter, origin string) {
	w.Header().Set("Access-Control-Allow-Origin", origin)
	w.Header().Set("Access-Control-Expose-Headers", asleepHeader+", "+wakeHeaderErr+", "+savingHeader+", Retry-After, "+socketAuthHeader)
	w.Header().Set(socketAuthHeader, "gateway")
	w.Header().Set("Vary", "Origin")
}

// appPreflight answers the desktop app's CORS preflight with what quarkd allows.
func appPreflight(w http.ResponseWriter, origin string) {
	appCORS(w, origin)
	w.Header().Set("Access-Control-Allow-Methods", "GET, POST, PUT, PATCH, DELETE")
	w.Header().Set("Access-Control-Allow-Headers", "content-type, accept, authorization, idempotency-key, prefer, x-quark-wake")
	w.Header().Set("Access-Control-Max-Age", "600")
	w.WriteHeader(http.StatusNoContent)
}

// seen answers activePath: it records the time (throttled) and never touches the actor.
func (c *clusters) seen(w http.ResponseWriter, r *http.Request, dp string) {
	if r.Method != http.MethodPost {
		clusterError(w, http.StatusMethodNotAllowed, "method", "POST")
		return
	}
	now := time.Now()
	c.mu.Lock()
	due := now.Sub(c.activeAt[dp]) >= activeEvery
	if due {
		c.activeAt[dp] = now
	}
	c.mu.Unlock()
	if due && c.active != nil {
		if err := c.active.Seen(r.Context(), dp, now); err != nil {
			slog.Warn("cluster activity", "dp", dp, "err", err)
			c.mu.Lock()
			delete(c.activeAt, dp) // try again on the next ping
			c.mu.Unlock()
		}
	}
	w.WriteHeader(http.StatusNoContent)
}

// issueHookPath is quarkd's tracker webhook (api::ISSUE_HOOK_PATH): it carries the tracker's signature, which the core
// checks, not a Quark Cloud token.
const issueHookPath = "/v1/hooks/issues/"

// hookWait bounds how long a webhook is held while the core wakes: trackers don't retry a failed delivery.
var hookWait = 90 * time.Second

// serveHook forwards a tracker's webhook, waking the core first and holding the delivery until it is up.
func (c *clusters) serveHook(w http.ResponseWriter, r *http.Request, dp, rest string) {
	c.syncEgress(dp) // a webhook may be the first request a core gets since this gateway started
	ref := clusterRef(dp)
	ctx, cancel := context.WithTimeout(r.Context(), hookWait)
	defer cancel()
	for {
		var ok, asleep bool
		var wk wake
		if c.pauses == nil || !c.pauses.Pausing(ctx, dp) { // else the keeper resumes it
			ok, asleep, wk = c.g.check(ctx, ref, false) // a crashed core is the keeper's: webhooks don't restart it
		}
		if asleep {
			ok, wk = c.g.awake(ctx, ref)
		}
		if wk.deleting {
			clusterError(w, http.StatusConflict, "deleting", errClusterDeleting.Error())
			return
		}
		if ok {
			break
		}
		select {
		case <-ctx.Done():
			msg := "Quark didn't wake in time"
			if wk.err != nil {
				msg += ": " + shortErr(wk.err)
			}
			w.Header().Set("Retry-After", wakeRetry)
			clusterError(w, http.StatusServiceUnavailable, "waking", msg)
			return
		case <-time.After(time.Second):
		}
	}
	rctx := context.WithValue(r.Context(), actorKey{}, ref)
	rctx = context.WithValue(rctx, dataPlaneKey{}, dp)
	rctx = context.WithValue(rctx, prefixKey{}, "/dp/"+dp)
	r2 := r.Clone(rctx)
	r2.URL.Path = rest
	r2.URL.RawPath = ""
	r2.Header.Del("Authorization")
	c.proxy.ServeHTTP(w, r2)
}

// The app's sleep protocol (app/src/api/client.ts): a 503 with asleepHeader pauses its polling until the person
// resumes, which sends wakeHeader.
const (
	asleepHeader = "X-Quark-Workspace-Asleep"
	wakeHeader   = "X-Quark-Wake"
)

// errCoreStarting: the Cluster answered 502–504 because Quark in it isn't up yet: just resumed, still resuming at the
// router, or waiting for its settings after a cold boot.
var errCoreStarting = errors.New("quark is starting")

// wakeHeaderErr carries why the last wake failed on a 503 while Quark retries, so the waking page (which polls rather
// than reloads) can say so.
const wakeHeaderErr = "X-Quark-Wake-Error"

// noRoomProblem is a full Quark Cluster as people read it. Where workers are autoscaled (autoscale.go) another machine
// may be on its way.
const noRoomProblem = "The Quark Cluster has no room for it right now: other runtimes are awake. It keeps trying, and wakes as soon as a machine is added, which takes a few minutes, or another runtime goes to sleep."

// wakeProblem is a failed wake as people read it.
func wakeProblem(err error) string {
	if status.Code(err) == codes.ResourceExhausted {
		return noRoomProblem
	}
	return "The last try failed (" + shortErr(err) + "). Trying again."
}

// crashProblem is a crashed core as admins read it.
func crashProblem(message string) string {
	if message != "" {
		message = " (" + shortErr(errors.New(message)) + ")"
	}
	return "It stopped unexpectedly" + message + ". Quark restarts it from its last snapshot, and waits longer each time it stops again."
}

// wakeFailure is the error of the last wake of ref when it failed within the last minute, else "", with when its
// run of failures began and whether the Quark Cluster had no room for it.
func (g *gateway) wakeFailure(ref actorRef) string {
	p, _, _ := g.wakeFailureDetail(ref)
	return p
}

func (g *gateway) wakeFailureDetail(ref actorRef) (problem string, since time.Time, noRoom bool) {
	g.mu.Lock()
	defer g.mu.Unlock()
	w, ok := g.wakes[ref]
	if !ok || w.err == nil || (!w.ended.IsZero() && time.Since(w.ended) > time.Minute) {
		return "", time.Time{}, false
	}
	return wakeProblem(w.err), w.failingSince, status.Code(w.err) == codes.ResourceExhausted
}

// wakingPage is a page load while the core resumes: the Quark mark at play while it asks, every couple of seconds,
// whether Quark is up, and opens it when it is. Without scripts it reloads itself instead.
func wakingPage(w http.ResponseWriter, wk wake) {
	note, title, problem := "Nothing is lost while Quark sleeps.", "Waking Quark", ""
	if wk.err != nil {
		title, problem = "Quark can't wake yet", html.EscapeString(wakeProblem(wk.err))
		w.Header().Set(wakeHeaderErr, wakeProblem(wk.err))
	}
	since := int64(0)
	if !wk.started.IsZero() {
		since = time.Since(wk.started).Milliseconds()
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.WriteHeader(http.StatusServiceUnavailable)
	fmt.Fprintf(w, wakingHTML, wakeRetry, title, problem, note, since)
}

// wakingHTML: the refresh seconds, the heading, why the last wake failed (empty: none), the note, and how long the
// wake has run (ms). The mark is the app's favicon
// (app/public/favicon.svg) with its two dots as quarks: they orbit while a third joins them.
const wakingHTML = `<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><noscript><meta http-equiv="refresh" content="%s"></noscript>
<title>Waking Quark</title>
<style>
:root{color-scheme:dark}
body{margin:0;min-height:100vh;display:grid;place-items:center;background:radial-gradient(ellipse at 50%% 40%%,#1b2333 0,#131418 60%%);color:#e4e5e8;font:15px/1.5 system-ui,-apple-system,sans-serif;overflow:hidden}
main{display:flex;flex-direction:column;align-items:center;text-align:center;gap:18px;padding:24px;max-width:440px}
.stage{position:relative;width:180px;height:180px}
.mark{position:absolute;inset:40px}
.base{opacity:.22}.frame{stroke-dasharray:24 76;animation:trace 1.8s linear infinite}
.orbit{position:absolute;inset:0;animation:spin 3.2s linear infinite}
.orbit.b{animation-duration:4.4s;animation-direction:reverse;inset:14px}
.orbit.c{animation-duration:5.6s;inset:-6px}
.q{position:absolute;top:0;left:50%%;width:12px;height:12px;margin-left:-6px;border-radius:50%%;box-shadow:0 0 14px currentColor}
.q.r{background:#f06a6a;color:#f06a6a}.q.g{background:#5fd39a;color:#5fd39a}.q.b{background:#4a9cf6;color:#4a9cf6}
.dot{transform-box:fill-box;transform-origin:center;animation:pulse 1.6s ease-in-out infinite}
.dot.two{animation-delay:.8s}
h1{font-size:22px;font-weight:600;margin:0;letter-spacing:-.01em}
.line{color:#a1a2a8;margin:0;min-height:1.5em;transition:opacity .4s}
.note{color:#6f7179;font-size:13px;margin:0}
.problem{color:#f0a0a0;background:#2a1a1d;border:1px solid #5a2a30;border-radius:8px;padding:10px 12px;margin:0;font-size:14px}
.problem:empty{display:none}
.bar{width:220px;height:3px;border-radius:2px;background:#24262d;overflow:hidden}
.bar i{display:block;height:100%%;width:40%%;background:linear-gradient(90deg,transparent,#4a9cf6,transparent);animation:sweep 1.4s ease-in-out infinite}
@keyframes trace{from{stroke-dashoffset:0}to{stroke-dashoffset:-100}}
@keyframes spin{to{transform:rotate(360deg)}}
@keyframes pulse{50%%{transform:scale(1.25)}}
@keyframes sweep{from{transform:translateX(-100%%)}to{transform:translateX(250%%)}}
@media (prefers-reduced-motion:reduce){*{animation:none!important}.frame{stroke-dasharray:none}}
</style></head><body><main>
<div class="stage" aria-hidden="true">
<div class="orbit"><span class="q r"></span></div><div class="orbit b"><span class="q g"></span></div><div class="orbit c"><span class="q b"></span></div>
<svg class="mark" viewBox="0 0 100 100"><path class="base" d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="#4a9cf6" stroke-width="15" stroke-linejoin="round"/><path class="frame" pathLength="100" d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="#4a9cf6" stroke-width="15" stroke-linejoin="round"/><circle class="dot" cx="40" cy="60" r="11" fill="#4a9cf6"/><circle class="dot two" cx="80" cy="20" r="13" fill="#4a9cf6"/></svg>
</div>
<h1 id="h">%s</h1>
<p class="problem" id="problem" role="alert">%s</p>
<p class="line" id="line" role="status">Gathering your quarks…</p>
<div class="bar"><i></i></div>
<p class="note">%s It opens by itself when it's ready.<br><span id="t"></span></p>
</main>
<script>
(function(){
  var lines=["Gathering your quarks…","Binding the gluons…","Restoring your projects…","Waking the coordinators…","Warming up the agents…","Almost there…"];
  var start=Date.now()-%d, i=0, el=document.getElementById("line"), t=document.getElementById("t"),
    h=document.getElementById("h"), p=document.getElementById("problem");
  // A failed wake says why, and the hopeful lines stop until a try gets further.
  function problem(msg){p.textContent=msg||"";h.textContent=msg?"Quark can't wake yet":"Waking Quark";el.style.display=msg?"none":""}
  problem(p.textContent);
  setInterval(function(){if(p.textContent)return;i=Math.min(i+1,lines.length-1);el.style.opacity=0;setTimeout(function(){el.textContent=lines[i];el.style.opacity=1},400)},2600);
  setInterval(function(){var s=Math.round((Date.now()-start)/1000);if(s>=5)t.textContent=s+"s so far"},1000);
  function ask(){
    fetch(location.href,{headers:{"Accept":"text/html","X-Quark-Wake":"1"},cache:"no-store",credentials:"same-origin"})
      .then(function(r){if(r.status!==502&&r.status!==503&&r.status!==504){location.reload()}else{problem(r.headers.get("X-Quark-Wake-Error"));setTimeout(ask,2000)}})
      .catch(function(){setTimeout(ask,3000)});
  }
  setTimeout(ask,1500);
})();
</script></body></html>`

// ---- a browser's session --------------------------------------------------------------------------------------------

// sessionCookie is Quark Cloud's browser session (crates/quark-control web.rs): httpOnly, SameSite=Lax.
const sessionCookie = "quark_cloud_session"

// isGitHubTokenPath: Quark Cloud's /v1/data-planes/<dp>/github-token, however the path is spelled.
func isGitHubTokenPath(p string) bool {
	p = path.Clean("/" + p)
	rest, ok := strings.CutPrefix(p, "/v1/data-planes/")
	return ok && strings.HasSuffix(rest, "/github-token")
}

// sessionTokenPath is Quark Cloud's cookie-for-token trade, which the front door doesn't pass on.
const sessionTokenPath = "/v1/auth/web/token"

// sessionTokens trades a browser's session cookie for a user token for one Cluster at Quark Cloud's
// /v1/auth/web/token, and keeps each until a minute before it expires, so a page's many requests make one trade.
type sessionTokens struct {
	url  string
	http *http.Client
	now  func() time.Time

	mu    sync.Mutex
	cache map[[32]byte]sessionToken // sha256(cookie, dp)
}

type sessionToken struct {
	token string
	until time.Time
}

const maxSessionTokens = 10000

func (s *sessionTokens) token(ctx context.Context, cookie, dp string) (string, error) {
	key := sha256.Sum256([]byte(cookie + "\x00" + dp))
	now := s.now()
	s.mu.Lock()
	if t, ok := s.cache[key]; ok && now.Before(t.until) {
		s.mu.Unlock()
		return t.token, nil
	}
	s.mu.Unlock()
	body, _ := json.Marshal(map[string]string{"data_plane": dp})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.url, bytes.NewReader(body))
	if err != nil {
		return "", err
	}
	req.Header.Set("Content-Type", "application/json")
	req.AddCookie(&http.Cookie{Name: sessionCookie, Value: cookie})
	resp, err := s.http.Do(req)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return "", fmt.Errorf("quark cloud: HTTP %d", resp.StatusCode)
	}
	var out struct {
		Token     string `json:"token"`
		ExpiresIn int64  `json:"expires_in"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 16<<10)).Decode(&out); err != nil || out.Token == "" {
		return "", errors.New("quark cloud: no token")
	}
	s.mu.Lock()
	if len(s.cache) >= maxSessionTokens {
		for k, t := range s.cache {
			if !now.Before(t.until) {
				delete(s.cache, k)
			}
		}
		if len(s.cache) >= maxSessionTokens {
			s.cache = map[[32]byte]sessionToken{}
		}
	}
	s.cache[key] = sessionToken{token: out.Token, until: now.Add(time.Duration(out.ExpiresIn)*time.Second - time.Minute)}
	s.mu.Unlock()
	return out.Token, nil
}

// ---- Quark Cloud's tokens -----------------------------------------------------------------------------------------

// cloudVerifier checks Quark Cloud's EdDSA user tokens (crates/quark-auth: iss, aud = the data plane, kind "user"),
// with keys from Quark Cloud's JWKS, fetched again for an unknown kid at most once a minute.
type cloudVerifier struct {
	issuer, jwksURL string
	http            *http.Client
	now             func() time.Time

	mu      sync.Mutex
	keys    map[string]ed25519.PublicKey
	fetched time.Time
}

func newCloudVerifier(issuer, jwksURL string, client *http.Client) *cloudVerifier {
	return &cloudVerifier{issuer: issuer, jwksURL: jwksURL, http: client, now: time.Now, keys: map[string]ed25519.PublicKey{}}
}

type cloudClaims struct {
	Iss  string `json:"iss"`
	Sub  string `json:"sub"`
	Aud  string `json:"aud"`
	Exp  int64  `json:"exp"`
	Nbf  int64  `json:"nbf"`
	Kind string `json:"kind"`
	Org  string `json:"org"`
	Role string `json:"role"`
}

const cloudLeeway = 30 // seconds, as quark-auth's LEEWAY

func (v *cloudVerifier) key(ctx context.Context, kid string) (ed25519.PublicKey, error) {
	v.mu.Lock()
	k, ok := v.keys[kid]
	stale := v.now().Sub(v.fetched) >= time.Minute
	v.mu.Unlock()
	if ok {
		return k, nil
	}
	if !stale {
		return nil, errors.New("unknown key")
	}
	if err := v.refresh(ctx); err != nil {
		return nil, err
	}
	v.mu.Lock()
	defer v.mu.Unlock()
	if k, ok := v.keys[kid]; ok {
		return k, nil
	}
	return nil, errors.New("unknown key")
}

func (v *cloudVerifier) refresh(ctx context.Context) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, v.jwksURL, nil)
	if err != nil {
		return err
	}
	resp, err := v.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("JWKS: HTTP %d", resp.StatusCode)
	}
	var set struct {
		Keys []struct {
			Kty, Crv, Kid, X string
		} `json:"keys"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 64<<10)).Decode(&set); err != nil {
		return err
	}
	keys := map[string]ed25519.PublicKey{}
	for _, k := range set.Keys {
		raw, err := base64.RawURLEncoding.DecodeString(k.X)
		if k.Kty == "OKP" && k.Crv == "Ed25519" && err == nil && len(raw) == ed25519.PublicKeySize {
			keys[k.Kid] = ed25519.PublicKey(raw)
		}
	}
	v.mu.Lock()
	v.keys, v.fetched = keys, v.now()
	v.mu.Unlock()
	return nil
}

func (v *cloudVerifier) check(ctx context.Context, token, dataPlane string) (*cloudClaims, error) {
	parts := strings.Split(token, ".")
	if len(parts) != 3 {
		return nil, errors.New("malformed")
	}
	var head struct{ Alg, Kid string }
	if err := decodeSegment(parts[0], &head); err != nil || head.Alg != "EdDSA" {
		return nil, errors.New("algorithm")
	}
	key, err := v.key(ctx, head.Kid)
	if err != nil {
		return nil, err
	}
	sig, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil || !ed25519.Verify(key, []byte(parts[0]+"."+parts[1]), sig) {
		return nil, errors.New("signature")
	}
	var c cloudClaims
	if err := decodeSegment(parts[1], &c); err != nil {
		return nil, err
	}
	now := v.now().Unix()
	switch {
	case c.Iss != v.issuer:
		return nil, errors.New("issuer")
	case c.Aud != dataPlane:
		return nil, errors.New("audience")
	case c.Kind != "user" || c.Sub == "" || c.Org == "" || c.Role == "":
		return nil, errors.New("kind")
	case now >= c.Exp+cloudLeeway:
		return nil, errors.New("expired")
	case now+cloudLeeway < c.Nbf:
		return nil, errors.New("not yet valid")
	}
	return &c, nil
}

func decodeSegment(seg string, into any) error {
	raw, err := base64.RawURLEncoding.DecodeString(seg)
	if err != nil {
		return err
	}
	return json.NewDecoder(bytes.NewReader(raw)).Decode(into)
}

// ---- keys in DynamoDB, sealed with KMS ------------------------------------------------------------------------------

type clusterDDB interface {
	GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error)
	PutItem(context.Context, *dynamodb.PutItemInput, ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error)
	UpdateItem(context.Context, *dynamodb.UpdateItemInput, ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
	DeleteItem(context.Context, *dynamodb.DeleteItemInput, ...func(*dynamodb.Options)) (*dynamodb.DeleteItemOutput, error)
}

type clusterKMS interface {
	Encrypt(context.Context, *kms.EncryptInput, ...func(*kms.Options)) (*kms.EncryptOutput, error)
	Decrypt(context.Context, *kms.DecryptInput, ...func(*kms.Options)) (*kms.DecryptOutput, error)
}

// awsClusterKeys keeps CLUSTER#<dp> {key_ct} in the users table. The encryption context names the purpose and the
// data plane, so a ciphertext copied to another Cluster does not decrypt.
type awsClusterKeys struct {
	ddb          clusterDDB
	kms          clusterKMS
	table, keyID string
}

func (a *awsClusterKeys) context(dp string) map[string]string {
	return map[string]string{"purpose": "cluster-secrets-key", "data_plane": dp}
}

func (a *awsClusterKeys) pk(dp string) map[string]types.AttributeValue {
	return map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: "CLUSTER#" + dp}}
}

func (a *awsClusterKeys) Key(ctx context.Context, dp string) ([]byte, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: a.pk(dp), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return nil, err
	}
	ct, ok := out.Item["key_ct"].(*types.AttributeValueMemberB)
	if !ok {
		return nil, nil
	}
	plain, err := a.kms.Decrypt(ctx, &kms.DecryptInput{CiphertextBlob: ct.Value, KeyId: &a.keyID, EncryptionContext: a.context(dp)})
	if err != nil {
		return nil, err
	}
	return plain.Plaintext, nil
}

func (a *awsClusterKeys) SaveKey(ctx context.Context, dp string, key []byte) error {
	out, err := a.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &a.keyID, Plaintext: key, EncryptionContext: a.context(dp)})
	if err != nil {
		return err
	}
	item := a.pk(dp)
	item["key_ct"] = &types.AttributeValueMemberB{Value: out.CiphertextBlob}
	// Never replace a key: a second one would lock the core out of its own secrets.
	_, err = a.ddb.PutItem(ctx, &dynamodb.PutItemInput{TableName: &a.table, Item: item,
		ConditionExpression: aws.String("attribute_not_exists(pk)")})
	return err
}

func (a *awsClusterKeys) Entry(ctx context.Context, dp string) (bool, bool, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: a.pk(dp),
		ProjectionExpression: aws.String("pk, deleting_at"), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return false, false, err
	}
	_, exists := out.Item["pk"]
	_, marked := out.Item["deleting_at"]
	return exists, marked, nil
}

func (a *awsClusterKeys) MarkDeleting(ctx context.Context, dp string) error {
	// No condition: UpdateItem makes a bare entry when there is none, so a
	// PUT racing this DELETE is refused rather than making a key and a core.
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: a.pk(dp),
		// Keep the first mark: the sweep reads its age from it.
		UpdateExpression: aws.String("SET deleting_at = if_not_exists(deleting_at, :t)"),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":t": &types.AttributeValueMemberN{Value: strconv.FormatInt(time.Now().Unix(), 10)},
		}})
	return err
}

func (a *awsClusterKeys) Tombstone(ctx context.Context, dp string) error {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: a.pk(dp), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return err
	}
	if len(out.Item) == 0 {
		return nil
	}
	now := strconv.FormatInt(time.Now().Unix(), 10)
	// Numbered placeholders: attribute names may hold '-' (machine_<name>),
	// which DynamoDB refuses after '#'. deleted_at is never in REMOVE: it is
	// set below, and a path may not appear in two clauses. Remove in bounded
	// batches: pins accumulate one per host, and one expression over the
	// 4 KB limit would stop every retry at the last step. key_ct goes in the
	// first batch and deleted_at is set only in the last, so an entry that
	// says finished never still holds its key.
	var attrs []string
	for attr := range out.Item {
		if attr == "pk" || attr == "deleting_at" || attr == "deleted_at" {
			continue
		}
		attrs = append(attrs, attr)
	}
	slices.Sort(attrs)
	if i := slices.Index(attrs, "key_ct"); i > 0 {
		attrs = append([]string{"key_ct"}, append(attrs[:i], attrs[i+1:]...)...)
	}
	for start := 0; ; start += tombstoneBatch {
		end := min(len(attrs), start+tombstoneBatch)
		last := end >= len(attrs)
		names := map[string]string{}
		var remove []string
		for _, attr := range attrs[start:end] {
			name := fmt.Sprintf("#a%d", len(remove))
			names[name] = attr
			remove = append(remove, name)
		}
		// Keep the first times: the sweep reads the real age from them.
		expr := ""
		if start == 0 {
			expr = "SET deleting_at = if_not_exists(deleting_at, :t)"
		}
		if last {
			if expr != "" {
				expr += ", "
			} else {
				expr = "SET "
			}
			expr += "deleted_at = if_not_exists(deleted_at, :t)"
		}
		if len(remove) > 0 {
			if expr != "" {
				expr += " "
			}
			expr += "REMOVE " + strings.Join(remove, ", ")
		}
		if expr == "" {
			return nil
		}
		in := &dynamodb.UpdateItemInput{TableName: &a.table, Key: a.pk(dp),
			ConditionExpression: aws.String("attribute_exists(pk)"),
			UpdateExpression:    aws.String(expr)}
		if len(names) > 0 {
			in.ExpressionAttributeNames = names
		}
		if start == 0 || last {
			in.ExpressionAttributeValues = map[string]types.AttributeValue{
				":t": &types.AttributeValueMemberN{Value: now},
			}
		}
		_, err = a.ddb.UpdateItem(ctx, in)
		var cond *types.ConditionalCheckFailedException
		if errors.As(err, &cond) {
			return nil // gone between the read and the write: nothing left to tombstone
		}
		if err != nil {
			return err
		}
		if last {
			return nil
		}
	}
}

// tombstoneBatch bounds one Tombstone update's REMOVE clause.
const tombstoneBatch = 100
