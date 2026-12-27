package main

import (
	"context"
	"slices"
	"strings"
	"testing"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// diskControl is ate-api for a worker host that may not exist yet, keeping the templates and classes it is given.
type diskControl struct {
	slowSave
	missing   bool
	templates []*ateapi.ActorTemplate
	made      *ateapi.Actor
	class     *ateapi.ExternalVolumeClass
	driver    *ateapi.CsiDriver
}

func (f *diskControl) GetActor(ctx context.Context, in *ateapi.GetActorRequest, o ...grpc.CallOption) (*ateapi.Actor, error) {
	if f.missing {
		return nil, status.Error(codes.NotFound, "no such actor")
	}
	return f.slowSave.GetActor(ctx, in, o...)
}

func (f *diskControl) CreateActorTemplate(_ context.Context, in *ateapi.CreateActorTemplateRequest, _ ...grpc.CallOption) (*ateapi.ActorTemplate, error) {
	f.templates = append(f.templates, in.GetActorTemplate())
	return in.GetActorTemplate(), nil
}

func (f *diskControl) CreateActor(_ context.Context, in *ateapi.CreateActorRequest, _ ...grpc.CallOption) (*ateapi.Actor, error) {
	if !f.missing {
		return nil, status.Error(codes.AlreadyExists, "there")
	}
	f.missing, f.made = false, in.GetActor()
	f.actor.ActorTemplate = in.GetActor().GetActorTemplate()
	return in.GetActor(), nil
}

func (f *diskControl) CreateCsiDriver(_ context.Context, in *ateapi.CreateCsiDriverRequest, _ ...grpc.CallOption) (*ateapi.CsiDriver, error) {
	f.driver = in.GetCsiDriver()
	return nil, status.Error(codes.AlreadyExists, "there")
}

func (f *diskControl) CreateExternalVolumeClass(_ context.Context, in *ateapi.CreateExternalVolumeClassRequest, _ ...grpc.CallOption) (*ateapi.ExternalVolumeClass, error) {
	f.class = in.GetExternalVolumeClass()
	return f.class, nil
}

func newDiskControl(state ateapi.ActorState, template string, gib int64) (*diskControl, *ateProvisioner) {
	s, p := newSlowSave(state)
	f := &diskControl{slowSave: *s}
	f.actor.ActorTemplate.Name = template
	p.disks = workerDisks{gib: gib, parameters: map[string]string{"type": "gp3"}}
	p.control = func() (ateapi.ControlClient, func(), error) { return f, func() {}, nil }
	return f, p
}

var testHost = actorRef{atespace: "dp-abc", name: "w-w1"}

func TestANewWorkerHostGetsADisk(t *testing.T) {
	f, p := newDiskControl(ateapi.ActorState_ACTOR_STATE_SUSPENDED, "", 100)
	f.missing = true
	if err := p.Provision(context.Background(), testHost, workerTemplate, egressOptions{}); err != nil {
		t.Fatal(err)
	}
	tmpl := f.templates[0]
	if name := tmpl.GetMetadata().GetName(); f.made.GetActorTemplate().GetName() != name || !strings.Contains(name, "-disk100g-") {
		t.Errorf("made on %q, template %q", f.made.GetActorTemplate().GetName(), name)
	}
	if got := tmpl.GetSnapshotConfig().GetPreferredFidelity(); got != ateapi.SnapshotFidelity_SNAPSHOT_FIDELITY_VOLUMES {
		t.Errorf("saves %s: memory older than the disk would be restored over it", got)
	}
	var disk *ateapi.ExternalVolumeTemplate
	durable := ""
	for _, v := range tmpl.GetVolumes() {
		if v.GetExternal() != nil && v.GetName() == workerHomeVolume {
			disk = v.GetExternal().GetTemplate()
		}
		if v.GetDurableDir() != nil {
			durable += v.GetName()
		}
	}
	if disk.GetCapacityBytes() != 100<<30 || disk.GetExternalVolumeClass().GetName() != f.class.GetMetadata().GetName() {
		t.Errorf("disk %v, class %v", disk, f.class)
	}
	if durable != workerSavedVolume {
		t.Errorf("durableDirs %q: Substrate can't save an actor without one, and home must not be it", durable)
	}
	if f.driver.GetDriverName() != diskDriver || f.driver.GetTls().GetServerName() == "" {
		t.Errorf("driver %v", f.driver)
	}
}

func TestAWorkerHostKeepsTheVolumesItHas(t *testing.T) {
	_, p := newDiskControl(ateapi.ActorState_ACTOR_STATE_SUSPENDED, "", 100)
	class := p.disks.class()
	for _, tc := range []struct{ name, has, want string }{
		{"made before disks", "workspace-quark-worker-v0", "workspace-quark-worker-v1"},
		{"another size since", "workspace-quark-worker-v0-disk50g-" + strings.TrimPrefix(class, "quark-disk-"), "-disk50g-"},
	} {
		f, p := newDiskControl(ateapi.ActorState_ACTOR_STATE_SUSPENDED, tc.has, 100)
		if err := p.Upgrade(context.Background(), testHost, workerTemplate, egressOptions{}, func(string) {}); err != nil {
			t.Fatalf("%s: %v", tc.name, err)
		}
		got := f.templates[0].GetMetadata().GetName()
		if !strings.Contains(got, tc.want) || strings.Contains(got, "-disk100g") || (diskGiB(got) > 0) != (diskGiB(tc.has) > 0) {
			t.Errorf("%s: moved to %q", tc.name, got)
		}
	}
}

func diskGiB(template string) int64 { gib, _ := diskOf(template); return gib }

func TestACrashedHostWithADiskStartsAtOnce(t *testing.T) {
	f, p := newDiskControl(ateapi.ActorState_ACTOR_STATE_CRASHED, "workspace-quark-worker-v1-disk100g-0a1b2c3d", 100)
	f.actor.Status.Snapshots = []*ateapi.Snapshot{savedOn("node-1", 3, false)} // its last save still uploads: nothing in it
	if err := p.Provision(context.Background(), testHost, workerTemplate, egressOptions{}); err != nil {
		t.Fatal(err)
	}
	if !slices.Contains(f.calls, "resume") {
		t.Errorf("calls %v", f.calls)
	}
}

func TestTheCoreIsToldWhichHostsToMakeAnew(t *testing.T) {
	host := func(template string) *ateapi.Actor {
		return &ateapi.Actor{ActorTemplate: &ateapi.ObjectRef{Name: template}}
	}
	plain, disk := host("workspace-quark-worker-v1"), host("workspace-quark-worker-v1-disk100g-0a1b2c3d")
	for _, tc := range []struct {
		on                bool
		a                 *ateapi.Actor
		hasDisk, tellsNew bool
	}{{true, plain, false, true}, {true, disk, true, false}, {false, plain, false, false}, {false, disk, true, false}} {
		if m := (&clusterWorkers{disks: tc.on}).machineOf(tc.a); m.Disk != tc.hasDisk || m.Replace != tc.tellsNew {
			t.Errorf("disks on %v, %s: %+v", tc.on, tc.a.GetActorTemplate().GetName(), m)
		}
	}
}

func TestDiskParameters(t *testing.T) {
	got, err := parseDiskParameters("type=gp3, encrypted=true")
	if err != nil || got["type"] != "gp3" || got["encrypted"] != "true" {
		t.Errorf("%v, %v", got, err)
	}
	if _, err := parseDiskParameters("gp3"); err == nil {
		t.Error("a word alone was taken")
	}
	if (workerDisks{parameters: got}).class() == (workerDisks{}).class() {
		t.Error("other parameters must be another class: classes can't be changed")
	}
}
