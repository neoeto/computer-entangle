use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use entangle_files::{
    ClipboardFileVault, IndexClipboardOutcome, TransferProgress, client_download_file,
    client_upload_file, create_session_clipboard_staging_dir, fetch_clipboard_file_offer,
    format_clipboard_offer_summary, request_file_control, serve_clipboard_file_stream,
};
use entangle_identity::{
    DeviceId, DeviceIdentity, compute_pin_proof, sign_session_challenge,
};
use entangle_input::{ClipboardBridge, LocalClipboardUpdate};
use entangle_media::{
    AudioPlayer, DecodedFrame, FramePixels, Mp4VideoRecorder, VideoDecoder,
    codec::lossless::LosslessRgbaDecoder, create_video_decoder, supported_decode_codecs,
};
use entangle_proto::{
    AnnotationCommand, AuthMethod, BiStreamKind, ChromaMode, ConsoleSessionStatus, ControlMessage,
    CursorShape, DisplayInfo, FileControlRequest, FileControlResponse, HostCapabilities,
    InputEvent, LEGACY_PROTOCOL_VERSION, MAX_CONTROL_FRAME_BYTES, MouseButton, NavigationGesture,
    OsKind, PROTOCOL_V2, PROTOCOL_V3, PROTOCOL_V4, PROTOCOL_VERSION, QualityPreset,
    ResolutionAdaptMode, ScrollUnit, SessionChatMessage, SessionMode,
    SessionPermissions, VideoCodecKind, read_framed, write_framed,
};
use entangle_transport::{
    EndpointLocator, QuicTransport, TransportConnector, TransportRouteKind, TransportSession,
};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{mpsc, watch};

use crate::system_sas_client::{SystemSasClient, SystemSasStatus};
use crate::terminal::{TerminalEvent, TerminalStreamHandle, open_terminal_stream};
use crate::CoreError;

static NEXT_SESSION_UID: AtomicU64 = AtomicU64::new(1);

/// A single file discovered during recursive remote directory traversal:
/// `(remote_full_path, relative_posix_path, file_size)`.
pub type RemoteWalkEntry = (String, String, u64);

/// Result of recursively walking a remote directory: `(relative_dirs, files)`.
pub type RemoteWalkResult = (Vec<String>, Vec<RemoteWalkEntry>);

/// Live session telemetry displayed in the viewer HUD pill.
#[derive(Debug, Clone, Default)]
pub struct SessionTelemetry {
    pub rtt_ms: f32,
    pub fps: f32,
    pub target_fps: Option<u8>,
    pub rx_mbps: f32,
    pub codec_label: String,
    pub is_hardware: bool,
    pub route: Option<TransportRouteKind>,
    pub frame_width: u32,
    pub frame_height: u32,
    pub chroma_444: bool,
}

/// Shared double-buffer slot storing the latest decoded video frame per display for zero-stall GPU rendering.
pub struct FrameBufferSlot {
    latest: Mutex<Option<Arc<DecodedFrame>>>,
    per_display: Mutex<HashMap<u32, Arc<DecodedFrame>>>,
    seq_tx: watch::Sender<u64>,
    seq_rx: watch::Receiver<u64>,
}

impl FrameBufferSlot {
    pub fn new() -> Self {
        let (seq_tx, seq_rx) = watch::channel(0u64);
        Self {
            latest: Mutex::new(None),
            per_display: Mutex::new(HashMap::new()),
            seq_tx,
            seq_rx,
        }
    }

    pub fn publish(&self, frame: DecodedFrame) {
        let id = frame.frame_id;
        let disp_id = frame.display_id;
        let arc = Arc::new(frame);
        *self.latest.lock() = Some(arc.clone());
        self.per_display.lock().insert(disp_id, arc);
        let _ = self.seq_tx.send(id);
    }

    pub fn latest(&self) -> Option<Arc<DecodedFrame>> {
        self.latest.lock().clone()
    }

    pub fn latest_for_display(&self, display_id: u32) -> Option<Arc<DecodedFrame>> {
        let map = self.per_display.lock();
        map.get(&display_id)
            .cloned()
            .or_else(|| if map.len() <= 1 { self.latest.lock().clone() } else { None })
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.seq_rx.clone()
    }

    /// Immediately clear all cached frames (used on lock / logoff / user switch so zero
    /// stale pixels remain visible on the controller).
    pub fn clear(&self) {
        *self.latest.lock() = None;
        self.per_display.lock().clear();
        let next = self.seq_tx.borrow().wrapping_add(1);
        let _ = self.seq_tx.send(next);
    }
}

impl Default for FrameBufferSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Connect options passed when initiating a remote control or headless utility session.
#[derive(Debug, Clone)]
pub struct ConnectRequest {
    pub locator: EndpointLocator,
    pub pin_or_password: Option<String>,
    pub request_trust: bool,
    pub device_name: String,
    pub preferred_codec: Option<VideoCodecKind>,
    pub enable_audio: bool,
    pub enable_clipboard: bool,
    pub session_mode: SessionMode,
}

/// Reason why a `ClientSessionHandle` stopped running, used to decide whether to auto-reconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisconnectKind {
    StillConnected,
    /// User intentionally clicked disconnect or closed the session window.
    UserClosed,
    /// Host explicitly sent a `ControlMessage::Disconnect` (e.g. kicked or disabled hosting).
    RemoteClosed(String),
    /// Unexpected transport/network interruption (eligible for exponential-backoff auto-reconnect).
    NetworkLost,
}

/// Live status of the host's on-demand exclusive virtual display capability.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtualDisplayStatus {
    pub supported: bool,
    pub active: bool,
    pub display_id: Option<u32>,
    pub last_reason: Option<String>,
}

/// Active Controller session handle owned by the Iced UI (or headless test client).
#[derive(Clone)]
pub struct ClientSessionHandle {
    session: TransportSession,
    session_uid: u64,
    session_mode: SessionMode,
    pub host_device_id: DeviceId,
    pub host_name: String,
    pub host_os: OsKind,
    pub capabilities: HostCapabilities,
    pub connect_request: ConnectRequest,
    displays: Arc<RwLock<Vec<DisplayInfo>>>,
    ctrl_tx: mpsc::Sender<ControlMessage>,
    system_sas: Option<SystemSasClient>,
    supports_v2: bool,
    supports_high_refresh: bool,
    supports_terminal: Arc<AtomicBool>,
    supports_support_tools: bool,
    supports_gestures: bool,
    granted_permissions: Arc<RwLock<SessionPermissions>>,
    virtual_display: Arc<RwLock<VirtualDisplayStatus>>,
    virtual_display_notice: Arc<RwLock<Option<String>>>,
    viewer_refresh: Arc<AtomicU8>,
    active_display: Arc<AtomicU32>,
    frames: Arc<FrameBufferSlot>,
    cursor_tx: watch::Sender<(bool, CursorShape)>,
    chat_inbox: Arc<Mutex<VecDeque<SessionChatMessage>>>,
    chat_tx: watch::Sender<u64>,
    next_chat_id: Arc<AtomicU64>,
    telemetry: Arc<RwLock<SessionTelemetry>>,
    audio_muted: Arc<AtomicBool>,
    audio_volume: Arc<RwLock<f32>>,
    clipboard_enabled: Arc<AtomicBool>,
    clipboard_notice: Arc<RwLock<Option<String>>>,
    running: Arc<AtomicBool>,
    disconnect_kind: Arc<RwLock<DisconnectKind>>,
    recorder: Arc<Mutex<Option<(u32, Mp4VideoRecorder)>>>,
    next_transfer_id: Arc<AtomicU64>,
}

