package main

// Provisioning through ate-api with the gateway's own ServiceAccount token (principal
// system:serviceaccount:agent-system:workspace-gateway, a global owner through the global AccessPolicy in
// k8s/platform/workspace-gateway/ate-access-policy.yaml), and browser pairing through the workspace's
// pairing endpoint (images/base/rootfs/usr/local/bin/workspace-pairing) on actor port 8081, via atenet-router.
// The idle controller (idle.go) uses the same client and endpoint to suspend, resume and probe workspaces.

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/proto"
	"sigs.k8s.io/yaml"
)

type provisioner interface {
	// Provision creates atespace, template, actor and egress policy as needed and resumes the actor until it runs.
	// The template is the persona's (persona.go); the egress policy is egressPolicy's (persona and opts).
	Provision(ctx context.Context, ref actorRef, persona string, opts egressOptions) error
	// EgressPolicy replaces the actor's egress policy with egressPolicy's. Running actors use it from their next
	// connection. An actor that doesn't exist (yet) is left alone: Provision gives it the policy.
	EgressPolicy(ctx context.Context, ref actorRef, persona string, opts egressOptions) error
	// GitIdentity sets git's global user.name/user.email in the workspace.
	GitIdentity(ctx context.Context, ref actorRef, name, email string) error
	// HostLabel sets what the workspace shows as its host (shell prompt, Quark's environment name) and the GitHub login
	// its login banner reports ("" when not connected).
	HostLabel(ctx context.Context, ref actorRef, label, github string) error
	// AuthorizedKeys atomically replaces ~/.ssh/authorized_keys in the workspace via workspace-pairing.
	AuthorizedKeys(ctx context.Context, ref actorRef, keys []string) error
	// GatewayIdentity writes this workspace's name (gatewayIdentityName) to its identity file via workspace-pairing,
	// so quarkd knows which audience its gateway identity notes must name.
	GatewayIdentity(ctx context.Context, ref actorRef, name string) error
	Assignment(ctx context.Context, ref actorRef) (pod, node string)
	// Delete removes the actor and its egress policy (an extra workspace, extra.go); gone already is fine.
	Delete(ctx context.Context, ref actorRef) error
}

type ateProvisioner struct {
	addr, serverName string // api.ate-system.svc:443, api.ate-system.svc
	caFile           string // servicedns ClusterTrustBundle (same signer as the router's serving cert)
	tokenFile        string // projected ServiceAccount token, audience api.ate-system.svc
	templateDir      string // holds k8s/workspaces/template-<persona>.yaml (protojson as YAML)
	egressFile       string // k8s/workspaces/egress-policy.yaml; the per-persona and Kiro rules beside it (egressPolicy)
	image            string // overrides the base persona's image when set
	pairPort         int
	pair             *http.Client // DialContext through atenet-router
	pollEvery        time.Duration
	disks            workerDisks                                  // a new worker host's disk (worker_disks.go)
	control          func() (ateapi.ControlClient, func(), error) // tests; nil: dial ate-api
	noRoom           func(ref actorRef)                           // told of each resume refused for want of room (capacity.go); may be nil

	connMu sync.Mutex
	conn   *grpc.ClientConn // shared by every call; replaced when the CA bundle changes
	connCA []byte
}

// Substrate gives each actor a single egress policy named "default".
const actorEgressPolicyName = "default"

// bearerFile re-reads the projected token on every call: kubelet rotates it in place.
type bearerFile string

func (f bearerFile) GetRequestMetadata(context.Context, ...string) (map[string]string, error) {
	b, err := os.ReadFile(string(f))
	if err != nil {
		return nil, err
	}
	return map[string]string{"authorization": "Bearer " + strings.TrimSpace(string(b))}, nil
}

func (bearerFile) RequireTransportSecurity() bool { return true }

// oldConnGrace is how long a connection replaced by a rotated CA bundle stays open for the calls still using it.
const oldConnGrace = 2 * time.Minute

// client shares one connection: the gateway checks an actor's state on most requests to a Cluster, and a dial per
// call (a TLS handshake each) piles up under an open tab's polling. The CA bundle is re-read on every call, and a
// rotated one gets a new connection, so rotation is still picked up.
func (p *ateProvisioner) client() (ateapi.ControlClient, func(), error) {
	if p.control != nil {
		return p.control()
	}
	ca, err := os.ReadFile(p.caFile)
	if err != nil {
		return nil, nil, err
	}
	p.connMu.Lock()
	defer p.connMu.Unlock()
	if p.conn != nil && bytes.Equal(ca, p.connCA) {
		return ateapi.NewControlClient(p.conn), func() {}, nil
	}
	cc, err := p.dial(ca)
	if err != nil {
		return nil, nil, err
	}
	if old := p.conn; old != nil {
		time.AfterFunc(oldConnGrace, func() { _ = old.Close() })
	}
	p.conn, p.connCA = cc, ca
	return ateapi.NewControlClient(cc), func() {}, nil
}

