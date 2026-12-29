package main

import (
	"context"
	"errors"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// fakeWaker: Resume blocks until release is closed (if set), then makes the actor RUNNING unless resumeErr.
type fakeWaker struct {
	mu        sync.Mutex
	state     ateapi.ActorState
	stateErr  error
	resumeErr error
	release   chan struct{}
	states    int
	resumes   int
	done      chan struct{} // gets a value after every Resume
}

func newFakeWaker(st ateapi.ActorState) *fakeWaker {
	return &fakeWaker{state: st, done: make(chan struct{}, 8)}
}

func (f *fakeWaker) ActorState(context.Context, actorRef) (ateapi.ActorState, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.states++
	return f.state, f.stateErr
}

func (f *fakeWaker) Resume(context.Context, actorRef) error {
	f.mu.Lock()
	f.resumes++
	rel := f.release
	f.mu.Unlock()
	if rel != nil {
		<-rel
	}
	f.mu.Lock()
	if f.resumeErr == nil {
		f.state = ateapi.ActorState_ACTOR_STATE_RUNNING
	}
	err := f.resumeErr
	f.mu.Unlock()
	f.done <- struct{}{}
	return err
}

// failedWake waits for g to note a failed Resume, which it does just after the fake's done says it returned.
func failedWake(t *testing.T, g *gateway) wake {
	t.Helper()
	for range 500 {
		g.mu.Lock()
		w := g.wakes[testRef]
		g.mu.Unlock()
		if !w.ended.IsZero() {
			break
		}
		time.Sleep(2 * time.Millisecond)
	}
	ok, w := g.awake(context.Background(), testRef)
	if ok || w.err == nil {
		t.Fatalf("want a failed wake, got ok=%v %+v", ok, w)
	}
	return w
}

func (f *fakeWaker) counts() (states, resumes int) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.states, f.resumes
}

var testRef = actorRef{atespace: "u-jesse", name: "workspace"}

func wakingGateway(w actorWaker) *gateway {
	g := newGateway("X-Forwarded-Email", newMemRegistry(nil), &fakeProv{}, 8080, nil)
	g.waker = w
	return g
}

func TestAwakeRunningIsCached(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_RUNNING)
	g := wakingGateway(f)
	for range 3 {
		if ok, _ := g.awake(context.Background(), testRef); !ok {
			t.Fatal("running actor should be proxied")
		}
	}
	if states, resumes := f.counts(); states != 1 || resumes != 0 {
		t.Fatalf("want 1 state check and no resume, got %d and %d", states, resumes)
	}
}

func TestAwakeSuspendedResumesOnceThenProxies(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.release = make(chan struct{})
	g := wakingGateway(f)
	for range 3 { // a page reload and Quark's fetches while the resume runs
		if ok, w := g.awake(context.Background(), testRef); ok || w.started.IsZero() || w.err != nil {
			t.Fatalf("suspended actor: want a wake in progress, got ok=%v %+v", ok, w)
		}
	}
	close(f.release)
	<-f.done
	if ok, _ := g.awake(context.Background(), testRef); !ok {
		t.Fatal("after the resume the actor should be proxied")
	}
	if _, resumes := f.counts(); resumes != 1 {
		t.Fatalf("want exactly one resume, got %d", resumes)
	}
}

func TestAwakeFailedResumeShowsErrorAndBacksOff(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.resumeErr = errors.New("rpc error: code = ResourceExhausted desc = no worker has room")
	g := wakingGateway(f)
	g.awake(context.Background(), testRef)
	<-f.done
	w := failedWake(t, g)
	if !strings.Contains(shortErr(w.err), "no worker has room") {
		t.Fatalf("want the failure shown, got %+v", w)
	}
	if _, resumes := f.counts(); resumes != 1 {
		t.Fatalf("within the backoff: want 1 resume, got %d", resumes)
	}
	// Once the backoff has passed, the next request tries again.
	g.mu.Lock()
	w = g.wakes[testRef]
	w.ended = time.Now().Add(-wakeBackoff)
	g.wakes[testRef] = w
	g.mu.Unlock()
	g.awake(context.Background(), testRef)
	<-f.done
	if _, resumes := f.counts(); resumes != 2 {
		t.Fatalf("after the backoff: want 2 resumes, got %d", resumes)
	}
}

