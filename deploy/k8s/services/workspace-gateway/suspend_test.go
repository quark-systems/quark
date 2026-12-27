package main

import (
	"context"
	"slices"
	"strings"
	"testing"
	"time"

	"go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"
)

// savedOn is a snapshot kept on node ("" when only object storage has it), uploaded or not yet.
func savedOn(node string, generation int32, uploaded bool) *ateapi.Snapshot {
	st := ateapi.SnapshotStorageState_SNAPSHOT_STORAGE_STATE_PENDING
	if uploaded {
		st = ateapi.SnapshotStorageState_SNAPSHOT_STORAGE_STATE_COMPLETED
	}
	return &ateapi.Snapshot{Generation: generation, Locality: node, DurableSnapshot: &ateapi.SnapshotStorage{State: st}}
}

// slowSave is ate-api for an actor too big to checkpoint and upload within one call: a synchronous suspend fails once
// the checkpoint is on the node, and only an asynchronous one finishes it.
type slowSave struct {
	upgradeControl
	busy    int  // asynchronous asks answered ABORTED first: the failed suspend still holds the actor
	crashes bool // the synchronous suspend crashes the actor instead
	started bool
}

func (f *slowSave) SuspendActor(_ context.Context, in *ateapi.SuspendActorRequest, _ ...grpc.CallOption) (*ateapi.SuspendActorResponse, error) {
	mode := in.GetOptions().GetMode()
	f.calls = append(f.calls, "suspend:"+strings.TrimPrefix(mode.String(), "DURABILITY_MODE_"))
	if mode == ateapi.DurabilityMode_DURABILITY_MODE_SYNCHRONOUS {
		f.actor.Status.State = ateapi.ActorState_ACTOR_STATE_SUSPENDING
		if f.crashes {
			f.actor.Status.State = ateapi.ActorState_ACTOR_STATE_CRASHED
		}
		return nil, status.Error(codes.DeadlineExceeded, "while uploading external snapshot")
	}
	if f.busy > 0 {
		f.busy--
		return nil, status.Error(codes.Aborted, "another operation is in progress for this actor")
	}
	f.actor.Status.State = ateapi.ActorState_ACTOR_STATE_SUSPENDED
	return &ateapi.SuspendActorResponse{}, nil
}

func (f *slowSave) CreateAtespace(context.Context, *ateapi.CreateAtespaceRequest, ...grpc.CallOption) (*ateapi.Atespace, error) {
	return nil, status.Error(codes.AlreadyExists, "there")
}

func (f *slowSave) CreateActor(context.Context, *ateapi.CreateActorRequest, ...grpc.CallOption) (*ateapi.Actor, error) {
	return nil, status.Error(codes.AlreadyExists, "there")
}

func (f *slowSave) ResumeActor(context.Context, *ateapi.ResumeActorRequest, ...grpc.CallOption) (*ateapi.ResumeActorResponse, error) {
	f.calls = append(f.calls, "resume")
	f.actor.Status.State = ateapi.ActorState_ACTOR_STATE_RUNNING
	return &ateapi.ResumeActorResponse{}, nil
}

func newSlowSave(state ateapi.ActorState) (*slowSave, *ateProvisioner) {
	f := &slowSave{upgradeControl: upgradeControl{actor: &ateapi.Actor{
		Metadata:      &ateapi.ResourceMetadata{Atespace: "dp-abc", Name: "w-w1", Uid: "uid-1", Version: 7},
		ActorTemplate: &ateapi.ObjectRef{Atespace: "dp-abc", Name: "old"},
		Status:        &ateapi.ActorStatus{State: state}}}}
	return f, &ateProvisioner{templateDir: "../../k8s/workspaces", egressFile: "../../k8s/workspaces/egress-policy.yaml",
		pollEvery: time.Millisecond, control: func() (ateapi.ControlClient, func(), error) { return f, func() {}, nil }}
}

func (f *slowSave) asked(prefix string) []string {
	var out []string
	for _, c := range f.calls {
		if strings.HasPrefix(c, prefix) {
			out = append(out, c)
		}
	}
	return out
}

func TestASuspendThatFailedPartWayIsFinished(t *testing.T) {
	f, p := newSlowSave(ateapi.ActorState_ACTOR_STATE_RUNNING)
	f.busy = 2
	if err := p.Suspend(context.Background(), actorRef{"dp-abc", "w-w1"}); err != nil {
		t.Fatal(err)
	}
	if want := []string{"suspend:SYNCHRONOUS", "suspend:ASYNCHRONOUS", "suspend:ASYNCHRONOUS", "suspend:ASYNCHRONOUS"}; !slices.Equal(f.calls, want) {
		t.Fatalf("calls %v, want %v", f.calls, want)
	}
	// One that crashed the actor has nothing left to finish.
	f, p = newSlowSave(ateapi.ActorState_ACTOR_STATE_RUNNING)
	f.crashes = true
	if err := p.Suspend(context.Background(), actorRef{"dp-abc", "w-w1"}); status.Code(err) != codes.DeadlineExceeded || len(f.calls) != 1 {
		t.Fatalf("crashed: %v %v", err, f.calls)
	}
}

