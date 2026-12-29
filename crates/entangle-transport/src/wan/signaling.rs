//! Cloudflare Workers WSS signaling & `RelayRoomDO` encrypted packet forwarding client.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use entangle_identity::DeviceId;
use futures_util::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use url::Url;

use crate::discovery::local_lan_ipv4_addrs;
use crate::wan::magic_socket::MagicRouter;
use crate::wan::protocol::{
    ClientSignalMessage, ServerSignalMessage, SignalSessionMode, WireCandidate,
};
use crate::wan::stun::parse_stun_uri;
use crate::{IceCandidate, IceCandidateKind, TransportError};

/// Incoming browser Web Client session routed through Cloudflare `RelayRoomDO`.
#[derive(Debug, Clone)]
pub struct IncomingWebSession {
    pub session_id: String,
    pub from_device_id: String,
    pub relay_url: String,
    pub relay_token: String,
}

/// Live connection state of the background Cloudflare signaling uplink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WanSignalingStatus {
    Disabled,
    Connecting,
    Connected,
    Disconnected(String),
}

#[derive(Debug, Clone)]
pub struct WanSettings {
    pub signaling_url: String,
    pub auth_token: String,
    pub stun_servers: Vec<String>,
}

struct PendingOfferAnswer {
    tx: oneshot::Sender<Result<AnswerContext, TransportError>>,
}

struct AnswerContext {
    candidates: Vec<IceCandidate>,
    relay_url: String,
    relay_token: String,
}

/// Manages persistent Cloudflare Worker WebSocket signaling, STUN candidate gathering,
/// concurrent UDP hole-punching, and encrypted `RelayRoomDO` fallback tunnels.
pub struct WanAgent {
    device_id: DeviceId,
    router: Arc<MagicRouter>,
    status: Arc<RwLock<WanSignalingStatus>>,
    stun_servers: Arc<RwLock<Vec<String>>>,
    signal_out_tx: mpsc::Sender<ClientSignalMessage>,
    pending_offers: Arc<Mutex<HashMap<String, PendingOfferAnswer>>>,
    peer_presence: Arc<RwLock<HashMap<DeviceId, bool>>>,
    incoming_web_tx: mpsc::Sender<IncomingWebSession>,
    shutdown_tx: watch::Sender<bool>,
}

