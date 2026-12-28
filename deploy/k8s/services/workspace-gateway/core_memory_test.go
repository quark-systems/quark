package main

import (
	"context"
	"errors"
	"net/http"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// The core's real template: its size, and a copy with another.
func TestACoreTemplateWithMoreMemory(t *testing.T) {
	fc := &upgradeControl{actor: &ateapi.Actor{
		Metadata:      &ateapi.ResourceMetadata{Atespace: "dp-abc", Name: coreActor, Uid: "uid-1", Version: 7},
		ActorTemplate: &ateapi.ObjectRef{Atespace: "dp-abc", Name: "workspace-quark-core-v0"},
		Status:        &ateapi.ActorStatus{State: ateapi.ActorState_ACTOR_STATE_CRASHED}}}
	p := &ateProvisioner{templateDir: "../../k8s/workspaces", egressFile: "../../k8s/workspaces/egress-policy.yaml", pollEvery: time.Millisecond,
		control: func() (ateapi.ControlClient, func(), error) { return fc, func() {}, nil }}
	base, def, err := p.Template(coreTemplate, 0)
	if err != nil || def < 1 {
		t.Fatalf("%s %d %v", base, def, err)
	}
	for _, same := range []int64{def, def - 1} { // never less than the template has
		if name, _, _ := p.Template(coreTemplate, same); name != base {
			t.Errorf("%d GiB: %s", same, name)
		}
	}
	if err := p.UpgradeSized(context.Background(), clusterRef("dp_abc"), coreTemplate, egressOptions{}, 48, func(string) {}); err != nil {
		t.Fatal(err)
	}
	// A crashed core comes back with it, on a template whose name says so: Substrate's never change.
	want := []string{"egress", "revert", "template:dp-abc/" + base + "-m48g", "repoint:dp-abc/" + base + "-m48g"}
	if !slices.Equal(fc.calls, want) {
		t.Fatalf("calls %v, want %v", fc.calls, want)
	}
	tmpl := &ateapi.ActorTemplate{Metadata: &ateapi.ResourceMetadata{Name: "x"}, Resources: &ateapi.ResourceRequirements{Limits: &ateapi.Resources{MemoryBytes: 24 << 30}}}
	if sized(tmpl, 48); tmpl.Resources.Limits.MemoryBytes != 48<<30 {
		t.Errorf("limit %d", tmpl.Resources.Limits.MemoryBytes)
	}
}

// fakeSized is an upgrader that knows sizes: the template has 24 GiB.
type fakeSized struct {
	fakeUpgrader
	sizes chan int64
}

func (f *fakeSized) Template(_ string, gib int64) (string, int64, error) {
	tmpl := &ateapi.ActorTemplate{Metadata: &ateapi.ResourceMetadata{Name: "core-v1"},
		Resources: &ateapi.ResourceRequirements{Limits: &ateapi.Resources{MemoryBytes: 24 << 30}}}
	sized(tmpl, gib)
	return tmpl.Metadata.Name, 24, nil
}
func (f *fakeSized) UpgradeSized(_ context.Context, _ actorRef, _ string, _ egressOptions, gib int64, _ func(string)) error {
	f.sizes <- gib
	return nil
}

type fakeCoreMemory struct {
	mu    sync.Mutex
	gib   int64
	err   error
	wakes []string // what was done about its wake
}

func (f *fakeCoreMemory) CoreMemory(context.Context, string) (int64, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.gib, f.err
}
func (f *fakeCoreMemory) SetCoreMemory(_ context.Context, _ string, gib int64, wake time.Time) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.gib = gib
	if !wake.IsZero() {
		f.wakes = append(f.wakes, "later")
	}
	return f.err
}
func (f *fakeCoreMemory) Awake(context.Context, string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.wakes = append(f.wakes, "clear")
	return nil
}
func (f *fakeCoreMemory) WakeSoon(context.Context, string, time.Time) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.wakes = append(f.wakes, "soon")
	return nil
}

