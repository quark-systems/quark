//! Who a request came from, as far as a gate verified it.
//!
//! A [`Person`] is the accountable human behind a change, kept apart from
//! sign-in tokens: only the issuer, the issuer's permanent id for the
//! person, and the name and email as they were at that moment. The pair
//! (`issuer`, `subject`) is the key; an email never is, because one person
//! can change it. No `PartialEq` is offered on purpose: compare people with
//! [`Person::same_person`], which uses only that pair.
//!
//! Proofs are filled in by Quark Cloud, OIDC and the gateway's signed
//! identity note. `Declared` is named so later work can use it, but
//! nothing builds one. A declared person is not proven:
//! [`Person::is_proven`] is false for it, so a permission check must
//! never accept one as a verified person.

use quark_auth::{Claims, TokenKind};

/// How the person was verified (or, for `Declared`, that they were not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// A Quark Cloud token, checked by [`crate::remote_core`].
    QuarkCloud,
    /// An OIDC ID token, checked by [`crate::hosted_auth`].
    Oidc,
    /// A gateway's signed identity note, checked by [`crate::hosted_auth`].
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

    /// The person a verified gateway identity note stands for, or `None`
    /// when it has no (non-empty) `sub`. The issuer is taken exactly as
    /// the verified note names it, as for OIDC.
    pub fn from_gateway(claims: &Claims) -> Option<Person> {
        if claims.sub.is_empty() {
            return None;
        }
        Some(Person {
            issuer: claims.iss.clone(),
            subject: claims.sub.clone(),
            name: claims.name.clone(),
            email: claims.email.clone(),
            proof: Proof::Gateway,
        })
    }

    /// The one declared person for a Quark without sign-in: issuer
    /// `urn:quark:instance:<instance_id>` (stored whole, never rebuilt
    /// from the instance id file) and a random subject made once. A
    /// declared person is not proven, so no permission check accepts
    /// one. Name and email stay empty.
    pub fn declared(issuer: String, subject: String) -> Person {
        Person {
            issuer,
            subject,
            name: None,
            email: None,
            proof: Proof::Declared,
        }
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

/// A person as stored for an owner: the issuer's subject, the issuer
/// that vouched for them, and how they were verified (a proof string).
/// An empty issuer means this Quark's own Quark Cloud; an empty proof
/// marks a row an older quarkd wrote after a rollback, which is legacy
/// Quark Cloud (older versions write only Quark Cloud owners) and is
/// repaired at start by `Store::fill_empty_issuers`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredPerson {
    pub issuer: String,
    pub subject: String,
    pub proof: String,
}

impl StoredPerson {
    pub fn from_person(p: &Person) -> Self {
        Self {
            issuer: p.issuer.clone(),
            subject: p.subject.clone(),
            proof: p.proof.as_str().into(),
        }
    }
}

impl Proof {
    /// Parse a stored proof. Empty is legacy Quark Cloud (see
    /// [`StoredPerson`]); anything unknown parses to `None` and never
    /// matches.
    pub fn parse(raw: &str) -> Option<Proof> {
        match raw {
            "" | "quark_cloud" => Some(Proof::QuarkCloud),
            "oidc" => Some(Proof::Oidc),
            "gateway" => Some(Proof::Gateway),
            "declared" => Some(Proof::Declared),
            _ => None,
        }
    }
}

/// Resolve an issuer for comparison: an empty one is this Quark's own
/// Quark Cloud (`own_issuer`, when known; otherwise the empty string,
/// which only matches another empty one).
fn resolve_issuer(issuer: &str, own_issuer: Option<&str>) -> String {
    if issuer.is_empty() {
        own_issuer.unwrap_or("").to_owned()
    } else {
        issuer.to_owned()
    }
}

/// The one comparison for people, taking two records: same person when
/// the resolved issuers and subjects are equal and both proofs parse to
/// a proven proof. A declared proof on either side never matches, and
/// an unknown proof on either side never matches. `own_issuer` is this
/// Quark's own Quark Cloud address, passed in so tests cannot affect
/// each other through shared state.
pub fn records_match(a: &StoredPerson, b: &StoredPerson, own_issuer: Option<&str>) -> bool {
    let (Some(pa), Some(pb)) = (Proof::parse(&a.proof), Proof::parse(&b.proof)) else {
        return false;
    };
    if !pa.is_proven() || !pb.is_proven() {
        return false;
    }
    // An empty issuer stands for this Quark's own Quark Cloud only
    // when the proof is Quark Cloud (or empty, which parses to it),
    // never for oidc, gateway or declared.
    if a.issuer.is_empty() && !matches!(pa, Proof::QuarkCloud) {
        return false;
    }
    if b.issuer.is_empty() && !matches!(pb, Proof::QuarkCloud) {
        return false;
    }
    a.subject == b.subject
        && resolve_issuer(&a.issuer, own_issuer) == resolve_issuer(&b.issuer, own_issuer)
}

