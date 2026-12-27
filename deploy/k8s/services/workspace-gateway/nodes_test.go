package main

import (
	"context"
	"encoding/json"
	"errors"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

const (
	active      = ateapi.WorkerState_WORKER_STATE_ACTIVE
	unavailable = ateapi.WorkerState_WORKER_STATE_UNAVAILABLE
	draining    = ateapi.WorkerState_WORKER_STATE_DRAINING
)

type fakeNodeWorkers struct {
	node   map[string]string // Worker -> node
	state  map[string]ateapi.WorkerState
	actors map[string]ateapi.ActorState // Worker -> its one actor's state
	fail   error                        // SetWorkerAvailable answers it
	before func(available bool)         // SetWorkerAvailable calls it first
}

func (f *fakeNodeWorkers) Workers(context.Context) ([]*ateapi.Worker, error) {
	var out []*ateapi.Worker
	for w, n := range f.node {
		out = append(out, &ateapi.Worker{Metadata: &ateapi.ResourceMetadata{Name: w}, NodeName: n, Status: &ateapi.WorkerStatus{State: f.state[w]}})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].GetMetadata().GetName() < out[j].GetMetadata().GetName() })
	return out, nil
}

func (f *fakeNodeWorkers) WorkerActors(_ context.Context, worker string) ([]actorRef, error) {
	if _, ok := f.actors[worker]; ok {
		return []actorRef{{"dp-abc", worker}}, nil
	}
	return nil, nil
}

func (f *fakeNodeWorkers) Actor(_ context.Context, ref actorRef) (*ateapi.Actor, error) {
	return &ateapi.Actor{Status: &ateapi.ActorStatus{State: f.actors[ref.name]}}, nil
}

func (f *fakeNodeWorkers) SetWorkerAvailable(_ context.Context, w string, available bool) error {
	if f.fail != nil {
		return f.fail
	}
	if f.before != nil {
		f.before(available)
	}
	f.state[w] = unavailable
	if available {
		f.state[w] = active
	}
	return nil
}

type memNodeHolds struct {
	st     nodeHoldState
	holder string
	until  time.Time
}

func (m *memNodeHolds) Lease(_ context.Context, holder string, now, until time.Time) (bool, error) {
	if m.holder != holder && now.Before(m.until) {
		return false, nil
	}
	m.holder, m.until = holder, until
	return true, nil
}
func (m *memNodeHolds) Unlease(_ context.Context, holder string) error {
	if m.holder == holder {
		m.until = time.Time{}
	}
	return nil
}

func (m *memNodeHolds) Load(context.Context) (nodeHoldState, error) {
	c := nodeHoldState{held: map[string]nodeHold{}, marked: map[string]bool{}}
	for k, v := range m.st.held {
		c.held[k] = v
	}
	for k := range m.st.marked {
		c.marked[k] = true
	}
	return c, nil
}
func (m *memNodeHolds) Hold(_ context.Context, n string, h nodeHold) error {
	m.st.held[n] = h
	return nil
}
func (m *memNodeHolds) Release(_ context.Context, n string) error { delete(m.st.held, n); return nil }
func (m *memNodeHolds) Mark(_ context.Context, w string) error    { m.st.marked[w] = true; return nil }
func (m *memNodeHolds) Unmark(_ context.Context, w string) error  { delete(m.st.marked, w); return nil }

func nodesFixture(t *testing.T) (*clusterFixture, *fakeNodeWorkers, *memNodeHolds) {
	t.Helper()
	f := newClusterFixture(t, 200)
	fw := &fakeNodeWorkers{node: map[string]string{"wa": "n1", "wb": "n1", "wc": "n2"},
		state:  map[string]ateapi.WorkerState{"wa": active, "wb": unavailable, "wc": active},
		actors: map[string]ateapi.ActorState{"wa": ateapi.ActorState_ACTOR_STATE_RUNNING}}
	st := &memNodeHolds{st: nodeHoldState{held: map[string]nodeHold{}, marked: map[string]bool{}}}
	f.c.nodes = newNodeHolds(st, fw)
	return f, fw, st
}

