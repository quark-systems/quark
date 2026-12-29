package main

// A running copy of every Quark Cluster core's state, in object storage (STATE_BUCKET; unset: none is kept).
//
// A core keeps its home in memory, and Substrate saves that only by snapshot, hours apart. So one gateway replica (a
// lease of its own) asks each running core every stateCopyEvery what changed in its home, and puts the answer in the
// bucket. The core has no access to it: only this gateway's role does. What a copy is and what is in it: quarkd
// state_copy.rs. How the core answers: workspace-pairing, /state-copy.
//
// Objects are state/<dp>/<generation>/<part>, never overwritten. A generation begins with a part that holds everything;
// a new one is started when what came after it outgrows it. The one before is kept too.
//
// After a crash the core comes back as its last snapshot, or with nothing, and says that it is behind the copy. Then
// this sends it the last generation's parts: the core stops Quark and its agents, makes its home what they say, and
// starts Quark again. That is asked before a core gets its settings (clusters.pushSettings), so after a cold boot Quark
// starts from the restored home, and on every look, for a core that came back with its processes.
//
// A core that refuses its copy stateRestoreTries times goes on from its snapshot, with a new generation of what it has:
// a copy that can't be restored must not keep Quark down. The generation it refused is marked and never deleted while the
// Cluster exists: it has work that is nowhere else, for a person to bring back.

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

const (
	stateLeaseKey  = "META#state-copy-leader"
	stateLease     = time.Minute
	stateCopyEvery = 20 * time.Second
	// A core whose copy takes long is asked less often, so that copying never takes more than a fifth of its time, up to
	// this.
	stateCopySlowest = time.Minute
	stateCopyTimeout = 30 * time.Minute // a first part can be many GiB
	stateCopyWorkers = 4                // at a time; each buffers a few MiB
	// A new generation starts once the later parts add up to more than the first, and this, or are this many.
	stateMinGrowth    = 64 << 20
	stateMaxParts     = 1000
	stateRestoreTries = 3
	// stateGiveWay: a core waits this long for its settings while its copy can't be asked for (the bucket is out of reach).
	stateGiveWay = 5 * time.Minute
	stateAhead   = 8 // parts of a restore opened ahead
	// stateStall ends a copy or restore that moved nothing for this long: its core may have crashed without a word.
	stateStall = 5 * time.Minute
)

var (
	errStateNothing     = errors.New("nothing changed")
	errStateBehind      = errors.New("the core's home is older than its copy")
	errStateUnsupported = errors.New("the core's image keeps no copy of its state")
	errStateRefused     = errors.New("the core could not copy or restore its state")
	errStateExists      = errors.New("the part is there already")
	errStateRestoring   = errors.New("its state is being restored; it gets its settings after")
	errStateBusy        = errors.New("its state is being copied")
)

// statePart is <generation>.<part> (quarkd state_copy.rs At).
type statePart struct{ generation, part uint64 }

func (p statePart) String() string { return fmt.Sprintf("%d.%d", p.generation, p.part) }

func parseStatePart(s string) (statePart, error) {
	g, n, _ := strings.Cut(s, ".")
	generation, err1 := strconv.ParseUint(g, 10, 64)
	part, err2 := strconv.ParseUint(n, 10, 64)
	return statePart{generation, part}, errors.Join(err1, err2)
}

func statePrefix(dp string) string { return "state/" + dp + "/" }

func stateGeneration(dp string, generation uint64) string {
	return fmt.Sprintf("%s%012d/", statePrefix(dp), generation)
}

// stateRefusedKey marks a generation that prune keeps.
func stateRefusedKey(dp string, generation uint64) string {
	return stateGeneration(dp, generation) + "refused"
}

func (p statePart) key(dp string) string {
	return fmt.Sprintf("%s%012d", stateGeneration(dp, p.generation), p.part)
}

func stateKeyPart(dp, key string) (statePart, bool) {
	p, err := parseStatePart(strings.Replace(strings.TrimPrefix(key, statePrefix(dp)), "/", ".", 1))
	return p, err == nil && p.key(dp) == key
}

// stateNext is which part a core is asked for (quarkd state_copy.rs Next).
type stateNext int

const (
	stateChanges stateNext = iota
	stateWhole
	stateWholeEvenBehind // only for a copy that was given up: a core that is behind is restored otherwise
)

type stateObject struct {
	key  string
	size int64
}