func (p *ateProvisioner) dial(ca []byte) (*grpc.ClientConn, error) {
	pool := x509.NewCertPool()
	if !pool.AppendCertsFromPEM(ca) {
		return nil, errors.New("ate-api CA bundle has no certificates")
	}
	return grpc.NewClient(p.addr,
		grpc.WithTransportCredentials(credentials.NewTLS(&tls.Config{ServerName: p.serverName, RootCAs: pool, MinVersion: tls.VersionTLS13})),
		grpc.WithPerRPCCredentials(bearerFile(p.tokenFile)), grpc.WithUnaryInterceptor(allowPreview))
}

// loadProto parses a protojson YAML file the way kubectl-ate -f does.
func loadProto[T any, P interface {
	*T
	proto.Message
}](path string) (P, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	j, err := yaml.YAMLToJSON(b)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	var v T
	if err := protojson.Unmarshal(j, P(&v)); err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	return &v, nil
}

func ignoreExists(err error) error {
	if status.Code(err) == codes.AlreadyExists {
		return nil
	}
	return err
}

// egressOptions are the per-user parts of an actor's egress policy.
type egressOptions struct {
	// KiroAPIKey: the user saved a Kiro API key (kiro.go), so Kiro's hosts get it at egress.
	KiroAPIKey bool
	// ClusterGitHub: a Quark Cluster's core whose GitHub tokens are added at egress (clusters.go).
	ClusterGitHub bool
	// OrgAgents: the agent kinds a Cluster's org provides, whose keys are added at egress (org_agents.go).
	OrgAgents []string
	// PersonAgents: the agent kinds a Cluster's owner keeps, whose keys are added at egress (person_agents.go).
	PersonAgents []string
	// Trackers: the issue trackers the Cluster's org has on and its owner signed in to, kind -> host (trackers.go).
	Trackers map[string]string
	// ProjectSecrets: a worker host's project's custom secrets, added at egress on their hosts (project_secrets.go).
	// Only worker hosts pinned to one project get them; a core never does.
	ProjectSecrets []projectSecretMeta
}

// clusterGitHubRulesFile holds a Cluster core's GitHub rules, beside egress-policy.yaml.
const clusterGitHubRulesFile = "egress-rules-cluster-github.yaml"

// kiroRulesFile holds the Kiro API key rules, beside egress-policy.yaml.
const kiroRulesFile = "egress-rules-kiro-api-key.yaml"

func (p *ateProvisioner) hasKiroRules() bool {
	_, err := os.Stat(filepath.Join(filepath.Dir(p.egressFile), kiroRulesFile))
	return err == nil
}

// egressPolicy is an actor's egress policy, built from three rule sets, in this order:
//   - egress-policy.yaml, everyone's: open passthrough, plus GitHub and Bob credentials.
//   - egress-policy-<persona>.yaml, if the persona has one (bedrock-users: bedrock-proxy). No file: no extra rules.
//   - egress-rules-kiro-api-key.yaml, only with opts.KiroAPIKey. Without a saved key these rules would overwrite a
//     `kiro-cli login` token and answer 403 to everyone else, so no saved key means no rules (the file says more).
//
// A file that is named but can't be read fails the whole policy: the actor keeps the policy it has.
func (p *ateProvisioner) egressPolicy(ref actorRef, persona string, opts egressOptions) (*ateapi.EgressPolicy, error) {
	if persona == "" {
		persona = defaultPersona
	}
	if !personaName.MatchString(persona) { // it becomes a file name
		return nil, fmt.Errorf("bad persona %q", persona)
	}
	pol, err := loadProto[ateapi.EgressPolicy](p.egressFile)
	if err != nil {
		return nil, err
	}
	if persona == coreTemplate || persona == workerTemplate {
		// A workspace's credential rules (its user's GitHub token, Bob and Kiro keys) are for u-<id> actors: a Cluster's
		// core and worker hosts keep only the open internet from them, and have GitHub and org agent rules of their own.
		open := pol.Rules[:0]
		for _, r := range pol.Rules {
			if r.GetHttps() == nil {
				open = append(open, r)
			}
		}
		pol.Rules = open
		if opts.ClusterGitHub {
			gh, err := loadProto[ateapi.EgressPolicy](filepath.Join(filepath.Dir(p.egressFile), clusterGitHubRulesFile))
			if err != nil {
				return nil, err
			}
			pol.Rules = append(pol.Rules, gh.Rules...)
		}
		agents, err := p.orgAgentRules(opts.OrgAgents)
		if err != nil {
			return nil, err
		}
		pol.Rules = append(pol.Rules, agents...)
		people, err := p.personAgentRules(opts.PersonAgents)
		if err != nil {
			return nil, err
		}
		pol.Rules = append(pol.Rules, people...)
		trackers, err := p.trackerRules(opts.Trackers)
		if err != nil {
			return nil, err
		}
		pol.Rules = append(pol.Rules, trackers...)
		if persona == workerTemplate && len(opts.ProjectSecrets) > 0 {
			pol.Rules = append(pol.Rules, projectSecretRules(opts.ProjectSecrets, takenPatterns(pol.Rules))...)
		}
	}
	switch extra, err := loadProto[ateapi.EgressPolicy](strings.TrimSuffix(p.egressFile, ".yaml") + "-" + persona + ".yaml"); {
	case err == nil:
		pol.Rules = append(pol.Rules, extra.Rules...)
	case !errors.Is(err, fs.ErrNotExist):
		return nil, err
	}
	if opts.KiroAPIKey {
		kiro, err := loadProto[ateapi.EgressPolicy](filepath.Join(filepath.Dir(p.egressFile), kiroRulesFile))
		if err != nil {
			return nil, err
		}
		pol.Rules = append(pol.Rules, kiro.Rules...)
	}
	pol.Metadata = &ateapi.ResourceMetadata{Atespace: ref.atespace, Name: actorEgressPolicyName}
	return pol, nil
}

