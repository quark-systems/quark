package main

import (
	"encoding/json"
	"strings"
	"testing"
)

func TestFleetNeedsTokenAndPrometheus(t *testing.T) {
	f := newClusterFixture(t, 200)
	if w := f.do("GET", "/_fleet", "", ""); w.Code != 401 {
		t.Fatalf("no token: %d", w.Code)
	}
	if w := f.do("GET", "/_fleet", "svc-token", ""); w.Code != 503 {
		t.Fatalf("no Prometheus: %d %s", w.Code, w.Body)
	}
}

func TestFleetNodesAndSpaces(t *testing.T) {
	f := newClusterFixture(t, 200)
	node := func(v string) string { return `{"metric":{"node":"n1"},"value":[0,"` + v + `"]}` }
	p := &fakeProm{answers: map[string]string{
		"sum by (node) (node_memory_MemTotal_bytes)":                   node("100"),
		"MemTotal_bytes - node_memory_MemAvailable":                    node("84"),
		`count by (node) (node_cpu_seconds_total{mode="idle"})`:        node("16"),
		"kube_node_status_condition":                                   node("1"),
		"kube_node_labels":                                             `{"metric":{"node":"n1","label_node_kubernetes_io_instance_type":"r8g.4xlarge","label_topology_kubernetes_io_zone":"us-west-2a"},"value":[0,"1"]}`,
		"sum by (ate_template_atespace, node) (ate_actor_stats_memory": `{"metric":{"node":"n1","ate_template_atespace":"dp-abc"},"value":[0,"40"]}`,
		"kube_pod_status_unschedulable":                                `{"metric":{},"value":[0,"2"]}`,
	}}
	f.c.g.resources = resourcesGateway(t, p).resources
	w := f.do("GET", "/_fleet", "svc-token", "")
	var d fleetData
	if err := json.Unmarshal(w.Body.Bytes(), &d); err != nil || w.Code != 200 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	if len(d.Nodes) != 1 {
		t.Fatalf("nodes %+v", d.Nodes)
	}
	n := d.Nodes[0]
	if n.Name != "n1" || *n.MemoryBytes != 100 || *n.MemoryUsed != 84 || *n.CPUCores != 16 || n.Ready == nil || !*n.Ready ||
		n.InstanceType != "r8g.4xlarge" || n.Zone != "us-west-2a" {
		t.Errorf("node %+v", n)
	}
	if len(d.Spaces) != 1 || d.Spaces[0].Atespace != "dp-abc" || *d.Spaces[0].MemoryBytes != 40 {
		t.Errorf("spaces %+v", d.Spaces)
	}
	if d.Unschedulable == nil || *d.Unschedulable != 2 {
		t.Errorf("unschedulable %v", d.Unschedulable)
	}
}

func TestFleetHistoryChecksInput(t *testing.T) {
	f := newClusterFixture(t, 200)
	p := &fakeProm{}
	f.c.g.resources = resourcesGateway(t, p).resources
	for _, bad := range []string{"?node=a%22%7D", "?window=90d"} {
		if w := f.do("GET", "/_fleet/history"+bad, "svc-token", ""); w.Code != 400 {
			t.Errorf("%s: %d", bad, w.Code)
		}
	}
	w := f.do("GET", "/_fleet/history?node=ip-10-0-1-4.us-west-2.compute.internal&window=24h", "svc-token", "")
	var h fleetHistory
	if err := json.Unmarshal(w.Body.Bytes(), &h); err != nil || w.Code != 200 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	if len(h.Series["cpu"]) != fleetPoints || len(h.Series["memory"]) != fleetPoints || len(h.Series["disk"]) != fleetPoints {
		t.Errorf("series %v", h.Series)
	}
	seen := false
	for _, q := range p.queries {
		if strings.Contains(q, `node="ip-10-0-1-4.us-west-2.compute.internal"`) {
			seen = true
		}
	}
	if !seen {
		t.Errorf("no node selector in %v", p.queries)
	}
}
