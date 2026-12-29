package main

// A Quark Cluster's worker hosts (Quark on Kubernetes, phase 5): each is actor w-<name> in the Cluster's atespace,
// from template quark-worker, made and put to sleep when the core asks. Substrate gives actors no way out except
// HTTP(S) through the egress (no WebSocket, CONNECT or raw TCP), so a worker can't dial its core: this gateway joins
// them. Both actors run workspace-pairing, whose GET /tcp/<port> bridges a WebSocket to a loopback port
// (dialBridgePort): the gateway opens one to the worker's relay (quark-relay accept, workerRelayPort) and one to the
// core's node listener (quarkd's Gate, coreNodePort), knocks on the core with the line the core gave it, and copies
// bytes between the two. The core's one-time nonce in that knock is what keeps anything else on the core's loopback
// from posing as a worker.
//
// The core relinks whenever its link drops (quarkd worker_hosts.rs start_relay); this gateway never redials on its
// own, since a dial through the router resumes a suspended actor.
//
//	GET    /_clusters/<dp>/machines                 [{"name", "id", "state", "node", "disk", "replace"}]
//	GET    /_clusters/<dp>/machines/<name>          one of those, or 404
//	PUT    /_clusters/<dp>/machines/<name>          create or wake it; returns once it runs
//	POST   /_clusters/<dp>/machines/<name>/link     {"knock": "<the core's knock line>"}: 202, joined in the background
//	POST   /_clusters/<dp>/machines/<name>/suspend  put it to sleep (its link goes with it)
//	DELETE /_clusters/<dp>/machines/<name>          gone already is fine; 409 while its last save uploads
//
// All with Bearer CLUSTER_API_TOKEN: Quark Cloud passes on its cores' calls (quark-control, /v1/data-planes/<dp>/
// machines), having checked the core's token for <dp>.

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"regexp"
	"strings"
	"sync"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// workerTemplate is the persona name of a worker's template (template-quark-worker.yaml). loadPersonas leaves it out.
const workerTemplate = "quark-worker"

// workerPrefix starts a worker's actor name, so no machine name can be the core's.
const workerPrefix = "w-"

// coreNodePort is quarkd's node listener in the core (--node-listen, remote_nodes.rs Gate).
const coreNodePort = 8444

// workerRelayPort is where a worker's quark-relay accepts the gateway's connection (workspace-entrypoint, worker role).
const workerRelayPort = 8445

// workerHostSuspendTimeout bounds a worker host's suspend: its memory snapshot (about 7 minutes for 24 GiB) and, when
// that failed part-way, asking again (ateProvisioner.saveActor). The upload goes on after it.
var workerHostSuspendTimeout = 30 * time.Minute

// workerHostWakeTimeout bounds a worker host's wake, which outlives the request that asked for it.
var workerHostWakeTimeout = 10 * time.Minute

// linkBootWait bounds how long a link waits for a just-woken worker's relay to listen.
var linkBootWait = 2 * time.Minute

// noMachineRoom is the answer to waking a worker host while every machine is full. The core tells it by its first words
// from a host that needs repair, and waits (quarkd worker_hosts.rs NO_ROOM).
const noMachineRoom = "no machine has room for the worker host yet; ask again: it starts once one is added or has room"