// An upgrade doesn't wait for a worker host's upload, and finishes the save an earlier one left behind.
func TestAnUpgradeSavesAWorkerHostWithoutItsUpload(t *testing.T) {
	for _, st := range []ateapi.ActorState{ateapi.ActorState_ACTOR_STATE_RUNNING, ateapi.ActorState_ACTOR_STATE_SUSPENDING} {
		f, p := newSlowSave(st)
		if err := p.Upgrade(context.Background(), actorRef{"dp-abc", "w-w1"}, workerTemplate, egressOptions{}, func(string) {}); err != nil {
			t.Fatalf("%s: %v", st, err)
		}
		if got := f.asked("suspend:"); !slices.Equal(got, []string{"suspend:ASYNCHRONOUS"}) || len(f.asked("repoint:")) != 1 {
			t.Fatalf("%s: calls %v", st, f.calls)
		}
	}
}

func TestAWakeFinishesASaveThatFailedPartWay(t *testing.T) {
	ref := actorRef{"dp-abc", "w-w1"}
	f, p := newSlowSave(ateapi.ActorState_ACTOR_STATE_SUSPENDING)
	if err := p.Provision(context.Background(), ref, workerTemplate, egressOptions{}); err != nil {
		t.Fatal(err)
	}
	if got := f.calls[len(f.calls)-2:]; !slices.Equal(got, []string{"suspend:ASYNCHRONOUS", "resume"}) {
		t.Fatalf("calls %v", f.calls)
	}
	// Still being saved: a worker host's core is told at once.
	f, p = newSlowSave(ateapi.ActorState_ACTOR_STATE_SUSPENDING)
	f.busy = 1
	if err := p.Provision(context.Background(), ref, workerTemplate, egressOptions{}); err == nil || !strings.Contains(err.Error(), "still going to sleep") {
		t.Fatalf("while it is being saved: %v", err)
	}
	if len(f.asked("resume")) != 0 {
		t.Fatalf("calls %v", f.calls)
	}
}

// A crashed worker host whose last save is still being uploaded waits for it, but not for ever.
func TestACrashedWorkerHostWaitsForItsUpload(t *testing.T) {
	ref := actorRef{"dp-abc", "w-w1"}
	crashed := func(ago time.Duration, uploaded bool) (*slowSave, error) {
		f, p := newSlowSave(ateapi.ActorState_ACTOR_STATE_CRASHED)
		f.actor.Status.Crash = &ateapi.ActorCrash{CrashTime: timestamppb.New(time.Now().Add(-ago))}
		f.actor.Status.Snapshots = []*ateapi.Snapshot{savedOn("", 7, true), savedOn("node-1", 8, uploaded)}
		return f, p.Provision(context.Background(), ref, workerTemplate, egressOptions{})
	}
	if f, err := crashed(time.Minute, false); err == nil || len(f.asked("revert")) != 0 {
		t.Fatalf("reverted under its upload: %v %v", err, f.calls)
	}
	f, p := newSlowSave(ateapi.ActorState_ACTOR_STATE_CRASHED)
	f.actor.Status.Crash = &ateapi.ActorCrash{CrashTime: timestamppb.Now()}
	f.actor.Status.Snapshots = []*ateapi.Snapshot{savedOn("node-1", 8, false)}
	if err := p.Upgrade(context.Background(), ref, workerTemplate, egressOptions{}, func(string) {}); err == nil || len(f.asked("revert")) != 0 {
		t.Fatalf("an upgrade reverted it under its upload: %v %v", err, f.calls)
	}
	if f, err := crashed(time.Minute, true); err != nil || len(f.asked("revert")) != 1 {
		t.Fatalf("uploaded: %v %v", err, f.calls)
	}
	if f, err := crashed(crashedSaveWait+time.Minute, false); err != nil || len(f.asked("revert")) != 1 {
		t.Fatalf("waited long enough: %v %v", err, f.calls)
	}
}

func TestAnUploadStillRunningKeepsItsWorker(t *testing.T) {
	w := &ateapi.Worker{Metadata: &ateapi.ResourceMetadata{Name: "worker-1"}, NodeName: "node-1", Status: &ateapi.WorkerStatus{}}
	a := &ateapi.Actor{Status: &ateapi.ActorStatus{State: ateapi.ActorState_ACTOR_STATE_CRASHED, AssignedNode: "node-1",
		Snapshots: []*ateapi.Snapshot{savedOn("node-1", 8, false)}}}
	if emptyWorker(w, []*ateapi.Actor{a}) {
		t.Fatal("a worker whose node has the only copy of a save counts as empty")
	}
	a.Status.Snapshots[0] = savedOn("node-1", 8, true)
	if !emptyWorker(w, []*ateapi.Actor{a}) {
		t.Fatal("a crashed actor with nothing left to upload keeps its worker")
	}
}

// Nobody waits for an idle core that a failed suspend left SUSPENDING: the idle controller finishes it.
func TestIdleFinishesASuspend(t *testing.T) {
	c, a, _, _ := idleSetup(idleWorkspace{}, ateapi.ActorState_ACTOR_STATE_SUSPENDING, quarkActivity{}, nil)
	c.tick(context.Background())
	if !slices.Contains(a.calls, "finish-suspend") {
		t.Fatalf("calls %v", a.calls)
	}
}
