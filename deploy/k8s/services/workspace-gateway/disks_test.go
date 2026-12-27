package main

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/ec2"
	ec2types "github.com/aws/aws-sdk-go-v2/service/ec2/types"
	"github.com/container-storage-interface/spec/lib/go/csi"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// driver is the EBS CSI driver, as far as it is called.
type fakeDiskDriver struct {
	csi.ControllerClient
	csi.NodeClient
	created   *csi.CreateVolumeRequest
	published *csi.ControllerPublishVolumeRequest
	detached  []string
	mounted   *csi.NodePublishVolumeRequest
	err       error
}

func (d *fakeDiskDriver) CreateVolume(_ context.Context, r *csi.CreateVolumeRequest, _ ...grpc.CallOption) (*csi.CreateVolumeResponse, error) {
	d.created = r
	return &csi.CreateVolumeResponse{}, d.err
}

func (d *fakeDiskDriver) ControllerPublishVolume(_ context.Context, r *csi.ControllerPublishVolumeRequest, _ ...grpc.CallOption) (*csi.ControllerPublishVolumeResponse, error) {
	d.published = r
	return &csi.ControllerPublishVolumeResponse{}, d.err
}

func (d *fakeDiskDriver) ControllerUnpublishVolume(_ context.Context, r *csi.ControllerUnpublishVolumeRequest, _ ...grpc.CallOption) (*csi.ControllerUnpublishVolumeResponse, error) {
	d.detached = append(d.detached, r.GetNodeId())
	return &csi.ControllerUnpublishVolumeResponse{}, d.err
}

func (d *fakeDiskDriver) NodePublishVolume(_ context.Context, r *csi.NodePublishVolumeRequest, _ ...grpc.CallOption) (*csi.NodePublishVolumeResponse, error) {
	d.mounted = r
	return &csi.NodePublishVolumeResponse{}, d.err
}

func (d *fakeDiskDriver) NodeGetCapabilities(context.Context, *csi.NodeGetCapabilitiesRequest, ...grpc.CallOption) (*csi.NodeGetCapabilitiesResponse, error) {
	c := func(t csi.NodeServiceCapability_RPC_Type) *csi.NodeServiceCapability {
		return &csi.NodeServiceCapability{Type: &csi.NodeServiceCapability_Rpc{Rpc: &csi.NodeServiceCapability_RPC{Type: t}}}
	}
	return &csi.NodeGetCapabilitiesResponse{Capabilities: []*csi.NodeServiceCapability{
		c(csi.NodeServiceCapability_RPC_STAGE_UNSTAGE_VOLUME), c(csi.NodeServiceCapability_RPC_EXPAND_VOLUME)}}, d.err
}

type fakeDiskNodes map[string]string

func (f fakeDiskNodes) ID(_ context.Context, node string) (string, error) {
	if id, ok := f[node]; ok {
		return id, nil
	}
	if node == "unknown" {
		return "", errors.New("API server away")
	}
	return "", errNodeGone
}

func TestControllerFillsInZoneAndInstance(t *testing.T) {
	d := &fakeDiskDriver{}
	c := &diskController{next: d, nodes: fakeDiskNodes{"ip-10-0-0-1": "i-0abc"}, zone: "us-west-2a"}
	ctx := context.Background()

	if _, err := c.CreateVolume(ctx, &csi.CreateVolumeRequest{Name: "n"}); err != nil {
		t.Fatal(err)
	}
	if got := d.created.GetAccessibilityRequirements().GetRequisite()[0].GetSegments()[diskZoneKey]; got != "us-west-2a" {
		t.Errorf("zone = %q", got)
	}
	if _, err := c.ControllerPublishVolume(ctx, &csi.ControllerPublishVolumeRequest{VolumeId: "vol-1", NodeId: "ip-10-0-0-1"}); err != nil {
		t.Fatal(err)
	}
	if d.published.GetNodeId() != "i-0abc" {
		t.Errorf("attached to %q", d.published.GetNodeId())
	}
	if _, err := c.ControllerPublishVolume(ctx, &csi.ControllerPublishVolumeRequest{NodeId: "gone"}); status.Code(err) != codes.NotFound {
		t.Errorf("attach to a node that is gone: %v", err)
	}
}

