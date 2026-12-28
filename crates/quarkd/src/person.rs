//! Who a request came from, as far as a gate verified it.
//!
//! A [`Person`] is the accountable human behind a change, kept apart from
//! sign-in tokens: only the issuer, the issuer's permanent id for the
//! person, and the name and email as they were at that moment. The pair
//! (`issuer`, `subject`) is the key; an email never is, because one person
//! can change it. No `PartialEq` is offered on purpose: compare people with
//! [`Person::same_person`], which uses only that pair.
//!
//! Only two proofs are filled in here: Quark Cloud and OIDC. `Gateway` and
//! `Declared` are named so later work can use them, but nothing in this
//! step builds one. A declared person is not proven: [`Person::is_proven`]
//! is false for it, so a permission check must never accept one as a
//! verified person.

use quark_auth::{Claims, TokenKind};

/// How the person was verified (or, for `Declared`, that they were not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// A Quark Cloud token, checked by [`crate::remote_core`].
    QuarkCloud,
    /// An OIDC ID token, checked by [`crate::hosted_auth`].
    Oidc,
    /// A gateway's signed identity. Not filled in yet.
    Gateway,
    /// Declared by the caller, with no verification. Not filled in yet.
    Declared,
}

impl Proof {
    pub fn as_str(&self) -> &'static str {
        match self {
            Proof::QuarkCloud => "quark_cloud",
            Proof::Oidc => "oidc",
            Proof::Gateway => "gateway",
            Proof::Declared => "declared",
        }
    }
}

/// A person behind a request, without any token.
#[derive(Debug, Clone)]
pub struct Person {
    /// Who vouched for the person: the control plane's address for Quark
    /// Cloud (without a trailing slash), or the issuer exactly as the
    /// verified OIDC token names it.
    pub issuer: String,
    /// The issuer's permanent id for the person (the token's `sub`).
    pub subject: String,
    /// Display name as it was at that moment, when the token carried one.
    pub name: Option<String>,
    /// Email as it was at that moment, when it was verified or allowed.
    pub email: Option<String>,
    pub proof: Proof,
}

impl Person {
    /// Whether this person was verified, so a permission check may trust
    /// them. Declared people are not verified.
    pub fn is_proven(&self) -> bool {
        !matches!(self.proof, Proof::Declared)
    }

    /// Whether two records are the same person: same issuer and same
    /// subject. Name and email are snapshots and may differ.
    pub fn same_person(&self, other: &Person) -> bool {
        self.issuer == other.issuer && self.subject == other.subject
    }

    /// The person a Quark Cloud token stands for, or `None` when it does
    /// not stand for a person at all (a node or a core token) or has no
    /// subject. The issuer is the control plane's address, without a
    /// trailing slash.
    pub fn from_claims(claims: &Claims) -> Option<Person> {
        if !matches!(claims.kind, TokenKind::User | TokenKind::Session) {
            return None;
        }
        if claims.sub.is_empty() {
            return None;
        }
        Some(Person {
            issuer: claims.iss.trim_end_matches('/').to_owned(),
            subject: claims.sub.clone(),
            name: claims.name.clone(),
            email: None,
            proof: Proof::QuarkCloud,
        })
    }

    /// The person a verified OIDC token stands for, or `None` when the
    /// token has no (non-empty) `sub`. The issuer is taken exactly as the
    /// verified token names it: a trailing slash is part of some
    /// issuers' names and must not be trimmed.
    pub fn from_oidc(
        issuer: String,
        subject: String,
        name: Option<String>,
        email: Option<String>,
    ) -> Option<Person> {
        if subject.is_empty() {
            return None;
        }
        Some(Person {
            issuer,
            subject,
            name,
            email,
            proof: Proof::Oidc,
        })
    }
}