func TestAwakeFallsBackToProxying(t *testing.T) {
	for name, f := range map[string]*fakeWaker{
		"state check fails": {stateErr: errors.New("ate api down")},
		"crashed":           {state: ateapi.ActorState_ACTOR_STATE_CRASHED}, // the dialer reverts it
	} {
		if ok, _ := wakingGateway(f).awake(context.Background(), testRef); !ok {
			t.Errorf("%s: want proxied as before", name)
		}
		if _, resumes := f.counts(); resumes != 0 {
			t.Errorf("%s: want no resume, got %d", name, resumes)
		}
	}
	if ok, _ := wakingGateway(nil).awake(context.Background(), testRef); !ok {
		t.Error("no waker: want proxied")
	}
}

func TestNotReadyPageOrStatus(t *testing.T) {
	wk := wake{started: time.Now().Add(-12 * time.Second)}
	nav := httptest.NewRequest(http.MethodGet, "/", nil)
	nav.Header.Set("Sec-Fetch-Mode", "navigate")
	rec := httptest.NewRecorder()
	notReady(rec, nav, wk)
	body := rec.Body.String()
	if rec.Code != http.StatusServiceUnavailable || rec.Header().Get("Retry-After") != wakeRetry ||
		!strings.Contains(body, `http-equiv="refresh"`) || !strings.Contains(body, "Waking up your workspace") ||
		!strings.Contains(body, "started 12s ago") {
		t.Fatalf("navigation: got %d %q", rec.Code, body)
	}

	fetch := httptest.NewRequest(http.MethodGet, "/.well-known/quark/environment", nil)
	fetch.Header.Set("Sec-Fetch-Mode", "cors")
	rec = httptest.NewRecorder()
	notReady(rec, fetch, wake{started: time.Now(), err: errors.New("pool full")})
	if rec.Code != http.StatusServiceUnavailable || rec.Header().Get("Retry-After") != wakeRetry ||
		strings.Contains(rec.Body.String(), "<html") {
		t.Fatalf("fetch: want a plain 503, got %d %q", rec.Code, rec.Body.String())
	}

	rec = httptest.NewRecorder()
	notReady(rec, nav, wake{started: time.Now(), err: errors.New("rpc error: code = Unavailable desc = pool full")})
	if b := rec.Body.String(); !strings.Contains(b, "Retrying") || !strings.Contains(b, "(pool full)") {
		t.Fatalf("failed wake: want the reason on the page, got %q", b)
	}
}

func TestWantsPage(t *testing.T) {
	cases := []struct {
		method, mode, accept string
		want                 bool
	}{
		{http.MethodGet, "navigate", "", true},
		{http.MethodGet, "cors", "text/html", false}, // fetch() from Quark's page
		{http.MethodGet, "websocket", "", false},
		{http.MethodGet, "", "text/html,application/xhtml+xml", true}, // browser without Sec-Fetch-*
		{http.MethodGet, "", "application/json", false},
		{http.MethodPost, "navigate", "text/html", false},
	}
	for _, c := range cases {
		r := httptest.NewRequest(c.method, "/", nil)
		if c.mode != "" {
			r.Header.Set("Sec-Fetch-Mode", c.mode)
		}
		if c.accept != "" {
			r.Header.Set("Accept", c.accept)
		}
		if got := wantsPage(r); got != c.want {
			t.Errorf("%s mode=%q accept=%q: got %v", c.method, c.mode, c.accept, got)
		}
	}
}

