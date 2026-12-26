//! JSON wire protocol matching `server/cloudflare-signaling/src/protocol.ts` 1:1.

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::{IceCandidate, IceCandidateKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireCandidateKind {
    Host,
    Srflx,
    Prflx,
    Relay,
}

impl From<IceCandidateKind> for WireCandidateKind {
    fn from(k: IceCandidateKind) -> Self {
        match k {
            IceCandidateKind::Host => Self::Host,
            IceCandidateKind::ServerReflexive => Self::Srflx,
            IceCandidateKind::PeerReflexive => Self::Prflx,
            IceCandidateKind::Relay => Self::Relay,
        }
    }
}

impl From<WireCandidateKind> for IceCandidateKind {
    fn from(k: WireCandidateKind) -> Self {
        match k {
            WireCandidateKind::Host => Self::Host,
            WireCandidateKind::Srflx => Self::ServerReflexive,
            WireCandidateKind::Prflx => Self::PeerReflexive,
            WireCandidateKind::Relay => Self::Relay,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCandidate {
    pub addr: String,
    pub kind: WireCandidateKind,
    pub priority: u32,
}

impl From<&IceCandidate> for WireCandidate {
    fn from(c: &IceCandidate) -> Self {
        Self {
            addr: c.addr.to_string(),
            kind: c.kind.into(),
            priority: c.priority,
        }
    }
}

impl WireCandidate {
    pub fn to_ice_candidate(&self) -> Option<IceCandidate> {
        let addr: SocketAddr = self.addr.parse().ok()?;
        Some(IceCandidate {
            addr,
            kind: self.kind.into(),
            priority: self.priority,
        })
    }
}

/// Transport session mode negotiated over Cloudflare signaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalSessionMode {
    /// Native Rust client speaking QUIC/TLS 1.3 (UDP P2P or WSS datagram relay).
    #[default]
    Quic,
    /// Browser Web Client speaking E2EE ECDH P-256 + AES-256-GCM over WSS relay.
    Web,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientSignalMessage {
    Offer {
        session_id: String,
        target_device_id: String,
        candidates: Vec<WireCandidate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<SignalSessionMode>,
    },
    Answer {
        session_id: String,
        target_device_id: String,
        candidates: Vec<WireCandidate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<SignalSessionMode>,
    },
    Candidate {
        session_id: String,
        target_device_id: String,
        candidate: WireCandidate,
    },
    QueryOnline {
        target_device_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerSignalMessage {
    Registered {
        device_id: String,
        stun_servers: Vec<String>,
    },
    Offer {
        session_id: String,
        from_device_id: String,
        candidates: Vec<WireCandidate>,
        relay_url: String,
        relay_token: String,
        #[serde(default)]
        mode: SignalSessionMode,
    },
    Answer {
        session_id: String,
        from_device_id: String,
        candidates: Vec<WireCandidate>,
        relay_url: String,
        relay_token: String,
        #[serde(default)]
        mode: SignalSessionMode,
    },
    Candidate {
        session_id: String,
        from_device_id: String,
        candidate: WireCandidate,
    },
    OnlineStatus {
        target_device_id: String,
        online: bool,
    },
    Error {
        #[serde(default)]
        session_id: Option<String>,
        message: String,
    },
}