type stateStore interface {
	List(ctx context.Context, prefix string) ([]stateObject, error)
	Get(ctx context.Context, key string) (io.ReadCloser, error)
	// Put stores all of r, or nothing when reading it fails; errStateExists when key is taken.
	Put(ctx context.Context, key string, r io.Reader) (int64, error)
	Delete(ctx context.Context, keys []string) error
}

// stateCore is what the core's pairing endpoint does. Only for a RUNNING actor: a request resumes a suspended one.
type stateCore interface {
	Actor(ctx context.Context, ref actorRef) (*ateapi.Actor, error)
	StateBehind(ctx context.Context, ref actorRef, had statePart) (bool, error)
	// PackState: errStateNothing, errStateBehind and errStateUnsupported are answers.
	PackState(ctx context.Context, ref actorRef, had *statePart, next stateNext) (io.ReadCloser, statePart, error)
	// RestoreState: errStateRefused when the core tried and could not.
	RestoreState(ctx context.Context, ref actorRef, to statePart, size int64, parts io.Reader) error
}

type stateLeases interface {
	Lease(ctx context.Context, holder string, until time.Time) (bool, error)
	Release(ctx context.Context, holder string) error
	Workspaces(ctx context.Context) ([]idleWorkspace, error)
	// Entry reads a Cluster's own entry: exists, and marked (deleting_at set).
	Entry(ctx context.Context, dp string) (bool, bool, error)
}

// stateCopy is what this replica knows of one Cluster's copy.
type stateCopy struct {
	busy  sync.Mutex // one copy or restore of it at a time here; the core allows one too
	known bool       // last, first and later are what the bucket has
	// noEntryLogged: the missing-entry note for this Cluster was already
	// written, so every part after the first stays quiet.
	noEntryLogged bool
	last          *statePart // nil: there is no copy
	first         int64      // size of the generation's first part
	later         int64      // of the others together
	next          time.Time
	failed        int // restores the core refused in a row
	// unasked: since when a core that wants its settings could not be asked whether it is behind.
	unasked time.Time

	mu   sync.Mutex
	stop context.CancelFunc // ends the copy that runs; nil while none does, or a restore
}

func (c *stateCopy) copying(stop context.CancelFunc) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.stop = stop
}

// stopCopying ends a copy that runs, but no restore.
func (c *stateCopy) stopCopying() {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.stop != nil {
		c.stop()
	}
}

// stallReader calls stop when nothing was read for stateStall.
type stallReader struct {
	r io.Reader
	t *time.Timer
}

func newStallReader(r io.Reader, stop func()) *stallReader {
	return &stallReader{r, time.AfterFunc(stateStall, stop)}
}

func (s *stallReader) Read(p []byte) (int, error) {
	n, err := s.r.Read(p)
	s.t.Reset(stateStall)
	return n, err
}

type stateCopies struct {
	store  stateStore
	core   stateCore
	leases stateLeases
	busy   func(dp string) bool // an upgrade of the Cluster is running here
	// restored hands a core its settings after a restore.
	restored func(ctx context.Context, dp string) error
	log      func(requestLog)
	holder   string
	now      func() time.Time

	mu   sync.Mutex
	of   map[string]*stateCopy
	jobs sync.WaitGroup
	sem  chan struct{}
}

func newStateCopies(store stateStore, core stateCore, leases stateLeases) *stateCopies {
	return &stateCopies{store: store, core: core, leases: leases, now: time.Now, of: map[string]*stateCopy{},
		sem: make(chan struct{}, stateCopyWorkers), log: func(requestLog) {}, busy: func(string) bool { return false },
		restored: func(context.Context, string) error { return nil }}
}

func (s *stateCopies) cluster(dp string) *stateCopy {
	s.mu.Lock()
	defer s.mu.Unlock()
	c := s.of[dp]
	if c == nil {
		c = &stateCopy{}
		s.of[dp] = c
	}
	return c
}

func (s *stateCopies) run(ctx context.Context) {
	t := time.NewTicker(stateCopyEvery)
	defer t.Stop()
	held := false
	for {
		held = s.tick(ctx, held)
		select {
		case <-ctx.Done():
			s.jobs.Wait() // they end with ctx
			rctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			defer cancel()
			if err := s.leases.Release(rctx, s.holder); err != nil {
				slog.Warn("state copy lease release", "err", err)
			}
			return
		case <-t.C:
		}
	}
}

