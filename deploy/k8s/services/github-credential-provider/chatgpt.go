package main

// A runtime owner's ChatGPT sign-in for Codex (workspace-gateway person_chatgpt.go): its access token goes in
// Authorization on chatgpt.com (egress-rules-person-agent-chatgpt.yaml). OpenAI's refresh tokens rotate and are
// single-use, like GitHub's, so the same tokens type refreshes them: one refresh per version across replicas, the new
// pair persisted before the new access token is used. Codex in the runtime holds only a placeholder and never
// refreshes anything that reaches OpenAI.

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
)

// chatgptClientID is Codex's public OAuth client at auth.openai.com: the sign-in Quark Cloud runs is Codex's own
// device sign-in, so its tokens refresh with the same client.
const chatgptClientID = "app_EMoamEEZ73f0CkXaXp7hrann"

// chatgptRefreshFor stands in for a refresh token's lifetime, which OpenAI doesn't give (workspace-gateway's too).
const chatgptRefreshFor = 10 * 365 * 24 * time.Hour

const chatgptURI = personAgentURIPrefix + "chatgpt"

// openaiOAuth refreshes ChatGPT sign-ins at auth.openai.com.
type openaiOAuth struct {
	tokenURL string // https://auth.openai.com/oauth/token
	clientID string
	client   *http.Client
	now      func() time.Time
}

func (o *openaiOAuth) Refresh(ctx context.Context, refreshToken string) (tokenPair, error) {
	body, _ := json.Marshal(map[string]string{"client_id": o.clientID, "grant_type": "refresh_token",
		"refresh_token": refreshToken, "scope": "openid profile email"})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, o.tokenURL, bytes.NewReader(body))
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
	now := time.Now
	if o.now != nil {
		now = o.now
	}
	return parseChatGPTRefresh(resp.StatusCode, raw, now(), refreshToken)
}

// parseChatGPTRefresh reads auth.openai.com's answer. A refused refresh token (expired, used already, revoked) means
// the person signs in again; anything else may be passing. Errors never include the body: it carries tokens.
func parseChatGPTRefresh(status int, body []byte, now time.Time, old string) (tokenPair, error) {
	var r struct {
		AccessToken  string `json:"access_token"`
		RefreshToken string `json:"refresh_token"`
		ExpiresIn    int64  `json:"expires_in"`
		Error        any    `json:"error"`
	}
	_ = json.Unmarshal(body, &r)
	if status == http.StatusBadRequest || status == http.StatusUnauthorized {
		return tokenPair{}, fmt.Errorf("%w (HTTP %d)", errBadRefresh, status)
	}
	if status != http.StatusOK {
		return tokenPair{}, fmt.Errorf("openai token endpoint: HTTP %d", status)
	}
	if r.AccessToken == "" {
		return tokenPair{}, fmt.Errorf("openai token response has no access token")
	}
	// OpenAI may keep the refresh token as it is; it then answers without one.
	if r.RefreshToken == "" {
		r.RefreshToken = old
	}
	life := time.Duration(r.ExpiresIn) * time.Second
	if r.ExpiresIn <= 0 {
		exp, ok := jwtExpiry(r.AccessToken)
		if !ok || !exp.After(now) {
			return tokenPair{}, fmt.Errorf("openai access token has no expiry")
		}
		life = exp.Sub(now)
	}
	return tokenPair{Access: r.AccessToken, Refresh: r.RefreshToken, AccessExpiresIn: life, RefreshExpires: chatgptRefreshFor}, nil
}

// jwtExpiry is a JWT's exp, read without checking its signature (OpenAI checks it; this only schedules refreshes).
func jwtExpiry(tok string) (time.Time, bool) {
	parts := strings.Split(tok, ".")
	if len(parts) != 3 {
		return time.Time{}, false
	}
	raw, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return time.Time{}, false
	}
	var c struct {
		Exp int64 `json:"exp"`
	}
	if json.Unmarshal(raw, &c) != nil || c.Exp <= 0 {
		return time.Time{}, false
	}
	return time.Unix(c.Exp, 0), true
}
