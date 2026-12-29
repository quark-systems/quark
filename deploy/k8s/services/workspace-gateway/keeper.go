package main

// The keeper brings crashed Quark Clusters back, and keeps their snapshots recent (below). Substrate marks a core CRASHED when its sandbox runs out of memory or
// its node goes away, and leaves it so. Nobody has to be there: agents work while their person is away. One gateway
// replica at a time (a lease of its own, so a slow idle suspend never holds it up) looks at every Cluster's core each
// keeperEvery, and puts a CRASHED one back on its last snapshot, resumes it and hands it its settings.
//
// A core that crashes again soon after is given longer and longer (restartDelays), then one try an hour: what fills its
// memory is likely in its snapshot too. Only a person skips the wait, by opening Quark (waking.go, clusters.go); their
// open tabs' polls don't. Worker hosts are the core's to repair (quarkd worker_hosts.rs Doctor).
//
// CLUSTER#<dp> attributes: keep_restarts (restarts in a row, none of which stayed up for steadyAfter) and
// keep_restarted_at (the last one, unix seconds). META#keeper-leader is the lease.

import (
	"context"
	"errors"
	"log/slog"
	"strconv"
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
	keeperLeaseKey = "META#keeper-leader"
	keeperEvery    = 30 * time.Second
	// keeperLease outlasts one restart (restartTimeout). Past it a second replica may look too; Restarting's condition
	// keeps the two from restarting the same core.
	keeperLease    = 5 * time.Minute
	restartTimeout = 4 * time.Minute
	keeperWorkers  = 16
	// steadyAfter: a core that ran this long since its last restart is no longer crash-looping.
	steadyAfter = time.Hour
)

// restartDelays: how long after the last restart the next one waits, by how many there were in a row. The last one
// repeats.
var restartDelays = []time.Duration{0, time.Minute, 5 * time.Minute, 15 * time.Minute, time.Hour}

// restartDue decides on a core that crashed at crashed, after restarts in a row of which the last was at last: whether
// to restart it now, and which restart in a row that makes it.
func restartDue(restarts int64, last, crashed, now time.Time) (due bool, nth int64) {
	if last.IsZero() || crashed.Sub(last) >= steadyAfter {
		restarts = 0
	}
	delay := restartDelays[min(max(restarts, 0), int64(len(restartDelays)-1))]
	return restarts == 0 || now.Sub(last) >= delay, restarts + 1
}

type keeperActors interface {
	Actor(ctx context.Context, ref actorRef) (*ateapi.Actor, error)
	Revert(ctx context.Context, atespace, actor string) error
	Resume(ctx context.Context, ref actorRef) error
	Activity(ctx context.Context, ref actorRef) (quarkActivity, error)
	// SuspendAsync returns once the snapshot is on the node; its upload goes on in the background.
	SuspendAsync(ctx context.Context, ref actorRef) error
}

// keptActors: like forgetOnSuspend (waking.go), a request after a pause began checks the state again.
type keptActors struct {
	*ateProvisioner
	g *gateway
}

func (k keptActors) SuspendAsync(ctx context.Context, ref actorRef) error {
	err := k.ateProvisioner.SuspendAsync(ctx, ref)
	k.g.forgetRunning(ref)
	return err
}

type keeperStore interface {
	Lease(ctx context.Context, holder string, until time.Time) (bool, error)
	Release(ctx context.Context, holder string) error
	Workspaces(ctx context.Context) ([]idleWorkspace, error)
	// Restarting records restart nth of w before it is tried, and that the core should be running: should this gateway
	// die half way, the idle controller resumes it. False when another replica just did.
	Restarting(ctx context.Context, w idleWorkspace, nth int64, at time.Time) (bool, error)
	// WakeSoon has the idle controller resume the core, which it retries for as long as the pool is full.
	WakeSoon(ctx context.Context, pk string, at time.Time) error
	// Pausing records a pause for a snapshot before it starts; false when another replica just did.
	Pausing(ctx context.Context, w idleWorkspace, at time.Time) (bool, error)
	// Saved records the snapshot it made, of a core running template.
	Saved(ctx context.Context, pk, template string, at time.Time) error
	Paused(ctx context.Context, pk string) error
}

