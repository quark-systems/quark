package main

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type fakeCapacityActors struct {
	workers []*ateapi.Worker
	actors  []*ateapi.Actor
	calls   []string
	// arrive runs when a Worker is made UNAVAILABLE: a wake that chose it just before.
	arrive func()
}

func (f *fakeCapacityActors) Workers(context.Context) ([]*ateapi.Worker, error) {
	return f.workers, nil
}
func (f *fakeCapacityActors) WorkerActors(_ context.Context, w string) (out []actorRef, _ error) {
	for _, a := range f.actors {
		if a.GetStatus().GetWorkerAssignment().GetWorker().GetName() == w {
			out = append(out, actorRef{a.GetMetadata().GetAtespace(), a.GetMetadata().GetName()})
		}
	}
	return out, nil
}
func (f *fakeCapacityActors) ListActors(_ context.Context, space string) ([]*ateapi.Actor, error) {
	if space != "" {
		panic("only every atespace's")
	}
	return f.actors, nil
}
func (f *fakeCapacityActors) TemplateLimits(context.Context, *ateapi.ObjectRef) (*ateapi.Resources, error) {
	return &ateapi.Resources{CpuMillicores: 4000, MemoryBytes: 24 << 30}, nil
}
func (f *fakeCapacityActors) SetWorkerAvailable(_ context.Context, w string, available bool) error {
	if available {
		f.calls = append(f.calls, "available "+w)
		return nil
	}
	f.calls = append(f.calls, "unavailable "+w)
	if f.arrive != nil {
		f.arrive()
	}
	return nil
}
func (f *fakeCapacityActors) DrainWorker(_ context.Context, w string) error {
	f.calls = append(f.calls, "drain "+w)
	return nil
}

type memWaiting map[actorRef]time.Time

func (m memWaiting) Refused(_ context.Context, ref actorRef, at time.Time) error {
	m[ref] = at
	return nil
}
func (m memWaiting) Waiting(context.Context) (map[actorRef]time.Time, error) { return m, nil }
func (m memWaiting) Forget(_ context.Context, refs []actorRef) error {
	for _, r := range refs {
		delete(m, r)
	}
	return nil
}

func anActor(name string, st ateapi.ActorState, worker, node string) *ateapi.Actor {
	a := &ateapi.Actor{Metadata: &ateapi.ResourceMetadata{Atespace: "dp-abc", Name: name}, Status: &ateapi.ActorStatus{State: st, AssignedNode: node}}
	if worker != "" {
		a.Status.WorkerAssignment = &ateapi.WorkerAssignment{Worker: &ateapi.ObjectRef{Name: worker}, NodeName: node}
	}
	return a
}

func aWorker(name, node string, st ateapi.WorkerState) *ateapi.Worker {
	return &ateapi.Worker{Metadata: &ateapi.ResourceMetadata{Name: name}, WorkerNamespace: "ate-workspaces", WorkerPool: "workspace", NodeName: node,
		Status: &ateapi.WorkerStatus{State: st, Capacity: &ateapi.WorkerResources{CpuMillicores: 76000, MemoryBytes: 112 << 30, Actors: 100},
			SandboxClasses: []*ateapi.WorkerSandboxClass{{DefaultRuntime: &ateapi.WorkerSandboxRuntime{
				ActorOverhead: &ateapi.RuntimeOverhead{MemoryBytes: 1 << 20, MemoryBytesPerGib: 1 << 10}}}}}}
}

func capacityFixture() (*capacity, *fakeCapacityActors, memWaiting) {
	const running, asleep, crashed = ateapi.ActorState_ACTOR_STATE_RUNNING, ateapi.ActorState_ACTOR_STATE_SUSPENDED, ateapi.ActorState_ACTOR_STATE_CRASHED
	f := &fakeCapacityActors{
		workers: []*ateapi.Worker{aWorker("used", "n1", active), aWorker("empty", "n2", active), aWorker("saving", "n3", active), aWorker("held", "n4", unavailable)},
		actors: []*ateapi.Actor{anActor("core", running, "used", "n1"), anActor("w-w1", asleep, "", ""), anActor("w-w2", asleep, "", "n3"),
			anActor("w-w3", crashed, "", "n2")}}
	st := memWaiting{}
	now := time.Unix(1_800_000_000, 0)
	return &capacity{token: "cap", actors: f, store: st, now: func() time.Time { return now }}, f, st
}

func capacityCall(c *capacity, method, path, token string) *httptest.ResponseRecorder {
	r := httptest.NewRequest(method, path, nil)
	r.Header.Set("Authorization", "Bearer "+token)
	w := httptest.NewRecorder()
	c.ServeHTTP(w, r)
	return w
}