impl WanAgent {
    /// Start the persistent Cloudflare signaling connection loop in the background.
    pub fn start(
        device_id: DeviceId,
        router: Arc<MagicRouter>,
        settings: WanSettings,
        incoming_web_tx: mpsc::Sender<IncomingWebSession>,
    ) -> Result<Arc<Self>, TransportError> {
        let ws_url = build_signaling_ws_url(
            &settings.signaling_url,
            &device_id,
            &settings.auth_token,
        )?;
        let (signal_out_tx, mut signal_out_rx) = mpsc::channel::<ClientSignalMessage>(64);
        let status = Arc::new(RwLock::new(WanSignalingStatus::Connecting));
        let stun_servers = Arc::new(RwLock::new(settings.stun_servers));
        let pending_offers: Arc<Mutex<HashMap<String, PendingOfferAnswer>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let peer_presence: Arc<RwLock<HashMap<DeviceId, bool>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let agent = Arc::new(Self {
            device_id: device_id.clone(),
            router: router.clone(),
            status: status.clone(),
            stun_servers: stun_servers.clone(),
            signal_out_tx: signal_out_tx.clone(),
            pending_offers: pending_offers.clone(),
            peer_presence: peer_presence.clone(),
            incoming_web_tx,
            shutdown_tx,
        });

        let task_agent = agent.clone();
        tokio::spawn(async move {
            let mut backoff_secs = 1u64;
            while !*shutdown_rx.borrow() {
                *status.write() = WanSignalingStatus::Connecting;
                let connect_res = tokio::select! {
                    biased;
                    _ = wait_for_shutdown(&mut shutdown_rx) => break,
                    res = tokio_tungstenite::connect_async(ws_url.as_str()) => res,
                };
                match connect_res {
                    Ok((ws_stream, _)) => {
                        backoff_secs = 1;
                        if *shutdown_rx.borrow() {
                            let (mut ws_sink, _ws_read) = ws_stream.split();
                            let _ = tokio::time::timeout(Duration::from_secs(2), ws_sink.close()).await;
                            break;
                        }
                        *status.write() = WanSignalingStatus::Connected;
                        tracing::info!(%device_id, "connected to Cloudflare WAN signaling server");

                        let (mut ws_sink, mut ws_read) = ws_stream.split();
                        let mut ping_interval = tokio::time::interval(Duration::from_secs(25));

                        loop {
                            tokio::select! {
                                biased;
                                _ = wait_for_shutdown(&mut shutdown_rx) => {
                                    let _ = tokio::time::timeout(Duration::from_secs(2), ws_sink.close()).await;
                                    break;
                                }
                                _ = ping_interval.tick() => {
                                    // Text "ping" triggers Cloudflare DO WebSocket Auto-Response without waking hibernation!
                                    if ws_sink.send(WsMessage::Text("ping".into())).await.is_err() {
                                        break;
                                    }
                                }
                                Some(out_msg) = signal_out_rx.recv() => {
                                    if let Ok(json) = serde_json::to_string(&out_msg)
                                        && ws_sink.send(WsMessage::Text(json.into())).await.is_err()
                                    {
                                        break;
                                    }
                                }
                                incoming = ws_read.next() => {
                                    match incoming {
                                        Some(Ok(WsMessage::Text(txt))) => {
                                            if txt == "pong" {
                                                continue;
                                            }
                                            if let Ok(msg) = serde_json::from_str::<ServerSignalMessage>(&txt) {
                                                task_agent.handle_server_message(msg);
                                            }
                                        }
                                        Some(Ok(WsMessage::Close(_))) | None => break,
                                        Some(Err(e)) => {
                                            tracing::warn!("WAN signaling socket error: {e}");
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }

                        if !*shutdown_rx.borrow() {
                            *status.write() = WanSignalingStatus::Disconnected("连接中断，正在重连".into());
                        }
                    }
                    Err(e) => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        let msg = format!("连接失败: {e}");
                        tracing::warn!("Cloudflare signaling connect failed: {e}");
                        *status.write() = WanSignalingStatus::Disconnected(msg);
                    }
                }

                if *shutdown_rx.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = wait_for_shutdown(&mut shutdown_rx) => break,
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                }
                backoff_secs = (backoff_secs * 2).min(30);
            }
            *status.write() = WanSignalingStatus::Disabled;
        });

        Ok(agent)
    }

    pub fn status(&self) -> WanSignalingStatus {
        self.status.read().clone()
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        *self.status.write() = WanSignalingStatus::Disabled;
        self.peer_presence.write().clear();
        self.pending_offers.lock().clear();
    }

    /// Ask the Cloudflare signaling server for the online/offline status of each target device.
    /// Results arrive asynchronously via `ServerSignalMessage::OnlineStatus` and are cached in
    /// `peer_presence_snapshot()`.
    pub fn query_online_peers(&self, device_ids: &[DeviceId]) {
        if self.status() != WanSignalingStatus::Connected {
            return;
        }
        for id in device_ids {
            if *id == self.device_id {
                continue;
            }
            let _ = self.signal_out_tx.try_send(ClientSignalMessage::QueryOnline {
                target_device_id: id.as_str().to_string(),
            });
        }
    }

    /// Snapshot the latest known WAN online/offline states for queried peers.
    pub fn peer_presence_snapshot(&self) -> HashMap<DeviceId, bool> {
        self.peer_presence.read().clone()
    }

    /// Controller side: coordinate signaling, gather STUN candidates, start encrypted Relay room +
    /// background UDP hole-punching, and return the virtual `SocketAddr` for `quinn` to connect to.
    pub async fn prepare_outbound_wan_peer(
        &self,
        target_device_id: &DeviceId,
    ) -> Result<SocketAddr, TransportError> {
        if self.status() != WanSignalingStatus::Connected {
            return Err(TransportError::WanNotConfigured(
                "尚未连接到公网信令服务器，请先在「设置与安全」启用并配置 Cloudflare Worker 地址".into(),
            ));
        }

        let session_id = uuid::Uuid::new_v4().to_string();
        let local_candidates = self.gather_candidates().await;
        let wire_candidates: Vec<WireCandidate> =
            local_candidates.iter().map(WireCandidate::from).collect();

        let (tx, rx) = oneshot::channel();
        self.pending_offers
            .lock()
            .insert(session_id.clone(), PendingOfferAnswer { tx });

        self.signal_out_tx
            .send(ClientSignalMessage::Offer {
                session_id: session_id.clone(),
                target_device_id: target_device_id.as_str().to_string(),
                candidates: wire_candidates,
                mode: Some(SignalSessionMode::Quic),
            })
            .await
            .map_err(|_| TransportError::WanNotConfigured("信令通道已关闭".into()))?;

        let answer = tokio::time::timeout(Duration::from_secs(12), rx)
            .await
            .map_err(|_| {
                self.pending_offers.lock().remove(&session_id);
                TransportError::WanNotConfigured(format!(
                    "等待远端设备 {target_device_id} 响应信令超时（请确认对方已在线并启用公网模式）"
                ))
            })?
            .map_err(|_| TransportError::WanNotConfigured("信令协商被中断".into()))??;

        let virtual_addr = self
            .spawn_relay_and_punch(
                session_id,
                "controller",
                answer.relay_url,
                answer.relay_token,
                answer.candidates,
            )
            .await?;

        Ok(virtual_addr)
    }

    fn handle_server_message(self: &Arc<Self>, msg: ServerSignalMessage) {
        match msg {
            ServerSignalMessage::Registered { stun_servers, .. } => {
                if !stun_servers.is_empty() {
                    *self.stun_servers.write() = stun_servers;
                }
            }
            ServerSignalMessage::Offer {
                session_id,
                from_device_id,
                candidates,
                relay_url,
                relay_token,
                mode,
            } => {
                // Browser Web Client mode: reply with Answer immediately and hand the relay room
                // details to `HostService` so it runs the E2EE WebSocket bridge instead of QUIC.
                if mode == SignalSessionMode::Web {
                    let agent = self.clone();
                    tokio::spawn(async move {
                        let _ = agent
                            .incoming_web_tx
                            .send(IncomingWebSession {
                                session_id: session_id.clone(),
                                from_device_id: from_device_id.clone(),
                                relay_url,
                                relay_token,
                            })
                            .await;
                        let _ = agent
                            .signal_out_tx
                            .send(ClientSignalMessage::Answer {
                                session_id,
                                target_device_id: from_device_id,
                                candidates: vec![],
                                mode: Some(SignalSessionMode::Web),
                            })
                            .await;
                    });
                    return;
                }

                // Native QUIC mode: gather candidates, answer via Cloudflare DO, join Relay + punch!
                let agent = self.clone();
                tokio::spawn(async move {
                    let remote_cands: Vec<IceCandidate> = candidates
                        .iter()
                        .filter_map(WireCandidate::to_ice_candidate)
                        .collect();
                    let local_cands = agent.gather_candidates().await;
                    let wire_cands: Vec<WireCandidate> =
                        local_cands.iter().map(WireCandidate::from).collect();

                    // Start Relay + UDP punch before sending Answer so host is immediately ready
                    if let Err(e) = agent
                        .spawn_relay_and_punch(
                            session_id.clone(),
                            "host",
                            relay_url,
                            relay_token,
                            remote_cands,
                        )
                        .await
                    {
                        tracing::warn!("host WAN relay setup failed: {e}");
                        return;
                    }

                    let _ = agent
                        .signal_out_tx
                        .send(ClientSignalMessage::Answer {
                            session_id,
                            target_device_id: from_device_id,
                            candidates: wire_cands,
                            mode: Some(SignalSessionMode::Quic),
                        })
                        .await;
                });
            }
            ServerSignalMessage::Answer {
                session_id,
                candidates,
                relay_url,
                relay_token,
                ..
            } => {
                if let Some(pending) = self.pending_offers.lock().remove(&session_id) {
                    let parsed = candidates
                        .iter()
                        .filter_map(WireCandidate::to_ice_candidate)
                        .collect();
                    let _ = pending.tx.send(Ok(AnswerContext {
                        candidates: parsed,
                        relay_url,
                        relay_token,
                    }));
                }
            }
            ServerSignalMessage::Error {
                session_id,
                message,
            } => {
                if let Some(sid) = session_id
                    && let Some(pending) = self.pending_offers.lock().remove(&sid)
                {
                    let _ = pending
                        .tx
                        .send(Err(TransportError::WanNotConfigured(message)));
                }
            }
            ServerSignalMessage::OnlineStatus {
                target_device_id,
                online,
            } => {
                self.peer_presence
                    .write()
                    .insert(DeviceId(target_device_id), online);
            }
            ServerSignalMessage::Candidate { .. } => {}
        }
    }

    async fn gather_candidates(&self) -> Vec<IceCandidate> {
        let port = self.router.local_addr().port();
        let mut candidates = Vec::new();

        // 1. Local LAN Host candidates
        for ip in local_lan_ipv4_addrs() {
            candidates.push(IceCandidate {
                addr: SocketAddr::new(ip, port),
                kind: IceCandidateKind::Host,
                priority: 100,
            });
        }

        // 2. Public reflexive (STUN) candidates over the exact same UDP socket
        let stun_list = self.stun_servers.read().clone();
        for uri in stun_list.iter().take(2) {
            let Some((host, stun_port)) = parse_stun_uri(uri) else {
                continue;
            };
            if let Ok(mut addrs) = tokio::net::lookup_host((host.as_str(), stun_port)).await
                && let Some(stun_addr) = addrs.find(|a| a.is_ipv4())
                && let Some(mapped) = self
                    .router
                    .probe_stun(stun_addr, Duration::from_millis(900))
                    .await
                && !candidates.iter().any(|c| c.addr == mapped)
            {
                candidates.push(IceCandidate {
                    addr: mapped,
                    kind: IceCandidateKind::ServerReflexive,
                    priority: 200,
                });
                break;
            }
        }

        candidates
    }

    async fn spawn_relay_and_punch(
        &self,
        session_id: String,
        role: &str,
        relay_url: String,
        relay_token: String,
        remote_candidates: Vec<IceCandidate>,
    ) -> Result<SocketAddr, TransportError> {
        let mut full_url = Url::parse(&relay_url)
            .map_err(|e| TransportError::WanNotConfigured(format!("invalid relay_url: {e}")))?;
        full_url
            .query_pairs_mut()
            .append_pair("role", role)
            .append_pair("token", &relay_token);

        let (ws_stream, _) = tokio_tungstenite::connect_async(full_url.as_str())
            .await
            .map_err(|e| {
                TransportError::WanNotConfigured(format!("连接 Cloudflare 中继失败: {e}"))
            })?;

        let (relay_tx, mut relay_rx) = mpsc::channel::<Bytes>(512);
        let virtual_addr = self
            .router
            .register_wan_session(session_id.clone(), relay_tx);

        // Background task bridging `MagicRouter` <-> Cloudflare `RelayRoomDO` binary WebSocket frames
        let router_for_relay = self.router.clone();
        tokio::spawn(async move {
            let (mut ws_sink, mut ws_read) = ws_stream.split();
            let mut ping_interval = tokio::time::interval(Duration::from_secs(20));

            loop {
                tokio::select! {
                    _ = ping_interval.tick() => {
                        if ws_sink.send(WsMessage::Text("ping".into())).await.is_err() {
                            break;
                        }
                    }
                    Some(pkt) = relay_rx.recv() => {
                        if ws_sink.send(WsMessage::Binary(pkt)).await.is_err() {
                            break;
                        }
                    }
                    incoming = ws_read.next() => {
                        match incoming {
                            Some(Ok(WsMessage::Binary(data))) => {
                                router_for_relay.inject_relayed_packet(virtual_addr, data.to_vec());
                            }
                            Some(Ok(WsMessage::Text(_))) => {}
                            Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                            _ => {}
                        }
                    }
                }
            }
            router_for_relay.unregister_wan_session(virtual_addr);
        });

        // Background UDP NAT hole-puncher: races 6 bursts over ~2.5s to upgrade Relay -> P2P Direct
        let punch_targets: Vec<SocketAddr> = remote_candidates.iter().map(|c| c.addr).collect();
        if !punch_targets.is_empty() {
            let punch_router = self.router.clone();
            let punch_sid = session_id;
            tokio::spawn(async move {
                for _ in 0..6 {
                    punch_router
                        .send_punch_probes(&punch_sid, &punch_targets)
                        .await;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            });
        }

        Ok(virtual_addr)
    }

    pub fn device_id(&self) -> &DeviceId {
        &self.device_id
    }
}

/// Wait until the shutdown watch channel becomes `true` (or its sender is dropped),
/// dropping the internal `watch::Ref` before returning so callers stay `Send`.
async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// Convert `https://...` / `http://...` / `wss://...` / `ws://...` Worker base URL into `/ws?device_id=...`.
pub fn build_signaling_ws_url(
    base_url: &str,
    device_id: &DeviceId,
    auth_token: &str,
) -> Result<Url, TransportError> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err(TransportError::WanNotConfigured(
            "信令服务器 URL 不能为空".into(),
        ));
    }
    let normalized = if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("ws://")
        || trimmed.starts_with("wss://")
    {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };

    let mut url = Url::parse(&normalized)
        .map_err(|e| TransportError::WanNotConfigured(format!("无效的信令 URL: {e}")))?;
    match url.scheme() {
        "https" => {
            let _ = url.set_scheme("wss");
        }
        "http" => {
            let _ = url.set_scheme("ws");
        }
        "ws" | "wss" => {}
        other => {
            return Err(TransportError::WanNotConfigured(format!(
                "不支持的信令协议: {other}"
            )));
        }
    }
    if url.path() == "/" || url.path().is_empty() {
        url.set_path("/ws");
    }
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("device_id", device_id.as_str());
        if !auth_token.trim().is_empty() {
            qp.append_pair("token", auth_token.trim());
        }
    }
    Ok(url)
}
