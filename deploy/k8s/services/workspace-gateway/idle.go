package main

// Idle suspend: Substrate never suspends an actor by itself, so one gateway
// replica at a time (a lease row in the users table) checks every ready workspace each IDLE_CHECK_EVERY and
// sync-suspends a RUNNING actor whose agents have been quiet for its idle timeout. Open browser tabs don't count:
// Quark reconnects and the router resumes the actor, which restarts the clock.
//
// Quiet means all of:
//   - no Bedrock request in flight (bedrock-finops-proxy's actor:activity key; an in_flight older than staleInFlight is
//     a crashed proxy pod), and the last one ended at least the timeout ago;
//   - no Quark run in progress, except one waiting on the user (approval or question: the snapshot keeps the prompt), and
//     the latest Quark event, SSH input or editor edit is at least the timeout old (GET /activity on workspace-pairing);
//   - the actor has been running for at least the timeout since this controller first saw it RUNNING
//     (idle_awake_since): Substrate has no resume time, and a resumed actor would otherwise look idle at once.
//
// A probe that fails (older images have no /activity) never suspends. Before suspending it saves the next enabled
// Quark scheduled task (idle_wake_at) and resumes the actor wakeEarly before it, so schedules keep firing.
//
// Eviction (Substrate docs/reference/api-guide.md "Eviction"): when a worker goes away (WorkerPool roll or scale-down,
// node drain), each actor on it gets SIGTERM and has 30 minutes to be suspended, or it is killed and loses everything
// since its last snapshot. The workspace's PID1 traps it without exiting and GET /eviction reports when. The same
// controller polls that for every RUNNING ready workspace each tick, even with idle suspend off, and sync-suspends one
// that got a SIGTERM after its last eviction suspend: right away, or once its Bedrock stream ends, for at most
// evictBedrockWait. A workspace that was working (a Quark run or a Bedrock request in progress) is resumed on another
// worker at once, through the scheduled-wake path, which retries while the pool is full; one that wasn't stays
// suspended until the user comes back or its next scheduled task.
//
// USER#<id> attributes: idle_timeout_min (the user's choice; none: IDLE_TIMEOUT), idle_awake_since, idle_suspended (last
// idle suspend), idle_wake_at, evict_suspended (when the last eviction suspend finished; a SIGTERM before it is handled)
// (unix seconds). META#idle-leader {holder, expires} is the lease.

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

const (
	idleLeaseKey  = "META#idle-leader"
	staleInFlight = time.Hour       // same rule as the admin dashboard (admin.go readRealtime)
	stuckRun      = 6 * time.Hour   // a run "in progress" with no Quark event for this long is stuck, not busy
	scheduledSoon = 5 * time.Minute // don't suspend when a scheduled task is due this soon
	wakeEarly     = 2 * time.Minute // resume this long before a scheduled task
	wakeGiveUp    = time.Hour       // stop retrying a wake (pool full) this long after the task was due
	// A sync suspend uploads the snapshot to S3. Substrate gives up after 10 minutes; the rest is for finishing one it
	// gave up on (provision.go saveActor).
	suspendTimeout = 12 * time.Minute
	finishTimeout  = time.Minute
	idleWorkers    = 4 // workspaces checked at once
	// After a SIGTERM, wait at most this long for a Bedrock stream to end before suspending (a suspend cuts it). Leaves
	// the 30-minute eviction window room for a slow sync suspend (suspendTimeout) and a missed tick.
	evictBedrockWait = 10 * time.Minute
)

// idleChoices are what /quark8s/settings offers, up to IDLE_TIMEOUT_MAX.
var idleChoices = []time.Duration{15 * time.Minute, 30 * time.Minute, time.Hour, 2 * time.Hour, 4 * time.Hour}

type idleConfig struct {
	def           time.Duration // IDLE_TIMEOUT; 0 turns short-term idle suspend off
	max           time.Duration // IDLE_TIMEOUT_MAX, the ceiling for users' choices
	every         time.Duration // IDLE_CHECK_EVERY
	ssoStaleAfter time.Duration // SSO_STALE_AFTER (24h): hard-sleep workspaces without a corporate SSO visit; 0 disables
}

// --- SSO freshness policy (AGENTS.md: Security policies in code: optimize for readability) ---

// isSSOStale reports whether a workspace has exceeded the corporate SSO freshness window.
// Only authenticated corporate SSO visits via oauth2-proxy refresh sso_seen; Bedrock (platform IAM),
// Quark apps and SSH traffic never refresh it.
func isSSOStale(ssoSeen, now time.Time, staleAfter time.Duration) bool {
	if staleAfter <= 0 || ssoSeen.IsZero() {
		return false
	}
	return now.Sub(ssoSeen) > staleAfter
}

// shouldRecordSSOSeen limits DynamoDB writes to roughly one per user per hour.
func shouldRecordSSOSeen(lastSeen, now time.Time) bool {
	return lastSeen.IsZero() || now.Sub(lastSeen) >= time.Hour
}

// timeout is the workspace's idle timeout: the user's choice (0: none) capped at max, else the default.
func (c idleConfig) timeout(user time.Duration) time.Duration {
	if c.def <= 0 {
		return 0
	}
	t := c.def
	if user > 0 {
		t = user
	}
	if c.max > 0 && t > c.max {
		t = c.max
	}
	return t
}

