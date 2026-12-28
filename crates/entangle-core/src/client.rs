use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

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
    codec::lossless::LosslessRgbaDecoder, create_video_decoder, supported_video_codecs,
};
use entangle_proto::{
    AuthMethod, BiStreamKind, ChromaMode, ControlMessage, CursorShape, DisplayInfo,
    FileControlRequest, FileControlResponse, HostCapabilities, InputEvent, LEGACY_PROTOCOL_VERSION,
    MAX_CONTROL_FRAME_BYTES, OsKind, PROTOCOL_VERSION, QualityPreset, ResolutionAdaptMode,
    VideoCodecKind, read_framed, write_framed,
};
use entangle_transport::{
    EndpointLocator, QuicTransport, TransportConnector, TransportRouteKind, TransportSession,
};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{mpsc, watch};

use crate::CoreError;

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
}

impl Default for FrameBufferSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Connect options passed when initiating a remote control session.
#[derive(Debug, Clone)]
pub struct ConnectRequest {
    pub locator: EndpointLocator,
    pub pin_or_password: Option<String>,
    pub request_trust: bool,
    pub device_name: String,
    pub preferred_codec: Option<VideoCodecKind>,
    pub enable_audio: bool,
    pub enable_clipboard: bool,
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

/// Active Controller session handle owned by the Iced UI (or headless test client).
#[derive(Clone)]
pub struct ClientSessionHandle {
    session: TransportSession,
    pub host_device_id: DeviceId,
    pub host_name: String,
    pub host_os: OsKind,
    pub capabilities: HostCapabilities,
    pub connect_request: ConnectRequest,
    displays: Arc<RwLock<Vec<DisplayInfo>>>,
    ctrl_tx: mpsc::Sender<ControlMessage>,
    system_service_only: bool,
    supports_high_refresh: bool,
    viewer_refresh: Arc<AtomicU8>,
    active_display: Arc<AtomicU32>,
    frames: Arc<FrameBufferSlot>,
    cursor_tx: watch::Sender<(bool, CursorShape)>,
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
        let mut version = if matches!(req.locator, EndpointLocator::LanDirect { .. }) {
            PROTOCOL_VERSION
        } else {
            LEGACY_PROTOCOL_VERSION
        };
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
                ) if version == PROTOCOL_VERSION => {
                    // An older host can close its QUIC session before its version
                    // rejection is delivered. Retry once, before sending credentials.
                    session.close("retry with legacy video controls");
                    version = LEGACY_PROTOCOL_VERSION;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            if version == PROTOCOL_VERSION
                && let ControlMessage::AuthResult {
                    accepted: false,
                    reason: Some(reason),
                    ..
                } = &challenge
                && reason
                    == &format!("协议版本不兼容 (对端 v{version}, 本机 v{LEGACY_PROTOCOL_VERSION})")
            {
                session.close("retry with legacy video controls");
                version = LEGACY_PROTOCOL_VERSION;
                continue;
            }
            break (session, send, recv, challenge);
        };
        let supports_high_refresh = version == PROTOCOL_VERSION;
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
            if !displays.is_empty()
                || !capabilities.supported_video_codecs.is_empty()
                || capabilities.supports_audio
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
            let running = Arc::new(AtomicBool::new(true));
            let disconnect_kind = Arc::new(RwLock::new(DisconnectKind::StillConnected));
            let reader_running = running.clone();
            let reader_disconnect = disconnect_kind.clone();
            tokio::spawn(async move {
                let message = read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await;
                match message {
                    Ok(ControlMessage::Disconnect { reason }) => {
                        let mut state = reader_disconnect.write();
                        if *state == DisconnectKind::StillConnected {
                            *state = DisconnectKind::RemoteClosed(reason);
                        }
                    }
                    _ => mark_network_lost(&reader_disconnect),
                }
                reader_running.store(false, Ordering::Relaxed);
            });
            let telemetry = Arc::new(RwLock::new(SessionTelemetry {
                route: Some(session.route_kind()),
                ..Default::default()
            }));
            let (ctrl_tx, _) = mpsc::channel(1);
            let (cursor_tx, _) = watch::channel((false, CursorShape::Arrow));
            return Ok(Self {
                session,
                host_device_id,
                host_name,
                host_os,
                capabilities,
                connect_request,
                displays: Arc::default(),
                ctrl_tx,
                system_service_only: true,
                supports_high_refresh: false,
                viewer_refresh: Arc::new(AtomicU8::new(60)),
                active_display: Arc::new(AtomicU32::new(0)),
                frames: Arc::default(),
                cursor_tx,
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

        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(256);
        let frames = Arc::new(FrameBufferSlot::new());
        let (cursor_tx, _cursor_rx) = watch::channel((true, CursorShape::Arrow));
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
        let viewer_refresh = Arc::new(AtomicU8::new(60));
        let local_codecs = supported_video_codecs();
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
        let r_cb = clipboard.clone();
        let r_cb_enabled = clipboard_enabled.clone();
        let r_cb_notice = clipboard_notice.clone();
        let r_cb_session = session.clone();
        let r_cb_staging = clipboard_staging_root.clone();
        let r_cursor_tx = cursor_tx.clone();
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
                    ControlMessage::VideoFrameRate { target_fps } if supports_high_refresh => {
                        r_telemetry.write().target_fps = Some(target_fps);
                    }
                    _ => {}
                }
            }
            if let Some(prev) = r_cb_cancel.lock().take() {
                prev.store(true, Ordering::Relaxed);
            }
            if !remote_closed {
                mark_network_lost(&r_disc);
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
            host_device_id: DeviceId(host_device_id),
            host_name,
            host_os,
            capabilities,
            connect_request: req,
            displays: displays_arc,
            ctrl_tx,
            system_service_only: false,
            supports_high_refresh,
            viewer_refresh,
            active_display,
            frames,
            cursor_tx,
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

    pub fn is_connected(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn is_system_service_only(&self) -> bool {
        self.system_service_only
    }

    fn require_desktop(&self) -> Result<(), CoreError> {
        if self.system_service_only {
            return Err(CoreError::DesktopUnavailable);
        }
        Ok(())
    }

    pub fn disconnect_kind(&self) -> DisconnectKind {
        self.disconnect_kind.read().clone()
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

    pub fn set_viewer_refresh_rate(&self, max_fps: u8) {
        if self.supports_high_refresh
            && self.viewer_refresh.load(Ordering::Relaxed) != max_fps
            && self
                .ctrl_tx
                .try_send(ControlMessage::ViewerRefreshRate { max_fps })
                .is_ok()
        {
            self.viewer_refresh.store(max_fps, Ordering::Relaxed);
        }
    }

    pub fn send_input(&self, event: InputEvent) {
        let _ = self.ctrl_tx.try_send(ControlMessage::Input(event));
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
        self.require_desktop()?;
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
        self.require_desktop()?;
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
        self.require_desktop()?;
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

fn mark_network_lost(slot: &RwLock<DisconnectKind>) {
    let mut guard = slot.write();
    if *guard == DisconnectKind::StillConnected {
        *guard = DisconnectKind::NetworkLost;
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
            for expected in [PROTOCOL_VERSION, LEGACY_PROTOCOL_VERSION] {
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
}