type keeper struct {
	store  keeperStore
	actors keeperActors
	// settings hands a core that just started its settings (clusters.pushSettings): it waits for them after a cold boot.
	settings func(ctx context.Context, dp string) error
	// busy: an upgrade of the Cluster is running here; it brings a crashed core back itself.
	busy   func(dp string) bool
	log    func(requestLog)
	holder string
	now    func() time.Time
	pause  time.Duration // between tries to hand over the settings
	settle time.Duration // pauseSettle; tests: 0

	snapshots snapshotConfig
	spawn     func(func()) // runs a pause; main: on a goroutine of its own
	mu        sync.Mutex
	pausing   map[string]bool // Clusters being paused here
}

func (k *keeper) run(ctx context.Context) {
	t := time.NewTicker(keeperEvery)
	defer t.Stop()
	for {
		k.tick(ctx)
		select {
		case <-ctx.Done():
			rctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			defer cancel()
			if err := k.store.Release(rctx, k.holder); err != nil {
				slog.Warn("keeper lease release", "err", err)
			}
			return
		case <-t.C:
		}
	}
}

func (k *keeper) tick(ctx context.Context) {
	ok, err := k.store.Lease(ctx, k.holder, k.now().Add(keeperLease))
	if err != nil {
		slog.Error("keeper lease", "err", err)
		return
	}
	if !ok {
		return
	}
	all, err := k.store.Workspaces(ctx)
	if err != nil {
		slog.Error("keeper clusters", "err", err)
		return
	}
	sem := make(chan struct{}, keeperWorkers)
	var wg sync.WaitGroup
	for _, w := range all {
		if !w.Cluster || k.busy(w.User) || !w.Deleting.IsZero() {
			continue // a marked Cluster is being deleted: never restart it
		}
		wg.Add(1)
		sem <- struct{}{}
		go func() {
			defer func() { <-sem; wg.Done() }()
			k.check(ctx, w)
		}()
	}
	wg.Wait()
}

func (k *keeper) check(ctx context.Context, w idleWorkspace) {
	a, err := k.actors.Actor(ctx, w.Ref)
	if err != nil {
		if status.Code(err) != codes.NotFound { // not made yet, or being deleted
			slog.Warn("keeper actor", "dp", w.User, "err", err)
		}
		return
	}
	switch a.GetStatus().GetState() {
	case ateapi.ActorState_ACTOR_STATE_CRASHED:
		k.restart(ctx, w, a.GetStatus().GetCrash())
	case ateapi.ActorState_ACTOR_STATE_RUNNING:
		k.snapshot(ctx, w, a.GetActorTemplate().GetName())
	}
}

func (k *keeper) restart(ctx context.Context, w idleWorkspace, crash *ateapi.ActorCrash) {
	now := k.now()
	crashed := now
	if t := crash.GetCrashTime(); t != nil {
		crashed = t.AsTime()
	}
	due, nth := restartDue(w.Restarts, w.RestartedAt, crashed, now)
	if !due {
		return
	}
	// Recorded first: a restart nobody counted could go round for ever.
	if ok, err := k.store.Restarting(ctx, w, nth, now); err != nil || !ok {
		if err != nil {
			slog.Error("keeper record restart", "dp", w.User, "err", err)
		}
		return
	}
	ctx, cancel := context.WithTimeout(ctx, restartTimeout)
	defer cancel()
	e := requestLog{User: w.User, Action: "crash-restart", Result: "ok", Ref: w.Ref,
		Detail: "restart " + strconv.FormatInt(nth, 10) + " in a row; crashed " + now.Sub(crashed).Round(time.Second).String() +
			" ago: " + crash.GetMessage()}
	defer func() {
		slog.Warn("crash restart", "dp", w.User, "result", e.Result, "detail", e.Detail)
		k.log(e)
	}()
	if err := k.actors.Revert(ctx, w.Ref.atespace, w.Ref.name); err != nil {
		e.Result, e.Detail = "failed", e.Detail+": revert: "+err.Error()
		return
	}
	if err := k.actors.Resume(ctx, w.Ref); err != nil {
		e.Result, e.Detail = "retrying", e.Detail+": resume: "+err.Error()
		if err := k.store.WakeSoon(ctx, w.Key, now); err != nil {
			slog.Error("keeper wake soon", "dp", w.User, "err", err)
		}
		return
	}
	if err := handSettings(ctx, w.User, k.settings, k.pause); err != nil { // whoever connects next has it asked again
		e.Detail += "; its settings: " + err.Error()
	}
}

