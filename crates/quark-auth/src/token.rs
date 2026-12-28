//! Making and checking tokens.

use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, Verifier as _};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::keys::{Jwks, KeyPair};
use crate::policy::Role;
use crate::AuthError;

/// Clock skew a verifier forgives on `exp` and `nbf`.
pub const LEEWAY: Duration = Duration::from_secs(30);

/// What a token stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    /// A person, for one data plane. `sub` is the user id.
    User,
    /// A node, for its data plane's core. `sub` is the node id.
    Node,
    /// A data-plane core, for the control plane. `sub` is the data plane id.
    Core,
    /// A person, for the control plane's own API. `sub` is the user id.
    Session,
    /// A gateway's short-lived identity note for one workspace. `sub` is the
    /// sign-in service's permanent id for the person, `aud` is the workspace.
    /// Never accepted by the other kinds' verifiers.
    Gateway,
}

impl TokenKind {
    /// The longest a token of this kind may live. A verifier refuses a
    /// longer one even when the signature is good.
    pub fn max_lifetime(self) -> Duration {
        match self {
            TokenKind::User | TokenKind::Session => Duration::from_secs(15 * 60),
            TokenKind::Node | TokenKind::Core => Duration::from_secs(60 * 60),
            TokenKind::Gateway => Duration::from_secs(120),
        }
    }
}

/// A token's claims. Which optional claims must be present depends on
/// [`TokenKind`]: `org` and `role` for a user, `org` for a core, `instance`
/// for a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub iat: i64,
    pub nbf: i64,
    pub exp: i64,
    pub jti: String,
    pub kind: TokenKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// The machine a node token is bound to, such as an EC2 instance id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// A display name, for people only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The person's email, for a gateway identity note only, and only when
    /// the sign-in service verified it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The person's GitHub account, `<numeric id>:<login>`, when they
    /// signed in with GitHub: what their commits are stamped with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
}

impl Claims {
    /// The person's GitHub `(numeric id, login)`, from [`Claims::github`].
    pub fn github_account(&self) -> Option<(&str, &str)> {
        let (id, login) = self.github.as_deref()?.split_once(':')?;
        (!id.is_empty() && !login.is_empty()).then_some((id, login))
    }
}

