use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use entangle_identity::{
    DeviceId, DeviceIdentity, TLS_EXPORTER_LABEL, build_client_tls_config, build_server_tls_config,
    extract_ed25519_pubkey,
};
use entangle_proto::{
    AudioDatagram, BiStreamKind, MAX_VIDEO_FRAME_BYTES, UniStreamKind, VideoFrameHeader,
    encode_framed, read_framed,
};
use parking_lot::RwLock;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, EndpointConfig, RecvStream, SendStream, TransportConfig, VarInt};
use rustls_pki_types::CertificateDer;

use crate::wan::{
    IncomingWebSession, MagicRouter, MagicUdpSocket, WanAgent, WanSettings, WanSignalingStatus,
};
use crate::{
    ConnectionMetrics, EndpointLocator, TransportConnector, TransportError, TransportRouteKind,
};

/// Dual-role QUIC endpoint backed by `MagicUdpSocket`:
/// simultaneously handles LAN direct UDP, WAN STUN/UDP hole-punching, and Cloudflare WSS Relay!
#[derive(Clone)]
pub struct QuicTransport {
    endpoint: Endpoint,
    router: Arc<MagicRouter>,
    wan_agent: Arc<RwLock<Option<Arc<WanAgent>>>>,
    incoming_web_tx: tokio::sync::mpsc::Sender<IncomingWebSession>,
    incoming_web_rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<IncomingWebSession>>>,
    identity: DeviceIdentity,
    local_addr: SocketAddr,
}

impl QuicTransport {
    /// Bind a dual-role QUIC endpoint on `0.0.0.0:<port>` (or ephemeral port if `port == 0`).
    /// Falls back to an ephemeral OS-assigned port if the preferred port is already in use.
    pub fn bind(identity: DeviceIdentity, preferred_port: u16) -> Result<Self, TransportError> {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), preferred_port);
        Self::bind_addr(identity, bind_addr)
    }

    /// Bind a dual-role QUIC endpoint on a specific local socket address via `MagicUdpSocket`.
    pub fn bind_addr(
        identity: DeviceIdentity,
        bind_addr: SocketAddr,
    ) -> Result<Self, TransportError> {
        let server_tls = build_server_tls_config(&identity)?;
        let quic_server = QuicServerConfig::try_from(server_tls).map_err(|e| {
            TransportError::Identity(entangle_identity::IdentityError::Tls(e.to_string()))
        })?;

        let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_server));
        server_config.transport_config(Arc::new(build_low_latency_transport_config()));

        let router = match MagicRouter::bind(bind_addr) {
            Ok(r) => r,
            Err(_) if bind_addr.port() != 0 => {
                let fallback = SocketAddr::new(bind_addr.ip(), 0);
                MagicRouter::bind(fallback)?
            }
            Err(e) => return Err(TransportError::Io(e)),
        };

        let local_addr = router.local_addr();
        let socket = MagicUdpSocket::new(router.clone());
        let runtime = quinn::default_runtime()
            .ok_or_else(|| TransportError::Io(std::io::Error::other("no tokio runtime active")))?;

        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(server_config),
            socket,
            runtime,
        )?;

        let (incoming_web_tx, incoming_web_rx) = tokio::sync::mpsc::channel(16);

        Ok(Self {
            endpoint,
            router,
            wan_agent: Arc::new(RwLock::new(None)),
            incoming_web_tx,
            incoming_web_rx: Arc::new(tokio::sync::Mutex::new(incoming_web_rx)),
            identity,
            local_addr,
        })
    }

    /// Enable (or reconfigure) Cloudflare Workers WAN signaling & encrypted relay support.
    pub fn enable_wan(&self, settings: WanSettings) -> Result<(), TransportError> {
        self.disable_wan();
        let agent = WanAgent::start(
            self.identity.device_id().clone(),
            self.router.clone(),
            settings,
            self.incoming_web_tx.clone(),
        )?;
        *self.wan_agent.write() = Some(agent);
        Ok(())
    }

    /// Disconnect from the Cloudflare signaling server and disable WAN mode.
    pub fn disable_wan(&self) {
        if let Some(prev) = self.wan_agent.write().take() {
            prev.stop();
        }
    }

    pub fn wan_status(&self) -> WanSignalingStatus {
        self.wan_agent
            .read()
            .as_ref()
            .map(|a| a.status())
            .unwrap_or(WanSignalingStatus::Disabled)
    }

    /// Trigger a lightweight WAN online-status refresh for a list of device IDs.
    pub fn query_wan_presence(&self, device_ids: &[DeviceId]) {
        if let Some(agent) = self.wan_agent.read().as_ref() {
            agent.query_online_peers(device_ids);
        }
    }

    /// Return the latest known WAN online/offline states keyed by `DeviceId`.
    pub fn wan_presence_snapshot(&self) -> std::collections::HashMap<DeviceId, bool> {
        self.wan_agent
            .read()
            .as_ref()
            .map(|a| a.peer_presence_snapshot())
            .unwrap_or_default()
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    /// Accept the next incoming QUIC connection (either LAN direct or WAN via MagicUdpSocket).
    pub async fn accept(&self) -> Result<TransportSession, TransportError> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or(TransportError::EndpointClosed)?;
        let conn = incoming.await?;
        Ok(TransportSession {
            conn,
            router: self.router.clone(),
        })
    }

    /// Accept the next incoming browser Web Client session routed via Cloudflare signaling.
    pub async fn accept_web_session(&self) -> Option<IncomingWebSession> {
        self.incoming_web_rx.lock().await.recv().await
    }

    /// Gracefully close the endpoint, WAN signaling agent, and all active connections.
    pub fn close(&self) {
        self.disable_wan();
        self.endpoint.close(VarInt::from_u32(0), b"shutdown");
    }

    fn client_config(
        &self,
        expected_device_id: Option<DeviceId>,
    ) -> Result<quinn::ClientConfig, TransportError> {
        let client_tls = build_client_tls_config(&self.identity, expected_device_id)?;
        let quic_client = QuicClientConfig::try_from(client_tls).map_err(|e| {
            TransportError::Identity(entangle_identity::IdentityError::Tls(e.to_string()))
        })?;
        let mut cfg = quinn::ClientConfig::new(Arc::new(quic_client));
        cfg.transport_config(Arc::new(build_low_latency_transport_config()));
        Ok(cfg)
    }
}