// putEgressPolicy creates the actor's egress policy, or replaces the one it has. Update needs the current uid and
// version, so a concurrent change makes it fail with Aborted or FailedPrecondition; it tries again then.
func putEgressPolicy(ctx context.Context, c ateapi.ControlClient, obj *ateapi.ObjectRef, pol *ateapi.EgressPolicy) error {
	var err error
	for range 3 {
		var cur *ateapi.EgressPolicy
		cur, err = c.GetActorEgressPolicy(ctx, &ateapi.GetActorEgressPolicyRequest{Actor: obj, Name: actorEgressPolicyName})
		switch {
		case status.Code(err) == codes.NotFound:
			_, err = c.CreateActorEgressPolicy(ctx, &ateapi.CreateActorEgressPolicyRequest{Actor: obj, EgressPolicy: pol})
			if status.Code(err) == codes.AlreadyExists {
				continue // created meanwhile: replace that one
			}
			return err
		case err != nil:
			return err
		}
		next := proto.Clone(pol).(*ateapi.EgressPolicy)
		next.Metadata = cur.GetMetadata() // uid and version are the update's preconditions
		_, err = c.UpdateActorEgressPolicy(ctx, &ateapi.UpdateActorEgressPolicyRequest{Actor: obj, EgressPolicy: next})
		if c := status.Code(err); c != codes.Aborted && c != codes.FailedPrecondition {
			return err
		}
	}
	return err
}

func (p *ateProvisioner) EgressPolicy(ctx context.Context, ref actorRef, persona string, opts egressOptions) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	obj := &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}
	a, err := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: obj})
	if status.Code(err) == codes.NotFound {
		return nil
	} else if err != nil {
		return fmt.Errorf("get actor: %w", err)
	}
	// Prefer the live actor template's persona: `ws-migrate --assign` updates the actor without touching USER#.persona.
	if m := personaOf.FindStringSubmatch(a.GetActorTemplate().GetName()); m != nil {
		persona = m[1]
	}
	pol, err := p.egressPolicy(ref, persona, opts)
	if err != nil {
		return err
	}
	if err := putEgressPolicy(ctx, c, obj, pol); err != nil {
		return fmt.Errorf("egress policy: %w", err)
	}
	return nil
}

