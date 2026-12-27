package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const gib = int64(1) << 30

var bigWorker = roomJSON{CPU: 76000, Memory: 112 * gib, Actors: 100}

func host24(name string) waitingActor {
	return waitingActor{Actor: name, Needs: roomJSON{CPU: 4000, Memory: 24 * gib, Actors: 1}}
}

func onWorker(uid string, actors int64) capacityWorker {
	return capacityWorker{Name: uid, Namespace: "ns", Pool: "workspace", State: "active", Capacity: bigWorker, Empty: actors == 0,
		Allocated: roomJSON{CPU: 4000 * actors, Memory: 24 * gib * actors, Actors: actors}}
}

func TestDecide(t *testing.T) {
	now := time.Unix(1_800_000_000, 0)
	cfg := autoscaleConfig{min: 1, max: 3, idleAfter: 10 * time.Minute}
	up := func(uid string) poolPod {
		return poolPod{name: "p-" + uid, uid: uid, hash: "h", ready: true, readySince: now.Add(-time.Hour)}
	}
	with := func(p poolPod, f func(*poolPod)) poolPod { f(&p); return p }
	marked := func(uid string) poolPod { return with(up(uid), func(p *poolPod) { p.cost = retireFirst }) }
	pending := poolPod{name: "p-new", uid: "new", hash: "h"}
	pool := func(want int, pods ...poolPod) poolState { return poolState{want: want, have: len(pods), pods: pods} }
	state := func(w capacityWorker, s string) capacityWorker { w.State = s; return w }
	long, short := now.Add(-11*time.Minute), now.Add(-9*time.Minute)
	four := []waitingActor{host24("a"), host24("b"), host24("c"), host24("d")}

	for _, tc := range []struct {
		name    string
		pool    poolState
		workers []capacityWorker
		waiting []waitingActor
		empty   map[string]time.Time
		step    autoscaleStep
		n       int
		pod     string
	}{
		{name: "nothing to do", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 4)}},
		{name: "a full worker and one waiting", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 4)}, waiting: four[:1], step: stepScale, n: 2},
		{name: "four fit on one new worker", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 4)}, waiting: four, step: stepScale, n: 2},
		{name: "five need two", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 4)}, waiting: append([]waitingActor{host24("e")}, four...), step: stepScale, n: 3},
		{name: "room by now", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 3)}, waiting: four[:1]},
		{name: "one is already starting", pool: pool(2, up("a"), pending), workers: []capacityWorker{onWorker("a", 4)}, waiting: four},
		{name: "asked for, no pod yet", pool: pool(2, up("a")), workers: []capacityWorker{onWorker("a", 4)}, waiting: four},
		{name: "just Ready, not active yet", pool: pool(2, up("a"), with(up("b"), func(p *poolPod) { p.readySince = now.Add(-5 * time.Second) })),
			workers: []capacityWorker{onWorker("a", 4), state(onWorker("b", 0), "unavailable")}, waiting: four[:1]},
		{name: "a held node has no room", pool: pool(1, up("a")), workers: []capacityWorker{state(onWorker("a", 1), "unavailable")}, waiting: four[:1], step: stepScale, n: 2},
		{name: "never above the most", pool: pool(3, up("a"), up("b"), up("c")), workers: []capacityWorker{onWorker("a", 4), onWorker("b", 4), onWorker("c", 4)}, waiting: four},
		{name: "larger than a worker", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 0)},
			waiting: []waitingActor{{Actor: "x", Needs: roomJSON{CPU: 4000, Memory: 200 * gib, Actors: 1}}}},
		{name: "from none", pool: pool(0), waiting: four, step: stepScale, n: 1},
		{name: "fewer than the warm ones", pool: pool(0), step: stepScale, n: 1},

		{name: "empty long enough", pool: pool(2, up("a"), up("b")), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0)},
			empty: map[string]time.Time{"b": long}, step: stepMark, pod: "b"},
		{name: "not yet", pool: pool(2, up("a"), up("b")), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0)}, empty: map[string]time.Time{"b": short}},
		{name: "the warm ones stay", pool: pool(1, up("a")), workers: []capacityWorker{onWorker("a", 0)}, empty: map[string]time.Time{"a": long}},
		{name: "none is empty", pool: pool(3, up("a"), up("b"), up("c")), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 1), onWorker("c", 1)}},
		{name: "not while one waits", pool: pool(2, up("a"), up("b")), workers: []capacityWorker{onWorker("a", 4), onWorker("b", 0)},
			empty: map[string]time.Time{"b": long}, waiting: four[:1]},
		{name: "not while another pod isn't Ready", pool: pool(3, up("a"), up("b"), pending), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0)},
			empty: map[string]time.Time{"b": long}},
		{name: "not during a rollout", pool: pool(2, up("a"), with(up("b"), func(p *poolPod) { p.hash = "new" })),
			workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0)}, empty: map[string]time.Time{"b": long}},
		{name: "a held node goes first", pool: pool(3, up("a"), up("b"), up("c")),
			workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0), state(onWorker("c", 0), "unavailable")},
			empty:   map[string]time.Time{"b": long.Add(-time.Hour), "c": long}, step: stepMark, pod: "c"},
		{name: "marked: retire it", pool: pool(2, up("a"), marked("b")), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0)},
			empty: map[string]time.Time{"b": long}, step: stepRetire, pod: "b", n: 1},
		{name: "marked, then used", pool: pool(2, up("a"), marked("b")), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 1)}, step: stepUnmark, pod: "b"},
		{name: "marked by an autoscaler that restarted", pool: pool(2, up("a"), marked("b")), workers: []capacityWorker{onWorker("a", 1), onWorker("b", 0)},
			empty: map[string]time.Time{"b": now}, step: stepUnmark, pod: "b"},
		{name: "retired: remove it", pool: pool(2, up("a"), marked("b")), workers: []capacityWorker{onWorker("a", 1), state(onWorker("b", 0), "draining")},
			step: stepRemove, pod: "b", n: 1},
		{name: "retired, others not settled", pool: pool(3, up("a"), marked("b"), pending), workers: []capacityWorker{onWorker("a", 1), state(onWorker("b", 0), "draining")}},
		{name: "retired but in use", pool: pool(2, up("a"), marked("b")), workers: []capacityWorker{onWorker("a", 1), state(onWorker("b", 1), "draining")}},
		{name: "on its way out already", pool: pool(1, up("a"), with(marked("b"), func(p *poolPod) { p.ending = true })),
			workers: []capacityWorker{onWorker("a", 1), state(onWorker("b", 0), "draining")}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ws := map[string]capacityWorker{}
			for _, w := range tc.workers {
				ws[w.Name] = w
			}
			d := decide(cfg, now, tc.pool, ws, tc.waiting, tc.empty)
			if d.step != tc.step || d.n != tc.n || d.pod.uid != tc.pod {
				t.Fatalf("got step %d n %d pod %q (%s), want step %d n %d pod %q", d.step, d.n, d.pod.uid, d.why, tc.step, tc.n, tc.pod)
			}
		})
	}
}