// choices are the timeouts a user may pick.
func (c idleConfig) choices() []time.Duration {
	var out []time.Duration
	for _, d := range idleChoices {
		if c.max <= 0 || d <= c.max {
			out = append(out, d)
		}
	}
	return out
}

func (c idleConfig) allowed(d time.Duration) bool {
	for _, x := range c.choices() {
		if x == d {
			return true
		}
	}
	return false
}

// fmtIdle is "15 min", "1 h", "90 min".
func fmtIdle(d time.Duration) string {
	if d%time.Hour == 0 {
		return strconv.Itoa(int(d/time.Hour)) + " h"
	}
	return strconv.Itoa(int(d/time.Minute)) + " min"
}

// quarkActivity is GET /activity on the workspace endpoint (images/base/rootfs/usr/local/bin/workspace-pairing).
type quarkActivity struct {
	Busy          bool  `json:"busy"`          // a run is in progress and not waiting on the user
	Waiting       bool  `json:"waiting"`       // a run waits on the user (approval, question)
	LastActivity  int64 `json:"lastActivity"`  // newest Quark event, SSH input or editor edit, unix seconds
	NextScheduled int64 `json:"nextScheduled"` // earliest enabled scheduled task, unix seconds; 0: none
	// OpenWrites: people's requests that change something and are not answered yet; nil: a quarkd that doesn't count them.
	OpenWrites *int64 `json:"openWrites"`
}

type bedrockActivity struct {
	InFlight int64
	Last     time.Time
}

type idleWorkspace struct {
	Key         string // the item the idle_* attributes live on: USER#<id>, or WS#<id>#<name> (extra.go)
	User, Email string
	Ref         actorRef
	Status      string
	Timeout     time.Duration // the user's choice (USER#, shared by their extra workspaces); 0: default
	AwakeSince  time.Time
	WakeAt      time.Time
	Evicted     time.Time // when the last eviction suspend finished
	SSOSeen     time.Time // last corporate SSO visit through oauth2-proxy (USER#, shared by their extra workspaces)
	// Cluster: a Quark Cluster's core (CLUSTER#<dp>, clusters.go; User is the data plane id). Quark Cloud signs its
	// people in, so the SSO freshness gate and the SSH key push don't apply.
	Cluster bool
	// Seen: when someone last used the Cluster's app (idle_seen, clusters.go activePath). Activity, like a Quark event.
	Seen time.Time
	// Restarts and RestartedAt: a Cluster's restarts after a crash (keeper.go).
	Restarts    int64
	RestartedAt time.Time
	// SnapshotAt and SnapshotTemplate: its last snapshot while running (keeper.go); Suspended: its last idle suspend.
	SnapshotAt       time.Time
	SnapshotTemplate string
	// Deleting: when the Cluster was marked deleting_at; zero when not marked.
	// A finished tombstone (deleted_at) is not in Workspaces() at all.
	Deleting time.Time
	// SnapshotTried: when the keeper last began one, whether or not it was saved.
	SnapshotTried time.Time
	// KeepResuming: WakeAt is no scheduled task but the keeper's: its core should be running, so waking it is never
	// given up (keeper.go).
	KeepResuming bool
	Suspended    time.Time
}

type idleActors interface {
	ActorState(ctx context.Context, ref actorRef) (ateapi.ActorState, error)
	Suspend(ctx context.Context, ref actorRef) error
	// FinishSuspend asks again for a suspend that failed part-way; ABORTED while one is still running.
	FinishSuspend(ctx context.Context, ref actorRef) error
	Resume(ctx context.Context, ref actorRef) error
	Activity(ctx context.Context, ref actorRef) (quarkActivity, error)
	// Eviction is when the workspace's PID1 last got SIGTERM (zero: never, or an image without GET /eviction).
	Eviction(ctx context.Context, ref actorRef) (time.Time, error)
}

type idleStore interface {
	// Lease takes or renews the controller lease for holder; false while another replica holds it.
	Lease(ctx context.Context, holder string, until time.Time) (bool, error)
	// Release gives the lease up if holder has it (shutdown).
	Release(ctx context.Context, holder string) error
	Workspaces(ctx context.Context) ([]idleWorkspace, error)
	Bedrock(ctx context.Context, refs []actorRef) (map[actorRef]bedrockActivity, error)
	// MarkAwake starts the idle clock (and drops any pending wake: Quark fires its own schedules while running).
	MarkAwake(ctx context.Context, user string, since time.Time) error
	// MarkAsleep clears the clock of an actor someone else suspended, so its next resume starts it again.
	MarkAsleep(ctx context.Context, user string) error
	// MarkSuspended records an idle suspend and the wake time (zero: none), and clears the clock.
	MarkSuspended(ctx context.Context, user string, at, wake time.Time) error
	ClearWake(ctx context.Context, user string) error
	// MarkEvicted records an eviction suspend that finished at `at`, and the wake time (zero: none); clears the clock.
	MarkEvicted(ctx context.Context, user string, at, wake time.Time) error
	// SeedSSOSeen initializes sso_seen on first sight during rollout so existing users aren't suspended at once.
	SeedSSOSeen(ctx context.Context, user string, at time.Time) error
}