func (p *ateProvisioner) Provision(ctx context.Context, ref actorRef, persona string, opts egressOptions) error {
	if persona == "" {
		persona = defaultPersona
	}
	pol, err := p.egressPolicy(ref, persona, opts)
	if err != nil {
		return err
	}
	tmpl, err := loadProto[ateapi.ActorTemplate](templatePath(p.templateDir, persona))
	if err != nil {
		return err
	}
	tmpl.Metadata.Atespace = ref.atespace
	if p.image != "" && persona == defaultPersona {
		tmpl.Containers[0].Image = p.image
	}
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	obj := &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}
	if _, err := c.CreateAtespace(ctx, &ateapi.CreateAtespaceRequest{Atespace: &ateapi.Atespace{
		Metadata: &ateapi.ResourceMetadata{Name: ref.atespace}}}); ignoreExists(err) != nil {
		return fmt.Errorf("create atespace: %w", err)
	}
	if persona == workerTemplate {
		host, err := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: obj})
		if status.Code(err) == codes.NotFound {
			host = nil
		} else if err != nil {
			return fmt.Errorf("get actor: %w", err)
		}
		if host == nil && p.disks.gib > 0 {
			if err := p.registerDisks(ctx, c); err != nil {
				return err
			}
		}
		if err := p.workerTemplateFor(tmpl, host); err != nil {
			return err
		}
	}
	if _, err := c.CreateActorTemplate(ctx, &ateapi.CreateActorTemplateRequest{ActorTemplate: tmpl}); ignoreExists(err) != nil {
		return fmt.Errorf("create actor template: %w", err)
	}
	if _, err := c.CreateActor(ctx, &ateapi.CreateActorRequest{Actor: &ateapi.Actor{
		Metadata:      &ateapi.ResourceMetadata{Atespace: ref.atespace, Name: ref.name},
		ActorTemplate: &ateapi.ObjectRef{Atespace: ref.atespace, Name: tmpl.GetMetadata().GetName()},
	}}); ignoreExists(err) != nil {
		return fmt.Errorf("create actor: %w", err)
	}
	// Before the first resume, so the actor never runs without its policy. A retry replaces an existing one, so it
	// matches the user's settings now.
	if err := putEgressPolicy(ctx, c, obj, pol); err != nil {
		return fmt.Errorf("egress policy: %w", err)
	}
	for resumed := false; ; {
		a, err := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: obj})
		if err != nil {
			return fmt.Errorf("get actor: %w", err)
		}
		switch st := a.GetStatus().GetState(); st {
		case ateapi.ActorState_ACTOR_STATE_RUNNING:
			return nil
		case ateapi.ActorState_ACTOR_STATE_SUSPENDED, ateapi.ActorState_ACTOR_STATE_UNSPECIFIED:
			if !resumed {
				if _, err := c.ResumeActor(ctx, &ateapi.ResumeActorRequest{Actor: obj}); err != nil && status.Code(err) != codes.Aborted {
					p.refused(ref, err)
					return fmt.Errorf("resume actor: %w", err)
				}
				resumed = true
			}
		case ateapi.ActorState_ACTOR_STATE_CRASHED:
			if resumed { // crashed again after our resume: don't loop
				return fmt.Errorf("actor is %s", st)
			}
			// A revert goes back to the last snapshot in object storage, and drops a newer one still uploading.
			if persona == workerTemplate && awaitsSave(a) {
				return fmt.Errorf("actor is %s: its last save is still being uploaded; wake it again once that is done", st)
			}
			if _, err := c.RevertActor(ctx, &ateapi.RevertActorRequest{Actor: obj}); err != nil {
				return fmt.Errorf("revert crashed actor: %w", err)
			}
			continue // SUSPENDED now: the next GetActor takes the resume branch
		case ateapi.ActorState_ACTOR_STATE_DELETING:
			return fmt.Errorf("actor is %s", st)
		case ateapi.ActorState_ACTOR_STATE_SUSPENDING:
			if resumed {
				break
			}
			// Still saving, or a save that failed part-way: only asking again finishes that one.
			err := finishSuspend(ctx, c, obj)
			if err == nil {
				continue // SUSPENDED now
			}
			// Answer a worker host's core now rather than hold it for the minutes a save takes; it tries again.
			// Cores and workspaces wait: a person is behind those wakes.
			if persona == workerTemplate {
				return fmt.Errorf("actor is %s: still going to sleep; wake it again once it is asleep: %w", st, err)
			}
			slog.Info("waiting for an actor's suspend", "actor", ref.atespace+"/"+ref.name, "err", err)
		}
		select {
		case <-ctx.Done():
			return fmt.Errorf("waiting for the actor to run: %w", ctx.Err())
		case <-time.After(p.pollEvery):
		}
	}
}

// workspaceUpgrader moves a workspace to its persona's current template: a user's own update from the dashboard
// (dashboard.go). nil on the gateway: no self-service updates.
type workspaceUpgrader interface {
	// Upgrade repoints the actor at template-<persona>.yaml's template. step reports progress for the updating page.
	Upgrade(ctx context.Context, ref actorRef, persona string, opts egressOptions, step func(string)) error
}