#[async_trait]
impl TransportConnector for QuicTransport {
    async fn connect(&self, target: &EndpointLocator) -> Result<TransportSession, TransportError> {
        match target {
            EndpointLocator::LanDirect {
                addr,
                expected_device_id,
            } => {
                let cfg = self.client_config(expected_device_id.clone())?;
                let server_name = expected_device_id
                    .as_ref()
                    .map(|id| format!("{}.entangle.local", id.as_str().to_lowercase()))
                    .unwrap_or_else(|| "localhost".to_string());
                let conn = self.endpoint.connect_with(cfg, *addr, &server_name)?.await?;
                Ok(TransportSession {
                    conn,
                    router: self.router.clone(),
                })
            }
            EndpointLocator::WanPeer { device_id, .. } => {
                let agent = self
                    .wan_agent
                    .read()
                    .clone()
                    .ok_or_else(|| {
                        TransportError::WanNotConfigured(
                            "请先在「设置与安全」启用公网模式并配置 Cloudflare 信令服务器地址"
                                .into(),
                        )
                    })?;

                let virtual_addr = agent.prepare_outbound_wan_peer(device_id).await?;
                let cfg = self.client_config(Some(device_id.clone()))?;
                let server_name = format!("{}.entangle.local", device_id.as_str().to_lowercase());
                let conn = self
                    .endpoint
                    .connect_with(cfg, virtual_addr, &server_name)?
                    .await?;
                Ok(TransportSession {
                    conn,
                    router: self.router.clone(),
                })
            }
        }
    }
}

fn build_low_latency_transport_config() -> TransportConfig {
    let mut tc = TransportConfig::default();
    tc.keep_alive_interval(Some(Duration::from_secs(5)));
    tc.max_idle_timeout(Some(
        Duration::from_secs(20)
            .try_into()
            .expect("valid idle timeout"),
    ));
    tc.initial_rtt(Duration::from_millis(20));
    tc.datagram_receive_buffer_size(Some(256 * 1024));
    tc.datagram_send_buffer_size(256 * 1024);
    tc.max_concurrent_uni_streams(VarInt::from_u32(256));
    tc.max_concurrent_bidi_streams(VarInt::from_u32(64));
    tc
}