// tick starts a copy of every running core that is due; held is whether this replica had the lease at the last tick.
func (s *stateCopies) tick(ctx context.Context, held bool) bool {
	ok, err := s.leases.Lease(ctx, s.holder, s.now().Add(stateLease))
	if err != nil {
		slog.Error("state copy lease", "err", err)
		return false
	}
	if !ok {
		return false
	}
	all, err := s.leases.Workspaces(ctx)
	if err != nil {
		slog.Error("state copy clusters", "err", err)
		return true
	}
	for _, w := range all {
		if !w.Cluster || s.busy(w.User) || !w.Deleting.IsZero() {
			continue // a marked Cluster is being deleted: no new copy of it
		}
		c := s.cluster(w.User)
		if !c.busy.TryLock() {
			continue
		}
		if !held {
			c.known = false // another replica may have added to it
		}
		if s.now().Before(c.next) {
			c.busy.Unlock()
			continue
		}
		s.jobs.Add(1)
		go func() {
			defer s.jobs.Done()
			s.sem <- struct{}{}
			ctx, cancel := context.WithTimeout(ctx, stateCopyTimeout)
			defer cancel()
			c.copying(cancel)
			start := s.now()
			restored, err := s.copy(ctx, w.User, w.Ref, c)
			c.copying(nil)
			c.next = start.Add(min(max(5*s.now().Sub(start), stateCopyEvery), stateCopySlowest))
			switch {
			case errors.Is(err, errStateUnsupported):
				c.next = start.Add(10 * time.Minute)
			case err != nil:
				slog.Warn("state copy", "dp", w.User, "err", err)
			}
			<-s.sem
			c.busy.Unlock() // before the settings, which ask for it
			if restored {
				s.settle(ctx, w.User, err)
			}
		}()
	}
	return true
}

// settle hands a core its settings after a restore, unless it wasn't told whether it worked. It may be waiting for them.
func (s *stateCopies) settle(ctx context.Context, dp string, restored error) {
	if restored != nil && !errors.Is(restored, errStateRefused) {
		return // asked again with the next settings, or at the next look
	}
	if err := s.restored(ctx, dp); err != nil {
		slog.Warn("settings after a state restore", "dp", dp, "err", err)
	}
}

// copy asks the core what changed and stores it, or restores the core when it is behind. c is locked.
func (s *stateCopies) copy(ctx context.Context, dp string, ref actorRef, c *stateCopy) (restored bool, err error) {
	a, err := s.core.Actor(ctx, ref)
	if err != nil || a.GetStatus().GetState() != ateapi.ActorState_ACTOR_STATE_RUNNING {
		return false, nil // not made yet, being deleted, asleep or the keeper's to bring back
	}
	if err := s.look(ctx, dp, c); err != nil {
		return false, err
	}
	what := stateChanges
	switch {
	case c.failed >= stateRestoreTries:
		what = stateWholeEvenBehind
		if c.last != nil {
			_, err := s.store.Put(ctx, stateRefusedKey(dp, c.last.generation), strings.NewReader(""))
			if err != nil && !errors.Is(err, errStateExists) {
				return false, fmt.Errorf("marking the copy the core refused: %w", err)
			}
			if removed, err := s.afterPut(ctx, dp, c); err != nil {
				return false, err
			} else if removed {
				return false, nil
			}
		}
	case c.last != nil && (c.later > max(c.first, stateMinGrowth) || c.last.part+1 >= stateMaxParts):
		what = stateWhole
	}
	body, at, err := s.core.PackState(ctx, ref, c.last, what)
	switch {
	case errors.Is(err, errStateNothing):
		return false, nil
	case errors.Is(err, errStateBehind):
		c.copying(nil)
		return true, s.restore(ctx, dp, ref, c)
	case err != nil:
		return false, err
	}
	defer body.Close()
	next := c.last != nil && at == statePart{c.last.generation, c.last.part + 1}
	if !next && (at.part != 0 || c.last != nil && at.generation <= c.last.generation) {
		return false, fmt.Errorf("the core sent part %s after %v", at, c.last)
	}
	watched := newStallReader(body, func() { body.Close() }) // which fails the read, and so the Put
	defer watched.t.Stop()
	size, err := s.store.Put(ctx, at.key(dp), watched)
	if err != nil {
		c.known = false // another replica's part, or one whose answer was lost
		return false, fmt.Errorf("storing part %s: %w", at, err)
	}
	if removed, err := s.afterPut(ctx, dp, c); err != nil {
		return false, err
	} else if removed {
		return false, nil
	}
	c.last = &at
	if next {
		c.later += size
		return false, nil
	}
	c.first, c.later, c.failed = size, 0, 0
	slog.Info("state copy: new generation", "dp", dp, "part", at.String(), "bytes", size)
	return false, s.prune(ctx, dp, at.generation)
}

