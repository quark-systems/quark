package main

import (
	"context"
	"os"
	"strconv"
	"syscall"

	"github.com/container-storage-interface/spec/lib/go/csi"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// node is CSI's Node service for atelet. A new disk's top directory belongs to root. atelet would only give its group to
// the actor's user, and make it group-writable, which sshd and others refuse in a home directory. So this tells atelet
// that it sets the group itself (VOLUME_MOUNT_GROUP), and gives a new disk to that user and group.
type diskNode struct {
	csi.UnimplementedNodeServer
	next  csi.NodeClient
	chown func(path string, uid, gid int) error
	stat  func(path string) (uid, gid uint32, err error)
}

func fileOwner(path string) (uint32, uint32, error) {
	fi, err := os.Stat(path)
	if err != nil {
		return 0, 0, err
	}
	st := fi.Sys().(*syscall.Stat_t)
	return st.Uid, st.Gid, nil
}

func (n *diskNode) NodeGetCapabilities(ctx context.Context, r *csi.NodeGetCapabilitiesRequest) (*csi.NodeGetCapabilitiesResponse, error) {
	resp, err := n.next.NodeGetCapabilities(ctx, r)
	if err != nil {
		return nil, err
	}
	out := &csi.NodeGetCapabilitiesResponse{}
	for _, t := range []csi.NodeServiceCapability_RPC_Type{csi.NodeServiceCapability_RPC_STAGE_UNSTAGE_VOLUME,
		csi.NodeServiceCapability_RPC_VOLUME_MOUNT_GROUP} {
		has := t == csi.NodeServiceCapability_RPC_VOLUME_MOUNT_GROUP
		for _, c := range resp.GetCapabilities() {
			has = has || c.GetRpc().GetType() == t
		}
		if has {
			out.Capabilities = append(out.Capabilities, &csi.NodeServiceCapability{Type: &csi.NodeServiceCapability_Rpc{
				Rpc: &csi.NodeServiceCapability_RPC{Type: t}}})
		}
	}
	return out, nil
}

func (n *diskNode) NodeStageVolume(ctx context.Context, r *csi.NodeStageVolumeRequest) (*csi.NodeStageVolumeResponse, error) {
	takeMountGroup(r.GetVolumeCapability())
	return n.next.NodeStageVolume(ctx, r)
}

func (n *diskNode) NodeUnstageVolume(ctx context.Context, r *csi.NodeUnstageVolumeRequest) (*csi.NodeUnstageVolumeResponse, error) {
	return n.next.NodeUnstageVolume(ctx, r)
}

// NodePublishVolume mounts the disk, and gives it to the actor's user if it still belongs to root, as a new one does.
// The user's id is taken to be its group's, as in the workspace images (dev, 1000:1000): CSI passes only a group.
func (n *diskNode) NodePublishVolume(ctx context.Context, r *csi.NodePublishVolumeRequest) (*csi.NodePublishVolumeResponse, error) {
	group := takeMountGroup(r.GetVolumeCapability())
	resp, err := n.next.NodePublishVolume(ctx, r)
	if err != nil || group == "" {
		return resp, err
	}
	id, err := strconv.ParseUint(group, 10, 31)
	if err != nil {
		return nil, status.Errorf(codes.InvalidArgument, "volume_mount_group %q is not a group id", group)
	}
	uid, gid, err := n.stat(r.GetTargetPath())
	if err != nil {
		return nil, status.Errorf(codes.Internal, "the mounted disk: %v", err)
	}
	if uid == 0 && gid == 0 {
		if err := n.chown(r.GetTargetPath(), int(id), int(id)); err != nil {
			return nil, status.Errorf(codes.Internal, "give the disk to its user: %v", err)
		}
	}
	return resp, nil
}

func (n *diskNode) NodeUnpublishVolume(ctx context.Context, r *csi.NodeUnpublishVolumeRequest) (*csi.NodeUnpublishVolumeResponse, error) {
	return n.next.NodeUnpublishVolume(ctx, r)
}

// takeMountGroup removes the group from what the driver is sent: without the capability, it must not get one.
func takeMountGroup(c *csi.VolumeCapability) string {
	m := c.GetMount()
	if m == nil {
		return ""
	}
	g := m.VolumeMountGroup
	m.VolumeMountGroup = ""
	return g
}