// A bare 504 from the router reaches a browser page load as the status page; Quark's fetches still see the 504.
func TestBareUpstream5xxBecomesStatusPage(t *testing.T) {
	srv := &http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusGatewayTimeout)
	})}
	fr := startFakeRouter(t, func(c net.Conn) { _ = srv.Serve(&oneConnListener{c: c, done: make(chan struct{})}) })
	g := newGateway("X-Forwarded-Email", newMemRegistry(map[string]string{"admin@example.com": "jesse"}), &fakeProv{}, 8080, fr.dialer)
	gw := httptest.NewServer(g)
	t.Cleanup(gw.Close)
	hdr := map[string]string{"X-Forwarded-Email": "admin@example.com", "Cookie": noticeCookie + "=" + noticeVersion}

	hdr["Sec-Fetch-Mode"] = "navigate"
	resp, body := get(t, gw.URL+"/draft/1", hdr)
	if resp.StatusCode != http.StatusServiceUnavailable || !strings.Contains(body, "Your workspace is not answering") ||
		!strings.Contains(body, ">504<") || resp.Header.Get("Retry-After") != wakeRetry {
		t.Fatalf("navigation: got %d %q", resp.StatusCode, body)
	}

	hdr["Sec-Fetch-Mode"] = "cors"
	if resp, _ := get(t, gw.URL+"/api/x", hdr); resp.StatusCode != http.StatusGatewayTimeout {
		t.Fatalf("fetch: want the 504 passed through, got %d", resp.StatusCode)
	}
}

func TestFullClusterWakeShowsAsAFailure(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.resumeErr = status.Error(codes.ResourceExhausted, "no worker has room for the actor")
	g := wakingGateway(f)
	g.awake(context.Background(), testRef)
	<-f.done
	w := failedWake(t, g)
	rec := httptest.NewRecorder()
	wakingPage(rec, w)
	body := rec.Body.String()
	if !strings.Contains(body, `<h1 id="h">Quark can't wake yet</h1>`) || !strings.Contains(body, "no room for it right now") {
		t.Fatalf("want the page to say it can't wake and why, got %q", body)
	}
	if !strings.Contains(rec.Header().Get(wakeHeaderErr), "no room") {
		t.Fatalf("want %s for the page's polls, got %q", wakeHeaderErr, rec.Header().Get(wakeHeaderErr))
	}
	if p := g.wakeFailure(testRef); !strings.Contains(p, "other runtimes are awake") {
		t.Fatalf("want the failure for the fleet, got %q", p)
	}
	if _, since, noRoom := g.wakeFailureDetail(testRef); !noRoom || since.IsZero() {
		t.Fatalf("want no room, since a time; got %v %v", noRoom, since)
	}
	// A wake that didn't fail says nothing.
	rec = httptest.NewRecorder()
	wakingPage(rec, wake{})
	if !strings.Contains(rec.Body.String(), `<h1 id="h">Waking Quark</h1>`) || rec.Header().Get(wakeHeaderErr) != "" {
		t.Fatal("want no failure shown")
	}
}

// A core that found no room is woken by the idle controller later; any other failure, and any other actor, is not.
func TestACoreWithoutRoomKeepsWaking(t *testing.T) {
	full := status.Error(codes.ResourceExhausted, "no worker has room for the actor")
	for _, tc := range []struct {
		name string
		ref  actorRef
		err  error
		want string
	}{
		{"a core without room", clusterRef("dp_abc"), full, "dp_abc"},
		{"a core that failed otherwise", clusterRef("dp_abc"), status.Error(codes.Internal, "broken"), ""},
		{"no core", testRef, full, ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
			f.resumeErr = tc.err
			g := wakingGateway(f)
			kept := make(chan string, 1)
			g.retryWake = func(_ context.Context, dp string, _ time.Time) error { kept <- dp; return nil }
			g.resume(tc.ref)
			got := ""
			select {
			case got = <-kept:
			case <-time.After(100 * time.Millisecond):
			}
			if got != tc.want {
				t.Fatalf("kept waking %q, want %q", got, tc.want)
			}
		})
	}
}

func TestMarkedClusterAsleepIsNotWoken(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	g := wakingGateway(f)
	g.deleting = func(context.Context, string) (bool, error) { return true, nil }
	core := clusterRef("dp_abc")
	if ok, _, _ := g.check(context.Background(), core, true); ok {
		t.Fatal("a marked, asleep Cluster was proxied")
	}
	deadline := time.Now().Add(5 * time.Second)
	for {
		g.mu.Lock()
		w := g.wakes[core]
		g.mu.Unlock()
		if w.deleting || time.Now().After(deadline) {
			break
		}
		time.Sleep(time.Millisecond)
	}
	g.mu.Lock()
	deleting := g.wakes[core].deleting
	g.mu.Unlock()
	if !deleting {
		t.Fatal("no deleting wake recorded")
	}
	if _, resumes := f.counts(); resumes != 0 {
		t.Fatalf("%d resumes, want none", resumes)
	}
}