impl Claims {
    fn check_shape(&self) -> Result<(), AuthError> {
        if self.sub.is_empty() {
            return Err(AuthError::MissingClaim("sub"));
        }
        match self.kind {
            TokenKind::User => {
                if self.org.as_deref().unwrap_or("").is_empty() {
                    return Err(AuthError::MissingClaim("org"));
                }
                if self.role.is_none() {
                    return Err(AuthError::MissingClaim("role"));
                }
            }
            TokenKind::Core => {
                if self.org.as_deref().unwrap_or("").is_empty() {
                    return Err(AuthError::MissingClaim("org"));
                }
            }
            TokenKind::Session | TokenKind::Gateway => {}
            TokenKind::Node => {
                if self.instance.as_deref().unwrap_or("").is_empty() {
                    return Err(AuthError::MissingClaim("instance"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
    kid: String,
}

/// Who a user token is for.
#[derive(Debug, Clone, Copy)]
pub struct Person<'a> {
    pub sub: &'a str,
    pub org: &'a str,
    pub role: Role,
    pub name: Option<&'a str>,
    /// Their GitHub `(numeric id, login)`, when they signed in with GitHub.
    pub github: Option<(&'a str, &'a str)>,
}

/// Signs tokens as one issuer.
#[derive(Debug, Clone)]
pub struct Issuer {
    iss: String,
    key: KeyPair,
}

impl Issuer {
    pub fn new(iss: impl Into<String>, key: KeyPair) -> Self {
        Self {
            iss: iss.into(),
            key,
        }
    }

    pub fn iss(&self) -> &str {
        &self.iss
    }

    pub fn key(&self) -> &KeyPair {
        &self.key
    }

    /// A user's token for data plane `aud`.
    pub fn user(
        &self,
        person: &Person<'_>,
        aud: &str,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> Result<String, AuthError> {
        let mut c = self.claims(TokenKind::User, person.sub, aud, ttl, now)?;
        c.org = Some(person.org.into());
        c.role = Some(person.role);
        c.name = person.name.map(Into::into);
        c.github = person.github.map(|(id, login)| format!("{id}:{login}"));
        self.sign(&c)
    }

    /// A node's token for its data plane `aud`, bound to `instance`.
    pub fn node(
        &self,
        sub: &str,
        aud: &str,
        instance: &str,
        pool: Option<&str>,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> Result<String, AuthError> {
        let mut c = self.claims(TokenKind::Node, sub, aud, ttl, now)?;
        c.instance = Some(instance.into());
        c.pool = pool.map(Into::into);
        self.sign(&c)
    }

    /// A data-plane core's token for the control plane `aud`.
    pub fn core(
        &self,
        data_plane: &str,
        aud: &str,
        org: &str,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> Result<String, AuthError> {
        let mut c = self.claims(TokenKind::Core, data_plane, aud, ttl, now)?;
        c.org = Some(org.into());
        self.sign(&c)
    }

    /// A person's token for the control plane's own API: `aud` is the
    /// issuer itself.
    pub fn session(
        &self,
        sub: &str,
        name: Option<&str>,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> Result<String, AuthError> {
        let mut c = self.claims(TokenKind::Session, sub, &self.iss, ttl, now)?;
        c.name = name.map(Into::into);
        self.sign(&c)
    }

    /// A gateway identity note for `sub` at workspace `aud`. `email` is
    /// included only when the caller already checked it was verified.
    /// The gateway in Go signs these; this exists for tests and so the
    /// format has one Rust definition.
    pub fn gateway(
        &self,
        sub: &str,
        aud: &str,
        name: Option<&str>,
        email: Option<&str>,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> Result<String, AuthError> {
        let mut c = self.claims(TokenKind::Gateway, sub, aud, ttl, now)?;
        c.name = name.map(Into::into);
        c.email = email.map(Into::into);
        self.sign(&c)
    }

    fn claims(
        &self,
        kind: TokenKind,
        sub: &str,
        aud: &str,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> Result<Claims, AuthError> {
        if ttl > kind.max_lifetime() || ttl.is_zero() {
            return Err(AuthError::Lifetime);
        }
        let iat = now.unix_timestamp();
        Ok(Claims {
            iss: self.iss.clone(),
            sub: sub.into(),
            aud: aud.into(),
            iat,
            nbf: iat,
            exp: iat + ttl.as_secs() as i64,
            jti: uuid::Uuid::now_v7().simple().to_string(),
            kind,
            org: None,
            role: None,
            instance: None,
            pool: None,
            name: None,
            email: None,
            github: None,
        })
    }

    /// Sign claims as they are. Prefer [`Issuer::user`], [`Issuer::node`]
    /// and [`Issuer::core`], which fill and bound them.
    pub fn sign(&self, claims: &Claims) -> Result<String, AuthError> {
        claims.check_shape()?;
        let header = Header {
            alg: "EdDSA".into(),
            // A gateway note must never be mistaken for a Quark token.
            typ: Some(match claims.kind {
                TokenKind::Gateway => "quark-gateway-identity".into(),
                _ => "JWT".into(),
            }),
            kid: self.key.kid().into(),
        };
        let head = B64.encode(serde_json::to_vec(&header).expect("header serializes"));
        let body = B64.encode(serde_json::to_vec(claims).expect("claims serialize"));
        let input = format!("{head}.{body}");
        let sig = self.key.signing().sign(input.as_bytes());
        Ok(format!("{input}.{}", B64.encode(sig.to_bytes())))
    }
}

/// Checks tokens from one issuer, for one audience and kind.
#[derive(Debug, Clone)]
pub struct Verifier {
    pub issuer: String,
    pub audience: String,
    pub kind: TokenKind,
    pub jwks: Jwks,
}

impl Verifier {
    pub fn verify(&self, token: &str, now: OffsetDateTime) -> Result<Claims, AuthError> {
        self.verify_inner(token, now, 0, Some(self.issuer.as_str()))
    }

    /// [`Verifier::verify`], also taking a token that expired less than
    /// `grace` ago. For a party that proves who it is another way as well,
    /// such as a node re-entering after a long sleep.
    pub fn verify_expired_within(
        &self,
        token: &str,
        now: OffsetDateTime,
        grace: Duration,
    ) -> Result<Claims, AuthError> {
        self.verify_inner(
            token,
            now,
            grace.as_secs() as i64,
            Some(self.issuer.as_str()),
        )
    }

    /// Verifies a gateway identity note: the signature, `typ`, kind,
    /// audience and time window as usual, but no pinned issuer — the note's
    /// `iss` is whatever the sign-in service named itself. Callers must
    /// still check the issuer's shape (https, or loopback in tests) before
    /// trusting it.
    pub fn verify_gateway(&self, token: &str, now: OffsetDateTime) -> Result<Claims, AuthError> {
        if self.kind != TokenKind::Gateway {
            return Err(AuthError::Kind);
        }
        self.verify_inner(token, now, 0, None)
    }

    fn verify_inner(
        &self,
        token: &str,
        now: OffsetDateTime,
        grace: i64,
        issuer: Option<&str>,
    ) -> Result<Claims, AuthError> {
        let mut parts = token.trim().split('.');
        let (Some(head), Some(body), Some(sig), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AuthError::Malformed("expected three parts"));
        };
        let header: Header = decode_json(head)?;
        if header.alg != "EdDSA" {
            return Err(AuthError::Algorithm);
        }
        // The type is part of the kind: a gateway note is never a JWT and
        // a JWT is never a gateway note.
        let want_typ = match self.kind {
            TokenKind::Gateway => Some("quark-gateway-identity"),
            _ => Some("JWT"),
        };
        if header.typ.as_deref() != want_typ {
            return Err(AuthError::Kind);
        }
        let key = self.jwks.find(&header.kid).ok_or(AuthError::UnknownKey)?;
        let sig: [u8; 64] = B64
            .decode(sig)
            .map_err(|_| AuthError::Malformed("signature is not base64url"))?
            .try_into()
            .map_err(|_| AuthError::Malformed("signature length"))?;
        let input_len = head.len() + 1 + body.len();
        key.verify(
            &token.trim().as_bytes()[..input_len],
            &Signature::from_bytes(&sig),
        )
        .map_err(|_| AuthError::Signature)?;

        let claims: Claims = decode_json(body)?;
        if let Some(want) = issuer {
            if claims.iss != want {
                return Err(AuthError::Issuer);
            }
        }
        if claims.aud != self.audience {
            return Err(AuthError::Audience);
        }
        if claims.kind != self.kind {
            return Err(AuthError::Kind);
        }
        let now = now.unix_timestamp();
        let leeway = LEEWAY.as_secs() as i64;
        if now >= claims.exp + leeway + grace {
            return Err(AuthError::Expired);
        }
        if now + leeway < claims.nbf {
            return Err(AuthError::NotYetValid);
        }
        if claims.exp - claims.iat > claims.kind.max_lifetime().as_secs() as i64
            || claims.exp <= claims.iat
        {
            return Err(AuthError::Lifetime);
        }
        claims.check_shape()?;
        Ok(claims)
    }
}

fn decode_json<T: for<'de> Deserialize<'de>>(part: &str) -> Result<T, AuthError> {
    let bytes = B64
        .decode(part)
        .map_err(|_| AuthError::Malformed("part is not base64url"))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| AuthError::Malformed("part is not the expected JSON"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{Jwk, Jwks};

    const CP: &str = "https://cp.example";

    fn now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()
    }

    fn setup() -> (Issuer, Verifier) {
        let key = KeyPair::generate().unwrap();
        let jwks = Jwks::of(&[&key]);
        (
            Issuer::new(CP, key),
            Verifier {
                issuer: CP.into(),
                audience: "dp_1".into(),
                kind: TokenKind::User,
                jwks,
            },
        )
    }

    fn user(i: &Issuer, aud: &str, ttl: u64) -> String {
        let p = Person {
            sub: "usr_1",
            org: "org_1",
            role: Role::Member,
            name: Some("Ada"),
            github: Some(("42", "ada")),
        };
        i.user(&p, aud, Duration::from_secs(ttl), now()).unwrap()
    }

    #[test]
    fn a_good_user_token_verifies() {
        let (i, v) = setup();
        let c = v.verify(&user(&i, "dp_1", 900), now()).unwrap();
        assert_eq!(c.sub, "usr_1");
        assert_eq!(c.role, Some(Role::Member));
        assert_eq!(c.github_account(), Some(("42", "ada")));
        assert_eq!(c.org.as_deref(), Some("org_1"));
    }

    #[test]
    fn another_data_plane_is_refused() {
        let (i, v) = setup();
        assert_eq!(
            v.verify(&user(&i, "dp_2", 900), now()),
            Err(AuthError::Audience)
        );
    }

    #[test]
    fn expiry_honours_the_leeway_and_no_more() {
        let (i, v) = setup();
        let t = user(&i, "dp_1", 60);
        let at = |s| now() + time::Duration::seconds(s);
        assert!(v.verify(&t, at(60 + 29)).is_ok());
        assert_eq!(v.verify(&t, at(60 + 30)), Err(AuthError::Expired));
        assert_eq!(
            v.verify(&t, now() - time::Duration::seconds(31)),
            Err(AuthError::NotYetValid)
        );
    }

    #[test]
    fn an_expired_token_passes_only_within_the_grace_asked_for() {
        let (i, v) = setup();
        let t = user(&i, "dp_1", 60);
        let at = |s| now() + time::Duration::seconds(s);
        let grace = Duration::from_secs(3600);
        assert!(v.verify_expired_within(&t, at(60 + 600), grace).is_ok());
        assert_eq!(
            v.verify_expired_within(&t, at(60 + 30 + 3600), grace),
            Err(AuthError::Expired)
        );
        let (other, _) = setup();
        assert_eq!(
            v.verify_expired_within(&user(&other, "dp_1", 60), at(70), grace),
            Err(AuthError::UnknownKey)
        );
    }

    #[test]
    fn issuers_will_not_make_long_tokens() {
        let (i, _) = setup();
        assert_eq!(
            i.user(
                &Person {
                    sub: "u",
                    org: "o",
                    role: Role::Admin,
                    name: None,
                    github: None,
                },
                "dp_1",
                Duration::from_secs(901),
                now()
            ),
            Err(AuthError::Lifetime)
        );
    }

    #[test]
    fn a_long_token_is_refused_even_when_signed() {
        let (i, v) = setup();
        let mut c = v.verify(&user(&i, "dp_1", 900), now()).unwrap();
        c.exp = c.iat + 24 * 3600;
        assert_eq!(
            v.verify(&i.sign(&c).unwrap(), now()),
            Err(AuthError::Lifetime)
        );
    }

    #[test]
    fn tampering_breaks_the_signature() {
        let (i, v) = setup();
        let t = user(&i, "dp_1", 900);
        let parts: Vec<&str> = t.split('.').collect();
        let mut c: Claims = decode_json(parts[1]).unwrap();
        c.role = Some(Role::Admin);
        let forged = format!(
            "{}.{}.{}",
            parts[0],
            B64.encode(serde_json::to_vec(&c).unwrap()),
            parts[2]
        );
        assert_eq!(v.verify(&forged, now()), Err(AuthError::Signature));
    }

    #[test]
    fn other_algorithms_and_keys_are_refused() {
        let (i, v) = setup();
        let t = user(&i, "dp_1", 900);
        let rest = t.split_once('.').unwrap().1;
        let none = B64.encode(br#"{"alg":"none","kid":"x"}"#);
        assert_eq!(
            v.verify(&format!("{none}.{rest}"), now()),
            Err(AuthError::Algorithm)
        );
        let (other, _) = setup();
        assert_eq!(
            v.verify(&user(&other, "dp_1", 900), now()),
            Err(AuthError::UnknownKey)
        );
        for junk in ["", "a.b", "a.b.c.d", "!!.!!.!!"] {
            assert!(matches!(
                v.verify(junk, now()),
                Err(AuthError::Malformed(_))
            ));
        }
    }

    #[test]
    fn a_node_token_cannot_be_used_as_a_user_token() {
        let (i, v) = setup();
        let t = i
            .node(
                "node_1",
                "dp_1",
                "i-0abc",
                None,
                Duration::from_secs(900),
                now(),
            )
            .unwrap();
        assert_eq!(v.verify(&t, now()), Err(AuthError::Kind));
        let nv = Verifier {
            kind: TokenKind::Node,
            ..v
        };
        assert_eq!(
            nv.verify(&t, now()).unwrap().instance.as_deref(),
            Some("i-0abc")
        );
    }

    fn gateway_verifier(v: &Verifier) -> Verifier {
        Verifier {
            kind: TokenKind::Gateway,
            ..v.clone()
        }
    }

    fn gateway_token(i: &Issuer, aud: &str, ttl: u64) -> String {
        i.gateway(
            "sub_9",
            aud,
            Some("Ada"),
            Some("ada@example.com"),
            Duration::from_secs(ttl),
            now(),
        )
        .unwrap()
    }

    #[test]
    fn a_gateway_note_verifies_only_as_a_gateway_note() {
        let (i, v) = setup();
        let t = gateway_token(&i, "dp_1", 60);
        let gv = gateway_verifier(&v);
        let c = gv.verify_gateway(&t, now()).unwrap();
        assert_eq!(c.sub, "sub_9");
        assert_eq!(c.name.as_deref(), Some("Ada"));
        assert_eq!(c.email.as_deref(), Some("ada@example.com"));
        // An ordinary verifier refuses it, and a gateway verifier refuses
        // an ordinary user token.
        assert_eq!(v.verify(&t, now()), Err(AuthError::Kind));
        assert_eq!(
            gv.verify_gateway(&user(&i, "dp_1", 900), now()),
            Err(AuthError::Kind)
        );
        // Wrong workspace, expiry and lifetime cap.
        assert_eq!(
            gv.verify_gateway(&gateway_token(&i, "dp_2", 60), now()),
            Err(AuthError::Audience)
        );
        assert_eq!(
            gv.verify_gateway(&t, now() + time::Duration::seconds(91)),
            Err(AuthError::Expired)
        );
        assert_eq!(
            i.gateway("sub_9", "dp_1", None, None, Duration::from_secs(121), now()),
            Err(AuthError::Lifetime)
        );
        let mut c = gv.verify_gateway(&t, now()).unwrap();
        c.exp = c.iat + 24 * 3600;
        assert_eq!(
            gv.verify_gateway(&i.sign(&c).unwrap(), now()),
            Err(AuthError::Lifetime)
        );
    }

    #[test]
    fn a_note_made_by_the_go_gateway_verifies() {
        // Golden vector: the same string deploy/k8s/services/workspace-gateway/identity_test.go
        // asserts the Go signer produces (test-only key, fixed clock).
        const GOLDEN: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6InF1YXJrLWdhdGV3YXktaWRlbnRpdHkiLCJraWQiOiJ0ZXN0MSJ9.eyJpc3MiOiJodHRwczovL2lkLmV4YW1wbGUiLCJzdWIiOiJzdWJfOSIsImF1ZCI6IndzXzEiLCJpYXQiOjE4MDAwMDAwMDAsIm5iZiI6MTgwMDAwMDAwMCwiZXhwIjoxODAwMDAwMDYwLCJqdGkiOiIwMWEyYmIwZmMxMTM3NDUyYWVlYWE0OTcxZTBmNzM4YSIsImtpbmQiOiJnYXRld2F5IiwibmFtZSI6IkFkYSIsImVtYWlsIjoiYWRhQGV4YW1wbGUuY29tIn0.7X2Zrv4sjHH0C1hnaGELixZTkxVxx7k4aONn9Yjo3uoxrYjB0HCyxl5sih8vTPuRCoIjojIO4v7AjXMLFnuwAw";
        let jwks = Jwks {
            keys: vec![Jwk {
                kty: "OKP".into(),
                crv: "Ed25519".into(),
                alg: Some("EdDSA".into()),
                use_: Some("sig".into()),
                kid: "test1".into(),
                x: "A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg".into(),
            }],
        };
        let v = Verifier {
            issuer: String::new(),
            audience: "ws_1".into(),
            kind: TokenKind::Gateway,
            jwks,
        };
        let at = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let c = v.verify_gateway(GOLDEN, at).unwrap();
        assert_eq!(c.sub, "sub_9");
        assert_eq!(c.email.as_deref(), Some("ada@example.com"));
        let mut tampered = GOLDEN.to_owned();
        let pos = tampered.len() - 2;
        tampered.replace_range(
            pos..pos + 1,
            if tampered.as_bytes()[pos] == b'A' {
                "B"
            } else {
                "A"
            },
        );
        assert_eq!(v.verify_gateway(&tampered, at), Err(AuthError::Signature));
    }

    #[test]
    fn required_claims_are_enforced_at_both_ends() {
        let (i, v) = setup();
        let mut c = v.verify(&user(&i, "dp_1", 900), now()).unwrap();
        c.role = None;
        assert_eq!(i.sign(&c), Err(AuthError::MissingClaim("role")));
        assert_eq!(
            i.node("n", "dp_1", "", None, Duration::from_secs(60), now()),
            Err(AuthError::MissingClaim("instance"))
        );
    }
}