/// The `(issuer, subject)` pair identifying a person, as stored for an
/// owner. A stored issuer may be empty (a row written before issuers were
/// kept, or by an older quarkd): it means this Quark's own Quark Cloud
/// and nothing else; see [`keys_match`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonKey {
    pub issuer: String,
    pub subject: String,
}

impl PersonKey {
    pub fn from_person(p: &Person) -> Self {
        Self {
            issuer: p.issuer.clone(),
            subject: p.subject.clone(),
        }
    }

    pub fn from_claims(claims: &Claims) -> Option<Self> {
        Person::from_claims(claims).map(|p| Self::from_person(&p))
    }
}

/// This Quark's own Quark Cloud address (no trailing slash), set at start
/// from the configured control plane. An empty stored issuer stands for
/// this address and for nothing else.
static OWN_ISSUER: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

pub fn set_own_issuer(issuer: &str) {
    if let Ok(mut g) = OWN_ISSUER.write() {
        *g = Some(issuer.trim_end_matches('/').to_owned());
    }
}

pub fn own_issuer() -> Option<String> {
    OWN_ISSUER.read().ok().and_then(|g| g.clone())
}

/// The one comparison for people: stored record vs candidate, by issuer
/// and subject, with the empty-issuer rule in this one place.
///
/// - A `declared` proof on either side never matches: a declared person
///   passes no check that needs a sign-in.
/// - An empty stored issuer means this Quark's own Quark Cloud: the
///   candidate must be a proven Quark Cloud person from that issuer. An
///   empty stored proof (a row an older quarkd wrote after a rollback)
///   is likewise legacy Quark Cloud, so it matches the same way. When
///   this Quark's own issuer is not yet known, an empty stored issuer
///   still matches only a proven Quark Cloud candidate.
/// - Otherwise issuer and subject must be equal, and the candidate must
///   be proven.
pub fn keys_match(
    stored: &PersonKey,
    stored_proof: &str,
    candidate: &PersonKey,
    candidate_proof: &str,
) -> bool {
    if stored_proof == "declared" || candidate_proof == "declared" {
        return false;
    }
    if candidate_proof == "declared" || candidate_proof.is_empty() {
        return false;
    }
    if stored_proof.is_empty() || stored.issuer.is_empty() {
        if candidate_proof != "quark_cloud" || stored.subject != candidate.subject {
            return false;
        }
        return match own_issuer() {
            Some(own) => {
                candidate.issuer == own
                    || (!stored_proof.is_empty() && stored.issuer == candidate.issuer)
            }
            None => true,
        };
    }
    stored.issuer == candidate.issuer && stored.subject == candidate.subject
}

/// Whether the candidate person is the stored one (see [`keys_match`]).
pub fn person_matches(stored: &PersonKey, stored_proof: &str, candidate: &Person) -> bool {
    keys_match(
        stored,
        stored_proof,
        &PersonKey::from_person(candidate),
        candidate.proof.as_str(),
    )
}

/// How a call came in, as far as Quark verifies it today. This is not the
/// person: a paired device is a device. Never present it as the person
/// behind a change. Quark verifies nothing about a coordinator's or a
/// worker's call on these routes (a coordinator's `x-quark-launch`
/// header is only a first-turn marker for one harness, and carries no
/// identity), so those calls record as `Unknown` unless they arrive
/// through a paired device or a signed token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    /// A paired device's id, from [`crate::pairing::Access`].
    Device(String),
    /// Nothing Quark verifies about how the call came in.
    Unknown,
}