func TestMarkedClusterCrashedIsNotWoken(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED)
	g := wakingGateway(f)
	g.deleting = func(context.Context, string) (bool, error) { return true, nil }
	ok, _, w := g.check(context.Background(), clusterRef("dp_abc"), true)
	if ok || !w.deleting {
		t.Fatalf("ok=%v %+v, want a deleting wake", ok, w)
	}
	if _, resumes := f.counts(); resumes != 0 {
		t.Fatalf("%d resumes, want none", resumes)
	}
}

func TestMarkedClusterFailedReadTriedAgainAfterBackoff(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	g := wakingGateway(f)
	var reads atomic.Int32
	g.deleting = func(context.Context, string) (bool, error) {
		reads.Add(1)
		return false, errors.New("entry read failed")
	}
	core := clusterRef("dp_abc")
	g.resume(core)
	if _, resumes := f.counts(); resumes != 0 {
		t.Fatalf("%d resumes, want none", resumes)
	}
	g.mu.Lock()
	w := g.wakes[core]
	g.mu.Unlock()
	if w.ended.IsZero() || w.err == nil {
		t.Fatalf("no failed wake recorded: %+v", w)
	}
	// Before wakeBackoff, check starts no new wake; after it, it tries again.
	if ok, _ := g.awake(context.Background(), core); ok {
		t.Fatal("a failed wake was proxied")
	}
	if n := reads.Load(); n != 1 {
		t.Fatalf("entry read %d times before backoff, want 1", n)
	}
	g.mu.Lock()
	w = g.wakes[core]
	w.ended = time.Now().Add(-wakeBackoff)
	g.wakes[core] = w
	g.mu.Unlock()
	if ok, _ := g.awake(context.Background(), core); ok {
		t.Fatal("a retried wake was proxied")
	}
	deadline := time.Now().Add(5 * time.Second)
	for reads.Load() < 2 && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	if n := reads.Load(); n != 2 {
		t.Fatalf("entry read %d times after backoff, want 2", n)
	}
	if _, resumes := f.counts(); resumes != 0 {
		t.Fatalf("%d resumes, want none", resumes)
	}
}

func TestPersonalWorkspaceIsNotGated(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	g := wakingGateway(f)
	g.deleting = func(context.Context, string) (bool, error) { return true, nil }
	if ok, _ := g.awake(context.Background(), testRef); ok {
		t.Fatal("a suspended personal workspace should wake")
	}
	<-f.done
	if _, resumes := f.counts(); resumes != 1 {
		t.Fatalf("%d resumes, want 1", resumes)
	}
}

func TestUnmarkedClusterWakesAsBefore(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	g := wakingGateway(f)
	g.deleting = func(context.Context, string) (bool, error) { return false, nil }
	if ok, _ := g.awake(context.Background(), clusterRef("dp_abc")); ok {
		t.Fatal("a suspended Cluster should wake")
	}
	<-f.done
	if _, resumes := f.counts(); resumes != 1 {
		t.Fatalf("%d resumes, want 1", resumes)
	}
}

func TestResumeReadFailureIsAFailedWake(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	g := wakingGateway(f)
	var reads atomic.Int32
	g.deleting = func(context.Context, string) (bool, error) {
		reads.Add(1)
		return false, errors.New("entry read failed")
	}
	g.resume(clusterRef("dp_abc"))
	if _, resumes := f.counts(); resumes != 0 {
		t.Fatalf("%d resumes, want none", resumes)
	}
	g.mu.Lock()
	w := g.wakes[clusterRef("dp_abc")]
	g.mu.Unlock()
	if w.ended.IsZero() || w.err == nil {
		t.Fatalf("no failed wake recorded: %+v", w)
	}
	if n := reads.Load(); n != 1 {
		t.Fatalf("entry read %d times, want one per wake", n)
	}
}

