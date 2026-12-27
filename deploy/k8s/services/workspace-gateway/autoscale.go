package main

// The worker autoscaler: `workspace-gateway autoscale`, its own Deployment and ServiceAccount (k8s/eks/platform/
// autoscaler.yaml), one replica. Substrate places actors only on the Workers there are and refuses the rest, and
// Karpenter adds a node only for a pod that can't be scheduled. So this sets the WorkerPool's replicas: one more worker
// pod for actors that found no room, whose node Karpenter then launches, and one fewer once a worker has been empty for
// AUTOSCALE_IDLE, whose node Karpenter then removes. Never below AUTOSCALE_MIN (Terraform worker_warm_nodes) or, for
// new ones, above AUTOSCALE_MAX (worker_max_nodes).
//
// Scaling down never moves or stops an actor: only an empty worker goes, and one that runs something stays however
// little that is. Kubernetes picks which pod of a pool goes, so before the count drops
//
//  1. the pod gets the lowest pod-deletion-cost, which decides among pods that are all Ready (settled);
//  2. a pass later, so Kubernetes has seen that, the gateway retires its Worker (capacity.go): it checks that it is
//     empty and has Substrate place nothing there again;
//  3. the count drops by one, only while every pod is still Ready.
//
// All of it is on the pods and Workers, so a restarted autoscaler carries on: a retired Worker still to be removed is
// removed, and any other pod marked for removal is unmarked.
//
// It holds no Substrate rights. It reads and retires Workers through the gateway's cluster listener with a token good
// for that alone, and may change the pool's scale and annotate pods in the pool's namespace.

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const (
	autoscaleEvery = 15 * time.Second
	// podSettle: a pod Ready for less than this may not take actors yet (Substrate marks its Worker ACTIVE after it).
	podSettle        = time.Minute
	deletionCost     = "controller.kubernetes.io/pod-deletion-cost"
	retireFirst      = "-1000"
	workerPoolLabel  = "ate.dev/worker-pool"
	templateHash     = "pod-template-hash"
	workerStateReady = "active"
	workerStateGone  = "draining"
)

type autoscaleConfig struct {
	min, max  int
	idleAfter time.Duration
}

// poolState is the WorkerPool and its pods.
type poolState struct {
	version string // resourceVersion: a change of the count is refused if the pool changed since
	want    int
	have    int // the controller's count of its pods
	pods    []poolPod
}

type poolPod struct {
	name, uid, hash string
	ready           bool
	readySince      time.Time
	ending          bool // being deleted
	cost            string
}

// settled: every pod the pool should have is there and Ready, all from one template, so the next to go is the one with
// the lowest deletion cost. Kubernetes takes a pod that isn't Ready before any other, and a rollout has its own order.
func (p poolState) settled() bool {
	if len(p.pods) != p.want || p.have != p.want {
		return false
	}
	for _, x := range p.pods {
		if !x.ready || x.ending || x.hash != p.pods[0].hash {
			return false
		}
	}
	return true
}

type autoscaleStep int

const (
	stepNone   autoscaleStep = iota
	stepScale                // set the count to n
	stepMark                 // give pod the lowest deletion cost
	stepUnmark               // take that back
	stepRetire               // retire pod's Worker, then drop the count
	stepRemove               // pod's Worker is retired: drop the count
)

type autoscaleDecision struct {
	step autoscaleStep
	n    int
	pod  poolPod
	why  string
}