impl Provenance {
    pub fn kind(&self) -> &'static str {
        match self {
            Provenance::Device(_) => "device",
            Provenance::Unknown => "unknown",
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Provenance::Device(id) => Some(id),
            Provenance::Unknown => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(kind: &str, sub: &str, iss: &str) -> Claims {
        serde_json::from_value(serde_json::json!({
            "iss": iss, "sub": sub, "aud": "dp", "iat": 0, "nbf": 0, "exp": 1,
            "jti": "j", "kind": kind, "org": "org_1", "role": "admin", "name": "Ada",
        }))
        .unwrap()
    }

    #[test]
    fn same_subject_different_issuers_are_different_people() {
        let a = Person::from_claims(&claims("user", "usr_1", "https://cp.example/")).unwrap();
        let b = Person::from_oidc("https://id.example".into(), "usr_1".into(), None, None).unwrap();
        assert_eq!(
            a.issuer, "https://cp.example",
            "cloud issuer loses its slash"
        );
        assert!(!a.same_person(&b));
        let a2 = Person::from_claims(&claims("user", "usr_1", "https://cp.example")).unwrap();
        assert!(a.same_person(&a2));
    }

    #[test]
    fn non_person_tokens_and_empty_subject_give_no_person() {
        assert!(Person::from_claims(&claims("node", "node_1", "https://cp.example")).is_none());
        assert!(Person::from_claims(&claims("core", "dp_1", "https://cp.example")).is_none());
        assert!(Person::from_claims(&claims("user", "", "https://cp.example")).is_none());
        assert!(
            Person::from_oidc("https://id.example".into(), String::new(), None, None).is_none()
        );
    }

    #[test]
    fn keys_match_uses_issuer_and_subject_and_empty_issuer_means_own_cloud() {
        set_own_issuer("https://cp.example/");
        let key = |issuer: &str, subject: &str| PersonKey {
            issuer: issuer.into(),
            subject: subject.into(),
        };
        // Same subject, different issuers: different people.
        assert!(!keys_match(
            &key("https://cp.example", "u1"),
            "quark_cloud",
            &key("https://id.example", "u1"),
            "oidc"
        ));
        // OIDC subject equal to a Quark Cloud id does not match.
        assert!(!keys_match(
            &key("https://cp.example", "u1"),
            "quark_cloud",
            &key("https://id.example", "u1"),
            "oidc"
        ));
        assert!(keys_match(
            &key("https://cp.example", "u1"),
            "quark_cloud",
            &key("https://cp.example", "u1"),
            "quark_cloud"
        ));
        // Empty stored issuer matches only this Quark's own Quark Cloud.
        assert!(keys_match(
            &key("", "u1"),
            "quark_cloud",
            &key("https://cp.example", "u1"),
            "quark_cloud"
        ));
        assert!(!keys_match(
            &key("", "u1"),
            "quark_cloud",
            &key("https://other.example", "u1"),
            "quark_cloud"
        ));
        assert!(!keys_match(
            &key("", "u1"),
            "quark_cloud",
            &key("https://cp.example", "u1"),
            "oidc"
        ));
        // Empty stored proof (older quarkd row) is legacy Quark Cloud.
        assert!(keys_match(
            &key("", "u1"),
            "",
            &key("https://cp.example", "u1"),
            "quark_cloud"
        ));
        assert!(!keys_match(
            &key("", "u1"),
            "",
            &key("https://cp.example", "u1"),
            "oidc"
        ));
        // Declared never matches, either side.
        assert!(!keys_match(
            &key("https://id.example", "u1"),
            "declared",
            &key("https://id.example", "u1"),
            "oidc"
        ));
        assert!(!keys_match(
            &key("https://id.example", "u1"),
            "oidc",
            &key("https://id.example", "u1"),
            "declared"
        ));
    }

    #[test]
    fn oidc_issuer_keeps_its_trailing_slash_and_declared_is_not_proven() {
        let p =
            Person::from_oidc("https://id.example/".into(), "sub_1".into(), None, None).unwrap();
        assert_eq!(p.issuer, "https://id.example/");
        assert!(p.is_proven());
        let declared = Person {
            issuer: "urn:quark:instance:inst_1".into(),
            subject: "rand_1".into(),
            name: None,
            email: None,
            proof: Proof::Declared,
        };
        assert!(!declared.is_proven());
    }
}
