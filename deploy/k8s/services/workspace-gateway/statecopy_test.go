package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

type fakeStateStore struct {
	mu   sync.Mutex
	objs map[string]string
	err  error
	// deleteErrOnce is returned by the next Delete, then cleared.
	deleteErrOnce error
}

func (f *fakeStateStore) List(_ context.Context, prefix string) ([]stateObject, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []stateObject
	for k, v := range f.objs {
		if strings.HasPrefix(k, prefix) {
			out = append(out, stateObject{k, int64(len(v))})
		}
	}
	return out, f.err
}

func (f *fakeStateStore) Get(_ context.Context, key string) (io.ReadCloser, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	v, ok := f.objs[key]
	if !ok {
		return nil, errors.New("no such key")
	}
	return io.NopCloser(strings.NewReader(v)), nil
}

func (f *fakeStateStore) Put(_ context.Context, key string, r io.Reader) (int64, error) {
	b, err := io.ReadAll(r)
	f.mu.Lock()
	defer f.mu.Unlock()
	if _, ok := f.objs[key]; ok {
		return 0, errStateExists
	}
	if err == nil {
		f.objs[key] = string(b)
	}
	return int64(len(b)), err
}

func (f *fakeStateStore) Delete(_ context.Context, keys []string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.deleteErrOnce != nil {
		err := f.deleteErrOnce
		f.deleteErrOnce = nil
		return err
	}
	for _, k := range keys {
		delete(f.objs, k)
	}
	return nil
}

func (f *fakeStateStore) keys() string {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []string
	for _, k := range slices.Sorted(maps.Keys(f.objs)) {
		if p, ok := stateKeyPart("dp_a", k); ok {
			out = append(out, p.String())
		}
	}
	return strings.Join(out, " ")
}

// fakeCore answers as quarkd state-copy does: it remembers the last part it packed.
type fakeCore struct {
	mu       sync.Mutex
	state    ateapi.ActorState
	at       statePart // the last part; zero: none
	changed  string    // what the next part holds; "": nothing changed
	restored []string
	refuses  bool
	calls    []string
	cut      bool // the next part is cut off
}

func (f *fakeCore) Actor(context.Context, actorRef) (*ateapi.Actor, error) {
	return &ateapi.Actor{Status: &ateapi.ActorStatus{State: f.state}}, nil
}

func (f *fakeCore) behind(had statePart) bool {
	return f.at.generation < had.generation || f.at.generation == had.generation && f.at.part < had.part
}

func (f *fakeCore) StateBehind(_ context.Context, _ actorRef, had statePart) (bool, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.calls = append(f.calls, "check "+had.String())
	return f.behind(had), nil
}

func (f *fakeCore) PackState(_ context.Context, _ actorRef, had *statePart, next stateNext) (io.ReadCloser, statePart, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	switch {
	case had != nil && next != stateWholeEvenBehind && f.behind(*had):
		return nil, statePart{}, errStateBehind
	case had == nil:
		f.at = statePart{f.at.generation + 1, 0}
	case next != stateChanges:
		f.at = statePart{max(f.at.generation, had.generation) + 1, 0}
	case f.changed == "":
		return nil, statePart{}, errStateNothing
	default:
		f.at = statePart{had.generation, had.part + 1}
	}
	var r io.Reader = strings.NewReader(f.changed)
	if f.cut {
		r, f.cut = io.MultiReader(r, &failingReader{}), false
	}
	f.changed = ""
	return io.NopCloser(r), f.at, nil
}

type failingReader struct{}

func (*failingReader) Read([]byte) (int, error) { return 0, io.ErrUnexpectedEOF }