func TestNodeHoldAndRelease(t *testing.T) {
	f, fw, st := nodesFixture(t)
	if w := f.do("PUT", "/_nodes/n1/hold", "", `{}`); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	for path, want := range map[string]int{"/_nodes/gone/hold": 404, "/_nodes/N%22/hold": 400, "/_nodes/n1": 404} {
		if w := f.do("PUT", path, "svc-token", `{}`); w.Code != want {
			t.Errorf("%s: %d, want %d", path, w.Code, want)
		}
	}
	if w := f.do("PUT", "/_nodes/n1/hold", "svc-token", `{"by":"Ada"}`); w.Code != 204 {
		t.Fatalf("hold: %d %s", w.Code, w.Body)
	}
	if fw.state["wa"] != unavailable || fw.state["wc"] != active {
		t.Fatalf("after hold: %v", fw.state)
	}
	var got struct{ Nodes []nodeJSON }
	w := f.do("GET", "/_nodes", "svc-token", "")
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil || len(got.Nodes) != 2 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	if n := got.Nodes[0]; n.Name != "n1" || n.Workers != 2 || n.Taking != 0 || n.Held == nil || n.Held.By != "Ada" {
		t.Errorf("held node %+v", n)
	}
	if n := got.Nodes[1]; n.Taking != 1 || n.Held != nil {
		t.Errorf("other node %+v", n)
	}

	// Substrate puts the pod's Worker back and a new pod starts there: the next pass takes both out.
	fw.state["wa"], fw.node["wd"], fw.state["wd"] = active, "n1", active
	if err := f.c.nodes.reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if fw.state["wa"] != unavailable || fw.state["wd"] != unavailable {
		t.Fatalf("hold not put back: %v", fw.state)
	}

	// Released: what the hold took out comes back, what Substrate took out (wb) doesn't.
	if w := f.do("DELETE", "/_nodes/n1/hold", "svc-token", ""); w.Code != 204 {
		t.Fatalf("release: %d %s", w.Code, w.Body)
	}
	if fw.state["wa"] != active || fw.state["wd"] != active || fw.state["wb"] != unavailable || len(st.st.marked) != 0 {
		t.Fatalf("after release: %v marked %v", fw.state, st.st.marked)
	}
}

func TestNodeHoldWaitsForAWakeButNotForever(t *testing.T) {
	f, fw, _ := nodesFixture(t)
	now := time.Unix(1000, 0)
	f.c.nodes.now = func() time.Time { return now }
	fw.actors["wa"] = ateapi.ActorState_ACTOR_STATE_RESUMING
	f.do("PUT", "/_nodes/n1/hold", "svc-token", `{}`)
	if fw.state["wa"] != active {
		t.Fatal("taken out under a wake")
	}
	now = now.Add(nodeHoldWakeWait)
	if err := f.c.nodes.reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if fw.state["wa"] != unavailable {
		t.Fatal("still waiting")
	}
}

func TestNodeReleaseLeavesDownAndFailedWorkers(t *testing.T) {
	f, fw, st := nodesFixture(t)
	fw.node["wx"], fw.state["wx"] = "n1", draining
	f.do("PUT", "/_nodes/n1/hold", "svc-token", `{}`)
	if fw.state["wx"] != draining {
		t.Error("touched a draining worker")
	}
	// A failed release keeps the record, so a later pass gives the Worker back.
	fw.fail = errors.New("ate-api is away")
	f.do("DELETE", "/_nodes/n1/hold", "svc-token", "")
	if !st.st.marked["wa"] {
		t.Fatal("forgot a worker it could not give back")
	}
	// The node went down meanwhile: its Workers are Substrate's to bring back.
	fw.fail = nil
	f.c.nodes.ready = func(context.Context, string) (bool, bool) { return false, true }
	if err := f.c.nodes.reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if fw.state["wa"] != unavailable || len(st.st.marked) != 0 {
		t.Fatalf("%v %v", fw.state, st.st.marked)
	}
}

