use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use ed25519_dalek::pkcs8::EncodePrivateKey;
use rcgen::{
    CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ED25519,
    SanType,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName as RustlsDn, SignatureScheme};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use x509_parser::prelude::FromDer;

use crate::{DeviceId, DeviceIdentity, IdentityError};

/// ALPN identifier negotiated over QUIC TLS 1.3.
pub const ENTANGLE_ALPN: &[u8] = b"entangle/1";

/// Pair of DER-encoded self-signed X.509 certificate and PKCS#8 Ed25519 private key.
pub struct NodeTlsIdentity {
    pub cert_der: CertificateDer<'static>,
    pub key_der: PrivateKeyDer<'static>,
}

/// Generate a self-signed X.509 certificate bound to the device's persistent Ed25519 keypair.
pub fn generate_self_signed_cert(identity: &DeviceIdentity) -> Result<NodeTlsIdentity, IdentityError> {
    let pkcs8 = identity
        .signing_key()
        .to_pkcs8_der()
        .map_err(|e| IdentityError::Cert(format!("pkcs8 encode failed: {e}")))?;

    let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(
        &PrivatePkcs8KeyDer::from(pkcs8.as_bytes().to_vec()),
        &PKCS_ED25519,
    )
    .map_err(|e| IdentityError::Cert(format!("rcgen keypair failed: {e}")))?;

    let mut params = CertificateParams::new(vec![
        format!("{}.entangle.local", identity.device_id().as_str().to_lowercase()),
        "localhost".to_string(),
    ])
    .map_err(|e| IdentityError::Cert(format!("cert params failed: {e}")))?;

    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, identity.device_id().as_str());
    params.distinguished_name = dn;

    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| IdentityError::Cert(format!("self-sign failed: {e}")))?;

    Ok(NodeTlsIdentity {
        cert_der: CertificateDer::from(cert.der().to_vec()),
        key_der: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.as_bytes().to_vec())),
    })
}

/// Extract the raw 32-byte Ed25519 public key from a DER-encoded X.509 certificate.
pub fn extract_ed25519_pubkey(cert_der: &[u8]) -> Result<[u8; 32], IdentityError> {
    let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
        .map_err(|e| IdentityError::Cert(format!("x509 parse failed: {e}")))?;
    let raw = cert.public_key().subject_public_key.as_ref();
    let pk: [u8; 32] = raw
        .try_into()
        .map_err(|_| IdentityError::Cert(format!("expected 32-byte Ed25519 key, got {} bytes", raw.len())))?;
    Ok(pk)
}

#[allow(deprecated)]
fn default_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Build a `rustls::ServerConfig` that requires client certificates and verifies their Ed25519 signatures.
pub fn build_server_tls_config(
    identity: &DeviceIdentity,
) -> Result<rustls::ServerConfig, IdentityError> {
    let provider = default_crypto_provider();
    let tls_id = generate_self_signed_cert(identity)?;
    let verifier = Arc::new(EntanglePeerVerifier {
        provider: provider.clone(),
        expected_device_id: None,
    });

    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| IdentityError::Tls(e.to_string()))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![tls_id.cert_der], tls_id.key_der)
        .map_err(|e| IdentityError::Tls(e.to_string()))?;

    config.alpn_protocols = vec![ENTANGLE_ALPN.to_vec()];
    Ok(config)
}

/// Build a browser-compatible self-signed HTTPS/WSS `rustls::ServerConfig` for direct LAN Web access.
///
/// Uses ECDSA P-256 (universally supported by Chrome, Safari, Edge, and Firefox TLS stacks) with
/// Subject Alternative Names covering `localhost`, loopback, and all local LAN IP addresses.
pub fn build_lan_https_tls_config(
    device_name: &str,
    lan_ips: &[IpAddr],
) -> Result<Arc<rustls::ServerConfig>, IdentityError> {
    let provider = default_crypto_provider();
    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| IdentityError::Cert(format!("ecdsa p256 keygen failed: {e}")))?;

    let mut params = CertificateParams::new(vec!["localhost".to_string()])
        .map_err(|e| IdentityError::Cert(format!("lan https cert params failed: {e}")))?;

    params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    for ip in lan_ips {
        if !ip.is_loopback() {
            params.subject_alt_names.push(SanType::IpAddress(*ip));
        }
    }

    let mut dn = DistinguishedName::new();
    dn.push(
        DnType::CommonName,
        format!("Computer Entangle LAN ({})", device_name.trim()),
    );
    params.distinguished_name = dn;

    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| IdentityError::Cert(format!("lan https self-sign failed: {e}")))?;

    let cert_der = CertificateDer::from(cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| IdentityError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .map_err(|e| IdentityError::Tls(e.to_string()))?;

    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Build a `rustls::ClientConfig` presenting our Ed25519 cert and validating the peer's Ed25519 cert.
pub fn build_client_tls_config(
    identity: &DeviceIdentity,
    expected_device_id: Option<DeviceId>,
) -> Result<rustls::ClientConfig, IdentityError> {
    let provider = default_crypto_provider();
    let tls_id = generate_self_signed_cert(identity)?;
    let verifier = Arc::new(EntanglePeerVerifier {
        provider: provider.clone(),
        expected_device_id,
    });

    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| IdentityError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![tls_id.cert_der], tls_id.key_der)
        .map_err(|e| IdentityError::Tls(e.to_string()))?;

    config.alpn_protocols = vec![ENTANGLE_ALPN.to_vec()];
    Ok(config)
}

/// Custom peer certificate verifier for self-signed Ed25519 mTLS certificates.
/// Ensures the certificate carries a valid 32-byte Ed25519 key (and matches `expected_device_id`
/// if provided) while delegating TLS handshake signature verification to `rustls`.
#[derive(Debug)]
struct EntanglePeerVerifier {
    provider: Arc<CryptoProvider>,
    expected_device_id: Option<DeviceId>,
}

impl ServerCertVerifier for EntanglePeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let pk = extract_ed25519_pubkey(end_entity.as_ref())
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        if let Some(expected) = &self.expected_device_id {
            let actual = DeviceId::from_public_key(&pk);
            if &actual != expected {
                return Err(rustls::Error::General(format!(
                    "peer device id mismatch: expected {expected}, got {actual}"
                )));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ClientCertVerifier for EntanglePeerVerifier {
    fn root_hint_subjects(&self) -> &[RustlsDn] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        extract_ed25519_pubkey(end_entity.as_ref())
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cert_embeds_matching_ed25519_pubkey() {
        let id = DeviceIdentity::generate();
        let tls_id = generate_self_signed_cert(&id).unwrap();
        let extracted = extract_ed25519_pubkey(tls_id.cert_der.as_ref()).unwrap();
        assert_eq!(extracted, id.public_key_bytes());
    }

    #[test]
    fn lan_https_tls_config_builds_with_lan_ip_sans() {
        let cfg = build_lan_https_tls_config(
            "Test Mac",
            &[IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42))],
        )
        .unwrap();
        assert_eq!(cfg.alpn_protocols, vec![b"http/1.1".to_vec()]);
    }
}