func (f *fakeCore) RestoreState(_ context.Context, _ actorRef, to statePart, size int64, parts io.Reader) error {
	b, err := io.ReadAll(parts)
	if err != nil || int64(len(b)) != size {
		return fmt.Errorf("%d bytes, not %d: %w", len(b), size, err)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.restored = append(f.restored, to.String()+" "+string(b))
	if f.refuses {
		return errStateRefused
	}
	f.at = to
	return nil
}

type stateRig struct {
	*stateCopies
	store    *fakeStateStore
	core     *fakeCore
	leased   bool
	at       time.Time
	settings int
	held     bool
	// The cluster's entry as Entry reads it: exists by default.
	entryExists bool
	entryMarked bool
	entryErr    error
}

func (r *stateRig) Lease(context.Context, string, time.Time) (bool, error) { return r.leased, nil }
func (r *stateRig) Release(context.Context, string) error                  { return nil }
func (r *stateRig) Entry(context.Context, string) (bool, bool, error) {
	return r.entryExists, r.entryMarked, r.entryErr
}
func (r *stateRig) Workspaces(context.Context) ([]idleWorkspace, error) {
	return []idleWorkspace{{User: "dp_a", Ref: clusterRef("dp_a"), Cluster: true}, {User: "someone"}}, nil
}

func newStateRig() *stateRig {
	r := &stateRig{store: &fakeStateStore{objs: map[string]string{}}, leased: true, at: time.Unix(1_800_000_000, 0), entryExists: true,
		core: &fakeCore{state: ateapi.ActorState_ACTOR_STATE_RUNNING}}
	r.stateCopies = newStateCopies(r.store, r.core, r)
	r.now = func() time.Time { return r.at }
	r.stateCopies.restored = func(context.Context, string) error { r.settings++; return nil }
	return r
}

// look is one tick, after change.
func (r *stateRig) look(change string) {
	r.core.changed = change
	r.at = r.at.Add(stateCopySlowest)
	r.held = r.tick(context.Background(), r.held)
	r.jobs.Wait()
}

func TestStateCopyKeepsWhatChanged(t *testing.T) {
	r := newStateRig()
	r.look("all")
	r.look("b")
	r.look("")
	r.look("c")
	if got := r.store.keys(); got != "1.0 1.1 1.2" {
		t.Fatalf("parts: %s", got)
	}
	// One that is cut off is not stored, and asked for again.
	r.core.cut = true
	r.look("d")
	if got := r.store.keys(); got != "1.0 1.1 1.2" {
		t.Fatalf("after a cut: %s", got)
	}
	r.look("d")
	if got := r.store.keys(); got != "1.0 1.1 1.2 1.3" {
		t.Fatalf("after another try: %s", got)
	}
	// Asleep: nothing is asked, which would wake it. Without the lease: neither.
	r.core.state = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	r.look("e")
	r.core.state, r.leased = ateapi.ActorState_ACTOR_STATE_RUNNING, false
	r.look("e")
	if got := r.store.keys(); got != "1.0 1.1 1.2 1.3" {
		t.Fatalf("asleep: %s", got)
	}
}

func TestStateCopyStartsOver(t *testing.T) {
	r := newStateRig()
	r.look("all")
	for gen := 2; gen <= 4; gen++ {
		r.look(strings.Repeat("x", stateMinGrowth+1))
		r.look("all")
	}
	if got := r.store.keys(); got != "3.0 3.1 4.0" {
		t.Fatalf("the last two generations: %s", got)
	}
}

// A core that went back just when a new generation is due is restored first, not copied as it is.
func TestStateCopyRestoresBeforeItStartsOver(t *testing.T) {
	r := newStateRig()
	r.look("all")
	snapshot := r.core.at
	r.look(strings.Repeat("x", stateMinGrowth+1))
	r.core.at = snapshot
	r.look("old")
	if len(r.core.restored) != 1 || r.store.keys() != "1.0 1.1" {
		t.Fatalf("%d restores, parts %s", len(r.core.restored), r.store.keys())
	}
}

func TestStateCopyRestoresACoreThatWentBack(t *testing.T) {
	r := newStateRig()
	for i := range 20 {
		r.look(string(rune('a' + i)))
	}
	r.core.at = statePart{1, 3} // its snapshot
	r.look("newer than the snapshot, and thrown away")
	if want := []string{"1.19 abcdefghijklmnopqrst"}; !slices.Equal(r.core.restored, want) || r.settings != 1 {
		t.Fatalf("restored %q, settings %d", r.core.restored, r.settings)
	}
	r.look("u")
	if got := r.store.keys(); !strings.HasSuffix(got, "1.19 1.20") {
		t.Fatalf("goes on after: %s", got)
	}
	// A home that lost everything.
	r.core.at = statePart{}
	r.look("")
	if len(r.core.restored) != 2 {
		t.Fatalf("restored %q", r.core.restored)
	}
}

func TestStateCopyGivesUpOnACopyTheCoreRefuses(t *testing.T) {
	r := newStateRig()
	r.look("all")
	r.look("b")
	r.core.at, r.core.refuses = statePart{}, true
	for range stateRestoreTries {
		r.look("old")
	}
	r.look("old")
	if len(r.core.restored) != stateRestoreTries || r.store.keys() != "1.0 1.1 2.0" {
		t.Fatalf("%d tries, parts %s", len(r.core.restored), r.store.keys())
	}
	// What it refused is nowhere else: kept, however many generations follow.
	r.core.refuses = false
	for range 3 {
		r.look(strings.Repeat("x", stateMinGrowth+1))
		r.look("all")
	}
	if got := r.store.keys(); got != "1.0 1.1 4.0 4.1 5.0" {
		t.Fatalf("after more generations: %s", got)
	}
}

func TestBringBackBeforeTheSettings(t *testing.T) {
	r, ctx, ref := newStateRig(), context.Background(), clusterRef("dp_a")
	if err := r.BringBack(ctx, "dp_a", ref); err != nil || len(r.core.calls) != 0 {
		t.Fatalf("a new core: %v, asked %q", err, r.core.calls)
	}
	r.look("all")
	if err := r.BringBack(ctx, "dp_a", ref); err != nil {
		t.Fatalf("not behind: %v", err)
	}
	r.core.at = statePart{}
	if err := r.BringBack(ctx, "dp_a", ref); !errors.Is(err, errStateRestoring) {
		t.Fatalf("behind: %v", err)
	}
	r.jobs.Wait()
	if len(r.core.restored) != 1 || r.settings != 1 {
		t.Fatalf("restored %q, settings %d", r.core.restored, r.settings)
	}
	// While the bucket is out of reach it waits, but not for ever.
	r.store.err = errors.New("no route")
	if err := r.BringBack(ctx, "dp_a", ref); err == nil {
		t.Fatal("went on without knowing")
	}
	r.at = r.at.Add(stateGiveWay)
	if err := r.BringBack(ctx, "dp_a", ref); err != nil {
		t.Fatalf("still waiting: %v", err)
	}
	r.store.err = nil
	// A copy that runs is ended: the core it is of may be gone.
	stopped := false
	c := r.cluster("dp_a")
	c.busy.Lock()
	c.copying(func() { stopped = true })
	if err := r.BringBack(ctx, "dp_a", ref); !errors.Is(err, errStateBusy) || !stopped {
		t.Fatalf("busy: %v, stopped %v", err, stopped)
	}
	c.copying(nil)
	c.busy.Unlock()
	if err := r.Forget(ctx, "dp_a"); err != nil || r.store.keys() != "" {
		t.Fatalf("forget: %v, %s", err, r.store.keys())
	}
}

func TestStateCopyReadsOnlyAWholeGeneration(t *testing.T) {
	r := newStateRig()
	for _, k := range []statePart{{1, 0}, {1, 1}, {2, 0}, {2, 1}, {2, 3}} {
		r.store.objs[k.key("dp_a")] = k.String() + ";"
	}
	r.store.objs["state/dp_a/junk"] = "x"
	r.store.objs[statePart{9, 0}.key("dp_ab")] = "x"
	parts, err := r.latest(context.Background(), "dp_a")
	if err != nil {
		t.Fatal(err)
	}
	b, err := io.ReadAll(r.read(context.Background(), parts))
	if err != nil || string(b) != "2.0;2.1;" {
		t.Fatalf("%q %v", b, err)
	}
	delete(r.store.objs, statePart{2, 1}.key("dp_a"))
	if _, err := io.ReadAll(r.read(context.Background(), parts)); err == nil {
		t.Fatal("a missing part went unnoticed")
	}
}

func TestStateCopyEndpoint(t *testing.T) {
	var asked, body string
	code := http.StatusOK
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked = r.Method + " " + r.URL.RawQuery
		b, _ := io.ReadAll(r.Body)
		body = string(b)
		w.Header().Set("X-Quark-State-Part", "3.4")
		w.WriteHeader(code)
		if code == http.StatusOK {
			_, _ = w.Write([]byte("part"))
		}
	}))
	defer srv.Close()
	u, _ := url.Parse(srv.URL)
	p := &ateProvisioner{pairPort: 8081, pair: &http.Client{Transport: &http.Transport{Proxy: http.ProxyURL(u)}}}
	ctx, ref := context.Background(), clusterRef("dp_a")
	r, at, err := p.PackState(ctx, ref, &statePart{3, 3}, stateWhole)
	if err != nil || at != (statePart{3, 4}) || asked != "GET fresh=1&had=3.3" {
		t.Fatalf("%v %v %q", err, at, asked)
	}
	if b, _ := io.ReadAll(r); string(b) != "part" {
		t.Fatalf("body %q", b)
	}
	for c, want := range map[int]error{204: errStateNothing, 409: errStateBehind, 404: errStateUnsupported, 500: errStateRefused} {
		code = c
		if _, _, err := p.PackState(ctx, ref, nil, stateChanges); !errors.Is(err, want) {
			t.Fatalf("%d: %v", c, err)
		}
	}
	code = http.StatusConflict
	if behind, err := p.StateBehind(ctx, ref, statePart{3, 3}); err != nil || !behind || asked != "GET check=1&had=3.3" {
		t.Fatalf("%v %v %q", behind, err, asked)
	}
	code = http.StatusNoContent
	if behind, err := p.StateBehind(ctx, ref, statePart{3, 3}); err != nil || behind {
		t.Fatalf("%v %v", behind, err)
	}
	if err := p.RestoreState(ctx, ref, statePart{3, 4}, 5, bytes.NewReader([]byte("parts"))); err != nil || asked != "POST to=3.4" || body != "parts" {
		t.Fatalf("%v %q %q", err, asked, body)
	}
}

