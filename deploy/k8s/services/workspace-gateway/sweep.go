package main

// The deletion sweep: finishes deletions of Quark Clusters that stopped half-way.
//
// Quark Cloud asks the gateway once to delete a Cluster. DELETE marks the
// entry first (deleting_at) and tombstones it last (deleted_at); a crash, a
// busy answer, or a failed step can leave the steps between half done. The
// sweep, one replica at a time under a lease of its own, takes every marked
// entry old enough and runs the same steps, through the same code, as DELETE.
// A finished tombstone is gone over once more after 24 hours, for a state
// copy part, worker host, or core that arrived after it, then marked swept_at
// and left alone: the tombstone itself stays, so a late PUT is still refused.
//
// The sweep never deletes for an entry without a mark, for a missing entry,
// or after a failed read: the entry is read consistently right before the
// first step. It never deletes the Project secrets of a Cluster with no
// entry at all; it may count and report them, at most once a day.

import (
	"context"
	"log/slog"
	"maps"
	"regexp"
	"slices"
	"sync"
	"time"
)

const (
	sweepLeaseKey    = "META#deletion-sweep-leader"
	sweepLease       = 5 * time.Minute
	sweepEvery       = time.Minute
	sweepWorkers     = 4 // Clusters at once, as the idle controller
	sweepMinAge      = 10 * time.Minute
	sweepTombAge     = 24 * time.Hour
	sweepBaseWait    = time.Minute
	sweepMaxWait     = time.Hour
	sweepOrphanEvery = 24 * time.Hour
)

// sweepEntry is a CLUSTER#<dp> entry as the sweep reads it.
type sweepEntry struct {
	exists, marked                 bool
	deletingAt, deletedAt, sweptAt time.Time
}

type sweepCandidate struct {
	dp    string
	entry sweepEntry
}

type sweepStore interface {
	Lease(ctx context.Context, holder string, until time.Time) (bool, error)
	Release(ctx context.Context, holder string) error
	// MarkedClusters returns one round's candidates and whether the round
	// stopped at its page limit with more pages to come. A mid-round Scan
	// error comes back with the candidates found so far.
	MarkedClusters(ctx context.Context) ([]sweepCandidate, bool, error)
	SweepEntry(ctx context.Context, dp string) (sweepEntry, error)
	MarkSwept(ctx context.Context, dp string, at time.Time) error
}

// orphanCounter counts PSECRETS# items of Clusters with no entry. It deletes
// nothing: a missing entry is no proof of a deletion.
type orphanCounter interface {
	CountOrphans(ctx context.Context) (map[string]int, error)
}

type clusterSweep struct {
	c       *clusters
	store   sweepStore
	orphans orphanCounter // nil: not counted
	holder  string
	now     func() time.Time

	every, minAge, tombAge, baseWait, maxWait, renewEvery time.Duration
	workers                                               int
	// logf, when set, replaces slog for sweep logs: tests capture it. It is
	// called as logf(level, msg, attrs...), level "info", "warn" or "error".
	logf func(level, msg string, attrs ...any)

	mu         sync.Mutex
	fails      map[string]*sweepFail // dp -> growing wait, in memory only
	lastOrphan time.Time
	// oversizedLogged: the "table larger than one round" line goes out once
	// per process, not on every round.
	oversizedLogged bool
}

type sweepFail struct {
	tries int
	next  time.Time
}

func newClusterSweep(c *clusters, store sweepStore, holder string) *clusterSweep {
	return &clusterSweep{c: c, store: store, holder: holder, now: time.Now,
		every: sweepEvery, minAge: sweepMinAge, tombAge: sweepTombAge,
		baseWait: sweepBaseWait, maxWait: sweepMaxWait, workers: sweepWorkers, renewEvery: sweepLease / 2,
		fails: map[string]*sweepFail{}}
}

func (s *clusterSweep) log(level, msg string, attrs ...any) {
	if s.logf != nil {
		s.logf(level, msg, attrs...)
		return
	}
	switch level {
	case "info":
		slog.Info(msg, attrs...)
	case "warn":
		slog.Warn(msg, attrs...)
	default:
		slog.Error(msg, attrs...)
	}
}

func (s *clusterSweep) run(ctx context.Context) {
	t := time.NewTicker(s.every)
	defer t.Stop()
	for {
		s.tick(ctx)
		select {
		case <-ctx.Done():
			rctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			defer cancel()
			if err := s.store.Release(rctx, s.holder); err != nil {
				slog.Warn("deletion sweep lease release", "err", err)
			}
			return
		case <-t.C:
		}
	}
}