// entryReadWaker answers CRASHED for a Cluster's core and RUNNING for any
// other actor, so a held entry read can be timed against another workspace.
type entryReadWaker struct {
	mu      sync.Mutex
	resumes int
}

func (f *entryReadWaker) ActorState(_ context.Context, ref actorRef) (ateapi.ActorState, error) {
	if _, ok := dataPlaneOf(ref); ok {
		return ateapi.ActorState_ACTOR_STATE_CRASHED, nil
	}
	return ateapi.ActorState_ACTOR_STATE_RUNNING, nil
}

func (f *entryReadWaker) Resume(_ context.Context, _ actorRef) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.resumes++
	return nil
}

func TestCheckDoesNotHoldLockDuringEntryRead(t *testing.T) {
	f := &entryReadWaker{}
	g := wakingGateway(f)
	entered := make(chan struct{})
	release := make(chan struct{})
	var once sync.Once
	g.deleting = func(context.Context, string) (bool, error) {
		once.Do(func() { close(entered) })
		<-release
		return true, nil
	}
	core := clusterRef("dp_abc")
	done := make(chan struct{})
	go func() {
		defer close(done)
		ok, _, w := g.check(context.Background(), core, true)
		if ok || !w.deleting {
			t.Errorf("core: ok=%v %+v, want a deleting wake", ok, w)
		}
	}()
	<-entered // the entry read is held, as a slow database would hold it
	defer func() {
		select {
		case <-release:
		default:
			close(release)
		}
		<-done
	}()
	other := make(chan struct{})
	go func() {
		defer close(other)
		if ok, _ := g.awake(context.Background(), testRef); !ok {
			t.Error("another workspace was not answered")
		}
	}()
	select {
	case <-other:
	case <-time.After(2 * time.Second):
		t.Fatal("a running workspace waited on the entry read: g.mu was held")
	}
}

func TestMarkedFunctionUsesEntry(t *testing.T) {
	f := newClusterFixture(t, 200)
	f.keys.seen["dp_abc"] = false // no entry: a Cluster made by older code
	if marked, err := f.c.marked(context.Background(), "dp_abc"); err != nil || marked {
		t.Fatalf("no entry: marked=%v err=%v, want false", marked, err)
	}
	if err := f.keys.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if marked, err := f.c.marked(context.Background(), "dp_abc"); err != nil || !marked {
		t.Fatalf("marked: marked=%v err=%v, want true", marked, err)
	}
	if err := f.keys.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if marked, err := f.c.marked(context.Background(), "dp_abc"); err != nil || !marked {
		t.Fatalf("tombstone: marked=%v err=%v, want true", marked, err)
	}
}