func TestAnAdminGivesARuntimeMoreMemory(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	actors.actors[clusterRef("dp_abc")] = ateapi.ActorState_ACTOR_STATE_CRASHED
	const path = "/_clusters/dp_abc/memory"
	if w := f.do("PUT", path, "svc-token", `{"gib": 32}`); w.Code != 501 {
		t.Fatalf("a gateway that can't: %d", w.Code)
	}
	up, mem, wk := &fakeSized{sizes: make(chan int64, 4)}, &fakeCoreMemory{}, newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED)
	f.c.g.upgrader, f.c.g.waker, f.c.memory, f.c.maxGiB = up, wk, mem, 64
	if err := f.c.keys.SaveKey(context.Background(), "dp_abc", make([]byte, 32)); err != nil { // to hand it its settings
		t.Fatal(err)
	}
	settled := func() {
		t.Helper()
		for deadline := time.Now().Add(5 * time.Second); f.c.isUpgrading("dp_abc"); time.Sleep(time.Millisecond) {
			if time.Now().After(deadline) {
				t.Fatal("the move never ended")
			}
		}
	}
	for body, want := range map[string]int{`{"gib": 12}`: 400, `{"gib": 65}`: 400, `{"gib": -1}`: 400, `{}`: 400, `no`: 400} {
		if w := f.do("PUT", path, "svc-token", body); w.Code != want {
			t.Errorf("%s: %d %s", body, w.Code, w.Body)
		}
	}
	if w := f.do("PUT", path, "", `{"gib": 32}`); w.Code != 401 {
		t.Errorf("no token: %d", w.Code)
	}
	if len(up.sizes) != 0 || mem.gib != 0 {
		t.Fatalf("a refused size was used: %d", mem.gib)
	}
	// It was up when it crashed, so it is started again.
	if w := f.do("PUT", path, "svc-token", `{"gib": 32}`); w.Code != 202 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	if got := <-up.sizes; got != 32 {
		t.Fatalf("moved to %d GiB", got)
	}
	<-wk.done
	settled()
	if !slices.Equal(mem.wakes, []string{"later", "clear"}) {
		t.Errorf("its wake: %v", mem.wakes)
	}
	// With no room for it now, or not moved, it is still brought back.
	mem.wakes = nil
	noRoom := errors.New("pool full")
	wk.mu.Lock()
	wk.resumeErr = noRoom
	wk.mu.Unlock()
	if err := f.c.startMoved(context.Background(), "dp_abc", clusterRef("dp_abc"), nil); !errors.Is(err, noRoom) {
		t.Errorf("no room: %v", err)
	}
	if err := f.c.startMoved(context.Background(), "dp_abc", clusterRef("dp_abc"), errors.New("not moved")); err == nil {
		t.Error("a failed move was reported as done")
	}
	if !slices.Equal(mem.wakes, []string{"soon", "soon"}) {
		t.Errorf("its wake: %v", mem.wakes)
	}
	mem.wakes = nil
	// One that sleeps stays asleep, and the template's own size is no override.
	wk.mu.Lock()
	wk.state = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	wk.mu.Unlock()
	if w := f.do("GET", "/_clusters/dp_abc", "svc-token", ""); !strings.Contains(w.Body.String(), `"memory":{"gib":32,"default_gib":24,"max_gib":64}`) {
		t.Errorf("shown as %s", w.Body)
	}
	if w := f.do("PUT", path, "svc-token", `{"gib": 24}`); w.Code != 202 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	if got := <-up.sizes; got != 0 {
		t.Fatalf("moved to %d GiB, want the template's", got)
	}
	settled()
	if _, resumes := wk.counts(); resumes != 2 || len(mem.wakes) != 0 {
		t.Errorf("%d resumes, want the 2 before; its wake: %v", resumes, mem.wakes)
	}
	// An upgrade keeps the size, and doesn't guess it.
	mem.gib = 48
	if err := f.c.moveToTemplate(context.Background(), "dp_abc", clusterRef("dp_abc"), coreTemplate, egressOptions{}); err != nil || <-up.sizes != 48 {
		t.Errorf("upgrade: %v", err)
	}
	mem.err = errors.New("table down")
	if err := f.c.moveToTemplate(context.Background(), "dp_abc", clusterRef("dp_abc"), coreTemplate, egressOptions{}); err == nil {
		t.Error("an upgrade that can't read the size went on")
	}
	f.c.beginUpgrade("dp_abc")
	if w := f.do("PUT", path, "svc-token", `{"gib": 32}`); w.Code != 409 {
		t.Errorf("during an upgrade: %d", w.Code)
	}
}

type fakeMemoryDDB struct{ in *dynamodb.UpdateItemInput }

func (f *fakeMemoryDDB) GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
	return &dynamodb.GetItemOutput{Item: map[string]types.AttributeValue{"core_memory_gib": n(32)}}, nil
}
func (f *fakeMemoryDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	f.in = in
	return &dynamodb.UpdateItemOutput{}, nil
}

