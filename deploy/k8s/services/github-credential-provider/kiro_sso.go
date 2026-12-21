package main

// A runtime owner's Builder ID sign-in for Kiro (workspace-gateway person_kiro_sso.go): its access token goes in
// Authorization on Kiro's hosts (egress-rules-person-agent-kiro-sso.yaml). The sealed refresh value carries the
// public client Quark Cloud registered for the sign-in, which refreshes it at AWS SSO OIDC; the same tokens type
// refreshes it as GitHub's and ChatGPT's: one refresh per version across replicas, the new pair persisted before the
// new access token is used. Kiro in the runtime holds only a placeholder login.

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"time"
)

const kiroSSOURI = personAgentURIPrefix + "kiro-sso"

// kiroRefreshFor stands in for a Builder ID refresh token's lifetime, which AWS doesn't give: the provider refreshes
// until AWS refuses, then the person signs in again.
const kiroRefreshFor = 10 * 365 * 24 * time.Hour

// kiroRefresh is the sealed refresh value: the refresh token and the client that refreshes it.
type kiroRefresh struct {
	RefreshToken string `json:"refresh_token"`
	ClientID     string `json:"client_id"`
	ClientSecret string `json:"client_secret"`
	Region       string `json:"region"`
}

// awsOIDC refreshes Builder ID sign-ins at https://oidc.<region>.amazonaws.com, or base in tests.
type awsOIDC struct {
	base   string
	client *http.Client
	now    func() time.Time
}

func (o *awsOIDC) Refresh(ctx context.Context, sealed string) (tokenPair, error) {
	var k kiroRefresh
	if json.Unmarshal([]byte(sealed), &k) != nil || k.RefreshToken == "" || k.ClientID == "" || !awsRegion(k.Region) {
		return tokenPair{}, fmt.Errorf("%w (not a Builder ID sign-in)", errBadRefresh)
	}
	url := o.base
	if url == "" {
		url = "https://oidc." + k.Region + ".amazonaws.com"
	}
	body, _ := json.Marshal(map[string]string{"clientId": k.ClientID, "clientSecret": k.ClientSecret,
		"grantType": "refresh_token", "refreshToken": k.RefreshToken})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url+"/token", bytes.NewReader(body))
	if err != nil {
		return tokenPair{}, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json")
	resp, err := o.client.Do(req)
	if err != nil {
		return tokenPair{}, err
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(io.LimitReader(resp.Body, 64<<10))
	return parseKiroRefresh(resp.StatusCode, raw, k)
}

// parseKiroRefresh reads AWS SSO OIDC's answer. A refused refresh (expired, revoked, or the client's secret expired)
// means the person signs in again; anything else may be passing. Errors never include the body: it carries tokens.
func parseKiroRefresh(status int, body []byte, k kiroRefresh) (tokenPair, error) {
	var r struct {
		AccessToken  string `json:"accessToken"`
		RefreshToken string `json:"refreshToken"`
		ExpiresIn    int64  `json:"expiresIn"`
	}
	_ = json.Unmarshal(body, &r)
	if status == http.StatusBadRequest || status == http.StatusUnauthorized {
		return tokenPair{}, fmt.Errorf("%w (HTTP %d)", errBadRefresh, status)
	}
	if status != http.StatusOK {
		return tokenPair{}, fmt.Errorf("aws oidc token endpoint: HTTP %d", status)
	}
	if r.AccessToken == "" || r.ExpiresIn <= 0 {
		return tokenPair{}, fmt.Errorf("aws oidc token response has no access token or expiry")
	}
	// AWS may keep the refresh token as it is; it then answers without one.
	if r.RefreshToken != "" {
		k.RefreshToken = r.RefreshToken
	}
	next, _ := json.Marshal(k)
	return tokenPair{Access: r.AccessToken, Refresh: string(next), AccessExpiresIn: time.Duration(r.ExpiresIn) * time.Second,
		RefreshExpires: kiroRefreshFor}, nil
}

// awsRegion is whether r names an AWS region (it goes in the refresh host name).
func awsRegion(r string) bool {
	if len(r) == 0 || len(r) > 30 {
		return false
	}
	dashes := 0
	for _, c := range r {
		switch {
		case c == '-':
			dashes++
		case c >= 'a' && c <= 'z', c >= '0' && c <= '9':
		default:
			return false
		}
	}
	return dashes >= 2
}
