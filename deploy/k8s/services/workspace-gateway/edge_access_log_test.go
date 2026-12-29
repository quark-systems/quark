package main

import (
	"os"
	"reflect"
	"regexp"
	"strings"
	"testing"

	"sigs.k8s.io/yaml"
)

// Both edges write the same access log format. The test reads the two
// EnvoyProxy manifests, resolves anchors and `<<` merges, and compares
// their telemetry.accessLog values.

func readEnvoyProxyAccessLog(t *testing.T, path string) interface{} {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	// sigs.k8s.io/yaml parses one document at a time; split on the
	// document separator and keep the EnvoyProxy document.
	for _, doc := range strings.Split(string(data), "\n---\n") {
		var v map[string]interface{}
		if err := yaml.Unmarshal([]byte(doc), &v); err != nil {
			t.Fatalf("parse %s: %v", path, err)
		}
		if v["kind"] != "EnvoyProxy" {
			continue
		}
		spec, ok := v["spec"].(map[string]interface{})
		if !ok {
			t.Fatalf("%s: EnvoyProxy has no spec map", path)
		}
		telemetry, ok := spec["telemetry"].(map[string]interface{})
		if !ok {
			t.Fatalf("%s: EnvoyProxy has no telemetry map", path)
		}
		accessLog, ok := telemetry["accessLog"].(map[string]interface{})
		if !ok {
			t.Fatalf("%s: EnvoyProxy has no telemetry.accessLog map", path)
		}
		return accessLog
	}
	t.Fatalf("%s: no EnvoyProxy document found", path)
	return nil
}

func TestEdgeAccessLogsMatch(t *testing.T) {
	eks := readEnvoyProxyAccessLog(t, "../../k8s/eks/edge.yaml")
	platform := readEnvoyProxyAccessLog(t, "../../k8s/platform/edge/gateway.yaml")
	if !reflect.DeepEqual(eks, platform) {
		t.Errorf("telemetry.accessLog differs between the edges:\nEKS: %#v\nplatform: %#v", eks, platform)
	}
}

// formatStrings collects every format string in an accessLog value:
// the values of format.json and any format.text.
func formatStrings(v interface{}, out *[]string) {
	switch v := v.(type) {
	case map[string]interface{}:
		for k, val := range v {
			if k == "json" {
				if m, ok := val.(map[string]interface{}); ok {
					for _, s := range m {
						if s, ok := s.(string); ok {
							*out = append(*out, s)
						}
					}
					continue
				}
			}
			if k == "text" {
				if s, ok := val.(string); ok {
					*out = append(*out, s)
				}
				continue
			}
			formatStrings(val, out)
		}
	case []interface{}:
		for _, item := range v {
			formatStrings(item, out)
		}
	}
}

var accessLogOperator = regexp.MustCompile(`%([A-Z_]+)(?:\(([^)]*)\))?%`)

// No format string may use a path operator that keeps the query: the
// query can carry a sign-in token or callback code.
func TestEdgeAccessLogFormatsDropQuery(t *testing.T) {
	for _, path := range []string{"../../k8s/eks/edge.yaml", "../../k8s/platform/edge/gateway.yaml"} {
		accessLog := readEnvoyProxyAccessLog(t, path)
		var formats []string
		formatStrings(accessLog, &formats)
		if len(formats) == 0 {
			t.Fatalf("%s: no access log format strings found", path)
		}
		for _, format := range formats {
			for _, m := range accessLogOperator.FindAllStringSubmatch(format, -1) {
				op, arg := m[1], m[2]
				switch op {
				case "QUERY_PARAM", "QUERY_PARAMS":
					t.Errorf("%s: format %q uses %%%s%%, which keeps the query", path, format, op)
				case "PATH":
					// Default is with the query (WQ); only NQ drops it.
					if !strings.HasPrefix(arg, "NQ") {
						t.Errorf("%s: format %q uses %%PATH(%s)%%, which keeps the query", path, format, arg)
					}
				case "REQ", "REQUEST_HEADER":
					if strings.Contains(arg, ":PATH") || strings.Contains(arg, ":path") {
						t.Errorf("%s: format %q uses %%%s(%s)%%, which keeps the query", path, format, op, arg)
					}
				}
			}
		}
	}
}