// fakeCluster is a pool as Kubernetes and Substrate run it together.
type fakeCluster struct {
	t       *testing.T
	now     time.Time
	want    int
	version int
	pods    []poolPod
	on      map[string]int64 // Worker -> its actors
	gone    map[string]bool  // retired Workers
	waiting int
	// wakeOnRetire: something wakes on the Worker just before it is retired.
	wakeOnRetire bool
}

func (f *fakeCluster) State(context.Context) (poolState, error) {
	return poolState{version: fmt.Sprint(f.version), want: f.want, have: len(f.pods), pods: append([]poolPod(nil), f.pods...)}, nil
}

func (f *fakeCluster) Scale(_ context.Context, n int, version string) error {
	if version != fmt.Sprint(f.version) {
		return fmt.Errorf("HTTP 409: changed")
	}
	f.version++
	for f.want = n; len(f.pods) > n; { // as a ReplicaSet: the lowest deletion cost, else the last
		at := len(f.pods) - 1
		for i, p := range f.pods {
			if p.cost != "" {
				at = i
			}
		}
		uid := f.pods[at].uid
		if f.on[uid] > 0 {
			f.t.Fatalf("removed %s with %d actors on it", uid, f.on[uid])
		}
		if !f.gone[uid] {
			f.t.Fatalf("removed %s before it was retired", uid)
		}
		f.pods = append(f.pods[:at:at], f.pods[at+1:]...)
	}
	for len(f.pods) < n {
		f.pods = append(f.pods, poolPod{name: fmt.Sprint("p", f.version), uid: fmt.Sprint("u", f.version), hash: "h"})
	}
	return nil
}

func (f *fakeCluster) SetCost(_ context.Context, p poolPod, cost string) error {
	for i := range f.pods {
		if f.pods[i].uid == p.uid {
			f.pods[i].cost = cost
		}
	}
	return nil
}

func (f *fakeCluster) Capacity(context.Context) (*capacityJSON, error) {
	out := &capacityJSON{}
	for _, p := range f.pods {
		if p.ready {
			w := onWorker(p.uid, f.on[p.uid])
			if f.gone[p.uid] {
				w.State = "draining"
			}
			out.Workers = append(out.Workers, w)
		}
	}
	for i := range f.waiting {
		out.Waiting = append(out.Waiting, host24(fmt.Sprint(i)))
	}
	return out, nil
}

func (f *fakeCluster) Retire(_ context.Context, w string) (bool, error) {
	if f.wakeOnRetire {
		f.wakeOnRetire = false
		f.on[w]++
	}
	if f.on[w] > 0 {
		return false, nil
	}
	f.gone[w] = true
	return true, nil
}