// decide is one pass: what to do now, at most one thing. emptySince is since when each Worker has been empty.
func decide(cfg autoscaleConfig, now time.Time, pool poolState, workers map[string]capacityWorker, waiting []waitingActor, emptySince map[string]time.Time) autoscaleDecision {
	if pool.want < cfg.min {
		return autoscaleDecision{step: stepScale, n: cfg.min, why: "fewer than the warm workers"}
	}
	if n := pool.want + moreWorkers(now, pool, workers, waiting); n > pool.want {
		if n = min(n, cfg.max); n > pool.want {
			return autoscaleDecision{step: stepScale, n: n, why: fmt.Sprintf("%d waiting for room", len(waiting))}
		}
	}
	settled := pool.settled()
	// A retired Worker takes nothing any more: its pod goes, whatever waits, once nothing is on it.
	for _, p := range pool.pods {
		if w := workers[p.uid]; !p.ending && w.State == workerStateGone {
			if !settled || !w.Empty {
				return autoscaleDecision{}
			}
			if p.cost != retireFirst {
				return autoscaleDecision{step: stepMark, pod: p, why: "its worker is retired"}
			}
			return autoscaleDecision{step: stepRemove, pod: p, n: pool.want - 1, why: "its worker is retired"}
		}
	}
	mayGo := func(p poolPod) bool {
		since, empty := emptySince[p.uid]
		return empty && settled && len(waiting) == 0 && pool.want > cfg.min && now.Sub(since) >= cfg.idleAfter
	}
	marked := 0
	var next *poolPod
	for i, p := range pool.pods {
		switch {
		case p.ending:
		case p.cost != "" && !mayGo(p):
			return autoscaleDecision{step: stepUnmark, pod: p, why: "it is needed after all"}
		case p.cost != "":
			if marked++; marked > 1 {
				return autoscaleDecision{step: stepUnmark, pod: p, why: "one at a time"}
			}
			next = &pool.pods[i]
		}
	}
	if next != nil {
		return autoscaleDecision{step: stepRetire, pod: *next, n: pool.want - 1, why: "empty for " + now.Sub(emptySince[next.uid]).Round(time.Second).String()}
	}
	for i, p := range pool.pods {
		if mayGo(p) && (next == nil || goesBefore(p, *next, workers, emptySince)) {
			next = &pool.pods[i]
		}
	}
	if next != nil {
		return autoscaleDecision{step: stepMark, pod: *next, why: "empty for " + now.Sub(emptySince[next.uid]).Round(time.Second).String()}
	}
	return autoscaleDecision{}
}

// goesBefore: a worker on a held node (nodes.go) is no use to anyone, so it goes first; then the longest empty.
func goesBefore(a, b poolPod, workers map[string]capacityWorker, emptySince map[string]time.Time) bool {
	ha, hb := workers[a.uid].State != workerStateReady, workers[b.uid].State != workerStateReady
	if ha != hb {
		return ha
	}
	return emptySince[a.uid].Before(emptySince[b.uid])
}

// moreWorkers is how many workers to add for the waiting actors, beyond those already starting.
func moreWorkers(now time.Time, pool poolState, workers map[string]capacityWorker, waiting []waitingActor) int {
	if len(waiting) == 0 {
		return 0
	}
	starting := pool.want
	var size roomJSON // an empty worker's
	var free []roomJSON
	for _, p := range pool.pods {
		w, known := workers[p.uid]
		if known && w.Capacity.Memory > size.Memory {
			size = w.Capacity
		}
		if p.ending || !p.ready {
			continue
		}
		if w.State == workerStateReady {
			free = append(free, roomJSON{CPU: w.Capacity.CPU - w.Allocated.CPU, Memory: w.Capacity.Memory - w.Allocated.Memory,
				Actors: w.Capacity.Actors - w.Allocated.Actors})
		} else if now.Sub(p.readySince) < podSettle {
			continue // about to be
		}
		starting--
	}
	starting = max(starting, 0)
	if size.Memory == 0 { // no worker to go by yet: one, and the next pass knows better
		return max(1-starting, 0)
	}
	// Largest first, so the small ones fill what those leave.
	sort.SliceStable(waiting, func(i, j int) bool { return waiting[i].Needs.Memory > waiting[j].Needs.Memory })
	added := 0
	for _, a := range waiting {
		if !size.fits(a.Needs) {
			slog.Warn("autoscale: larger than a whole worker", "actor", a.Actor, "memory_bytes", a.Needs.Memory)
			continue
		}
		at := -1
		for i := range free {
			if free[i].fits(a.Needs) {
				at = i
				break
			}
		}
		if at < 0 {
			free, at, added = append(free, size), len(free), added+1
		}
		free[at].CPU -= a.Needs.CPU
		free[at].Memory -= a.Needs.Memory
		free[at].Actors -= a.Needs.Actors
	}
	return max(added-starting, 0)
}