// handSettings gives a core that just started its settings: its pairing endpoint takes a moment to answer.
func handSettings(ctx context.Context, dp string, push func(ctx context.Context, dp string) error, pause time.Duration) error {
	for try := 1; ; try++ {
		err := push(ctx, dp)
		if err == nil || try == 5 {
			return err
		}
		select {
		case <-ctx.Done():
			return err
		case <-time.After(pause):
		}
	}
}

// ddbKeeperStore is the idle controller's store with a lease of the keeper's own.
type ddbKeeperStore struct{ ddbIdleStore }

func (d *ddbKeeperStore) Restarting(ctx context.Context, w idleWorkspace, nth int64, at time.Time) (bool, error) {
	return d.claim(ctx, w.Key, "keep_restarted_at", w.RestartedAt, at, "keep_restarts = :n, idle_wake_at = :at, keep_resuming = :at",
		map[string]types.AttributeValue{":n": n(nth)})
}

// claim sets the time attribute attr to at, with whatever else set names, unless it changed since it was read as last:
// then another replica was first, and it is false. The idle clock starts over with the actor.
func (d *ddbKeeperStore) claim(ctx context.Context, pk, attr string, last, at time.Time, set string, vals map[string]types.AttributeValue) (bool, error) {
	cond := "attribute_exists(pk) AND attribute_not_exists(" + attr + ")"
	if !last.IsZero() {
		cond = attr + " = :last"
		vals[":last"] = n(last.Unix())
	}
	vals[":at"] = n(at.Unix())
	expr := "SET " + attr + " = :at, " + set + " REMOVE idle_awake_since"
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.users, Key: key(pk),
		UpdateExpression: &expr, ConditionExpression: &cond, ExpressionAttributeValues: vals})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return false, nil
	}
	return err == nil, err
}

func (d *ddbKeeperStore) WakeSoon(ctx context.Context, pk string, at time.Time) error {
	return d.update(ctx, pk, "SET idle_wake_at = :t, keep_resuming = :t", map[string]types.AttributeValue{":t": n(at.Unix())})
}

// --- Snapshots of a running core ---
//
// A crash costs everything since the last snapshot, and Substrate makes one only by suspending. An idle core is
// suspended anyway (idle.go); one whose agents work all day never is, and an upgrade leaves it on the snapshot from
// before. So the keeper pauses a running core now and then: an asynchronous suspend returns once the snapshot is on the
// node, and the resume right after keeps those files, so its upload goes on while the agents carry on from memory. The
// last snapshot stays until the new one is uploaded. What a pause costs is the core's open connections.
//
// Nobody's request may fail for it. Pausing tells every replica first: they hold new requests from then on
// (clusters.go hold) and send them on once the core is back. The pause starts when the core has answered every request
// that changes something and came before; if one takes longer than pauseDrain, it is put off (snapshotRetry).
//
// It waits for a quiet moment. A core that has none for CLUSTER_SNAPSHOT_FORCE_AFTER past its due time is paused at work;
// 0 never interrupts one.
//
// CLUSTER#<dp>: keep_snapshot_at and keep_snapshot_template (the last one saved, and the template it ran then),
// keep_snapshot_tried, and keep_pause_until (its open tabs are told it is waking until then, not that it is asleep).
// idle_wake_at and keep_resuming are set for the length of the pause: should this gateway die or the pool be full, the
// idle controller resumes the core, however long that takes.

