package main

// Worker hosts with a disk (WORKER_HOST_DISK_GIB): /home/dev, with every clone, build and conversation, is a Substrate
// external volume (an EBS disk through disks.go) instead of a durableDir, whose files are lost with a crashed sandbox
// back to the last save.
//
// Such a host's memory isn't saved when it sleeps: it always starts fresh from its disk, as after a crash or an
// upgrade, and quarkd starts its workers again from their conversations. Saved memory would have to match the disk,
// which nothing takes back with it: Substrate restores an old one over newer files without complaint. It also took a
// 24 GiB host 7 minutes to save and more to upload, which could fail half way.
//
// An actor's volumes can't change, so a host made without a disk keeps none, and one with a disk keeps its size. The core
// is told of the former ("replace"), and makes it anew once it is idle with nothing on it that is only there.

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"maps"
	"regexp"
	"slices"
	"strconv"
	"strings"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/metadata"
)

const (
	workerHomeVolume = "home" // template-quark-worker.yaml
	// Substrate saves a sleeping actor's durableDirs, and can't save an actor that has none. This one stays empty.
	workerSavedVolume = "saved"
	workerSavedPath   = "/var/lib/quark-saved"

	// The CsiDriver: k8s/platform/actor-disks' Service, and the name on its certificate.
	diskCsiDriver  = "quark-disks"
	diskServerName = "actor-disks.agent-system.svc"
	diskServerPort = 10000
)

// workerDisks is what a new worker host's disk is like. gib 0: none.
type workerDisks struct {
	gib        int64
	parameters map[string]string // the CSI driver's own (type, iops, encrypted, ...)
}

// parseDiskParameters reads WORKER_HOST_DISK_PARAMETERS: k=v,k=v.
func parseDiskParameters(s string) (map[string]string, error) {
	out := map[string]string{}
	for _, kv := range strings.FieldsFunc(s, func(r rune) bool { return r == ',' }) {
		k, v, ok := strings.Cut(strings.TrimSpace(kv), "=")
		if !ok || k == "" {
			return nil, errors.New("WORKER_HOST_DISK_PARAMETERS: want k=v,k=v")
		}
		out[k] = v
	}
	return out, nil
}

// class is the ExternalVolumeClass's name. Classes can't be changed, so other parameters are another class.
func (d workerDisks) class() string {
	h := sha256.New()
	for _, k := range slices.Sorted(maps.Keys(d.parameters)) {
		fmt.Fprintf(h, "%s=%s\n", k, d.parameters[k])
	}
	return "quark-disk-" + hex.EncodeToString(h.Sum(nil))[:8]
}

var diskSuffix = regexp.MustCompile(`-disk(\d+)g-([0-9a-f]{8})$`)

// onDisk moves a worker host template's home onto a gib GiB disk of the class, under a name of its own.
func onDisk(tmpl *ateapi.ActorTemplate, gib int64, class string) error {
	for _, v := range tmpl.GetVolumes() {
		if v.GetName() != workerHomeVolume {
			continue
		}
		v.DurableDir = nil
		v.External = &ateapi.ExternalVolumeSource{Template: &ateapi.ExternalVolumeTemplate{
			CapacityBytes: gib << 30, ExternalVolumeClass: &ateapi.ObjectRef{Name: class}}}
		tmpl.Volumes = append(tmpl.Volumes, &ateapi.Volume{Name: workerSavedVolume, DurableDir: &ateapi.DurableDirVolumeSource{}})
		c := tmpl.GetContainers()[0]
		c.VolumeMounts = append(c.VolumeMounts, &ateapi.VolumeMount{Name: workerSavedVolume, MountPath: workerSavedPath})
		if tmpl.SnapshotConfig == nil {
			tmpl.SnapshotConfig = &ateapi.SnapshotConfig{}
		}
		tmpl.SnapshotConfig.PreferredFidelity = ateapi.SnapshotFidelity_SNAPSHOT_FIDELITY_VOLUMES
		tmpl.Metadata.Name += fmt.Sprintf("-disk%dg-%s", gib, strings.TrimPrefix(class, "quark-disk-"))
		return nil
	}
	return fmt.Errorf("the worker host template has no %q volume", workerHomeVolume)
}

// diskOf is the size and class of the disk an actor on this template has; 0 without one.
func diskOf(template string) (gib int64, class string) {
	m := diskSuffix.FindStringSubmatch(template)
	if m == nil {
		return 0, ""
	}
	gib, err := strconv.ParseInt(m[1], 10, 64)
	if err != nil {
		return 0, ""
	}
	return gib, "quark-disk-" + m[2]
}

func hasDisk(a *ateapi.Actor) bool {
	gib, _ := diskOf(a.GetActorTemplate().GetName())
	return gib > 0
}

// workerTemplateFor gives a worker host's template the disk of the host: a (nil: a host to be made) keeps what it has.
func (p *ateProvisioner) workerTemplateFor(tmpl *ateapi.ActorTemplate, a *ateapi.Actor) error {
	gib, class := p.disks.gib, p.disks.class()
	if a != nil {
		gib, class = diskOf(a.GetActorTemplate().GetName())
	}
	if gib == 0 {
		return nil
	}
	return onDisk(tmpl, gib, class)
}

// registerDisks tells Substrate of the disks' driver and class; there already is fine.
func (p *ateProvisioner) registerDisks(ctx context.Context, c ateapi.ControlClient) error {
	if _, err := c.CreateCsiDriver(ctx, &ateapi.CreateCsiDriverRequest{CsiDriver: &ateapi.CsiDriver{
		Metadata: &ateapi.ResourceMetadata{Name: diskCsiDriver}, DriverName: diskDriver,
		ControllerEndpoint: &ateapi.CsiDriverEndpoint{Host: diskServerName + ".cluster.local", Port: diskServerPort},
		Tls:                &ateapi.CsiDriverTlsConfig{ServerName: diskServerName},
	}}); ignoreExists(err) != nil {
		return fmt.Errorf("register the disks' driver: %w", err)
	}
	if _, err := c.CreateExternalVolumeClass(ctx, &ateapi.CreateExternalVolumeClassRequest{ExternalVolumeClass: &ateapi.ExternalVolumeClass{
		Metadata: &ateapi.ResourceMetadata{Name: p.disks.class()},
		Csi: &ateapi.CsiExternalVolumeClass{CsiDriver: &ateapi.ObjectRef{Name: diskCsiDriver},
			Parameters: p.disks.parameters},
	}}); ignoreExists(err) != nil {
		return fmt.Errorf("register the disks' class: %w", err)
	}
	return nil
}

// allowPreview marks each ate-api call as one that may use preview features: external volumes are one. It turns none on;
// ate-api-server's --preview does.
func allowPreview(ctx context.Context, method string, req, reply any, cc *grpc.ClientConn, invoke grpc.UnaryInvoker, opts ...grpc.CallOption) error {
	return invoke(metadata.AppendToOutgoingContext(ctx, "ate-preview-allowed", "true"), method, req, reply, cc, opts...)
}
