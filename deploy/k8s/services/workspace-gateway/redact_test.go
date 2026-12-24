package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"log/slog"
	"os"
	"strings"
	"testing"
)

func TestLogsHoldNoSecrets(t *testing.T) {
	const jwt = "eyJhbGciOiJFZERTQSJ9.eyJzdWIiOiJ1c3JfMSJ9.c2lnbmF0dXJlLXZhbHVl"
	t.Setenv("CLUSTER_API_TOKEN", "plain-words-only")
	t.Setenv("SOME_TOKEN_FILE", "/etc/token")
	inv := "inv_" + strings.Repeat("Ab-_", 11)[:43]
	for in, want := range map[string]string{
		"GET /v1/events?cursor=7&access_token=" + jwt:                     "GET /v1/events?cursor=7&access_token=[redacted]",
		"Sec-WebSocket-Protocol: quark.v1, bearer." + jwt:                 "Sec-WebSocket-Protocol: quark.v1, bearer.[redacted]",
		"Authorization: Bearer 0123456789abcdef":                          "Authorization: Bearer [redacted]",
		"clone https://me:s3cretpass@github.com/x/y":                      "clone https://[redacted]@github.com/x/y",
		"cb?code=abc123&state=xyz":                                        "cb?code=[redacted]&state=[redacted]",
		"sent plain-words-only":                                           "sent [redacted]",
		"path /invite/" + inv:                                             "path /invite/[redacted]",
		`answer {"refresh_token":"abcd-efgh"}`:                            `answer {"refresh_token":"[redacted]"}`,
		`{"password":"1234567890","tokens":1234}`:                         `{"password":"[redacted]","tokens":1234}`,
		"input_tokens=1234 token=none /dp/dp_a1/v1/health tsk_01a0fe6f61": "input_tokens=1234 token=none /dp/dp_a1/v1/health tsk_01a0fe6f61",
	} {
		var b bytes.Buffer
		slog.New(slog.NewJSONHandler(redactedLog(&b), nil)).Info("m", "err", errors.New(in), "tokens", 1234567)
		var line struct {
			Err    string
			Tokens int
		}
		if err := json.Unmarshal(b.Bytes(), &line); err != nil {
			t.Fatalf("%s: %v", b.String(), err)
		}
		if line.Err != want || line.Tokens != 1234567 {
			t.Errorf("logged %q, want %q", line.Err, want)
		}
	}
}

func TestRedactIsTheSameEverywhere(t *testing.T) {
	mine, err := os.ReadFile("redact.go")
	if err != nil {
		t.Fatal(err)
	}
	for _, s := range []string{"bedrock-finops-proxy", "github-credential-provider"} {
		theirs, err := os.ReadFile("../" + s + "/redact.go")
		if errors.Is(err, os.ErrNotExist) {
			t.Skip("the other services aren't here (an image build)")
		}
		if err != nil || !bytes.Equal(mine, theirs) {
			t.Errorf("%s/redact.go differs (%v): copy it", s, err)
		}
	}
}
