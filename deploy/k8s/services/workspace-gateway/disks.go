package main

// Disks for actors: `workspace-gateway disks`, which lets Substrate give actors AWS EBS disks (its external volumes, a
// preview feature). Substrate speaks CSI itself, without Kubernetes' volume objects, and leaves out what the EBS CSI
// driver needs. This sits in front of an unmodified driver, beside it in the same pod, and fills that in:
//
//   - DISKS_MODE=controller, a TCP server for ate-api-server only (mTLS, its SPIFFE ID): node names become instance ids,
//     disks are made in the one zone the workers run in, and a deleted actor's disk is kept for DISKS_KEEP_DELETED
//     before it goes (disks_trash.go).
//   - DISKS_MODE=node, on each worker node, a socket for atelet: a new disk belongs to the actor's user (disks_node.go).
//
// It has a driver name of its own, so that it doesn't meet the cluster's own EBS CSI driver on the kubelet's plugin
// path. On kind the driver behind it is the CSI hostpath one, with node names and zones left alone.

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"regexp"
	"strings"
	"syscall"
	"time"

	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/service/ec2"
	"github.com/container-storage-interface/spec/lib/go/csi"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"
)

// diskDriver is what CsiDriver.driverName and the kubelet plugin directory are called.
const diskDriver = "disk.csi.quark.dev"

// diskZoneKey is the topology segment the EBS CSI driver takes an availability zone from.
const diskZoneKey = "topology.kubernetes.io/zone"

// errNodeGone: Kubernetes has no such node any more.
var errNodeGone = errors.New("node is gone")

func disksMain() error {
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
	defer stop()
	conn, err := grpc.NewClient("unix://"+env("DISKS_DRIVER_SOCKET", "/driver/csi.sock"),
		grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		return err
	}
	defer func() { _ = conn.Close() }()

	var srv *grpc.Server
	var lis net.Listener
	switch mode := os.Getenv("DISKS_MODE"); mode {
	case "controller":
		tlsCfg, err := diskServerTLS(env("SERVER_CERT", "/run/servicedns/credential-bundle.pem"),
			env("CLIENT_CA", "/run/podidentity/trust-bundle.pem"),
			env("CALLER_SPIFFE_ID", "spiffe://cluster.local/ns/ate-system/sa/ate-api-server"))
		if err != nil {
			return fmt.Errorf("tls: %w", err)
		}
		srv = grpc.NewServer(grpc.Creds(credentials.NewTLS(tlsCfg)), grpc.UnaryInterceptor(logDiskCalls))
		c := &diskController{next: csi.NewControllerClient(conn), nodes: diskNodeNames{}, zone: os.Getenv("DISKS_ZONE")}
		if os.Getenv("DISKS_PROVIDER") == "aws" {
			if c.zone == "" {
				return errors.New("DISKS_ZONE is required with DISKS_PROVIDER=aws: a disk can only be used in its own zone")
			}
			keep, err := time.ParseDuration(env("DISKS_KEEP_DELETED", "168h"))
			if err != nil || keep <= 0 {
				return fmt.Errorf("DISKS_KEEP_DELETED: want a positive duration, got %q", os.Getenv("DISKS_KEEP_DELETED"))
			}
			if c.nodes, err = newDiskKubeNodes(); err != nil {
				return err
			}
			awsCfg, err := config.LoadDefaultConfig(ctx)
			if err != nil {
				return err
			}
			cluster := os.Getenv("DISKS_CLUSTER")
			if cluster == "" {
				return errors.New("DISKS_CLUSTER is required with DISKS_PROVIDER=aws: it is how this cluster's disks are told apart")
			}
			t := &diskTrash{ec2: ec2.NewFromConfig(awsCfg), cluster: cluster, keep: keep, now: time.Now, remove: c.remove}
			c.trash = t
			go t.sweepEvery(ctx, time.Hour)
		}
		csi.RegisterControllerServer(srv, c)
		csi.RegisterIdentityServer(srv, &diskIdentity{next: csi.NewIdentityClient(conn)})
		if lis, err = net.Listen("tcp", env("LISTEN_ADDR", ":10000")); err != nil {
			return err
		}
	case "node":
		srv = grpc.NewServer(grpc.UnaryInterceptor(logDiskCalls))
		csi.RegisterNodeServer(srv, &diskNode{next: csi.NewNodeClient(conn), chown: os.Chown, stat: fileOwner})
		csi.RegisterIdentityServer(srv, &diskIdentity{next: csi.NewIdentityClient(conn)})
		socket := env("DISKS_SOCKET", "/plugin/csi.sock")
		if err := os.Remove(socket); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
		if lis, err = net.Listen("unix", socket); err != nil {
			return err
		}
	default:
		return fmt.Errorf("DISKS_MODE must be controller or node, not %q", mode)
	}

	// Plain HTTP health on its own port: kubelet probes can't present the client certificate gRPC requires. Ready is the
	// driver's own answer.
	id := csi.NewIdentityClient(conn)
	health := &http.Server{Addr: env("HEALTH_ADDR", ":9091"), ReadHeaderTimeout: 5 * time.Second,
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path == "/readyz" {
				pctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
				defer cancel()
				if _, err := id.Probe(pctx, &csi.ProbeRequest{}); err != nil {
					http.Error(w, "driver not ready", http.StatusServiceUnavailable)
					return
				}
			}
			w.WriteHeader(http.StatusOK)
		})}
	go func() {
		if err := health.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
			slog.Error("health", "err", err)
		}
	}()
	go func() {
		<-ctx.Done()
		_ = health.Close()
		t := time.AfterFunc(20*time.Second, srv.Stop)
		srv.GracefulStop()
		t.Stop()
	}()
	slog.Info("listening", "addr", lis.Addr().String(), "driver", diskDriver)
	return srv.Serve(lis)
}

