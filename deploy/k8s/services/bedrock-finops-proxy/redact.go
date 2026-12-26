package main

import (
	"io"
	"os"
	"regexp"
	"sort"
	"strings"
)

// This file is the same in every Go service here (each builds alone), and mirrors crates/quark-redact: no token, key or
// password reaches a log, whoever can read it. TestRedactIsTheSameEverywhere in workspace-gateway compares the copies.

const redacted = "[redacted]"

var (
	// Shapes that are secrets on their own: private keys, JWTs, provider and Quark Cloud keys.
	secretShapes = regexp.MustCompile(strings.Join([]string{
		`(?s:-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z))`,
		`\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}`,
		`\bsk-[A-Za-z0-9_\-]{16,}`,
		`\bgh[pousr]_[A-Za-z0-9]{20,}`,
		`\bgithub_pat_[A-Za-z0-9_]{20,}`,
		`\bglpat-[A-Za-z0-9_\-]{16,}`,
		`\b(?:AKIA|ASIA)[A-Z0-9]{16}\b`,
		`\bxox[abposr]-[A-Za-z0-9\-]{10,}`,
		`\bph[cx]_[A-Za-z0-9]{20,}`,
		`\bAIza[0-9A-Za-z_\-]{30,}`,
		`\bya29\.[0-9A-Za-z_\-]{20,}`,
		`\bhf_[A-Za-z0-9]{20,}`,
		`\bksk_[A-Za-z0-9_\-]{16,}`,
		`\blin_(?:api|oauth)_[A-Za-z0-9]{20,}`,
		`\bATATT[A-Za-z0-9_\-=]{20,}`,
		`\b(?:dc|inv|lc|pv|reg|rt|st|x)_[A-Za-z0-9_\-]{43}`,
		// A device's sign-in to a person's own Quark.
		`\bqkd_[A-Za-z0-9_\-]{43}`,
	}, "|"))
	// What goes before the secret is kept, as group 1.
	secretPlaces = []*regexp.Regexp{
		regexp.MustCompile(`(?i)(\b(?:bearer|basic)[\s.]+)[A-Za-z0-9._~+/=\-]{12,}`),
		regexp.MustCompile(`(?i)(\b[a-z][a-z0-9+.\-]*://)(?:[^\s/:@"'\\]*:[^\s/@"'\\]+|[^\s/:@"'\\]{20,})@`),
		regexp.MustCompile(`(?i)([?&](?:code|state|key|sig|signature|nonce|x-amz-(?:signature|credential|security-token))=)[^\s&"'\\#]+`),
		regexp.MustCompile(`(/v1/coordinator/[^/\s"'\\]+/)[^/\s"'\\?]+`),
		regexp.MustCompile(`(?i)(\bcookie(?:\\?["'])?\s*[:=]\s*(?:\\?["'])?)[^\r\n"'\\]{4,}`),
	}
	// NAME=value, NAME: value, "name": "value" (also inside a JSON string), where the name says secret.
	secretAssigned = regexp.MustCompile(`(?i)(\b[A-Z0-9_\-]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API[_\-]?KEY|ACCESS[_\-]?KEY|PRIVATE[_\-]?KEY|SIGNING[_\-]?KEY|CREDENTIALS?|AUTHORIZATION|COOKIE|_AUTH)(?:[_\-][A-Z0-9_\-]*)?(?:\\?["'])?\s*[:=]\s*(?:\\?["'])?)([^\s"',;&\\\[{(<$][^\s"',;&\\]{3,})`)
	// Values that are plainly no secret.
	notSecret = regexp.MustCompile(`(?i)^(?:true|false|null|none|some|missing|unset|bearer|basic|//.*)[}\]).:]*$`)

	numeric       = regexp.MustCompile(`^[0-9.\-+_%]*[}\]).:]*$`)
	passwordName  = regexp.MustCompile(`(?i)passw|secret`)
	secretEnvName = regexp.MustCompile(`(?i)(?:SECRET|TOKEN|PASSWORD|PASSWD|API_?KEY|ACCESS_KEY|PRIVATE_KEY|SIGNING_KEY|CREDENTIALS?)$`)
)

// redactor replaces what looks like a secret, and the exact values in known.
type redactor struct{ known *strings.Replacer }

// newRedactor knows the secrets in env (os.Environ()): the variables whose name says so.
func newRedactor(env []string) redactor {
	var known []string
	for _, kv := range env {
		name, value, _ := strings.Cut(kv, "=")
		value = strings.TrimSpace(value)
		// Not a path to one, nor so short that replacing it would blank ordinary words.
		if secretEnvName.MatchString(name) && len(value) >= 8 && !strings.HasPrefix(value, "/") && !notSecret.MatchString(value) {
			known = append(known, value)
		}
	}
	sort.Slice(known, func(i, j int) bool { return len(known[i]) > len(known[j]) }) // one that holds another goes whole
	var pairs []string
	for _, k := range known {
		pairs = append(pairs, k, redacted)
	}
	return redactor{strings.NewReplacer(pairs...)}
}

func (r redactor) redact(s string) string {
	s = r.known.Replace(s)
	s = secretShapes.ReplaceAllLiteralString(s, redacted)
	for i, re := range secretPlaces {
		with := "${1}" + redacted
		if i == 1 { // scheme://user:pass@
			with += "@"
		}
		s = re.ReplaceAllString(s, with)
	}
	return secretAssigned.ReplaceAllStringFunc(s, func(m string) string {
		g := secretAssigned.FindStringSubmatch(m)
		if len(g) != 3 || notSecret.MatchString(g[2]) || isCount(g[1], g[2]) {
			return m
		}
		return g[1] + redacted
	})
}

// isCount is whether the number value is a count and not a secret, by what stands before it. A bare JSON number is one,
// and must stay for the line to stay JSON ("tokens":1234). So is tokens=1234, but not password=1234.
func isCount(before, value string) bool {
	return numeric.MatchString(value) && !strings.HasSuffix(before, `"`) && !strings.HasSuffix(before, "'") &&
		(strings.ContainsAny(before, `"'`) || !passwordName.MatchString(before))
}

type redactedWriter struct {
	redactor
	to io.Writer
}

func (w redactedWriter) Write(b []byte) (int, error) {
	if _, err := io.WriteString(w.to, w.redact(string(b))); err != nil {
		return 0, err
	}
	return len(b), nil
}

// redactedLog is where the service logs: to, with secrets removed. slog hands each record over in one Write, so a
// secret is never split.
func redactedLog(to io.Writer) io.Writer { return redactedWriter{newRedactor(os.Environ()), to} }
