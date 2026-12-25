//! Phase-2 public-internet (WAN) extensibility interfaces.
//!
//! Architecture note:
//! `quinn::Endpoint::new_with_abstract_socket` accepts any `quinn::AsyncUdpSocket`.
//! In Phase 2, a `MagicUdpSocket` will multiplex STUN/ICE hole-punching packets and
//! Relay-encapsulated frames directly underneath `quinn`, enabling seamless LAN -> WAN P2P -> Relay
//! fallback and QUIC connection migration while keeping TLS 1.3 end-to-end encryption intact.

use std::net::SocketAddr;

use async_trait::async_trait;
use entangle_identity::DeviceId;
use serde::{Deserialize, Serialize};

use crate::TransportError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IceCandidateKind {
    Host,
    ServerReflexive,
    PeerReflexive,
    Relay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceCandidate {
    pub addr: SocketAddr,
    pub kind: IceCandidateKind,
    pub priority: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceCandidateBundle {
    pub device_id: DeviceId,
    pub candidates: Vec<IceCandidate>,
    pub relay_token: Option<String>,
}

/// Phase-2 signaling client trait for discovering WAN peers and exchanging ICE candidates.
#[async_trait]
pub trait SignalingClient: Send + Sync {
    async fn register_device(
        &self,
        device_id: &DeviceId,
        local_candidates: Vec<IceCandidate>,
    ) -> Result<(), TransportError>;

    async fn exchange_candidates(
        &self,
        target: &DeviceId,
        offer: IceCandidateBundle,
    ) -> Result<IceCandidateBundle, TransportError>;
}

/// Phase-2 relay transport trait for UDP/WSS encrypted packet forwarding when NAT traversal fails.
/// Because TLS 1.3 terminates at the two peers, the relay server only sees opaque QUIC packets.
#[async_trait]
pub trait RelayClient: Send + Sync {
    async fn allocate_room(&self, target: &DeviceId) -> Result<String, TransportError>;
    async fn send_relayed_packet(&self, room_token: &str, packet: &[u8]) -> Result<(), TransportError>;
    async fn recv_relayed_packet(&self) -> Result<(String, Vec<u8>), TransportError>;
}