// diskNodeIDs turns the Kubernetes node name Substrate sends into the id the driver knows the node by.
type diskNodeIDs interface {
	ID(ctx context.Context, node string) (string, error)
}

// diskNodeNames is for drivers that go by the node's name.
type diskNodeNames struct{}

func (diskNodeNames) ID(_ context.Context, node string) (string, error) { return node, nil }

// controller is the part of CSI's Controller service Substrate calls. Anything else is Unimplemented, on purpose: a call
// that a later Substrate starts to make should be looked at here first.
type diskController struct {
	csi.UnimplementedControllerServer
	next  csi.ControllerClient
	nodes diskNodeIDs
	zone  string     // where disks are made; empty: the driver's choice
	trash *diskTrash // nil: DeleteVolume deletes at once
}

// ControllerGetCapabilities names only what is implemented here.
func (c *diskController) ControllerGetCapabilities(ctx context.Context, r *csi.ControllerGetCapabilitiesRequest) (*csi.ControllerGetCapabilitiesResponse, error) {
	resp, err := c.next.ControllerGetCapabilities(ctx, r)
	if err != nil {
		return nil, err
	}
	out := &csi.ControllerGetCapabilitiesResponse{}
	for _, capability := range resp.GetCapabilities() {
		switch capability.GetRpc().GetType() {
		case csi.ControllerServiceCapability_RPC_CREATE_DELETE_VOLUME, csi.ControllerServiceCapability_RPC_PUBLISH_UNPUBLISH_VOLUME:
			out.Capabilities = append(out.Capabilities, capability)
		}
	}
	return out, nil
}

// CreateVolume asks for the workers' zone. Substrate names none, and the driver would then pick any.
func (c *diskController) CreateVolume(ctx context.Context, r *csi.CreateVolumeRequest) (*csi.CreateVolumeResponse, error) {
	if c.zone != "" {
		here := []*csi.Topology{{Segments: map[string]string{diskZoneKey: c.zone}}}
		r.AccessibilityRequirements = &csi.TopologyRequirement{Requisite: here, Preferred: here}
	}
	return c.next.CreateVolume(ctx, r)
}

