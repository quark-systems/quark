package main

// The fleet, for Quark Cloud's instance admin view (/console/instance): every node with its size, zone, readiness and
// CPU, memory and disk use, the memory each Cluster (atespace dp-…) uses on each node, the worker pool, and pods no
// node has room for. Quark Cloud asks with its cluster API token (GET /_fleet, GET /_fleet/history) and joins this with
// its orgs and Clusters; nothing here knows orgs. All from Prometheus (prometheus.go), so without PROMETHEUS_URL the
// answer is 503 and Quark Cloud says the numbers are missing.

import (
	"context"
	"fmt"
	"net/http"
	"regexp"
	"sort"
	"strings"
	"sync"
	"time"
)

const (
	fleetPath        = "/_fleet"
	fleetHistoryPath = "/_fleet/history"
	fleetPoints      = 48
)

// A Kubernetes node name: DNS labels joined by dots.
var nodeName = regexp.MustCompile(`^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$`)

var fleetWindows = map[string]time.Duration{"1h": time.Hour, "24h": 24 * time.Hour, "7d": 7 * 24 * time.Hour}

type fleetNode struct {
	Name         string   `json:"name"`
	InstanceType string   `json:"instance_type,omitempty"`
	Zone         string   `json:"zone,omitempty"`
	Pool         string   `json:"pool,omitempty"`
	Ready        *bool    `json:"ready"`
	Created      *int64   `json:"created,omitempty"` // unix seconds
	MemoryBytes  *float64 `json:"memory_bytes"`
	MemoryUsed   *float64 `json:"memory_used_bytes"`
	CPUCores     *float64 `json:"cpu_cores"`
	CPUUsed      *float64 `json:"cpu_used_cores"`
	DiskBytes    *float64 `json:"disk_bytes"`
	DiskUsed     *float64 `json:"disk_used_bytes"`
}

// fleetSpace is what one atespace's actors use on one node.
type fleetSpace struct {
	Atespace    string   `json:"atespace"`
	Node        string   `json:"node"`
	MemoryBytes *float64 `json:"memory_bytes"`
	CPUCores    *float64 `json:"cpu_cores,omitempty"`
}

type fleetData struct {
	At            time.Time          `json:"at"`
	Nodes         []*fleetNode       `json:"nodes"`
	Spaces        []*fleetSpace      `json:"spaces"`
	Workers       map[string]float64 `json:"workers"` // worker state -> pods
	Unschedulable *float64           `json:"unschedulable"`
	Problems      []string           `json:"problems"`
}

func (c *clusters) serveFleet(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "Quark Cloud's token is required")
		return
	}
	if r.Method != http.MethodGet {
		clusterError(w, http.StatusMethodNotAllowed, "method", "GET")
		return
	}
	s := c.g.resources
	if s == nil {
		clusterError(w, http.StatusServiceUnavailable, "no_metrics", "Prometheus is not set up (PROMETHEUS_URL)")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 10*time.Second)
	defer cancel()
	switch r.URL.Path {
	case fleetPath:
		writeJSON(w, s.fleet(ctx))
	case fleetHistoryPath:
		node := r.URL.Query().Get("node")
		if node != "" && !nodeName.MatchString(node) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not a node name")
			return
		}
		win, ok := fleetWindows[r.URL.Query().Get("window")]
		if r.URL.Query().Get("window") == "" {
			win, ok = 24*time.Hour, true
		}
		if !ok {
			clusterError(w, http.StatusBadRequest, "bad_request", "window is 1h, 24h or 7d")
			return
		}
		h, err := s.fleetHistory(ctx, node, win)
		if err != nil {
			clusterError(w, http.StatusBadGateway, "prometheus", err.Error())
			return
		}
		writeJSON(w, h)
	default:
		clusterError(w, http.StatusNotFound, "not_found", "no such path")
	}
}