type idleController struct {
	cfg    idleConfig
	store  idleStore
	actors idleActors
	log    func(requestLog)
	holder string
	now    func() time.Time
	// onAwake (may be nil) runs when a workspace is first seen running after a resume.
	onAwake func(ctx context.Context, user string)
}

// run checks every cfg.every until ctx ends, then releases the lease; ticks never overlap.
func (c *idleController) run(ctx context.Context) {
	t := time.NewTicker(c.cfg.every)
	defer t.Stop()
	for {
		c.tick(ctx)
		select {
		case <-ctx.Done():
			rctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			defer cancel()
			if err := c.store.Release(rctx, c.holder); err != nil {
				slog.Warn("idle lease release", "err", err)
			}
			return
		case <-t.C:
		}
	}
}

func (c *idleController) tick(ctx context.Context) {
	now := c.now()
	// Longer than the slowest tick (a sync suspend), so a second replica never runs one alongside.
	ok, err := c.store.Lease(ctx, c.holder, now.Add(suspendTimeout+2*c.cfg.every))
	if err != nil {
		slog.Error("idle lease", "err", err)
		return
	}
	if !ok {
		return
	}
	all, err := c.store.Workspaces(ctx)
	if err != nil {
		slog.Error("idle workspaces", "err", err)
		return
	}
	var ws []idleWorkspace
	var refs []actorRef
	for _, w := range all {
		if w.Status == statusReady { // creating, failed, updating (scripts/workspace.py owns those): hands off
			ws = append(ws, w)
			refs = append(refs, w.Ref)
		}
	}
	bed, err := c.store.Bedrock(ctx, refs)
	if err != nil { // never suspend without the Bedrock signal
		slog.Error("idle bedrock activity", "err", err)
		return
	}
	sem := make(chan struct{}, idleWorkers)
	var wg sync.WaitGroup
	for _, w := range ws {
		wg.Add(1)
		sem <- struct{}{}
		go func() {
			defer func() { <-sem; wg.Done() }()
			c.check(ctx, w, bed[w.Ref], now)
		}()
	}
	wg.Wait()
}

func (c *idleController) check(ctx context.Context, w idleWorkspace, b bedrockActivity, now time.Time) {
	// Rollout safety: a workspace with no sso_seen yet gets now on first sight so enabling SSO_STALE_AFTER
	// never suspends every active user immediately.
	if !w.Cluster && c.cfg.ssoStaleAfter > 0 && w.SSOSeen.IsZero() {
		if err := c.store.SeedSSOSeen(ctx, "USER#"+w.User, now); err != nil {
			slog.Warn("idle seed sso_seen", "user", w.User, "err", err)
		}
		w.SSOSeen = now
	}
	ssoStale := !w.Cluster && isSSOStale(w.SSOSeen, now, c.cfg.ssoStaleAfter)

	st, err := c.actors.ActorState(ctx, w.Ref)
	if err != nil {
		slog.Warn("idle actor state", "user", w.User, "err", err)
		return
	}
	if !w.Deleting.IsZero() {
		c.checkDeleting(ctx, w, st, now)
		return
	}
	switch st {
	case ateapi.ActorState_ACTOR_STATE_RUNNING:
		if c.evicting(ctx, w, b, now, ssoStale) {
			return
		}
		// Independent 24 h corporate SSO security gate: force-suspend even if Quark is busy or idle suspend is off.
		if ssoStale {
			c.suspendSSOStale(ctx, w, b, now)
			return
		}
		// Idle suspend off: the controller runs for evictions and SSO staleness only, and the keeper's clock (keeper.go).
		if c.cfg.def <= 0 && !w.Cluster {
			return
		}
		if w.AwakeSince.IsZero() { // first look since it (re)started
			if err := c.store.MarkAwake(ctx, w.Key, now); err != nil {
				slog.Warn("idle mark awake", "user", w.User, "err", err)
			}
			if c.onAwake != nil && !w.Cluster {
				c.onAwake(ctx, w.User)
			}
			return
		}
		c.checkRunning(ctx, w, b, now)
	case ateapi.ActorState_ACTOR_STATE_SUSPENDING:
		// Being saved, or left like this by a suspend that failed part-way, which nothing else would move on.
		fctx, cancel := context.WithTimeout(ctx, finishTimeout)
		defer cancel()
		if err := c.actors.FinishSuspend(fctx, w.Ref); err != nil && status.Code(err) != codes.Aborted {
			slog.Warn("idle finish suspend", "user", w.User, "err", err)
		}
	case ateapi.ActorState_ACTOR_STATE_SUSPENDED:
		if !w.AwakeSince.IsZero() {
			if err := c.store.MarkAsleep(ctx, w.Key); err != nil {
				slog.Warn("idle mark asleep", "user", w.User, "err", err)
			}
		}
		// No scheduled wakes while SSO is stale: only a fresh corporate SSO visit brings the workspace back.
		if !ssoStale && !w.WakeAt.IsZero() && !now.Before(w.WakeAt.Add(-wakeEarly)) {
			c.wake(ctx, w, now)
		}
	}
}

// deletingGrace: a mark this fresh may belong to a DELETE at work, so a
// running core is left alone for a little while.
const deletingGrace = 10 * time.Minute