// Two replicas: one gives the node back while the other is still taking its Workers out.
func TestNodeReleaseDuringAnotherReplicasHold(t *testing.T) {
	_, fw, st := nodesFixture(t)
	a, b := newNodeHolds(st, fw), newNodeHolds(st, fw)
	ctx := context.Background()
	_ = st.Hold(ctx, "n1", nodeHold{By: "Ada"})
	fw.before = func(available bool) {
		if available {
			return
		}
		fw.before = nil
		_ = st.Release(ctx, "n1")
		if err := b.reconcile(ctx); err != nil {
			t.Error(err)
		}
	}
	if err := a.reconcile(ctx); err != nil {
		t.Fatal(err)
	}
	if !st.st.marked["wa"] {
		t.Fatal("taken out with no record of it")
	}
	if err := b.reconcile(ctx); err != nil {
		t.Fatal(err)
	}
	if fw.state["wa"] != active || len(st.st.marked) != 0 {
		t.Fatalf("not given back: %v marked %v", fw.state, st.st.marked)
	}
	// A replica that died mid-pass holds the lease only until it ends.
	st.holder, st.until = "gone", time.Now().Add(nodeHoldLease)
	_ = st.Hold(ctx, "n1", nodeHold{By: "Ada"})
	if _ = b.reconcile(ctx); fw.state["wa"] != active {
		t.Fatal("ran without the lease")
	}
	b.now = func() time.Time { return time.Now().Add(nodeHoldLease + time.Second) }
	if _ = b.reconcile(ctx); fw.state["wa"] != unavailable {
		t.Fatal("the lease never ended")
	}
}

type fakeHoldDDB struct {
	refuse bool
	item   map[string]types.AttributeValue
	in     []*dynamodb.UpdateItemInput
}

func (f *fakeHoldDDB) GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
	return &dynamodb.GetItemOutput{Item: f.item}, nil
}
func (f *fakeHoldDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	f.in = append(f.in, in)
	if f.refuse {
		return nil, &types.ConditionalCheckFailedException{}
	}
	return &dynamodb.UpdateItemOutput{}, nil
}

func TestDDBNodeHolds(t *testing.T) {
	f := &fakeHoldDDB{item: map[string]types.AttributeValue{
		"pk": &types.AttributeValueMemberS{Value: nodeHoldKey},
		"hold#n1.internal": &types.AttributeValueMemberM{Value: map[string]types.AttributeValue{
			"since": &types.AttributeValueMemberN{Value: "1000"}, "by": &types.AttributeValueMemberS{Value: "Ada"}}},
		"marked": &types.AttributeValueMemberSS{Value: []string{"wa"}},
	}}
	d := &ddbNodeHolds{ddb: f, table: "users"}
	st, err := d.Load(context.Background())
	if err != nil || st.held["n1.internal"].By != "Ada" || st.held["n1.internal"].Since.Unix() != 1000 || !st.marked["wa"] {
		t.Fatalf("%+v %v", st, err)
	}
	ctx := context.Background()
	_ = d.Hold(ctx, "n1", nodeHold{Since: time.Unix(5, 0), By: "Ada"})
	_ = d.Release(ctx, "n1")
	_ = d.Mark(ctx, "wa")
	_ = d.Unmark(ctx, "wa")
	for i, want := range []string{"SET", "REMOVE", "ADD", "DELETE"} {
		if !strings.HasPrefix(*f.in[i].UpdateExpression, want) {
			t.Errorf("%d: %s", i, *f.in[i].UpdateExpression)
		}
		if str(f.in[i].Key, "pk") != nodeHoldKey {
			t.Errorf("%d: key %v", i, f.in[i].Key)
		}
	}
	if f.in[1].ExpressionAttributeNames["#n"] != "hold#n1" || f.in[1].ExpressionAttributeValues != nil {
		t.Errorf("release %+v", f.in[1])
	}
	now := time.Unix(100, 0)
	if ok, err := d.Lease(ctx, "me", now, now.Add(time.Minute)); !ok || err != nil {
		t.Errorf("lease: %v %v", ok, err)
	}
	if in := f.in[4]; str(in.Key, "pk") != nodeLeaseKey || in.ConditionExpression == nil || num(in.ExpressionAttributeValues, ":until") != 160 {
		t.Errorf("lease %+v", in)
	}
	f.refuse = true
	if ok, err := d.Lease(ctx, "me", now, now.Add(time.Minute)); ok || err != nil {
		t.Errorf("someone else's lease: %v %v", ok, err)
	}
	if err := d.Unlease(ctx, "me"); err != nil {
		t.Errorf("unlease: %v", err)
	}
}
