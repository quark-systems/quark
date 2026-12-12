package main

// Quark Clusters (Quark Cloud on this cluster, services/workspace-gateway/clusters.go): a Cluster's actors live in
// atespace dp-<id> and act as their org's GitHub App installation, whose token Quark Cloud mints. The core holds only
// a placeholder (quark-control's EGRESS_GITHUB_TOKEN); this provider takes the real token from Quark Cloud with the
// cluster API token and hands it to atenet-egress.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"sync"
	"time"
)

// clusterAtespace is a Cluster's atespace: dp- and the data plane id's 32 hex digits (workspace-gateway clusterRef).
var clusterAtespace = regexp.MustCompile(`^dp-([0-9a-f]{32})$`)

// tokenMargin: a cached installation token (an hour long) is replaced this long before it expires.
const tokenMargin = 10 * time.Minute

type clusterTokens interface {
	// Access is the installation token for data plane dp (dp_<hex>); errNotConnected while its org has none linked.
	Access(ctx context.Context, dp string) (string, error)
}

// quarkCloudTokens asks Quark Cloud's POST /v1/data-planes/<dp>/github-token, as the Quark Cluster.
type quarkCloudTokens struct {
	url, token string // QUARK_CLOUD_INTERNAL_URL, CLUSTER_API_TOKEN
	client     *http.Client
	now        func() time.Time

	mu    sync.Mutex
	cache map[string]*clusterToken
}

type clusterToken struct {
	mu      sync.Mutex // one fetch per Cluster at a time
	token   string
	expires time.Time
}

func newQuarkCloudTokens(url, token string) *quarkCloudTokens {
	return &quarkCloudTokens{url: strings.TrimRight(url, "/"), token: token, client: &http.Client{Timeout: 15 * time.Second},
		now: time.Now, cache: map[string]*clusterToken{}}
}

func (q *quarkCloudTokens) Access(ctx context.Context, dp string) (string, error) {
	q.mu.Lock()
	e, ok := q.cache[dp]
	if !ok {
		e = &clusterToken{}
		q.cache[dp] = e
	}
	q.mu.Unlock()
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.token != "" && q.now().Before(e.expires.Add(-tokenMargin)) {
		return e.token, nil
	}
	tok, exp, err := q.fetch(ctx, dp)
	if err != nil {
		return "", err
	}
	e.token, e.expires = tok, exp
	return tok, nil
}

func (q *quarkCloudTokens) fetch(ctx context.Context, dp string) (string, time.Time, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, q.url+"/v1/data-planes/"+dp+"/github-token", nil)
	if err != nil {
		return "", time.Time{}, err
	}
	req.Header.Set("Authorization", "Bearer "+q.token)
	resp, err := q.client.Do(req)
	if err != nil {
		return "", time.Time{}, fmt.Errorf("quark cloud: %w", err)
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 64<<10))
	switch resp.StatusCode {
	case http.StatusOK:
	case http.StatusConflict: // not_linked: the org has no installation
		return "", time.Time{}, errNotConnected
	default: // never the body: it may carry a token
		return "", time.Time{}, fmt.Errorf("quark cloud github-token: HTTP %d", resp.StatusCode)
	}
	var r struct {
		Token     string    `json:"token"`
		ExpiresAt time.Time `json:"expires_at"`
	}
	if err := json.Unmarshal(body, &r); err != nil || r.Token == "" || r.ExpiresAt.IsZero() {
		return "", time.Time{}, errors.New("quark cloud github-token: unexpected response")
	}
	return r.Token, r.ExpiresAt, nil
}

// noUserTokens: no quark8s GitHub App here, so a workspace's user has no token.
type noUserTokens struct{}

func (noUserTokens) Access(context.Context, string) (string, error) { return "", errNotConnected }

// noClusterTokens: Quark Cloud isn't configured here, so a Cluster's actor gets nothing.
type noClusterTokens struct{}

func (noClusterTokens) Access(context.Context, string) (string, error) { return "", errNotConnected }