/// Authenticated/encrypted QUIC session exposing Entangle's 4 logical channel classes:
/// - Control (reliable bidirectional)
/// - Video (per-frame unidirectional stream with zero HoL blocking)
/// - Audio (unreliable QUIC datagrams)
/// - FileControl / FileTransfer (multiplexed bidirectional streams)
#[derive(Clone)]
pub struct TransportSession {
    conn: Connection,
    router: Arc<MagicRouter>,
}

impl TransportSession {
    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Dynamically reports whether this session is currently using `LanDirect`, `WanP2pDirect`, or `WanRelayed`.
    pub fn route_kind(&self) -> TransportRouteKind {
        self.router.route_kind_for(self.conn.remote_address())
    }

    /// Conservative test for a direct local link. `LanDirect` alone also covers
    /// direct connections to publicly routed addresses.
    pub fn local_direct_peer(&self) -> Option<SocketAddr> {
        let remote = self.conn.remote_address();
        if self.router.route_kind_for(remote) != TransportRouteKind::LanDirect {
            return None;
        }
        let local = self.conn.local_ip().map(normalize_ip);
        let scope = match remote {
            SocketAddr::V6(addr) => addr.scope_id(),
            _ => 0,
        };
        let peer = normalize_ip(remote.ip());
        if_addrs::get_if_addrs()
            .is_ok_and(|interfaces| {
                interfaces.iter().any(|iface| {
                    local.is_none_or(|local| local == iface.ip())
                        && (scope == 0 || iface.index == Some(scope))
                        && on_local_subnet(peer, &iface.addr)
                })
            })
            .then_some(remote)
    }

    /// Extract the verified Ed25519 public key from the peer's mTLS certificate.
    pub fn peer_public_key(&self) -> Result<[u8; 32], TransportError> {
        let identity = self
            .conn
            .peer_identity()
            .ok_or_else(|| TransportError::InvalidPeerCert("missing peer certificate".into()))?;
        let certs = identity
            .downcast::<Vec<CertificateDer<'static>>>()
            .map_err(|_| TransportError::InvalidPeerCert("unexpected peer identity type".into()))?;
        let leaf = certs
            .first()
            .ok_or_else(|| TransportError::InvalidPeerCert("empty certificate chain".into()))?;
        extract_ed25519_pubkey(leaf.as_ref())
            .map_err(|e| TransportError::InvalidPeerCert(e.to_string()))
    }

    /// Export 32-byte TLS 1.3 session-bound keying material for MITM-proof authentication.
    pub fn tls_exporter_secret(&self) -> Result<[u8; 32], TransportError> {
        let mut out = [0u8; 32];
        self.conn
            .export_keying_material(&mut out, TLS_EXPORTER_LABEL, b"entangle")
            .map_err(|e| TransportError::KeyExport(format!("{e:?}")))?;
        Ok(out)
    }

    /// Open a tagged bidirectional stream (Control, FileControl, or FileTransfer).
    pub async fn open_bi_stream(
        &self,
        kind: BiStreamKind,
    ) -> Result<(SendStream, RecvStream), TransportError> {
        let (mut send, recv) = self.conn.open_bi().await?;
        let priority = match kind {
            BiStreamKind::Control => 100,
            BiStreamKind::Terminal => 80,
            BiStreamKind::FileControl => 20,
            BiStreamKind::ClipboardFile => 5,
            BiStreamKind::FileTransfer => 0,
        };
        let _ = send.set_priority(priority);
        send.write_all(&[kind as u8]).await?;
        Ok((send, recv))
    }

    /// Accept the next incoming bidirectional stream and read its `BiStreamKind` header byte.
    pub async fn accept_bi_stream(
        &self,
    ) -> Result<(BiStreamKind, SendStream, RecvStream), TransportError> {
        let (send, mut recv) = self.conn.accept_bi().await?;
        let mut kind_byte = [0u8; 1];
        recv.read_exact(&mut kind_byte).await?;
        let kind = BiStreamKind::try_from(kind_byte[0])?;
        Ok((kind, send, recv))
    }