// look reads from the bucket what the copy is, unless it is known.
func (s *stateCopies) look(ctx context.Context, dp string, c *stateCopy) error {
	if c.known {
		return nil
	}
	parts, err := s.latest(ctx, dp)
	if err != nil {
		return err
	}
	c.last, c.first, c.later, c.known = nil, 0, 0, true
	for i, o := range parts {
		if i == 0 {
			c.first = o.size
		} else {
			c.later += o.size
		}
		p, _ := stateKeyPart(dp, o.key)
		c.last = &p
	}
	return nil
}

// latest lists the last generation's parts, in order: none when there is no copy.
func (s *stateCopies) latest(ctx context.Context, dp string) ([]stateObject, error) {
	all, err := s.store.List(ctx, statePrefix(dp))
	if err != nil {
		return nil, fmt.Errorf("listing the copy: %w", err)
	}
	var out []stateObject
	slices.SortFunc(all, func(a, b stateObject) int { return strings.Compare(a.key, b.key) })
	for _, o := range all {
		p, ok := stateKeyPart(dp, o.key)
		switch {
		case !ok:
			continue
		case p.part == 0:
			out = []stateObject{o}
		case len(out) > 0 && (statePart{p.generation, p.part - 1}).key(dp) == out[len(out)-1].key:
			out = append(out, o)
		}
	}
	return out, nil
}

// prune deletes the generations before the one before generation, but none that a core refused.
func (s *stateCopies) prune(ctx context.Context, dp string, generation uint64) error {
	all, err := s.store.List(ctx, statePrefix(dp))
	if err != nil {
		return fmt.Errorf("listing old generations: %w", err)
	}
	var gens []uint64
	for _, o := range all {
		if p, ok := stateKeyPart(dp, o.key); ok && p.generation < generation && !slices.Contains(gens, p.generation) {
			gens = append(gens, p.generation)
		}
	}
	if len(gens) < 2 {
		return nil
	}
	before := slices.Max(gens)
	refused := func(generation uint64) bool {
		return slices.ContainsFunc(all, func(o stateObject) bool { return o.key == stateRefusedKey(dp, generation) })
	}
	var old []string
	for _, o := range all {
		if p, ok := stateKeyPart(dp, o.key); ok && p.generation < before && !refused(p.generation) {
			old = append(old, o.key)
		}
	}
	// The last parts first: what is left of a generation half deleted is still whole up to there.
	slices.Sort(old)
	slices.Reverse(old)
	return s.store.Delete(ctx, old)
}

// restore sends the core the last generation. c is locked.
func (s *stateCopies) restore(ctx context.Context, dp string, ref actorRef, c *stateCopy) error {
	if marked, err := s.marked(ctx, dp); err != nil {
		return err
	} else if marked {
		return errClusterDeleting
	}
	parts, err := s.latest(ctx, dp)
	if err != nil {
		return err
	}
	if len(parts) == 0 {
		c.known = false
		return errors.New("the core is behind a copy that is gone")
	}
	to, _ := stateKeyPart(dp, parts[len(parts)-1].key)
	var size int64
	for _, o := range parts {
		size += o.size
	}
	start := s.now()
	r := s.read(ctx, parts)
	defer r.Close()
	rctx, cancel := context.WithCancel(ctx)
	defer cancel()
	watched := newStallReader(r, cancel)
	defer watched.t.Stop()
	err = s.core.RestoreState(rctx, ref, to, size, watched)
	c.known = false
	e := requestLog{User: dp, Action: "state-restore", Result: "ok", Ref: ref,
		Detail: fmt.Sprintf("part %s, %d MiB, in %s", to, size>>20, s.now().Sub(start).Round(time.Second))}
	switch {
	case errors.Is(err, errStateRefused):
		c.failed++
		e.Result, e.Detail = "failed", fmt.Sprintf("%s: try %d: %v", e.Detail, c.failed, err)
	case err != nil:
		e.Result, e.Detail = "retrying", e.Detail+": "+err.Error()
	default:
		c.failed = 0
	}
	slog.Warn("state restore", "dp", dp, "result", e.Result, "detail", e.Detail)
	s.log(e)
	return err
}

