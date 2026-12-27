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

/// How a call came in, as far as Quark verifies it today. This is not the
/// person: a paired device is a device, and a coordinator or worker is a
/// session. Never present one of these as the person behind a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    /// A paired device's id, from [`crate::pairing::Access`].
    Device(String),
    /// A coordinator session, with its task id when Quark knows it.
    Coordinator(String),
    /// A worker session, with its task id when Quark knows it.
    Worker(String),
    /// Nothing Quark verifies about how the call came in.
    Unknown,
}

impl Provenance {
    pub fn kind(&self) -> &'static str {
        match self {
            Provenance::Device(_) => "device",
            Provenance::Coordinator(_) => "coordinator",
            Provenance::Worker(_) => "worker",
            Provenance::Unknown => "unknown",
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Provenance::Device(id) | Provenance::Coordinator(id) | Provenance::Worker(id) => {
                Some(id)
            }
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