    /// Send one encoded video frame on its own unidirectional QUIC stream (avoids inter-frame HoL).
    /// Coalesces kind byte + header + payload into a single QUIC write to minimize syscalls/framing.
    pub async fn send_video_frame(
        &self,
        header: &VideoFrameHeader,
        payload: &[u8],
    ) -> Result<(), TransportError> {
        let mut send = self.conn.open_uni().await?;
        let _ = send.set_priority(if header.is_keyframe { 80 } else { 50 });
        let header_bytes = encode_framed(header, 4096)?;
        let mut packet = Vec::with_capacity(1 + header_bytes.len() + payload.len());
        packet.push(UniStreamKind::VideoFrame as u8);
        packet.extend_from_slice(&header_bytes);
        packet.extend_from_slice(payload);
        send.write_all(&packet).await?;
        send.finish().map_err(|_| TransportError::EndpointClosed)?;
        Ok(())
    }

    /// Receive the next video frame from an incoming unidirectional QUIC stream.
    pub async fn accept_video_frame(&self) -> Result<(VideoFrameHeader, Vec<u8>), TransportError> {
        let mut recv = self.conn.accept_uni().await?;
        let mut kind_byte = [0u8; 1];
        recv.read_exact(&mut kind_byte).await?;
        let _ = UniStreamKind::try_from(kind_byte[0])?;
        let header: VideoFrameHeader = read_framed(&mut recv, 4096).await?;
        let len = header.payload_len as usize;
        if len > MAX_VIDEO_FRAME_BYTES {
            return Err(TransportError::Proto(
                entangle_proto::ProtoError::FrameTooLarge {
                    actual: len,
                    limit: MAX_VIDEO_FRAME_BYTES,
                },
            ));
        }
        let mut payload = vec![0u8; len];
        recv.read_exact(&mut payload).await?;
        Ok((header, payload))
    }

    /// Send one low-latency audio packet via QUIC unreliable datagram.
    pub fn send_audio_datagram(&self, packet: &AudioDatagram) -> Result<(), TransportError> {
        let bytes = postcard::to_allocvec(packet).map_err(entangle_proto::ProtoError::from)?;
        self.conn.send_datagram(Bytes::from(bytes))?;
        Ok(())
    }

    /// Receive the next unreliable audio datagram.
    pub async fn recv_audio_datagram(&self) -> Result<AudioDatagram, TransportError> {
        let raw = self.conn.read_datagram().await?;
        let pkt: AudioDatagram =
            postcard::from_bytes(&raw).map_err(entangle_proto::ProtoError::from)?;
        Ok(pkt)
    }

    /// Snapshot live QUIC connection statistics for ABR and UI telemetry.
    pub fn metrics(&self) -> ConnectionMetrics {
        let stats = self.conn.stats();
        ConnectionMetrics {
            rtt_ms: self.conn.rtt().as_secs_f32() * 1000.0,
            lost_packets: stats.path.lost_packets,
            congestion_events: stats.path.congestion_events,
            cwnd_bytes: stats.path.cwnd,
            sent_bytes: stats.udp_tx.bytes,
            recv_bytes: stats.udp_rx.bytes,
            route: Some(self.route_kind()),
        }
    }

    pub fn close(&self, reason: &str) {
        self.conn.close(VarInt::from_u32(0), reason.as_bytes());
    }

    /// If the remote peer explicitly closed the QUIC connection with an application-level
    /// `CONNECTION_CLOSE` frame, return its reason string.
    pub fn remote_close_reason(&self) -> Option<String> {
        match self.conn.close_reason()? {
            quinn::ConnectionError::ApplicationClosed(frame) => {
                let text = String::from_utf8_lossy(&frame.reason).trim().to_string();
                Some(if text.is_empty() {
                    "对端已主动断开连接".to_string()
                } else {
                    text
                })
            }
            _ => None,
        }
    }

    pub async fn closed(&self) {
        let _ = self.conn.closed().await;
    }
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4),
        ip => ip,
    }
}