func TestDetach(t *testing.T) {
	for _, tc := range []struct {
		node string
		want codes.Code
		sent int
	}{
		{"ip-10-0-0-1", codes.OK, 1},
		{"gone", codes.OK, 0},             // its instance took the attachment along
		{"unknown", codes.Unavailable, 0}, // it may well be there: never claim it is detached
	} {
		d := &fakeDiskDriver{}
		c := &diskController{next: d, nodes: fakeDiskNodes{"ip-10-0-0-1": "i-0abc"}}
		_, err := c.ControllerUnpublishVolume(context.Background(), &csi.ControllerUnpublishVolumeRequest{VolumeId: "vol-1", NodeId: tc.node})
		if status.Code(err) != tc.want || len(d.detached) != tc.sent {
			t.Errorf("%s: %v, %d sent", tc.node, err, len(d.detached))
		}
	}
}

type fakeDiskEC2 struct {
	vols   []ec2types.Volume
	tagErr error
	asked  []*ec2.DescribeVolumesInput
}

func (f *fakeDiskEC2) DescribeVolumes(_ context.Context, in *ec2.DescribeVolumesInput, _ ...func(*ec2.Options)) (*ec2.DescribeVolumesOutput, error) {
	f.asked = append(f.asked, in)
	var out []ec2types.Volume
	for _, v := range f.vols {
		ok := true
		for _, flt := range in.Filters {
			want := flt.Values[0]
			switch name := aws.ToString(flt.Name); name {
			case "volume-id":
				ok = ok && aws.ToString(v.VolumeId) == want
			case "status":
				ok = ok && string(v.State) == want
			case "tag-key":
				ok = ok && diskTag(v, want) != ""
			default:
				ok = ok && diskTag(v, name[len("tag:"):]) == want
			}
		}
		if ok {
			out = append(out, v)
		}
	}
	return &ec2.DescribeVolumesOutput{Volumes: out}, nil
}

func (f *fakeDiskEC2) CreateTags(_ context.Context, in *ec2.CreateTagsInput, _ ...func(*ec2.Options)) (*ec2.CreateTagsOutput, error) {
	if f.tagErr != nil {
		return nil, f.tagErr
	}
	for i := range f.vols {
		if aws.ToString(f.vols[i].VolumeId) == in.Resources[0] {
			f.vols[i].Tags = append(f.vols[i].Tags, in.Tags...)
		}
	}
	return &ec2.CreateTagsOutput{}, nil
}

func diskVol(id string, state ec2types.VolumeState, tags ...string) ec2types.Volume {
	v := ec2types.Volume{VolumeId: aws.String(id), State: state}
	for i := 0; i < len(tags); i += 2 {
		v.Tags = append(v.Tags, ec2types.Tag{Key: aws.String(tags[i]), Value: aws.String(tags[i+1])})
	}
	return v
}

func TestDeletedDisksAreKeptThenSwept(t *testing.T) {
	now := time.Date(2026, 12, 27, 12, 0, 0, 0, time.UTC)
	free := ec2types.VolumeStateAvailable
	old := now.Add(-8 * 24 * time.Hour).Format(time.RFC3339)
	f := &fakeDiskEC2{vols: []ec2types.Volume{
		diskVol("vol-a", free, diskClusterTag, "c"),
		diskVol("vol-b", free, diskClusterTag, "c", diskNameTag, "substrate-1-home"),
		diskVol("vol-old", free, diskClusterTag, "c", diskDeletedTag, old),
		diskVol("vol-attached", ec2types.VolumeStateInUse, diskClusterTag, "c", diskDeletedTag, old),
		diskVol("vol-odd", free, diskClusterTag, "c", diskDeletedTag, "yesterday"),
		diskVol("vol-other", free, diskClusterTag, "other", diskDeletedTag, old),
	}}
	var removed []string
	tr := &diskTrash{ec2: f, cluster: "c", keep: 7 * 24 * time.Hour, now: func() time.Time { return now },
		remove: func(_ context.Context, id string) error { removed = append(removed, id); return nil }}
	d := &fakeDiskDriver{}
	c := &diskController{next: d, trash: tr}
	ctx := context.Background()

	for _, id := range []string{"vol-a", "substrate-1-home", "vol-missing", "vol-other", "vol-a"} {
		if _, err := c.DeleteVolume(ctx, &csi.DeleteVolumeRequest{VolumeId: id}); err != nil {
			t.Fatalf("%s: %v", id, err)
		}
		now = now.Add(time.Hour)
	}
	marked := func(id string) string {
		for _, v := range f.vols {
			if aws.ToString(v.VolumeId) == id {
				return diskTag(v, diskDeletedTag)
			}
		}
		return ""
	}
	if marked("vol-a") != "2026-12-27T12:00:00Z" || marked("vol-b") != "2026-12-27T13:00:00Z" {
		t.Errorf("marks: a %q, b %q", marked("vol-a"), marked("vol-b"))
	}
	if err := tr.sweep(ctx); err != nil {
		t.Fatal(err)
	}
	if len(removed) != 1 || removed[0] != "vol-old" {
		t.Errorf("removed %v, want only vol-old", removed)
	}

	f.tagErr = errors.New("denied")
	f.vols = append(f.vols, diskVol("vol-new", free, diskClusterTag, "c"))
	if _, err := c.DeleteVolume(ctx, &csi.DeleteVolumeRequest{VolumeId: "vol-new"}); status.Code(err) != codes.Unavailable {
		t.Errorf("a disk that can't be marked must not count as deleted: %v", err)
	}
}

