// workspace-gateway sits behind oauth2-proxy and forwards each signed-in user (HTTP and WebSocket) to their own Quark
// actor through atenet-router's CONNECT-TLS listener. Self-service create + pairing (/quark8s/*) is in onboard.go,
// GitHub OAuth onboarding (/github/*) in github.go, and idle suspend in idle.go.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/kms"
	"github.com/aws/aws-sdk-go-v2/service/secretsmanager"
	"github.com/aws/aws-sdk-go-v2/service/sts"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

func env(k, def string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return def
}

// setupGitHub reads the app's OAuth client from a mounted secret or Secrets Manager at startup.
func setupGitHub(cfg aws.Config, secretID, secretFile string) (*githubConnect, error) {
	var body []byte
	if secretFile != "" {
		var err error
		body, err = os.ReadFile(secretFile)
		if err != nil {
			return nil, err
		}
	} else {
		out, err := secretsmanager.NewFromConfig(cfg).GetSecretValue(context.Background(), &secretsmanager.GetSecretValueInput{SecretId: &secretID})
		if err != nil {
			return nil, err
		}
		body = []byte(aws.ToString(out.SecretString))
	}
	var s struct {
		ClientID     string `json:"client_id"`
		ClientSecret string `json:"client_secret"`
		Slug         string `json:"slug"`
	}
	if err := json.Unmarshal(body, &s); err != nil || s.ClientID == "" || s.ClientSecret == "" {
		return nil, errors.New("secret lacks client_id/client_secret")
	}
	st := &awsTokenStore{ddb: dynamodb.NewFromConfig(cfg), kms: kms.NewFromConfig(cfg),
		table: env("USERS_TABLE", ""), keyID: env("GITHUB_TOKEN_KMS_KEY", "")}
	if st.table == "" || st.keyID == "" {
		return nil, errors.New("USERS_TABLE and GITHUB_TOKEN_KMS_KEY are required for GitHub")
	}
	pub, err := parsePublicURLs(env("PUBLIC_URL", "")) // required with GITHUB_APP_SECRET_ID
	if err != nil {
		return nil, err
	}
	return newGitHubConnect(s.ClientID, s.ClientSecret, s.Slug, pub, st), nil
}

// idleFromEnv reads IDLE_TIMEOUT (default 30m; 0 turns idle suspend off), IDLE_TIMEOUT_MAX (4h, the ceiling for
// users' choices) and IDLE_CHECK_EVERY (1m; also how often evictions are checked, so at most 5m of the 30-minute window).
func idleFromEnv() (idleConfig, error) {
	var c idleConfig
	var errs []error
	for _, v := range []struct {
		name, def string
		to        *time.Duration
	}{
		{"IDLE_TIMEOUT", "30m", &c.def},
		{"IDLE_TIMEOUT_MAX", "4h", &c.max},
		{"IDLE_CHECK_EVERY", "1m", &c.every},
		{"SSO_STALE_AFTER", "24h", &c.ssoStaleAfter},
	} {
		d, err := time.ParseDuration(env(v.name, v.def))
		if err != nil || d < 0 {
			errs = append(errs, fmt.Errorf("bad %s", v.name))
		}
		*v.to = d
	}
	if c.every < 10*time.Second || c.every > 5*time.Minute {
		errs = append(errs, errors.New("IDLE_CHECK_EVERY must be 10s to 5m"))
	}
	if c.def > 0 && c.max < c.def {
		errs = append(errs, errors.New("IDLE_TIMEOUT_MAX must be at least IDLE_TIMEOUT"))
	}
	return c, errors.Join(errs...)
}

func routerDialerFromEnv(resumeWait time.Duration) *routerDialer {
	return &routerDialer{
		addr:       env("ROUTER_ADDR", "atenet-router.ate-system.svc:8444"),
		serverName: env("ROUTER_SERVER_NAME", "atenet-router.ate-system.svc"),
		certFile:   env("ROUTER_CLIENT_CERT", "/var/run/router-client/credential-bundle.pem"),
		caFile:     env("ROUTER_CA", "/var/run/router-client/router-ca.pem"),
		resumeWait: resumeWait,
	}
}