// checkDeleting puts a marked Cluster to sleep, never wakes it. A finished
// tombstone never reaches here (Workspaces leaves it out). RUNNING suspends
// busy or not, with no writes to its entry: MarkAwake and MarkSuspended are
// refused for marked Clusters, so the normal path never suspends them.
func (c *idleController) checkDeleting(ctx context.Context, w idleWorkspace, st ateapi.ActorState, now time.Time) {
	if now.Sub(w.Deleting) < deletingGrace {
		return
	}
	switch st {
	case ateapi.ActorState_ACTOR_STATE_RUNNING:
		sctx, cancel := context.WithTimeout(ctx, suspendTimeout)
		defer cancel()
		if err := c.actors.Suspend(sctx, w.Ref); err != nil {
			slog.Error("deleting suspend", "user", w.User, "err", err)
		}
	case ateapi.ActorState_ACTOR_STATE_SUSPENDING:
		fctx, cancel := context.WithTimeout(ctx, finishTimeout)
		defer cancel()
		if err := c.actors.FinishSuspend(fctx, w.Ref); err != nil && status.Code(err) != codes.Aborted {
			slog.Warn("deleting finish suspend", "user", w.User, "err", err)
		}
	}
	// SUSPENDED (or anything else): nothing, never a wake, whatever
	// idle_wake_at or keep_resuming say.
}

func later(a, b time.Time) time.Time {
	if b.After(a) {
		return b
	}
	return a
}

func (c *idleController) checkRunning(ctx context.Context, w idleWorkspace, b bedrockActivity, now time.Time) {
	timeout := c.cfg.timeout(w.Timeout)
	if timeout <= 0 {
		return
	}
	if b.InFlight > 0 && now.Sub(b.Last) < staleInFlight {
		return // mid-turn: a suspend would cut the Bedrock stream
	}
	quiet := later(later(w.AwakeSince, b.Last), w.Seen)
	if now.Sub(quiet) < timeout {
		return // decided without probing the workspace
	}
	a, err := c.actors.Activity(ctx, w.Ref)
	if err != nil {
		slog.Warn("idle probe; not suspending", "user", w.User, "err", err)
		return
	}
	quiet = later(quiet, time.Unix(a.LastActivity, 0))
	if a.Busy && now.Sub(quiet) < stuckRun {
		return // a run is working (a long build writes no events, so busy wins over the timeout)
	}
	if now.Sub(quiet) < timeout {
		return
	}
	var next time.Time
	if a.NextScheduled > 0 {
		if next = time.Unix(a.NextScheduled, 0); next.After(now) && next.Sub(now) < scheduledSoon {
			return // it would wake right away
		}
		if !next.After(now) { // overdue: Quark is about to run it or never will; don't wake for it
			next = time.Time{}
		}
	}
	c.suspend(ctx, w, now, quiet, a, next)
}

func (c *idleController) suspend(ctx context.Context, w idleWorkspace, now, quiet time.Time, a quarkActivity, next time.Time) {
	e := requestLog{User: w.User, Email: w.Email, Action: "idle-suspend", Result: "ok", Ref: w.Ref}
	e.Detail = "quiet " + now.Sub(quiet).Round(time.Minute).String()
	if a.Waiting {
		e.Detail += ", waiting for input"
	}
	if !next.IsZero() {
		e.Detail += ", wakes " + next.UTC().Format(time.RFC3339) + " for a scheduled task"
	}
	sctx, cancel := context.WithTimeout(ctx, suspendTimeout)
	defer cancel()
	start := c.now()
	if err := c.actors.Suspend(sctx, w.Ref); err != nil {
		slog.Error("idle suspend", "user", w.User, "err", err)
		e.Result, e.Detail = "failed", err.Error()
		c.log(e)
		if c.saving(ctx, w) {
			if err := c.store.MarkSuspended(ctx, w.Key, now, next); err != nil {
				slog.Error("idle mark suspended", "user", w.User, "err", err)
			}
		}
		return
	}
	if err := c.store.MarkSuspended(ctx, w.Key, now, next); err != nil {
		slog.Error("idle mark suspended", "user", w.User, "err", err)
	}
	slog.Info("idle suspend", "user", w.User, "detail", e.Detail, "took", c.now().Sub(start).Round(time.Millisecond))
	c.log(e)
}

// saving: whether a suspend that failed left the actor SUSPENDING. Later ticks finish that one (check), without what
// this one knew, so it is recorded now: when to wake it, and that an eviction was handled.
func (c *idleController) saving(ctx context.Context, w idleWorkspace) bool {
	st, err := c.actors.ActorState(ctx, w.Ref)
	return err == nil && st == ateapi.ActorState_ACTOR_STATE_SUSPENDING
}