// Node expressions, each by node. node-exporter's series carry `node` (k8s/platform/monitoring/values.yaml).
const (
	fleetMemTotal = `sum by (node) (node_memory_MemTotal_bytes)`
	fleetMemUsed  = `sum by (node) (node_memory_MemTotal_bytes - node_memory_MemAvailable_bytes)`
	fleetCPUCores = `count by (node) (node_cpu_seconds_total{mode="idle"})`
	fleetCPUUsed  = `sum by (node) (rate(node_cpu_seconds_total{mode!~"idle|iowait|steal"}[5m]))`
	fleetReady    = `max by (node) (kube_node_status_condition{condition="Ready",status="true"})`
	fleetCreated  = `max by (node) (kube_node_created)`
	fleetLabels   = `max by (node, label_node_kubernetes_io_instance_type, label_topology_kubernetes_io_zone, label_karpenter_sh_nodepool) (kube_node_labels)`
)

var (
	fleetDiskSize = fmt.Sprintf(`sum by (node) (max by (node, device) (node_filesystem_size_bytes%s))`, diskMatch)
	fleetDiskUsed = fmt.Sprintf(`sum by (node) (max by (node, device) (node_filesystem_size_bytes%[1]s - node_filesystem_avail_bytes%[1]s))`, diskMatch)
)

func (s *resourceSource) fleet(ctx context.Context) *fleetData {
	out := &fleetData{At: s.now().UTC(), Nodes: []*fleetNode{}, Spaces: []*fleetSpace{}, Workers: map[string]float64{}}
	var mu sync.Mutex
	nodes := map[string]*fleetNode{}
	node := func(name string) *fleetNode {
		if nodes[name] == nil {
			nodes[name] = &fleetNode{Name: name}
		}
		return nodes[name]
	}
	var g gather
	each := func(name, q string, set func(*fleetNode, promSeries)) {
		g.run(name, func() error {
			rs, err := s.prom.query(ctx, q)
			mu.Lock()
			defer mu.Unlock()
			for _, r := range rs {
				if n := r.labels["node"]; n != "" {
					set(node(n), r)
				}
			}
			return err
		})
	}
	each("memory", fleetMemTotal, func(n *fleetNode, v promSeries) { n.MemoryBytes = v.values[0] })
	each("memory used", fleetMemUsed, func(n *fleetNode, v promSeries) { n.MemoryUsed = v.values[0] })
	each("cpus", fleetCPUCores, func(n *fleetNode, v promSeries) { n.CPUCores = v.values[0] })
	each("cpu used", fleetCPUUsed, func(n *fleetNode, v promSeries) { n.CPUUsed = v.values[0] })
	each("disk", fleetDiskSize, func(n *fleetNode, v promSeries) { n.DiskBytes = v.values[0] })
	each("disk used", fleetDiskUsed, func(n *fleetNode, v promSeries) { n.DiskUsed = v.values[0] })
	each("ready", fleetReady, func(n *fleetNode, v promSeries) { b := *v.values[0] >= 1; n.Ready = &b })
	each("created", fleetCreated, func(n *fleetNode, v promSeries) { t := int64(*v.values[0]); n.Created = &t })
	each("labels", fleetLabels, func(n *fleetNode, v promSeries) {
		n.InstanceType = v.labels["label_node_kubernetes_io_instance_type"]
		n.Zone = v.labels["label_topology_kubernetes_io_zone"]
		n.Pool = v.labels["label_karpenter_sh_nodepool"]
	})
	spaces := map[[2]string]*fleetSpace{}
	space := func(v promSeries) *fleetSpace {
		k := [2]string{v.labels["ate_template_atespace"], v.labels["node"]}
		if spaces[k] == nil {
			spaces[k] = &fleetSpace{Atespace: k[0], Node: k[1]}
		}
		return spaces[k]
	}
	eachSpace := func(name, q string, set func(*fleetSpace, promSeries)) {
		g.run(name, func() error {
			rs, err := s.prom.query(ctx, q)
			mu.Lock()
			defer mu.Unlock()
			for _, r := range rs {
				if r.labels["ate_template_atespace"] != "" && r.labels["node"] != "" {
					set(space(r), r)
				}
			}
			return err
		})
	}
	eachSpace("memory by atespace", `sum by (ate_template_atespace, node) (ate_actor_stats_memory_working_set_bytes)`,
		func(sp *fleetSpace, v promSeries) { sp.MemoryBytes = v.values[0] })
	eachSpace("cpu by atespace", `sum by (ate_template_atespace, node) (rate(ate_actor_stats_cpu_time_seconds_total[5m]))`,
		func(sp *fleetSpace, v promSeries) { sp.CPUCores = v.values[0] })
	g.run("workers", func() error {
		rs, err := s.prom.query(ctx, "sum by (ate_worker_state) (avg by (ate_worker_state, ate_workerpool_namespace, ate_workerpool_name, ate_sandbox_class) (ate_workerpool_workers))")
		mu.Lock()
		defer mu.Unlock()
		for _, r := range rs {
			out.Workers[r.labels["ate_worker_state"]] = *r.values[0]
		}
		return err
	})
	g.run("unschedulable", func() error {
		rs, err := s.prom.query(ctx, `sum(kube_pod_status_unschedulable) or vector(0)`)
		if len(rs) == 1 {
			out.Unschedulable = rs[0].values[0]
		}
		return err
	})
	out.Problems = g.problems()
	if out.Problems == nil {
		out.Problems = []string{}
	}
	for _, n := range nodes {
		out.Nodes = append(out.Nodes, n)
	}
	sort.Slice(out.Nodes, func(i, j int) bool { return out.Nodes[i].Name < out.Nodes[j].Name })
	for _, sp := range spaces {
		out.Spaces = append(out.Spaces, sp)
	}
	sort.Slice(out.Spaces, func(i, j int) bool {
		a, b := out.Spaces[i], out.Spaces[j]
		if a.Node != b.Node {
			return a.Node < b.Node
		}
		return a.Atespace < b.Atespace
	})
	return out
}

