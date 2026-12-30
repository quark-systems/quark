package main

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// sweepFakeStore is a sweepStore over a memClusterKeys, with a lease that one
// holder at a time takes, and a clock the test controls.
type sweepFakeStore struct {
	mu     sync.Mutex
	keys   *memClusterKeys
	holder string
	until  time.Time
	now    func() time.Time
	// forceCandidates, when set, are returned by MarkedClusters regardless
	// of the keys store: a scan result whose entry has since vanished.
	forceCandidates []string
	// leaseCalls and entryReads count the calls, for the pre-filter test.
	leaseCalls, entryReads int
	// loseAfter, when > 0, makes the Lease call after that many fail: the
	// lease has gone to another replica.
	loseAfter int
	// more, when set, makes MarkedClusters report the page limit each round.
	more bool
}

func (s *sweepFakeStore) Lease(_ context.Context, holder string, until time.Time) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.leaseCalls++
	if s.loseAfter > 0 && s.leaseCalls > s.loseAfter {
		return false, nil
	}
	if s.holder != "" && s.holder != holder && s.now().Before(s.until) {
		return false, nil
	}
	s.holder, s.until = holder, until
	return true, nil
}

func (s *sweepFakeStore) Release(_ context.Context, holder string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.holder == holder {
		s.holder = ""
	}
	return nil
}

func (s *sweepFakeStore) MarkedClusters(_ context.Context) ([]sweepCandidate, bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.forceCandidates) > 0 {
		var out []sweepCandidate
		for _, dp := range s.forceCandidates {
			out = append(out, sweepCandidate{dp: dp, entry: sweepEntry{exists: true, marked: true, deletingAt: s.keys.deletingAt[dp]}})
		}
		return out, s.more, nil
	}
	var out []sweepCandidate
	for dp := range s.keys.marked {
		if dp == "" || !dataPlaneID.MatchString(dp) {
			continue
		}
		out = append(out, sweepCandidate{dp: dp, entry: sweepEntry{exists: true, marked: true,
			deletingAt: s.keys.deletingAt[dp], deletedAt: s.keys.deletedAt[dp], sweptAt: s.keys.sweptAt[dp]}})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].dp < out[j].dp })
	return out, s.more, nil
}

func (s *sweepFakeStore) SweepEntry(ctx context.Context, dp string) (sweepEntry, error) {
	s.mu.Lock()
	s.entryReads++
	s.mu.Unlock()
	return s.keys.SweepEntry(ctx, dp)
}

func (s *sweepFakeStore) MarkSwept(ctx context.Context, dp string, at time.Time) error {
	return s.keys.MarkSwept(ctx, dp, at)
}

type sweepLog struct {
	mu    sync.Mutex
	lines []string
}

func (l *sweepLog) add(level, msg string, attrs ...any) {
	l.mu.Lock()
	defer l.mu.Unlock()
	var b strings.Builder
	b.WriteString(level)
	b.WriteString(" ")
	b.WriteString(msg)
	for i := 0; i+1 < len(attrs); i += 2 {
		fmt.Fprintf(&b, " %v=%v", attrs[i], attrs[i+1])
	}
	l.lines = append(l.lines, b.String())
}

func (l *sweepLog) joined() string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return strings.Join(l.lines, "\n")
}

// sweepFixture: deleteFixture's Clusters, marked 11 minutes ago in the
// sweep's clock, with a sweep whose store they share.
func sweepFixture(t *testing.T) (*clusterFixture, *fakeWorkerActors, *stateRig, *memProjectSecrets, *clusterSweep, *sweepLog, *time.Time) {
	t.Helper()
	f, actors, rig, secrets := deleteFixture(t)
	now := time.Unix(1_800_000_000, 0)
	nowPtr := &now
	f.keys.now = func() time.Time { return *nowPtr }
	_ = f.keys.MarkDeleting(context.Background(), "dp_abc")
	now = now.Add(11 * time.Minute)
	store := &sweepFakeStore{keys: f.keys, now: func() time.Time { return *nowPtr }}
	sw := newClusterSweep(f.c, store, "gw-1")
	sw.now = func() time.Time { return *nowPtr }
	sw.minAge = 10 * time.Minute
	sw.tombAge = 24 * time.Hour
	sw.baseWait = time.Minute
	sw.maxWait = time.Hour
	log := &sweepLog{}
	sw.logf = log.add
	return f, actors, rig, secrets, sw, log, nowPtr
}