// suspendSSOStale enforces the 24 h corporate SSO hard sleep: suspends even if Quark is busy, waiting at most
// evictBedrockWait after the staleness deadline for an in-flight Bedrock stream to end, and saves no idle_wake_at.
func (c *idleController) suspendSSOStale(ctx context.Context, w idleWorkspace, b bedrockActivity, now time.Time) {
	streaming := b.InFlight > 0 && now.Sub(b.Last) < staleInFlight
	staleSince := w.SSOSeen.Add(c.cfg.ssoStaleAfter)
	if streaming && now.Sub(staleSince) < evictBedrockWait {
		slog.Info("sso-stale suspend: waiting for Bedrock stream", "user", w.User, "sso_seen", w.SSOSeen)
		return
	}
	e := requestLog{
		User: w.User, Email: w.Email, Action: "sso-stale-suspend", Result: "ok", Ref: w.Ref,
		Detail: "sso_seen " + now.Sub(w.SSOSeen).Round(time.Minute).String() + " ago",
	}
	sctx, cancel := context.WithTimeout(ctx, suspendTimeout)
	defer cancel()
	start := c.now()
	if err := c.actors.Suspend(sctx, w.Ref); err != nil {
		slog.Error("sso-stale suspend", "user", w.User, "err", err)
		e.Result, e.Detail = "failed", err.Error()
		c.log(e)
		return
	}
	if err := c.store.MarkSuspended(ctx, w.Key, now, time.Time{}); err != nil {
		slog.Error("sso-stale mark suspended", "user", w.User, "err", err)
	}
	slog.Info("sso-stale suspend", "user", w.User, "detail", e.Detail, "took", c.now().Sub(start).Round(time.Millisecond))
	c.log(e)
}

// evicting handles a SIGTERM to the workspace (see the top of the file); true while one is pending, so the idle checks
// leave the workspace alone.
func (c *idleController) evicting(ctx context.Context, w idleWorkspace, b bedrockActivity, now time.Time, ssoStale bool) bool {
	sig, err := c.actors.Eviction(ctx, w.Ref)
	if err != nil {
		slog.Warn("eviction probe", "user", w.User, "err", err)
		return false
	}
	if sig.IsZero() || !sig.After(w.Evicted) {
		return false // none, or the one already handled (a memory snapshot keeps the workspace's record of it)
	}
	if sig.After(now) {
		sig = now
	}
	streaming := b.InFlight > 0 && now.Sub(b.Last) < staleInFlight
	if streaming && now.Sub(sig) < evictBedrockWait {
		slog.Info("eviction: waiting for the Bedrock stream", "user", w.User, "sigterm", sig)
		return true
	}
	// A failed probe (Quark schema change) only costs the immediate resume.
	a, aerr := c.actors.Activity(ctx, w.Ref)
	busy := !ssoStale && (streaming || (aerr == nil && a.Busy && now.Sub(time.Unix(a.LastActivity, 0)) < stuckRun))
	e := requestLog{User: w.User, Email: w.Email, Action: "evict-suspend", Result: "ok", Ref: w.Ref,
		Detail: "SIGTERM " + now.Sub(sig).Round(time.Second).String() + " ago"}
	var wake time.Time
	switch {
	case ssoStale:
		e.Detail += ", SSO stale: staying asleep"
	case busy:
		e.Detail += ", was working: resuming"
	case aerr == nil && a.NextScheduled > now.Unix():
		wake = time.Unix(a.NextScheduled, 0)
		e.Detail += ", wakes " + wake.UTC().Format(time.RFC3339) + " for a scheduled task"
	}
	sctx, cancel := context.WithTimeout(ctx, suspendTimeout)
	defer cancel()
	start := c.now()
	if err := c.actors.Suspend(sctx, w.Ref); err != nil { // the next tick tries again, until the worker kills it
		slog.Error("eviction suspend", "user", w.User, "err", err)
		e.Result, e.Detail = "failed", err.Error()
		c.log(e)
		if c.saving(ctx, w) {
			at := c.now()
			if busy {
				wake = at
			}
			if err := c.store.MarkEvicted(ctx, w.Key, at, wake); err != nil {
				slog.Error("eviction mark suspended", "user", w.User, "err", err)
			}
		}
		return true
	}
	done := c.now()
	if busy {
		wake = done // resumes through wake(), on a worker that is not going away; retried while the pool is full
		if err := c.actors.Resume(ctx, w.Ref); err == nil {
			wake = time.Time{}
		} else {
			slog.Warn("eviction resume; retrying", "user", w.User, "err", err)
			e.Detail += " (pool full? retrying)"
		}
	}
	if err := c.store.MarkEvicted(ctx, w.Key, done, wake); err != nil {
		slog.Error("eviction mark suspended", "user", w.User, "err", err)
	}
	slog.Info("eviction suspend", "user", w.User, "detail", e.Detail, "took", done.Sub(start).Round(time.Millisecond))
	c.log(e)
	return true
}

func (c *idleController) wake(ctx context.Context, w idleWorkspace, now time.Time) {
	e := requestLog{User: w.User, Email: w.Email, Action: "scheduled-wake", Result: "ok", Ref: w.Ref,
		Detail: "due " + w.WakeAt.UTC().Format(time.RFC3339)}
	err := c.actors.Resume(ctx, w.Ref)
	switch {
	case err == nil:
	case w.KeepResuming || now.Sub(w.WakeAt) < wakeGiveUp: // e.g. RESOURCE_EXHAUSTED while the pool is full: next tick tries again
		slog.Warn("scheduled wake; retrying", "user", w.User, "err", err)
		return
	default:
		e.Result, e.Detail = "failed", e.Detail+": "+err.Error()
	}
	if err := c.store.ClearWake(ctx, w.Key); err != nil {
		slog.Error("idle clear wake", "user", w.User, "err", err)
	}
	slog.Info("scheduled wake", "user", w.User, "result", e.Result, "detail", e.Detail)
	c.log(e)
}

