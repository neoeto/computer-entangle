use argon2::{Algorithm, Argon2, Params, Version};
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;

use crate::{DeviceIdentity, IdentityError};

type HmacSha256 = Hmac<Sha256>;

/// TLS 1.3 keying material exporter label binding application auth to the QUIC session.
pub const TLS_EXPORTER_LABEL: &[u8] = b"EXPORTER-entangle-auth-v1";

/// Generate a random 6-digit numeric PIN for one-time LAN pairing.
pub fn generate_six_digit_pin() -> String {
    let mut rng = rand::thread_rng();
    let code: u32 = rng.gen_range(0..1_000_000);
    format!("{code:06}")
}

/// Generate a cryptographically random 32-byte challenge salt.
pub fn generate_salt() -> [u8; 32] {
    let mut salt = [0u8; 32];
    rand::thread_rng().fill(&mut salt);
    salt
}

/// Sign `(tls_exporter_secret || salt)` with the local device's Ed25519 identity key.
pub fn sign_session_challenge(
    identity: &DeviceIdentity,
    tls_exporter: &[u8; 32],
    salt: &[u8; 32],
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(64);
    payload.extend_from_slice(tls_exporter);
    payload.extend_from_slice(salt);
    identity.sign(&payload).to_vec()
}

/// Verify the peer's Ed25519 signature over `(tls_exporter_secret || salt)`.
pub fn verify_session_challenge(
    peer_pubkey: &[u8; 32],
    tls_exporter: &[u8; 32],
    salt: &[u8; 32],
    signature: &[u8],
) -> Result<(), IdentityError> {
    let mut payload = Vec::with_capacity(64);
    payload.extend_from_slice(tls_exporter);
    payload.extend_from_slice(salt);
    DeviceIdentity::verify(peer_pubkey, &payload, signature)
}

/// Derive a channel-bound PIN/password proof: `HMAC-SHA256(Argon2id(secret, salt), tls_exporter)`.
/// Binding to `tls_exporter` prevents relay/MITM forwarding of credentials across TLS sessions.
pub fn compute_pin_proof(
    pin_or_password: &str,
    salt: &[u8; 32],
    tls_exporter: &[u8; 32],
) -> Result<[u8; 32], IdentityError> {
    let params = Params::new(16 * 1024, 2, 1, Some(32))
        .map_err(|e| IdentityError::Auth(format!("argon2 params error: {e}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut derived = [0u8; 32];
    argon2
        .hash_password_into(pin_or_password.as_bytes(), salt, &mut derived)
        .map_err(|e| IdentityError::Auth(format!("argon2 derive error: {e}")))?;

    let mut mac = HmacSha256::new_from_slice(&derived)
        .map_err(|e| IdentityError::Auth(format!("hmac init error: {e}")))?;
    mac.update(tls_exporter);
    let out: [u8; 32] = mac.finalize().into_bytes().into();
    Ok(out)
}

/// Constant-time verification of a PIN proof against an expected secret.
pub fn verify_pin_proof(
    expected_secret: &str,
    salt: &[u8; 32],
    tls_exporter: &[u8; 32],
    provided_proof: &[u8; 32],
) -> Result<bool, IdentityError> {
    let expected = compute_pin_proof(expected_secret, salt, tls_exporter)?;
    // Constant-time comparison
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(provided_proof.iter()) {
        diff |= a ^ b;
    }
    Ok(diff == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_proof_accepts_valid_and_rejects_wrong_or_replayed() {
        let salt = generate_salt();
        let exporter_a = [0x11u8; 32];
        let exporter_b = [0x22u8; 32];

        let proof = compute_pin_proof("482910", &salt, &exporter_a).unwrap();
        assert!(verify_pin_proof("482910", &salt, &exporter_a, &proof).unwrap());
        assert!(!verify_pin_proof("000000", &salt, &exporter_a, &proof).unwrap());
        // Replay on a different TLS session must fail
        assert!(!verify_pin_proof("482910", &salt, &exporter_b, &proof).unwrap());
    }

    #[test]
    fn six_digit_pin_format() {
        for _ in 0..20 {
            let pin = generate_six_digit_pin();
            assert_eq!(pin.len(), 6);
            assert!(pin.chars().all(|c| c.is_ascii_digit()));
        }
    }
}