func (c *diskController) ControllerPublishVolume(ctx context.Context, r *csi.ControllerPublishVolumeRequest) (*csi.ControllerPublishVolumeResponse, error) {
	id, err := c.nodes.ID(ctx, r.GetNodeId())
	if errors.Is(err, errNodeGone) {
		return nil, status.Errorf(codes.NotFound, "node %s: %v", r.GetNodeId(), err)
	}
	if err != nil {
		return nil, status.Errorf(codes.Unavailable, "node %s: %v", r.GetNodeId(), err)
	}
	r.NodeId = id
	return c.next.ControllerPublishVolume(ctx, r)
}

// ControllerUnpublishVolume detaches. With the node gone its instance is too, or is going, and AWS detaches what a
// terminated instance had. If it isn't, the disk stays attached to it and the next attach fails rather than sharing it.
func (c *diskController) ControllerUnpublishVolume(ctx context.Context, r *csi.ControllerUnpublishVolumeRequest) (*csi.ControllerUnpublishVolumeResponse, error) {
	id, err := c.nodes.ID(ctx, r.GetNodeId())
	if errors.Is(err, errNodeGone) {
		return &csi.ControllerUnpublishVolumeResponse{}, nil
	}
	if err != nil {
		return nil, status.Errorf(codes.Unavailable, "node %s: %v", r.GetNodeId(), err)
	}
	r.NodeId = id
	return c.next.ControllerUnpublishVolume(ctx, r)
}

// DeleteVolume puts the disk in the trash. Substrate deletes an actor's disk with the actor, and a worker host's holds
// work that may be nowhere else.
func (c *diskController) DeleteVolume(ctx context.Context, r *csi.DeleteVolumeRequest) (*csi.DeleteVolumeResponse, error) {
	if c.trash == nil {
		return c.next.DeleteVolume(ctx, r)
	}
	if err := c.trash.put(ctx, r.GetVolumeId()); err != nil {
		return nil, status.Errorf(codes.Unavailable, "keep the deleted disk %s: %v", r.GetVolumeId(), err)
	}
	return &csi.DeleteVolumeResponse{}, nil
}

// remove deletes a disk for good (trash.sweep).
func (c *diskController) remove(ctx context.Context, volumeID string) error {
	_, err := c.next.DeleteVolume(ctx, &csi.DeleteVolumeRequest{VolumeId: volumeID})
	return err
}

// awsProviderID is a node's spec.providerID on EKS: aws:///us-west-2a/i-0123456789abcdef0.
var awsProviderID = regexp.MustCompile(`^aws:///[a-z0-9-]+/(i-[0-9a-f]+)$`)

// diskKubeNodes reads a node's instance id from the Kubernetes API. Nothing is cached: a node name can come back as
// another instance, and an attach is rare.
type diskKubeNodes struct{ kube *kubePool }

func newDiskKubeNodes() (*diskKubeNodes, error) {
	k, err := newKubePool("", "")
	return &diskKubeNodes{k}, err
}

func (k *diskKubeNodes) ID(ctx context.Context, node string) (string, error) {
	if node == "" {
		return "", errors.New("no node name")
	}
	var n struct {
		Spec struct {
			ProviderID string `json:"providerID"`
		} `json:"spec"`
	}
	err := k.kube.call(ctx, "/api/v1/nodes/"+url.PathEscape(node), nil, &n)
	var h httpError
	if errors.As(err, &h) && h.code == http.StatusNotFound {
		return "", errNodeGone
	}
	if err != nil {
		return "", err
	}
	m := awsProviderID.FindStringSubmatch(n.Spec.ProviderID)
	if m == nil {
		return "", fmt.Errorf("providerID %q names no EC2 instance", n.Spec.ProviderID)
	}
	return m[1], nil
}