// --- DynamoDB ---

type idleDDB interface {
	GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error)
	Scan(context.Context, *dynamodb.ScanInput, ...func(*dynamodb.Options)) (*dynamodb.ScanOutput, error)
	BatchGetItem(context.Context, *dynamodb.BatchGetItemInput, ...func(*dynamodb.Options)) (*dynamodb.BatchGetItemOutput, error)
	PutItem(context.Context, *dynamodb.PutItemInput, ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error)
	UpdateItem(context.Context, *dynamodb.UpdateItemInput, ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
}

type ddbIdleStore struct {
	// clusterTimeout is every Quark Cluster's idle timeout (CLUSTER_IDLE_TIMEOUT); 0: IDLE_TIMEOUT.
	clusterTimeout  time.Duration
	leaseKey        string // "": idleLeaseKey
	ddb             idleDDB
	users, realtime string
	now             func() time.Time

	mu          sync.Mutex
	markedStart map[string]types.AttributeValue // last good page of the previous MarkedClusters round; nil: start at the beginning
}

func (d *ddbIdleStore) lease() string {
	if d.leaseKey != "" {
		return d.leaseKey
	}
	return idleLeaseKey
}

func (d *ddbIdleStore) Lease(ctx context.Context, holder string, until time.Time) (bool, error) {
	_, err := d.ddb.PutItem(ctx, &dynamodb.PutItemInput{TableName: &d.users,
		Item:                      map[string]types.AttributeValue{"pk": s(d.lease()), "holder": s(holder), "expires": n(until.Unix())},
		ConditionExpression:       aws.String("attribute_not_exists(pk) OR #e < :now OR #h = :me"),
		ExpressionAttributeNames:  map[string]string{"#e": "expires", "#h": "holder"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":now": n(d.now().Unix()), ":me": s(holder)}})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return false, nil
	}
	return err == nil, err
}

// Entry reads a Cluster's own entry: exists, and marked (deleting_at set).
func (d *ddbIdleStore) Entry(ctx context.Context, dp string) (bool, bool, error) {
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.users, Key: key("CLUSTER#" + dp),
		ProjectionExpression: aws.String("pk, deleting_at"), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return false, false, err
	}
	_, exists := out.Item["pk"]
	_, marked := out.Item["deleting_at"]
	return exists, marked, nil
}

// MarkedClusters lists the Clusters marked deleting_at, with their times:
// the sweep that repeats a deletion's steps reads them.
//
// One round reads at most maxPages pages. The key of the last page read is
// kept in memory, so the next round goes on from there, and at the end of
// the table it starts at the beginning again; every marked Cluster gets
// its turn however many pages the table has. The second result reports
// that the round stopped at the page limit with more pages to come. A
// Scan that fails in the middle returns what was found so far with the
// error, and the next round goes on from the last good page; a failure on
// the first page, when a kept key was used, drops that key, so the next
// round starts at the beginning instead of failing on it again.
func (d *ddbIdleStore) MarkedClusters(ctx context.Context) ([]sweepCandidate, bool, error) {
	d.mu.Lock()
	start := d.markedStart
	d.mu.Unlock()
	in := &dynamodb.ScanInput{TableName: &d.users, ProjectionExpression: aws.String("pk, deleting_at, deleted_at, swept_at"),
		FilterExpression: aws.String("begins_with(pk, :p) AND attribute_exists(deleting_at) AND attribute_not_exists(swept_at)"),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":p": &types.AttributeValueMemberS{Value: "CLUSTER#"},
		}}
	if len(start) > 0 {
		in.ExclusiveStartKey = start
	}
	var out []sweepCandidate
	pages := 0
	for range maxPages {
		page, err := d.ddb.Scan(ctx, in)
		if err != nil {
			if pages == 0 && len(start) > 0 {
				d.mu.Lock()
				d.markedStart = nil
				d.mu.Unlock()
			}
			return out, false, err
		}
		pages++
		for _, it := range page.Items {
			if dp, ok := strings.CutPrefix(str(it, "pk"), "CLUSTER#"); ok && dataPlaneID.MatchString(dp) {
				out = append(out, sweepCandidate{dp: dp, entry: sweepEntry{exists: true, marked: true,
					deletingAt: unix(it, "deleting_at"), deletedAt: unix(it, "deleted_at"), sweptAt: unix(it, "swept_at")}})
			}
		}
		if len(page.LastEvaluatedKey) == 0 {
			d.mu.Lock()
			d.markedStart = nil
			d.mu.Unlock()
			return out, false, nil
		}
		d.mu.Lock()
		d.markedStart = page.LastEvaluatedKey
		d.mu.Unlock()
		in.ExclusiveStartKey = page.LastEvaluatedKey
	}
	return out, true, nil
}

// SweepEntry reads a Cluster's entry consistently for the sweep: whether it
// exists and is marked, and its deleting, deleted and swept times.
func (d *ddbIdleStore) SweepEntry(ctx context.Context, dp string) (sweepEntry, error) {
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.users, Key: key("CLUSTER#" + dp),
		ProjectionExpression: aws.String("pk, deleting_at, deleted_at, swept_at"), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return sweepEntry{}, err
	}
	_, exists := out.Item["pk"]
	_, marked := out.Item["deleting_at"]
	return sweepEntry{exists: exists, marked: marked, deletingAt: unix(out.Item, "deleting_at"),
		deletedAt: unix(out.Item, "deleted_at"), sweptAt: unix(out.Item, "swept_at")}, nil
}