// tick runs one sweep pass; without the sweep the fixture stays as it was.
func TestSweepFinishesADeletionStoppedAtEachStep(t *testing.T) {
	steps := []struct {
		name string
		fail func(f *clusterFixture, rig *stateRig, secrets *memProjectSecrets)
	}{
		{"core", func(f *clusterFixture, _ *stateRig, _ *memProjectSecrets) {
			f.prov.deleteErrFor = actorRef{"dp-abc", "core"}
			f.prov.deleteErr = errors.New("core delete failed")
		}},
		{"worker hosts", func(f *clusterFixture, _ *stateRig, _ *memProjectSecrets) {
			f.prov.deleteErrFor = actorRef{"dp-abc", "w-p1"}
			f.prov.deleteErr = errors.New("worker delete failed")
		}},
		{"project secrets", func(_ *clusterFixture, _ *stateRig, secrets *memProjectSecrets) {
			secrets.setForgetErrOnce(errors.New("secrets failed"))
		}},
		{"state copy", func(_ *clusterFixture, rig *stateRig, _ *memProjectSecrets) {
			rig.store.deleteErrOnce = errors.New("state delete failed")
		}},
		{"entry", func(f *clusterFixture, _ *stateRig, _ *memProjectSecrets) {
			f.keys.tombErrOnce = errors.New("key delete failed")
		}},
	}
	for _, step := range steps {
		t.Run(step.name, func(t *testing.T) {
			f, _, rig, secrets, sw, log, now := sweepFixture(t)
			// Without the sweep, the half-done deletion stays half done.
			_ = now
			step.fail(f, rig, secrets)
			// The first DELETE stopped at this step (mark first, then claim).
			if w := f.do("DELETE", "/_clusters/dp_abc", "svc-token", ""); w.Code != 502 {
				t.Fatalf("delete: %d, want 502", w.Code)
			}
			if keyOf(t, f, "dp_abc") == nil {
				t.Fatal("key went before every step succeeded")
			}
			// Age the mark past the grace, then one sweep pass finishes it.
			*now = now.Add(time.Minute)
			sw.tick(context.Background())
			if keyOf(t, f, "dp_abc") != nil || len(secrets.values) != 1 || len(rig.store.objs) != 1 {
				t.Fatalf("sweep did not finish: key=%v secrets=%v state=%v logs=%s",
					keyOf(t, f, "dp_abc"), secrets.values, rig.store.objs, log.joined())
			}
			if !strings.Contains(log.joined(), "finished by the sweep") {
				t.Fatalf("no finished line: %s", log.joined())
			}
		})
	}
}

func TestSweepLeavesAMarkYoungerThanTenMinutes(t *testing.T) {
	f, _, _, _, sw, _, now := sweepFixture(t)
	*now = time.Unix(1_800_000_000, 0).Add(9 * time.Minute) // marked at the base time
	sw.tick(context.Background())
	if len(f.prov.deleted) != 0 || keyOf(t, f, "dp_abc") == nil {
		t.Fatal("a young mark was swept")
	}
}

func TestSweepSkipsWhileBusyThenTakesUpAfterUpgrade(t *testing.T) {
	f, _, _, _, sw, _, _ := sweepFixture(t)
	_ = f.c.beginUpgrade("dp_abc") // an upgrade or memory change is running
	sw.tick(context.Background())
	if len(f.prov.deleted) != 0 {
		t.Fatal("swept while busy")
	}
	f.c.endUpgrade("dp_abc")
	sw.tick(context.Background())
	if len(f.prov.deleted) == 0 || keyOf(t, f, "dp_abc") != nil {
		t.Fatalf("not finished after the claim ended: deleted=%v", f.prov.deleted)
	}
}