func TestStateCopyAfterPutRemovesAMarkedCopy(t *testing.T) {
	r := newStateRig()
	r.entryMarked = true
	r.look("all")
	if len(r.store.objs) != 0 {
		t.Fatalf("copy kept for a marked Cluster: %v", r.store.objs)
	}
}

func TestStateCopyBringsNothingBackToAMarkedCluster(t *testing.T) {
	r := newStateRig()
	r.entryMarked = true
	if err := r.BringBack(context.Background(), "dp_a", clusterRef("dp_a")); !errors.Is(err, errClusterDeleting) {
		t.Fatalf("BringBack: %v", err)
	}
}

func TestStateCopyKeepsCopyWithoutAnEntry(t *testing.T) {
	r := newStateRig()
	r.entryExists = false // a live Cluster made by older code: no entry
	r.look("all")
	if got := r.store.keys(); got != "1.0" {
		t.Fatalf("parts without an entry: %s, want 1.0", got)
	}
	r.look("more")
	if got := r.store.keys(); got != "1.0 1.1" {
		t.Fatalf("parts without an entry: %s, want 1.0 1.1", got)
	}
}

func TestBringBackGoesOnWithoutAnEntry(t *testing.T) {
	r := newStateRig()
	r.entryExists = false
	if err := r.BringBack(context.Background(), "dp_a", clusterRef("dp_a")); errors.Is(err, errClusterDeleting) {
		t.Fatalf("BringBack refused a Cluster without an entry: %v", err)
	}
}

func TestRestoreGoesOnWithoutAnEntry(t *testing.T) {
	r := newStateRig()
	r.entryExists = false // a live Cluster made by older code: no entry
	r.look("all")
	r.core.at = statePart{} // behind: gets its copy back
	r.look("")
	if len(r.core.restored) != 1 {
		t.Fatalf("restored %q, want the copy given back", r.core.restored)
	}
	// Marked: nothing is given back.
	r2 := newStateRig()
	r2.entryMarked = true
	r2.look("all")
	r2.core.at = statePart{}
	r2.look("")
	if len(r2.core.restored) != 0 {
		t.Fatalf("restored %q to a marked Cluster", r2.core.restored)
	}
}