// MarkSwept records that the sweep's late pass over a finished tombstone ran.
// It never replaces an earlier time, and only a tombstone can be marked.
func (d *ddbIdleStore) MarkSwept(ctx context.Context, dp string, at time.Time) error {
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.users, Key: key("CLUSTER#" + dp),
		UpdateExpression:          aws.String("SET swept_at = if_not_exists(swept_at, :t)"),
		ConditionExpression:       aws.String("attribute_exists(pk) AND attribute_exists(deleted_at)"),
		ExpressionAttributeValues: map[string]types.AttributeValue{":t": n(at.Unix())}})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return nil // already swept, or not a tombstone yet: nothing to record
	}
	return err
}

func (d *ddbIdleStore) Release(ctx context.Context, holder string) error {
	// Expire rather than delete: the gateway's IAM has UpdateItem on users, not DeleteItem (github.tf).
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.users, Key: key(d.lease()),
		UpdateExpression:          aws.String("SET #e = :zero"),
		ConditionExpression:       aws.String("#h = :me"),
		ExpressionAttributeNames:  map[string]string{"#e": "expires", "#h": "holder"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":zero": n(0), ":me": s(holder)}})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return nil // someone else's, or none
	}
	return err
}

func (d *ddbIdleStore) Workspaces(ctx context.Context) ([]idleWorkspace, error) {
	pe, names := proj("pk", "email", "user", "ws_atespace", "ws_actor", "ws_status", "idle_timeout_min", "idle_awake_since",
		"idle_wake_at", "evict_suspended", "sso_seen", "idle_seen", "keep_restarts", "keep_restarted_at",
		"keep_snapshot_at", "keep_snapshot_template", "keep_snapshot_tried", "keep_resuming", "idle_suspended", "deleting_at", "deleted_at")
	in := &dynamodb.ScanInput{TableName: &d.users, ProjectionExpression: pe, ExpressionAttributeNames: names}
	var out, extras []idleWorkspace
	owners := map[string]idleWorkspace{} // USER#<id> by id, for its extra workspaces' timeout and SSO freshness
	for range maxPages {
		page, err := d.ddb.Scan(ctx, in)
		if err != nil {
			return nil, err
		}
		for _, it := range page.Items {
			pk := str(it, "pk")
			if dp, ok := strings.CutPrefix(pk, "CLUSTER#"); ok {
				if _, done := it["deleted_at"]; done {
					continue // a finished tombstone: not looked at
				}
				if dataPlaneID.MatchString(dp) {
					out = append(out, idleWorkspace{Key: pk, User: dp, Ref: clusterRef(dp), Status: statusReady,
						Timeout: d.clusterTimeout, AwakeSince: unix(it, "idle_awake_since"), WakeAt: unix(it, "idle_wake_at"),
						Evicted: unix(it, "evict_suspended"), Cluster: true, Seen: unix(it, "idle_seen"),
						Deleting: unix(it, "deleting_at"),
						Restarts: num(it, "keep_restarts"), RestartedAt: unix(it, "keep_restarted_at"),
						SnapshotAt: unix(it, "keep_snapshot_at"), SnapshotTemplate: str(it, "keep_snapshot_template"),
						SnapshotTried: unix(it, "keep_snapshot_tried"), KeepResuming: !unix(it, "keep_resuming").IsZero(),
						Suspended: unix(it, "idle_suspended")})
				}
				continue
			}
			ref := actorRef{str(it, "ws_atespace"), str(it, "ws_actor")}
			extra := strings.HasPrefix(pk, "WS#")
			if !(strings.HasPrefix(pk, "USER#") || extra) || str(it, "email") == "" || !dnsLabel.MatchString(ref.atespace) || !dnsLabel.MatchString(ref.name) {
				continue
			}
			w := idleWorkspace{Key: pk, User: strings.TrimPrefix(pk, "USER#"), Email: str(it, "email"), Ref: ref,
				Status: str(it, "ws_status"), Timeout: time.Duration(num(it, "idle_timeout_min")) * time.Minute,
				AwakeSince: unix(it, "idle_awake_since"), WakeAt: unix(it, "idle_wake_at"), Evicted: unix(it, "evict_suspended"),
				SSOSeen: unix(it, "sso_seen")}
			if extra {
				w.User = str(it, "user")
				extras = append(extras, w)
				continue
			}
			owners[w.User] = w
			out = append(out, w)
		}
		if len(page.LastEvaluatedKey) == 0 {
			for _, w := range extras {
				o, ok := owners[w.User]
				if !ok || o.Ref.atespace != w.Ref.atespace { // no owner: not ours to manage
					continue
				}
				w.Timeout, w.SSOSeen = o.Timeout, o.SSOSeen
				out = append(out, w)
			}
			return out, nil
		}
		in.ExclusiveStartKey = page.LastEvaluatedKey
	}
	return nil, fmt.Errorf("more than %d pages", maxPages)
}