// BringBack makes sure that a core about to get its settings, with which Quark starts there, has the state it should:
// nil when it does. errStateRestoring: it is getting it, and its settings after that.
func (s *stateCopies) BringBack(ctx context.Context, dp string, ref actorRef) error {
	if marked, err := s.marked(ctx, dp); err != nil {
		return err
	} else if marked {
		return errClusterDeleting
	}
	c := s.cluster(dp)
	if !c.busy.TryLock() {
		// Whoever pushes the settings tries again. A core that needs them runs no Quark: a copy of it is of no use, and
		// may be waiting for a sandbox that is gone.
		c.stopCopying()
		return errStateBusy
	}
	behind, err := s.behind(ctx, dp, ref, c)
	if err != nil {
		if c.unasked.IsZero() {
			c.unasked = s.now()
		}
		since := s.now().Sub(c.unasked)
		c.busy.Unlock()
		if since < stateGiveWay {
			return fmt.Errorf("asking whether its state is behind: %w", err)
		}
		slog.Error("state copy: a core starts although it may be behind its copy", "dp", dp, "err", err)
		return nil
	}
	c.unasked = time.Time{}
	if !behind {
		c.busy.Unlock()
		return nil
	}
	s.jobs.Add(1)
	go func() { // apart from the caller, whose time may be short
		defer s.jobs.Done()
		ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), stateCopyTimeout)
		defer cancel()
		err := s.restore(ctx, dp, ref, c)
		c.busy.Unlock()
		s.settle(ctx, dp, err)
	}()
	return errStateRestoring
}

func (s *stateCopies) behind(ctx context.Context, dp string, ref actorRef, c *stateCopy) (bool, error) {
	c.known = false // the replica that copies may be another one
	if err := s.look(ctx, dp, c); err != nil {
		return false, err
	}
	if c.last == nil || c.failed >= stateRestoreTries {
		return false, nil
	}
	behind, err := s.core.StateBehind(ctx, ref, *c.last)
	if errors.Is(err, errStateUnsupported) {
		return false, nil
	}
	return behind, err
}

// Forget deletes the copy of a Cluster that is being deleted. The wait for
// a copy or restore of it to end ends with the context: a stuck copy must
// not hold the caller (and the sweep's tick) for good.
func (s *stateCopies) Forget(ctx context.Context, dp string) error {
	c := s.cluster(dp)
	if !lockCopy(ctx, c) {
		return ctx.Err()
	}
	defer c.busy.Unlock()
	return s.forgetCopy(ctx, dp, c)
}

// lockCopy takes c.busy, or false when ctx ends first.
func lockCopy(ctx context.Context, c *stateCopy) bool {
	for {
		if c.busy.TryLock() {
			return true
		}
		select {
		case <-ctx.Done():
			return false
		case <-time.After(10 * time.Millisecond):
		}
	}
}

// forgetCopy deletes the copy, without taking c's lock: callers hold it.
func (s *stateCopies) forgetCopy(ctx context.Context, dp string, c *stateCopy) error {
	c.known = false
	all, err := s.store.List(ctx, statePrefix(dp))
	if err != nil || len(all) == 0 {
		return err
	}
	keys := make([]string, len(all))
	for i, o := range all {
		keys[i] = o.key
	}
	return s.store.Delete(ctx, keys)
}

// afterPut re-reads the Cluster's entry after a Put landed: only a mark
// means a deletion on another replica has passed its list, so this copy
// removes itself again. A missing entry is a live Cluster made or changed
// by older code: the copy is kept, logged once per Cluster. A failed read
// removes nothing and is logged.
func (s *stateCopies) afterPut(ctx context.Context, dp string, c *stateCopy) (bool, error) {
	exists, marked, err := s.leases.Entry(ctx, dp)
	if err != nil {
		slog.Warn("state copy: reading its entry after storing a part", "dp", dp, "err", err)
		return false, nil
	}
	if marked {
		if err := s.forgetCopy(ctx, dp, c); err != nil {
			return false, err
		}
		return true, nil
	}
	if !exists && !c.noEntryLogged {
		c.noEntryLogged = true
		slog.Warn("state copy: no entry for a Cluster, keeping its copy", "dp", dp)
	}
	return false, nil
}

// marked stops giving a copy back: only the mark. A missing entry is a
// live Cluster made or changed by older code, and its copy is kept.
func (s *stateCopies) marked(ctx context.Context, dp string) (bool, error) {
	_, marked, err := s.leases.Entry(ctx, dp)
	return marked, err
}