// Four 24 GiB sandboxes fill the warm worker, a fifth waits: a worker is added, and goes again once the fifth sleeps.
func TestAutoscaleUpAndDown(t *testing.T) {
	f := &fakeCluster{t: t, now: time.Unix(1_800_000_000, 0), want: 1, on: map[string]int64{"a": 4}, gone: map[string]bool{}, waiting: 1}
	f.pods = []poolPod{{name: "pa", uid: "a", hash: "h", ready: true, readySince: f.now.Add(-time.Hour)}}
	a := &autoscaler{cfg: autoscaleConfig{min: 1, max: 3, idleAfter: 10 * time.Minute}, namespace: "ns", name: "workspace",
		pool: f, gateway: f, now: func() time.Time { return f.now }, emptySince: map[string]time.Time{}}
	pass := func(n int) {
		t.Helper()
		for range n {
			f.now = f.now.Add(autoscaleEvery)
			if err := a.tick(context.Background()); err != nil {
				t.Fatal(err)
			}
		}
	}
	pass(8) // two minutes for the node: one worker, not one a pass
	if f.want != 2 {
		t.Fatalf("want 2 workers, have %d", f.want)
	}
	added := f.pods[1].uid
	f.pods[1].ready, f.pods[1].readySince = true, f.now
	f.on[added], f.waiting = 1, 0
	pass(100)
	if f.want != 2 {
		t.Fatalf("a worker in use went: %d left", f.want)
	}
	f.on[added] = 0 // it sleeps
	f.wakeOnRetire = true
	pass(45)
	if f.want != 2 || f.on[added] != 1 || f.pods[1].cost != "" {
		t.Fatalf("something woke there at the last moment: want %d, pods %+v", f.want, f.pods)
	}
	f.on[added] = 0
	pass(45)
	if f.want != 1 || len(f.pods) != 1 || f.pods[0].uid != "a" {
		t.Fatalf("want only the warm worker left, have %d: %+v", f.want, f.pods)
	}
}

func TestKubePool(t *testing.T) {
	var patches []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer tok" {
			t.Errorf("authorization %q", r.Header.Get("Authorization"))
		}
		if r.Method == http.MethodPatch {
			var b json.RawMessage
			_ = json.NewDecoder(r.Body).Decode(&b)
			patches = append(patches, r.URL.Path+" "+r.Header.Get("Content-Type")+" "+string(b))
			fmt.Fprint(w, `{}`)
			return
		}
		switch r.URL.Path {
		case "/apis/ate.dev/v1/namespaces/ns/workerpools/workspace/scale":
			fmt.Fprint(w, `{"metadata":{"resourceVersion":"7"},"spec":{"replicas":2},"status":{"replicas":2}}`)
		case "/api/v1/namespaces/ns/pods":
			if got := r.URL.Query().Get("labelSelector"); got != "ate.dev/worker-pool=workspace" {
				t.Errorf("selector %q", got)
			}
			fmt.Fprint(w, `{"items":[
				{"metadata":{"name":"p1","uid":"u1","labels":{"pod-template-hash":"h"},"annotations":{"controller.kubernetes.io/pod-deletion-cost":"-1000"}},
				 "status":{"conditions":[{"type":"Ready","status":"True","lastTransitionTime":"2026-12-25T10:00:00Z"}]}},
				{"metadata":{"name":"p2","uid":"u2","labels":{"pod-template-hash":"h"},"deletionTimestamp":"2026-12-25T10:00:00Z"},
				 "status":{"conditions":[{"type":"PodScheduled","status":"False","lastTransitionTime":null}]}}]}`)
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()
	tok := filepath.Join(t.TempDir(), "token")
	if err := os.WriteFile(tok, []byte("tok\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	k := &kubePool{http: srv.Client(), url: srv.URL, tokenFile: tok, namespace: "ns", name: "workspace"}
	ctx := context.Background()
	st, err := k.State(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if st.version != "7" || st.want != 2 || st.have != 2 || len(st.pods) != 2 || !st.pods[0].ready || st.pods[0].cost != "-1000" ||
		st.pods[0].readySince.IsZero() || st.pods[1].ready || !st.pods[1].ending {
		t.Fatalf("state %+v", st)
	}
	for _, err := range []error{k.Scale(ctx, 1, st.version), k.SetCost(ctx, st.pods[0], retireFirst), k.SetCost(ctx, st.pods[0], "")} {
		if err != nil {
			t.Fatal(err)
		}
	}
	want := []string{
		`/apis/ate.dev/v1/namespaces/ns/workerpools/workspace/scale application/merge-patch+json {"metadata":{"resourceVersion":"7"},"spec":{"replicas":1}}`,
		`/api/v1/namespaces/ns/pods/p1 application/merge-patch+json {"metadata":{"annotations":{"controller.kubernetes.io/pod-deletion-cost":"-1000"},"uid":"u1"}}`,
		`/api/v1/namespaces/ns/pods/p1 application/merge-patch+json {"metadata":{"annotations":{"controller.kubernetes.io/pod-deletion-cost":null},"uid":"u1"}}`,
	}
	if got := strings.Join(patches, "\n"); got != strings.Join(want, "\n") {
		t.Fatalf("patches\n%s", got)
	}
}
