use std::net::SocketAddr;

use entangle_identity::DeviceId;
use serde::{Deserialize, Serialize};

/// Addressable remote peer target.
/// Designed so upper session/media layers remain agnostic to LAN vs WAN routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndpointLocator {
    /// Phase 1: Direct UDP/QUIC over LAN (discovered via mDNS or manually entered IP:Port).
    LanDirect {
        addr: SocketAddr,
        expected_device_id: Option<DeviceId>,
    },
    /// Phase 2 (Reserved): Public internet peer resolved via Signaling + ICE/STUN + optional Relay.
    WanPeer {
        device_id: DeviceId,
        signaling_url: String,
        ice_servers: Vec<String>,
        relay_fallback: Option<String>,
    },
}

/// Active transport path reported for telemetry and UI badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransportRouteKind {
    LanDirect,
    WanP2pDirect,
    WanRelayed,
}

impl TransportRouteKind {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::LanDirect => "局域网直连",
            Self::WanP2pDirect => "公网 P2P",
            Self::WanRelayed => "公网中继",
        }
    }
}

/// Live QUIC link telemetry used by Adaptive Bitrate (ABR) and the HUD status pill.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ConnectionMetrics {
    pub rtt_ms: f32,
    pub lost_packets: u64,
    pub congestion_events: u64,
    pub cwnd_bytes: u64,
    pub sent_bytes: u64,
    pub recv_bytes: u64,
    pub route: Option<TransportRouteKind>,
}
