package main

// The gateway's signed identity note for one workspace (docs/engine/hosted-listener.md).
//
// After the ID token has passed in enforce mode, the gateway signs a short-lived note for the workspace the
// request is being proxied to and sets it on the outbound request. quarkd verifies it against the public keys
// the operator configured and attaches the person it names; the note never reaches a handler, a log or storage.
// The note is a compact JWS with Ed25519, in the same envelope as quark-auth's tokens, but with its own type
// (typ: quark-gateway-identity, kind: gateway) so it can never be used as, or confused with, any other Quark
// token. Claims are serialized in quark-auth's field order so a note made here is byte for byte what the Rust
// verifier expects. The private key stays in this process; only public keys are shipped to workspaces.

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"strings"
	"time"
)

// gatewayIdentityHeader is the one header the note travels in. Fixed on purpose.
const gatewayIdentityHeader = "X-Quark-Gateway-Identity"

// gatewayIdentityNotConfiguredHeader is set by quarkd on its 503
// gateway_identity_not_configured answer (see hosted_auth.rs). The proxy's
// ModifyResponse reads it to forget a stale confirmation.
const gatewayIdentityNotConfiguredHeader = "X-Quark-Gateway-Identity-Not-Configured"

// gatewayIdentityTTL is how long a note lives; quarkd allows 30s of clock skew on top of it.
const gatewayIdentityTTL = 60 * time.Second

// gatewayIdentitySigner signs notes with one Ed25519 key. It signs only when ID_TOKEN_ENFORCE is on and the
// check passed (gateway.go); a signer is nil otherwise, and no note is issued.
type gatewayIdentitySigner struct {
	kid      string
	key      ed25519.PrivateKey
	now      func() time.Time
	jti      func() string
	issueErr error // test seam: when set, issue fails with it
}

// parseGatewayIdentitySigner reads a signing key from its secret form, `<kid>.<base64url 32-byte seed>` — the
// same string format quark-auth uses for its keys.
func parseGatewayIdentitySigner(secret string) (*gatewayIdentitySigner, error) {
	kid, seed, ok := strings.Cut(strings.TrimSpace(secret), ".")
	if !ok || kid == "" {
		return nil, errors.New("gateway identity signing key must be <kid>.<base64url seed>")
	}
	for _, c := range kid {
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '-') {
			return nil, errors.New("gateway identity signing key has a bad kid")
		}
	}
	raw, err := base64.RawURLEncoding.DecodeString(seed)
	if err != nil || len(raw) != 32 {
		return nil, errors.New("gateway identity signing key seed is not 32 bytes in base64url")
	}
	return &gatewayIdentitySigner{kid: kid, key: ed25519.NewKeyFromSeed(raw), now: time.Now, jti: randomJTI}, nil
}

func randomJTI() string {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		panic("no randomness for a gateway identity note jti")
	}
	b[6] = b[6]&0x0f | 0x70 // version 7
	b[8] = b[8]&0x3f | 0x80 // variant
	return hex.EncodeToString(b[:])
}

type gatewayIdentityHeaderJSON struct {
	Alg string `json:"alg"`
	Typ string `json:"typ"`
	Kid string `json:"kid"`
}

// Field order matches quark-auth's Claims serialization.
type gatewayIdentityClaims struct {
	Iss   string `json:"iss"`
	Sub   string `json:"sub"`
	Aud   string `json:"aud"`
	Iat   int64  `json:"iat"`
	Nbf   int64  `json:"nbf"`
	Exp   int64  `json:"exp"`
	Jti   string `json:"jti"`
	Kind  string `json:"kind"`
	Name  string `json:"name,omitempty"`
	Email string `json:"email,omitempty"`
}

// issue signs a note for person (already verified by idTokenCheck) for workspace aud. The email goes in only
// when the ID token verified it; the subject and issuer go in exactly as the token named them.
func (s *gatewayIdentitySigner) issue(person verifiedToken, aud string) (string, error) {
	if s.issueErr != nil {
		return "", s.issueErr
	}
	if person.Sub == "" || aud == "" {
		return "", errors.New("identity note needs a subject and a workspace")
	}
	now := s.now().Unix()
	head, err := json.Marshal(gatewayIdentityHeaderJSON{Alg: "EdDSA", Typ: "quark-gateway-identity", Kid: s.kid})
	if err != nil {
		return "", err
	}
	claims := gatewayIdentityClaims{
		Iss: person.Issuer, Sub: person.Sub, Aud: aud, Iat: now, Nbf: now,
		Exp: now + int64(gatewayIdentityTTL/time.Second), Jti: s.jti(), Kind: "gateway",
		Name: person.Name,
	}
	if person.EmailVerified {
		claims.Email = person.Email
	}
	body, err := json.Marshal(claims)
	if err != nil {
		return "", err
	}
	enc := base64.RawURLEncoding
	input := enc.EncodeToString(head) + "." + enc.EncodeToString(body)
	return input + "." + enc.EncodeToString(ed25519.Sign(s.key, []byte(input))), nil
}

// stripIdentityHeaders deletes every copy of the identity note a client could have sent, in every spelling
// (canonical, lower, upper, and the prefixes that could reach quarkd). It runs on the outbound request before
// the gateway sets its own note, so nothing a client sends can touch the note. Headers named in a client's
// Connection header are left alone: ReverseProxy handles hop-by-hop headers, and deleting e.g. Upgrade would
// break WebSockets.
func stripIdentityHeaders(h map[string][]string) {
	for k := range h {
		lower := strings.ToLower(k)
		if lower == gatewayIdentityHeaderLower ||
			strings.HasPrefix(lower, "x-quark-gateway-") ||
			strings.HasPrefix(lower, "x-gateway-identity") ||
			lower == "x-forwarded-identity" {
			delete(h, k)
		}
	}
}

const gatewayIdentityHeaderLower = "x-quark-gateway-identity"

// gatewayIdentityName is the audience (and the name quarkd reads from its identity file) for a workspace:
// the person's registry id, or id#name for an extra workspace. ws.User is the person's permanent id in the
// registry — created once per person and never reassigned; extra workspaces share the owner's id.
func gatewayIdentityName(ws *workspace) string {
	if ws.Name == "" {
		return ws.User
	}
	return ws.User + "#" + ws.Name
}