// Upgrade does for one actor what `scripts/workspace.py migrate` does for all of them: the egress policy (it may
// differ between template versions; running actors use it from their next connection), a synchronous suspend of a
// running actor (its snapshot is in S3 when it returns) or a revert of a crashed one, the template in the actor's
// atespace, then the repoint, which Substrate allows only while the actor is SUSPENDED. The actor stays suspended and
// cold-boots on next use; /home/dev (a durableDir) is kept. An actor already on the template is left alone.
func (p *ateProvisioner) Upgrade(ctx context.Context, ref actorRef, persona string, opts egressOptions, step func(string)) error {
	return p.UpgradeSized(ctx, ref, persona, opts, 0, step)
}

// UpgradeSized is Upgrade with gib GiB of memory rather than the template's (core_memory.go sized).
func (p *ateProvisioner) UpgradeSized(ctx context.Context, ref actorRef, persona string, opts egressOptions, gib int64, step func(string)) error {
	pol, err := p.egressPolicy(ref, persona, opts)
	if err != nil {
		return err
	}
	tmpl, err := loadProto[ateapi.ActorTemplate](templatePath(p.templateDir, persona))
	if err != nil {
		return err
	}
	tmpl.Metadata.Atespace = ref.atespace
	if p.image != "" && persona == defaultPersona { // as Provision
		tmpl.Containers[0].Image = p.image
	}
	sized(tmpl, gib)
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	obj := &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}
	a, err := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: obj})
	if err != nil {
		return fmt.Errorf("get actor: %w", err)
	}
	if persona == workerTemplate {
		if err := p.workerTemplateFor(tmpl, a); err != nil {
			return err
		}
	}
	target := tmpl.GetMetadata().GetName()
	if a.GetActorTemplate().GetName() == target {
		return nil
	}
	if err := putEgressPolicy(ctx, c, obj, pol); err != nil {
		return fmt.Errorf("egress policy: %w", err)
	}
	switch st := a.GetStatus().GetState(); st {
	case ateapi.ActorState_ACTOR_STATE_RUNNING:
		step("Saving a snapshot of your workspace")
		mode := ateapi.DurabilityMode_DURABILITY_MODE_SYNCHRONOUS
		if persona == workerTemplate { // too big to upload in time (saveActor)
			mode = ateapi.DurabilityMode_DURABILITY_MODE_ASYNCHRONOUS
		}
		if err := p.saveActor(ctx, c, obj, mode); err != nil {
			return fmt.Errorf("suspend actor: %w", err)
		}
	case ateapi.ActorState_ACTOR_STATE_CRASHED: // back to SUSPENDED at its last durable snapshot
		if persona == workerTemplate && awaitsSave(a) {
			return fmt.Errorf("actor is %s: its last save is still being uploaded; try again once that is done", st)
		}
		if _, err := c.RevertActor(ctx, &ateapi.RevertActorRequest{Actor: obj}); err != nil {
			return fmt.Errorf("revert crashed actor: %w", err)
		}
	case ateapi.ActorState_ACTOR_STATE_SUSPENDED:
	case ateapi.ActorState_ACTOR_STATE_SUSPENDING: // being saved, or a save that failed part-way
		step("Saving a snapshot of your workspace")
		if err := p.saveActor(ctx, c, obj, ateapi.DurabilityMode_DURABILITY_MODE_ASYNCHRONOUS); err != nil {
			return fmt.Errorf("finish the suspend: %w", err)
		}
	default: // resuming, deleting, ...: not something to repoint now
		return fmt.Errorf("actor is %s; try again in a minute", st)
	}
	step("Switching to the new image")
	if _, err := c.CreateActorTemplate(ctx, &ateapi.CreateActorTemplateRequest{ActorTemplate: tmpl}); ignoreExists(err) != nil {
		return fmt.Errorf("create actor template: %w", err)
	}
	for { // a synchronous suspend has returned, but the state may still read SUSPENDING for a moment
		if a, err = c.GetActor(ctx, &ateapi.GetActorRequest{Actor: obj}); err != nil {
			return fmt.Errorf("get actor: %w", err)
		}
		st := a.GetStatus().GetState()
		if st == ateapi.ActorState_ACTOR_STATE_SUSPENDED {
			break
		}
		if st != ateapi.ActorState_ACTOR_STATE_SUSPENDING { // something resumed it meanwhile
			return fmt.Errorf("actor is %s, not suspended; try again", st)
		}
		select {
		case <-ctx.Done():
			return fmt.Errorf("waiting for the suspend: %w", ctx.Err())
		case <-time.After(p.pollEvery):
		}
	}
	next := proto.Clone(a).(*ateapi.Actor) // metadata uid and version are the update's preconditions
	next.Status = nil
	next.ActorTemplate = &ateapi.ObjectRef{Atespace: ref.atespace, Name: target}
	if _, err := c.UpdateActor(ctx, &ateapi.UpdateActorRequest{Actor: next}); err != nil {
		return fmt.Errorf("repoint actor: %w", err)
	}
	return nil
}