func (r roomJSON) fits(n roomJSON) bool {
	return r.CPU >= n.CPU && r.Memory >= n.Memory && r.Actors >= n.Actors
}

type autoscalePool interface {
	State(ctx context.Context) (poolState, error)
	// Scale sets the count, unless the pool changed since version.
	Scale(ctx context.Context, n int, version string) error
	// SetCost sets a pod's deletion cost; "" removes it.
	SetCost(ctx context.Context, p poolPod, cost string) error
}

type autoscaleGateway interface {
	Capacity(ctx context.Context) (*capacityJSON, error)
	// Retire is false when something is on the Worker, which then stays in use.
	Retire(ctx context.Context, worker string) (bool, error)
}

type autoscaler struct {
	cfg             autoscaleConfig
	namespace, name string // the WorkerPool
	pool            autoscalePool
	gateway         autoscaleGateway
	now             func() time.Time
	emptySince      map[string]time.Time // Worker -> since when it has been empty
}

func (a *autoscaler) run(ctx context.Context) {
	t := time.NewTicker(autoscaleEvery)
	defer t.Stop()
	for {
		if err := a.tick(ctx); err != nil && ctx.Err() == nil {
			slog.Warn("autoscale", "err", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
	}
}

func (a *autoscaler) tick(ctx context.Context) error {
	ctx, cancel := context.WithTimeout(ctx, time.Minute)
	defer cancel()
	seen, err := a.gateway.Capacity(ctx)
	if err != nil {
		return fmt.Errorf("capacity: %w", err)
	}
	pool, err := a.pool.State(ctx)
	if err != nil {
		return fmt.Errorf("worker pool: %w", err)
	}
	now := a.now()
	workers := map[string]capacityWorker{}
	for _, w := range seen.Workers {
		if w.Namespace == a.namespace && w.Pool == a.name {
			workers[w.Name] = w
		}
	}
	for name := range a.emptySince {
		if !workers[name].Empty {
			delete(a.emptySince, name)
		}
	}
	for name, w := range workers {
		if _, ok := a.emptySince[name]; w.Empty && !ok {
			a.emptySince[name] = now
		}
	}
	d := decide(a.cfg, now, pool, workers, seen.Waiting, a.emptySince)
	log := slog.With("pool", a.namespace+"/"+a.name, "why", d.why)
	switch d.step {
	case stepScale:
		if err := a.pool.Scale(ctx, d.n, pool.version); err != nil {
			return fmt.Errorf("scale to %d: %w", d.n, err)
		}
		log.Info("autoscale: more workers", "from", pool.want, "to", d.n)
	case stepMark:
		return a.pool.SetCost(ctx, d.pod, retireFirst)
	case stepUnmark:
		log.Info("autoscale: worker stays", "pod", d.pod.name)
		return a.pool.SetCost(ctx, d.pod, "")
	case stepRetire, stepRemove:
		if d.step == stepRetire {
			ok, err := a.gateway.Retire(ctx, d.pod.uid)
			if err != nil {
				return fmt.Errorf("retire %s: %w", d.pod.name, err)
			}
			if !ok { // something just woke there; the next pass sees it and unmarks the pod
				delete(a.emptySince, d.pod.uid)
				return nil
			}
			// Again: a pod that stopped being Ready meanwhile would go in its place.
			if pool, err = a.pool.State(ctx); err != nil {
				return fmt.Errorf("worker pool: %w", err)
			}
			if !pool.settled() || pool.want != d.n+1 {
				return nil // retired; it goes when they have settled
			}
		}
		if err := a.pool.Scale(ctx, d.n, pool.version); err != nil {
			return fmt.Errorf("scale to %d: %w", d.n, err)
		}
		log.Info("autoscale: one worker fewer", "pod", d.pod.name, "from", pool.want, "to", d.n)
	}
	return nil
}

// --- the gateway's capacity API (autoscaleGateway) ---

type capacityClient struct {
	http       *http.Client
	url, token string
}

func (c *capacityClient) do(ctx context.Context, method, path string) (int, []byte, error) {
	req, err := http.NewRequestWithContext(ctx, method, c.url+path, nil)
	if err != nil {
		return 0, nil, err
	}
	req.Header.Set("Authorization", "Bearer "+c.token)
	return send(c.http, req)
}

func send(c *http.Client, req *http.Request) (int, []byte, error) {
	resp, err := c.Do(req)
	if err != nil {
		return 0, nil, err
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(io.LimitReader(resp.Body, 32<<20))
	return resp.StatusCode, body, err
}

type httpError struct {
	code int
	body string
}

func (e httpError) Error() string { return fmt.Sprintf("HTTP %d: %.200s", e.code, e.body) }

func answered(code int, body []byte) error {
	return httpError{code, strings.TrimSpace(string(body))}
}

func (c *capacityClient) Capacity(ctx context.Context) (*capacityJSON, error) {
	code, body, err := c.do(ctx, http.MethodGet, capacityPath)
	if err != nil {
		return nil, err
	}
	if code != http.StatusOK {
		return nil, answered(code, body)
	}
	var out capacityJSON
	return &out, json.Unmarshal(body, &out)
}

func (c *capacityClient) Retire(ctx context.Context, worker string) (bool, error) {
	code, body, err := c.do(ctx, http.MethodPost, capacityPath+"/"+worker+"/retire")
	switch {
	case err != nil:
		return false, err
	case code == http.StatusNoContent:
		return true, nil
	case code == http.StatusConflict:
		return false, nil
	}
	return false, answered(code, body)
}

// --- the Kubernetes API (autoscalePool) ---

type kubePool struct {
	http            *http.Client
	url, tokenFile  string
	namespace, name string
}

func newKubePool(namespace, name string) (*kubePool, error) {
	const dir = "/var/run/secrets/kubernetes.io/serviceaccount/"
	host, port := os.Getenv("KUBERNETES_SERVICE_HOST"), env("KUBERNETES_SERVICE_PORT", "443")
	if host == "" {
		return nil, errors.New("KUBERNETES_SERVICE_HOST is not set: not in a cluster")
	}
	ca, err := os.ReadFile(dir + "ca.crt")
	if err != nil {
		return nil, err
	}
	roots := x509.NewCertPool()
	if !roots.AppendCertsFromPEM(ca) {
		return nil, errors.New("the Kubernetes API's CA bundle has no certificates")
	}
	return &kubePool{namespace: namespace, name: name, url: "https://" + net.JoinHostPort(host, port), tokenFile: dir + "token",
		http: &http.Client{Timeout: 20 * time.Second, Transport: &http.Transport{
			TLSClientConfig: &tls.Config{RootCAs: roots, MinVersion: tls.VersionTLS12}}}}, nil
}

// call sends patch (nil: a GET) and reads the answer into out.
func (k *kubePool) call(ctx context.Context, path string, patch, out any) error {
	method, body := http.MethodGet, io.Reader(nil)
	if patch != nil {
		b, err := json.Marshal(patch)
		if err != nil {
			return err
		}
		method, body = http.MethodPatch, bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(ctx, method, k.url+path, body)
	if err != nil {
		return err
	}
	token, err := os.ReadFile(k.tokenFile) // kubelet rotates it in place
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+strings.TrimSpace(string(token)))
	if patch != nil {
		req.Header.Set("Content-Type", "application/merge-patch+json")
	}
	code, answer, err := send(k.http, req)
	if err != nil {
		return err
	}
	if code != http.StatusOK {
		return answered(code, answer)
	}
	if out == nil {
		return nil
	}
	return json.Unmarshal(answer, out)
}

func (k *kubePool) poolPath() string {
	return "/apis/ate.dev/v1/namespaces/" + k.namespace + "/workerpools/" + k.name
}

func (k *kubePool) State(ctx context.Context) (poolState, error) {
	var scale struct {
		Metadata struct {
			ResourceVersion string `json:"resourceVersion"`
		} `json:"metadata"`
		Spec struct {
			Replicas int `json:"replicas"`
		} `json:"spec"`
		Status struct {
			Replicas int `json:"replicas"`
		} `json:"status"`
	}
	if err := k.call(ctx, k.poolPath()+"/scale", nil, &scale); err != nil {
		return poolState{}, err
	}
	var pods struct {
		Items []struct {
			Metadata struct {
				Name              string            `json:"name"`
				UID               string            `json:"uid"`
				Labels            map[string]string `json:"labels"`
				Annotations       map[string]string `json:"annotations"`
				DeletionTimestamp *time.Time        `json:"deletionTimestamp"`
			} `json:"metadata"`
			Status struct {
				Conditions []struct {
					Type               string    `json:"type"`
					Status             string    `json:"status"`
					LastTransitionTime time.Time `json:"lastTransitionTime"`
				} `json:"conditions"`
			} `json:"status"`
		} `json:"items"`
	}
	if err := k.call(ctx, "/api/v1/namespaces/"+k.namespace+"/pods?labelSelector="+url.QueryEscape(workerPoolLabel+"="+k.name), nil, &pods); err != nil {
		return poolState{}, err
	}
	out := poolState{version: scale.Metadata.ResourceVersion, want: scale.Spec.Replicas, have: scale.Status.Replicas}
	for _, i := range pods.Items {
		p := poolPod{name: i.Metadata.Name, uid: i.Metadata.UID, hash: i.Metadata.Labels[templateHash],
			ending: i.Metadata.DeletionTimestamp != nil, cost: i.Metadata.Annotations[deletionCost]}
		for _, c := range i.Status.Conditions {
			if c.Type == "Ready" && c.Status == "True" {
				p.ready, p.readySince = true, c.LastTransitionTime
			}
		}
		out.pods = append(out.pods, p)
	}
	return out, nil
}

func (k *kubePool) Scale(ctx context.Context, n int, version string) error {
	return k.call(ctx, k.poolPath()+"/scale", map[string]any{
		"metadata": map[string]any{"resourceVersion": version}, "spec": map[string]any{"replicas": n}}, nil)
}

func (k *kubePool) SetCost(ctx context.Context, p poolPod, cost string) error {
	var v any // null removes it
	if cost != "" {
		v = cost
	}
	return k.call(ctx, "/api/v1/namespaces/"+k.namespace+"/pods/"+p.name, map[string]any{
		"metadata": map[string]any{"uid": p.uid, "annotations": map[string]any{deletionCost: v}}}, nil)
}

func autoscaleMain() error {
	lo, err1 := strconv.Atoi(env("AUTOSCALE_MIN", "1"))
	hi, err2 := strconv.Atoi(env("AUTOSCALE_MAX", ""))
	idle, err3 := time.ParseDuration(env("AUTOSCALE_IDLE", "10m"))
	if err := errors.Join(err1, err2, err3); err != nil {
		return fmt.Errorf("AUTOSCALE_MIN and AUTOSCALE_MAX are numbers of workers and AUTOSCALE_IDLE a duration: %w", err)
	}
	if lo < 0 || hi < 1 || hi < lo || idle < time.Minute {
		return errors.New("AUTOSCALE_MAX must be at least 1 and AUTOSCALE_MIN, and AUTOSCALE_IDLE at least 1m")
	}
	gateway, token := os.Getenv("CAPACITY_API_URL"), os.Getenv("CAPACITY_API_TOKEN")
	if gateway == "" || token == "" {
		return errors.New("CAPACITY_API_URL and CAPACITY_API_TOKEN are required")
	}
	namespace, name := env("WORKER_POOL_NAMESPACE", "ate-workspaces"), env("WORKER_POOL", "workspace")
	pool, err := newKubePool(namespace, name)
	if err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
	defer stop()
	slog.Info("autoscale", "pool", namespace+"/"+name, "min", lo, "max", hi, "idle", idle)
	(&autoscaler{cfg: autoscaleConfig{min: lo, max: hi, idleAfter: idle}, namespace: namespace, name: name, pool: pool,
		gateway: &capacityClient{http: &http.Client{Timeout: 30 * time.Second}, url: strings.TrimSuffix(gateway, "/"), token: token},
		now:     time.Now, emptySince: map[string]time.Time{}}).run(ctx)
	return nil
}
