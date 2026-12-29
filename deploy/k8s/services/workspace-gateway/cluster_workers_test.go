package main

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"
)

type fakeWorkerActors struct {
	mu        sync.Mutex
	actors    map[actorRef]ateapi.ActorState
	suspended []actorRef
	// hold, when set, makes a suspend wait for it; suspendErr is its context's error then.
	hold       chan struct{}
	suspendErr error
	async      []actorRef // those of suspended that didn't wait for the upload
	snapshots  map[actorRef][]*ateapi.Snapshot
	crashedFor time.Duration // how long ago the CRASHED ones crashed
}

// suspendedCount waits a moment for a suspend, which runs apart from its request.
func (f *fakeWorkerActors) suspendedCount(t *testing.T, want int) {
	t.Helper()
	for deadline := time.Now().Add(5 * time.Second); ; time.Sleep(5 * time.Millisecond) {
		f.mu.Lock()
		n := len(f.suspended)
		f.mu.Unlock()
		if n == want {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("%d suspends, want %d", n, want)
		}
	}
}

func (f *fakeWorkerActors) Actor(_ context.Context, ref actorRef) (*ateapi.Actor, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	st, ok := f.actors[ref]
	if !ok {
		return nil, status.Error(codes.NotFound, "no actor")
	}
	a := &ateapi.Actor{Metadata: &ateapi.ResourceMetadata{Atespace: ref.atespace, Name: ref.name, Uid: "uid-" + ref.name},
		Status: &ateapi.ActorStatus{State: st, Snapshots: f.snapshots[ref]}}
	if st == ateapi.ActorState_ACTOR_STATE_CRASHED {
		a.Status.Crash = &ateapi.ActorCrash{CrashTime: timestamppb.New(time.Now().Add(-f.crashedFor))}
	}
	return a, nil
}