func (s *clusterSweep) tick(ctx context.Context) {
	now := s.now()
	ok, err := s.store.Lease(ctx, s.holder, now.Add(sweepLease))
	if err != nil {
		s.log("error", "deletion sweep lease", "err", sanitizeSweepError(err))
		return
	}
	if !ok {
		return
	}
	cands, more, err := s.store.MarkedClusters(ctx)
	if err != nil {
		// What was found before the failure is still worked on below; the
		// next round goes on from the last good page.
		s.log("error", "deletion sweep marked clusters", "err", sanitizeSweepError(err))
		if len(cands) == 0 {
			return
		}
	}
	if more {
		s.mu.Lock()
		already := s.oversizedLogged
		s.oversizedLogged = true
		s.mu.Unlock()
		if !already {
			s.log("info", "deletion sweep: users table is larger than one round", "pages", maxPages)
		}
	}
	// The fails waits are kept for every Cluster, whether or not this
	// round lists it: a round that stops at the page limit, or one that
	// failed part-way, must not reset a wait or a failure count.
	// One renewer for the whole pass: when the lease is lost, or renewing
	// keeps failing until it would have run out, it cancels every running
	// deletion and no more are started.
	dctx, cancel := context.WithCancel(ctx)
	defer cancel()
	renewDone := make(chan struct{})
	defer close(renewDone)
	go s.renewLease(renewDone, dctx, cancel, now)
	// Skip first, from the times the Scan already returned, what cannot be
	// worked on yet: swept ones (the Scan leaves them out too), young marks,
	// young tombstones, and Clusters still in their waiting time. The
	// consistent read in finish decides; this only spares lease writes and
	// reads. Tombstones stay for good, so this list only grows.
	var due []sweepCandidate
	for _, cand := range cands {
		if s.due(cand, now) {
			due = append(due, cand)
		}
	}
	sem := make(chan struct{}, s.workers)
	var wg sync.WaitGroup
	for _, cand := range due {
		if dctx.Err() != nil {
			break
		}
		wg.Add(1)
		sem <- struct{}{}
		go func(cand sweepCandidate) {
			defer func() { <-sem; wg.Done() }()
			s.finish(dctx, cand)
		}(cand)
	}
	wg.Wait()
	if dctx.Err() == nil { // the lease is still ours
		s.countOrphans(ctx, now)
	}
}