// Template is the one a persona's actors belong on, with gib GiB of memory when it isn't 0: its name, and the memory
// the persona's own template has.
func (p *ateProvisioner) Template(persona string, gib int64) (name string, defaultGiB int64, err error) {
	tmpl, err := loadProto[ateapi.ActorTemplate](templatePath(p.templateDir, persona))
	if err != nil {
		return "", 0, err
	}
	defaultGiB = tmpl.GetResources().GetLimits().GetMemoryBytes() >> 30
	sized(tmpl, gib)
	return tmpl.GetMetadata().GetName(), defaultGiB, nil
}

func (p *ateProvisioner) Delete(ctx context.Context, ref actorRef) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	obj := &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}
	if _, err := c.DeleteActorEgressPolicy(ctx, &ateapi.DeleteActorEgressPolicyRequest{Actor: obj, Name: actorEgressPolicyName}); ignoreNotFound(err) != nil {
		return fmt.Errorf("delete egress policy: %w", err)
	}
	if _, err := c.DeleteActor(ctx, &ateapi.DeleteActorRequest{Actor: obj}); ignoreNotFound(err) != nil {
		return fmt.Errorf("delete actor: %w", err)
	}
	return nil
}

func ignoreNotFound(err error) error {
	if status.Code(err) == codes.NotFound {
		return nil
	}
	return err
}

// Revert discards a crashed actor's lost execution and leaves it SUSPENDED on its durable snapshot.
func (p *ateProvisioner) Revert(ctx context.Context, atespace, actor string) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	_, err = c.RevertActor(ctx, &ateapi.RevertActorRequest{Actor: &ateapi.ObjectRef{Atespace: atespace, Name: actor}})
	return err
}

func (p *ateProvisioner) Assignment(ctx context.Context, ref actorRef) (string, string) {
	c, done, err := p.client()
	if err != nil {
		return "", ""
	}
	defer done()
	a, err := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}})
	if err != nil {
		return "", ""
	}
	w := a.GetStatus().GetWorkerAssignment()
	if w == nil {
		return "", ""
	}
	return w.GetWorkerNamespace() + "/" + w.GetWorkerPod(), w.GetNodeName()
}

// Actor reads the actor from ate-api (admin.go).
func (p *ateProvisioner) Actor(ctx context.Context, ref actorRef) (*ateapi.Actor, error) {
	c, done, err := p.client()
	if err != nil {
		return nil, err
	}
	defer done()
	return c.GetActor(ctx, &ateapi.GetActorRequest{Actor: &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}})
}

// ActorState is the actor's Substrate state (idle.go).
func (p *ateProvisioner) ActorState(ctx context.Context, ref actorRef) (ateapi.ActorState, error) {
	c, done, err := p.client()
	if err != nil {
		return 0, err
	}
	defer done()
	a, err := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}})
	return a.GetStatus().GetState(), err
}

// Suspend is a synchronous suspend: it returns once the snapshot is in S3, so a lost node can't take it along. One that
// takes too long is finished as SuspendAsync does (saveActor).
func (p *ateProvisioner) Suspend(ctx context.Context, ref actorRef) error {
	return p.suspend(ctx, ref, ateapi.DurabilityMode_DURABILITY_MODE_SYNCHRONOUS)
}

// SuspendAsync returns once the snapshot is captured on the node, and it uploads in the background (keeper.go).
func (p *ateProvisioner) SuspendAsync(ctx context.Context, ref actorRef) error {
	return p.suspend(ctx, ref, ateapi.DurabilityMode_DURABILITY_MODE_ASYNCHRONOUS)
}

func (p *ateProvisioner) suspend(ctx context.Context, ref actorRef, mode ateapi.DurabilityMode) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	return p.saveActor(ctx, c, &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}, mode)
}