func (f *fakeWorkerActors) Suspend(ctx context.Context, ref actorRef) error {
	if f.hold != nil {
		<-f.hold
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.suspended = append(f.suspended, ref)
	f.suspendErr = ctx.Err()
	f.actors[ref] = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	return nil
}

func (f *fakeWorkerActors) SuspendAsync(ctx context.Context, ref actorRef) error {
	f.mu.Lock()
	f.async = append(f.async, ref)
	f.mu.Unlock()
	return f.Suspend(ctx, ref)
}

func (f *fakeWorkerActors) Revert(_ context.Context, atespace, actor string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	ref := actorRef{atespace, actor}
	switch f.actors[ref] {
	case ateapi.ActorState_ACTOR_STATE_UNSPECIFIED:
		return status.Error(codes.NotFound, "no actor")
	case ateapi.ActorState_ACTOR_STATE_SUSPENDING:
		return status.Error(codes.FailedPrecondition, "actor is SUSPENDING")
	}
	f.actors[ref] = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	return nil
}

func (f *fakeWorkerActors) ListActors(_ context.Context, atespace string) ([]*ateapi.Actor, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []*ateapi.Actor
	for ref, st := range f.actors {
		if ref.atespace == atespace {
			out = append(out, &ateapi.Actor{Metadata: &ateapi.ResourceMetadata{Atespace: ref.atespace, Name: ref.name},
				Status: &ateapi.ActorStatus{State: st}})
		}
	}
	return out, nil
}

// pipes stands in for workspace-pairing's bridges: each dial hands the test the other end.
type pipes struct {
	mu     sync.Mutex
	worker chan net.Conn
	core   chan net.Conn
	dials  map[actorRef]int
	ports  map[actorRef]int
	refuse int // worker dials to refuse first (a worker still booting)
}

func newPipes() *pipes {
	return &pipes{worker: make(chan net.Conn, 4), core: make(chan net.Conn, 4), dials: map[actorRef]int{}, ports: map[actorRef]int{}}
}

func (p *pipes) dial(_ context.Context, ref actorRef, port int) (io.ReadWriteCloser, error) {
	p.mu.Lock()
	p.dials[ref]++
	p.ports[ref] = port
	if ref.name != coreActor && p.refuse > 0 {
		p.refuse--
		p.mu.Unlock()
		return nil, errors.New("connection refused")
	}
	p.mu.Unlock()
	a, b := net.Pipe()
	if ref.name == coreActor {
		p.core <- b
	} else {
		p.worker <- b
	}
	return a, nil
}

func newWorkerFixture(t *testing.T) (*clusterFixture, *fakeWorkerActors, *pipes) {
	t.Helper()
	f := newClusterFixture(t, 200)
	actors := &fakeWorkerActors{actors: map[actorRef]ateapi.ActorState{}}
	p := newPipes()
	f.c.workers = &clusterWorkers{actors: actors, bridge: p.dial, links: map[actorRef]*workerLink{}}
	return f, actors, p
}

func TestClusterMachinesNeedTheClusterToken(t *testing.T) {
	f, _, _ := newWorkerFixture(t)
	if w := f.do("GET", "/_clusters/dp_abc/machines", "", ""); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	if w := f.do("GET", "/_clusters/dp_abc/machines", "svc-token", ""); w.Code != 200 || strings.TrimSpace(w.Body.String()) != "[]" {
		t.Fatalf("empty list: %d %s", w.Code, w.Body)
	}
	for _, bad := range []string{"core/x", "-a", "A", "a_b", strings.Repeat("a", 41), "a/link/x"} {
		if w := f.do("GET", "/_clusters/dp_abc/machines/"+bad, "svc-token", ""); w.Code != 400 && w.Code != 405 {
			t.Errorf("machine %q: %d", bad, w.Code)
		}
	}
	if w := f.do("GET", "/_clusters/dp_abc/other", "svc-token", ""); w.Code != 404 {
		t.Fatalf("other path: %d", w.Code)
	}
}

func TestClusterMachineLifecycle(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	if w := f.do("GET", "/_clusters/dp_abc/machines/w1", "svc-token", ""); w.Code != 404 {
		t.Fatalf("absent: %d", w.Code)
	}
	actors.actors[actorRef{"dp-abc", "w-w1"}] = ateapi.ActorState_ACTOR_STATE_RUNNING // what Provision leaves
	w := f.do("PUT", "/_clusters/dp_abc/machines/w1", "svc-token", "")
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"state":"running"`) || !strings.Contains(w.Body.String(), `"id":"uid-w-w1"`) {
		t.Fatalf("create: %d %s", w.Code, w.Body)
	}
	if got := f.prov.provision; len(got) != 1 || got[0] != (actorRef{"dp-abc", "w-w1"}) || f.prov.personas[0] != workerTemplate {
		t.Fatalf("provisioned %v %v", got, f.prov.personas)
	}
	actors.actors[actorRef{"dp-abc", "core"}] = ateapi.ActorState_ACTOR_STATE_RUNNING
	if w := f.do("GET", "/_clusters/dp_abc/machines", "svc-token", ""); w.Code != 200 || strings.Contains(w.Body.String(), `"core"`) ||
		!strings.Contains(w.Body.String(), `"name":"w1"`) {
		t.Fatalf("list: %d %s", w.Code, w.Body)
	}
	if w := f.do("POST", "/_clusters/dp_abc/machines/w1/suspend", "svc-token", ""); w.Code != 202 {
		t.Fatalf("suspend: %d", w.Code)
	}
	actors.suspendedCount(t, 1)
	if w := f.do("POST", "/_clusters/dp_abc/machines/w9/suspend", "svc-token", ""); w.Code != 404 {
		t.Fatalf("suspend of no such machine: %d", w.Code)
	}
	// Deleting the Cluster takes its worker hosts too.
	if w := f.do("DELETE", "/_clusters/dp_abc", "svc-token", ""); w.Code != 204 {
		t.Fatalf("delete: %d", w.Code)
	}
	// The core goes first, then its worker hosts.
	if got := f.prov.deleted; len(got) != 2 || got[0] != (actorRef{"dp-abc", "core"}) || got[1] != (actorRef{"dp-abc", "w-w1"}) {
		t.Fatalf("deleted %v", got)
	}
}

// While every machine is full the core is told so in the words it waits on, not that the host is broken.
func TestClusterMachineWaitsForRoom(t *testing.T) {
	f, _, _ := newWorkerFixture(t)
	f.prov.provErr = fmt.Errorf("resume actor: %w", status.Error(codes.ResourceExhausted, "no worker has room for the actor"))
	if w := f.do("PUT", "/_clusters/dp_abc/machines/w1", "svc-token", ""); w.Code != 503 || !strings.Contains(w.Body.String(), noMachineRoom) {
		t.Fatalf("no room: %d %s", w.Code, w.Body)
	}
	f.prov.provErr = status.Error(codes.Internal, "broken")
	if w := f.do("PUT", "/_clusters/dp_abc/machines/w1", "svc-token", ""); w.Code != 502 {
		t.Fatalf("broken: %d %s", w.Code, w.Body)
	}
}

func TestClusterMachineLinkJoinsWorkerAndCore(t *testing.T) {
	f, _, p := newWorkerFixture(t)
	p.refuse = 1 // the worker's relay isn't listening yet at the first try
	knock := `{"protocol":1,"instance":"w1","nonce":"n"}`
	if w := f.do("POST", "/_clusters/dp_abc/machines/w1/link", "svc-token", `{"knock":"a\nb"}`); w.Code != 400 {
		t.Fatalf("two lines: %d", w.Code)
	}
	if w := f.do("POST", "/_clusters/dp_abc/machines/w1/link", "svc-token", `{"knock":`+quote(knock)+`}`); w.Code != 202 {
		t.Fatalf("link: %d", w.Code)
	}
	worker := recv(t, p.worker)
	core := recv(t, p.core)
	in := bufio.NewReader(core)
	line, _ := in.ReadString('\n')
	if line != knock+"\n" {
		t.Fatalf("knock %q", line)
	}
	// The answer, and the relay's first frame right behind it in the same write: both reach the worker side as they
	// should, the answer not.
	go func() { _, _ = io.WriteString(core, `{"ok":true,"token":"t"}`+"\nHELLO") }()
	buf := make([]byte, 5)
	if _, err := io.ReadFull(worker, buf); err != nil || string(buf) != "HELLO" {
		t.Fatalf("worker got %q %v", buf, err)
	}
	go func() { _, _ = io.WriteString(worker, "FRAME") }()
	if _, err := io.ReadFull(in, buf); err != nil || string(buf) != "FRAME" {
		t.Fatalf("core got %q %v", buf, err)
	}
	if p.ports[actorRef{"dp-abc", "w-w1"}] != workerRelayPort || p.ports[actorRef{"dp-abc", "core"}] != coreNodePort {
		t.Fatalf("ports %v", p.ports)
	}
	// A suspend closes the link.
	f.do("POST", "/_clusters/dp_abc/machines/w1/suspend", "svc-token", "")
	_ = worker.SetReadDeadline(time.Now().Add(2 * time.Second))
	if _, err := worker.Read(buf); err == nil {
		t.Fatal("link still open after suspend")
	}
}

// The core's own snapshot cuts its connections, a wake it waits for among them.
func TestClusterMachineWakeOutlivesItsRequest(t *testing.T) {
	f, _, _ := newWorkerFixture(t)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	r := httptest.NewRequest("PUT", "/_clusters/dp_abc/machines/w1", nil).WithContext(ctx)
	r.Header.Set("Authorization", "Bearer svc-token")
	f.c.ServeHTTP(httptest.NewRecorder(), r)
	if len(f.prov.provCtx) != 1 || f.prov.provCtx[0] != nil {
		t.Fatalf("the wake went with its request: %v", f.prov.provCtx)
	}
}

func TestClusterMachineLinkRefusedClosesBoth(t *testing.T) {
	f, _, p := newWorkerFixture(t)
	f.do("POST", "/_clusters/dp_abc/machines/w1/link", "svc-token", `{"knock":"{}"}`)
	worker := recv(t, p.worker)
	core := recv(t, p.core)
	in := bufio.NewReader(core)
	_, _ = in.ReadString('\n')
	_, _ = io.WriteString(core, `{"ok":false,"error":"unknown or spent nonce"}`+"\n")
	_ = worker.SetReadDeadline(time.Now().Add(2 * time.Second))
	if _, err := worker.Read(make([]byte, 1)); err == nil {
		t.Fatal("worker side open after a refusal")
	}
}

func recv(t *testing.T, ch chan net.Conn) net.Conn {
	t.Helper()
	select {
	case c := <-ch:
		t.Cleanup(func() { _ = c.Close() })
		return c
	case <-time.After(10 * time.Second):
		t.Fatal("no dial")
		return nil
	}
}

func quote(s string) string { return `"` + strings.ReplaceAll(s, `"`, `\"`) + `"` }

func TestClusterSleepsAndUpgradesWithItsWorkerHosts(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	core, w1 := actorRef{"dp-abc", "core"}, actorRef{"dp-abc", "w-w1"}
	actors.actors[core] = ateapi.ActorState_ACTOR_STATE_RUNNING
	actors.actors[w1] = ateapi.ActorState_ACTOR_STATE_RUNNING
	if w := f.do("GET", "/_clusters/dp_abc/suspend", "svc-token", ""); w.Code != 405 {
		t.Fatalf("GET suspend: %d", w.Code)
	}
	if w := f.do("POST", "/_clusters/dp_abc/suspend", "", ""); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	if w := f.do("POST", "/_clusters/dp_abc/suspend", "svc-token", ""); w.Code != 204 {
		t.Fatalf("suspend: %d %s", w.Code, w.Body)
	}
	if got := actors.suspended; len(got) != 2 || got[0] != w1 || got[1] != core {
		t.Fatalf("suspended %v, want the worker host then the core", got)
	}
	if got := actors.async; len(got) != 1 || got[0] != w1 {
		t.Fatalf("suspended asynchronously %v, want the worker host only", got)
	}
	// No upgrader: this Quark Cluster can't upgrade.
	if w := f.do("POST", "/_clusters/dp_abc/upgrade", "svc-token", ""); w.Code != 501 {
		t.Fatalf("upgrade without an upgrader: %d", w.Code)
	}
	up := &fakeUpgrader{done: make(chan struct{}, 4)}
	f.c.g.upgrader = up
	if w := f.do("POST", "/_clusters/dp_abc/upgrade", "svc-token", ""); w.Code != 202 {
		t.Fatalf("upgrade: %d %s", w.Code, w.Body)
	}
	<-up.done
	<-up.done
	up.mu.Lock()
	defer up.mu.Unlock()
	if got := strings.Join(up.calls, ","); got != "dp-abc/core "+coreTemplate+",dp-abc/w-w1 "+workerTemplate {
		t.Fatalf("upgraded %s, want the core then its worker host", got)
	}
}

// A worker host that can't be moved (stuck going to sleep) doesn't stop the others; the upgrade outlives its request.
func TestAStuckWorkerHostDoesNotHoldBackAnUpgrade(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	for _, n := range []string{"core", "w-w1", "w-w2"} {
		actors.actors[actorRef{"dp-abc", n}] = ateapi.ActorState_ACTOR_STATE_RUNNING
	}
	up := &fakeUpgrader{done: make(chan struct{}, 4), failOn: "w-w1"}
	f.c.g.upgrader = up
	ctx, cancel := context.WithCancel(context.Background())
	r := httptest.NewRequest("POST", "/_clusters/dp_abc/upgrade", nil).WithContext(ctx)
	r.Header.Set("Authorization", "Bearer svc-token")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	cancel()
	if w.Code != 202 {
		t.Fatalf("upgrade: %d %s", w.Code, w.Body)
	}
	for range 3 {
		<-up.done
	}
	up.mu.Lock()
	defer up.mu.Unlock()
	if len(up.calls) != 3 || !strings.Contains(strings.Join(up.calls, ","), "dp-abc/w-w2") {
		t.Fatalf("upgraded %v", up.calls)
	}
	for _, e := range up.ctxErrs {
		if e != nil {
			t.Fatalf("an actor's upgrade ended with its request: %v", e)
		}
	}
}

// A big worker host's snapshot outlasts the core's request: the suspend must not end with it.
func TestAWorkerHostSuspendOutlivesItsRequest(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	ref := actorRef{"dp-abc", "w-w1"}
	actors.actors[ref] = ateapi.ActorState_ACTOR_STATE_RUNNING
	actors.hold = make(chan struct{})
	ctx, cancel := context.WithCancel(context.Background())
	r := httptest.NewRequest("POST", "/_clusters/dp_abc/machines/w1/suspend", nil).WithContext(ctx)
	r.Header.Set("Authorization", "Bearer svc-token")
	w := httptest.NewRecorder()
	f.c.ServeHTTP(w, r)
	if w.Code != 202 {
		t.Fatalf("suspend: %d %s", w.Code, w.Body)
	}
	cancel() // the core gave up waiting, mid-snapshot
	close(actors.hold)
	actors.suspendedCount(t, 1)
	actors.mu.Lock()
	defer actors.mu.Unlock()
	if err := actors.suspendErr; err != nil {
		t.Fatalf("the suspend's context ended with the request: %v", err)
	}
}

// The core's repair: a crashed host goes back to its snapshot; a stuck sleep can't, and says so.
func TestAWorkerHostIsRevertedForItsCore(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	actors.actors[actorRef{"dp-abc", "w-w1"}] = ateapi.ActorState_ACTOR_STATE_CRASHED
	actors.actors[actorRef{"dp-abc", "w-w2"}] = ateapi.ActorState_ACTOR_STATE_SUSPENDING
	if w := f.do("POST", "/_clusters/dp_abc/machines/w1/revert", "svc-token", ""); w.Code != 204 ||
		actors.actors[actorRef{"dp-abc", "w-w1"}] != ateapi.ActorState_ACTOR_STATE_SUSPENDED {
		t.Fatalf("revert: %d %s", w.Code, w.Body)
	}
	if w := f.do("POST", "/_clusters/dp_abc/machines/w2/revert", "svc-token", ""); w.Code != 409 {
		t.Fatalf("revert of a stuck sleep: %d %s", w.Code, w.Body)
	}
	if w := f.do("POST", "/_clusters/dp_abc/machines/w9/revert", "svc-token", ""); w.Code != 404 {
		t.Fatalf("revert of no such machine: %d", w.Code)
	}
	// Its newest save is on its node only: a revert would throw that away.
	w3 := actorRef{"dp-abc", "w-w3"}
	actors.actors[w3] = ateapi.ActorState_ACTOR_STATE_CRASHED
	actors.snapshots = map[actorRef][]*ateapi.Snapshot{w3: {savedOn("", 7, true), savedOn("node-1", 8, false)}}
	if w := f.do("POST", "/_clusters/dp_abc/machines/w3/revert", "svc-token", ""); w.Code != 409 ||
		actors.actors[w3] != ateapi.ActorState_ACTOR_STATE_CRASHED {
		t.Fatalf("revert while its save uploads: %d %s", w.Code, w.Body)
	}
	// Nor may the core's next step, a fresh host, throw it away; but it is not waited for for ever.
	if w := f.do("DELETE", "/_clusters/dp_abc/machines/w3", "svc-token", ""); w.Code != 409 {
		t.Fatalf("delete while its save uploads: %d %s", w.Code, w.Body)
	}
	actors.crashedFor = crashedSaveWait + time.Minute
	if w := f.do("DELETE", "/_clusters/dp_abc/machines/w3", "svc-token", ""); w.Code != 204 {
		t.Fatalf("delete of a save that never uploads: %d %s", w.Code, w.Body)
	}
	actors.crashedFor = 0
	actors.snapshots[w3][1] = savedOn("node-1", 8, true)
	if w := f.do("POST", "/_clusters/dp_abc/machines/w3/revert", "svc-token", ""); w.Code != 204 {
		t.Fatalf("revert once uploaded: %d %s", w.Code, w.Body)
	}
	if w := f.do("POST", "/_clusters/dp_abc/machines/w1/revert", "", ""); w.Code != 401 {
		t.Fatalf("revert without the token: %d", w.Code)
	}
}
