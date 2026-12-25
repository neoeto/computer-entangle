//! Transport abstraction layer for Computer Entangle.
//!
//! Phase 1 implements direct LAN connectivity over QUIC (TLS 1.3 mTLS) and mDNS peer discovery.
//! Phase 2 public-internet (WAN) extensibility is designed in via `EndpointLocator`,
//! `TransportConnector`, and `wan_ext` (Signaling + ICE/STUN + Relay underneath `quinn`).

pub mod discovery;
pub mod locator;
pub mod quic;
pub mod wan_ext;

pub use discovery::*;
pub use locator::*;
pub use quic::*;
pub use wan_ext::*;

use async_trait::async_trait;

/// Abstract connector supporting LAN direct connections (v1) and pluggable WAN/ICE/Relay paths (v2).
#[async_trait]
pub trait TransportConnector: Send + Sync {
    async fn connect(&self, target: &EndpointLocator) -> Result<TransportSession, TransportError>;
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("identity error: {0}")]
    Identity(#[from] entangle_identity::IdentityError),
    #[error("protocol error: {0}")]
    Proto(#[from] entangle_proto::ProtoError),
    #[error("QUIC connection error: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("QUIC connect error: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("QUIC write error: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("QUIC read error: {0}")]
    Read(#[from] quinn::ReadExactError),
    #[error("QUIC datagram send error: {0}")]
    SendDatagram(#[from] quinn::SendDatagramError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("mDNS discovery error: {0}")]
    Discovery(String),
    #[error("WAN transport not yet configured: {0}")]
    WanNotConfigured(String),
    #[error("invalid peer certificate: {0}")]
    InvalidPeerCert(String),
    #[error("TLS keying material export failed: {0}")]
    KeyExport(String),
    #[error("endpoint closed")]
    EndpointClosed,
}