fn on_local_subnet(peer: IpAddr, local: &if_addrs::IfAddr) -> bool {
    match (peer, local) {
        (IpAddr::V4(peer), if_addrs::IfAddr::V4(local)) => {
            (peer.is_private() && local.ip.is_private()
                || peer.is_link_local() && local.ip.is_link_local())
                && local.prefixlen > 0
                && u32::from(peer) & u32::from(local.netmask)
                    == u32::from(local.ip) & u32::from(local.netmask)
        }
        (IpAddr::V6(peer), if_addrs::IfAddr::V6(local)) => {
            (peer.is_unique_local() && local.ip.is_unique_local()
                || peer.is_unicast_link_local() && local.ip.is_unicast_link_local())
                && local.prefixlen > 0
                && u128::from(peer) & u128::from(local.netmask)
                    == u128::from(local.ip) & u128::from(local.netmask)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_refresh_requires_an_on_link_private_peer() {
        let local = if_addrs::IfAddr::V4(if_addrs::Ifv4Addr {
            ip: Ipv4Addr::new(192, 168, 2, 10),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            prefixlen: 24,
            broadcast: None,
        });
        assert!(on_local_subnet("192.168.2.20".parse().unwrap(), &local));
        assert!(!on_local_subnet("192.168.3.20".parse().unwrap(), &local));
        assert!(!on_local_subnet("8.8.8.8".parse().unwrap(), &local));
        assert!(!on_local_subnet("127.0.0.1".parse().unwrap(), &local));
        assert_eq!(
            normalize_ip("::ffff:192.168.2.20".parse().unwrap()),
            "192.168.2.20".parse::<IpAddr>().unwrap()
        );
    }
    use entangle_proto::{
        AudioCodecKind, AudioDatagramHeader, ControlMessage, MAX_CONTROL_FRAME_BYTES,
        VideoCodecKind, write_framed,
    };

    #[tokio::test]
    async fn quic_loopback_multiplexes_control_video_and_audio() {
        let host_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let host_ep = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let client_ep = QuicTransport::bind_addr(
            client_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        let host_addr = host_ep.local_addr();
        let expected_host_dev_id = host_id.device_id().clone();

        let accept_task = tokio::spawn(async move { host_ep.accept().await.unwrap() });
        let client_sess = client_ep
            .connect(&EndpointLocator::LanDirect {
                addr: host_addr,
                expected_device_id: Some(expected_host_dev_id),
            })
            .await
            .unwrap();
        let host_sess = accept_task.await.unwrap();

        assert_eq!(client_sess.route_kind(), TransportRouteKind::LanDirect);
        assert_eq!(
            client_sess.peer_public_key().unwrap(),
            host_id.public_key_bytes()
        );
        assert_eq!(
            host_sess.peer_public_key().unwrap(),
            client_id.public_key_bytes()
        );
        assert_eq!(
            client_sess.tls_exporter_secret().unwrap(),
            host_sess.tls_exporter_secret().unwrap()
        );

        // 1. Control BiStream
        let host_ctrl = host_sess.clone();
        let ctrl_server = tokio::spawn(async move {
            let (kind, mut send, mut recv) = host_ctrl.accept_bi_stream().await.unwrap();
            assert_eq!(kind, BiStreamKind::Control);
            let msg: ControlMessage = read_framed(&mut recv, MAX_CONTROL_FRAME_BYTES).await.unwrap();
            write_framed(&mut send, &msg, MAX_CONTROL_FRAME_BYTES)
                .await
                .unwrap();
        });
        let (mut c_send, mut c_recv) = client_sess
            .open_bi_stream(BiStreamKind::Control)
            .await
            .unwrap();
        let ping = ControlMessage::Ping {
            seq: 9,
            sent_at_us: 12345,
        };
        write_framed(&mut c_send, &ping, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap();
        let echoed: ControlMessage = read_framed(&mut c_recv, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap();
        assert_eq!(echoed, ping);
        ctrl_server.await.unwrap();

        // 2. Video UniStream
        let host_vid = host_sess.clone();
        let vid_task = tokio::spawn(async move {
            let hdr = VideoFrameHeader {
                display_id: 1,
                codec: VideoCodecKind::H264,
                frame_id: 42,
                pts_us: 16_666,
                width: 1920,
                height: 1080,
                is_keyframe: true,
                payload_len: 5,
            };
            host_vid.send_video_frame(&hdr, b"hello").await.unwrap();
        });
        let (hdr, payload) = client_sess.accept_video_frame().await.unwrap();
        assert_eq!(hdr.frame_id, 42);
        assert_eq!(payload, b"hello");
        vid_task.await.unwrap();

        // 3. Audio Datagram
        let pkt = AudioDatagram {
            header: AudioDatagramHeader {
                seq: 7,
                timestamp_ms: 20,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodecKind::Opus,
            },
            payload: vec![1, 2, 3, 4],
        };
        host_sess.send_audio_datagram(&pkt).unwrap();
        let recv_pkt = client_sess.recv_audio_datagram().await.unwrap();
        assert_eq!(recv_pkt, pkt);

        client_sess.close("done");
        host_sess.close("done");
    }
}