func TestSweepPassesAHangingClaimAfterTwiceUpgradeTimeout(t *testing.T) {
	f, _, _, _, sw, log, now := sweepFixture(t)
	_ = f.c.beginUpgrade("dp_abc")
	*now = now.Add(2*upgradeTimeout + time.Minute)
	sw.tick(context.Background())
	if len(f.prov.deleted) == 0 || keyOf(t, f, "dp_abc") != nil {
		t.Fatalf("hanging claim held the sweep: deleted=%v", f.prov.deleted)
	}
	if !strings.Contains(log.joined(), "claim hanging") || !strings.Contains(log.joined(), "dp_abc") {
		t.Fatalf("no hanging-claim line: %s", log.joined())
	}
	// The claim itself is still the upgrade's: the sweep did not steal it.
	if !f.c.isUpgrading("dp_abc") {
		t.Fatal("sweep stole the upgrade's claim")
	}
}

func TestSweepLeaseGoesToTheOtherReplica(t *testing.T) {
	f, _, _, _, sw, _, now := sweepFixture(t)
	store := sw.store.(*sweepFakeStore)
	// First replica dies holding the lease; its lease expires.
	if ok, _ := store.Lease(context.Background(), "gw-dead", now.Add(time.Minute)); !ok {
		t.Fatal("dead replica could not take the lease")
	}
	*now = now.Add(2 * time.Minute)
	sw.tick(context.Background()) // gw-1 takes over once the lease is stale
	if len(f.prov.deleted) == 0 || keyOf(t, f, "dp_abc") != nil {
		t.Fatal("second replica did not finish after the first died")
	}
}

func TestTwoSweepsOverlappingDoNoHarm(t *testing.T) {
	f, _, rig, secrets, sw, _, _ := sweepFixture(t)
	other := newClusterSweep(f.c, sw.store.(*sweepFakeStore), "gw-2")
	other.now = sw.now
	other.minAge, other.tombAge, other.baseWait, other.maxWait = sw.minAge, sw.tombAge, sw.baseWait, sw.maxWait
	// Both replicas run at once; every step is repeatable.
	done := make(chan struct{}, 2)
	go func() { sw.tick(context.Background()); done <- struct{}{} }()
	go func() { other.tick(context.Background()); done <- struct{}{} }()
	<-done
	<-done
	if keyOf(t, f, "dp_abc") != nil || len(secrets.values) != 1 || len(rig.store.objs) != 1 {
		t.Fatalf("overlap harmed the deletion: key=%v secrets=%v state=%v", keyOf(t, f, "dp_abc"), secrets.values, rig.store.objs)
	}
}

func TestSweepLeaseLostDuringDeletionCancelsIt(t *testing.T) {
	f, _, _, _, sw, log, _ := sweepFixture(t)
	sw.renewEvery = 10 * time.Millisecond
	store := sw.store.(*sweepFakeStore)
	// The core delete blocks; the first renewal finds the lease gone, so
	// the pass must cancel it and count no failure.
	store.loseAfter = 1
	f.prov.deleteHold = make(chan struct{})
	f.prov.deleteEntered = make(chan struct{})
	defer close(f.prov.deleteHold)
	done := make(chan struct{})
	go func() { sw.tick(context.Background()); close(done) }()
	<-f.prov.deleteEntered
	<-done
	if keyOf(t, f, "dp_abc") == nil {
		t.Fatal("deletion completed after losing the lease")
	}
	if len(sw.fails) != 0 {
		t.Fatalf("a lost lease was counted as a failure: %+v", sw.fails)
	}
	if strings.Contains(log.joined(), "not finished") {
		t.Fatalf("a lost lease was logged as a failure: %s", log.joined())
	}
}

