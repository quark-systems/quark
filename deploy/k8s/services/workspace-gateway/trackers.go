package main

// An org's issue trackers (Quark Cloud's Connections page): an admin turns Jira on with the org's site, or Linear on,
// and each person signs in to it as themselves on their You page. The person's sign-in is kept like their agents'
// (person_agents.go: PERSON#<user> {agent_jira|agent_linear}); the org's tracker is kept here as ORG#<org>
// {tracker_<kind>: host}, which is no secret. A runtime gets a tracker's rule only when its org has the tracker on and
// its owner signed in, and the Jira rule is made for the org's own site, so a person's token goes to no other host.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// trackerKinds are the issue trackers an org can turn on; each is also a person sign-in kind (personAgentKinds).
var trackerKinds = []string{"jira", "linear"}

// trackerHosts are the hosts each tracker's sign-in may go to: Jira Cloud sites, and Linear's API.
var trackerHosts = map[string]*regexp.Regexp{
	"jira":   regexp.MustCompile(`^[a-z0-9][a-z0-9-]{0,62}\.atlassian\.net$`),
	"linear": regexp.MustCompile(`^api\.linear\.app$`),
}

func trackerRulesFile(kind string) string { return "egress-rules-person-tracker-" + kind + ".yaml" }

func (a *awsOrgAgents) SetTracker(ctx context.Context, org, kind, host string) error {
	in := &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("ORG#" + org),
		ExpressionAttributeNames: map[string]string{"#t": "tracker_" + kind}}
	if host == "" {
		in.UpdateExpression = aws.String("REMOVE #t")
	} else {
		in.UpdateExpression = aws.String("SET #t = :t")
		in.ExpressionAttributeValues = map[string]types.AttributeValue{":t": &types.AttributeValueMemberS{Value: host}}
	}
	_, err := a.ddb.UpdateItem(ctx, in)
	return err
}

func (a *awsOrgAgents) Trackers(ctx context.Context, org string) (map[string]string, error) {
	out, err := a.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &a.table, Key: pkValue("ORG#" + org), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return nil, err
	}
	hosts := map[string]string{}
	for attr, v := range out.Item {
		k, ok := strings.CutPrefix(attr, "tracker_")
		if s, isS := v.(*types.AttributeValueMemberS); ok && isS && slices.Contains(trackerKinds, k) {
			hosts[k] = s.Value
		}
	}
	return hosts, nil
}

// clusterTrackers are the trackers whose sign-ins a runtime's requests get: those its org has on and its owner signed
// in to (people), with the host each goes to.
func (c *clusters) clusterTrackers(ctx context.Context, dp string, people []string) (map[string]string, error) {
	if c.agents == nil {
		return nil, nil
	}
	org, err := c.agents.ClusterOrg(ctx, dp)
	if err != nil || org == "" {
		return nil, err
	}
	on, err := c.agents.Trackers(ctx, org)
	if err != nil {
		return nil, err
	}
	out := map[string]string{}
	for kind, host := range on {
		if slices.Contains(people, kind) && trackerHosts[kind].MatchString(host) {
			out[kind] = host
		}
	}
	return out, nil
}

// manageOrgTracker serves Quark Cloud's /_orgs/<org>/trackers/<kind>:
//   - PUT {"host", "clusters": [dp]}: the org has the tracker on at host (a Jira site, or Linear's API); its runtimes
//     get the rule for their owners' sign-ins
//   - DELETE {"clusters": [dp]}: it is off, and the rule goes
func (c *clusters) manageOrgTracker(w http.ResponseWriter, r *http.Request, org, kind string) {
	if !slices.Contains(trackerKinds, kind) {
		clusterError(w, http.StatusNotFound, "not_found", "no such tracker")
		return
	}
	var body struct {
		Host     string   `json:"host"`
		Clusters []string `json:"clusters"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 64*1024)).Decode(&body); err != nil && !errors.Is(err, io.EOF) {
		clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"host\": ..., \"clusters\": [...]}")
		return
	}
	for _, dp := range body.Clusters {
		if !dataPlaneID.MatchString(dp) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not a data plane id: "+dp)
			return
		}
	}
	host := ""
	switch r.Method {
	case http.MethodPut:
		host = strings.ToLower(strings.TrimSpace(body.Host))
		if !trackerHosts[kind].MatchString(host) {
			clusterError(w, http.StatusBadRequest, "bad_request", "not a "+kind+" host: "+host)
			return
		}
	case http.MethodDelete:
	default:
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT or DELETE")
		return
	}
	if err := c.agents.SetTracker(r.Context(), org, kind, host); err != nil {
		slog.Error("org tracker", "org", org, "kind", kind, "err", err)
		clusterError(w, http.StatusBadGateway, "store", "the org's tracker couldn't be saved")
		return
	}
	slog.Info("org tracker", "org", org, "kind", kind, "method", r.Method, "clusters", len(body.Clusters))
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 30*time.Second)
	defer cancel()
	for _, dp := range body.Clusters {
		if err := c.agents.SetClusterOrg(ctx, dp, org); err != nil {
			slog.Warn("cluster org", "dp", dp, "err", err)
			continue
		}
		c.resyncCore(ctx, dp)
	}
	w.WriteHeader(http.StatusNoContent)
}

// trackerRules are the egress rules for the trackers (kind -> host), from the files beside egress-policy.yaml, each
// made for its host.
func (p *ateProvisioner) trackerRules(trackers map[string]string) ([]*ateapi.EgressRule, error) {
	kinds := make([]string, 0, len(trackers))
	for k := range trackers {
		kinds = append(kinds, k)
	}
	slices.Sort(kinds)
	var rules []*ateapi.EgressRule
	for _, k := range kinds {
		f, err := loadProto[ateapi.EgressPolicy](filepath.Join(filepath.Dir(p.egressFile), trackerRulesFile(k)))
		if err != nil {
			return nil, fmt.Errorf("tracker %s rules: %w", k, err)
		}
		for _, rule := range f.Rules {
			if h := rule.GetHttps(); h != nil {
				h.Hostnames = []string{trackers[k]}
			}
		}
		rules = append(rules, f.Rules...)
	}
	return rules, nil
}
