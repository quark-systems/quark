package main

// A person's GitHub sign-in at the edge: when someone signs in to Quark Cloud with GitHub, Quark Cloud hands the GitHub
// App user token it got (access + refresh) here, and forgets it. This gateway seals it into USER#<user> the same way
// /github/callback does for workspaces (awsTokenStore), and github-credential-provider adds it to the GitHub requests
// of every runtime they own (CLUSTER#<dp> {owner}), refreshing it with Quark Cloud's App. So a runtime reaches every
// repo its owner can reach where the App is installed, in any account, without an org installation link.

import (
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"regexp"
	"strings"
	"time"
)

// githubLoginName is a GitHub login: letters, digits and single hyphens, at most 39.
var githubLoginName = regexp.MustCompile(`^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$`)

// personGitHubMax bounds the body: two tokens and a few numbers.
const personGitHubMax = 16 << 10

// putPersonGitHub serves Quark Cloud's PUT /_people/<user>/github
// {"login", "id", "access_token", "refresh_token", "expires_in", "refresh_token_expires_in"} (seconds).
func (c *clusters) putPersonGitHub(w http.ResponseWriter, r *http.Request, person string) {
	if r.Method != http.MethodPut {
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT")
		return
	}
	if c.ghTokens == nil {
		clusterError(w, http.StatusNotFound, "not_found", "this Quark Cluster keeps no one's GitHub sign-in")
		return
	}
	var body struct {
		Login     string `json:"login"`
		ID        int64  `json:"id"`
		Access    string `json:"access_token"`
		Refresh   string `json:"refresh_token"`
		ExpiresIn int64  `json:"expires_in"`
		RefreshIn int64  `json:"refresh_token_expires_in"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, personGitHubMax)).Decode(&body); err != nil {
		clusterError(w, http.StatusBadRequest, "bad_request", "expected the GitHub sign-in as JSON")
		return
	}
	token := func(s string) bool { return s != "" && len(s) <= 4096 && !strings.ContainsAny(s, " \t\r\n") }
	// Only expiring tokens: one that never expires can't be refreshed, and the provider would hand out a dead one
	// after it is revoked. GitHub Apps with "Expire user authorization tokens" on (the default) give these.
	if !githubLoginName.MatchString(body.Login) || body.ID <= 0 || !token(body.Access) || !token(body.Refresh) ||
		body.ExpiresIn <= 0 || body.RefreshIn <= 0 {
		clusterError(w, http.StatusBadRequest, "bad_request", "expected a login, an id and an expiring token pair")
		return
	}
	now := time.Now()
	err := c.ghTokens.SaveGitHub(r.Context(), person, ghUser{Login: body.Login, ID: body.ID}, tokenSet{
		Access: body.Access, Refresh: body.Refresh,
		AccessExp:  now.Add(time.Duration(body.ExpiresIn) * time.Second),
		RefreshExp: now.Add(time.Duration(body.RefreshIn) * time.Second),
	})
	if err != nil {
		slog.Error("person github", "person", person, "err", err)
		clusterError(w, http.StatusBadGateway, "store", "the GitHub sign-in couldn't be saved")
		return
	}
	slog.Info("person github", "person", person, "login", body.Login)
	w.WriteHeader(http.StatusNoContent)
}