func TestSweepShutdownCancelsDeletionWithoutCountingIt(t *testing.T) {
	f, _, _, _, sw, _, _ := sweepFixture(t)
	ctx, cancel := context.WithCancel(context.Background())
	f.prov.deleteHold = make(chan struct{})
	f.prov.deleteEntered = make(chan struct{})
	defer close(f.prov.deleteHold)
	done := make(chan struct{})
	go func() { sw.tick(ctx); close(done) }()
	<-f.prov.deleteEntered
	cancel()
	<-done
	if keyOf(t, f, "dp_abc") == nil {
		t.Fatal("deletion completed after shutdown")
	}
	if len(sw.fails) != 0 {
		t.Fatalf("a shutdown was counted as a failure: %+v", sw.fails)
	}
}

func TestSweepStateCopyStepEndsAtItsTimeout(t *testing.T) {
	f, _, rig, _, sw, _, now := sweepFixture(t)
	// A second Cluster, healthy, beside the stuck one.
	_ = f.keys.SaveKey(context.Background(), "dp_def", make([]byte, 32))
	f.keys.now = func() time.Time { return time.Unix(1_800_000_000, 0) }
	_ = f.keys.MarkDeleting(context.Background(), "dp_def")
	f.keys.now = func() time.Time { return *now }
	// Hold dp_abc's state-copy lock: Forget must end at the step timeout,
	// and dp_def must still finish.
	locked := rig.stateCopies.cluster("dp_abc")
	locked.busy.Lock()
	old := deleteStepTimeout
	deleteStepTimeout = 30 * time.Millisecond
	defer func() { deleteStepTimeout = old; locked.busy.Unlock() }()
	sw.tick(context.Background())
	if keyOf(t, f, "dp_def") != nil {
		t.Fatal("a stuck state-copy step held up the other Cluster")
	}
	if keyOf(t, f, "dp_abc") == nil {
		t.Fatal("a stuck state-copy step was reported as finished")
	}
}

func TestSweepSkipsUndueCandidatesBeforeReading(t *testing.T) {
	f, _, _, _, sw, _, now := sweepFixture(t)
	// Swept: finished and marked swept_at.
	_ = f.keys.SaveKey(context.Background(), "dp_swept", make([]byte, 32))
	f.keys.now = func() time.Time { return time.Unix(1_800_000_000, 0) }
	_ = f.keys.MarkDeleting(context.Background(), "dp_swept")
	_ = f.keys.Tombstone(context.Background(), "dp_swept")
	_ = f.keys.MarkSwept(context.Background(), "dp_swept", *now)
	// Young tombstone: deleted just now.
	_ = f.keys.SaveKey(context.Background(), "dp_young", make([]byte, 32))
	_ = f.keys.MarkDeleting(context.Background(), "dp_young")
	_ = f.keys.Tombstone(context.Background(), "dp_young")
	// Waiting: marked long ago, but in its waiting time.
	_ = f.keys.SaveKey(context.Background(), "dp_wait", make([]byte, 32))
	f.keys.now = func() time.Time { return time.Unix(1_800_000_000, 0) }
	_ = f.keys.MarkDeleting(context.Background(), "dp_wait")
	f.keys.now = func() time.Time { return *now }
	sw.fails["dp_wait"] = &sweepFail{tries: 1, next: now.Add(time.Minute)}
	store := sw.store.(*sweepFakeStore)
	store.leaseCalls, store.entryReads = 0, 0
	sw.tick(context.Background())
	// Only the tick's own lease write, and only dp_abc (due) read: the
	// swept, young-tombstone and waiting candidates were skipped first.
	if store.leaseCalls != 1 || store.entryReads != 1 {
		t.Fatalf("undue candidates were read: lease writes %d, entry reads %d", store.leaseCalls, store.entryReads)
	}
}

type fakeOrphans struct {
	calls    int
	failOnce bool
}

func (o *fakeOrphans) CountOrphans(_ context.Context) (map[string]int, error) {
	o.calls++
	if o.failOnce {
		o.failOnce = false
		return nil, errors.New("count failed")
	}
	return map[string]int{"dp_gone": 2}, nil
}