// logDiskCalls logs what changes a disk, and every failure. Requests hold no secrets: Substrate sends none.
func logDiskCalls(ctx context.Context, req any, info *grpc.UnaryServerInfo, h grpc.UnaryHandler) (any, error) {
	start := time.Now()
	resp, err := h(ctx, req)
	method := info.FullMethod[strings.LastIndex(info.FullMethod, "/")+1:]
	args := []any{"method", method, "took", time.Since(start).Round(time.Millisecond).String()}
	if v, ok := req.(interface{ GetVolumeId() string }); ok {
		args = append(args, "volume", v.GetVolumeId())
	}
	if v, ok := req.(interface{ GetNodeId() string }); ok {
		args = append(args, "node", v.GetNodeId())
	}
	switch {
	case err != nil:
		slog.Warn("call failed", append(args, "err", err)...)
	case !strings.Contains(method, "Get") && method != "Probe":
		slog.Info("call", args...)
	}
	return resp, err
}

// identity answers for the driver under diskDriver.
type diskIdentity struct {
	csi.UnimplementedIdentityServer
	next csi.IdentityClient
}

func (i *diskIdentity) GetPluginInfo(ctx context.Context, r *csi.GetPluginInfoRequest) (*csi.GetPluginInfoResponse, error) {
	resp, err := i.next.GetPluginInfo(ctx, r)
	if err != nil {
		return nil, err
	}
	return &csi.GetPluginInfoResponse{Name: diskDriver, VendorVersion: resp.GetVendorVersion()}, nil
}

func (i *diskIdentity) GetPluginCapabilities(ctx context.Context, r *csi.GetPluginCapabilitiesRequest) (*csi.GetPluginCapabilitiesResponse, error) {
	return i.next.GetPluginCapabilities(ctx, r)
}

func (i *diskIdentity) Probe(ctx context.Context, r *csi.ProbeRequest) (*csi.ProbeResponse, error) {
	return i.next.Probe(ctx, r)
}

// diskServerTLS presents the pod's servicedns certificate, whose name ate-api-server checks (CsiDriver tls.serverName), and
// requires a podidentity client certificate carrying ate-api-server's SPIFFE ID: whoever can call this can delete every
// disk. Files are re-read per handshake: kubelet rotates them in place.
func diskServerTLS(certFile, clientCAFile, callerID string) (*tls.Config, error) {
	loadPool := func() (*x509.CertPool, error) {
		pem, err := os.ReadFile(clientCAFile)
		if err != nil {
			return nil, err
		}
		p := x509.NewCertPool()
		if !p.AppendCertsFromPEM(pem) {
			return nil, fmt.Errorf("no certificates in %s", clientCAFile)
		}
		return p, nil
	}
	loadCert := func(*tls.ClientHelloInfo) (*tls.Certificate, error) {
		b, err := os.ReadFile(certFile)
		if err != nil {
			return nil, err
		}
		c, err := tls.X509KeyPair(b, b) // credential bundle: key + chain in one PEM
		return &c, err
	}
	if _, err := loadPool(); err != nil { // fail fast on a missing projection
		return nil, err
	}
	if _, err := loadCert(nil); err != nil {
		return nil, err
	}
	return &tls.Config{MinVersion: tls.VersionTLS13, GetConfigForClient: func(*tls.ClientHelloInfo) (*tls.Config, error) {
		pool, err := loadPool()
		if err != nil {
			return nil, err
		}
		return &tls.Config{MinVersion: tls.VersionTLS13, NextProtos: []string{"h2"}, GetCertificate: loadCert,
			ClientAuth: tls.RequireAndVerifyClientCert, ClientCAs: pool, VerifyConnection: requireURISAN(callerID)}, nil
	}}, nil
}

func requireURISAN(want string) func(tls.ConnectionState) error {
	return func(cs tls.ConnectionState) error {
		if len(cs.PeerCertificates) == 0 {
			return errors.New("client certificate required")
		}
		for _, u := range cs.PeerCertificates[0].URIs {
			if u.String() == want {
				return nil
			}
		}
		return fmt.Errorf("client certificate is not %s", want)
	}
}