// machineName is a worker's name as the core gives it (a hosts.yaml machine).
var machineName = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]{0,38}[a-z0-9])?$`)

// workerActors is what the worker routes need of ate-api beyond provisioner (ateProvisioner).
type workerActors interface {
	Actor(ctx context.Context, ref actorRef) (*ateapi.Actor, error)
	Suspend(ctx context.Context, ref actorRef) error
	// SuspendAsync returns once the snapshot is on the node: a worker host's upload takes too long to wait for.
	SuspendAsync(ctx context.Context, ref actorRef) error
	// Revert leaves the actor SUSPENDED at its last durable snapshot (ateProvisioner.Revert).
	Revert(ctx context.Context, atespace, actor string) error
	ListActors(ctx context.Context, atespace string) ([]*ateapi.Actor, error)
}

// bridgeDialer opens a byte stream to a loopback port inside an actor (dialBridgePort).
type bridgeDialer func(ctx context.Context, ref actorRef, port int) (io.ReadWriteCloser, error)

// clusterWorkers holds each worker's live link, so a newer link or a suspend closes the old one.
type clusterWorkers struct {
	actors workerActors
	bridge bridgeDialer
	// hosts is how many worker hosts each core gets (CLUSTER_WORKER_HOSTS), told it with its settings; idleMinutes how
	// long one sits idle before the core puts it to sleep (CLUSTER_WORKER_IDLE_MINUTES), 0 for quarkd's default.
	hosts, idleMinutes int
	disks              bool // new worker hosts get a disk

	mu    sync.Mutex
	links map[actorRef]*workerLink
}

type workerLink struct {
	mu      sync.Mutex
	closed  bool
	closers []io.Closer
}

func (l *workerLink) close() {
	l.mu.Lock()
	cs := l.closers
	l.closed, l.closers = true, nil
	l.mu.Unlock()
	for _, c := range cs {
		_ = c.Close()
	}
}

// add registers c with l, closing it at once if l was closed meanwhile (a newer link or a suspend). False then.
func (l *workerLink) add(c io.Closer) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.closed {
		_ = c.Close()
		return false
	}
	l.closers = append(l.closers, c)
	return true
}

func workerRef(dp, name string) actorRef {
	return actorRef{atespace: clusterRef(dp).atespace, name: workerPrefix + name}
}

type machineJSON struct {
	Name  string `json:"name"`
	ID    string `json:"id"`
	State string `json:"state"`
	Node  string `json:"node,omitempty"` // the Kubernetes node it runs on; none while asleep
	// Disk: its files are on a disk and outlive a crash. Replace: it has none, and one made now would (worker_disks.go).
	Disk    bool `json:"disk,omitempty"`
	Replace bool `json:"replace,omitempty"`
}

func (cw *clusterWorkers) machineOf(a *ateapi.Actor) machineJSON {
	return machineJSON{
		Disk:    hasDisk(a),
		Replace: cw.disks && !hasDisk(a),
		Name:    strings.TrimPrefix(a.GetMetadata().GetName(), workerPrefix),
		ID:      a.GetMetadata().GetUid(),
		State:   strings.ToLower(strings.TrimPrefix(a.GetStatus().GetState().String(), "ACTOR_STATE_")),
		Node:    a.GetStatus().GetWorkerAssignment().GetNodeName(),
	}
}

// serveMachines is /_clusters/<dp>/machines[/<name>[/<action>]], already authorized; rest is what follows /machines.
func (c *clusters) serveMachines(w http.ResponseWriter, r *http.Request, dp, rest string) {
	if c.workers == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster runs no worker hosts")
		return
	}
	if rest == "" || rest == "/" {
		if r.Method != http.MethodGet {
			clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
			return
		}
		c.listMachines(w, r, dp)
		return
	}
	name, action, _ := strings.Cut(strings.TrimPrefix(rest, "/"), "/")
	if !machineName.MatchString(name) {
		clusterError(w, http.StatusBadRequest, "bad_request", "not a machine name")
		return
	}
	ref := workerRef(dp, name)
	switch {
	case action == "" && r.Method == http.MethodGet:
		a, err := c.workers.actors.Actor(r.Context(), ref)
		if status.Code(err) == codes.NotFound {
			clusterError(w, http.StatusNotFound, "not_found", "no such machine")
			return
		} else if err != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		}
		writeJSON(w, c.workers.machineOf(a))
	case action == "" && r.Method == http.MethodPut:
		// {"project": id} makes it a host for that project's workers alone, with its secrets (project_secrets.go).
		// No body, or an older core: a host for any project.
		var body struct {
			Project *string `json:"project"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil && !errors.Is(err, io.EOF) {
			clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"project\": ...} or no body")
			return
		}
		if body.Project != nil {
			if *body.Project != "" && !projectID.MatchString(*body.Project) {
				clusterError(w, http.StatusBadRequest, "bad_request", "not a project id")
				return
			}
			if c.secrets != nil {
				if err := c.secrets.PinMachine(r.Context(), dp, name, *body.Project); err != nil {
					clusterError(w, http.StatusBadGateway, "provision_failed", "the host's project: "+err.Error())
					return
				}
			}
		}
		if marked, err := c.marked(r.Context(), dp); err != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		} else if marked {
			clusterError(w, http.StatusConflict, "deleting", errClusterDeleting.Error())
			return
		}
		opts, err := c.coreEgress(r.Context(), dp)
		if err == nil {
			opts, err = c.workerEgress(r.Context(), dp, name, opts)
		}
		if err != nil {
			clusterError(w, http.StatusBadGateway, "provision_failed", "the org's agents: "+err.Error())
			return
		}
		// The wake runs on when the core goes away: the core's own snapshot cuts its connections, and a wake
		// cancelled with one left the host asleep, or running with nobody asking for its link.
		ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), workerHostWakeTimeout)
		defer cancel()
		if err := c.g.prov.Provision(ctx, ref, workerTemplate, opts); err != nil {
			slog.Error("worker provision", "dp", dp, "machine", name, "err", err)
			if status.Code(err) == codes.ResourceExhausted {
				clusterError(w, http.StatusServiceUnavailable, "no_room", noMachineRoom)
				return
			}
			clusterError(w, http.StatusBadGateway, "provision_failed", err.Error())
			return
		}
		// A deletion on the other replica may have marked the entry while the
		// host was being made: take exactly this host back, and refuse.
		if marked, err := c.marked(ctx, dp); err != nil {
			slog.Warn("worker provision: reading its entry after making it", "dp", dp, "err", err)
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		} else if marked {
			if err := c.g.prov.Delete(ctx, ref); err != nil {
				slog.Error("worker provision: taking back the host of a deleted Cluster", "dp", dp, "machine", name, "err", err)
			}
			clusterError(w, http.StatusConflict, "deleting", errClusterDeleting.Error())
			return
		}
		a, err := c.workers.actors.Actor(r.Context(), ref)
		if err != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		}
		writeJSON(w, c.workers.machineOf(a))
	case action == "" && r.Method == http.MethodDelete:
		// Only the core's repair deletes one host, once a revert didn't help. It must not outrun a save that is still
		// being uploaded either: deleting the actor deletes its snapshots. The core keeps waking the host meanwhile.
		if a, err := c.workers.actors.Actor(r.Context(), ref); err == nil && awaitsSave(a) {
			clusterError(w, http.StatusConflict, "cannot_delete", "its last save is still being uploaded")
			return
		}
		c.workers.drop(ref)
		if err := c.g.prov.Delete(r.Context(), ref); err != nil {
			clusterError(w, http.StatusBadGateway, "delete_failed", err.Error())
			return
		}
		w.WriteHeader(http.StatusNoContent)
	case action == "suspend" && r.Method == http.MethodPost:
		if _, err := c.workers.actors.Actor(r.Context(), ref); status.Code(err) == codes.NotFound {
			clusterError(w, http.StatusNotFound, "not_found", "no such machine")
			return
		} else if err != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		}
		c.workers.drop(ref)
		// The suspend runs on, apart from this request: a big worker host's snapshot takes minutes, longer than the
		// core waits, and a suspend cancelled part-way can leave the actor SUSPENDING for good. The core reads the
		// machine's state to see it asleep.
		go func() {
			ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), workerHostSuspendTimeout)
			defer cancel()
			err := c.workers.actors.SuspendAsync(ctx, ref)
			if err != nil && status.Code(err) != codes.FailedPrecondition { // already suspended
				slog.Warn("worker host suspend failed", "atespace", ref.atespace, "actor", ref.name, "err", err)
			}
		}()
		w.WriteHeader(http.StatusAccepted)
	case action == "revert" && r.Method == http.MethodPost:
		// The core's repair of a worker host that won't come up (quarkd worker_hosts.rs Doctor): its broken run
		// is thrown away and it sleeps at its last saved snapshot, to be woken again. Substrate refuses some
		// states (a stuck SUSPENDING); the core then replaces the host, unless it may have work of its own. A host
		// whose newest save is still being uploaded is not reverted: that would throw the save away.
		if a, err := c.workers.actors.Actor(r.Context(), ref); err == nil && awaitsSave(a) {
			clusterError(w, http.StatusConflict, "cannot_revert", "its last save is still being uploaded")
			return
		}
		c.workers.drop(ref)
		err := c.workers.actors.Revert(r.Context(), ref.atespace, ref.name)
		switch status.Code(err) {
		case codes.OK:
			slog.Info("worker host reverted", "atespace", ref.atespace, "actor", ref.name)
			w.WriteHeader(http.StatusNoContent)
		case codes.NotFound:
			clusterError(w, http.StatusNotFound, "not_found", "no such machine")
		case codes.FailedPrecondition:
			clusterError(w, http.StatusConflict, "cannot_revert", err.Error())
		default:
			clusterError(w, http.StatusBadGateway, "revert_failed", err.Error())
		}
	case action == "link" && r.Method == http.MethodPost:
		var body struct {
			Knock string `json:"knock"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&body); err != nil || body.Knock == "" ||
			strings.ContainsAny(body.Knock, "\r\n") {
			clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"knock\": \"<one line>\"}")
			return
		}
		go c.workers.link(dp, ref, body.Knock)
		w.WriteHeader(http.StatusAccepted)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "GET, PUT or DELETE a machine; POST its link, suspend or revert")
	}
}

func (c *clusters) listMachines(w http.ResponseWriter, r *http.Request, dp string) {
	actors, err := c.workers.actors.ListActors(r.Context(), clusterRef(dp).atespace)
	if status.Code(err) == codes.NotFound {
		actors, err = nil, nil
	}
	if err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	out := []machineJSON{}
	for _, a := range actors {
		if strings.HasPrefix(a.GetMetadata().GetName(), workerPrefix) {
			out = append(out, c.workers.machineOf(a))
		}
	}
	writeJSON(w, out)
}

// deleteWorkers removes every worker of a Cluster that is being deleted.
func (c *clusters) deleteWorkers(ctx context.Context, dp string) error {
	if c.workers == nil {
		return nil
	}
	actors, err := c.workers.actors.ListActors(ctx, clusterRef(dp).atespace)
	if status.Code(err) == codes.NotFound {
		return nil
	} else if err != nil {
		return err
	}
	var errs []error
	for _, a := range actors {
		if name := a.GetMetadata().GetName(); strings.HasPrefix(name, workerPrefix) {
			ref := actorRef{atespace: a.GetMetadata().GetAtespace(), name: name}
			c.workers.drop(ref)
			errs = append(errs, c.g.prov.Delete(ctx, ref))
		}
	}
	return errors.Join(errs...)
}

func (cw *clusterWorkers) drop(ref actorRef) {
	cw.mu.Lock()
	l := cw.links[ref]
	delete(cw.links, ref)
	cw.mu.Unlock()
	if l != nil {
		l.close()
	}
}

// link joins the worker's relay to the core's node listener: worker first (it may still be booting), then the knock,
// then bytes both ways until either side closes.
func (cw *clusterWorkers) link(dp string, ref actorRef, knock string) {
	log := slog.With("dp", dp, "machine", ref.name)
	l := &workerLink{}
	cw.mu.Lock()
	old := cw.links[ref]
	cw.links[ref] = l
	cw.mu.Unlock()
	if old != nil {
		old.close()
	}
	fail := func(msg string, err error) {
		log.Warn("worker link: "+msg, "err", err)
		cw.mu.Lock()
		if cw.links[ref] == l {
			delete(cw.links, ref)
		}
		cw.mu.Unlock()
		l.close()
	}

	ctx, cancel := context.WithTimeout(context.Background(), linkBootWait)
	defer cancel()
	worker, err := dialUntil(ctx, func(ctx context.Context) (io.ReadWriteCloser, error) {
		return cw.bridge(ctx, ref, workerRelayPort)
	})
	if err != nil {
		fail("the worker's relay didn't answer", err)
		return
	}
	if !l.add(worker) {
		return
	}
	core, err := cw.bridge(ctx, clusterRef(dp), coreNodePort)
	if err != nil {
		fail("the core's node listener didn't answer", err)
		return
	}
	if !l.add(core) {
		return
	}
	if _, err := io.WriteString(core, knock+"\n"); err != nil {
		fail("knocking", err)
		return
	}
	in := bufio.NewReader(core)
	answer, err := readAnswer(in)
	if err != nil {
		fail("the core's answer", err)
		return
	}
	if !answer.OK {
		fail("the core refused the worker", errors.New(answer.Error))
		return
	}
	log.Info("worker linked")
	done := make(chan struct{}, 2)
	go func() { _, _ = io.Copy(worker, in); done <- struct{}{} }() // in: what the core sent after its answer too
	go func() { _, _ = io.Copy(core, worker); done <- struct{}{} }()
	<-done
	cw.mu.Lock()
	if cw.links[ref] == l {
		delete(cw.links, ref)
	}
	cw.mu.Unlock()
	l.close()
	log.Info("worker link closed")
}

// knockAnswer is quark_relay::dial::Answer.
type knockAnswer struct {
	OK    bool   `json:"ok"`
	Error string `json:"error"`
}

// readAnswer reads the core's one-line answer to a knock (quark_relay::dial::read_line's limit).
func readAnswer(r *bufio.Reader) (knockAnswer, error) {
	var a knockAnswer
	line, err := r.ReadSlice('\n')
	if err != nil {
		return a, fmt.Errorf("no answer line: %w", err)
	}
	return a, json.Unmarshal(line, &a)
}

// dialUntil retries dial every two seconds until it works or ctx ends.
func dialUntil(ctx context.Context, dial func(context.Context) (io.ReadWriteCloser, error)) (io.ReadWriteCloser, error) {
	for {
		c, err := dial(ctx)
		if err == nil {
			return c, nil
		}
		select {
		case <-ctx.Done():
			return nil, err
		case <-time.After(2 * time.Second):
		}
	}
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}

// ListActors lists an atespace's actors.
func (p *ateProvisioner) ListActors(ctx context.Context, atespace string) ([]*ateapi.Actor, error) {
	c, done, err := p.client()
	if err != nil {
		return nil, err
	}
	defer done()
	var out []*ateapi.Actor
	page := ""
	for {
		res, err := c.ListActors(ctx, &ateapi.ListActorsRequest{Atespace: atespace, Options: &ateapi.ListOptions{PageToken: page}})
		if err != nil {
			return nil, err
		}
		out = append(out, res.GetActors()...)
		if page = res.GetNextPageToken(); page == "" {
			return out, nil
		}
	}
}
