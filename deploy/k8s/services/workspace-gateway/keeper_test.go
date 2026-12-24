package main

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"
)

func TestRestartDue(t *testing.T) {
	never := time.Time{}
	for _, c := range []struct {
		name          string
		restarts      int64
		last, crashed time.Time
		due           bool
		nth           int64
	}{
		{"first crash: at once", 0, never, ago(time.Second), true, 1},
		{"again at once: a minute's wait", 1, ago(30 * time.Second), ago(5 * time.Second), false, 2},
		{"again, the minute over", 1, ago(time.Minute), ago(30 * time.Second), true, 2},
		{"third in a row waits five minutes", 2, ago(4 * time.Minute), ago(3 * time.Minute), false, 3},
		{"many in a row: not within the hour", 9, ago(59 * time.Minute), ago(58 * time.Minute), false, 10},
		{"many in a row: once an hour", 9, ago(time.Hour), ago(59 * time.Minute), true, 10},
		{"stayed up for an hour: starts over", 9, ago(2 * time.Hour), ago(time.Minute), true, 1},
	} {
		if due, nth := restartDue(c.restarts, c.last, c.crashed, idleNow); due != c.due || nth != c.nth {
			t.Errorf("%s: got %v, restart %d", c.name, due, nth)
		}
	}
}

// fakeKeeper is a keeper's store, actors and settings in one, recording what was done in order.
type fakeKeeper struct {
	leased               bool
	ws                   []idleWorkspace
	states               map[string]ateapi.ActorState
	calls                []string
	lost                 bool // another replica recorded the restart first
	revertErr, resumeErr error
	settingsErrs         int // how many tries at the settings fail
}

func (f *fakeKeeper) Lease(context.Context, string, time.Time) (bool, error) { return f.leased, nil }
func (f *fakeKeeper) Release(context.Context, string) error                  { return nil }
func (f *fakeKeeper) Workspaces(context.Context) ([]idleWorkspace, error)    { return f.ws, nil }
func (f *fakeKeeper) Restarting(context.Context, idleWorkspace, int64, time.Time) (bool, error) {
	f.calls = append(f.calls, "record")
	return !f.lost, nil
}
func (f *fakeKeeper) WakeSoon(context.Context, string, time.Time) error {
	f.calls = append(f.calls, "wake-soon")
	return nil
}
func (f *fakeKeeper) Actor(_ context.Context, ref actorRef) (*ateapi.Actor, error) {
	st, ok := f.states[ref.atespace]
	if !ok {
		return nil, status.Error(codes.NotFound, "no actor")
	}
	return &ateapi.Actor{Status: &ateapi.ActorStatus{State: st,
		Crash: &ateapi.ActorCrash{Message: "out of memory", CrashTime: timestamppb.New(ago(time.Second))}}}, nil
}
func (f *fakeKeeper) Revert(context.Context, string, string) error {
	f.calls = append(f.calls, "revert")
	return f.revertErr
}
func (f *fakeKeeper) Resume(context.Context, actorRef) error {
	f.calls = append(f.calls, "resume")
	return f.resumeErr
}

func (f *fakeKeeper) keeper(logs *[]requestLog) *keeper {
	return &keeper{store: f, actors: f, busy: func(dp string) bool { return dp == "dp_upgrading" }, holder: "gw-1",
		log: func(e requestLog) { *logs = append(*logs, e) }, now: func() time.Time { return idleNow },
		settings: func(context.Context, string) error {
			f.calls = append(f.calls, "settings")
			if f.settingsErrs > 0 {
				f.settingsErrs--
				return errors.New("not up yet")
			}
			return nil
		}}
}

func keptCluster(dp string) idleWorkspace {
	return idleWorkspace{Key: "CLUSTER#" + dp, User: dp, Ref: clusterRef(dp), Status: statusReady, Cluster: true}
}

func TestKeeperRestartsACrashedCore(t *testing.T) {
	crashed, running := ateapi.ActorState_ACTOR_STATE_CRASHED, ateapi.ActorState_ACTOR_STATE_RUNNING
	restarted := []string{"record", "revert", "resume", "settings"}
	looping := keptCluster("dp_a")
	looping.Restarts, looping.RestartedAt = 1, ago(10*time.Second)
	for _, c := range []struct {
		name   string
		f      fakeKeeper
		w      idleWorkspace
		state  ateapi.ActorState
		want   []string
		result string // of the logged restart; "": none
	}{
		{name: "crashed", state: crashed, want: restarted, result: "ok"},
		{name: "running", state: running},
		{name: "asleep", state: ateapi.ActorState_ACTOR_STATE_SUSPENDED},
		{name: "crashed again too soon", w: looping, state: crashed},
		{name: "being upgraded", w: keptCluster("dp_upgrading"), state: crashed},
		{name: "a workspace, not a Cluster", w: idleWorkspace{User: "jane", Ref: actorRef{"dp-a", "core"}}, state: crashed},
		{name: "another replica was first", f: fakeKeeper{lost: true}, state: crashed, want: []string{"record"}},
		{name: "no revert, no resume", f: fakeKeeper{revertErr: errors.New("no")}, state: crashed,
			want: []string{"record", "revert"}, result: "failed"},
		{name: "no room: the idle controller keeps trying", f: fakeKeeper{resumeErr: errors.New("pool full")}, state: crashed,
			want: []string{"record", "revert", "resume", "wake-soon"}, result: "retrying"},
		{name: "settings once it answers", f: fakeKeeper{settingsErrs: 2}, state: crashed,
			want: append(slices.Clone(restarted), "settings", "settings"), result: "ok"},
	} {
		t.Run(c.name, func(t *testing.T) {
			f := c.f
			if c.w.User == "" {
				c.w = keptCluster("dp_a")
			}
			f.leased, f.ws, f.states = true, []idleWorkspace{c.w}, map[string]ateapi.ActorState{c.w.Ref.atespace: c.state}
			var logs []requestLog
			f.keeper(&logs).tick(context.Background())
			if !slices.Equal(f.calls, c.want) {
				t.Errorf("did %v, want %v", f.calls, c.want)
			}
			if c.result == "" && len(logs) > 0 || c.result != "" && (len(logs) != 1 || logs[0].Result != c.result ||
				!strings.Contains(logs[0].Detail, "out of memory")) {
				t.Errorf("logged %+v, want %q", logs, c.result)
			}
		})
	}
}