// saveActor suspends an actor, and carries on with a suspend that failed part-way.
//
// Substrate ends every call after 10 minutes (ateapi maxRPCDeadline, not configurable). A synchronous suspend must fit
// the checkpoint and its whole upload in that, which a 24 GiB worker host doesn't; the actor is then left SUSPENDING
// with a finished checkpoint on its node only, and nothing but another SuspendActor moves it on. That one takes no new
// checkpoint: the node hands out the one it has. Asked asynchronously, it returns once that is recorded, and atelet
// uploads it in the background, with a time limit that grows with its size, until it is in S3.
func (p *ateProvisioner) saveActor(ctx context.Context, c ateapi.ControlClient, obj *ateapi.ObjectRef, mode ateapi.DurabilityMode) error {
	for {
		_, err := c.SuspendActor(ctx, &ateapi.SuspendActorRequest{Actor: obj, Options: &ateapi.SuspendOptions{Mode: mode}})
		if code := status.Code(err); err == nil || code == codes.FailedPrecondition || code == codes.NotFound {
			return err
		}
		a, gerr := c.GetActor(ctx, &ateapi.GetActorRequest{Actor: obj})
		if gerr != nil {
			return err
		}
		switch a.GetStatus().GetState() {
		case ateapi.ActorState_ACTOR_STATE_SUSPENDED:
			return nil
		case ateapi.ActorState_ACTOR_STATE_SUSPENDING:
		default: // crashed, or never began
			return err
		}
		slog.Warn("suspend not finished; asking again", "actor", obj.GetAtespace()+"/"+obj.GetName(), "err", err)
		mode = ateapi.DurabilityMode_DURABILITY_MODE_ASYNCHRONOUS
		select {
		case <-ctx.Done():
			return err
		case <-time.After(p.pollEvery):
		}
	}
}

// finishSuspend asks once more for the suspend of a SUSPENDING actor (saveActor). ABORTED: one is still running.
func finishSuspend(ctx context.Context, c ateapi.ControlClient, obj *ateapi.ObjectRef) error {
	_, err := c.SuspendActor(ctx, &ateapi.SuspendActorRequest{Actor: obj,
		Options: &ateapi.SuspendOptions{Mode: ateapi.DurabilityMode_DURABILITY_MODE_ASYNCHRONOUS}})
	return err
}

// FinishSuspend is finishSuspend for the idle controller, which finds the actors nobody waits for.
func (p *ateProvisioner) FinishSuspend(ctx context.Context, ref actorRef) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	return finishSuspend(ctx, c, &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name})
}

// crashedSaveWait is how long a crashed worker host waits for its last save's upload before it goes back to the one
// before: atelet's first tries for 24 GiB, and the 5 minutes before it starts, fit in it.
const crashedSaveWait = 30 * time.Minute

// savePending: a's newest snapshot is on its node only, its upload not done. Reverting or losing the node loses it.
func savePending(a *ateapi.Actor) bool {
	var newest *ateapi.Snapshot
	for _, s := range a.GetStatus().GetSnapshots() {
		if s.GetLocality() != "" && (newest == nil || s.GetGeneration() > newest.GetGeneration()) {
			newest = s
		}
	}
	return newest != nil && newest.GetDurableSnapshot().GetState() == ateapi.SnapshotStorageState_SNAPSHOT_STORAGE_STATE_PENDING
}

// awaitsSave: a's newest save is still being uploaded and worth waiting for: a crashed actor's only for crashedSaveWait,
// and never that of a worker host with a disk, whose saves hold nothing.
func awaitsSave(a *ateapi.Actor) bool {
	return savePending(a) && !hasDisk(a) && (a.GetStatus().GetState() != ateapi.ActorState_ACTOR_STATE_CRASHED ||
		time.Since(crashTime(a)) < crashedSaveWait)
}

func crashTime(a *ateapi.Actor) time.Time {
	if t := a.GetStatus().GetCrash().GetCrashTime(); t != nil {
		return t.AsTime()
	}
	return time.Time{}
}

// Resume starts a suspended actor; ABORTED (someone else is resuming it) counts as done.
func (p *ateProvisioner) Resume(ctx context.Context, ref actorRef) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	_, err = c.ResumeActor(ctx, &ateapi.ResumeActorRequest{Actor: &ateapi.ObjectRef{Atespace: ref.atespace, Name: ref.name}})
	if status.Code(err) == codes.Aborted {
		return nil
	}
	p.refused(ref, err)
	return err
}

// refused passes on that a resume of ref failed for want of room.
func (p *ateProvisioner) refused(ref actorRef, err error) {
	if p.noRoom != nil && status.Code(err) == codes.ResourceExhausted {
		p.noRoom(ref)
	}
}

// Activity reads what Quark is doing from the workspace endpoint (GET /activity). Call it only for a RUNNING actor:
// through the router, a request to a suspended one resumes it. Older images answer 404, which is an error here.
func (p *ateProvisioner) Activity(ctx context.Context, ref actorRef) (quarkActivity, error) {
	var a quarkActivity
	ctx, cancel := context.WithTimeout(ctx, 20*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "http://"+upstreamHost(ref.atespace, ref.name, p.pairPort)+"/activity", nil)
	if err != nil {
		return a, err
	}
	resp, err := p.pair.Do(req)
	if err != nil {
		return a, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return a, fmt.Errorf("activity endpoint: HTTP %d", resp.StatusCode)
	}
	return a, json.NewDecoder(io.LimitReader(resp.Body, 4<<10)).Decode(&a)
}

