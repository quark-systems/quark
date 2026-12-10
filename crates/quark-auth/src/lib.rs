//! The remote token contract (`docs/engine/remote-auth.md`).
//!
//! Three kinds of short-lived token, all compact JWS signed with Ed25519
//! (`alg: EdDSA`):
//!
//! | Kind | Issued by | Audience | Says |
//! |---|---|---|---|
//! | [`TokenKind::User`] | the control plane | one data plane | a person, their org and their [`Role`] there |
//! | [`TokenKind::Node`] | a data-plane core | that data plane | a node, the machine it is bound to, its pool |
//! | [`TokenKind::Core`] | the core itself | the control plane | a data-plane core, for heartbeats |
//! | [`TokenKind::Session`] | the control plane | the control plane | a person, for the control plane's own API |
//!
//! A verifier checks the signature against the issuer's [`Jwks`], then the
//! issuer, the audience, the kind and the time window, and fails closed on
//! anything it does not know (another `alg`, an unknown `kid`, a missing
//! claim). [`policy`] maps a user's role to the actions a data plane allows.

pub mod keys;
pub mod policy;
pub mod token;

pub use keys::{Jwk, Jwks, KeyPair};
pub use policy::{Action, Role};
pub use token::{Claims, Issuer, Person, TokenKind, Verifier};

/// Why a token was refused or could not be made. Messages name the check
/// that failed, never the token.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("malformed token: {0}")]
    Malformed(&'static str),
    #[error("unsupported algorithm")]
    Algorithm,
    #[error("unknown signing key")]
    UnknownKey,
    #[error("bad signature")]
    Signature,
    #[error("wrong issuer")]
    Issuer,
    #[error("wrong audience")]
    Audience,
    #[error("wrong token kind")]
    Kind,
    #[error("token expired")]
    Expired,
    #[error("token not yet valid")]
    NotYetValid,
    #[error("missing claim: {0}")]
    MissingClaim(&'static str),
    #[error("lifetime too long")]
    Lifetime,
    #[error("bad key: {0}")]
    Key(&'static str),
}
