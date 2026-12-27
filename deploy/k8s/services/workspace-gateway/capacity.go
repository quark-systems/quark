package main

// What the worker autoscaler (autoscale.go, a process of its own) needs to know and do in Substrate: how full each
// Worker is, which actors wait for room, and taking an empty Worker out for good. This process is the Substrate owner,
// so the autoscaler, which may change the WorkerPool, asks it instead of holding that right too.
//
// An actor waits for room when its last resume was refused with RESOURCE_EXHAUSTED ("no worker has room for the
// actor"). Whoever wanted it awake tries again (an open tab, the idle controller, a core's worker host), so a refusal
// older than waitingFor, or of an actor that runs by now, no longer counts.
//
// META#waiting-actors in the users table: `wait#<atespace>/<actor>`, when it was last refused (unix seconds).
//
//	GET  /_capacity                    {"workers": [...], "waiting": [...]}
//	POST /_capacity/<worker>/retire    204: nothing is on it and nothing will be placed there again;
//	                                   409: something is on it, and it stays in use
//
// Both with Bearer CAPACITY_API_TOKEN. Without one there are no such paths, and no refusals are recorded.

import (
	"context"
	"crypto/subtle"
	"errors"
	"log/slog"
	"net/http"
	"regexp"
	"strconv"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

const (
	capacityPath = "/_capacity"
	waitingKey   = "META#waiting-actors"
	waitingAttr  = "wait#"
	// waitingFor outlasts the slowest retry: the idle controller's and a worker host's are a minute apart.
	waitingFor = 3 * time.Minute
)

// A Worker's name: the UID of its pod.
var workerName = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$`)

// roomJSON is an amount of what Substrate places by.
type roomJSON struct {
	CPU    int64 `json:"cpu_millicores"`
	Memory int64 `json:"memory_bytes"`
	Actors int64 `json:"actors"`
}

type capacityWorker struct {
	Name      string   `json:"name"` // its pod's UID
	Namespace string   `json:"namespace"`
	Pool      string   `json:"pool"`
	State     string   `json:"state"` // active, unavailable, draining
	Capacity  roomJSON `json:"capacity"`
	Allocated roomJSON `json:"allocated"`
	// Empty: no actor is on it, and none keeps a snapshot on its node that isn't in object storage alone yet.
	Empty bool `json:"empty"`
}

type waitingActor struct {
	Actor string   `json:"actor"` // <atespace>/<name>
	Needs roomJSON `json:"needs"` // its limits and its sandbox's overhead
}

type capacityJSON struct {
	Workers []capacityWorker `json:"workers"`
	Waiting []waitingActor   `json:"waiting"`
}

type waitingStore interface {
	Refused(ctx context.Context, ref actorRef, at time.Time) error
	// Waiting is when each actor was last refused; Forget drops some.
	Waiting(ctx context.Context) (map[actorRef]time.Time, error)
	Forget(ctx context.Context, refs []actorRef) error
}

// capacityActors is what capacity needs of ate-api (ateProvisioner).
type capacityActors interface {
	Workers(ctx context.Context) ([]*ateapi.Worker, error)
	WorkerActors(ctx context.Context, worker string) ([]actorRef, error)
	ListActors(ctx context.Context, atespace string) ([]*ateapi.Actor, error)
	TemplateLimits(ctx context.Context, template *ateapi.ObjectRef) (*ateapi.Resources, error)
	SetWorkerAvailable(ctx context.Context, worker string, available bool) error
	DrainWorker(ctx context.Context, worker string) error
}

type capacity struct {
	token  string
	actors capacityActors
	store  waitingStore
	now    func() time.Time
}

// refused records that ref found no room (ateProvisioner.noRoom).
func (c *capacity) refused(ref actorRef) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := c.store.Refused(ctx, ref, c.now()); err != nil {
		slog.Warn("capacity: record a waiting actor", "actor", ref.atespace+"/"+ref.name, "err", err)
	}
}

func (c *capacity) authorized(r *http.Request) bool {
	got, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
	return ok && c.token != "" && subtle.ConstantTimeCompare([]byte(got), []byte(c.token)) == 1
}

func (c *capacity) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "the autoscaler's token is required")
		return
	}
	if r.URL.Path == capacityPath {
		if r.Method != http.MethodGet {
			clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
			return
		}
		out, err := c.read(r.Context())
		if err != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		}
		writeJSON(w, out)
		return
	}
	name, ok := strings.CutSuffix(strings.TrimPrefix(r.URL.Path, capacityPath+"/"), "/retire")
	if !ok || !workerName.MatchString(name) {
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	if r.Method != http.MethodPost {
		clusterError(w, http.StatusMethodNotAllowed, "method", "POST")
		return
	}
	switch retired, err := c.retire(r.Context(), name); {
	case err != nil:
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
	case !retired:
		clusterError(w, http.StatusConflict, "in_use", "something is on that worker")
	default:
		slog.Info("worker retired", "worker", name)
		w.WriteHeader(http.StatusNoContent)
	}
}

func (c *capacity) read(ctx context.Context) (*capacityJSON, error) {
	workers, err := c.actors.Workers(ctx)
	if err != nil {
		return nil, err
	}
	actors, err := c.actors.ListActors(ctx, "") // every atespace's
	if err != nil {
		return nil, err
	}
	refused, err := c.store.Waiting(ctx)
	if err != nil {
		return nil, err
	}
	out := &capacityJSON{Workers: []capacityWorker{}, Waiting: []waitingActor{}}
	var fixed, perGiB int64 // the largest sandbox overhead of any Worker
	for _, w := range workers {
		st := w.GetStatus()
		out.Workers = append(out.Workers, capacityWorker{Name: w.GetMetadata().GetName(), Namespace: w.GetWorkerNamespace(),
			Pool: w.GetWorkerPool(), State: strings.ToLower(strings.TrimPrefix(st.GetState().String(), "WORKER_STATE_")),
			Capacity: roomOf(st.GetCapacity()), Allocated: roomOf(st.GetAllocated()), Empty: emptyWorker(w, actors)})
		for _, class := range st.GetSandboxClasses() {
			o := class.GetDefaultRuntime().GetActorOverhead()
			fixed, perGiB = max(fixed, o.GetMemoryBytes()), max(perGiB, o.GetMemoryBytesPerGib())
		}
	}
	byRef := map[actorRef]*ateapi.Actor{}
	for _, a := range actors {
		byRef[actorRef{a.GetMetadata().GetAtespace(), a.GetMetadata().GetName()}] = a
	}
	var gone []actorRef
	for ref, at := range refused {
		a := byRef[ref]
		if c.now().Sub(at) > waitingFor || !asleep(a) {
			gone = append(gone, ref)
			continue
		}
		limits, err := c.actors.TemplateLimits(ctx, a.GetActorTemplate())
		if err != nil {
			slog.Warn("capacity: a waiting actor's size", "actor", ref.atespace+"/"+ref.name, "err", err)
			continue
		}
		mem := limits.GetMemoryBytes()
		out.Waiting = append(out.Waiting, waitingActor{Actor: ref.atespace + "/" + ref.name, Needs: roomJSON{
			CPU: limits.GetCpuMillicores(), Memory: mem + fixed + int64(float64(mem)/(1<<30)*float64(perGiB)), Actors: 1}})
	}
	if len(gone) > 0 {
		if err := c.store.Forget(ctx, gone); err != nil {
			slog.Warn("capacity: forget waiting actors", "err", err)
		}
	}
	return out, nil
}

func roomOf(r *ateapi.WorkerResources) roomJSON {
	return roomJSON{CPU: r.GetCpuMillicores(), Memory: r.GetMemoryBytes(), Actors: int64(r.GetActors())}
}

// asleep: the actor exists and is not on a Worker, so a resume of it could still find no room.
func asleep(a *ateapi.Actor) bool {
	if a == nil {
		return false
	}
	st := a.GetStatus().GetState()
	return st == ateapi.ActorState_ACTOR_STATE_SUSPENDED || st == ateapi.ActorState_ACTOR_STATE_UNSPECIFIED
}

// emptyWorker: nothing is lost when w's pod and node go away.
func emptyWorker(w *ateapi.Worker, actors []*ateapi.Actor) bool {
	if w.GetStatus().GetAllocated().GetActors() > 0 {
		return false
	}
	for _, a := range actors {
		st := a.GetStatus()
		if st.GetWorkerAssignment().GetWorker().GetName() == w.GetMetadata().GetName() {
			return false
		}
		// Asleep with its snapshot still on the node: its upload may not be done, and until then the node has the only
		// copy. A crashed actor only remembers its node, unless its last save is still being uploaded from there.
		if st.GetAssignedNode() == w.GetNodeName() && (st.GetState() != ateapi.ActorState_ACTOR_STATE_CRASHED || savePending(a)) {
			return false
		}
	}
	return true
}

func (c *capacity) isEmpty(ctx context.Context, name string) (empty bool, w *ateapi.Worker, err error) {
	workers, err := c.actors.Workers(ctx)
	if err != nil {
		return false, nil, err
	}
	for _, x := range workers {
		if x.GetMetadata().GetName() == name {
			w = x
		}
	}
	if w == nil {
		return false, nil, errors.New("no such worker")
	}
	on, err := c.actors.WorkerActors(ctx, name)
	if err != nil || len(on) > 0 {
		return false, w, err
	}
	actors, err := c.actors.ListActors(ctx, "")
	if err != nil {
		return false, w, err
	}
	return emptyWorker(w, actors), w, nil
}

// retire takes an empty Worker out for good, DRAINING, which only its pod's end follows. Substrate places nothing on an
// UNAVAILABLE Worker, so what the second look doesn't find can't arrive any more; the first spares Workers in use the
// moment out.
func (c *capacity) retire(ctx context.Context, name string) (bool, error) {
	empty, w, err := c.isEmpty(ctx, name)
	if err != nil || !empty {
		return false, err
	}
	if err := c.actors.SetWorkerAvailable(ctx, name, false); err != nil {
		return false, err
	}
	empty, _, err = c.isEmpty(ctx, name)
	if err == nil && empty {
		if err = c.actors.DrainWorker(ctx, name); err == nil {
			return true, nil
		}
	}
	// It stays. Unless it was out before (a node hold, nodes.go), it takes wakes again.
	if w.GetStatus().GetState() == ateapi.WorkerState_WORKER_STATE_ACTIVE {
		bctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		err = errors.Join(err, c.actors.SetWorkerAvailable(bctx, name, true))
	}
	return false, err
}

// --- ate-api (capacityActors) ---

func (p *ateProvisioner) TemplateLimits(ctx context.Context, template *ateapi.ObjectRef) (*ateapi.Resources, error) {
	c, done, err := p.client()
	if err != nil {
		return nil, err
	}
	defer done()
	t, err := c.GetActorTemplate(ctx, &ateapi.GetActorTemplateRequest{ActorTemplate: template})
	return t.GetResources().GetLimits(), err
}

func (p *ateProvisioner) DrainWorker(ctx context.Context, worker string) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	_, err = c.DrainWorker(ctx, &ateapi.DrainWorkerRequest{Worker: &ateapi.ObjectRef{Name: worker}})
	return err
}

// --- DynamoDB (waitingStore) ---

type ddbWaiting struct {
	ddb   nodeHoldDDB
	table string
}

func (d *ddbWaiting) Refused(ctx context.Context, ref actorRef, at time.Time) error {
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.table, Key: key(waitingKey),
		UpdateExpression:          aws.String("SET #a = :t"),
		ExpressionAttributeNames:  map[string]string{"#a": waitingAttr + ref.atespace + "/" + ref.name},
		ExpressionAttributeValues: map[string]types.AttributeValue{":t": n(at.Unix())}})
	return err
}

func (d *ddbWaiting) Waiting(ctx context.Context) (map[actorRef]time.Time, error) {
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, Key: key(waitingKey), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return nil, err
	}
	refs := map[actorRef]time.Time{}
	for k := range out.Item {
		if v, ok := strings.CutPrefix(k, waitingAttr); ok {
			if space, name, ok := strings.Cut(v, "/"); ok {
				refs[actorRef{space, name}] = unix(out.Item, k)
			}
		}
	}
	return refs, nil
}

func (d *ddbWaiting) Forget(ctx context.Context, refs []actorRef) error {
	names, exprs := map[string]string{}, []string{}
	for i, ref := range refs {
		k := "#a" + strconv.Itoa(i)
		names[k] = waitingAttr + ref.atespace + "/" + ref.name
		exprs = append(exprs, k)
	}
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.table, Key: key(waitingKey),
		UpdateExpression: aws.String("REMOVE " + strings.Join(exprs, ", ")), ExpressionAttributeNames: names})
	return err
}