impl Proof {
    fn is_proven(&self) -> bool {
        !matches!(self, Proof::Declared)
    }
}

/// The audit's own question: is this the same record of a person?
/// True when [`records_match`] says so, or when issuer and subject
/// are literally equal, the issuer is not empty, and the proofs are
/// the same or both not proven (declared, or a proof this version
/// does not know). A change from declared to proven, or back, with
/// the same issuer and subject is a different standing, so it is not
/// the same record. This is only for deciding whether an
/// `owner.change` entry is owed; it must never be used for a
/// permission, where [`records_match`] is the comparison.
pub fn same_record(a: &StoredPerson, b: &StoredPerson, own_issuer: Option<&str>) -> bool {
    if records_match(a, b, own_issuer) {
        return true;
    }
    if a.issuer.is_empty() || a.issuer != b.issuer || a.subject != b.subject {
        return false;
    }
    a.proof == b.proof || (!is_proven_proof(&a.proof) && !is_proven_proof(&b.proof))
}

fn is_proven_proof(raw: &str) -> bool {
    Proof::parse(raw).is_some_and(|p| p.is_proven())
}

/// Whether the verified candidate is the stored person (see
/// [`records_match`]). A candidate that is not a proven person, or a
/// stored record with an unknown or declared proof, never matches.
pub fn person_match(stored: &StoredPerson, candidate: &Person, own_issuer: Option<&str>) -> bool {
    records_match(stored, &StoredPerson::from_person(candidate), own_issuer)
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
    fn records_match_uses_issuer_and_subject_and_empty_issuer_means_own_cloud() {
        let rec = |issuer: &str, subject: &str, proof: &str| StoredPerson {
            issuer: issuer.into(),
            subject: subject.into(),
            proof: proof.into(),
        };
        let own = Some("https://cp.example");
        // Same subject, different issuers: different people.
        assert!(!records_match(
            &rec("https://cp.example", "u1", "quark_cloud"),
            &rec("https://id.example", "u1", "oidc"),
            own
        ));
        assert!(records_match(
            &rec("https://cp.example", "u1", "quark_cloud"),
            &rec("https://cp.example", "u1", "quark_cloud"),
            own
        ));
        // Empty issuer means this Quark's own Quark Cloud, on either side.
        assert!(records_match(
            &rec("", "u1", "quark_cloud"),
            &rec("https://cp.example", "u1", "quark_cloud"),
            own
        ));
        assert!(records_match(
            &rec("https://cp.example", "u1", "quark_cloud"),
            &rec("", "u1", "quark_cloud"),
            own
        ));
        assert!(!records_match(
            &rec("", "u1", "quark_cloud"),
            &rec("https://other.example", "u1", "quark_cloud"),
            own
        ));
        assert!(!records_match(
            &rec("", "u1", "quark_cloud"),
            &rec("https://id.example", "u1", "oidc"),
            own
        ));
        // Empty proof is legacy Quark Cloud (a rollback row).
        assert!(records_match(
            &rec("", "u1", ""),
            &rec("https://cp.example", "u1", "quark_cloud"),
            own
        ));
        // Declared never matches, either side; unknown proofs never match.
        assert!(!records_match(
            &rec("https://id.example", "u1", "declared"),
            &rec("https://id.example", "u1", "oidc"),
            own
        ));
        assert!(!records_match(
            &rec("https://id.example", "u1", "oidc"),
            &rec("https://id.example", "u1", "declared"),
            own
        ));
        assert!(!records_match(
            &rec("https://id.example", "u1", "bogus"),
            &rec("https://id.example", "u1", "oidc"),
            own
        ));
        // With the own issuer unknown, an empty issuer only matches an
        // empty one, never a named issuer.
        assert!(!records_match(
            &rec("", "u1", "quark_cloud"),
            &rec("https://cp.example", "u1", "quark_cloud"),
            None
        ));
        assert!(records_match(
            &rec("", "u1", "quark_cloud"),
            &rec("", "u1", "quark_cloud"),
            None
        ));
    }

    #[test]
    fn an_empty_issuer_is_own_cloud_only_for_quark_cloud_proofs() {
        let rec = |proof: &str| StoredPerson {
            issuer: String::new(),
            subject: "u1".into(),
            proof: proof.into(),
        };
        let cloud = StoredPerson {
            issuer: "https://cp.example".into(),
            subject: "u1".into(),
            proof: "quark_cloud".into(),
        };
        let own = Some("https://cp.example");
        assert!(records_match(&rec(""), &cloud, own));
        assert!(records_match(&rec("quark_cloud"), &cloud, own));
        for proof in ["oidc", "gateway", "declared"] {
            assert!(
                !records_match(&rec(proof), &cloud, own),
                "empty issuer with {proof} proof is not own Quark Cloud"
            );
            assert!(
                !records_match(&cloud, &rec(proof), own),
                "empty issuer with {proof} proof is not own Quark Cloud, either side"
            );
        }
    }

    #[test]
    fn same_record_covers_declared_and_unknown_proofs_without_matching_people() {
        let rec = |issuer: &str, subject: &str, proof: &str| StoredPerson {
            issuer: issuer.into(),
            subject: subject.into(),
            proof: proof.into(),
        };
        let own = Some("https://cp.example");
        // Declared to itself, and an unknown proof to itself.
        assert!(same_record(
            &rec("urn:x", "s1", "declared"),
            &rec("urn:x", "s1", "declared"),
            own
        ));
        assert!(same_record(
            &rec("urn:x", "s1", "future-proof"),
            &rec("urn:x", "s1", "future-proof"),
            own
        ));
        // Both not proven, different proofs: still the same record.
        assert!(same_record(
            &rec("urn:x", "s1", "declared"),
            &rec("urn:x", "s1", "future-proof"),
            own
        ));
        // Declared to proven, or back, is a change of standing.
        assert!(!same_record(
            &rec("https://id.example", "s1", "declared"),
            &rec("https://id.example", "s1", "oidc"),
            own
        ));
        assert!(!same_record(
            &rec("https://id.example", "s1", "oidc"),
            &rec("https://id.example", "s1", "declared"),
            own
        ));
        // Same subject, different issuers: different people.
        assert!(!same_record(
            &rec("https://cp.example", "s1", "quark_cloud"),
            &rec("https://id.example", "s1", "oidc"),
            own
        ));
        // An empty issuer never counts as literally equal.
        assert!(!same_record(
            &rec("", "s1", "declared"),
            &rec("", "s1", "declared"),
            own
        ));
        // The permission comparison still refuses declared.
        assert!(!records_match(
            &rec("urn:x", "s1", "declared"),
            &rec("urn:x", "s1", "declared"),
            own
        ));
    }

    #[test]
    fn person_match_needs_a_proven_candidate() {
        let stored = StoredPerson {
            issuer: "https://cp.example".into(),
            subject: "u1".into(),
            proof: "quark_cloud".into(),
        };
        let cloud = Person::from_claims(&claims("user", "u1", "https://cp.example")).unwrap();
        assert!(person_match(&stored, &cloud, Some("https://cp.example")));
        let oidc = Person::from_oidc("https://id.example".into(), "u1".into(), None, None).unwrap();
        assert!(!person_match(&stored, &oidc, Some("https://cp.example")));
        let declared = Person {
            issuer: "https://cp.example".into(),
            subject: "u1".into(),
            name: None,
            email: None,
            proof: Proof::Declared,
        };
        assert!(!person_match(
            &stored,
            &declared,
            Some("https://cp.example")
        ));
    }

    #[test]
    fn gateway_notes_name_a_proven_person_and_claims_refuse_them() {
        let mut c = claims("gateway", "sub_9", "https://id.example/");
        c.name = Some("Ada".into());
        c.email = Some("ada@example.com".into());
        let p = Person::from_gateway(&c).unwrap();
        assert_eq!(p.issuer, "https://id.example/");
        assert_eq!(p.proof, Proof::Gateway);
        assert!(p.is_proven());
        assert_eq!(p.email.as_deref(), Some("ada@example.com"));
        // from_claims never accepts a gateway note as a cloud person.
        assert!(Person::from_claims(&c).is_none());
        c.sub.clear();
        assert!(Person::from_gateway(&c).is_none());
    }

    #[test]
    fn a_gateway_proven_person_matches_by_the_original_sign_in_issuer_and_subject() {
        // The note carries the sign-in service's issuer and the person's
        // permanent id exactly as the ID token named them — never the
        // gateway's — so the stored record and the candidate agree.
        let mut c = claims("gateway", "sub_9", "https://id.example/");
        c.name = Some("Ada".into());
        let candidate = Person::from_gateway(&c).unwrap();
        let stored = StoredPerson::from_person(&candidate);
        assert_eq!(stored.issuer, "https://id.example/");
        assert_eq!(stored.subject, "sub_9");
        assert_eq!(stored.proof, "gateway");
        assert!(records_match(&stored, &stored, Some("https://cp.example")));
        assert!(person_match(
            &stored,
            &candidate,
            Some("https://cp.example")
        ));
        assert!(same_record(&stored, &stored, Some("https://cp.example")));
        // Same subject from another issuer is a different person, and a
        // gateway record never matches an empty (own-Cloud) issuer.
        let other = StoredPerson {
            issuer: "https://other.example".into(),
            subject: "sub_9".into(),
            proof: "gateway".into(),
        };
        assert!(!records_match(&stored, &other, Some("https://cp.example")));
        let empty = StoredPerson {
            issuer: String::new(),
            subject: "sub_9".into(),
            proof: "gateway".into(),
        };
        assert!(!records_match(&empty, &stored, Some("https://cp.example")));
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