// Bedrock reads bedrock-finops-proxy's activity keys (its store.go); a missing key is no activity. No realtime table
// (idle suspend off and no REALTIME_TABLE): none.
func (d *ddbIdleStore) Bedrock(ctx context.Context, refs []actorRef) (map[actorRef]bedrockActivity, error) {
	if d.realtime == "" {
		return map[actorRef]bedrockActivity{}, nil
	}
	keys := map[string]actorRef{}
	var pending []map[string]types.AttributeValue
	for _, r := range refs {
		k := "actor:activity:" + r.atespace + "/" + r.name
		keys[k] = r
		pending = append(pending, key(k))
	}
	out := map[actorRef]bedrockActivity{}
	pe, names := proj("pk", "in_flight", "last_ts")
	for tries := 0; len(pending) > 0; tries++ {
		if tries == 5 {
			return nil, fmt.Errorf("%d keys still unprocessed", len(pending))
		}
		batch := pending[:min(len(pending), 100)]
		res, err := d.ddb.BatchGetItem(ctx, &dynamodb.BatchGetItemInput{RequestItems: map[string]types.KeysAndAttributes{
			d.realtime: {Keys: batch, ProjectionExpression: pe, ExpressionAttributeNames: names}}})
		if err != nil {
			return nil, err
		}
		pending = append(pending[len(batch):], res.UnprocessedKeys[d.realtime].Keys...)
		for _, it := range res.Responses[d.realtime] {
			if r, ok := keys[str(it, "pk")]; ok {
				out[r] = bedrockActivity{InFlight: num(it, "in_flight"), Last: unix(it, "last_ts")}
			}
		}
	}
	return out, nil
}

// update applies expr to the workspace item pk: USER#<id>, WS#<id>#<name> for an extra workspace, or CLUSTER#<dp>
// for a Quark Cluster's core. The condition keeps it from bringing back an item that was deleted meanwhile.
func (d *ddbIdleStore) update(ctx context.Context, pk, expr string, vals map[string]types.AttributeValue) error {
	cond := "attribute_exists(email)"
	if strings.HasPrefix(pk, "CLUSTER#") { // no email: the Cluster's sealed key is what it always has
		cond = "attribute_exists(pk) AND attribute_not_exists(deleting_at)"
	}
	in := &dynamodb.UpdateItemInput{TableName: &d.users, Key: key(pk), UpdateExpression: &expr,
		ConditionExpression: aws.String(cond)}
	if len(vals) > 0 {
		in.ExpressionAttributeValues = vals
	}
	_, err := d.ddb.UpdateItem(ctx, in)
	return err
}

func (d *ddbIdleStore) MarkAwake(ctx context.Context, pk string, since time.Time) error {
	return d.update(ctx, pk, "SET idle_awake_since = :t REMOVE idle_wake_at, keep_resuming", map[string]types.AttributeValue{":t": n(since.Unix())})
}

// Seen records that someone is using Cluster dp's app (clusters.go activePath).
func (d *ddbIdleStore) Seen(ctx context.Context, dp string, at time.Time) error {
	return d.update(ctx, "CLUSTER#"+dp, "SET idle_seen = :t", map[string]types.AttributeValue{":t": n(at.Unix())})
}

// RetryWake has a Cluster's core that is asleep woken by the controller's next passes (gateway.keepWaking).
func (d *ddbIdleStore) RetryWake(ctx context.Context, dp string, at time.Time) error {
	return d.update(ctx, "CLUSTER#"+dp, "SET idle_wake_at = :t", map[string]types.AttributeValue{":t": n(at.Unix())})
}

func (d *ddbIdleStore) MarkAsleep(ctx context.Context, pk string) error {
	return d.update(ctx, pk, "REMOVE idle_awake_since", nil)
}

func (d *ddbIdleStore) MarkSuspended(ctx context.Context, pk string, at, wake time.Time) error {
	vals := map[string]types.AttributeValue{":at": n(at.Unix())}
	if wake.IsZero() {
		return d.update(ctx, pk, "SET idle_suspended = :at REMOVE idle_awake_since, idle_wake_at", vals)
	}
	vals[":w"] = n(wake.Unix())
	return d.update(ctx, pk, "SET idle_suspended = :at, idle_wake_at = :w REMOVE idle_awake_since", vals)
}

func (d *ddbIdleStore) ClearWake(ctx context.Context, pk string) error {
	return d.update(ctx, pk, "REMOVE idle_wake_at, keep_resuming", nil)
}

func (d *ddbIdleStore) MarkEvicted(ctx context.Context, pk string, at, wake time.Time) error {
	vals := map[string]types.AttributeValue{":at": n(at.Unix())}
	if wake.IsZero() {
		return d.update(ctx, pk, "SET evict_suspended = :at REMOVE idle_awake_since, idle_wake_at", vals)
	}
	vals[":w"] = n(wake.Unix())
	return d.update(ctx, pk, "SET evict_suspended = :at, idle_wake_at = :w REMOVE idle_awake_since", vals)
}

func (d *ddbIdleStore) SeedSSOSeen(ctx context.Context, pk string, at time.Time) error {
	return d.update(ctx, pk, "SET sso_seen = if_not_exists(sso_seen, :t)", map[string]types.AttributeValue{":t": n(at.Unix())})
}
