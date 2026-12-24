package main

// The keeper brings crashed Quark Clusters back. Substrate marks a core CRASHED when its sandbox runs out of memory or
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
}

type keeperStore interface {
	Lease(ctx context.Context, holder string, until time.Time) (bool, error)
	Release(ctx context.Context, holder string) error
	Workspaces(ctx context.Context) ([]idleWorkspace, error)
	// Restarting records restart nth of w before it is tried; false when another replica just did.
	Restarting(ctx context.Context, w idleWorkspace, nth int64, at time.Time) (bool, error)
	// WakeSoon has the idle controller resume the core, which it retries while the pool is full.
	WakeSoon(ctx context.Context, pk string, at time.Time) error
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
		if !w.Cluster || k.busy(w.User) {
			continue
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
	if a.GetStatus().GetState() == ateapi.ActorState_ACTOR_STATE_CRASHED {
		k.restart(ctx, w, a.GetStatus().GetCrash())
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
	for try := 1; ; try++ { // its pairing endpoint takes a moment to answer
		err := k.settings(ctx, w.User)
		if err == nil {
			return
		}
		if try == 5 { // whoever connects next has it asked again (clusters.repush)
			e.Detail += "; its settings: " + err.Error()
			return
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(k.pause):
		}
	}
}

// ddbKeeperStore is the idle controller's store with a lease of the keeper's own.
type ddbKeeperStore struct{ ddbIdleStore }

func (d *ddbKeeperStore) Restarting(ctx context.Context, w idleWorkspace, nth int64, at time.Time) (bool, error) {
	cond := "attribute_exists(pk) AND attribute_not_exists(keep_restarted_at)"
	vals := map[string]types.AttributeValue{":n": n(nth), ":at": n(at.Unix())}
	if !w.RestartedAt.IsZero() {
		cond = "keep_restarted_at = :last"
		vals[":last"] = n(w.RestartedAt.Unix())
	}
	expr := "SET keep_restarts = :n, keep_restarted_at = :at REMOVE idle_awake_since" // the idle clock starts over
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.users, Key: key(w.Key),
		UpdateExpression: &expr, ConditionExpression: &cond, ExpressionAttributeValues: vals})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return false, nil
	}
	return err == nil, err
}

func (d *ddbKeeperStore) WakeSoon(ctx context.Context, pk string, at time.Time) error {
	return d.update(ctx, pk, "SET idle_wake_at = :t", map[string]types.AttributeValue{":t": n(at.Unix())})
}
