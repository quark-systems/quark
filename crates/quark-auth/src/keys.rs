//! Signing keys and their public form (JWK, RFC 8037 `OKP`/`Ed25519`).
//!
//! A private key is kept as one string, `<kid>.<seed>` with the 32-byte seed
//! in base64url, so it fits one Secrets Manager entry or Keychain item.
//! Rotation publishes the new key in the JWKS before signing with it and
//! keeps the old one listed until its last token has expired.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::AuthError;

/// A signing key and the id verifiers find its public half by.
#[derive(Clone)]
pub struct KeyPair {
    kid: String,
    signing: SigningKey,
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair").field("kid", &self.kid).finish()
    }
}

impl KeyPair {
    /// A new key from the OS's random source, with a fresh id.
    pub fn generate() -> Result<Self, AuthError> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|_| AuthError::Key("no randomness"))?;
        Ok(Self {
            kid: uuid::Uuid::now_v7().simple().to_string(),
            signing: SigningKey::from_bytes(&seed),
        })
    }

    /// Parse `<kid>.<seed>`.
    pub fn from_secret(secret: &str) -> Result<Self, AuthError> {
        let (kid, seed) = secret
            .trim()
            .split_once('.')
            .ok_or(AuthError::Key("expected <kid>.<seed>"))?;
        if kid.is_empty() || !kid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(AuthError::Key("bad kid"));
        }
        let seed: [u8; 32] = B64
            .decode(seed)
            .map_err(|_| AuthError::Key("seed is not base64url"))?
            .try_into()
            .map_err(|_| AuthError::Key("seed is not 32 bytes"))?;
        Ok(Self {
            kid: kid.to_string(),
            signing: SigningKey::from_bytes(&seed),
        })
    }

    /// `<kid>.<seed>`: the private key, for a secret store only.
    pub fn to_secret(&self) -> String {
        format!("{}.{}", self.kid, B64.encode(self.signing.to_bytes()))
    }

    pub fn kid(&self) -> &str {
        &self.kid
    }

    pub(crate) fn signing(&self) -> &SigningKey {
        &self.signing
    }

    pub fn public(&self) -> Jwk {
        Jwk {
            kty: "OKP".into(),
            crv: "Ed25519".into(),
            alg: Some("EdDSA".into()),
            use_: Some("sig".into()),
            kid: self.kid.clone(),
            x: B64.encode(self.signing.verifying_key().to_bytes()),
        }
    }
}

/// One public key as JSON Web Key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwk {
    pub kty: String,
    pub crv: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
    pub kid: String,
    pub x: String,
}

impl Jwk {
    /// The verifying key, or `None` for any key that is not an Ed25519
    /// signing key: such keys are skipped, never trusted.
    pub(crate) fn verifying(&self) -> Option<VerifyingKey> {
        if self.kty != "OKP" || self.crv != "Ed25519" {
            return None;
        }
        if self.alg.as_deref().is_some_and(|a| a != "EdDSA") {
            return None;
        }
        if self.use_.as_deref().is_some_and(|u| u != "sig") {
            return None;
        }
        let bytes: [u8; 32] = B64.decode(&self.x).ok()?.try_into().ok()?;
        VerifyingKey::from_bytes(&bytes).ok()
    }
}

/// A key set as served at `/.well-known/jwks.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

impl Jwks {
    pub fn of(pairs: &[&KeyPair]) -> Self {
        Self {
            keys: pairs.iter().map(|k| k.public()).collect(),
        }
    }

    /// Whether `kid` names a usable Ed25519 signing key in this set.
    pub fn has_key(&self, kid: &str) -> bool {
        self.find(kid).is_some()
    }

    pub(crate) fn find(&self, kid: &str) -> Option<VerifyingKey> {
        self.keys
            .iter()
            .find(|k| k.kid == kid)
            .and_then(Jwk::verifying)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_round_trips_to_the_same_public_key() {
        let k = KeyPair::generate().unwrap();
        let back = KeyPair::from_secret(&k.to_secret()).unwrap();
        assert_eq!(k.public(), back.public());
        assert!(!format!("{k:?}").contains(&k.to_secret()[k.kid().len() + 1..]));
    }

    #[test]
    fn bad_secrets_are_refused() {
        for s in [
            "",
            "nodot",
            ".AAAA",
            "kid.not base64",
            "kid.AAAA",
            "k d.AAAA",
        ] {
            assert!(KeyPair::from_secret(s).is_err(), "{s}");
        }
    }

    #[test]
    fn keys_of_another_type_are_never_used() {
        let k = KeyPair::generate().unwrap();
        let mut jwk = k.public();
        assert!(jwk.verifying().is_some());
        jwk.alg = Some("RS256".into());
        assert!(jwk.verifying().is_none());
        let mut jwk = k.public();
        jwk.kty = "RSA".into();
        assert!(jwk.verifying().is_none());
        let mut jwk = k.public();
        jwk.use_ = Some("enc".into());
        assert!(jwk.verifying().is_none());
    }
}
