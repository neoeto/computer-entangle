//! Device identity (Ed25519), self-signed mTLS certificates, TLS-bound auth, and trust store.

pub mod audit;
pub mod auth;
pub mod cert;
pub mod store;

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

pub use audit::*;
pub use auth::*;
pub use cert::*;
pub use store::*;

/// Human-readable device identifier derived deterministically from an Ed25519 public key.
/// Format: `ENT-XXX-XXX-XXX` (9 decimal digits from BLAKE3 digest).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl DeviceId {
    pub fn from_public_key(public_key: &[u8; 32]) -> Self {
        let hash = blake3::hash(public_key);
        let bytes = hash.as_bytes();
        let num = u64::from_be_bytes(bytes[0..8].try_into().unwrap()) % 1_000_000_000;
        let g1 = num / 1_000_000;
        let g2 = (num / 1_000) % 1_000;
        let g3 = num % 1_000;
        Self(format!("ENT-{g1:03}-{g2:03}-{g3:03}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Long-term cryptographic identity of a local Entangle node.
#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    device_id: DeviceId,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// Generate a fresh random Ed25519 device identity.
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        let pk = signing_key.verifying_key().to_bytes();
        let device_id = DeviceId::from_public_key(&pk);
        Self {
            signing_key,
            device_id,
        }
    }

    /// Reconstruct from 32 raw secret key bytes.
    pub fn from_secret_bytes(secret: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&secret);
        let pk = signing_key.verifying_key().to_bytes();
        let device_id = DeviceId::from_public_key(&pk);
        Self {
            signing_key,
            device_id,
        }
    }

    pub fn secret_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }

    pub fn device_id(&self) -> &DeviceId {
        &self.device_id
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    pub fn verify(
        public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), IdentityError> {
        let vk = VerifyingKey::from_bytes(public_key).map_err(|_| IdentityError::InvalidKey)?;
        let sig_bytes: [u8; 64] = signature
            .try_into()
            .map_err(|_| IdentityError::InvalidSignature)?;
        let sig = Signature::from_bytes(&sig_bytes);
        vk.verify(message, &sig)
            .map_err(|_| IdentityError::InvalidSignature)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("invalid Ed25519 key")]
    InvalidKey,
    #[error("invalid signature")]
    InvalidSignature,
    #[error("certificate error: {0}")]
    Cert(String),
    #[error("TLS configuration error: {0}")]
    Tls(String),
    #[error("authentication error: {0}")]
    Auth(String),
    #[error("store I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("store JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_is_deterministic_and_formatted() {
        let id = DeviceIdentity::generate();
        let pk = id.public_key_bytes();
        let derived = DeviceId::from_public_key(&pk);
        assert_eq!(id.device_id(), &derived);
        assert!(derived.as_str().starts_with("ENT-"));
        assert_eq!(derived.as_str().len(), 15);
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let id = DeviceIdentity::generate();
        let msg = b"entangle-challenge";
        let sig = id.sign(msg);
        assert!(DeviceIdentity::verify(&id.public_key_bytes(), msg, &sig).is_ok());
        assert!(DeviceIdentity::verify(&id.public_key_bytes(), b"tampered", &sig).is_err());
    }
}
