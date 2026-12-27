package main

// Nodes that take no new wakes, for Quark Cloud's instance admin (/console/instance/fleet). A held node keeps what runs
// on it; the next wake of anything that sleeps goes to another node, so it empties as its runtimes fall asleep.
//
// Substrate places actors only on ACTIVE Workers, so a hold is every Worker (ateom pod) on the node marked UNAVAILABLE,
// which leaves its actors alone. Substrate's own controller marks a Ready pod's Worker ACTIVE again on any change of the
// pod, and a new pod may start there, so the gateway puts holds back every nodeHoldEvery. One replica at a time, under a
// lease (META#held-nodes-lease): a hold and a release passing each other could leave a Worker out with no record of it.
//
// META#held-nodes in the users table: `hold#<node>` {since, by} for each held node, and `marked`, the Workers a hold
// made UNAVAILABLE. Only those are given back on release: one that Substrate itself took out stays out.
//
//	GET    /_nodes               {"nodes": [{"name", "workers", "taking", "held": {"since", "by"} | null}]}
//	PUT    /_nodes/<node>/hold   {"by": "<who>"}: 204
//	DELETE /_nodes/<node>/hold   204
//
// All with Bearer CLUSTER_API_TOKEN.

import (
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

const (
	nodesPath     = "/_nodes"
	nodeHoldKey   = "META#held-nodes"
	nodeHoldAttr  = "hold#"
	nodeHoldEvery = 15 * time.Second
	nodeLeaseKey  = "META#held-nodes-lease"
	// A pass gives up well before its lease ends, so no call of it can land in another replica's pass.
	nodeHoldPass  = time.Minute
	nodeHoldLease = nodeHoldPass + 30*time.Second
	// A wake that already chose a Worker fails and retries if the Worker goes UNAVAILABLE under it, so a hold waits for
	// it to finish, but no longer than this.
	nodeHoldWakeWait = 2 * time.Minute
)

type nodeHold struct {
	Since time.Time `json:"since"`
	By    string    `json:"by"`
}

// nodeHoldState is META#held-nodes.
type nodeHoldState struct {
	held   map[string]nodeHold
	marked map[string]bool // Worker name
}

type nodeHoldStore interface {
	Load(ctx context.Context) (nodeHoldState, error)
	Hold(ctx context.Context, node string, h nodeHold) error
	Release(ctx context.Context, node string) error
	Mark(ctx context.Context, worker string) error
	Unmark(ctx context.Context, worker string) error
	// Lease takes the right to change Workers until then; false while another holder has it.
	Lease(ctx context.Context, holder string, now, until time.Time) (bool, error)
	Unlease(ctx context.Context, holder string) error
}

// nodeWorkers is what holds need of ate-api (ateProvisioner).
type nodeWorkers interface {
	Workers(ctx context.Context) ([]*ateapi.Worker, error)
	WorkerActors(ctx context.Context, worker string) ([]actorRef, error)
	SetWorkerAvailable(ctx context.Context, worker string, available bool) error
	Actor(ctx context.Context, ref actorRef) (*ateapi.Actor, error)
}

type nodeHolds struct {
	store   nodeHoldStore
	workers nodeWorkers
	// ready says whether Kubernetes calls a node Ready; false for ok when nobody can say (no Prometheus). nil: never.
	ready func(ctx context.Context, node string) (ready, ok bool)
	now   func() time.Time
	// me names this replica in the lease.
	me string

	mu      sync.Mutex           // one reconcile at a time in this replica
	waiting map[string]time.Time // Worker -> since when a hold waits for a wake on it
}

func newNodeHolds(store nodeHoldStore, workers nodeWorkers) *nodeHolds {
	return &nodeHolds{store: store, workers: workers, now: time.Now, me: rand.Text(), waiting: map[string]time.Time{}}
}

func (n *nodeHolds) run(ctx context.Context) {
	t := time.NewTicker(nodeHoldEvery)
	defer t.Stop()
	for {
		if err := n.reconcile(ctx); err != nil && ctx.Err() == nil {
			slog.Warn("node holds", "err", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
	}
}

// reconcile takes the Workers of held nodes out, and gives back those a hold took out on nodes no longer held. While
// another replica does so it does nothing: a later pass sees whatever that one missed.
func (n *nodeHolds) reconcile(ctx context.Context) error {
	n.mu.Lock()
	defer n.mu.Unlock()
	ctx, cancel := context.WithTimeout(ctx, nodeHoldPass)
	defer cancel()
	// Most of the time nothing is held, and nothing needs the lease.
	st, err := n.store.Load(ctx)
	if err != nil || (len(st.held) == 0 && len(st.marked) == 0) {
		return err
	}
	now := n.now()
	if ok, err := n.store.Lease(ctx, n.me, now, now.Add(nodeHoldLease)); err != nil || !ok {
		return err
	}
	defer func() {
		uctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		if err := n.store.Unlease(uctx, n.me); err != nil {
			slog.Warn("node holds: lease", "err", err) // it ends by itself
		}
	}()
	// Again, now that nobody else changes it.
	if st, err = n.store.Load(ctx); err != nil {
		return err
	}
	ws, err := n.workers.Workers(ctx)
	if err != nil {
		return err
	}
	var errs []error
	live := map[string]bool{}
	for _, w := range ws {
		name, node, state := w.GetMetadata().GetName(), w.GetNodeName(), w.GetStatus().GetState()
		live[name] = true
		_, held := st.held[node]
		switch {
		case held && state == ateapi.WorkerState_WORKER_STATE_ACTIVE:
			if n.waking(ctx, name) {
				continue
			}
			// Written first, so a crash between the two can't leave a Worker out for good.
			if !st.marked[name] {
				if err := n.store.Mark(ctx, name); err != nil {
					errs = append(errs, err)
					continue
				}
			}
			errs = append(errs, n.workers.SetWorkerAvailable(ctx, name, false))
		case !held && st.marked[name]:
			if state == ateapi.WorkerState_WORKER_STATE_UNAVAILABLE {
				// Down for a reason of its own by now: Substrate marks its Workers ACTIVE when it comes back.
				if ready, ok := n.nodeReady(ctx, node); !ok || ready {
					if err := n.workers.SetWorkerAvailable(ctx, name, true); err != nil {
						errs = append(errs, err)
						continue
					}
				}
			}
			errs = append(errs, n.store.Unmark(ctx, name))
		}
	}
	for name := range st.marked {
		if !live[name] {
			errs = append(errs, n.store.Unmark(ctx, name))
		}
	}
	for name := range n.waiting {
		if !live[name] {
			delete(n.waiting, name)
		}
	}
	return errors.Join(errs...)
}

func (n *nodeHolds) nodeReady(ctx context.Context, node string) (ready, ok bool) {
	if n.ready == nil {
		return false, false
	}
	return n.ready(ctx, node)
}

// waking says whether something is waking on the Worker right now, for at most nodeHoldWakeWait.
func (n *nodeHolds) waking(ctx context.Context, worker string) bool {
	since, was := n.waiting[worker]
	if was && n.now().Sub(since) >= nodeHoldWakeWait {
		delete(n.waiting, worker)
		return false
	}
	refs, err := n.workers.WorkerActors(ctx, worker)
	if err != nil {
		slog.Warn("node holds: actors of a worker", "worker", worker, "err", err)
	}
	for _, ref := range refs {
		a, err := n.workers.Actor(ctx, ref)
		if err == nil && a.GetStatus().GetState() == ateapi.ActorState_ACTOR_STATE_RESUMING {
			if !was {
				n.waiting[worker] = n.now()
			}
			return true
		}
	}
	delete(n.waiting, worker)
	return false
}

type nodeJSON struct {
	Name string `json:"name"`
	// Workers are its worker pods, Taking those that take new wakes now.
	Workers int       `json:"workers"`
	Taking  int       `json:"taking"`
	Held    *nodeHold `json:"held"`
}

// list is every node with a Worker, and every held one.
func (n *nodeHolds) list(ctx context.Context) ([]*nodeJSON, error) {
	st, err := n.store.Load(ctx)
	if err != nil {
		return nil, err
	}
	ws, err := n.workers.Workers(ctx)
	if err != nil {
		return nil, err
	}
	nodes := map[string]*nodeJSON{}
	node := func(name string) *nodeJSON {
		if nodes[name] == nil {
			nodes[name] = &nodeJSON{Name: name}
		}
		return nodes[name]
	}
	for _, w := range ws {
		j := node(w.GetNodeName())
		j.Workers++
		if w.GetStatus().GetState() == ateapi.WorkerState_WORKER_STATE_ACTIVE {
			j.Taking++
		}
	}
	for name, h := range st.held {
		node(name).Held = &h
	}
	out := make([]*nodeJSON, 0, len(nodes))
	for _, j := range nodes {
		out = append(out, j)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out, nil
}

func (c *clusters) serveNodes(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "Quark Cloud's token is required")
		return
	}
	if c.nodes == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster can't hold nodes")
		return
	}
	if r.URL.Path == nodesPath {
		if r.Method != http.MethodGet {
			clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
			return
		}
		nodes, err := c.nodes.list(r.Context())
		if err != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
			return
		}
		writeJSON(w, map[string]any{"nodes": nodes})
		return
	}
	name, ok := strings.CutSuffix(strings.TrimPrefix(r.URL.Path, nodesPath+"/"), "/hold")
	if !ok {
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
		return
	}
	if !nodeName.MatchString(name) {
		clusterError(w, http.StatusBadRequest, "bad_request", "not a node name")
		return
	}
	var err error
	switch r.Method {
	case http.MethodPut:
		var body struct {
			By string `json:"by"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil && !errors.Is(err, io.EOF) {
			clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"by\": ...}")
			return
		}
		// Only a node that takes wakes: a hold on a wrong name would sit there doing nothing.
		nodes, lerr := c.nodes.list(r.Context())
		if lerr != nil {
			clusterError(w, http.StatusBadGateway, "unavailable", lerr.Error())
			return
		}
		if !slices.ContainsFunc(nodes, func(n *nodeJSON) bool { return n.Name == name }) {
			clusterError(w, http.StatusNotFound, "not_found", "no runtime can wake on that node")
			return
		}
		err = c.nodes.store.Hold(r.Context(), name, nodeHold{Since: c.nodes.now().UTC().Truncate(time.Second), By: body.By})
	case http.MethodDelete:
		err = c.nodes.store.Release(r.Context(), name)
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT or DELETE")
		return
	}
	if err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	slog.Info("node hold", "node", name, "held", r.Method == http.MethodPut)
	// At once, for the person looking; run finishes whatever this can't.
	if err := c.nodes.reconcile(r.Context()); err != nil {
		slog.Warn("node holds", "err", err)
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- ate-api (nodeWorkers) ---

func (p *ateProvisioner) Workers(ctx context.Context) ([]*ateapi.Worker, error) {
	c, done, err := p.client()
	if err != nil {
		return nil, err
	}
	defer done()
	var out []*ateapi.Worker
	for page := ""; ; {
		r, err := c.ListWorkers(ctx, &ateapi.ListWorkersRequest{Options: &ateapi.ListOptions{PageSize: 1000, PageToken: page}})
		if err != nil {
			return nil, err
		}
		out = append(out, r.GetWorkers()...)
		if page = r.GetNextPageToken(); page == "" {
			return out, nil
		}
	}
}

func (p *ateProvisioner) WorkerActors(ctx context.Context, worker string) ([]actorRef, error) {
	c, done, err := p.client()
	if err != nil {
		return nil, err
	}
	defer done()
	var out []actorRef
	for page := ""; ; {
		r, err := c.ListWorkerActorAssignments(ctx, &ateapi.ListWorkerActorAssignmentsRequest{Worker: &ateapi.ObjectRef{Name: worker},
			Options: &ateapi.ListOptions{PageSize: 1000, PageToken: page}})
		if err != nil {
			return nil, err
		}
		for _, a := range r.GetActorAssignments() {
			out = append(out, actorRef{atespace: a.GetActor().GetAtespace(), name: a.GetActor().GetName()})
		}
		if page = r.GetNextPageToken(); page == "" {
			return out, nil
		}
	}
}

// SetWorkerAvailable marks a Worker ACTIVE or UNAVAILABLE. One that is gone or draining takes no wakes anyway.
func (p *ateProvisioner) SetWorkerAvailable(ctx context.Context, worker string, available bool) error {
	c, done, err := p.client()
	if err != nil {
		return err
	}
	defer done()
	ref := &ateapi.ObjectRef{Name: worker}
	for try := 0; ; try++ {
		if available {
			_, err = c.MarkWorkerAvailable(ctx, &ateapi.MarkWorkerAvailableRequest{Worker: ref})
		} else {
			_, err = c.MarkWorkerUnavailable(ctx, &ateapi.MarkWorkerUnavailableRequest{Worker: ref})
		}
		switch status.Code(err) {
		case codes.NotFound, codes.FailedPrecondition:
			return nil
		case codes.Aborted: // it changed under the call
			if try < 3 {
				continue
			}
		}
		return err
	}
}

// --- DynamoDB (nodeHoldStore) ---

type nodeHoldDDB interface {
	GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error)
	UpdateItem(context.Context, *dynamodb.UpdateItemInput, ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
}

type ddbNodeHolds struct {
	ddb   nodeHoldDDB
	table string
}

func (d *ddbNodeHolds) Load(ctx context.Context) (nodeHoldState, error) {
	st := nodeHoldState{held: map[string]nodeHold{}, marked: map[string]bool{}}
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, Key: key(nodeHoldKey), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return st, err
	}
	for k, v := range out.Item {
		if node, ok := strings.CutPrefix(k, nodeHoldAttr); ok {
			if m, ok := v.(*types.AttributeValueMemberM); ok {
				st.held[node] = nodeHold{Since: time.Unix(num(m.Value, "since"), 0).UTC(), By: str(m.Value, "by")}
			}
		}
	}
	if m, ok := out.Item["marked"].(*types.AttributeValueMemberSS); ok {
		for _, w := range m.Value {
			st.marked[w] = true
		}
	}
	return st, nil
}

func (d *ddbNodeHolds) update(ctx context.Context, expr, name string, v types.AttributeValue) error {
	in := &dynamodb.UpdateItemInput{TableName: &d.table, Key: key(nodeHoldKey), UpdateExpression: &expr,
		ExpressionAttributeNames: map[string]string{"#n": name}}
	if v != nil {
		in.ExpressionAttributeValues = map[string]types.AttributeValue{":v": v}
	}
	_, err := d.ddb.UpdateItem(ctx, in)
	return err
}

func (d *ddbNodeHolds) Hold(ctx context.Context, node string, h nodeHold) error {
	return d.update(ctx, "SET #n = if_not_exists(#n, :v)", nodeHoldAttr+node, &types.AttributeValueMemberM{Value: map[string]types.AttributeValue{
		"since": &types.AttributeValueMemberN{Value: strconv.FormatInt(h.Since.Unix(), 10)},
		"by":    &types.AttributeValueMemberS{Value: h.By}}})
}

func (d *ddbNodeHolds) Release(ctx context.Context, node string) error {
	return d.update(ctx, "REMOVE #n", nodeHoldAttr+node, nil)
}

func (d *ddbNodeHolds) Mark(ctx context.Context, worker string) error {
	return d.update(ctx, "ADD #n :v", "marked", &types.AttributeValueMemberSS{Value: []string{worker}})
}

func (d *ddbNodeHolds) Unmark(ctx context.Context, worker string) error {
	return d.update(ctx, "DELETE #n :v", "marked", &types.AttributeValueMemberSS{Value: []string{worker}})
}

func (d *ddbNodeHolds) Lease(ctx context.Context, holder string, now, until time.Time) (bool, error) {
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.table, Key: key(nodeLeaseKey),
		UpdateExpression:          aws.String("SET #h = :me, #e = :until"),
		ConditionExpression:       aws.String("attribute_not_exists(pk) OR #e < :now OR #h = :me"),
		ExpressionAttributeNames:  map[string]string{"#e": "expires", "#h": "holder"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":now": n(now.Unix()), ":until": n(until.Unix()), ":me": s(holder)}})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return false, nil
	}
	return err == nil, err
}

func (d *ddbNodeHolds) Unlease(ctx context.Context, holder string) error {
	// Expire rather than delete: the gateway's IAM has UpdateItem on users, not DeleteItem.
	_, err := d.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &d.table, Key: key(nodeLeaseKey),
		UpdateExpression:          aws.String("SET #e = :zero"),
		ConditionExpression:       aws.String("#h = :me"),
		ExpressionAttributeNames:  map[string]string{"#e": "expires", "#h": "holder"},
		ExpressionAttributeValues: map[string]types.AttributeValue{":zero": n(0), ":me": s(holder)}})
	var cf *types.ConditionalCheckFailedException
	if errors.As(err, &cf) {
		return nil
	}
	return err
}