const (
	snapshotQuiet  = time.Minute      // nobody and nothing did anything in it for this long
	snapshotSettle = 5 * time.Minute  // not right after a start
	snapshotGap    = time.Hour        // never more often than this on the same template
	snapshotRetry  = 10 * time.Minute // after one that was not saved
	pauseTimeout   = 4 * time.Minute
	pauseSeen      = time.Second     // how long a replica goes by what it last read of a Cluster's pause
	pauseSettle    = 2 * pauseSeen   // after this every replica holds, and what it let through has reached the core
	pauseDrain     = 5 * pauseSettle // how long the requests before the pause may take
)

var errWritesOpen = errors.New("put off: a request is still being answered")

type snapshotConfig struct {
	every time.Duration // CLUSTER_SNAPSHOT_EVERY; 0: none
	force time.Duration // CLUSTER_SNAPSHOT_FORCE_AFTER; 0: only in quiet moments
}

// snapshotDue: whether a core running template needs a snapshot at now, and whether it may be paused at work for it.
func (c snapshotConfig) snapshotDue(w idleWorkspace, template string, now time.Time) (due, force bool) {
	if c.every <= 0 || w.AwakeSince.IsZero() || now.Sub(w.AwakeSince) < snapshotSettle || now.Sub(w.SnapshotTried) < snapshotRetry {
		return false, false
	}
	if template != w.SnapshotTemplate { // upgraded since, or never saved
		return true, c.force > 0 && now.Sub(w.AwakeSince) >= c.force
	}
	if now.Sub(w.SnapshotAt) < snapshotGap {
		return false, false
	}
	age := now.Sub(later(later(w.SnapshotAt, w.Suspended), w.Evicted))
	return age >= c.every, c.force > 0 && age >= c.every+c.force
}

// snapshot pauses the core when it is due and may be.
func (k *keeper) snapshot(ctx context.Context, w idleWorkspace, template string) {
	now := k.now()
	due, force := k.snapshots.snapshotDue(w, template, now)
	if !due {
		return
	}
	if !force {
		a, err := k.actors.Activity(ctx, w.Ref)
		if err != nil {
			slog.Warn("keeper probe; no snapshot", "dp", w.User, "err", err)
			return
		}
		if a.Busy || now.Sub(later(time.Unix(a.LastActivity, 0), w.Seen)) < snapshotQuiet {
			return
		}
	}
	if !k.begin(w.User) {
		return
	}
	k.spawn(func() { // apart from the tick: a slow pause must not hold up a restart
		defer k.end(w.User)
		k.pauseFor(context.WithoutCancel(ctx), w, template, force, now)
	})
}

func (k *keeper) pauseFor(ctx context.Context, w idleWorkspace, template string, forced bool, now time.Time) {
	if ok, err := k.store.Pausing(ctx, w, now); err != nil || !ok {
		if err != nil {
			slog.Error("keeper record snapshot", "dp", w.User, "err", err)
		}
		return
	}
	ctx, cancel := context.WithTimeout(ctx, pauseTimeout)
	defer cancel()
	e := requestLog{User: w.User, Action: "snapshot", Result: "ok", Ref: w.Ref, Detail: "in a quiet moment"}
	if forced {
		e.Detail = "at work: no quiet moment"
	}
	if err := k.drain(ctx, w.Ref, forced); err != nil {
		if err := k.store.Paused(context.WithoutCancel(ctx), w.Key); err != nil {
			slog.Error("keeper end of pause", "dp", w.User, "err", err)
		}
		e.Result, e.Detail = "postponed", err.Error()
		slog.Info("cluster snapshot", "dp", w.User, "result", e.Result, "detail", e.Detail)
		k.log(e)
		return
	}
	start := k.now()
	err := k.actors.SuspendAsync(ctx, w.Ref)
	if err == nil {
		if err := k.store.Saved(ctx, w.Key, template, now); err != nil { // it is only taken again sooner
			slog.Error("keeper record snapshot", "dp", w.User, "err", err)
		}
		err = k.actors.Resume(ctx, w.Ref)
	}
	if err != nil {
		e.Result, e.Detail = "failed", e.Detail+": "+err.Error()
		// Pausing asked for this too, but the idle controller may have seen the core still running and dropped it. The
		// pause's own time may be up.
		wctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if err := k.store.WakeSoon(wctx, w.Key, now); err != nil {
			slog.Error("keeper wake soon", "dp", w.User, "err", err)
		}
	} else if err := k.store.Paused(ctx, w.Key); err != nil {
		slog.Error("keeper end of pause", "dp", w.User, "err", err)
	}
	e.Detail += "; paused " + k.now().Sub(start).Round(time.Millisecond).String()
	slog.Info("cluster snapshot", "dp", w.User, "result", e.Result, "detail", e.Detail)
	k.log(e)
}