func main() {
	slog.SetDefault(slog.New(slog.NewJSONHandler(redactedLog(os.Stdout), nil)))
	if len(os.Args) > 1 { // the same image runs the SSH gateway (ssh_gateway.go), the autoscaler and the disks
		err := fmt.Errorf("unknown command %q", os.Args[1])
		switch os.Args[1] {
		case "ssh":
			err = sshMain()
		case "autoscale": // autoscale.go
			err = autoscaleMain()
		case "disks": // disks.go
			err = disksMain()
		}
		if err != nil {
			slog.Error(os.Args[1], "err", err)
			os.Exit(2)
		}
		return
	}
	port, err1 := strconv.Atoi(env("ACTOR_PORT", "8080"))
	pairPort, err2 := strconv.Atoi(env("PAIRING_PORT", "8081"))
	limit, err3 := strconv.Atoi(env("WORKSPACE_CAP", "10"))
	if err := errors.Join(err1, err2, err3); err != nil {
		slog.Error("bad ACTOR_PORT/PAIRING_PORT/WORKSPACE_CAP", "err", err)
		os.Exit(2)
	}
	users, reqs := env("USERS_TABLE", ""), env("REQUESTS_TABLE", "")
	if users == "" || reqs == "" {
		slog.Error("USERS_TABLE and REQUESTS_TABLE are required")
		os.Exit(2)
	}
	cfg, err := config.LoadDefaultConfig(context.Background(), config.WithRegion(env("AWS_REGION", "us-east-1")))
	if err != nil {
		slog.Error("aws config", "err", err)
		os.Exit(1)
	}
	resumeWait, err := time.ParseDuration(env("RESUME_WAIT", "90s"))
	if err != nil {
		slog.Error("bad RESUME_WAIT")
		os.Exit(2)
	}
	d := routerDialerFromEnv(resumeWait)
	if _, err := d.tlsConfig(); err != nil { // fail fast on a missing projected volume
		slog.Error("router tls", "err", err)
		os.Exit(1)
	}
	reg := &ddbRegistry{ddb: dynamodb.NewFromConfig(cfg), users: users, reqs: reqs, limit: limit, now: time.Now, requestLogDays: 90}
	diskGiB, err1 := strconv.ParseInt(env("WORKER_HOST_DISK_GIB", "0"), 10, 64)
	diskParameters, err2 := parseDiskParameters(os.Getenv("WORKER_HOST_DISK_PARAMETERS"))
	if err := errors.Join(err1, err2); err != nil || diskGiB < 0 {
		slog.Error("WORKER_HOST_DISK_GIB is a number of GiB (0: none) and WORKER_HOST_DISK_PARAMETERS k=v,k=v", "err", err)
		os.Exit(2)
	}
	prov := &ateProvisioner{
		disks:       workerDisks{gib: diskGiB, parameters: diskParameters},
		addr:        env("ATE_API_ADDR", "api.ate-system.svc:443"),
		serverName:  env("ATE_API_SERVER_NAME", "api.ate-system.svc"),
		caFile:      env("ATE_API_CA", d.caFile), // same servicedns signer as the router
		tokenFile:   env("ATE_API_TOKEN", "/var/run/ate-api/token"),
		templateDir: env("WORKSPACE_TEMPLATE_DIR", "/etc/workspace-gateway"),
		egressFile:  env("WORKSPACE_EGRESS_POLICY", "/etc/workspace-gateway/egress-policy.yaml"),
		image:       os.Getenv("WORKSPACE_IMAGE"),
		pairPort:    pairPort,
		pair:        &http.Client{Transport: &http.Transport{DialContext: d.DialContext}, Timeout: 2 * time.Minute},
		pollEvery:   2 * time.Second,
	}
	d.revert = prov.Revert
	g := newGateway(env("EMAIL_HEADER", "X-Forwarded-Email"), reg, prov, port, d)
	g.waker = prov // waking.go: wake suspended workspaces with a status page instead of a held request
	g.templateDir = prov.templateDir
	g.liveTemplate = func(ctx context.Context, ref actorRef) (string, error) {
		a, err := prov.Actor(ctx, ref)
		return a.GetActorTemplate().GetName(), err
	}
	g.upgrader = prov
	if g.changes, err = loadChangelog(prov.templateDir); err != nil { // dashboard.go: versions without notes
		slog.Error("changelog", "err", err)
	}
	if g.personas, err = loadPersonas(prov.templateDir, envDefaultPersona()); err != nil {
		slog.Error("personas", "err", err)
		os.Exit(2)
	}
	if g.teams, err = parseTeams(os.Getenv("PERSONA_GROUPS"), g.personas); err != nil {
		slog.Error("personas", "err", err)
		os.Exit(2)
	}
	g.groupsHeader = env("GROUPS_HEADER", g.groupsHeader)
	if g.idToken, err = idTokenCheckFromEnv(); err != nil { // idtoken.go
		slog.Error("id token check", "err", err)
		os.Exit(2)
	}
	if keyFile, keyID := os.Getenv("GATEWAY_IDENTITY_SIGNING_KEY_FILE"), os.Getenv("GATEWAY_IDENTITY_SIGNING_KEY_ID"); keyFile != "" || keyID != "" {
		var secret []byte
		if keyFile != "" {
			secret, err = os.ReadFile(keyFile)
		} else {
			out, err2 := secretsmanager.NewFromConfig(cfg).GetSecretValue(context.Background(), &secretsmanager.GetSecretValueInput{SecretId: &keyID})
			if err2 == nil {
				secret = []byte(aws.ToString(out.SecretString))
			}
			err = err2
		}
		if err != nil {
			slog.Error("gateway identity signing key", "err", err)
			os.Exit(2)
		}
		signer, err := parseGatewayIdentitySigner(string(secret))
		if err != nil {
			slog.Error("gateway identity signing key", "err", err)
			os.Exit(2)
		}
		if !g.idToken.enforce {
			slog.Warn("gateway identity signing key is set but ID_TOKEN_ENFORCE is off: signing no identity notes")
		} else {
			g.identity = signer
		}
	}
	g.admins = parseAdminGroups(env("ADMIN_GROUPS", defaultAdminGroups))
	g.multi = parseAdminGroups(env("MULTI_WORKSPACE_GROUPS", defaultMultiWorkspaceGroups))
	if v := os.Getenv("PROMETHEUS_URL"); v != "" {
		prom, err := newPromClient(v)
		if err != nil {
			slog.Error("prometheus", "err", err)
			os.Exit(2)
		}
		g.resources = newResourceSource(prom)
	}
	if id, file := os.Getenv("GITHUB_APP_SECRET_ID"), os.Getenv("GITHUB_APP_SECRET_FILE"); id != "" || file != "" {
		gh, err := setupGitHub(cfg, id, file)
		if err != nil {
			slog.Error("github", "err", err)
			os.Exit(1)
		}
		g.github = gh
	}
	// Bob and Kiro API keys and SSH authorized_keys share the GitHub token KMS key with distinct encryption-context
	// purposes (bob-api-key, kiro-api-key: Encrypt only; ssh-authorized-keys: Encrypt+Decrypt; IAM in github.tf).
	if k := os.Getenv("GITHUB_TOKEN_KMS_KEY"); k != "" {
		ddbClient := dynamodb.NewFromConfig(cfg)
		kmsClient := kms.NewFromConfig(cfg)
		g.bob = &awsAPIKeys{kind: bobAPIKey, ddb: ddbClient, kms: kmsClient, table: users, keyID: k}
		if prov.hasKiroRules() { // absent on clusters without github-credential-provider
			g.kiro = &awsAPIKeys{kind: kiroAPIKey, ddb: ddbClient, kms: kmsClient, table: users, keyID: k}
		}
		g.sshKeys = &awsSSHKeyStore{ddb: ddbClient, kms: kmsClient, table: users, keyID: k, now: time.Now}
		g.fetchGHKeys = newGitHubKeyFetcher("https://api.github.com", nil)
		g.actorRunning = func(ctx context.Context, ref actorRef) (bool, error) {
			st, err := prov.ActorState(ctx, ref)
			return st == ateapi.ActorState_ACTOR_STATE_RUNNING, err
		}
		if g.github != nil {
			g.github.onConnect = func(user, _ string) {
				ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
				defer cancel()
				ws, err := reg.LookupUser(ctx, user)
				if err != nil || ws == nil || ws.Status != statusReady || !ws.SSHGitHubPull {
					return
				}
				cfg, err := g.sshKeys.LoadSSHKeys(ctx, ws.User)
				if err != nil {
					return
				}
				manual, err := ValidateAuthorizedKeys(strings.Join(cfg.ManualKeys, "\n"))
				if err != nil {
					return
				}
				_, _, _, _ = g.syncSSHKeysToWorkspace(ctx, ws, manual, true, true)
			}
		}
	}
	// Who may use SSH, and where (ssh_policy.go). The SSH gateway itself is another Deployment (ssh_gateway.go).
	if g.sshMode, err = parseSSHMode(os.Getenv("SSH_ACCESS")); err != nil {
		slog.Error("ssh", "err", err)
		os.Exit(2)
	}
	g.sshHost, g.sshPort, g.sshPolicy = os.Getenv("SSH_HOST"), env("SSH_PORT", "22"), reg
	// Unset until the VPC-level VPN gives the apps a private path to workspaces.
	g.appHost = os.Getenv("APP_WORKSPACE_HOST")
	// /quark8s/admin (admin.go) reads bedrock-finops-proxy's tables too; off unless both are set.
	if ledger, rt := os.Getenv("LEDGER_TABLE"), os.Getenv("REALTIME_TABLE"); ledger != "" && rt != "" {
		dl, err := strconv.ParseFloat(env("DEFAULT_DAILY_LIMIT_USD", "10"), 64)
		if err != nil {
			slog.Error("bad DEFAULT_DAILY_LIMIT_USD")
			os.Exit(2)
		}
		g.admin = &adminSource{ddb: dynamodb.NewFromConfig(cfg), users: users, reqs: reqs, ledger: ledger, realtime: rt,
			cap: limit, defaultLimit: dl, now: time.Now, templateDir: prov.templateDir, actor: prov.Actor}
	}

	idle, err := idleFromEnv()
	if err != nil {
		slog.Error("idle", "err", err)
		os.Exit(2)
	}
	ctx, stop := context.WithCancel(context.Background())
	defer stop()
	// The controller always runs: with idle suspend off it still suspends evicted workspaces (idle.go).
	rt := os.Getenv("REALTIME_TABLE")
	// Quark Clusters sleep sooner than workspaces: nobody types in them, and a wake takes seconds.
	clusterIdle, err := time.ParseDuration(env("CLUSTER_IDLE_TIMEOUT", "10m"))
	if err != nil || clusterIdle < 0 {
		slog.Error("bad CLUSTER_IDLE_TIMEOUT")
		os.Exit(2)
	}
	if idle.def > 0 {
		g.idle = &idle
	}
	host, _ := os.Hostname()
	idleStore := &ddbIdleStore{ddb: dynamodb.NewFromConfig(cfg), users: users, realtime: rt, now: time.Now,
		clusterTimeout: clusterIdle}
	ctl := &idleController{cfg: idle, actors: forgetOnSuspend{prov, g}, log: g.log, holder: host, now: time.Now,
		store: idleStore}
	if g.sshKeys != nil && g.sshMode != sshDisabled {
		ctl.onAwake = g.pushSSHKeysOnWake
	}
	// Before anything resumes an actor.
	var room *capacity
	if tok := os.Getenv("CAPACITY_API_TOKEN"); tok != "" {
		room = &capacity{token: tok, actors: prov, store: &ddbWaiting{ddb: dynamodb.NewFromConfig(cfg), table: users}, now: time.Now}
		prov.noRoom = room.refused
	}
	ctlDone := make(chan struct{})
	go func() { defer close(ctlDone); ctl.run(ctx) }()

	// Quark Clusters (clusters.go): Quark Cloud's API and people's /dp/<id>/ requests, on a listener of its own that
	// oauth2-proxy's headers never reach.
	var clusterSrv *http.Server
	keeperDone := make(chan struct{})
	close(keeperDone)
	stateDone := keeperDone
	if tok := os.Getenv("CLUSTER_API_TOKEN"); tok != "" {
		k := os.Getenv("CLUSTER_KMS_KEY")
		if k == "" {
			k = os.Getenv("GITHUB_TOKEN_KMS_KEY")
		}
		cloud, internal := os.Getenv("QUARK_CLOUD_URL"), os.Getenv("QUARK_CLOUD_INTERNAL_URL")
		if k == "" || cloud == "" || internal == "" {
			slog.Error("CLUSTER_API_TOKEN needs CLUSTER_KMS_KEY (or GITHUB_TOKEN_KMS_KEY), QUARK_CLOUD_URL and QUARK_CLOUD_INTERNAL_URL")
			os.Exit(2)
		}
		ddb, kmsc := dynamodb.NewFromConfig(cfg), kms.NewFromConfig(cfg)
		keys := &awsClusterKeys{ddb: ddb, kms: kmsc, table: users, keyID: k}
		cl := newClusters(g, g.proxy.Transport, tok, cloud, internal, keys, prov)
		g.deleting = cl.marked
		cl.agents = &awsOrgAgents{ddb: ddb, kms: kmsc, table: users, keyID: k}
		cl.people = &awsPersonAgents{ddb: ddb, kms: kmsc, table: users, keyID: k}
		cl.secrets = &awsProjectSecrets{ddb: ddb, kms: kmsc, table: users, keyID: k}
		cl.ghTokens = &awsTokenStore{ddb: ddb, kms: kmsc, table: users, keyID: k}
		cl.roles = stsRoles{sts: sts.NewFromConfig(cfg)}
		own, err := ownAccountFromGuard(os.Getenv("AWS_AGENT_GUARD_POLICY_ARN"))
		if err != nil {
			slog.Error("agent guard", "err", err)
			os.Exit(2)
		}
		cl.own = own
		cl.active = idleStore
		cl.githubEgress = os.Getenv("CLUSTER_GITHUB_EGRESS") == "1"
		hosts, err1 := strconv.Atoi(env("CLUSTER_WORKER_HOSTS", "1"))
		idle, err2 := strconv.Atoi(env("CLUSTER_WORKER_IDLE_MINUTES", "0"))
		if err := errors.Join(err1, err2); err != nil || hosts < 0 || hosts > 8 || idle < 0 {
			slog.Error("CLUSTER_WORKER_HOSTS is 0 to 8 and CLUSTER_WORKER_IDLE_MINUTES a number of minutes", "err", err)
			os.Exit(2)
		}
		cl.workers = &clusterWorkers{actors: prov, links: map[actorRef]*workerLink{}, hosts: hosts, idleMinutes: idle, disks: prov.disks.gib > 0,
			bridge: func(ctx context.Context, ref actorRef, port int) (io.ReadWriteCloser, error) {
				return dialBridgePort(ctx, d, ref, pairPort, port)
			}}
		cl.nodes = newNodeHolds(&ddbNodeHolds{ddb: ddb, table: users}, prov)
		if g.resources != nil {
			cl.nodes.ready = g.resources.nodeReady
		}
		go cl.nodes.run(ctx)
		g.retryWake = idleStore.RetryWake
		cl.capacity = room
		var snaps snapshotConfig
		snaps.every, err1 = time.ParseDuration(env("CLUSTER_SNAPSHOT_EVERY", "4h"))
		snaps.force, err2 = time.ParseDuration(env("CLUSTER_SNAPSHOT_FORCE_AFTER", "4h"))
		if err := errors.Join(err1, err2); err != nil || snaps.every < 0 || snaps.force < 0 {
			slog.Error("CLUSTER_SNAPSHOT_EVERY and CLUSTER_SNAPSHOT_FORCE_AFTER are durations", "err", err)
			os.Exit(2)
		}
		if cl.maxGiB, err = strconv.ParseInt(env("CLUSTER_CORE_MEMORY_MAX_GIB", "64"), 10, 64); err != nil || cl.maxGiB < 0 {
			slog.Error("CLUSTER_CORE_MEMORY_MAX_GIB is a number of GiB", "err", err)
			os.Exit(2)
		}
		cl.memory = &ddbCoreMemory{ddb: ddb, table: users}
		cl.pauses = &ddbPauses{ddb: ddb, table: users}
		keep := &keeper{store: &ddbKeeperStore{ddbIdleStore{ddb: ddb, users: users, leaseKey: keeperLeaseKey, now: time.Now}},
			actors: keptActors{prov, g}, busy: cl.isUpgrading, log: g.log, holder: host, now: time.Now, pause: 5 * time.Second, settle: pauseSettle,
			snapshots: snaps, spawn: func(f func()) { go f() },
			settings: func(ctx context.Context, dp string) error { return cl.pushSettings(ctx, dp, "") }}
		if bucket := os.Getenv("STATE_BUCKET"); bucket != "" {
			sc := newStateCopies(newS3StateStore(cfg, bucket), prov,
				&ddbIdleStore{ddb: ddb, users: users, leaseKey: stateLeaseKey, now: time.Now})
			sc.busy, sc.log, sc.holder = cl.isUpgrading, g.log, host
			sc.restored = func(ctx context.Context, dp string) error {
				return handSettings(ctx, dp, keep.settings, keep.pause)
			}
			cl.state = sc
			stateDone = make(chan struct{})
			go func() { defer close(stateDone); sc.run(ctx) }()
		}
		keeperDone = make(chan struct{})
		go func() { defer close(keeperDone); keep.run(ctx) }()
		// The deletion sweep: finishes deletions DELETE left half done, under
		// its own lease, whether or not state copies run. It runs on every
		// replica; the lease picks one.
		sweepStore := &ddbIdleStore{ddb: ddb, users: users, leaseKey: sweepLeaseKey, now: time.Now}
		sw := newClusterSweep(cl, sweepStore, host)
		if oc, ok := cl.secrets.(orphanCounter); ok {
			sw.orphans = oc
		}
		go sw.run(ctx) // releases its lease on shutdown, as the controllers do
		clusterSrv = &http.Server{Addr: env("CLUSTER_LISTEN_ADDR", ":8090"), Handler: cl, ReadHeaderTimeout: 10 * time.Second, IdleTimeout: 2 * time.Minute}
		go func() {
			if err := clusterSrv.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
				slog.Error("cluster serve", "err", err)
				os.Exit(1)
			}
		}()
		slog.Info("clusters", "addr", clusterSrv.Addr, "cloud", cloud)
	}

	// No WriteTimeout/ReadTimeout: WebSockets and streamed turns are long-lived.
	srv := &http.Server{Addr: env("LISTEN_ADDR", ":8080"), Handler: g, ReadHeaderTimeout: 10 * time.Second, IdleTimeout: 2 * time.Minute}
	drained := make(chan struct{})
	go func() {
		defer close(drained)
		ch := make(chan os.Signal, 1)
		signal.Notify(ch, syscall.SIGTERM, syscall.SIGINT)
		<-ch
		stop() // the idle controller and the keeper: they release their leases, so the other replica takes over at its next tick
		grace := time.After(5 * time.Second)
		for _, done := range []chan struct{}{ctlDone, keeperDone, stateDone} {
			select {
			case <-done:
			case <-grace:
				grace = time.After(0)
			}
		}
		// Shutdown does not wait for upgraded (WebSocket) connections; clients reconnect to the other replica.
		ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
		defer cancel()
		if clusterSrv != nil {
			_ = clusterSrv.Shutdown(ctx)
		}
		_ = srv.Shutdown(ctx)
	}()
	slog.Info("listening", "addr", srv.Addr, "router", d.addr, "workspace_cap", limit, "email_header", g.emailHeader,
		"github", g.github != nil, "bob_keys", g.bob != nil, "kiro_keys", g.kiro != nil, "app_host", g.appHost, "ssh_access", g.sshMode,
		"id_token_enforce", g.idToken.enforce, "idle_timeout", idle.def, "idle_timeout_max", idle.max, "sso_stale_after", idle.ssoStaleAfter)
	if err := srv.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
		slog.Error("serve", "err", err)
		os.Exit(1)
	}
	<-drained
}