// Eviction is when the workspace's PID1 last got SIGTERM (GET /eviction; idle.go). RUNNING actors only, like Activity.
// Images without the endpoint (0.3.0 and older) answer 404, which is no SIGTERM: their PID1 exits on one anyway.
func (p *ateProvisioner) Eviction(ctx context.Context, ref actorRef) (time.Time, error) {
	ctx, cancel := context.WithTimeout(ctx, 20*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "http://"+upstreamHost(ref.atespace, ref.name, p.pairPort)+"/eviction", nil)
	if err != nil {
		return time.Time{}, err
	}
	resp, err := p.pair.Do(req)
	if err != nil {
		return time.Time{}, err
	}
	defer resp.Body.Close()
	switch resp.StatusCode {
	case http.StatusOK:
	case http.StatusNotFound:
		return time.Time{}, nil
	default:
		return time.Time{}, fmt.Errorf("eviction endpoint: HTTP %d", resp.StatusCode)
	}
	var e struct {
		SIGTERM int64 `json:"sigterm"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<10)).Decode(&e); err != nil || e.SIGTERM <= 0 {
		return time.Time{}, err
	}
	return time.Unix(e.SIGTERM, 0), nil
}

// GitIdentity posts to the workspace-pairing endpoint (port 8081), retrying across a cold boot.
func (p *ateProvisioner) GitIdentity(ctx context.Context, ref actorRef, name, email string) error {
	body, _ := json.Marshal(map[string]string{"name": name, "email": email})
	return p.post(ctx, ref, "/git-identity", body)
}

func (p *ateProvisioner) HostLabel(ctx context.Context, ref actorRef, label, github string) error {
	body, _ := json.Marshal(map[string]string{"label": label, "github": github})
	return p.post(ctx, ref, "/host-label", body)
}

func (p *ateProvisioner) GatewayIdentity(ctx context.Context, ref actorRef, name string) error {
	body, _ := json.Marshal(map[string]string{"workspace": name})
	err := p.post(ctx, ref, "/gateway-identity", body)
	var statusErr *httpStatusError
	if errors.As(err, &statusErr) && statusErr.status == http.StatusNotFound {
		return errGatewayIdentityUnsupported
	}
	return err
}

func (p *ateProvisioner) AuthorizedKeys(ctx context.Context, ref actorRef, keys []string) error {
	if keys == nil {
		keys = []string{}
	}
	body, _ := json.Marshal(map[string][]string{"keys": keys})
	return p.post(ctx, ref, "/authorized-keys", body)
}

// post sends body to path on the workspace endpoint, expecting 204, with cold-boot retries.
func (p *ateProvisioner) post(ctx context.Context, ref actorRef, path string, body []byte) error {
	var err error
	for i := 0; i < 3; i++ {
		if err = p.postOnce(ctx, ref, path, body); err == nil {
			return nil
		}
		// Only the gateway identity push is helped by stopping on a 404
		// (an image without the endpoint): the other pairing endpoints
		// keep their cold-boot retries.
		var se *httpStatusError
		if path == "/gateway-identity" && errors.As(err, &se) && se.status == http.StatusNotFound {
			return err
		}
		if i == 2 {
			break
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(2 * time.Second):
		}
	}
	return err
}

func (p *ateProvisioner) postOnce(ctx context.Context, ref actorRef, path string, body []byte) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://"+upstreamHost(ref.atespace, ref.name, p.pairPort)+path, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := p.pair.Do(req)
	if err != nil {
		return err
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusNoContent {
		return &httpStatusError{path: path, status: resp.StatusCode}
	}
	return nil
}

// httpStatusError is a non-204 answer from a workspace endpoint. Callers that can live without the endpoint
// (the gateway identity push, on an image that predates it) match on the status.
type httpStatusError struct {
	path   string
	status int
}

func (e *httpStatusError) Error() string {
	return fmt.Sprintf("workspace endpoint %s: HTTP %d", e.path, e.status)
}

// errGatewayIdentityUnsupported is a 404 from /gateway-identity: the workspace image predates the endpoint
// and its quarkd has no gateway keys, so there is no name to push. Signing is on, but the workspace still
// works under --hosted-trust-gateway; blocking it would break the gateway-first rollout.
var errGatewayIdentityUnsupported = errors.New("workspace image has no /gateway-identity endpoint")