// nodeReady is whether Kubernetes calls the node Ready; ok is false when Prometheus can't say.
func (s *resourceSource) nodeReady(ctx context.Context, node string) (ready, ok bool) {
	rs, err := s.prom.query(ctx, `max(kube_node_status_condition{condition="Ready",status="true",node="`+node+`"})`)
	if err != nil || len(rs) != 1 || rs[0].values[0] == nil {
		return false, false
	}
	return *rs[0].values[0] >= 1, true
}

type fleetHistory struct {
	Start  int64                 `json:"start"` // unix seconds of the first point
	Step   int64                 `json:"step"`  // seconds between points
	Series map[string][]*float64 `json:"series"`
}

// fleetHistory is CPU, memory and disk use in percent over w, of one node or (node "") of all of them.
func (s *resourceSource) fleetHistory(ctx context.Context, node string, w time.Duration) (*fleetHistory, error) {
	g := grid{step: max(int64(w.Seconds())/fleetPoints, 60), n: fleetPoints}
	g.start = s.now().Unix() - g.step*int64(g.n-1)
	sel := ""
	if node != "" {
		sel = `node="` + node + `"` // checked against nodeName: no quotes or braces
	}
	with := func(metric, extra string) string {
		m := strings.Trim(strings.Join([]string{sel, extra}, ","), ",")
		if m == "" {
			return metric
		}
		return metric + "{" + m + "}"
	}
	dm := strings.Trim(diskMatch, "{}")
	qs := map[string]string{
		"memory": fmt.Sprintf("100 * (1 - sum(%s) / sum(%s))", with("node_memory_MemAvailable_bytes", ""), with("node_memory_MemTotal_bytes", "")),
		"cpu": fmt.Sprintf("100 * sum(rate(%s[5m])) / count(%s)", with("node_cpu_seconds_total", `mode!~"idle|iowait|steal"`),
			with("node_cpu_seconds_total", `mode="idle"`)),
		"disk": fmt.Sprintf("100 * (1 - sum(max by (node, device) (%s)) / sum(max by (node, device) (%s)))",
			with("node_filesystem_avail_bytes", dm), with("node_filesystem_size_bytes", dm)),
	}
	out := &fleetHistory{Start: g.start, Step: g.step, Series: map[string][]*float64{}}
	var mu sync.Mutex
	var ga gather
	for name, q := range qs {
		ga.run(name, func() error {
			rs, err := s.prom.queryRange(ctx, q, g)
			mu.Lock()
			defer mu.Unlock()
			if len(rs) == 1 {
				out.Series[name] = rs[0].values
			} else {
				out.Series[name] = make([]*float64, g.n)
			}
			return err
		})
	}
	if p := ga.problems(); len(p) > 0 {
		return nil, fmt.Errorf("%s", strings.Join(p, "; "))
	}
	return out, nil
}