func TestKeeperLeavesOtherReplicasWork(t *testing.T) {
	f := fakeKeeper{ws: []idleWorkspace{keptCluster("dp_a")}, states: map[string]ateapi.ActorState{"dp-a": ateapi.ActorState_ACTOR_STATE_CRASHED}}
	var logs []requestLog
	f.keeper(&logs).tick(context.Background())
	if len(f.calls) != 0 {
		t.Errorf("without the lease it did %v", f.calls)
	}
}

func TestKeeperStore(t *testing.T) {
	f := &fakeIdleDDB{}
	d := &ddbKeeperStore{ddbIdleStore{ddb: f, users: "users", leaseKey: keeperLeaseKey, now: func() time.Time { return idleNow }}}
	if ok, err := d.Lease(context.Background(), "gw-1", idleNow); !ok || err != nil || str(f.puts[0].Item, "pk") != keeperLeaseKey {
		t.Fatalf("lease: %v %v %+v", ok, err, f.puts)
	}
	w := keptCluster("dp_a")
	if ok, err := d.Restarting(context.Background(), w, 1, idleNow); !ok || err != nil {
		t.Fatal(ok, err)
	}
	if c := *f.updates[0].ConditionExpression; !strings.Contains(c, "attribute_not_exists(keep_restarted_at)") {
		t.Errorf("first restart's condition: %s", c)
	}
	w.RestartedAt = ago(time.Hour)
	if _, err := d.Restarting(context.Background(), w, 2, idleNow); err != nil {
		t.Fatal(err)
	}
	upd := f.updates[1]
	if last := num(upd.ExpressionAttributeValues, ":last"); *upd.ConditionExpression != "keep_restarted_at = :last" || last != w.RestartedAt.Unix() {
		t.Errorf("second restart's condition: %s, last %d", *upd.ConditionExpression, last)
	}
	f.updCF = true
	if ok, err := d.Restarting(context.Background(), w, 2, idleNow); ok || err != nil {
		t.Errorf("another replica's restart: %v %v", ok, err)
	}
}

// An open tab's polls wait for the keeper; only a person opening Quark restarts a crashed core.
func TestACrashedClustersOpenTabWaits(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED)
	g := wakingGateway(f)
	ok, asleep, w := g.check(context.Background(), testRef, false)
	if ok || asleep || w.err != nil {
		t.Fatalf("a poll: ok=%v asleep=%v %+v, want waking", ok, asleep, w)
	}
	g.mu.Lock()
	w = g.wakes[testRef]
	w.started = time.Now().Add(-crashNote)
	g.wakes[testRef] = w
	g.mu.Unlock()
	if _, _, w = g.check(context.Background(), testRef, false); !errors.Is(w.err, errCrashed) {
		t.Errorf("after %s: %v", crashNote, w.err)
	}
	if ok, _, _ := g.check(context.Background(), testRef, true); !ok {
		t.Error("a page load: want it proxied, so the dialer reverts the core")
	}
	// Reverted, but not resumed (the pool was full): the tab doesn't wait for a wake nobody started.
	f.mu.Lock()
	f.state = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	f.mu.Unlock()
	g.mu.Lock()
	w = g.wakes[testRef]
	w.ended = time.Now().Add(-wakeBackoff)
	g.wakes[testRef] = w
	g.mu.Unlock()
	g.check(context.Background(), testRef, false)
	<-f.done
	if _, resumes := f.counts(); resumes != 1 {
		t.Errorf("want 1 resume, got %d", resumes)
	}
}

// Quark Cloud's instance alarms read wake_error: a core that keeps crashing shows up there.
func TestACrashedClusterSaysWhy(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	f.c.g.waker = newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED)
	actors.actors[clusterRef("dp_abc")] = ateapi.ActorState_ACTOR_STATE_CRASHED
	w := f.do("GET", "/_clusters/dp_abc", "svc-token", "")
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"state":"crashed"`) || !strings.Contains(w.Body.String(), "It stopped unexpectedly. Quark restarts it") {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
}