// drain waits until the core has answered every change people asked of it before the replicas began to hold requests. A
// core that can't say is only paused when forced: its own trouble must not keep it from ever being saved.
func (k *keeper) drain(ctx context.Context, ref actorRef, forced bool) error {
	for tries := pauseDrain / pauseSettle; ; tries-- {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(k.settle):
		}
		a, err := k.actors.Activity(ctx, ref)
		switch {
		case err != nil && !forced:
			return err
		case err != nil || a.OpenWrites == nil || *a.OpenWrites == 0:
			return nil
		case tries <= 1:
			return errWritesOpen
		}
	}
}

// begin claims the Cluster for a pause here; false while one runs.
func (k *keeper) begin(dp string) bool {
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.pausing[dp] {
		return false
	}
	if k.pausing == nil {
		k.pausing = map[string]bool{}
	}
	k.pausing[dp] = true
	return true
}

func (k *keeper) end(dp string) {
	k.mu.Lock()
	defer k.mu.Unlock()
	delete(k.pausing, dp)
}

func (d *ddbKeeperStore) Pausing(ctx context.Context, w idleWorkspace, at time.Time) (bool, error) {
	return d.claim(ctx, w.Key, "keep_snapshot_tried", w.SnapshotTried, at,
		"keep_pause_until = :until, idle_wake_at = :at, keep_resuming = :at",
		map[string]types.AttributeValue{":until": n(at.Add(pauseTimeout).Unix())})
}

func (d *ddbKeeperStore) Saved(ctx context.Context, pk, template string, at time.Time) error {
	return d.update(ctx, pk, "SET keep_snapshot_at = :at, keep_snapshot_template = :t",
		map[string]types.AttributeValue{":at": n(at.Unix()), ":t": s(template)})
}

func (d *ddbKeeperStore) Paused(ctx context.Context, pk string) error {
	return d.update(ctx, pk, "REMOVE keep_pause_until, idle_wake_at, keep_resuming", nil)
}

// clusterPauses says whether a Cluster is being paused for a snapshot, or about to be (clusters.go hold).
type clusterPauses interface {
	Pausing(ctx context.Context, dp string) bool
}

// ddbPauses reads keep_pause_until, at most once per Cluster and pauseSeen. While it can't, the last answer counts.
type ddbPauses struct {
	ddb   clusterDDB
	table string
	mu    sync.Mutex
	known map[string]knownPause
}

type knownPause struct{ until, read time.Time }

func (d *ddbPauses) Pausing(ctx context.Context, dp string) bool {
	now := time.Now() // before the read: the answer is at least this fresh
	d.mu.Lock()
	k := d.known[dp]
	d.mu.Unlock()
	if now.Sub(k.read) < pauseSeen {
		return now.Before(k.until)
	}
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, Key: key("CLUSTER#" + dp),
		ConsistentRead: aws.Bool(true)})
	if err != nil {
		if ctx.Err() == nil {
			slog.Warn("cluster pause", "dp", dp, "err", err)
		}
		return now.Before(k.until)
	}
	k = knownPause{until: unix(out.Item, "keep_pause_until"), read: now}
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.known == nil {
		d.known = map[string]knownPause{}
	}
	d.known[dp] = k
	return now.Before(k.until)
}