func TestCapacityRead(t *testing.T) {
	c, _, st := capacityFixture()
	st[actorRef{"dp-abc", "w-w1"}] = c.now().Add(-time.Minute)
	st[actorRef{"dp-abc", "w-w2"}] = c.now().Add(-time.Hour)   // nobody asks any more
	st[actorRef{"dp-abc", "core"}] = c.now().Add(-time.Minute) // found room since
	st[actorRef{"dp-old", "core"}] = c.now().Add(-time.Minute) // deleted
	w := capacityCall(c, http.MethodGet, "/_capacity", "cap")
	var got capacityJSON
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil || w.Code != http.StatusOK {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	empty := map[string]bool{}
	for _, x := range got.Workers {
		empty[x.Name] = x.Empty
	}
	if empty["used"] || !empty["empty"] || empty["saving"] || !empty["held"] || got.Workers[3].State != "unavailable" {
		t.Errorf("workers %+v", got.Workers)
	}
	want := int64(24<<30 + 1<<20 + 24<<10) // its limit and its sandbox's overhead
	if len(got.Waiting) != 1 || got.Waiting[0].Actor != "dp-abc/w-w1" || got.Waiting[0].Needs.Memory != want {
		t.Errorf("waiting %+v, want w-w1 with %d", got.Waiting, want)
	}
	if len(st) != 1 {
		t.Errorf("still recorded: %v", st)
	}
}

func TestCapacityRetire(t *testing.T) {
	arrives := func(f *fakeCapacityActors) {
		f.arrive = func() {
			f.actors = append(f.actors, anActor("late", ateapi.ActorState_ACTOR_STATE_RESUMING, "empty", "n2"))
		}
	}
	for _, tc := range []struct {
		name, worker string
		set          func(*fakeCapacityActors)
		code         int
		calls        []string
	}{
		{"empty", "empty", nil, 204, []string{"unavailable empty", "drain empty"}},
		{"in use: never touched", "used", nil, 409, nil},
		{"the only copy of a snapshot: never touched", "saving", nil, 409, nil},
		{"held", "held", nil, 204, []string{"unavailable held", "drain held"}},
		{"a wake lands first: given back", "empty", arrives, 409, []string{"unavailable empty", "available empty"}},
		{"unknown", "nope", nil, 502, nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			c, f, _ := capacityFixture()
			if tc.set != nil {
				tc.set(f)
			}
			w := capacityCall(c, http.MethodPost, "/_capacity/"+tc.worker+"/retire", "cap")
			if w.Code != tc.code || !slices.Equal(f.calls, tc.calls) {
				t.Fatalf("%d %s, calls %q", w.Code, w.Body, f.calls)
			}
		})
	}
}

func TestCapacityNeedsItsToken(t *testing.T) {
	c, f, _ := capacityFixture()
	for _, tok := range []string{"", "other"} {
		if w := capacityCall(c, http.MethodPost, "/_capacity/empty/retire", tok); w.Code != http.StatusUnauthorized || len(f.calls) > 0 {
			t.Errorf("token %q: %d", tok, w.Code)
		}
	}
	c.token = ""
	if w := capacityCall(c, http.MethodGet, "/_capacity", ""); w.Code != http.StatusUnauthorized {
		t.Errorf("no token set: %d", w.Code)
	}
}

// Every resume refused for want of room is recorded, and nothing else is.
func TestRefusedResumesAreRecorded(t *testing.T) {
	var refused []actorRef
	p := &ateProvisioner{noRoom: func(r actorRef) { refused = append(refused, r) }}
	ref := actorRef{"dp-abc", "core"}
	p.refused(ref, nil)
	p.refused(ref, status.Error(codes.Unavailable, "down"))
	if len(refused) != 0 {
		t.Fatalf("recorded %v", refused)
	}
	p.refused(ref, status.Error(codes.ResourceExhausted, "no worker has room for the actor"))
	(&ateProvisioner{}).refused(ref, status.Error(codes.ResourceExhausted, ""))
	if len(refused) != 1 {
		t.Fatalf("recorded %v", refused)
	}
}

func TestDataPlaneOf(t *testing.T) {
	if dp, ok := dataPlaneOf(clusterRef("dp_abc")); !ok || dp != "dp_abc" {
		t.Errorf("core: %q %v", dp, ok)
	}
	for _, ref := range []actorRef{workerRef("dp_abc", "w1"), {"u-jane", "workspace"}, {"u-jane", coreActor}} {
		if _, ok := dataPlaneOf(ref); ok {
			t.Errorf("%v is no core", ref)
		}
	}
	if !strings.HasPrefix(noMachineRoom, "no machine has room") { // quarkd worker_hosts.rs NO_ROOM
		t.Error("the core looks for these words")
	}
}

func TestDDBWaiting(t *testing.T) {
	f := &fakeHoldDDB{item: map[string]types.AttributeValue{"pk": s(waitingKey), "wait#dp-abc/w-w1": n(1000)}}
	d := &ddbWaiting{ddb: f, table: "users"}
	ctx, ref := context.Background(), actorRef{"dp-abc", "w-w1"}
	if got, err := d.Waiting(ctx); err != nil || len(got) != 1 || got[ref].Unix() != 1000 {
		t.Fatalf("%v %v", got, err)
	}
	if err := errors.Join(d.Refused(ctx, ref, time.Unix(5, 0)), d.Forget(ctx, []actorRef{ref, {"dp-old", "core"}})); err != nil {
		t.Fatal(err)
	}
	set, rm := f.in[0], f.in[1]
	if *set.UpdateExpression != "SET #a = :t" || set.ExpressionAttributeNames["#a"] != "wait#dp-abc/w-w1" || str(set.Key, "pk") != waitingKey {
		t.Errorf("refused %+v", set)
	}
	if *rm.UpdateExpression != "REMOVE #a0, #a1" || rm.ExpressionAttributeNames["#a1"] != "wait#dp-old/core" {
		t.Errorf("forget %+v", rm)
	}
}