func TestSweepOrphanCountWaitsAnHourAfterAFailure(t *testing.T) {
	_, _, _, _, sw, log, now := sweepFixture(t)
	o := &fakeOrphans{failOnce: true}
	sw.orphans = o
	sw.tick(context.Background())
	if o.calls != 1 {
		t.Fatalf("calls %d", o.calls)
	}
	*now = now.Add(30 * time.Minute)
	sw.tick(context.Background())
	if o.calls != 1 {
		t.Fatalf("retried after 30 minutes: calls %d", o.calls)
	}
	*now = now.Add(31 * time.Minute)
	sw.tick(context.Background())
	if o.calls != 2 || !strings.Contains(log.joined(), "dp_gone") {
		t.Fatalf("did not retry after an hour: calls %d, log %s", o.calls, log.joined())
	}
}

func TestSweepDeletesARunningMarkedCore(t *testing.T) {
	f, actors, _, _, sw, _, _ := sweepFixture(t)
	actors.actors[clusterRef("dp_abc")] = ateapi.ActorState_ACTOR_STATE_RUNNING
	sw.tick(context.Background())
	if !containsRef(f.prov.deleted, clusterRef("dp_abc")) {
		t.Fatalf("running core not deleted: %v", f.prov.deleted)
	}
}

func TestSweepCoreAlwaysFailsOthersFinishAndWaitGrows(t *testing.T) {
	f, _, _, _, sw, log, now := sweepFixture(t)
	// A second, healthy Cluster beside the stuck one, marked as long ago.
	_ = f.keys.SaveKey(context.Background(), "dp_def", make([]byte, 32))
	f.keys.now = func() time.Time { return time.Unix(1_800_000_000, 0) }
	_ = f.keys.MarkDeleting(context.Background(), "dp_def")
	f.keys.now = func() time.Time { return *now }
	// dp_abc's core always fails; its error names a made-up secret and a key.
	f.prov.deleteFail = map[actorRef]error{
		clusterRef("dp_abc"): errors.New("boom PSECRETS#dp_abc#prj_1 sec_madeup123"),
	}
	sw.tick(context.Background())
	if keyOf(t, f, "dp_def") != nil {
		t.Fatal("healthy neighbour held up by a stuck Cluster")
	}
	joined := log.joined()
	for _, want := range []string{"dp_abc", "step=core", "tries=1"} {
		if !strings.Contains(joined, want) {
			t.Fatalf("log lacks %q: %s", want, joined)
		}
	}
	for _, bad := range []string{"PSECRETS#", "sec_madeup123", "dp_abc#prj_1"} {
		if strings.Contains(joined, bad) {
			t.Fatalf("log leaked %q: %s", bad, joined)
		}
	}
	// The wait grows: a pass inside the first minute does nothing new.
	before := len(f.prov.deleted)
	*now = now.Add(30 * time.Second)
	sw.tick(context.Background())
	if len(f.prov.deleted) != before {
		t.Fatalf("retried before its wait: %v", f.prov.deleted)
	}
	// Past the wait, it tries again (and fails again, tries=2).
	*now = now.Add(2 * time.Minute)
	sw.tick(context.Background())
	if !strings.Contains(log.joined(), "tries=2") {
		t.Fatalf("second try not logged: %s", log.joined())
	}
}