// read is the parts one after the other, some of them opened ahead: a generation can have many small ones.
func (s *stateCopies) read(ctx context.Context, parts []stateObject) io.ReadCloser {
	type opened struct {
		body io.ReadCloser
		err  error
	}
	ctx, cancel := context.WithCancel(ctx)
	ahead := make(chan chan opened, stateAhead)
	go func() {
		defer close(ahead)
		for _, o := range parts {
			ch := make(chan opened, 1)
			select {
			case ahead <- ch:
			case <-ctx.Done():
				return
			}
			go func() {
				body, err := s.store.Get(ctx, o.key)
				ch <- opened{body, err}
			}()
		}
	}()
	pr, pw := io.Pipe()
	go func() {
		defer func() { // what was opened ahead of an early end
			cancel()
			for ch := range ahead {
				if o := <-ch; o.body != nil {
					o.body.Close()
				}
			}
		}()
		for ch := range ahead {
			o := <-ch
			if o.err == nil {
				_, o.err = io.Copy(pw, o.body)
				o.body.Close()
			}
			if o.err != nil {
				pw.CloseWithError(o.err)
				return
			}
		}
		pw.CloseWithError(ctx.Err()) // nil: the end
	}()
	return pr
}

// --- The core's side: workspace-pairing's /state-copy ---

func (p *ateProvisioner) stateCopy(ctx context.Context, ref actorRef, method string, q url.Values, size int64, body io.Reader) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, method,
		"http://"+upstreamHost(ref.atespace, ref.name, p.pairPort)+"/state-copy?"+q.Encode(), body)
	if err != nil {
		return nil, err
	}
	req.ContentLength = size
	// Not p.pair, whose timeout covers the body too. ctx has one.
	resp, err := (&http.Client{Transport: p.pair.Transport}).Do(req)
	if err != nil {
		return nil, err
	}
	switch resp.StatusCode {
	case http.StatusOK:
		return resp, nil
	case http.StatusNoContent:
		err = errStateNothing
	case http.StatusConflict:
		err = errStateBehind
	case http.StatusNotFound:
		err = errStateUnsupported
	case http.StatusInternalServerError:
		err = errStateRefused
	default:
		err = fmt.Errorf("state copy endpoint: HTTP %d", resp.StatusCode)
	}
	resp.Body.Close()
	return nil, err
}

func (p *ateProvisioner) StateBehind(ctx context.Context, ref actorRef, had statePart) (bool, error) {
	ctx, cancel := context.WithTimeout(ctx, 20*time.Second)
	defer cancel()
	resp, err := p.stateCopy(ctx, ref, http.MethodGet, url.Values{"had": {had.String()}, "check": {"1"}}, 0, nil)
	switch {
	case err == nil:
		resp.Body.Close()
		return false, errors.New("state copy endpoint: a part, but none was asked for")
	case errors.Is(err, errStateNothing):
		return false, nil
	case errors.Is(err, errStateBehind):
		return true, nil
	}
	return false, err
}

func (p *ateProvisioner) PackState(ctx context.Context, ref actorRef, had *statePart, next stateNext) (io.ReadCloser, statePart, error) {
	q := url.Values{}
	if had != nil {
		q.Set("had", had.String())
	}
	switch next {
	case stateWhole:
		q.Set("fresh", "1")
	case stateWholeEvenBehind:
		q.Set("fresh", "even-behind")
	}
	resp, err := p.stateCopy(ctx, ref, http.MethodGet, q, 0, nil)
	if err != nil {
		return nil, statePart{}, err
	}
	at, err := parseStatePart(resp.Header.Get("X-Quark-State-Part"))
	if err != nil {
		resp.Body.Close()
		return nil, statePart{}, fmt.Errorf("state copy endpoint: %w", err)
	}
	return resp.Body, at, nil
}

func (p *ateProvisioner) RestoreState(ctx context.Context, ref actorRef, to statePart, size int64, parts io.Reader) error {
	resp, err := p.stateCopy(ctx, ref, http.MethodPost, url.Values{"to": {to.String()}}, size, parts)
	if errors.Is(err, errStateNothing) {
		return nil // 204: done
	}
	if err != nil {
		return err
	}
	resp.Body.Close()
	return errors.New("state copy endpoint: HTTP 200 to a restore")
}