func TestCoreMemoryStore(t *testing.T) {
	f := &fakeMemoryDDB{}
	d := &ddbCoreMemory{ddb: f, table: "users"}
	if gib, err := d.CoreMemory(context.Background(), "dp_abc"); gib != 32 || err != nil {
		t.Fatal(gib, err)
	}
	for _, c := range []struct {
		gib  int64
		wake time.Time
		want string
	}{
		{48, time.Time{}, "SET core_memory_gib = :g"},
		{0, time.Time{}, "REMOVE core_memory_gib"},
		{48, idleNow, "SET core_memory_gib = :g, idle_wake_at = :w, keep_resuming = :w"},
		{0, idleNow, "SET idle_wake_at = :w, keep_resuming = :w REMOVE core_memory_gib"},
	} {
		if err := d.SetCoreMemory(context.Background(), "dp_abc", c.gib, c.wake); err != nil || *f.in.UpdateExpression != c.want || str(f.in.Key, "pk") != "CLUSTER#dp_abc" {
			t.Errorf("%d: %v %s", c.gib, err, *f.in.UpdateExpression)
		}
	}
}

func TestStartMovedWithoutAnEntryAndMarked(t *testing.T) {
	f, actors, _ := newWorkerFixture(t)
	actors.actors[clusterRef("dp_abc")] = ateapi.ActorState_ACTOR_STATE_RUNNING
	wk := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f.c.g.waker = wk
	f.c.memory = &fakeCoreMemory{}
	f.keys.keys["dp_abc"] = make([]byte, 32) // a key for pushSettings, but no entry
	f.keys.seen["dp_abc"] = false
	_ = f.c.startMoved(context.Background(), "dp_abc", clusterRef("dp_abc"), nil)
	if _, resumes := wk.counts(); resumes != 1 {
		t.Fatalf("no entry: %d resumes, want 1", resumes)
	}
	f2, _, _ := newWorkerFixture(t)
	wk2 := newFakeWaker(ateapi.ActorState_ACTOR_STATE_SUSPENDED)
	f2.c.g.waker = wk2
	f2.c.memory = &fakeCoreMemory{}
	if err := f2.keys.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if err := f2.c.startMoved(context.Background(), "dp_abc", clusterRef("dp_abc"), nil); !errors.Is(err, errClusterDeleting) {
		t.Fatalf("marked: %v, want errClusterDeleting", err)
	}
	if _, resumes := wk2.counts(); resumes != 0 {
		t.Fatalf("marked: %d resumes, want none", resumes)
	}
}

func TestSetMemoryWithoutAnEntryAndMarked(t *testing.T) {
	// Without an entry (a Cluster made by older code): goes on to SetCoreMemory.
	f, actors, _ := newWorkerFixture(t)
	actors.actors[clusterRef("dp_abc")] = ateapi.ActorState_ACTOR_STATE_CRASHED
	up, mem, wk := &fakeSized{sizes: make(chan int64, 4)}, &fakeCoreMemory{}, newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED)
	f.c.g.upgrader, f.c.g.waker, f.c.memory, f.c.maxGiB = up, wk, mem, 64
	f.keys.seen["dp_abc"] = false
	if w := f.do("PUT", "/_clusters/dp_abc/memory", "svc-token", `{"gib": 32}`); w.Code != 202 {
		t.Fatalf("no entry: %d %s", w.Code, w.Body)
	}
	if got := <-up.sizes; got != 32 {
		t.Fatalf("moved to %d GiB", got)
	}
	// Marked: refused, and nothing is written.
	f2, _, _ := newWorkerFixture(t)
	mem2 := &fakeCoreMemory{}
	f2.c.g.upgrader, f2.c.g.waker, f2.c.memory, f2.c.maxGiB = &fakeSized{sizes: make(chan int64, 4)}, newFakeWaker(ateapi.ActorState_ACTOR_STATE_CRASHED), mem2, 64
	if err := f2.keys.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if w := f2.do("PUT", "/_clusters/dp_abc/memory", "svc-token", `{"gib": 32}`); w.Code != http.StatusConflict {
		t.Fatalf("marked: %d %s", w.Code, w.Body)
	}
	if mem2.gib != 0 {
		t.Fatalf("marked: memory written to %d", mem2.gib)
	}
}