func TestNewDiskGoesToItsUser(t *testing.T) {
	for _, tc := range []struct {
		name     string
		group    string
		uid, gid uint32
		want     bool
	}{
		{"new", "1000", 0, 0, true},
		{"used", "1000", 1000, 1000, false},
		{"root's container", "", 0, 0, false},
	} {
		d := &fakeDiskDriver{}
		var chowned bool
		n := &diskNode{next: d, stat: func(string) (uint32, uint32, error) { return tc.uid, tc.gid, nil },
			chown: func(p string, u, g int) error { chowned = p == "/t" && u == 1000 && g == 1000; return nil }}
		_, err := n.NodePublishVolume(context.Background(), &csi.NodePublishVolumeRequest{TargetPath: "/t",
			VolumeCapability: &csi.VolumeCapability{AccessType: &csi.VolumeCapability_Mount{
				Mount: &csi.VolumeCapability_MountVolume{VolumeMountGroup: tc.group}}}})
		if err != nil || chowned != tc.want {
			t.Errorf("%s: chowned %v, err %v", tc.name, chowned, err)
		}
		if d.mounted.GetVolumeCapability().GetMount().GetVolumeMountGroup() != "" {
			t.Errorf("%s: the driver was sent a group it doesn't support", tc.name)
		}
	}
	n := &diskNode{next: &fakeDiskDriver{}}
	resp, err := n.NodeGetCapabilities(context.Background(), nil)
	if err != nil || len(resp.GetCapabilities()) != 2 {
		t.Fatalf("capabilities: %v, %v", resp, err)
	}
}

func TestDiskKubeNodes(t *testing.T) {
	token := filepath.Join(t.TempDir(), "token")
	if err := os.WriteFile(token, []byte("tok\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer tok" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		switch r.URL.Path {
		case "/api/v1/nodes/eks":
			_, _ = w.Write([]byte(`{"spec":{"providerID":"aws:///us-west-2a/i-0123456789abcdef0"}}`))
		case "/api/v1/nodes/kind":
			_, _ = w.Write([]byte(`{"spec":{"providerID":"kind://docker/quark/n"}}`))
		case "/api/v1/nodes/broken":
			w.WriteHeader(http.StatusInternalServerError)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()
	k := &diskKubeNodes{&kubePool{url: srv.URL, tokenFile: token, http: srv.Client()}}
	ctx := context.Background()
	if id, err := k.ID(ctx, "eks"); err != nil || id != "i-0123456789abcdef0" {
		t.Errorf("eks: %q, %v", id, err)
	}
	if _, err := k.ID(ctx, "gone"); !errors.Is(err, errNodeGone) {
		t.Errorf("gone: %v", err)
	}
	for _, n := range []string{"kind", "broken", ""} {
		if _, err := k.ID(ctx, n); err == nil || errors.Is(err, errNodeGone) {
			t.Errorf("%q must be an error, and not a node that is gone: %v", n, err)
		}
	}
}