// due reports whether a candidate may be worked on at now, from the times
// MarkedClusters returned and the in-memory waits.
func (s *clusterSweep) due(cand sweepCandidate, now time.Time) bool {
	if !dataPlaneID.MatchString(cand.dp) || !cand.entry.sweptAt.IsZero() {
		return false
	}
	switch {
	case !cand.entry.deletedAt.IsZero():
		if now.Sub(cand.entry.deletedAt) <= s.tombAge {
			return false
		}
	case now.Sub(cand.entry.deletingAt) < s.minAge:
		return false
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.fails[cand.dp] == nil || !now.Before(s.fails[cand.dp].next)
}

// renewLease renews the lease until done is closed; it cancels the pass when
// the lease is lost or renewing keeps failing past its end.
func (s *clusterSweep) renewLease(done <-chan struct{}, ctx context.Context, cancel context.CancelFunc, granted time.Time) {
	t := time.NewTicker(s.renewEvery)
	defer t.Stop()
	for {
		select {
		case <-done:
			return
		case <-t.C:
		}
		if ctx.Err() != nil {
			return
		}
		ok, err := s.store.Lease(context.WithoutCancel(ctx), s.holder, s.now().Add(sweepLease))
		switch {
		case err != nil:
			if !s.now().Before(granted.Add(sweepLease)) {
				cancel() // renewing kept failing until it would have run out
				return
			}
		case !ok:
			cancel() // another replica holds it now
			return
		default:
			granted = s.now()
		}
	}
}

func (s *clusterSweep) finish(ctx context.Context, cand sweepCandidate) {
	dp := cand.dp
	if !dataPlaneID.MatchString(dp) || ctx.Err() != nil {
		return
	}
	// Consistent read right before the first step: never act on a missing
	// entry, an unmarked entry, or a failed read. The lease is renewed by
	// the tick's renewer for the whole pass.
	entry, err := s.store.SweepEntry(ctx, dp)
	if err != nil {
		if ctx.Err() == nil {
			s.log("error", "deletion sweep entry", "dp", dp, "err", sanitizeSweepError(err))
		}
		return
	}
	if !entry.exists || !entry.marked || !entry.sweptAt.IsZero() {
		return
	}
	now := s.now()
	late := !entry.deletedAt.IsZero()
	switch {
	case late:
		if now.Sub(entry.deletedAt) <= s.tombAge {
			return // the late pass waits 24 hours past the tombstone
		}
	case now.Sub(entry.deletingAt) < s.minAge:
		return // a DELETE may be at work
	}
	s.mu.Lock()
	if f := s.fails[dp]; f != nil && now.Before(f.next) {
		s.mu.Unlock()
		return
	}
	s.mu.Unlock()

	if !s.c.isUpgrading(dp) {
		// Only this replica's claims are seen here. An upgrade on another
		// replica that is still running minAge after the mark can have
		// its actors deleted under it; the deletion's steps can be
		// repeated, so the end state is the same.
		if !s.c.beginUpgrade(dp) {
			return // another claim appeared between the check and here
		}
		defer s.c.endUpgrade(dp)
	} else if now.Sub(entry.deletingAt) < 2*upgradeTimeout {
		// Marked while an upgrade or memory change ran on this replica:
		// wait until it ends, at most twice upgradeTimeout from the mark.
		return
	} else {
		s.log("warn", "deletion sweep: claim hanging on this replica, going on without it",
			"dp", dp, "since", entry.deletingAt.UTC().Format(time.RFC3339))
	}

	step, err := s.c.deleteCluster(ctx, dp)
	if err != nil {
		if ctx.Err() != nil {
			return // cancelled: the lease was lost, or the gateway is shutting down. Not a failure.
		}
		s.recordFail(dp, step, entry, err)
		return
	}
	if late {
		if err := s.store.MarkSwept(ctx, dp, s.now()); err != nil {
			if ctx.Err() == nil {
				// The steps ran; the next pass repeats them and marks it then.
				s.recordFail(dp, "entry", entry, err)
			}
			return
		}
	}
	s.mu.Lock()
	delete(s.fails, dp)
	s.mu.Unlock()
	if late {
		s.log("info", "cluster deletion late pass finished by the sweep", "dp", dp)
	} else {
		s.log("info", "cluster deletion finished by the sweep", "dp", dp)
	}
}

func (s *clusterSweep) recordFail(dp, step string, entry sweepEntry, err error) {
	s.mu.Lock()
	f := s.fails[dp]
	if f == nil {
		f = &sweepFail{}
		s.fails[dp] = f
	}
	f.tries++
	wait := s.baseWait << min(f.tries-1, 30)
	if wait <= 0 || wait > s.maxWait {
		wait = s.maxWait
	}
	f.next = s.now().Add(wait)
	tries, next := f.tries, f.next
	s.mu.Unlock()
	s.log("error", "deletion sweep: cluster deletion not finished",
		"dp", dp, "step", step, "since", entry.deletingAt.UTC().Format(time.RFC3339),
		"tries", tries, "next_try", next.UTC().Format(time.RFC3339),
		"err", sanitizeSweepError(err))
}

func (s *clusterSweep) countOrphans(ctx context.Context, now time.Time) {
	if s.orphans == nil || !s.lastOrphan.IsZero() && now.Sub(s.lastOrphan) < sweepOrphanEvery {
		return
	}
	counts, err := s.orphans.CountOrphans(ctx)
	if err != nil {
		// Wait an hour before another full scan, not a minute.
		s.lastOrphan = now.Add(-(sweepOrphanEvery - time.Hour))
		s.log("error", "deletion sweep: counting orphaned secrets", "err", sanitizeSweepError(err))
		return
	}
	s.lastOrphan = now
	for _, dp := range slices.Sorted(maps.Keys(counts)) {
		if counts[dp] > 0 {
			s.log("warn", "deletion sweep: secrets of a Cluster with no entry", "dp", dp, "count", counts[dp])
		}
	}
}

var sweepSensitive = regexp.MustCompile(`(?:CLUSTER#|PSECRETS#|META#)[^\s"',}]*|sec_[a-z0-9]+`)

// sanitizeSweepError drops key names, prefixes and secret ids from an error
// before it is logged: a DynamoDB error can name the key it failed on.
func sanitizeSweepError(err error) string {
	if err == nil {
		return ""
	}
	return sweepSensitive.ReplaceAllString(err.Error(), "[redacted]")
}