func TestSweepLatePassAfterTwentyFourHours(t *testing.T) {
	f, actors, rig, secrets, sw, _, now := sweepFixture(t)
	sw.tick(context.Background()) // finish normally: tombstone
	if keyOf(t, f, "dp_abc") != nil {
		t.Fatal("first pass did not finish")
	}
	if _, ok := f.keys.sweptAt["dp_abc"]; ok {
		t.Fatal("swept_at set before the late pass")
	}
	// Late arrivals after the tombstone: a state part and a worker host.
	rig.store.objs["state/dp_abc/1/0"] = "late state"
	actors.actors[actorRef{"dp-abc", "w-late"}] = ateapi.ActorState_ACTOR_STATE_RUNNING
	_ = secrets.SaveSecret(context.Background(), "dp_abc", "prj_1",
		projectSecretMeta{ID: "sec_late001", Hosts: []string{"example.com"}, Header: "Authorization"},
		stringPtr("made-up-late"))
	if _, ok := f.keys.sweptAt["dp_abc"]; ok {
		t.Fatal("swept before 24h")
	}
	*now = now.Add(23 * time.Hour)
	sw.tick(context.Background())
	if _, ok := rig.store.objs["state/dp_abc/1/0"]; !ok {
		t.Fatal("late pass ran before 24 hours")
	}
	*now = now.Add(2 * time.Hour)
	sw.tick(context.Background())
	if _, ok := rig.store.objs["state/dp_abc/1/0"]; ok {
		t.Fatal("late state part kept")
	}
	if containsRef(f.prov.deleted, actorRef{"dp-abc", "w-late"}) == false {
		t.Fatal("late worker host kept")
	}
	if _, ok := f.keys.sweptAt["dp_abc"]; !ok {
		t.Fatal("swept_at not set")
	}
	if _, ok := f.keys.deletedAt["dp_abc"]; !ok {
		t.Fatal("tombstone was removed")
	}
	// Nothing more: a second late pass changes nothing.
	rig.store.objs["state/dp_abc/2/0"] = "even later"
	*now = now.Add(2 * time.Hour)
	sw.tick(context.Background())
	if _, ok := rig.store.objs["state/dp_abc/2/0"]; !ok {
		t.Fatal("swept Cluster was swept again")
	}
}

func TestSweepDoesNothingForMissingUnmarkedOrUnreadable(t *testing.T) {
	f, _, _, _, sw, _, _ := sweepFixture(t)
	// An unmarked neighbour stays whole.
	_ = f.keys.SaveKey(context.Background(), "dp_other", make([]byte, 32))
	// A Cluster whose id begins with the same characters stays whole.
	_ = f.keys.SaveKey(context.Background(), "dp_abc2", make([]byte, 32))
	sw.tick(context.Background())
	if keyOf(t, f, "dp_other") == nil || keyOf(t, f, "dp_abc2") == nil {
		t.Fatal("unmarked neighbour swept")
	}
	// A failed read deletes nothing.
	f2, _, _, _, sw2, _, _ := sweepFixture(t)
	f2.keys.entryErrOnce = errors.New("read failed")
	sw2.tick(context.Background())
	if len(f2.prov.deleted) != 0 || keyOf(t, f2, "dp_abc") == nil {
		t.Fatal("a failed read deleted something")
	}
	// A missing entry: the scan still lists it, but the consistent read
	// right before the first step finds nothing.
	f3, _, _, _, sw3, _, _ := sweepFixture(t)
	delete(f3.keys.marked, "dp_abc")
	delete(f3.keys.seen, "dp_abc")
	delete(f3.keys.keys, "dp_abc")
	if exists, _, _ := f3.keys.Entry(context.Background(), "dp_abc"); exists {
		t.Fatal("test fixture still has an entry for dp_abc")
	}
	sw3.store.(*sweepFakeStore).forceCandidates = []string{"dp_abc"}
	sw3.tick(context.Background())
	if len(f3.prov.deleted) != 0 {
		t.Fatal("a missing entry was acted on")
	}
}

func TestPUTAfterTombstoneStillRefusedAfterSweep(t *testing.T) {
	f, _, _, _, sw, _, _ := sweepFixture(t)
	sw.tick(context.Background())
	if w := f.do("PUT", "/_clusters/dp_abc", "svc-token", `{"registration_code":"reg_aaaaaaaaaaaaaaaaaaaa"}`); w.Code != 409 {
		t.Fatalf("PUT after swept tombstone: %d %s", w.Code, w.Body)
	}
	if len(f.prov.provision) != 0 {
		t.Fatal("a provision ran after the sweep")
	}
}

func containsRef(refs []actorRef, want actorRef) bool {
	for _, r := range refs {
		if r == want {
			return true
		}
	}
	return false
}

func stringPtr(s string) *string { return &s }