impl ClientSessionHandle {
    /// Connect to a remote host, authenticate over mTLS + TLS-bound Ed25519/PIN, and start
    /// video/audio/clipboard pipelines.
    pub async fn connect(
        transport: &QuicTransport,
        identity: &DeviceIdentity,
        req: ConnectRequest,
    ) -> Result<Self, CoreError> {
        let mut version = PROTOCOL_VERSION;
        let (session, mut ctrl_send, mut ctrl_recv, challenge) = loop {
            let session = transport.connect(&req.locator).await?;
            let (mut send, mut recv) = session.open_bi_stream(BiStreamKind::Control).await?;
            write_framed(
                &mut send,
                &ControlMessage::AuthHello {
                    protocol_version: version,
                    device_id: identity.device_id().as_str().to_string(),
                    device_name: req.device_name.clone(),
                    os: OsKind::current(),
                    public_key: identity.public_key_bytes(),
                },
                MAX_CONTROL_FRAME_BYTES,
            )
            .await?;
            let challenge = match read_framed(&mut recv, MAX_CONTROL_FRAME_BYTES).await {
                Ok(challenge) => challenge,
                Err(
                    entangle_proto::ProtoError::UnexpectedEof | entangle_proto::ProtoError::Io(_),
                ) if version > LEGACY_PROTOCOL_VERSION => {
                    // An older host can close its QUIC session before its version
                    // rejection is delivered. Step down once, before sending credentials.
                    session.close("retry with older protocol version");
                    version = next_fallback_protocol_version(version, None);
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            if version > LEGACY_PROTOCOL_VERSION
                && let ControlMessage::AuthResult {
                    accepted: false,
                    reason: Some(reason),
                    ..
                } = &challenge
                && reason.starts_with("协议版本不兼容")
            {
                let hinted = parse_peer_protocol_version(reason);
                session.close("retry with older protocol version");
                version = next_fallback_protocol_version(version, hinted);
                continue;
            }
            break (session, send, recv, challenge);
        };
        let supports_v2 = version >= PROTOCOL_V2;
        let supports_high_refresh =
            supports_v2 && matches!(req.locator, EndpointLocator::LanDirect { .. });
        let supports_v3 = version >= PROTOCOL_V3;
        let supports_v4 = version >= PROTOCOL_V4;
        let supports_v5 = version >= PROTOCOL_VERSION;
        let session_uid = NEXT_SESSION_UID.fetch_add(1, Ordering::Relaxed);
        let peer_cert_pk = session.peer_public_key()?;
        let tls_exporter = session.tls_exporter_secret()?;
        let ControlMessage::AuthChallenge {
            method,
            salt,
            host_device_id,
            host_name,
            host_os,
            host_public_key,
        } = challenge
        else {
            if let ControlMessage::AuthResult {
                accepted: false,
                reason: Some(reason),
                ..
            } = challenge
            {
                return Err(CoreError::AuthRejected(reason));
            }
            return Err(CoreError::AuthRejected("unexpected auth challenge".into()));
        };

        if host_public_key != peer_cert_pk
            || DeviceId::from_public_key(&peer_cert_pk).as_str() != host_device_id
        {
            return Err(CoreError::AuthRejected(
                "远端证书与设备标识不匹配（已拒绝连接）".into(),
            ));
        }

        let system_service_only = method == AuthMethod::SystemServiceKey;
        let key_signature = sign_session_challenge(identity, &tls_exporter, &salt);
        let pin_proof = match method {
            AuthMethod::TrustedKey | AuthMethod::SystemServiceKey => None,
            AuthMethod::PinOrPassword | AuthMethod::PinAndManualApproval => {
                let pin = req.pin_or_password.as_deref().unwrap_or("");
                if pin.is_empty() {
                    return Err(CoreError::AuthRejected("需要输入连接码或密码".into()));
                }
                Some(compute_pin_proof(pin, &salt, &tls_exporter)?)
            }
        };

        write_framed(
            &mut ctrl_send,
            &ControlMessage::AuthResponse {
                key_signature,
                pin_proof,
                request_trust: req.request_trust && !system_service_only,
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await?;

        let result: ControlMessage = read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await?;
        let ControlMessage::AuthResult {
            accepted,
            reason,
            capabilities,
            displays,
        } = result
        else {
            return Err(CoreError::AuthRejected("unexpected auth result".into()));
        };

        if !accepted {
            return Err(CoreError::AuthRejected(
                reason.unwrap_or_else(|| "认证被拒绝".into()),
            ));
        }

        let capabilities = capabilities.ok_or_else(|| {
            CoreError::AuthRejected("missing host capabilities in AuthResult".into())
        })?;

        if system_service_only {
            if capabilities.supports_audio
                || capabilities.supports_clipboard
                || capabilities.supports_file_transfer
            {
                session.close("invalid system service capabilities");
                return Err(CoreError::AuthRejected(
                    "系统服务声明了不支持的桌面能力".into(),
                ));
            }
            let host_device_id = DeviceId(host_device_id);
            let mut connect_request = req;
            connect_request.pin_or_password = None;
            connect_request.request_trust = false;
            if let EndpointLocator::LanDirect { expected_device_id, .. } =
                &mut connect_request.locator
            {
                *expected_device_id = Some(host_device_id.clone());
            }
            let supports_desktop_bridge = !capabilities.supported_video_codecs.is_empty();
            let running = Arc::new(AtomicBool::new(true));
            let disconnect_kind = Arc::new(RwLock::new(DisconnectKind::StillConnected));
            let displays_arc = Arc::new(RwLock::new(displays));
            let frames = Arc::new(FrameBufferSlot::new());
            let (ctrl_tx, ctrl_rx) = mpsc::channel::<ControlMessage>(256);
            let (cursor_tx, _) = watch::channel((true, CursorShape::Arrow));
            let (chat_tx, _) = watch::channel(0u64);
            let telemetry = Arc::new(RwLock::new(SessionTelemetry {
                route: Some(session.route_kind()),
                ..Default::default()
            }));
            let system_sas = SystemSasClient::start(
                session.clone(),
                ctrl_send,
                ctrl_recv,
                ctrl_rx,
                displays_arc.clone(),
                frames.clone(),
                cursor_tx.clone(),
                telemetry.clone(),
                running.clone(),
                disconnect_kind.clone(),
                supports_desktop_bridge,
            );

            if supports_desktop_bridge {
                let (dec_tx, dec_rx) =
                    flume::bounded::<(entangle_proto::VideoFrameHeader, Vec<u8>)>(4);
                let v_session = session.clone();
                let v_running = running.clone();
                let v_disc = disconnect_kind.clone();
                tokio::spawn(async move {
                    while v_running.load(Ordering::Relaxed) {
                        let Ok((hdr, payload)) = v_session.accept_video_frame().await else {
                            mark_network_lost(&v_disc);
                            break;
                        };
                        if dec_tx.send_async((hdr, payload)).await.is_err() {
                            break;
                        }
                    }
                    v_running.store(false, Ordering::Relaxed);
                });

                let d_session = session.clone();
                let d_running = running.clone();
                let d_frames = frames.clone();
                let d_telemetry = telemetry.clone();
                let d_ctrl_tx = ctrl_tx.clone();
                let d_console = system_sas.console_status_slot();
                tokio::task::spawn_blocking(move || {
                    let mut decoders: HashMap<
                        u32,
                        (VideoCodecKind, Box<dyn entangle_media::VideoDecoder>),
                    > = HashMap::new();
                    let mut frames_in_window: u32 = 0;
                    let mut bytes_in_window: u64 = 0;
                    let mut window_start = Instant::now();

                    while d_running.load(Ordering::Relaxed) {
                        let elapsed = window_start.elapsed().as_secs_f32();
                        if elapsed >= 1.0 {
                            let metrics = d_session.metrics();
                            {
                                let mut tel = d_telemetry.write();
                                tel.rtt_ms = metrics.rtt_ms;
                                tel.fps = frames_in_window as f32 / elapsed;
                                tel.rx_mbps =
                                    (bytes_in_window as f32 * 8.0) / (elapsed * 1_000_000.0);
                                tel.route = metrics.route;
                            }
                            frames_in_window = 0;
                            bytes_in_window = 0;
                            window_start = Instant::now();
                        }

                        let Ok((hdr, payload)) = dec_rx.recv_timeout(Duration::from_millis(200))
                        else {
                            continue;
                        };
                        // SECURITY: drop any racing in-flight frame when console is not streaming
                        let streaming_now = d_console
                            .read()
                            .as_ref()
                            .is_none_or(|s| s.desktop_streaming);
                        if !streaming_now {
                            decoders.clear();
                            continue;
                        }

                        bytes_in_window += payload.len() as u64;
                        if hdr.codec == VideoCodecKind::LosslessRgba {
                            if let Ok(decoded) = LosslessRgbaDecoder::decode_frame(
                                hdr.display_id,
                                hdr.frame_id,
                                hdr.width,
                                hdr.height,
                                &payload,
                            ) {
                                frames_in_window += 1;
                                {
                                    let mut tel = d_telemetry.write();
                                    tel.codec_label = "Lossless 4:4:4".into();
                                    tel.is_hardware = false;
                                    tel.frame_width = decoded.width;
                                    tel.frame_height = decoded.height;
                                    tel.chroma_444 = true;
                                }
                                if d_console
                                    .read()
                                    .as_ref()
                                    .is_none_or(|s| s.desktop_streaming)
                                {
                                    d_frames.publish(decoded);
                                }
                            }
                            continue;
                        }

                        let need_new = decoders
                            .get(&hdr.display_id)
                            .is_none_or(|(c, _)| *c != hdr.codec);
                        if need_new {
                            if let Ok(dec) = create_video_decoder(hdr.codec) {
                                decoders.insert(hdr.display_id, (hdr.codec, dec));
                            } else {
                                continue;
                            }
                        }

                        let Some((_, dec)) = decoders.get_mut(&hdr.display_id) else {
                            continue;
                        };
                        match dec.decode(
                            hdr.display_id,
                            hdr.frame_id,
                            hdr.width,
                            hdr.height,
                            &payload,
                        ) {
                            Ok(Some(decoded)) => {
                                frames_in_window += 1;
                                {
                                    let mut tel = d_telemetry.write();
                                    tel.codec_label = dec.backend_name().to_string();
                                    tel.is_hardware = dec.is_hardware();
                                    tel.frame_width = decoded.width;
                                    tel.frame_height = decoded.height;
                                    tel.chroma_444 = !matches!(decoded.pixels, FramePixels::Nv12 { .. });
                                }
                                // Re-check console streaming status right before publishing
                                if d_console
                                    .read()
                                    .as_ref()
                                    .is_none_or(|s| s.desktop_streaming)
                                {
                                    d_frames.publish(decoded);
                                }
                            }
                            Ok(None) => {}
                            Err(_) => {
                                decoders.remove(&hdr.display_id);
                                let _ = d_ctrl_tx.try_send(ControlMessage::RequestKeyFrame {
                                    display_id: hdr.display_id,
                                });
                            }
                        }
                    }
                });
            }

            return Ok(Self {
                session,
                session_uid,
                session_mode: SessionMode::Desktop,
                host_device_id,
                host_name,
                host_os,
                capabilities,
                connect_request,
                displays: displays_arc,
                ctrl_tx,
                system_sas: Some(system_sas),
                supports_v2,
                supports_high_refresh: false,
                supports_terminal: Arc::new(AtomicBool::new(false)),
                supports_support_tools: false,
                supports_gestures: supports_v5,
                granted_permissions: Arc::new(RwLock::new(SessionPermissions {
                    allow_input: true,
                    allow_file_transfer: false,
                    allow_clipboard: false,
                    allow_audio: false,
                    allow_terminal: false,
                })),
                virtual_display: Arc::default(),
                virtual_display_notice: Arc::default(),
                viewer_refresh: Arc::new(AtomicU8::new(0)),
                active_display: Arc::new(AtomicU32::new(1)),
                frames,
                cursor_tx,
                chat_inbox: Arc::default(),
                chat_tx,
                next_chat_id: Arc::new(AtomicU64::new(1)),
                telemetry,
                audio_muted: Arc::new(AtomicBool::new(true)),
                audio_volume: Arc::new(RwLock::new(0.0)),
                clipboard_enabled: Arc::new(AtomicBool::new(false)),
                clipboard_notice: Arc::default(),
                running,
                disconnect_kind,
                recorder: Arc::default(),
                next_transfer_id: Arc::new(AtomicU64::new(1)),
            });
        }

        // Headless file/terminal direct session: skip screen capture, video decode, audio & clipboard.
        if req.session_mode == SessionMode::Headless {
            if !supports_v3 {
                session.close("peer does not support headless session mode");
                return Err(CoreError::AuthRejected(format!(
                    "对端版本较旧 (v{version})，暂不支持免画面直连与远程终端，请更新被控端或使用「连接远程桌面」"
                )));
            }

            write_framed(
                &mut ctrl_send,
                &ControlMessage::EnterHeadlessMode,
                MAX_CONTROL_FRAME_BYTES,
            )
            .await?;

            let supports_terminal_initial = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let msg: ControlMessage =
                        read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await?;
                    match msg {
                        ControlMessage::HeadlessModeAck {
                            supports_terminal, ..
                        } => return Ok::<bool, CoreError>(supports_terminal),
                        ControlMessage::HostFeatureFlags { .. } => continue,
                        ControlMessage::Disconnect { reason } => {
                            return Err(CoreError::AuthRejected(reason));
                        }
                        _ => continue,
                    }
                }
            })
            .await
            .map_err(|_| CoreError::AuthRejected("等待被控端免画面模式确认超时".into()))??;

            let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(64);
            let frames = Arc::new(FrameBufferSlot::new());
            let (cursor_tx, _) = watch::channel((false, CursorShape::Arrow));
            let chat_inbox: Arc<Mutex<VecDeque<SessionChatMessage>>> =
                Arc::new(Mutex::new(VecDeque::new()));
            let (chat_tx, _) = watch::channel(0u64);
            let telemetry = Arc::new(RwLock::new(SessionTelemetry {
                route: Some(session.route_kind()),
                ..Default::default()
            }));
            let running = Arc::new(AtomicBool::new(true));
            let disconnect_kind = Arc::new(RwLock::new(DisconnectKind::StillConnected));
            let supports_terminal = Arc::new(AtomicBool::new(supports_terminal_initial));

            // Control writer task
            let writer_running = running.clone();
            let writer_disc = disconnect_kind.clone();
            tokio::spawn(async move {
                while let Some(msg) = ctrl_rx.recv().await {
                    let is_user_disc = matches!(msg, ControlMessage::Disconnect { .. });
                    if write_framed(&mut ctrl_send, &msg, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .is_err()
                    {
                        if !is_user_disc {
                            mark_network_lost(&writer_disc);
                        }
                        break;
                    }
                    if is_user_disc {
                        break;
                    }
                }
                writer_running.store(false, Ordering::Relaxed);
            });

            let initial_perms = SessionPermissions {
                allow_input: false,
                allow_file_transfer: capabilities.supports_file_transfer,
                allow_clipboard: false,
                allow_audio: false,
                allow_terminal: supports_terminal_initial,
            };
            let granted_permissions = Arc::new(RwLock::new(initial_perms));

            // Control reader task (keepalive Pong, Disconnect, feature updates, quick chat, permissions)
            let r_running = running.clone();
            let r_disc = disconnect_kind.clone();
            let r_session = session.clone();
            let r_term = supports_terminal.clone();
            let r_perms = granted_permissions.clone();
            let r_chat_inbox = chat_inbox.clone();
            let r_chat_tx = chat_tx.clone();
            tokio::spawn(async move {
                let mut remote_closed = false;
                while r_running.load(Ordering::Relaxed) {
                    let msg: ControlMessage =
                        match read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await {
                            Ok(m) => m,
                            Err(_) => break,
                        };
                    match msg {
                        ControlMessage::HostFeatureFlags {
                            supports_terminal: st,
                            ..
                        } => {
                            r_term.store(st, Ordering::Relaxed);
                        }
                        ControlMessage::SessionPermissionsUpdate(perms) => {
                            *r_perms.write() = perms;
                            if !perms.allow_terminal {
                                r_term.store(false, Ordering::Relaxed);
                            }
                        }
                        ControlMessage::ChatMessage(chat) => {
                            if let Some(clean) = chat.sanitized() {
                                {
                                    let mut q = r_chat_inbox.lock();
                                    if q.len() >= 128 {
                                        q.pop_front();
                                    }
                                    q.push_back(clean);
                                }
                                let next = r_chat_tx.borrow().wrapping_add(1);
                                let _ = r_chat_tx.send(next);
                            }
                        }
                        ControlMessage::Disconnect { reason } => {
                            *r_disc.write() = DisconnectKind::RemoteClosed(reason);
                            remote_closed = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if !remote_closed {
                    mark_transport_closed(&r_disc, &r_session);
                }
                r_running.store(false, Ordering::Relaxed);
            });

            // Lightweight telemetry & keepalive ping task (2s interval)
            let p_session = session.clone();
            let p_running = running.clone();
            let p_telemetry = telemetry.clone();
            let p_ctrl_tx = ctrl_tx.clone();
            tokio::spawn(async move {
                let started = Instant::now();
                let mut seq = 1u64;
                let mut tick = tokio::time::interval(Duration::from_secs(2));
                while p_running.load(Ordering::Relaxed) {
                    tick.tick().await;
                    let metrics = p_session.metrics();
                    {
                        let mut tel = p_telemetry.write();
                        tel.rtt_ms = metrics.rtt_ms;
                        tel.route = metrics.route;
                    }
                    let _ = p_ctrl_tx.try_send(ControlMessage::Ping {
                        seq,
                        sent_at_us: started.elapsed().as_micros() as u64,
                    });
                    seq = seq.wrapping_add(1);
                }
            });

            return Ok(Self {
                session,
                session_uid,
                session_mode: SessionMode::Headless,
                host_device_id: DeviceId(host_device_id),
                host_name,
                host_os,
                capabilities,
                connect_request: req,
                displays: Arc::default(),
                ctrl_tx,
                system_sas: None,
                supports_v2,
                supports_high_refresh: false,
                supports_terminal,
                supports_support_tools: supports_v4,
                supports_gestures: supports_v5,
                granted_permissions,
                virtual_display: Arc::default(),
                virtual_display_notice: Arc::default(),
                viewer_refresh: Arc::new(AtomicU8::new(0)),
                active_display: Arc::new(AtomicU32::new(0)),
                frames,
                cursor_tx,
                chat_inbox,
                chat_tx,
                next_chat_id: Arc::new(AtomicU64::new(1)),
                telemetry,
                audio_muted: Arc::new(AtomicBool::new(true)),
                audio_volume: Arc::new(RwLock::new(0.0)),
                clipboard_enabled: Arc::new(AtomicBool::new(false)),
                clipboard_notice: Arc::default(),
                running,
                disconnect_kind,
                recorder: Arc::default(),
                next_transfer_id: Arc::new(AtomicU64::new(1)),
            });
        }

        let supports_terminal = Arc::new(AtomicBool::new(supports_v3));
        let granted_permissions = Arc::new(RwLock::new(SessionPermissions {
            allow_input: true,
            allow_file_transfer: capabilities.supports_file_transfer,
            allow_clipboard: capabilities.supports_clipboard,
            allow_audio: capabilities.supports_audio,
            allow_terminal: supports_v3,
        }));
        let virtual_display = Arc::new(RwLock::new(VirtualDisplayStatus::default()));
        let virtual_display_notice: Arc<RwLock<Option<String>>> = Arc::new(RwLock::new(None));

        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(256);
        let frames = Arc::new(FrameBufferSlot::new());
        let (cursor_tx, _cursor_rx) = watch::channel((true, CursorShape::Arrow));
        let chat_inbox: Arc<Mutex<VecDeque<SessionChatMessage>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let (chat_tx, _chat_rx) = watch::channel(0u64);
        let telemetry = Arc::new(RwLock::new(SessionTelemetry {
            route: Some(session.route_kind()),
            ..Default::default()
        }));
        let displays_arc = Arc::new(RwLock::new(displays.clone()));
        let running = Arc::new(AtomicBool::new(true));
        let disconnect_kind = Arc::new(RwLock::new(DisconnectKind::StillConnected));
        let recorder: Arc<Mutex<Option<(u32, Mp4VideoRecorder)>>> = Arc::new(Mutex::new(None));
        let audio_muted = Arc::new(AtomicBool::new(!req.enable_audio));
        let audio_volume = Arc::new(RwLock::new(1.0f32));
        let clipboard_enabled = Arc::new(AtomicBool::new(req.enable_clipboard));
        let clipboard_notice: Arc<RwLock<Option<String>>> = Arc::new(RwLock::new(None));
        let clipboard_vault = ClipboardFileVault::new();
        let clipboard_staging_root = create_session_clipboard_staging_dir();

        // Select initial display & codec
        let primary_display = displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| displays.first())
            .map(|d| d.id)
            .unwrap_or(1);
        let active_display = Arc::new(AtomicU32::new(primary_display));
        let viewer_refresh = Arc::new(AtomicU8::new(0));
        let local_codecs = supported_decode_codecs();
        let chosen_codec = req
            .preferred_codec
            .filter(|c| {
                capabilities.supported_video_codecs.contains(c) && local_codecs.contains(c)
            })
            .or_else(|| {
                local_codecs
                    .iter()
                    .copied()
                    .find(|c| capabilities.supported_video_codecs.contains(c))
            })
            .unwrap_or(VideoCodecKind::H264);
        let _ = ctrl_tx
            .send(ControlMessage::SelectDisplay {
                display_id: primary_display,
                preferred_codec: Some(chosen_codec),
                quality: QualityPreset::Auto,
            })
            .await;

        // 1. Control writer task
        let writer_running = running.clone();
        let writer_disc = disconnect_kind.clone();
        tokio::spawn(async move {
            while let Some(msg) = ctrl_rx.recv().await {
                let is_user_disc = matches!(msg, ControlMessage::Disconnect { .. });
                if write_framed(&mut ctrl_send, &msg, MAX_CONTROL_FRAME_BYTES)
                    .await
                    .is_err()
                {
                    if !is_user_disc {
                        mark_network_lost(&writer_disc);
                    }
                    break;
                }
                if is_user_disc {
                    break;
                }
            }
            writer_running.store(false, Ordering::Relaxed);
        });

        // 2. Clipboard bridge (optional: text, PNG images & cross-device files)
        let clipboard = Arc::new(Mutex::new(if req.enable_clipboard {
            ClipboardBridge::new()
                .ok()
                .map(|b| b.with_staging_root(clipboard_staging_root.clone()))
        } else {
            None
        }));

        // 2a. Accept incoming `BiStreamKind::ClipboardFile` streams so Host can pull files copied on Controller.
        let cb_accept_session = session.clone();
        let cb_accept_running = running.clone();
        let cb_accept_vault = clipboard_vault.clone();
        tokio::spawn(async move {
            while cb_accept_running.load(Ordering::Relaxed) {
                let Ok((kind, s_send, s_recv)) = cb_accept_session.accept_bi_stream().await else {
                    break;
                };
                if kind == BiStreamKind::ClipboardFile {
                    let vault = cb_accept_vault.clone();
                    tokio::spawn(async move {
                        let _ = serve_clipboard_file_stream(s_send, s_recv, vault).await;
                    });
                }
            }
        });

        let cb_running = running.clone();
        let cb_enabled = clipboard_enabled.clone();
        let cb_bridge = clipboard.clone();
        let cb_vault = clipboard_vault.clone();
        let cb_notice = clipboard_notice.clone();
        let cb_tx = ctrl_tx.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(400));
            while cb_running.load(Ordering::Relaxed) {
                tick.tick().await;
                if !cb_enabled.load(Ordering::Relaxed) {
                    continue;
                }
                let update = {
                    let mut guard = cb_bridge.lock();
                    guard.as_mut().and_then(|b| b.poll_local_update())
                };
                match update {
                    Some(LocalClipboardUpdate::Inline {
                        content_hash,
                        payload,
                    }) => {
                        let _ = cb_tx.try_send(ControlMessage::ClipboardSync {
                            content_hash,
                            payload,
                        });
                    }
                    Some(LocalClipboardUpdate::Files { paths }) => {
                        let vault = cb_vault.clone();
                        let outcome =
                            tokio::task::spawn_blocking(move || vault.index_local_paths(&paths))
                                .await
                                .unwrap_or(IndexClipboardOutcome::Empty);
                        match outcome {
                            IndexClipboardOutcome::Ready {
                                content_hash,
                                payload,
                                ..
                            } => {
                                if let entangle_proto::ClipboardPayload::FileOffer {
                                    ref root_names,
                                    ref entries,
                                    total_bytes,
                                    ..
                                } = payload
                                {
                                    let file_count = entries.iter().filter(|e| !e.is_dir).count();
                                    let summary = format_clipboard_offer_summary(
                                        root_names,
                                        file_count,
                                        total_bytes,
                                    );
                                    *cb_notice.write() =
                                        Some(format!("已共享剪贴板文件到远端：{summary}"));
                                }
                                if let Some(b) = cb_bridge.lock().as_mut() {
                                    b.remember_local_hash(content_hash);
                                }
                                let _ = cb_tx.try_send(ControlMessage::ClipboardSync {
                                    content_hash,
                                    payload,
                                });
                            }
                            IndexClipboardOutcome::SkippedLimit { reason } => {
                                *cb_notice.write() = Some(reason);
                            }
                            IndexClipboardOutcome::Empty => {}
                        }
                    }
                    None => {}
                }
            }
        });

        // 3. Control reader task
        let r_running = running.clone();
        let r_disc = disconnect_kind.clone();
        let r_displays = displays_arc.clone();
        let r_telemetry = telemetry.clone();
        let r_supports_term = supports_terminal.clone();
        let r_perms = granted_permissions.clone();
        let r_audio_muted = audio_muted.clone();
        let r_vdisp = virtual_display.clone();
        let r_vdisp_notice = virtual_display_notice.clone();
        let r_active_display = active_display.clone();
        let r_cb = clipboard.clone();
        let r_cb_enabled = clipboard_enabled.clone();
        let r_cb_notice = clipboard_notice.clone();
        let r_cb_session = session.clone();
        let r_cb_staging = clipboard_staging_root.clone();
        let r_cursor_tx = cursor_tx.clone();
        let r_chat_inbox = chat_inbox.clone();
        let r_chat_tx = chat_tx.clone();
        let r_cb_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));
        tokio::spawn(async move {
            let mut remote_closed = false;
            while r_running.load(Ordering::Relaxed) {
                let msg: ControlMessage =
                    match read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await {
                        Ok(m) => m,
                        Err(_) => break,
                    };
                match msg {
                    ControlMessage::DisplayList(list) => {
                        *r_displays.write() = list;
                    }
                    ControlMessage::CursorUpdate { visible, shape } => {
                        let _ = r_cursor_tx.send((visible, shape));
                    }
                    ControlMessage::ClipboardSync {
                        content_hash,
                        payload,
                    } => {
                        if let Some(prev) = r_cb_cancel.lock().take() {
                            prev.store(true, Ordering::Relaxed);
                        }
                        if r_cb_enabled.load(Ordering::Relaxed) {
                            match payload {
                                entangle_proto::ClipboardPayload::FileOffer {
                                    offer_id,
                                    root_names,
                                    entries,
                                    total_bytes,
                                } => {
                                    let should_fetch = {
                                        let guard = r_cb.lock();
                                        guard
                                            .as_ref()
                                            .is_some_and(|b| !b.has_seen_hash(content_hash))
                                    };
                                    if should_fetch {
                                        let file_count =
                                            entries.iter().filter(|e| !e.is_dir).count();
                                        let summary = format_clipboard_offer_summary(
                                            &root_names,
                                            file_count,
                                            total_bytes,
                                        );
                                        *r_cb_notice.write() = Some(format!(
                                            "正在同步远端剪贴板文件：{summary}..."
                                        ));
                                        let cancel = Arc::new(AtomicBool::new(false));
                                        *r_cb_cancel.lock() = Some(cancel.clone());
                                        let f_session = r_cb_session.clone();
                                        let f_stage = r_cb_staging.clone();
                                        let f_cb = r_cb.clone();
                                        let f_notice = r_cb_notice.clone();
                                        tokio::spawn(async move {
                                            match fetch_clipboard_file_offer(
                                                &f_session,
                                                &f_stage,
                                                offer_id,
                                                &root_names,
                                                &entries,
                                                total_bytes,
                                                cancel.clone(),
                                            )
                                            .await
                                            {
                                                Ok(staged_roots)
                                                    if !cancel.load(Ordering::Relaxed) =>
                                                {
                                                    let res = {
                                                        let mut guard = f_cb.lock();
                                                        guard.as_mut().map(|b| {
                                                            b.apply_remote_files(
                                                                content_hash,
                                                                &staged_roots,
                                                            )
                                                        })
                                                    };
                                                    match res {
                                                        Some(Ok(())) => {
                                                            *f_notice.write() = Some(format!(
                                                                "远端剪贴板文件已就绪：{summary}（可直接粘贴）"
                                                            ));
                                                        }
                                                        Some(Err(e)) => {
                                                            *f_notice.write() = Some(format!(
                                                                "写入本机文件剪贴板失败：{e}"
                                                            ));
                                                        }
                                                        None => {}
                                                    }
                                                }
                                                Ok(_) => {}
                                                Err(e) => {
                                                    if !cancel.load(Ordering::Relaxed) {
                                                        *f_notice.write() = Some(format!(
                                                            "同步远端剪贴板文件失败：{e}"
                                                        ));
                                                    }
                                                }
                                            }
                                        });
                                    }
                                }
                                other => {
                                    let mut guard = r_cb.lock();
                                    if let Some(b) = guard.as_mut() {
                                        let _ = b.apply_remote(content_hash, &other);
                                    }
                                }
                            }
                        }
                    }
                    ControlMessage::Disconnect { reason } => {
                        *r_disc.write() = DisconnectKind::RemoteClosed(reason);
                        remote_closed = true;
                        break;
                    }
                    ControlMessage::VideoFrameRate { target_fps } if supports_v2 => {
                        r_telemetry.write().target_fps = Some(target_fps);
                    }
                    ControlMessage::HostFeatureFlags {
                        supports_terminal: st,
                        ..
                    } => {
                        r_supports_term.store(st, Ordering::Relaxed);
                    }
                    ControlMessage::SessionPermissionsUpdate(perms) => {
                        *r_perms.write() = perms;
                        if !perms.allow_terminal {
                            r_supports_term.store(false, Ordering::Relaxed);
                        }
                        if !perms.allow_clipboard {
                            r_cb_enabled.store(false, Ordering::Relaxed);
                        }
                        if !perms.allow_audio {
                            r_audio_muted.store(true, Ordering::Relaxed);
                        }
                    }
                    ControlMessage::VirtualDisplayState {
                        supported,
                        active,
                        display_id,
                        reason,
                    } => {
                        let prev = r_vdisp.read().clone();
                        *r_vdisp.write() = VirtualDisplayStatus {
                            supported,
                            active,
                            display_id,
                            last_reason: reason.clone(),
                        };
                        if let Some(v_id) = display_id
                            && active
                            && prev.display_id != Some(v_id)
                        {
                            r_active_display.store(v_id, Ordering::Relaxed);
                        }
                        if let Some(msg) = reason {
                            *r_vdisp_notice.write() = Some(msg);
                        } else if active && !prev.active {
                            *r_vdisp_notice.write() = Some(
                                "已开启 macOS 独享虚拟屏（按视口分辨率/HiDPI 匹配，不打乱物理屏窗口）"
                                    .into(),
                            );
                        } else if !active && prev.active {
                            *r_vdisp_notice.write() =
                                Some("已关闭独享虚拟屏并切回物理显示器".into());
                        }
                    }
                    ControlMessage::ChatMessage(chat) => {
                        if let Some(clean) = chat.sanitized() {
                            {
                                let mut q = r_chat_inbox.lock();
                                if q.len() >= 128 {
                                    q.pop_front();
                                }
                                q.push_back(clean);
                            }
                            let next = r_chat_tx.borrow().wrapping_add(1);
                            let _ = r_chat_tx.send(next);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(prev) = r_cb_cancel.lock().take() {
                prev.store(true, Ordering::Relaxed);
            }
            if !remote_closed {
                mark_transport_closed(&r_disc, &r_cb_session);
            }
            r_running.store(false, Ordering::Relaxed);
        });

        // 4. Pipelined video receiver (async QUIC) -> dedicated blocking decode thread
        let (dec_tx, dec_rx) =
            flume::bounded::<(entangle_proto::VideoFrameHeader, Vec<u8>, Option<Instant>)>(4);

        let v_session = session.clone();
        let v_running = running.clone();
        let v_disc = disconnect_kind.clone();
        let v_viewer_refresh = viewer_refresh.clone();
        tokio::spawn(async move {
            while v_running.load(Ordering::Relaxed) {
                let Ok((hdr, payload)) = v_session.accept_video_frame().await else {
                    mark_network_lost(&v_disc);
                    break;
                };
                let queued_at = (v_viewer_refresh.load(Ordering::Relaxed) > 60
                    || tracing::enabled!(target: "entangle_video", tracing::Level::TRACE))
                .then(Instant::now);
                // Keep reference frames without stalling async input/audio tasks.
                if dec_tx.send_async((hdr, payload, queued_at)).await.is_err() {
                    break;
                }
            }
            v_running.store(false, Ordering::Relaxed);
        });

        let d_session = session.clone();
        let d_running = running.clone();
        let d_frames = frames.clone();
        let d_telemetry = telemetry.clone();
        let d_ctrl_tx = ctrl_tx.clone();
        let d_recorder = recorder.clone();
        let d_active_display = active_display.clone();
        tokio::task::spawn_blocking(move || {
            let mut decoders: HashMap<u32, (VideoCodecKind, Box<dyn entangle_media::VideoDecoder>)> =
                HashMap::new();
            let mut frames_in_window: u32 = 0;
            let mut bytes_in_window: u64 = 0;
            let mut window_start = Instant::now();
            let mut slow_frames = 0u32;
            let mut measured_frames = 0u32;
            let mut last_sent_health = None;
            let mut frame_budget = Duration::from_micros(16_667);

            while d_running.load(Ordering::Relaxed) {
                let elapsed = window_start.elapsed().as_secs_f32();
                if elapsed >= 1.0 {
                    let metrics = d_session.metrics();
                    {
                        let mut tel = d_telemetry.write();
                        tel.rtt_ms = metrics.rtt_ms;
                        tel.fps = frames_in_window as f32 / elapsed;
                        tel.rx_mbps = (bytes_in_window as f32 * 8.0) / (elapsed * 1_000_000.0);
                        tel.route = metrics.route;
                        let fps = tel.target_fps.unwrap_or(60).max(1);
                        frame_budget = Duration::from_micros(1_000_000 / u64::from(fps));
                    }
                    if supports_high_refresh {
                        let display = d_active_display.load(Ordering::Relaxed);
                        let hardware_decoding = decoders
                            .get(&display)
                            .is_some_and(|(_, dec)| dec.is_hardware());
                        let overloaded = measured_frames >= 6
                            && slow_frames.saturating_mul(5) >= measured_frames;
                        let health = (hardware_decoding, overloaded);
                        if last_sent_health != Some(health)
                            && d_ctrl_tx
                                .try_send(ControlMessage::ViewerVideoHealth {
                                    hardware_decoding,
                                    overloaded,
                                })
                                .is_ok()
                        {
                            last_sent_health = Some(health);
                        }
                    }
                    frames_in_window = 0;
                    bytes_in_window = 0;
                    slow_frames = 0;
                    measured_frames = 0;
                    window_start = Instant::now();
                }
                let (hdr, payload, queued_at) =
                    match dec_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(item) => item,
                        Err(flume::RecvTimeoutError::Timeout) => continue,
                        Err(flume::RecvTimeoutError::Disconnected) => break,
                    };
                let trace_decode_start =
                    tracing::enabled!(target: "entangle_video", tracing::Level::TRACE)
                        .then(Instant::now);
                bytes_in_window += payload.len() as u64;

                // Zero-reencode MP4 recording tap (directly muxes compressed H.264/H.265 packets)
                {
                    let mut rec_guard = d_recorder.lock();
                    if let Some((rec_disp_id, ref mut mp4)) = *rec_guard
                        && hdr.display_id == rec_disp_id
                    {
                        let _ = mp4.write_packet(
                            hdr.codec,
                            hdr.width,
                            hdr.height,
                            hdr.pts_us,
                            hdr.is_keyframe,
                            &payload,
                        );
                    }
                }

                let decoded_result = if hdr.codec == VideoCodecKind::LosslessRgba {
                    // Decode interleaved 4:4:4 still-frame refinement without resetting primary H.264/H.265 decoder
                    LosslessRgbaDecoder::decode_frame(
                        hdr.display_id,
                        hdr.frame_id,
                        hdr.width,
                        hdr.height,
                        &payload,
                    )
                    .map(Some)
                } else {
                    let need_init = decoders
                        .get(&hdr.display_id)
                        .is_none_or(|(c, _)| *c != hdr.codec);
                    if need_init {
                        match create_video_decoder(hdr.codec) {
                            Ok(dec) => {
                                let mut tel = d_telemetry.write();
                                tel.codec_label = dec.backend_name().to_string();
                                tel.is_hardware = dec.is_hardware();
                                decoders.insert(hdr.display_id, (hdr.codec, dec));
                            }
                            Err(e) => {
                                tracing::warn!("decoder init failed for {:?}: {e}", hdr.codec);
                                continue;
                            }
                        }
                    }

                    if let Some((_, dec)) = decoders.get_mut(&hdr.display_id) {
                        let res = dec.decode(
                            hdr.display_id,
                            hdr.frame_id,
                            hdr.width,
                            hdr.height,
                            &payload,
                        );
                        // If hardware H.264 decoder fails (e.g. unsupported profile or sandboxed XPC),
                        // fall back transparently to OpenH264 software decoder.
                        if res.is_err() && hdr.codec == VideoCodecKind::H264 && dec.is_hardware() {
                            if let Ok(mut sw) =
                                entangle_media::codec::openh264_codec::OpenH264Decoder::new()
                            {
                                let sw_res = sw.decode(
                                    hdr.display_id,
                                    hdr.frame_id,
                                    hdr.width,
                                    hdr.height,
                                    &payload,
                                );
                                {
                                    let mut tel = d_telemetry.write();
                                    tel.codec_label = sw.backend_name().to_string();
                                    tel.is_hardware = false;
                                }
                                *dec = Box::new(sw);
                                sw_res
                            } else {
                                res
                            }
                        } else {
                            res
                        }
                    } else {
                        Ok(None)
                    }
                };

                if let (Some(queued), Some(started)) = (queued_at, trace_decode_start) {
                    tracing::trace!(target: "entangle_video", display_id = hdr.display_id, frame_id = hdr.frame_id,
                        decode_queue_us = started.duration_since(queued).as_micros() as u64,
                        decode_us = started.elapsed().as_micros() as u64, "decoded desktop frame");
                }
                if let Some(queued) = queued_at
                    && hdr.display_id == d_active_display.load(Ordering::Relaxed)
                {
                    measured_frames += 1;
                    if queued.elapsed() >= frame_budget * 2 || decoded_result.is_err() {
                        slow_frames += 1;
                    }
                }
                match decoded_result {
                    Ok(Some(decoded)) => {
                        frames_in_window += 1;
                        let is_444 = matches!(
                            decoded.pixels,
                            FramePixels::Rgba(_) | FramePixels::Yuv444 { .. }
                        );
                        {
                            let mut tel = d_telemetry.write();
                            tel.frame_width = decoded.width;
                            tel.frame_height = decoded.height;
                            tel.chroma_444 = is_444;
                            if tel.codec_label.is_empty()
                                && hdr.codec == VideoCodecKind::LosslessRgba
                            {
                                tel.codec_label = "Lossless 4:4:4".into();
                            }
                        }
                        d_frames.publish(decoded);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let _ = d_ctrl_tx.try_send(ControlMessage::RequestKeyFrame {
                            display_id: hdr.display_id,
                        });
                    }
                }
            }
            if let Some((_, mut rec)) = d_recorder.lock().take() {
                let _ = rec.finish();
            }
            d_running.store(false, Ordering::Relaxed);
        });

        // 5. Audio receiver + jitter-buffered player task
        if req.enable_audio && capabilities.supports_audio {
            let a_session = session.clone();
            let a_running = running.clone();
            let a_muted = audio_muted.clone();
            let a_vol = audio_volume.clone();
            tokio::spawn(async move {
                let mut player = match AudioPlayer::start() {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::info!("audio playback unavailable: {e}");
                        return;
                    }
                };
                while a_running.load(Ordering::Relaxed) {
                    player.set_muted(a_muted.load(Ordering::Relaxed));
                    player.set_volume(*a_vol.read());
                    match a_session.recv_audio_datagram().await {
                        Ok(pkt) => {
                            let _ = player.push_datagram(&pkt);
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        Ok(Self {
            session,
            session_uid,
            session_mode: SessionMode::Desktop,
            host_device_id: DeviceId(host_device_id),
            host_name,
            host_os,
            capabilities,
            connect_request: req,
            displays: displays_arc,
            ctrl_tx,
            system_sas: None,
            supports_v2,
            supports_high_refresh,
            supports_terminal,
            supports_support_tools: supports_v4,
            supports_gestures: supports_v5,
            granted_permissions,
            virtual_display,
            virtual_display_notice,
            viewer_refresh,
            active_display,
            frames,
            cursor_tx,
            chat_inbox,
            chat_tx,
            next_chat_id: Arc::new(AtomicU64::new(1)),
            telemetry,
            audio_muted,
            audio_volume,
            clipboard_enabled,
            clipboard_notice,
            running,
            disconnect_kind,
            recorder,
            next_transfer_id: Arc::new(AtomicU64::new(1)),
        })
    }

    pub fn session_uid(&self) -> u64 {
        self.session_uid
    }

    pub fn session_mode(&self) -> SessionMode {
        self.session_mode
    }

    pub fn is_headless(&self) -> bool {
        self.session_mode == SessionMode::Headless
    }

    pub fn supports_terminal(&self) -> bool {
        !self.is_system_service_only() && self.supports_terminal.load(Ordering::Relaxed)
    }

    pub fn supports_support_tools(&self) -> bool {
        !self.is_system_service_only() && self.supports_support_tools
    }

    /// Fine-grained capabilities granted by the remote Host for this session.
    pub fn granted_permissions(&self) -> SessionPermissions {
        *self.granted_permissions.read()
    }

    pub fn chat_subscription(&self) -> watch::Receiver<u64> {
        self.chat_tx.subscribe()
    }

    pub fn drain_incoming_chat(&self) -> Vec<SessionChatMessage> {
        self.chat_inbox.lock().drain(..).collect()
    }

    /// Send an in-session quick chat / link bubble message to the remote Host.
    pub fn send_chat_message(
        &self,
        sender_name: String,
        text: String,
    ) -> Result<SessionChatMessage, String> {
        if !self.supports_support_tools() {
            return Err("被控端版本较旧，暂不支持会话聊天".into());
        }
        let sent_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let id = self.next_chat_id.fetch_add(1, Ordering::Relaxed);
        let msg = SessionChatMessage {
            id,
            sender_name,
            text,
            sent_at_unix_ms,
        }
        .sanitized()
        .ok_or_else(|| "消息内容不能为空".to_string())?;
        self.ctrl_tx
            .try_send(ControlMessage::ChatMessage(msg.clone()))
            .map_err(|_| "控制通道繁忙或已断开，发送失败".to_string())?;
        Ok(msg)
    }

    /// Send an auto-fading screen annotation stroke or clear command to the remote Host.
    pub fn send_annotation(&self, command: AnnotationCommand) {
        if !self.supports_support_tools() || self.is_headless() {
            return;
        }
        if let Some(clean) = command.sanitized() {
            let _ = self.ctrl_tx.try_send(ControlMessage::ScreenAnnotation(clean));
        }
    }

    pub fn virtual_display_status(&self) -> VirtualDisplayStatus {
        self.virtual_display.read().clone()
    }

    pub fn take_virtual_display_notice(&self) -> Option<String> {
        self.virtual_display_notice.write().take()
    }

    pub fn set_exclusive_virtual_display(
        &self,
        enabled: bool,
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
    ) {
        if !self.is_system_service_only() && !self.is_headless() {
            let _ = self
                .ctrl_tx
                .try_send(ControlMessage::SetExclusiveVirtualDisplay {
                    enabled,
                    physical_width,
                    physical_height,
                    scale_factor,
                });
        }
    }

    pub async fn open_terminal(
        &self,
        cols: u16,
        rows: u16,
        shell: Option<String>,
        cwd: Option<String>,
    ) -> Result<(TerminalStreamHandle, mpsc::UnboundedReceiver<TerminalEvent>), CoreError> {
        self.require_utility()?;
        if !self.supports_terminal() {
            return Err(CoreError::AuthRejected(
                "对端未开启或不支持轻量远程终端".into(),
            ));
        }
        open_terminal_stream(&self.session, cols, rows, shell, cwd).await
    }

    pub fn is_connected(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn is_system_service_only(&self) -> bool {
        self.system_sas.is_some()
    }

    pub fn system_sas_status(&self) -> Option<SystemSasStatus> {
        self.system_sas.as_ref().map(SystemSasClient::status)
    }

    pub fn console_status(&self) -> Option<ConsoleSessionStatus> {
        self.system_sas
            .as_ref()
            .and_then(SystemSasClient::console_status)
    }

    pub fn is_system_service_streaming(&self) -> bool {
        self.console_status()
            .is_some_and(|s| s.desktop_streaming)
    }

    pub fn request_system_sas(&self) {
        if self.is_connected()
            && let Some(sas) = &self.system_sas
        {
            sas.request();
        }
    }

    fn require_desktop(&self) -> Result<(), CoreError> {
        if self.is_system_service_only() || self.is_headless() {
            return Err(CoreError::DesktopUnavailable);
        }
        Ok(())
    }

    fn require_utility(&self) -> Result<(), CoreError> {
        if self.is_system_service_only() {
            return Err(CoreError::DesktopUnavailable);
        }
        Ok(())
    }

    pub fn disconnect_kind(&self) -> DisconnectKind {
        let kind = self.disconnect_kind.read().clone();
        match kind {
            DisconnectKind::UserClosed | DisconnectKind::RemoteClosed(_) => kind,
            DisconnectKind::StillConnected | DisconnectKind::NetworkLost => {
                if let Some(reason) = self.session.remote_close_reason() {
                    DisconnectKind::RemoteClosed(reason)
                } else {
                    kind
                }
            }
        }
    }

    pub fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.read().clone()
    }

    pub fn latest_frame(&self) -> Option<Arc<DecodedFrame>> {
        self.frames.latest()
    }

    pub fn latest_frame_for_display(&self, display_id: u32) -> Option<Arc<DecodedFrame>> {
        self.frames.latest_for_display(display_id)
    }

    pub fn set_privacy_mode(&self, blank_screen: bool, block_local_input: bool) {
        let _ = self.ctrl_tx.try_send(ControlMessage::PrivacyModeUpdate {
            blank_screen,
            block_local_input,
        });
    }

    pub fn subscribe_displays(&self, display_ids: Vec<u32>) {
        let _ = self
            .ctrl_tx
            .try_send(ControlMessage::SubscribeDisplays { display_ids });
    }

    /// Start zero-reencode MP4 recording of incoming H.264/H.265 packets for `display_id`.
    pub fn start_recording(&self, display_id: u32, path: PathBuf) -> Result<(), CoreError> {
        self.require_desktop()?;
        let rec = Mp4VideoRecorder::create(path)?;
        *self.recorder.lock() = Some((display_id, rec));
        self.request_keyframe(display_id);
        Ok(())
    }

    /// Stop and finalize any active MP4 recording, returning `(path, frame_count)`.
    pub fn stop_recording(&self) -> Result<Option<(PathBuf, usize)>, CoreError> {
        let maybe = self.recorder.lock().take();
        if let Some((_, mut rec)) = maybe {
            let path = rec.path().to_path_buf();
            let frames = rec.finish()?;
            Ok(Some((path, frames)))
        } else {
            Ok(None)
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recorder.lock().is_some()
    }

    pub fn frame_subscription(&self) -> watch::Receiver<u64> {
        self.frames.subscribe()
    }

    pub fn remote_cursor(&self) -> (bool, CursorShape) {
        *self.cursor_tx.borrow()
    }

    pub fn cursor_subscription(&self) -> watch::Receiver<(bool, CursorShape)> {
        self.cursor_tx.subscribe()
    }

    pub fn telemetry(&self) -> SessionTelemetry {
        self.telemetry.read().clone()
    }

    pub fn supports_high_refresh(&self) -> bool {
        self.supports_high_refresh
    }

    pub fn supports_fps_cap(&self) -> bool {
        self.supports_v2
    }

    pub fn supports_gestures(&self) -> bool {
        self.supports_gestures
    }

    pub fn set_viewer_refresh_rate(&self, max_fps: u8) {
        let clamped = max_fps.clamp(5, 120);
        if self.supports_v2
            && self.viewer_refresh.load(Ordering::Relaxed) != clamped
            && self
                .ctrl_tx
                .try_send(ControlMessage::ViewerRefreshRate { max_fps: clamped })
                .is_ok()
        {
            self.viewer_refresh.store(clamped, Ordering::Relaxed);
        }
    }

    pub fn send_input(&self, event: InputEvent) {
        if self.is_system_service_only() {
            if !self
                .console_status()
                .is_some_and(|s| s.desktop_streaming && s.input_allowed)
            {
                return;
            }
        } else if !self.granted_permissions().allow_input {
            return;
        }
        if self.supports_gestures {
            let _ = self.ctrl_tx.try_send(ControlMessage::Input(event));
        } else {
            for fallback in downgrade_input_for_legacy_peer(event) {
                let _ = self.ctrl_tx.try_send(ControlMessage::Input(fallback));
            }
        }
    }

    pub fn select_display(
        &self,
        display_id: u32,
        preferred_codec: Option<VideoCodecKind>,
        quality: QualityPreset,
    ) {
        if self
            .ctrl_tx
            .try_send(ControlMessage::SelectDisplay {
                display_id,
                preferred_codec,
                quality,
            })
            .is_ok()
        {
            self.active_display.store(display_id, Ordering::Relaxed);
        }
    }

    pub fn request_keyframe(&self, display_id: u32) {
        let _ = self
            .ctrl_tx
            .try_send(ControlMessage::RequestKeyFrame { display_id });
    }

    pub fn update_viewport(
        &self,
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
        adapt_mode: ResolutionAdaptMode,
    ) {
        let _ = self.ctrl_tx.try_send(ControlMessage::ViewportUpdate {
            physical_width,
            physical_height,
            scale_factor,
            adapt_mode,
        });
    }

    pub fn set_chroma_mode(&self, mode: ChromaMode) {
        let _ = self
            .ctrl_tx
            .try_send(ControlMessage::ChromaModeUpdate { mode });
    }

    pub fn set_audio_muted(&self, muted: bool) {
        self.audio_muted.store(muted, Ordering::Relaxed);
        let _ = self
            .ctrl_tx
            .try_send(ControlMessage::AudioControl { enabled: !muted });
    }

    pub fn set_audio_volume(&self, volume: f32) {
        *self.audio_volume.write() = volume.clamp(0.0, 1.5);
    }

    pub fn set_clipboard_enabled(&self, enabled: bool) {
        self.clipboard_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Take the latest pending file-clipboard sync status message (if any) for UI toast display.
    pub fn take_clipboard_notice(&self) -> Option<String> {
        self.clipboard_notice.write().take()
    }

    pub async fn file_control(
        &self,
        req: FileControlRequest,
    ) -> Result<FileControlResponse, CoreError> {
        self.require_utility()?;
        Ok(request_file_control(&self.session, req).await?)
    }

    /// Recursively enumerate a remote directory via `FileControlRequest::ListDir`.
    /// Returns `(relative_dirs, Vec<(remote_full_path, relative_posix_path, size)>)`.
    pub async fn collect_remote_files_recursive(
        &self,
        remote_root: &str,
    ) -> Result<RemoteWalkResult, CoreError> {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back((remote_root.to_string(), String::new()));

        while let Some((cur_remote, cur_rel)) = queue.pop_front() {
            match self
                .file_control(FileControlRequest::ListDir {
                    path: cur_remote.clone(),
                })
                .await?
            {
                FileControlResponse::DirEntries { entries, .. } => {
                    for entry in entries {
                        let rel = if cur_rel.is_empty() {
                            entry.name.clone()
                        } else {
                            format!("{cur_rel}/{}", entry.name)
                        };
                        if entry.is_dir {
                            dirs.push(rel.clone());
                            queue.push_back((entry.path, rel));
                        } else {
                            files.push((entry.path, rel, entry.size));
                        }
                    }
                }
                FileControlResponse::Error(e) => {
                    tracing::warn!("skipping remote dir {cur_remote}: {e}");
                }
                _ => {}
            }
        }
        Ok((dirs, files))
    }

    pub fn next_transfer_id(&self) -> u64 {
        self.next_transfer_id.fetch_add(1, Ordering::Relaxed)
    }

    pub async fn upload_file(
        &self,
        transfer_id: u64,
        local_path: PathBuf,
        remote_path: String,
        cancel: Arc<AtomicBool>,
        progress_tx: Option<mpsc::Sender<TransferProgress>>,
    ) -> Result<(), CoreError> {
        self.require_utility()?;
        client_upload_file(
            &self.session,
            transfer_id,
            &local_path,
            remote_path,
            cancel,
            progress_tx,
        )
        .await?;
        Ok(())
    }

    pub async fn download_file(
        &self,
        transfer_id: u64,
        remote_path: String,
        local_path: &Path,
        cancel: Arc<AtomicBool>,
        progress_tx: Option<mpsc::Sender<TransferProgress>>,
    ) -> Result<(), CoreError> {
        self.require_utility()?;
        client_download_file(
            &self.session,
            transfer_id,
            remote_path,
            local_path,
            cancel,
            progress_tx,
        )
        .await?;
        Ok(())
    }

    pub fn disconnect(&self) {
        let _ = self.stop_recording();
        *self.disconnect_kind.write() = DisconnectKind::UserClosed;
        self.running.store(false, Ordering::Relaxed);
        let _ = self.ctrl_tx.try_send(ControlMessage::Disconnect {
            reason: "用户主动断开".into(),
        });
        self.session.close("disconnect");
    }
}

pub(crate) fn mark_network_lost(slot: &RwLock<DisconnectKind>) {
    let mut guard = slot.write();
    if *guard == DisconnectKind::StillConnected {
        *guard = DisconnectKind::NetworkLost;
    }
}

pub(crate) fn mark_transport_closed(slot: &RwLock<DisconnectKind>, session: &TransportSession) {
    let mut guard = slot.write();
    if let Some(reason) = session.remote_close_reason() {
        if matches!(
            *guard,
            DisconnectKind::StillConnected | DisconnectKind::NetworkLost
        ) {
            *guard = DisconnectKind::RemoteClosed(reason);
        }
    } else if *guard == DisconnectKind::StillConnected {
        *guard = DisconnectKind::NetworkLost;
    }
}

fn parse_peer_protocol_version(reason: &str) -> Option<u16> {
    let idx = reason.find("本机 v")?;
    let rest = &reason[idx + "本机 v".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok()
}

fn next_fallback_protocol_version(current: u16, hinted: Option<u16>) -> u16 {
    if let Some(h) = hinted
        && h < current
        && h >= LEGACY_PROTOCOL_VERSION
    {
        return h;
    }
    if current > PROTOCOL_V4 {
        PROTOCOL_V4
    } else if current > PROTOCOL_V3 {
        PROTOCOL_V3
    } else if current > PROTOCOL_V2 {
        PROTOCOL_V2
    } else {
        LEGACY_PROTOCOL_VERSION
    }
}

/// Downgrade protocol v5 gesture / smooth-scroll input events when connected to a legacy (≤v4) host
/// so postcard deserialization on the peer never encounters an unknown enum discriminant.
fn downgrade_input_for_legacy_peer(event: InputEvent) -> Vec<InputEvent> {
    match event {
        InputEvent::SmoothScroll { dx, dy, unit, .. } => {
            let (ldx, ldy) = match unit {
                ScrollUnit::Line => (dx * 3.0, dy * 3.0),
                ScrollUnit::Pixel => (dx / 18.0, dy / 18.0),
            };
            if ldx.abs() > 0.01 || ldy.abs() > 0.01 {
                vec![InputEvent::MouseWheel { dx: ldx, dy: ldy }]
            } else {
                Vec::new()
            }
        }
        InputEvent::NavigateGesture {
            display_id,
            nx,
            ny,
            direction,
        } => {
            let button = match direction {
                NavigationGesture::Back => MouseButton::Back,
                NavigationGesture::Forward => MouseButton::Forward,
            };
            vec![
                InputEvent::MouseButton {
                    display_id,
                    nx,
                    ny,
                    button,
                    pressed: true,
                },
                InputEvent::MouseButton {
                    display_id,
                    nx,
                    ny,
                    button,
                    pressed: false,
                },
            ]
        }
        InputEvent::PinchGesture { .. } | InputEvent::SmartMagnify { .. } => Vec::new(),
        other => vec![other],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use entangle_identity::ConfigStore;
    use entangle_media::MockScreenCapturer;

    use crate::HostServiceHandle;

    #[tokio::test]
    async fn end_to_end_host_client_pin_auth_video_and_file_listing() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.preferred_codec = VideoCodecKind::H264;
        let host_id = host_cfg.identity().unwrap();

        let host_transport = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_transport.local_addr();

        let capturer = Arc::new(MockScreenCapturer::new(320, 240));
        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );
        let pin = host.current_pin();

        // Client endpoint
        let client_id = DeviceIdentity::generate();
        let client_transport = QuicTransport::bind_addr(
            client_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        // 1. Wrong PIN must be rejected
        let bad = ClientSessionHandle::connect(
            &client_transport,
            &client_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: Some("999999".into()),
                request_trust: false,
                device_name: "Test Controller".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await;
        if pin != "999999" {
            assert!(bad.is_err(), "wrong PIN should be rejected");
        }

        // 2. Valid PIN succeeds, streams decoded video frames, and serves file control!
        let client = ClientSessionHandle::connect(
            &client_transport,
            &client_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: Some(pin),
                request_trust: true,
                device_name: "Test Controller".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .unwrap();

        assert_eq!(client.displays().len(), 2);
        assert!(client.supports_high_refresh());
        client.set_viewer_refresh_rate(120);

        // Wait for at least one decoded video frame
        let mut rx = client.frame_subscription();
        tokio::time::timeout(Duration::from_secs(5), async {
            while *rx.borrow() == 0 {
                rx.changed().await.unwrap();
            }
        })
        .await
        .expect("should receive decoded video frame within 5s");

        let frame = client.latest_frame().expect("frame present");
        assert_eq!(frame.width, 320);
        assert_eq!(frame.height, 240);
        assert!(client.telemetry().target_fps.is_none_or(|fps| fps <= 60));

        // Lowering max FPS cap to 15 should take effect promptly on the host and report back
        client.set_viewer_refresh_rate(15);
        tokio::time::timeout(Duration::from_secs(3), async {
            while client.telemetry().target_fps != Some(15) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("host should honor controller max FPS cap of 15");

        client.set_viewer_refresh_rate(60);
        tokio::time::timeout(Duration::from_secs(3), async {
            while client.telemetry().target_fps != Some(60) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("host should restore FPS cap to 60");

        // Verify remote file listing over multiplexed FileControl stream
        let roots = client
            .file_control(FileControlRequest::ListRoots)
            .await
            .unwrap();
        assert!(matches!(roots, FileControlResponse::Roots(list) if !list.is_empty()));

        client.disconnect();
    }

    #[tokio::test]
    async fn desktop_controller_retries_legacy_protocol_before_authenticating() {
        let host_identity = DeviceIdentity::generate();
        let expected_device_id = host_identity.device_id().clone();
        let client_identity = DeviceIdentity::generate();
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let server = QuicTransport::bind_addr(host_identity, loopback).unwrap();
        let client = QuicTransport::bind_addr(client_identity.clone(), loopback).unwrap();
        let addr = server.local_addr();
        let server_task = tokio::spawn(async move {
            for expected in [
                PROTOCOL_VERSION,
                PROTOCOL_V4,
                PROTOCOL_V3,
                PROTOCOL_V2,
                LEGACY_PROTOCOL_VERSION,
            ] {
                let session = server.accept().await.unwrap();
                let (kind, mut tx, mut rx) = session.accept_bi_stream().await.unwrap();
                assert_eq!(kind, BiStreamKind::Control);
                let hello: ControlMessage =
                    read_framed(&mut rx, MAX_CONTROL_FRAME_BYTES).await.unwrap();
                assert!(
                    matches!(hello, ControlMessage::AuthHello { protocol_version, .. } if protocol_version == expected)
                );
                if expected == LEGACY_PROTOCOL_VERSION {
                    write_framed(
                        &mut tx,
                        &ControlMessage::AuthResult {
                            accepted: false,
                            reason: Some("legacy control stream reached".into()),
                            capabilities: None,
                            displays: vec![],
                        },
                        MAX_CONTROL_FRAME_BYTES,
                    )
                    .await
                    .unwrap();
                    tx.finish().unwrap();
                    let _ = tx.stopped().await;
                }
            }
        });
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            ClientSessionHandle::connect(
                &client,
                &client_identity,
                ConnectRequest {
                    locator: EndpointLocator::LanDirect {
                        addr,
                        expected_device_id: Some(expected_device_id),
                    },
                    pin_or_password: None,
                    request_trust: false,
                    device_name: "Test Controller".into(),
                    preferred_codec: None,
                    enable_audio: false,
                    enable_clipboard: false,
                    session_mode: SessionMode::Desktop,
                },
            ),
        )
        .await
        .unwrap();
        assert!(
            matches!(result, Err(CoreError::AuthRejected(reason)) if reason == "legacy control stream reached")
        );
        server_task.await.unwrap();
    }

    struct CountingCapturer {
        capture_calls: Arc<std::sync::atomic::AtomicUsize>,
        stream_calls: Arc<std::sync::atomic::AtomicUsize>,
        virtual_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl entangle_media::ScreenCapturer for CountingCapturer {
        fn list_displays(&self) -> Result<Vec<DisplayInfo>, entangle_media::MediaError> {
            Ok(vec![])
        }

        fn capture_frame(
            &self,
            _display_id: u32,
            _pts_us: u64,
        ) -> Result<entangle_media::CapturedFrame, entangle_media::MediaError> {
            self.capture_calls.fetch_add(1, Ordering::SeqCst);
            Err(entangle_media::MediaError::Capture(
                "should never capture in headless mode".into(),
            ))
        }

        fn open_desktop_stream(
            &self,
            _display_id: u32,
            _max_fps: u8,
        ) -> Result<Option<Box<dyn entangle_media::CaptureStream>>, entangle_media::MediaError> {
            self.stream_calls.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }

        fn create_virtual_display(
            &self,
        ) -> Result<Option<entangle_media::VirtualDisplayGuard>, entangle_media::MediaError> {
            self.virtual_calls.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    #[tokio::test]
    async fn headless_session_skips_capture_and_runs_files_and_terminal() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.allow_remote_terminal = true;
        let host_id = host_cfg.identity().unwrap();

        let host_transport = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_transport.local_addr();

        let capture_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stream_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let virtual_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let capturer = Arc::new(CountingCapturer {
            capture_calls: capture_calls.clone(),
            stream_calls: stream_calls.clone(),
            virtual_calls: virtual_calls.clone(),
        });

        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );
        let pin = host.current_pin();

        let client_id = DeviceIdentity::generate();
        let client_transport = QuicTransport::bind_addr(
            client_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        let client = ClientSessionHandle::connect(
            &client_transport,
            &client_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: Some(pin),
                request_trust: false,
                device_name: "Headless Controller".into(),
                preferred_codec: None,
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Headless,
            },
        )
        .await
        .unwrap();

        assert!(client.is_headless());
        assert!(client.supports_terminal());
        assert!(client.latest_frame().is_none());

        // 1. File listing + upload works in headless mode
        let roots = client
            .file_control(FileControlRequest::ListRoots)
            .await
            .unwrap();
        assert!(matches!(roots, FileControlResponse::Roots(list) if !list.is_empty()));

        // 2. Remote terminal executes command and resizes over BiStreamKind::Terminal
        let test_shell = if cfg!(unix) {
            Some("/bin/sh".to_string())
        } else {
            None
        };
        let (term_handle, mut term_rx) = client
            .open_terminal(
                80,
                24,
                test_shell,
                Some(host_dir.path().to_string_lossy().into_owned()),
            )
            .await
            .unwrap();
        let ready = tokio::time::timeout(Duration::from_secs(5), term_rx.recv())
            .await
            .expect("terminal ready timeout")
            .expect("terminal event");
        assert!(matches!(ready, TerminalEvent::Ready { .. }));

        term_handle.resize(100, 30);
        term_handle.send_input(b"echo ENTANGLE_PTY_OK\rexit\r".to_vec());

        let mut collected = Vec::new();
        let saw_exit = tokio::time::timeout(Duration::from_secs(8), async {
            while let Some(ev) = term_rx.recv().await {
                match ev {
                    TerminalEvent::Output(bytes) => collected.extend_from_slice(&bytes),
                    TerminalEvent::Exited { .. } | TerminalEvent::Closed => return true,
                    TerminalEvent::Error(e) => panic!("unexpected terminal error: {e}"),
                    TerminalEvent::Ready { .. } => {}
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        let text = String::from_utf8_lossy(&collected);
        assert!(
            text.contains("ENTANGLE_PTY_OK"),
            "expected marker in PTY output, got: {text:?}"
        );
        assert!(saw_exit, "expected shell exit event");

        // 3. Zero capture/stream/virtual-display calls happened on host!
        assert_eq!(capture_calls.load(Ordering::SeqCst), 0);
        assert_eq!(stream_calls.load(Ordering::SeqCst), 0);
        assert_eq!(virtual_calls.load(Ordering::SeqCst), 0);

        // 4. Disabling allow_remote_terminal rejects subsequent terminal opens
        host.update_config(|c| c.allow_remote_terminal = false);
        let (_h2, mut rx2) = client.open_terminal(80, 24, None, None).await.unwrap();
        let err_ev = tokio::time::timeout(Duration::from_secs(5), rx2.recv())
            .await
            .expect("error timeout")
            .expect("error event");
        assert!(matches!(err_ev, TerminalEvent::Error(msg) if msg.contains("禁用")));

        client.disconnect();
    }

    struct MockVirtualState {
        display_id: u32,
        active: bool,
        params: entangle_media::VirtualDisplayParams,
        create_calls: usize,
        reconfigure_calls: usize,
        drop_calls: usize,
    }

    struct MockVirtualBackend {
        state: Arc<parking_lot::Mutex<MockVirtualState>>,
    }

    impl entangle_media::VirtualDisplayBackend for MockVirtualBackend {
        fn display_id(&self) -> u32 {
            self.state.lock().display_id
        }

        fn params(&self) -> entangle_media::VirtualDisplayParams {
            self.state.lock().params
        }

        fn reconfigure(
            &mut self,
            spec: entangle_media::VirtualDisplaySpec,
        ) -> Result<bool, entangle_media::MediaError> {
            let next = entangle_media::compute_virtual_display_params(spec);
            let mut st = self.state.lock();
            if next.mode_width.abs_diff(st.params.mode_width) <= 4
                && next.mode_height.abs_diff(st.params.mode_height) <= 4
                && next.hidpi == st.params.hidpi
            {
                return Ok(false);
            }
            st.params = next;
            st.reconfigure_calls += 1;
            Ok(true)
        }
    }

    impl Drop for MockVirtualBackend {
        fn drop(&mut self) {
            let mut st = self.state.lock();
            st.active = false;
            st.drop_calls += 1;
        }
    }

    struct PhysicalPlusVirtualCapturer {
        vstate: Arc<parking_lot::Mutex<MockVirtualState>>,
    }

    impl entangle_media::ScreenCapturer for PhysicalPlusVirtualCapturer {
        fn list_displays(&self) -> Result<Vec<DisplayInfo>, entangle_media::MediaError> {
            let mut list = vec![DisplayInfo {
                id: 1,
                name: "Physical Display".into(),
                is_primary: true,
                origin_x: 0,
                origin_y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
            }];
            let st = self.vstate.lock();
            if st.active {
                list.push(DisplayInfo {
                    id: st.display_id,
                    name: "Entangle Virtual Display".into(),
                    is_primary: false,
                    origin_x: 1920,
                    origin_y: 0,
                    width: st.params.pixel_width,
                    height: st.params.pixel_height,
                    scale_factor: if st.params.hidpi { 2.0 } else { 1.0 },
                });
            }
            Ok(list)
        }

        fn capture_frame(
            &self,
            display_id: u32,
            pts_us: u64,
        ) -> Result<entangle_media::CapturedFrame, entangle_media::MediaError> {
            let (w, h) = {
                let st = self.vstate.lock();
                if st.active && display_id == st.display_id {
                    (320, 200)
                } else {
                    (320, 180)
                }
            };
            Ok(entangle_media::CapturedFrame {
                display_id,
                width: w,
                height: h,
                pts_us,
                rgba: vec![96u8; (w * h * 4) as usize],
            })
        }

        fn supports_virtual_display(&self) -> bool {
            true
        }

        fn create_virtual_display_with_spec(
            &self,
            spec: entangle_media::VirtualDisplaySpec,
        ) -> Result<Option<entangle_media::VirtualDisplayGuard>, entangle_media::MediaError> {
            let params = entangle_media::compute_virtual_display_params(spec);
            {
                let mut st = self.vstate.lock();
                st.active = true;
                st.params = params;
                st.create_calls += 1;
            }
            Ok(Some(entangle_media::VirtualDisplayGuard::from_backend(
                Box::new(MockVirtualBackend {
                    state: self.vstate.clone(),
                }),
            )))
        }
    }

    #[tokio::test]
    async fn exclusive_virtual_display_creates_reconfigures_inplace_and_cleans_up() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.allow_virtual_display = true;
        host_cfg.preferred_codec = VideoCodecKind::H264;
        let host_id = host_cfg.identity().unwrap();

        let host_transport = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_transport.local_addr();

        let vstate = Arc::new(parking_lot::Mutex::new(MockVirtualState {
            display_id: 99,
            active: false,
            params: entangle_media::compute_virtual_display_params(
                entangle_media::VirtualDisplaySpec::default(),
            ),
            create_calls: 0,
            reconfigure_calls: 0,
            drop_calls: 0,
        }));
        let capturer = Arc::new(PhysicalPlusVirtualCapturer {
            vstate: vstate.clone(),
        });
        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );
        let pin = host.current_pin();

        let client_id = DeviceIdentity::generate();
        let client_transport = QuicTransport::bind_addr(
            client_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let client = ClientSessionHandle::connect(
            &client_transport,
            &client_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: Some(pin),
                request_trust: false,
                device_name: "Retina MacBook".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .unwrap();

        // 1. Wait for initial capability announcement
        tokio::time::timeout(Duration::from_secs(3), async {
            while !client.virtual_display_status().supported {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("host should advertise virtual display support");
        assert!(!client.virtual_display_status().active);

        // 2. Enable exclusive virtual display at Retina 2560x1600 @ 2.0x
        client.set_exclusive_virtual_display(true, 2560, 1600, 2.0);
        tokio::time::timeout(Duration::from_secs(3), async {
            while !client.virtual_display_status().active {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("exclusive virtual display should activate");
        assert_eq!(client.virtual_display_status().display_id, Some(99));
        assert_eq!(vstate.lock().create_calls, 1);
        assert!(
            client
                .displays()
                .iter()
                .any(|d| d.id == 99 && d.width == 2560 && d.height == 1600 && (d.scale_factor - 2.0).abs() < 0.01)
        );

        // 3. Resize controller viewport -> reconfigures IN-PLACE without recreating virtual display
        client.update_viewport(3024, 1964, 2.0, ResolutionAdaptMode::ViewportScale);
        tokio::time::timeout(Duration::from_secs(3), async {
            while vstate.lock().reconfigure_calls == 0 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("viewport resize should reconfigure virtual display in-place");
        assert_eq!(vstate.lock().create_calls, 1);
        assert_eq!(vstate.lock().reconfigure_calls, 1);
        assert_eq!(vstate.lock().drop_calls, 0);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !client
                .displays()
                .iter()
                .any(|d| d.id == 99 && d.width == 3024 && d.height == 1964)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("updated DisplayList should reflect reconfigured virtual display");

        // 4. Disable exclusive virtual display -> drops guard cleanly & returns to physical display
        client.set_exclusive_virtual_display(false, 0, 0, 1.0);
        tokio::time::timeout(Duration::from_secs(3), async {
            while client.virtual_display_status().active {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("exclusive virtual display should deactivate");
        assert_eq!(vstate.lock().drop_calls, 1);
        assert!(client.displays().iter().all(|d| d.id != 99));

        // 5. Host disables allow_virtual_display -> subsequent enable is rejected
        host.update_config(|c| c.allow_virtual_display = false);
        client.set_exclusive_virtual_display(true, 1920, 1080, 1.0);
        tokio::time::timeout(Duration::from_secs(3), async {
            while client.virtual_display_status().supported {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("host should report virtual display disabled");
        assert!(!client.virtual_display_status().active);
        assert_eq!(vstate.lock().create_calls, 1);

        client.disconnect();
    }

    #[tokio::test]
    async fn end_to_end_support_chat_and_screen_annotations() {
        use entangle_proto::{
            AnnotationShape, AnnotationStroke, DEFAULT_ANNOTATION_COLOR_RGBA,
            DEFAULT_ANNOTATION_FADE_MS, DEFAULT_ANNOTATION_HOLD_MS, NormalizedPoint,
        };

        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.device_name = "Host Workstation".into();
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.lan_web_enabled = false;
        host_cfg.allow_screen_annotation = true;
        let host_id = host_cfg.identity().unwrap();

        let host_transport =
            QuicTransport::bind_addr(host_id, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .unwrap();
        let host_addr = host_transport.local_addr();
        let capturer = Arc::new(MockScreenCapturer::new(640, 360));
        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );
        let pin = host.current_pin();
        let mut host_events = host.subscribe();

        let ctrl_id = DeviceIdentity::generate();
        let ctrl_transport = QuicTransport::bind_addr(
            ctrl_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        let client = ClientSessionHandle::connect(
            &ctrl_transport,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: None,
                },
                pin_or_password: Some(pin),
                request_trust: false,
                device_name: "Support Engineer".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .expect("connect should succeed");

        assert!(client.supports_support_tools());

        // 1. Controller -> Host quick chat with link (also wakes host post-auth mode detection)
        let sent = client
            .send_chat_message(
                "Support Engineer".into(),
                "请点击 https://example.com/patch 进行修复".into(),
            )
            .expect("controller send_chat_message");
        assert_eq!(sent.urls(), vec!["https://example.com/patch"]);

        let received_on_host = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(crate::HostEvent::ChatMessageReceived { message, .. }) =
                    host_events.recv().await
                {
                    return message;
                }
            }
        })
        .await
        .expect("host should receive controller chat message");
        assert_eq!(received_on_host.text, "请点击 https://example.com/patch 进行修复");
        assert_eq!(received_on_host.sender_name, "Support Engineer");
        assert!(host.active_session_supports_chat());

        // 2. Host -> Controller quick reply
        let mut chat_watch = client.chat_subscription();
        let host_reply = host
            .send_chat_message("收到，已打开链接！".into())
            .expect("host send_chat_message");
        assert_eq!(host_reply.sender_name, "Host Workstation");

        tokio::time::timeout(Duration::from_secs(3), async {
            let _ = chat_watch.changed().await;
        })
        .await
        .expect("controller chat watch should wake up");
        let inbox = client.drain_incoming_chat();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].text, "收到，已打开链接！");
        assert_eq!(inbox[0].sender_name, "Host Workstation");

        // 3. Controller -> Host screen annotation (red ellipse + arrow)
        client.send_annotation(AnnotationCommand::Upsert(AnnotationStroke {
            id: 101,
            display_id: 1,
            shape: AnnotationShape::Ellipse {
                start: NormalizedPoint::new(0.25, 0.25),
                end: NormalizedPoint::new(0.55, 0.65),
            },
            color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
            stroke_width: 4.5,
            in_progress: false,
            hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
            fade_ms: DEFAULT_ANNOTATION_FADE_MS,
        }));

        let annot_cmd = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(crate::HostEvent::ScreenAnnotationReceived { command, displays, .. }) =
                    host_events.recv().await
                {
                    assert!(!displays.is_empty());
                    return command;
                }
            }
        })
        .await
        .expect("host should receive screen annotation");
        assert!(matches!(
            annot_cmd,
            AnnotationCommand::Upsert(ref s) if s.id == 101
        ));

        // 4. Disabling allow_screen_annotation blocks forwarding on Host
        host.update_config(|c| c.allow_screen_annotation = false);
        client.send_annotation(AnnotationCommand::Clear { display_id: None });
        let blocked = tokio::time::timeout(Duration::from_millis(250), async {
            loop {
                if let Ok(crate::HostEvent::ScreenAnnotationReceived { .. }) =
                    host_events.recv().await
                {
                    return true;
                }
            }
        })
        .await;
        assert!(blocked.is_err(), "annotations should be ignored when host disables them");

        client.disconnect();
    }

    #[tokio::test]
    async fn end_to_end_pin_rate_limit_auto_rotation_and_audit_log() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.require_manual_approval = false;
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.lan_web_enabled = false;
        let host_id = host_cfg.identity().unwrap();

        let host_transport = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_transport.local_addr();
        let capturer = Arc::new(MockScreenCapturer::new(320, 240));
        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );
        let initial_pin = host.current_pin();
        let wrong_pin = if initial_pin == "000000" {
            "999999".to_string()
        } else {
            "000000".to_string()
        };
        let mut host_events = host.subscribe();

        let ctrl_id = DeviceIdentity::generate();
        let ctrl_transport = QuicTransport::bind_addr(
            ctrl_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        let try_connect = |pin: String| {
            let ct = ctrl_transport.clone();
            let cid = ctrl_id.clone();
            let expected = host_id.device_id().clone();
            async move {
                ClientSessionHandle::connect(
                    &ct,
                    &cid,
                    ConnectRequest {
                        locator: EndpointLocator::LanDirect {
                            addr: host_addr,
                            expected_device_id: Some(expected),
                        },
                        pin_or_password: Some(pin),
                        request_trust: false,
                        device_name: "Brute Force Tester".into(),
                        preferred_codec: Some(VideoCodecKind::H264),
                        enable_audio: false,
                        enable_clipboard: false,
                        session_mode: SessionMode::Desktop,
                    },
                )
                .await
            }
        };

        // Attempts 1 & 2: rejected without cooldown
        for _ in 0..2 {
            let err = try_connect(wrong_pin.clone()).await.err().expect("must fail");
            assert!(
                matches!(err, CoreError::AuthRejected(ref msg) if msg.contains("不正确")),
                "unexpected error: {err:?}"
            );
        }

        // Attempt 3: triggers 5-second per-source cooldown
        let err3 = try_connect(wrong_pin.clone()).await.err().expect("must fail");
        assert!(
            matches!(err3, CoreError::AuthRejected(ref msg) if msg.contains("秒后再试")),
            "expected cooldown notice on 3rd failure, got: {err3:?}"
        );

        // Attempt 4 immediately from same IP: pre-rejected before Argon2
        let err4 = try_connect(initial_pin.clone()).await.err().expect("must be rate-limited");
        assert!(
            matches!(err4, CoreError::AuthRejected(ref msg) if msg.contains("尝试过于频繁")),
            "expected rate-limit rejection even with right PIN during cooldown, got: {err4:?}"
        );

        // Trigger 2 more wrong-PIN failures via different sources on the shared AuthRateLimiter
        // (simulating distributed/Web attempts) to reach global 5-failure auto-PIN rotation
        host.simulate_pin_failure_for_test("web:ENT-ATTACK-1");
        host.simulate_pin_failure_for_test("web:ENT-ATTACK-2");

        let rotated_pin = host.current_pin();
        assert_ne!(
            rotated_pin, initial_pin,
            "5 global consecutive PIN failures must auto-rotate PIN"
        );

        let mut saw_pin_changed = false;
        let mut saw_alert = false;
        while let Ok(ev) = host_events.try_recv() {
            match ev {
                crate::HostEvent::PinChanged(p) if p == rotated_pin => saw_pin_changed = true,
                crate::HostEvent::SecurityAlert(msg) if msg.contains("自动刷新") => {
                    saw_alert = true
                }
                _ => {}
            }
        }
        assert!(saw_pin_changed, "expected HostEvent::PinChanged");
        assert!(saw_alert, "expected HostEvent::SecurityAlert");

        // Audit log must record AuthFailed entries including the pin_rotated=true event
        let entries = host.audit_log().load_recent(50);
        assert!(
            entries.iter().any(|e| matches!(
                e.kind,
                entangle_identity::AuditEventKind::AuthFailed {
                    pin_rotated: true,
                    ..
                }
            )),
            "expected pin_rotated=true AuthFailed entry in audit log: {entries:?}"
        );
    }

    #[tokio::test]
    async fn end_to_end_fine_grained_permissions_and_file_audit() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.require_manual_approval = false;
        host_cfg.audio_enabled = true;
        host_cfg.clipboard_sync_enabled = true;
        host_cfg.allow_remote_terminal = true;
        host_cfg.lan_web_enabled = false;
        let host_id = host_cfg.identity().unwrap();

        let ctrl_id = DeviceIdentity::generate();
        host_cfg.add_trusted_device_with_permissions(
            ctrl_id.device_id().clone(),
            "Restricted Viewer".into(),
            OsKind::current(),
            ctrl_id.public_key_bytes(),
            entangle_proto::SessionPermissions::view_only(),
        );
        host_store.save(&host_cfg).unwrap();

        let host_transport = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_transport.local_addr();
        let capturer = Arc::new(MockScreenCapturer::new(320, 240));
        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );

        let ctrl_transport = QuicTransport::bind_addr(
            ctrl_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        // 1. Connect with view-only trusted device permissions
        let client = ClientSessionHandle::connect(
            &ctrl_transport,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: None,
                request_trust: false,
                device_name: "Restricted Viewer".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .expect("trusted view-only connect should succeed");

        // Wait for SessionPermissionsUpdate propagation and host active_controller registration
        tokio::time::timeout(Duration::from_secs(3), async {
            while client.granted_permissions() != entangle_proto::SessionPermissions::view_only()
                || host.active_controller().is_none()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("client should receive view-only SessionPermissionsUpdate");

        assert_eq!(
            host.active_controller().unwrap().permissions,
            entangle_proto::SessionPermissions::view_only()
        );

        // File control must be rejected server-side
        let file_resp = client
            .file_control(FileControlRequest::ListRoots)
            .await
            .expect("file control should return structured error");
        assert!(
            matches!(file_resp, FileControlResponse::Error(ref m) if m.contains("未授予文件传输权限")),
            "expected file transfer permission error, got: {file_resp:?}"
        );

        // Remote terminal must be rejected when allow_terminal is false
        let term_err = client.open_terminal(80, 24, None, None).await.err();
        assert!(
            matches!(term_err, Some(CoreError::AuthRejected(_))),
            "expected terminal rejection, got: {term_err:?}"
        );

        client.disconnect();
        tokio::time::sleep(Duration::from_millis(120)).await;

        // 2. Grant file transfer permission to the trusted device, upload a file, and verify audit log
        let file_only_perms = entangle_proto::SessionPermissions {
            allow_file_transfer: true,
            ..entangle_proto::SessionPermissions::view_only()
        };
        host.update_config(|cfg| {
            cfg.update_trusted_device_permissions(ctrl_id.device_id(), file_only_perms);
        });

        let client2 = ClientSessionHandle::connect(
            &ctrl_transport,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: None,
                request_trust: false,
                device_name: "Restricted Viewer".into(),
                preferred_codec: None,
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Headless,
            },
        )
        .await
        .expect("headless file-enabled reconnect should succeed");

        let src_dir = tempfile::tempdir().unwrap();
        let src_file = src_dir.path().join("audit_sample.txt");
        let payload = b"entangle-security-audit-payload";
        std::fs::write(&src_file, payload).unwrap();
        let dest_path = host_dir
            .path()
            .join("uploaded_sample.txt")
            .to_string_lossy()
            .into_owned();

        client2
            .upload_file(
                1,
                src_file,
                dest_path.clone(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                None,
            )
            .await
            .expect("upload should succeed when allow_file_transfer=true");

        client2.disconnect();
        tokio::time::sleep(Duration::from_millis(150)).await;

        let audit = host.audit_log().load_recent(50);
        assert!(
            audit.iter().any(|e| matches!(
                e.kind,
                entangle_identity::AuditEventKind::SessionStarted { permissions, .. }
                    if permissions == entangle_proto::SessionPermissions::view_only()
            )),
            "expected view-only SessionStarted in audit log"
        );
        assert!(
            audit.iter().any(|e| matches!(
                e.kind,
                entangle_identity::AuditEventKind::FileTransferred {
                    ref remote_path,
                    bytes,
                    ok: true,
                    ..
                } if remote_path == &dest_path && bytes == payload.len() as u64
            )),
            "expected FileTransferred entry in audit log: {audit:?}"
        );
        assert!(
            audit.iter().any(|e| matches!(
                e.kind,
                entangle_identity::AuditEventKind::SessionEnded { .. }
            )),
            "expected SessionEnded entry in audit log"
        );
    }

    #[tokio::test]
    async fn end_to_end_manual_approval_view_only_and_denial_audit() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.require_manual_approval = true;
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.lan_web_enabled = false;
        let host_id = host_cfg.identity().unwrap();

        let host_transport = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_transport.local_addr();
        let capturer = Arc::new(MockScreenCapturer::new(320, 240));
        let host = HostServiceHandle::start(
            host_transport,
            host_store,
            host_cfg,
            Some(capturer),
            false,
        );
        let pin = host.current_pin();
        let mut host_events = host.subscribe();

        let ctrl_id = DeviceIdentity::generate();
        let ctrl_transport = QuicTransport::bind_addr(
            ctrl_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        // 1. Deny first manual approval request
        let host_deny = host.clone();
        let deny_task = tokio::spawn(async move {
            while let Ok(ev) = host_events.recv().await {
                if let crate::HostEvent::ApprovalRequested(req) = ev {
                    host_deny.respond_approval_with_permissions(
                        req.request_id,
                        false,
                        entangle_proto::SessionPermissions::view_only(),
                    );
                    break;
                }
            }
            host_events
        });

        let denied = ClientSessionHandle::connect(
            &ctrl_transport,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: Some(pin.clone()),
                request_trust: false,
                device_name: "Stranger Laptop".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await;
        assert!(matches!(denied, Err(CoreError::AuthRejected(_))));
        let mut host_events = deny_task.await.unwrap();

        // 2. Approve second manual request as view-only
        let host_allow = host.clone();
        let allow_task = tokio::spawn(async move {
            while let Ok(ev) = host_events.recv().await {
                if let crate::HostEvent::ApprovalRequested(req) = ev {
                    host_allow.respond_approval_with_permissions(
                        req.request_id,
                        true,
                        entangle_proto::SessionPermissions::view_only(),
                    );
                    break;
                }
            }
        });

        let client = ClientSessionHandle::connect(
            &ctrl_transport,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: Some(host_id.device_id().clone()),
                },
                pin_or_password: Some(pin),
                request_trust: false,
                device_name: "Stranger Laptop".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .expect("view-only manual approval should succeed");
        allow_task.await.unwrap();

        // Intersected with host_cfg.audio_enabled = false, allow_audio is also false
        let expected_effective = entangle_proto::SessionPermissions {
            allow_audio: false,
            ..entangle_proto::SessionPermissions::view_only()
        };
        let wait_res = tokio::time::timeout(Duration::from_secs(3), async {
            while client.granted_permissions() != expected_effective {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            wait_res.is_ok(),
            "client should receive view-only permissions intersected with host globals, got {:?}, host_active={:?}",
            client.granted_permissions(),
            host.active_controller().map(|c| c.permissions),
        );

        client.disconnect();
        tokio::time::sleep(Duration::from_millis(100)).await;

        let audit = host.audit_log().load_recent(20);
        assert!(
            audit.iter().any(|e| matches!(
                e.kind,
                entangle_identity::AuditEventKind::ApprovalDenied { .. }
            )),
            "expected ApprovalDenied in audit log: {audit:?}"
        );
    }

    #[test]
    fn legacy_v4_input_downgrade_preserves_scroll_and_nav_safely() {
        use entangle_proto::GesturePhase;

        assert_eq!(
            next_fallback_protocol_version(PROTOCOL_VERSION, None),
            PROTOCOL_V4
        );
        assert_eq!(
            next_fallback_protocol_version(PROTOCOL_V4, None),
            PROTOCOL_V3
        );

        let wheel = downgrade_input_for_legacy_peer(InputEvent::SmoothScroll {
            display_id: 1,
            nx: 0.5,
            ny: 0.5,
            dx: 0.0,
            dy: 36.0,
            unit: ScrollUnit::Pixel,
            phase: GesturePhase::Changed,
            momentum_phase: GesturePhase::None,
        });
        assert_eq!(wheel, vec![InputEvent::MouseWheel { dx: 0.0, dy: 2.0 }]);

        let zero_phase = downgrade_input_for_legacy_peer(InputEvent::SmoothScroll {
            display_id: 1,
            nx: 0.5,
            ny: 0.5,
            dx: 0.0,
            dy: 0.0,
            unit: ScrollUnit::Pixel,
            phase: GesturePhase::Ended,
            momentum_phase: GesturePhase::None,
        });
        assert!(zero_phase.is_empty());

        let pinch = downgrade_input_for_legacy_peer(InputEvent::PinchGesture {
            display_id: 1,
            nx: 0.5,
            ny: 0.5,
            delta: 0.1,
            phase: GesturePhase::Changed,
        });
        assert!(pinch.is_empty());

        let nav = downgrade_input_for_legacy_peer(InputEvent::NavigateGesture {
            display_id: 1,
            nx: 0.2,
            ny: 0.8,
            direction: NavigationGesture::Back,
        });
        assert_eq!(nav.len(), 2);
        assert!(matches!(
            nav[0],
            InputEvent::MouseButton {
                button: MouseButton::Back,
                pressed: true,
                ..
            }
        ));
        assert!(matches!(
            nav[1],
            InputEvent::MouseButton {
                button: MouseButton::Back,
                pressed: false,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn host_kick_active_controller_marks_remote_closed_without_network_lost() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.device_name = "KickHost".into();
        host_cfg.require_manual_approval = false;
        host_cfg.auto_lock_on_disconnect = false;
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.lan_web_enabled = false;
        let host_id = host_cfg.identity().unwrap();

        let host_t =
            QuicTransport::bind_addr(host_id, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .unwrap();
        let host_addr = host_t.local_addr();

        let host = HostServiceHandle::start(
            host_t,
            host_store,
            host_cfg,
            Some(Arc::new(MockScreenCapturer::new(320, 240))),
            false,
        );
        let pin = host.current_pin();

        let ctrl_id = DeviceIdentity::generate();
        let ctrl_t = QuicTransport::bind_addr(
            ctrl_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        let client = ClientSessionHandle::connect(
            &ctrl_t,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: None,
                },
                pin_or_password: Some(pin),
                request_trust: false,
                device_name: "KickCtrl".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .expect("controller should connect");

        assert!(client.is_connected());

        // Wait until Host has registered the active controller (when the "立即断开控制" button appears)
        tokio::time::timeout(Duration::from_secs(3), async {
            while host.active_controller().is_none() {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("host should register active controller");

        // Host clicks "立即断开控制"
        host.disconnect_active_controller("本机主动断开");

        let stopped = tokio::time::timeout(Duration::from_secs(3), async {
            while client.is_connected() {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await;
        assert!(stopped.is_ok(), "controller should stop promptly after host kick");
        assert_eq!(
            client.disconnect_kind(),
            DisconnectKind::RemoteClosed("本机主动断开".into()),
            "host kick must be classified as RemoteClosed so controller never auto-reconnects"
        );
    }

    #[tokio::test]
    async fn end_to_end_controlled_displays_events_track_desktop_and_skip_headless() {
        let host_dir = tempfile::tempdir().unwrap();
        let host_store = ConfigStore::from_dir(host_dir.path());
        let mut host_cfg = host_store.load_or_create().unwrap();
        host_cfg.require_manual_approval = false;
        host_cfg.audio_enabled = false;
        host_cfg.clipboard_sync_enabled = false;
        host_cfg.lan_web_enabled = false;
        let host_id = host_cfg.identity().unwrap();

        let host_t = QuicTransport::bind_addr(
            host_id,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let host_addr = host_t.local_addr();
        let host = HostServiceHandle::start(
            host_t,
            host_store,
            host_cfg,
            Some(Arc::new(MockScreenCapturer::new(320, 240))),
            false,
        );
        assert!(!host.list_displays().is_empty());

        let mut host_events = host.subscribe();
        let pin = host.current_pin();

        let ctrl_id = DeviceIdentity::generate();
        let ctrl_t = QuicTransport::bind_addr(
            ctrl_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        // 1. Headless session (files/terminal only) must NOT emit ControlledDisplaysChanged
        let headless = ClientSessionHandle::connect(
            &ctrl_t,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: None,
                },
                pin_or_password: Some(pin.clone()),
                request_trust: false,
                device_name: "HeadlessCtrl".into(),
                preferred_codec: None,
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Headless,
            },
        )
        .await
        .expect("headless connect should succeed");

        let saw_headless_glow = tokio::time::timeout(Duration::from_millis(250), async {
            loop {
                if let Ok(crate::HostEvent::ControlledDisplaysChanged { .. }) =
                    host_events.recv().await
                {
                    return true;
                }
            }
        })
        .await;
        assert!(
            saw_headless_glow.is_err(),
            "headless session must not report controlled displays"
        );
        headless.disconnect();

        // 2. Desktop session emits initial display, SelectDisplay switches, and SubscribeDisplays multi-tracks
        let desktop = ClientSessionHandle::connect(
            &ctrl_t,
            &ctrl_id,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: host_addr,
                    expected_device_id: None,
                },
                pin_or_password: Some(pin),
                request_trust: false,
                device_name: "DesktopCtrl".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: SessionMode::Desktop,
            },
        )
        .await
        .expect("desktop connect should succeed");

        let initial_ids = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(crate::HostEvent::ControlledDisplaysChanged {
                    active_display_ids,
                    displays,
                    ..
                }) = host_events.recv().await
                {
                    assert!(!displays.is_empty());
                    return active_display_ids;
                }
            }
        })
        .await
        .expect("desktop connect should emit ControlledDisplaysChanged");
        assert_eq!(initial_ids, vec![1]);

        desktop.select_display(2, None, QualityPreset::Auto);
        let switched_ids = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(crate::HostEvent::ControlledDisplaysChanged {
                    active_display_ids, ..
                }) = host_events.recv().await
                    && active_display_ids == vec![2]
                {
                    return active_display_ids;
                }
            }
        })
        .await
        .expect("SelectDisplay should update controlled displays");
        assert_eq!(switched_ids, vec![2]);

        desktop.subscribe_displays(vec![2, 1]);
        let multi_ids = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(crate::HostEvent::ControlledDisplaysChanged {
                    active_display_ids, ..
                }) = host_events.recv().await
                    && active_display_ids.contains(&1)
                    && active_display_ids.contains(&2)
                {
                    return active_display_ids;
                }
            }
        })
        .await
        .expect("SubscribeDisplays should include popped-out secondary displays");
        assert_eq!(multi_ids.len(), 2);

        desktop.disconnect();
    }
}