func TestMarkedFunctionGatesWakes(t *testing.T) {
	for _, state := range []ateapi.ActorState{
		ateapi.ActorState_ACTOR_STATE_SUSPENDED, ateapi.ActorState_ACTOR_STATE_CRASHED,
	} {
		f := newClusterFixture(t, 200)
		w := newFakeWaker(state)
		f.c.g.waker = w
		f.c.g.deleting = f.c.marked
		f.keys.seen["dp_abc"] = false // no entry: a Cluster made by older code
		// No entry: a Cluster made by older code still wakes (a crashed one
		// is proxied, and the dialer reverts it; an asleep one resumes).
		if ok, _ := f.c.g.awake(context.Background(), clusterRef("dp_abc")); ok && state == ateapi.ActorState_ACTOR_STATE_SUSPENDED {
			t.Fatalf("%v without an entry: proxied without a wake", state)
		}
		if state == ateapi.ActorState_ACTOR_STATE_SUSPENDED {
			<-w.done
			if _, resumes := w.counts(); resumes != 1 {
				t.Fatalf("%v without an entry: %d resumes, want 1", state, resumes)
			}
		} else if _, resumes := w.counts(); resumes != 0 {
			t.Fatalf("%v without an entry: %d resumes, want none (the dialer reverts it)", state, resumes)
		}
		// Marked: nothing is resumed. Wait for the first resume to finish
		// clearing its wake before resetting the maps.
		deadline := time.Now().Add(5 * time.Second)
		for {
			f.c.g.mu.Lock()
			_, pending := f.c.g.wakes[clusterRef("dp_abc")]
			f.c.g.mu.Unlock()
			if !pending || time.Now().After(deadline) {
				break
			}
			time.Sleep(time.Millisecond)
		}
		w.mu.Lock()
		w.state = state
		w.mu.Unlock()
		f.c.g.wakes = map[actorRef]wake{}
		f.c.g.running = map[actorRef]time.Time{}
		if err := f.keys.MarkDeleting(context.Background(), "dp_abc"); err != nil {
			t.Fatal(err)
		}
		ok, _, wk := f.c.g.check(context.Background(), clusterRef("dp_abc"), true)
		if ok {
			t.Fatalf("%v marked: proxied, want held", state)
		}
		if state == ateapi.ActorState_ACTOR_STATE_SUSPENDED {
			deadline := time.Now().Add(5 * time.Second)
			for {
				f.c.g.mu.Lock()
				wk = f.c.g.wakes[clusterRef("dp_abc")]
				f.c.g.mu.Unlock()
				if wk.deleting || time.Now().After(deadline) {
					break
				}
				time.Sleep(time.Millisecond)
			}
		}
		if !wk.deleting {
			t.Fatalf("%v marked: %+v, want a deleting wake", state, wk)
		}
		want := 0
		if state == ateapi.ActorState_ACTOR_STATE_SUSPENDED {
			want = 1
		}
		if _, resumes := w.counts(); resumes != want {
			t.Fatalf("%v marked: %d resumes, want still %d", state, resumes, want)
		}
	}
}

func TestWaitAwakeReturnsAtOnceWhenDeleting(t *testing.T) {
	f := newClusterFixture(t, 200)
	w := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = w
	f.c.g.deleting = func(context.Context, string) (bool, error) { return true, nil }
	start := time.Now()
	wk, ok := f.c.waitAwake(context.Background(), "dp_abc", clusterRef("dp_abc"), 30*time.Second, wake{})
	if ok || !wk.deleting {
		t.Fatalf("ok=%v %+v, want a deleting wake", ok, wk)
	}
	if elapsed := time.Since(start); elapsed > 5*time.Second {
		t.Fatalf("waitAwake took %v, want well before the 30s limit", elapsed)
	}
}

func TestCrashedCoreEntryReadFailureIsNotProxied(t *testing.T) {
	f := newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED)
	g := wakingGateway(f)
	g.deleting = func(context.Context, string) (bool, error) { return false, errors.New("entry read failed") }
	ok, _, w := g.check(context.Background(), clusterRef("dp_abc"), true)
	if ok || w.err == nil {
		t.Fatalf("ok=%v %+v, want a failed wake, not a proxy", ok, w)
	}
	if _, resumes := f.counts(); resumes != 0 {
		t.Fatalf("%d resumes, want none", resumes)
	}
}

func TestWakeRequestWithoutAnEntryAndMarked(t *testing.T) {
	// Without an entry (a Cluster made by older code): 202 and one resume.
	f := newClusterFixture(t, 200)
	w := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = w
	f.c.g.deleting = f.c.marked
	f.keys.seen["dp_abc"] = false
	if r := f.do("POST", "/_clusters/dp_abc/wake", "svc-token", ""); r.Code != http.StatusAccepted {
		t.Fatalf("no entry: %d %s", r.Code, r.Body)
	}
	<-w.done
	if _, resumes := w.counts(); resumes != 1 {
		t.Fatalf("no entry: %d resumes, want 1", resumes)
	}
	// Marked: 409 deleting and no resume.
	f2 := newClusterFixture(t, 200)
	w2 := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f2.c.g.waker = w2
	f2.c.g.deleting = f2.c.marked
	if err := f2.keys.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if r := f2.do("POST", "/_clusters/dp_abc/wake", "svc-token", ""); r.Code != http.StatusConflict ||
		!strings.Contains(r.Body.String(), `"code":"deleting"`) {
		t.Fatalf("marked: %d %s", r.Code, r.Body)
	}
	if _, resumes := w2.counts(); resumes != 0 {
		t.Fatalf("marked: %d resumes, want none", resumes)
	}
}
