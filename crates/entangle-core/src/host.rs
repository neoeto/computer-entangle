use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use entangle_files::{
    ClipboardFileVault, IndexClipboardOutcome, create_session_clipboard_staging_dir,
    fetch_clipboard_file_offer, reject_file_control_stream, reject_file_transfer_stream,
    serve_clipboard_file_stream, serve_file_control_stream, serve_file_transfer_stream_audited,
};
use entangle_identity::{
    AppConfig, AuditEventKind, AuditLogStore, ConfigStore, DeviceId, generate_salt,
    generate_six_digit_pin, verify_pin_proof, verify_session_challenge,
};
use entangle_input::{
    ClipboardBridge, LocalClipboardUpdate, NativeCursorTracker, NativeInputInjector,
    PrivacyModeGuard, lock_host_screen,
};
use entangle_media::{
    AbrController, CaptureStream, DisplayModeManager, EncodedPacket, MediaError,
    NativeScreenCapturer, NextFrame, ScreenCapturer, SystemAudioCapturer, VideoEncoder,
    VirtualDisplayGuard, VirtualDisplaySpec, abr::HighRefresh, codec::lossless::LosslessRgbaEncoder,
    codec::openh264_codec::OpenH264Encoder, compute_viewport_target_dims, create_video_encoder,
    frame_fingerprint, scale_rgba_cow, supported_encode_codecs,
};
use entangle_proto::{
    AnnotationCommand, AuthMethod, BiStreamKind, ChromaMode, ControlMessage, DisplayInfo,
    HostCapabilities, LEGACY_PROTOCOL_VERSION, MAX_CONTROL_FRAME_BYTES, OsKind, PROTOCOL_V2,
    PROTOCOL_V3, PROTOCOL_V4, PROTOCOL_VERSION, QualityPreset, ResolutionAdaptMode,
    SessionChatMessage,
    SessionMode, SessionPermissions, VideoCodecKind, VideoFrameHeader, read_framed, write_framed,
};
use entangle_transport::{QuicTransport, TransportSession};
use parking_lot::RwLock;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::CoreError;
use crate::auth_guard::AuthRateLimiter;

/// Information about a currently connected remote controller.
#[derive(Debug, Clone)]
pub struct ActiveControllerInfo {
    pub session_id: u64,
    pub device_id: DeviceId,
    pub device_name: String,
    pub os: OsKind,
    pub remote_addr: SocketAddr,
    pub session_mode: SessionMode,
    pub permissions: SessionPermissions,
}

/// Decision returned by the Host UI for a pending manual approval request.
#[derive(Debug, Clone, Copy)]
pub struct ApprovalDecision {
    pub allowed: bool,
    pub permissions: SessionPermissions,
}

/// Pending manual consent request shown in the Host UI when `require_manual_approval` is enabled.
#[derive(Debug, Clone)]
pub struct PendingApprovalInfo {
    pub request_id: u64,
    pub device_id: DeviceId,
    pub device_name: String,
    pub os: OsKind,
    pub remote_addr: SocketAddr,
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    Listening { port: u16 },
    PinChanged(String),
    ApprovalRequested(PendingApprovalInfo),
    ControllerConnected(ActiveControllerInfo),
    ControllerDisconnected { session_id: u64, reason: String },
    ControlledDisplaysChanged {
        session_id: u64,
        active_display_ids: Vec<u32>,
        displays: Vec<DisplayInfo>,
    },
    ChatMessageReceived {
        session_id: u64,
        message: SessionChatMessage,
    },
    ScreenAnnotationReceived {
        session_id: u64,
        command: AnnotationCommand,
        displays: Vec<DisplayInfo>,
    },
    PrivacyBlankChanged {
        session_id: u64,
        blank_screen: bool,
    },
    SecurityAlert(String),
    AuditLogUpdated,
    Error(String),
}

pub(crate) enum ActiveSessionHandle {
    Quic {
        session: TransportSession,
        ctrl_out_tx: mpsc::Sender<ControlMessage>,
        runtime: tokio::runtime::Handle,
        supports_v4: bool,
    },
    Web {
        running: Arc<AtomicBool>,
        shutdown_notify: Arc<tokio::sync::Notify>,
        kick_reason: Arc<parking_lot::Mutex<Option<String>>>,
    },
}

impl ActiveSessionHandle {
    pub(crate) fn close(&self, reason: &str) {
        match self {
            Self::Quic {
                session,
                ctrl_out_tx,
                runtime,
                ..
            } => {
                // Send an explicit ControlMessage::Disconnect first so the controller records
                // `DisconnectKind::RemoteClosed` and never enters network-loss auto-reconnect,
                // then guarantee the underlying QUIC connection closes shortly after flush.
                let queued = ctrl_out_tx
                    .try_send(ControlMessage::Disconnect {
                        reason: reason.to_string(),
                    })
                    .is_ok();
                if queued {
                    let sess = session.clone();
                    let reason_owned = reason.to_string();
                    runtime.spawn(async move {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        sess.close(&reason_owned);
                    });
                } else {
                    session.close(reason);
                }
            }
            Self::Web {
                running,
                shutdown_notify,
                kick_reason,
            } => {
                *kick_reason.lock() = Some(reason.to_string());
                running.store(false, Ordering::Relaxed);
                shutdown_notify.notify_waiters();
            }
        }
    }
}

pub(crate) struct SharedHostState {
    pub(crate) config: RwLock<AppConfig>,
    pub(crate) store: ConfigStore,
    pub(crate) current_pin: RwLock<String>,
    pub(crate) host_enabled: AtomicBool,
    pub(crate) active_session: RwLock<Option<(ActiveControllerInfo, ActiveSessionHandle)>>,
    pub(crate) pending_approvals: RwLock<std::collections::HashMap<u64, oneshot::Sender<ApprovalDecision>>>,
    pub(crate) auth_limiter: AuthRateLimiter,
    pub(crate) audit_log: AuditLogStore,
    pub(crate) next_id: AtomicU32,
    pub(crate) next_chat_id: AtomicU64,
}

pub(crate) fn record_audit_event(
    state: &SharedHostState,
    events_tx: &broadcast::Sender<HostEvent>,
    kind: AuditEventKind,
) {
    if state.audit_log.append(kind).is_ok() {
        let _ = events_tx.send(HostEvent::AuditLogUpdated);
    }
}

pub(crate) fn handle_pin_failure(
    state: &SharedHostState,
    events_tx: &broadcast::Sender<HostEvent>,
    source_key: &str,
    route: &str,
    base_reason: &str,
) -> String {
    let outcome = state.auth_limiter.record_failure(source_key, true);
    if outcome.rotate_pin {
        let new_pin = generate_six_digit_pin();
        *state.current_pin.write() = new_pin.clone();
        let _ = events_tx.send(HostEvent::PinChanged(new_pin));
        let _ = events_tx.send(HostEvent::SecurityAlert(
            "检测到连续多次连接码认证失败，已自动刷新 6 位连接码".into(),
        ));
    }
    let reason = if let Some(backoff) = outcome.backoff {
        format!("{base_reason}（请 {} 秒后再试）", backoff.as_secs().max(1))
    } else {
        base_reason.to_string()
    };
    record_audit_event(
        state,
        events_tx,
        AuditEventKind::AuthFailed {
            source: source_key.to_string(),
            route: route.to_string(),
            reason: reason.clone(),
            pin_rotated: outcome.rotate_pin,
        },
    );
    reason
}

/// Handle for controlling the running `HostService` from any UI or headless daemon.
#[derive(Clone)]
pub struct HostServiceHandle {
    state: Arc<SharedHostState>,
    events_tx: broadcast::Sender<HostEvent>,
    transport: QuicTransport,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
    lan_web_server: Arc<RwLock<Option<crate::lan_web::LanWebServerHandle>>>,
}

impl HostServiceHandle {
    /// Start the host accept loop over an existing dual-role `QuicTransport`.
    pub fn start(
        transport: QuicTransport,
        store: ConfigStore,
        config: AppConfig,
        capturer: Option<Arc<dyn ScreenCapturer>>,
        enable_native_input: bool,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(64);
        let initial_pin = generate_six_digit_pin();
        let host_enabled = AtomicBool::new(config.host_enabled);
        let initial_lan_web_enabled = config.lan_web_enabled;
        let initial_lan_web_port = if transport.local_addr().port() != entangle_proto::DEFAULT_PORT
            && config.lan_web_port == entangle_proto::DEFAULT_PORT + 1
        {
            transport.local_addr().port().saturating_add(1)
        } else {
            config.lan_web_port
        };

        let audit_log = store.audit_log_store();
        let state = Arc::new(SharedHostState {
            config: RwLock::new(config),
            store,
            current_pin: RwLock::new(initial_pin),
            host_enabled,
            active_session: RwLock::new(None),
            pending_approvals: RwLock::new(std::collections::HashMap::new()),
            auth_limiter: AuthRateLimiter::new(),
            audit_log,
            next_id: AtomicU32::new(1),
            next_chat_id: AtomicU64::new(1),
        });

        let capturer: Arc<dyn ScreenCapturer> =
            capturer.unwrap_or_else(|| Arc::new(NativeScreenCapturer::new()));

        let port = transport.local_addr().port();
        let _ = events_tx.send(HostEvent::Listening { port });

        let accept_transport = transport.clone();
        let accept_state = state.clone();
        let accept_events = events_tx.clone();
        let accept_capturer = capturer.clone();
        tokio::spawn(async move {
            loop {
                let session = match accept_transport.accept().await {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::info!("host accept loop ended: {e}");
                        break;
                    }
                };
                if !accept_state.host_enabled.load(Ordering::Relaxed) {
                    session.close("host disabled");
                    continue;
                }
                let st = accept_state.clone();
                let ev = accept_events.clone();
                let cap = accept_capturer.clone();
                tokio::spawn(async move {
                    if let Err(e) =
                        handle_incoming_session(session, st, ev.clone(), cap, enable_native_input)
                            .await
                    {
                        tracing::warn!("host session ended with error: {e}");
                    }
                });
            }
        });

        // Accept incoming browser Web Client sessions routed over Cloudflare signaling
        let web_transport = transport.clone();
        let web_state = state.clone();
        let web_events = events_tx.clone();
        let web_capturer = capturer.clone();
        tokio::spawn(async move {
            while let Some(incoming) = web_transport.accept_web_session().await {
                if !web_state.host_enabled.load(Ordering::Relaxed) {
                    continue;
                }
                let st = web_state.clone();
                let ev = web_events.clone();
                let cap = web_capturer.clone();
                tokio::spawn(async move {
                    if let Err(e) = crate::web_bridge::handle_incoming_web_session(
                        incoming,
                        st,
                        ev,
                        cap,
                        enable_native_input,
                    )
                    .await
                    {
                        tracing::warn!("web host session ended with error: {e}");
                    }
                });
            }
        });

        let initial_srv = if initial_lan_web_enabled {
            match crate::lan_web::LanWebServerHandle::start(
                initial_lan_web_port,
                state.clone(),
                events_tx.clone(),
                capturer.clone(),
                enable_native_input,
            ) {
                Ok(srv) => Some(srv),
                Err(e) => {
                    tracing::warn!("failed to start LAN direct web server: {e}");
                    None
                }
            }
        } else {
            None
        };

        Self {
            state,
            events_tx,
            transport,
            capturer,
            enable_native_input,
            lan_web_server: Arc::new(RwLock::new(initial_srv)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HostEvent> {
        self.events_tx.subscribe()
    }

    pub fn local_port(&self) -> u16 {
        self.transport.local_addr().port()
    }

    /// Snapshot of currently available host displays (used by settings UI preview, etc.).
    pub fn list_displays(&self) -> Vec<DisplayInfo> {
        self.capturer.list_displays().unwrap_or_default()
    }

    /// TCP port of the built-in LAN Direct HTTPS/WSS Web server (when enabled & running).
    pub fn lan_web_port(&self) -> Option<u16> {
        self.lan_web_server.read().as_ref().map(|s| s.local_port())
    }

    /// Browser-ready `https://<LAN_IP>:<port>` URLs for direct LAN Web access.
    pub fn lan_web_urls(&self) -> Vec<String> {
        self.lan_web_server
            .read()
            .as_ref()
            .map(|s| s.access_urls())
            .unwrap_or_default()
    }

    /// Enable or disable the built-in LAN Direct HTTPS/WSS Web server dynamically.
    pub fn set_lan_web_enabled(&self, enabled: bool) {
        let preferred_port = {
            let mut cfg = self.state.config.write();
            cfg.lan_web_enabled = enabled;
            let _ = self.state.store.save(&cfg);
            if self.transport.local_addr().port() != entangle_proto::DEFAULT_PORT
                && cfg.lan_web_port == entangle_proto::DEFAULT_PORT + 1
            {
                self.transport.local_addr().port().saturating_add(1)
            } else {
                cfg.lan_web_port
            }
        };

        let mut slot = self.lan_web_server.write();
        if enabled {
            if slot.is_none() {
                match crate::lan_web::LanWebServerHandle::start(
                    preferred_port,
                    self.state.clone(),
                    self.events_tx.clone(),
                    self.capturer.clone(),
                    self.enable_native_input,
                ) {
                    Ok(srv) => *slot = Some(srv),
                    Err(e) => tracing::warn!("failed to start LAN direct web server: {e}"),
                }
            }
        } else if let Some(prev) = slot.take() {
            prev.stop();
        }
    }

    pub fn current_pin(&self) -> String {
        self.state.current_pin.read().clone()
    }

    pub fn rotate_pin(&self) -> String {
        let new_pin = generate_six_digit_pin();
        *self.state.current_pin.write() = new_pin.clone();
        self.state.auth_limiter.reset_global_pin_failures();
        let _ = self.events_tx.send(HostEvent::PinChanged(new_pin.clone()));
        new_pin
    }

    pub fn set_host_enabled(&self, enabled: bool) {
        self.state.host_enabled.store(enabled, Ordering::Relaxed);
        {
            let mut cfg = self.state.config.write();
            cfg.host_enabled = enabled;
            let _ = self.state.store.save(&cfg);
        }
        if !enabled {
            self.disconnect_active_controller("主控连接已由被控端关闭");
        }
    }

    pub fn is_host_enabled(&self) -> bool {
        self.state.host_enabled.load(Ordering::Relaxed)
    }

    pub fn active_controller(&self) -> Option<ActiveControllerInfo> {
        self.state
            .active_session
            .read()
            .as_ref()
            .map(|(info, _)| info.clone())
    }

    /// Whether the currently connected controller supports v4 quick chat / link bubbles.
    pub fn active_session_supports_chat(&self) -> bool {
        matches!(
            self.state.active_session.read().as_ref(),
            Some((_, ActiveSessionHandle::Quic { supports_v4: true, .. }))
        )
    }

    /// Send an in-session quick chat / link message from the Host to the active Controller.
    pub fn send_chat_message(&self, text: String) -> Result<SessionChatMessage, String> {
        let sender_name = self.state.config.read().device_name.clone();
        let sent_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let id = self.state.next_chat_id.fetch_add(1, Ordering::Relaxed);
        let msg = SessionChatMessage {
            id,
            sender_name,
            text,
            sent_at_unix_ms,
        }
        .sanitized()
        .ok_or_else(|| "消息内容不能为空".to_string())?;

        let tx = {
            let active = self.state.active_session.read();
            match active.as_ref() {
                Some((_, ActiveSessionHandle::Quic { ctrl_out_tx, supports_v4: true, .. })) => {
                    ctrl_out_tx.clone()
                }
                Some((_, ActiveSessionHandle::Quic { supports_v4: false, .. })) => {
                    return Err("对端版本较旧，暂不支持会话聊天".into());
                }
                Some((_, ActiveSessionHandle::Web { .. })) => {
                    return Err("Web 浏览器会话暂不支持聊天窗口".into());
                }
                None => return Err("当前没有活跃的远程控制会话".into()),
            }
        };

        tx.try_send(ControlMessage::ChatMessage(msg.clone()))
            .map_err(|_| "控制通道繁忙或已断开，发送失败".to_string())?;
        Ok(msg)
    }

    pub fn disconnect_active_controller(&self, reason: &str) {
        if let Some((info, sess)) = self.state.active_session.write().take() {
            sess.close(reason);
            let _ = self.events_tx.send(HostEvent::ControllerDisconnected {
                session_id: info.session_id,
                reason: reason.to_string(),
            });
        }
    }

    pub fn respond_approval(&self, request_id: u64, allow: bool) {
        self.respond_approval_with_permissions(request_id, allow, SessionPermissions::full());
    }

    pub fn respond_approval_with_permissions(
        &self,
        request_id: u64,
        allow: bool,
        permissions: SessionPermissions,
    ) {
        if let Some(tx) = self.state.pending_approvals.write().remove(&request_id) {
            let _ = tx.send(ApprovalDecision {
                allowed: allow,
                permissions,
            });
        }
    }

    pub fn audit_log(&self) -> AuditLogStore {
        self.state.audit_log.clone()
    }

    pub fn record_policy_audit(&self, detail: impl Into<String>) {
        record_audit_event(
            &self.state,
            &self.events_tx,
            AuditEventKind::SecurityPolicyChanged {
                detail: detail.into(),
            },
        );
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.state.config.read().clone()
    }

    pub fn update_config<F: FnOnce(&mut AppConfig)>(&self, f: F) {
        let mut cfg = self.state.config.write();
        f(&mut cfg);
        let _ = self.state.store.save(&cfg);
    }

    #[cfg(test)]
    pub(crate) fn simulate_pin_failure_for_test(&self, source_key: &str) -> String {
        handle_pin_failure(
            &self.state,
            &self.events_tx,
            source_key,
            "Web",
            "连接码或访问密码不正确",
        )
    }
}

async fn send_auth_rejection(ctrl_send: &mut quinn::SendStream, reason: String) {
    let _ = write_framed(
        ctrl_send,
        &ControlMessage::AuthResult {
            accepted: false,
            reason: Some(reason),
            capabilities: None,
            displays: vec![],
        },
        MAX_CONTROL_FRAME_BYTES,
    )
    .await;
    let _ = ctrl_send.finish();
    // Wait briefly for the peer to consume the rejection frame before dropping the QUIC connection
    let _ = tokio::time::timeout(Duration::from_millis(400), ctrl_send.stopped()).await;
}

async fn handle_incoming_session(
    session: TransportSession,
    state: Arc<SharedHostState>,
    events_tx: broadcast::Sender<HostEvent>,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
) -> Result<(), CoreError> {
    let peer_cert_pk = session.peer_public_key()?;
    let tls_exporter = session.tls_exporter_secret()?;

    // 1. Accept primary control stream
    let (kind, mut ctrl_send, mut ctrl_recv) = session.accept_bi_stream().await?;
    if kind != BiStreamKind::Control {
        session.close("expected control stream first");
        return Ok(());
    }

    let hello: ControlMessage = read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await?;
    let ControlMessage::AuthHello {
        protocol_version,
        device_id,
        device_name,
        os: controller_os,
        public_key,
    } = hello
    else {
        session.close("expected AuthHello");
        return Ok(());
    };

    if !matches!(
        protocol_version,
        PROTOCOL_VERSION | PROTOCOL_V4 | PROTOCOL_V3 | PROTOCOL_V2 | LEGACY_PROTOCOL_VERSION
    ) {
        send_auth_rejection(
            &mut ctrl_send,
            format!("协议版本不兼容 (对端 v{protocol_version}, 本机 v{PROTOCOL_VERSION})"),
        )
        .await;
        return Ok(());
    }
    let supports_high_refresh = protocol_version >= PROTOCOL_V2;
    let supports_v3 = protocol_version >= PROTOCOL_V3;
    let supports_v4 = protocol_version >= PROTOCOL_V4;

    // Bind protocol identity strictly to the mTLS certificate public key!
    if public_key != peer_cert_pk || DeviceId::from_public_key(&peer_cert_pk).as_str() != device_id
    {
        send_auth_rejection(&mut ctrl_send, "设备证书身份校验失败".into()).await;
        return Ok(());
    }

    let (
        trusted_perms,
        require_manual,
        host_identity,
        host_name,
        preferred_codec,
        audio_allowed,
        clipboard_global,
        terminal_global,
    ) = {
        let cfg = state.config.read();
        (
            cfg.trusted_device_permissions(&peer_cert_pk),
            cfg.require_manual_approval,
            cfg.identity()?,
            cfg.device_name.clone(),
            cfg.preferred_codec,
            cfg.audio_enabled,
            cfg.clipboard_sync_enabled,
            cfg.allow_remote_terminal,
        )
    };
    let is_trusted = trusted_perms.is_some();
    let route_label = session.route_kind().label().to_string();
    let source_key = if session.route_kind() == entangle_transport::TransportRouteKind::WanRelayed {
        format!("wan:{device_id}")
    } else {
        format!("quic:{}", session.remote_address().ip())
    };

    // Pre-check brute-force cooldown BEFORE running expensive Argon2id PIN verification
    if !is_trusted
        && let Err(remaining) = state.auth_limiter.check_allowed(&source_key)
    {
        let secs = remaining.as_secs().max(1);
        let reason = format!("尝试过于频繁，请在 {secs} 秒后重试");
        record_audit_event(
            &state,
            &events_tx,
            AuditEventKind::AuthFailed {
                source: source_key,
                route: route_label,
                reason: reason.clone(),
                pin_rotated: false,
            },
        );
        send_auth_rejection(&mut ctrl_send, reason).await;
        return Ok(());
    }

    let method = if is_trusted {
        AuthMethod::TrustedKey
    } else if require_manual {
        AuthMethod::PinAndManualApproval
    } else {
        AuthMethod::PinOrPassword
    };

    let salt = generate_salt();
    write_framed(
        &mut ctrl_send,
        &ControlMessage::AuthChallenge {
            method,
            salt,
            host_device_id: host_identity.device_id().as_str().to_string(),
            host_name: host_name.clone(),
            host_os: OsKind::current(),
            host_public_key: host_identity.public_key_bytes(),
        },
        MAX_CONTROL_FRAME_BYTES,
    )
    .await?;

    let resp: ControlMessage = read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await?;
    let ControlMessage::AuthResponse {
        key_signature,
        pin_proof,
        request_trust,
    } = resp
    else {
        session.close("expected AuthResponse");
        return Ok(());
    };

    // Always verify Ed25519 signature over (tls_exporter || salt)
    if verify_session_challenge(&peer_cert_pk, &tls_exporter, &salt, &key_signature).is_err() {
        send_auth_rejection(&mut ctrl_send, "设备签名校验失败".into()).await;
        return Ok(());
    }

    // Verify PIN or fixed password unless already trusted
    if method != AuthMethod::TrustedKey {
        let Some(proof) = pin_proof else {
            send_auth_rejection(&mut ctrl_send, "需要输入 6 位连接码或访问密码".into()).await;
            return Ok(());
        };

        let pin = state.current_pin.read().clone();
        let fixed_pw = state.config.read().fixed_password.clone();
        let pin_ok = verify_pin_proof(&pin, &salt, &tls_exporter, &proof).unwrap_or(false);
        let fixed_ok = fixed_pw
            .as_deref()
            .filter(|p| !p.is_empty())
            .map(|p| verify_pin_proof(p, &salt, &tls_exporter, &proof).unwrap_or(false))
            .unwrap_or(false);

        if !pin_ok && !fixed_ok {
            let reason = handle_pin_failure(
                &state,
                &events_tx,
                &source_key,
                &route_label,
                "连接码或访问密码不正确",
            );
            send_auth_rejection(&mut ctrl_send, reason).await;
            return Ok(());
        }
        state.auth_limiter.record_success(&source_key);
    }

    // Optional manual consent dialog (supports granular permissions chosen by host user)
    let mut granted_base_perms = trusted_perms.unwrap_or_else(SessionPermissions::full);
    if method == AuthMethod::PinAndManualApproval {
        let req_id = state.next_id.fetch_add(1, Ordering::Relaxed) as u64;
        let (tx, rx) = oneshot::channel();
        state.pending_approvals.write().insert(req_id, tx);
        let _ = events_tx.send(HostEvent::ApprovalRequested(PendingApprovalInfo {
            request_id: req_id,
            device_id: DeviceId(device_id.clone()),
            device_name: device_name.clone(),
            os: controller_os,
            remote_addr: session.remote_address(),
        }));
        let decision = tokio::time::timeout(Duration::from_secs(30), rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(ApprovalDecision {
                allowed: false,
                permissions: SessionPermissions::view_only(),
            });
        state.pending_approvals.write().remove(&req_id);
        if !decision.allowed {
            record_audit_event(
                &state,
                &events_tx,
                AuditEventKind::ApprovalDenied {
                    device_id: device_id.clone(),
                    device_name: device_name.clone(),
                    remote_addr: session.remote_address().to_string(),
                    reason: "被控端拒绝了连接请求或等待超时".into(),
                },
            );
            send_auth_rejection(&mut ctrl_send, "被控端拒绝了连接请求或等待超时".into()).await;
            return Ok(());
        }
        granted_base_perms = decision.permissions;
    }

    if request_trust && !is_trusted {
        let mut cfg = state.config.write();
        cfg.add_trusted_device_with_permissions(
            DeviceId(device_id.clone()),
            device_name.clone(),
            controller_os,
            peer_cert_pk,
            granted_base_perms,
        );
        let _ = state.store.save(&cfg);
    }

    // Intersect per-device / approval permissions with host global safety toggles
    let effective_perms = SessionPermissions {
        allow_input: granted_base_perms.allow_input,
        allow_file_transfer: granted_base_perms.allow_file_transfer,
        allow_clipboard: granted_base_perms.allow_clipboard && clipboard_global,
        allow_audio: granted_base_perms.allow_audio && audio_allowed,
        allow_terminal: granted_base_perms.allow_terminal && terminal_global,
    };

    let mut initial_virtual_display: Option<VirtualDisplayGuard> = None;
    let mut displays = capturer.list_displays().unwrap_or_default();
    if displays.is_empty() && !supports_v3 {
        match capturer.create_virtual_display() {
            Ok(Some(guard)) => {
                tracing::info!(
                    "headless host detected: auto-created virtual display (id={})",
                    guard.display_id()
                );
                let v_id = guard.display_id();
                initial_virtual_display = Some(guard);
                displays = capturer.list_displays().unwrap_or_default();
                if displays.is_empty() {
                    displays = vec![DisplayInfo {
                        id: v_id,
                        name: "Entangle Virtual Display".into(),
                        is_primary: true,
                        origin_x: 0,
                        origin_y: 0,
                        width: 1920,
                        height: 1080,
                        scale_factor: 1.0,
                    }];
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("headless virtual display auto-creation failed: {e}");
            }
        }
    }
    if displays.is_empty() && !supports_v3 {
        displays = vec![DisplayInfo {
            id: 1,
            name: "Primary Display".into(),
            is_primary: true,
            origin_x: 0,
            origin_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        }];
    }

    let caps = HostCapabilities {
        os: OsKind::current(),
        host_name,
        supported_video_codecs: supported_encode_codecs(),
        supports_audio: effective_perms.allow_audio,
        supports_file_transfer: effective_perms.allow_file_transfer,
        supports_clipboard: effective_perms.allow_clipboard,
    };

    write_framed(
        &mut ctrl_send,
        &ControlMessage::AuthResult {
            accepted: true,
            reason: None,
            capabilities: Some(caps),
            displays: displays.clone(),
        },
        MAX_CONTROL_FRAME_BYTES,
    )
    .await?;

    let mut pending_first_msg: Option<ControlMessage> = None;
    let session_mode = if supports_v3 {
        write_framed(
            &mut ctrl_send,
            &ControlMessage::HostFeatureFlags {
                supports_headless: effective_perms.allow_file_transfer
                    || effective_perms.allow_terminal,
                supports_terminal: effective_perms.allow_terminal,
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await?;
        if supports_v4 {
            write_framed(
                &mut ctrl_send,
                &ControlMessage::SessionPermissionsUpdate(effective_perms),
                MAX_CONTROL_FRAME_BYTES,
            )
            .await?;
        }

        match tokio::time::timeout(
            Duration::from_millis(1_500),
            read_framed::<_, ControlMessage>(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        {
            Ok(Ok(ControlMessage::EnterHeadlessMode)) => SessionMode::Headless,
            Ok(Ok(other)) => {
                pending_first_msg = Some(other);
                SessionMode::Desktop
            }
            Ok(Err(_)) => return Ok(()),
            Err(_) => SessionMode::Desktop,
        }
    } else {
        SessionMode::Desktop
    };

    let session_started_at = Instant::now();
    let session_id = state.next_id.fetch_add(1, Ordering::Relaxed) as u64;
    let ctrl_info = ActiveControllerInfo {
        session_id,
        device_id: DeviceId(device_id.clone()),
        device_name: device_name.clone(),
        os: controller_os,
        remote_addr: session.remote_address(),
        session_mode,
        permissions: effective_perms,
    };
    record_audit_event(
        &state,
        &events_tx,
        AuditEventKind::SessionStarted {
            session_id,
            device_id: device_id.clone(),
            device_name: device_name.clone(),
            os: controller_os,
            route: route_label.clone(),
            remote_addr: session.remote_address().to_string(),
            session_mode: match session_mode {
                SessionMode::Desktop => "Desktop".into(),
                SessionMode::Headless => "Headless".into(),
            },
            permissions: effective_perms,
        },
    );

    // Shared control outbound channel (for Pong, ClipboardSync, DisplayList, VirtualDisplayState, ChatMessage)
    let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::channel::<ControlMessage>(64);

    // Replace any previous active session cleanly
    if let Some((prev, prev_sess)) = state.active_session.write().replace((
        ctrl_info.clone(),
        ActiveSessionHandle::Quic {
            session: session.clone(),
            ctrl_out_tx: ctrl_out_tx.clone(),
            runtime: tokio::runtime::Handle::current(),
            supports_v4,
        },
    )) {
        prev_sess.close("replaced by newer session");
        let _ = events_tx.send(HostEvent::ControllerDisconnected {
            session_id: prev.session_id,
            reason: "新设备接入".into(),
        });
    }
    let _ = events_tx.send(HostEvent::ControllerConnected(ctrl_info.clone()));

    let active_terminals = Arc::new(AtomicUsize::new(0));

    // Headless file/terminal direct session: zero screen capture, zero virtual display,
    // zero video encoding, zero audio loopback, zero cursor/clipboard/input overhead.
    if session_mode == SessionMode::Headless {
        let supports_terminal =
            effective_perms.allow_terminal && state.config.read().allow_remote_terminal;
        write_framed(
            &mut ctrl_send,
            &ControlMessage::HeadlessModeAck {
                supports_file_transfer: effective_perms.allow_file_transfer,
                supports_terminal,
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await?;

        let running = Arc::new(AtomicBool::new(true));
        let ctrl_writer = tokio::spawn(async move {
            while let Some(msg) = ctrl_out_rx.recv().await {
                let is_disconnect = matches!(msg, ControlMessage::Disconnect { .. });
                if write_framed(&mut ctrl_send, &msg, MAX_CONTROL_FRAME_BYTES)
                    .await
                    .is_err()
                {
                    break;
                }
                if is_disconnect {
                    break;
                }
            }
        });

        let stream_session = session.clone();
        let stream_running = running.clone();
        let stream_state = state.clone();
        let stream_events = events_tx.clone();
        let stream_terminals = active_terminals.clone();
        let audit_dev_id = device_id.clone();
        let audit_dev_name = device_name.clone();
        let stream_task = tokio::spawn(async move {
            while stream_running.load(Ordering::Relaxed) {
                let Ok((stream_kind, s_send, s_recv)) = stream_session.accept_bi_stream().await
                else {
                    break;
                };
                let term_running = stream_running.clone();
                let allow_term = effective_perms.allow_terminal
                    && stream_state.config.read().allow_remote_terminal;
                let term_counter = stream_terminals.clone();
                let s_state = stream_state.clone();
                let s_events = stream_events.clone();
                let s_dev_id = audit_dev_id.clone();
                let s_dev_name = audit_dev_name.clone();
                tokio::spawn(async move {
                    match stream_kind {
                        BiStreamKind::FileControl => {
                            if effective_perms.allow_file_transfer {
                                let _ = serve_file_control_stream(s_send, s_recv).await;
                            } else {
                                let _ = reject_file_control_stream(
                                    s_send,
                                    s_recv,
                                    "被控端未授予文件传输权限",
                                )
                                .await;
                            }
                        }
                        BiStreamKind::FileTransfer => {
                            if effective_perms.allow_file_transfer {
                                let (meta, res) =
                                    serve_file_transfer_stream_audited(s_send, s_recv).await;
                                if let Some(info) = meta {
                                    record_audit_event(
                                        &s_state,
                                        &s_events,
                                        AuditEventKind::FileTransferred {
                                            session_id,
                                            device_id: s_dev_id,
                                            device_name: s_dev_name,
                                            direction: format!("{:?}", info.direction),
                                            remote_path: info.remote_path,
                                            bytes: info.bytes,
                                            ok: res.is_ok(),
                                        },
                                    );
                                }
                            } else {
                                let _ = reject_file_transfer_stream(
                                    s_send,
                                    s_recv,
                                    "被控端未授予文件传输权限",
                                )
                                .await;
                            }
                        }
                        BiStreamKind::Terminal => {
                            crate::terminal::serve_terminal_stream(
                                s_send,
                                s_recv,
                                term_running,
                                allow_term,
                                term_counter,
                            )
                            .await;
                        }
                        BiStreamKind::Control | BiStreamKind::ClipboardFile => {}
                    }
                });
            }
        });

        let mut disconnect_reason = "对端已断开".to_string();
        loop {
            let msg: ControlMessage =
                match read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await {
                    Ok(m) => m,
                    Err(_) => break,
                };
            match msg {
                ControlMessage::Ping { seq, sent_at_us } => {
                    let _ = ctrl_out_tx.try_send(ControlMessage::Pong { seq, sent_at_us });
                }
                ControlMessage::ChatMessage(msg) if supports_v4 => {
                    if let Some(clean) = msg.sanitized() {
                        let _ = events_tx.send(HostEvent::ChatMessageReceived {
                            session_id,
                            message: clean,
                        });
                    }
                }
                ControlMessage::Disconnect { reason } => {
                    disconnect_reason = reason;
                    break;
                }
                _ => {}
            }
        }

        running.store(false, Ordering::Relaxed);
        stream_task.abort();
        ctrl_writer.abort();

        let mut active = state.active_session.write();
        if active
            .as_ref()
            .is_some_and(|(info, _)| info.session_id == session_id)
        {
            *active = None;
        }
        drop(active);
        record_audit_event(
            &state,
            &events_tx,
            AuditEventKind::SessionEnded {
                session_id,
                device_id,
                device_name,
                route: route_label,
                duration_secs: session_started_at.elapsed().as_secs(),
                reason: disconnect_reason.clone(),
                auto_locked: false,
            },
        );
        let _ = events_tx.send(HostEvent::ControllerDisconnected {
            session_id,
            reason: disconnect_reason,
        });
        return Ok(());
    }

    // Desktop mode on v3: lazily create a virtual display only if no physical display exists.
    let mut displays_changed_post_auth = false;
    if displays.is_empty() {
        match capturer.create_virtual_display() {
            Ok(Some(guard)) => {
                tracing::info!(
                    "headless host detected: auto-created virtual display (id={})",
                    guard.display_id()
                );
                let v_id = guard.display_id();
                initial_virtual_display = Some(guard);
                displays = capturer.list_displays().unwrap_or_default();
                if displays.is_empty() {
                    displays = vec![DisplayInfo {
                        id: v_id,
                        name: "Entangle Virtual Display".into(),
                        is_primary: true,
                        origin_x: 0,
                        origin_y: 0,
                        width: 1920,
                        height: 1080,
                        scale_factor: 1.0,
                    }];
                }
                displays_changed_post_auth = true;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("headless virtual display auto-creation failed: {e}");
            }
        }
    }
    if displays.is_empty() {
        displays = vec![DisplayInfo {
            id: 1,
            name: "Primary Display".into(),
            is_primary: true,
            origin_x: 0,
            origin_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        }];
        displays_changed_post_auth = true;
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum VirtualDisplayOrigin {
        HeadlessAuto,
        ExclusiveRequested,
    }

    struct ManagedVirtualDisplay {
        guard: VirtualDisplayGuard,
        origin: VirtualDisplayOrigin,
        previous_display_id: Option<u32>,
    }

    enum VirtualDisplayCommand {
        Enable(VirtualDisplaySpec),
        Disable,
    }

    let initial_vdisp_id = initial_virtual_display.as_ref().map(|g| g.display_id());
    let virtual_display_slot = Arc::new(parking_lot::Mutex::new(initial_virtual_display.map(
        |guard| ManagedVirtualDisplay {
            guard,
            origin: VirtualDisplayOrigin::HeadlessAuto,
            previous_display_id: None,
        },
    )));
    let (vdisp_cmd_tx, mut vdisp_cmd_rx) = mpsc::unbounded_channel::<VirtualDisplayCommand>();

    // Shared streaming parameters updated dynamically by control commands & ABR
    #[derive(Debug, Clone, Copy)]
    struct ControllerViewport {
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
        adapt_mode: ResolutionAdaptMode,
        updated_at: Option<Instant>,
    }

    let displays_shared = Arc::new(RwLock::new(displays.clone()));
    let active_display_id = Arc::new(AtomicU32::new(
        displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| displays.first())
            .map(|d| d.id)
            .unwrap_or(1),
    ));
    let extra_display_ids_shared = Arc::new(RwLock::new(Vec::<u32>::new()));
    emit_controlled_displays(
        &events_tx,
        session_id,
        active_display_id.load(Ordering::Relaxed),
        &[],
        virtual_display_slot.lock().as_ref().map(|m| m.guard.display_id()),
        &displays,
    );
    let target_bitrate_kbps = Arc::new(AtomicU32::new(12_000));
    let max_fps = Arc::new(AtomicU8::new(60));
    let viewer_fps = Arc::new(AtomicU8::new(60));
    let viewer_hardware = Arc::new(AtomicBool::new(false));
    let viewer_overloaded = Arc::new(AtomicBool::new(false));
    let scale_percent = Arc::new(AtomicU8::new(100));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    let audio_streaming_enabled = Arc::new(AtomicBool::new(effective_perms.allow_audio));
    let preferred_codec_slot = Arc::new(RwLock::new(preferred_codec));
    let quality_preset_slot = Arc::new(RwLock::new(QualityPreset::Auto));
    let viewport_slot = Arc::new(RwLock::new(ControllerViewport {
        physical_width: 0,
        physical_height: 0,
        scale_factor: 1.0,
        adapt_mode: ResolutionAdaptMode::ViewportScale,
        updated_at: None,
    }));
    let chroma_mode_slot = Arc::new(RwLock::new(ChromaMode::Yuv420));
    let display_mode_mgr = Arc::new(parking_lot::Mutex::new(DisplayModeManager::new()));
    let running = Arc::new(AtomicBool::new(true));

    if displays_changed_post_auth {
        let _ = ctrl_out_tx.try_send(ControlMessage::DisplayList(displays.clone()));
    }
    if supports_v3 {
        let vdisp_supported =
            capturer.supports_virtual_display() && state.config.read().allow_virtual_display;
        let _ = ctrl_out_tx.try_send(ControlMessage::VirtualDisplayState {
            supported: vdisp_supported,
            active: initial_vdisp_id.is_some(),
            display_id: initial_vdisp_id,
            reason: None,
        });
    }
    let ctrl_writer = tokio::spawn(async move {
        while let Some(msg) = ctrl_out_rx.recv().await {
            let is_disconnect = matches!(msg, ControlMessage::Disconnect { .. });
            if write_framed(&mut ctrl_send, &msg, MAX_CONTROL_FRAME_BYTES)
                .await
                .is_err()
            {
                break;
            }
            if is_disconnect {
                break;
            }
        }
    });

    // Per-session file clipboard vault (authorizes only files copied by this host)
    let clipboard_vault = ClipboardFileVault::new();
    let clipboard_staging_root = create_session_clipboard_staging_dir();

    // Spawn file control / file transfer / clipboard file / terminal stream acceptor
    let file_session = session.clone();
    let file_running = running.clone();
    let file_cb_vault = clipboard_vault.clone();
    let file_state = state.clone();
    let file_events = events_tx.clone();
    let file_terminals = active_terminals.clone();
    let file_dev_id = device_id.clone();
    let file_dev_name = device_name.clone();
    let file_task = tokio::spawn(async move {
        while file_running.load(Ordering::Relaxed) {
            let Ok((stream_kind, s_send, s_recv)) = file_session.accept_bi_stream().await else {
                break;
            };
            let vault = file_cb_vault.clone();
            let term_running = file_running.clone();
            let allow_term =
                effective_perms.allow_terminal && file_state.config.read().allow_remote_terminal;
            let term_counter = file_terminals.clone();
            let f_state = file_state.clone();
            let f_events = file_events.clone();
            let f_dev_id = file_dev_id.clone();
            let f_dev_name = file_dev_name.clone();
            tokio::spawn(async move {
                match stream_kind {
                    BiStreamKind::FileControl => {
                        if effective_perms.allow_file_transfer {
                            let _ = serve_file_control_stream(s_send, s_recv).await;
                        } else {
                            let _ = reject_file_control_stream(
                                s_send,
                                s_recv,
                                "被控端未授予文件传输权限",
                            )
                            .await;
                        }
                    }
                    BiStreamKind::FileTransfer => {
                        if effective_perms.allow_file_transfer {
                            let (meta, res) =
                                serve_file_transfer_stream_audited(s_send, s_recv).await;
                            if let Some(info) = meta {
                                record_audit_event(
                                    &f_state,
                                    &f_events,
                                    AuditEventKind::FileTransferred {
                                        session_id,
                                        device_id: f_dev_id,
                                        device_name: f_dev_name,
                                        direction: format!("{:?}", info.direction),
                                        remote_path: info.remote_path,
                                        bytes: info.bytes,
                                        ok: res.is_ok(),
                                    },
                                );
                            }
                        } else {
                            let _ = reject_file_transfer_stream(
                                s_send,
                                s_recv,
                                "被控端未授予文件传输权限",
                            )
                            .await;
                        }
                    }
                    BiStreamKind::ClipboardFile => {
                        if effective_perms.allow_clipboard {
                            let _ = serve_clipboard_file_stream(s_send, s_recv, vault).await;
                        }
                    }
                    BiStreamKind::Terminal => {
                        crate::terminal::serve_terminal_stream(
                            s_send,
                            s_recv,
                            term_running,
                            allow_term,
                            term_counter,
                        )
                        .await;
                    }
                    BiStreamKind::Control => {}
                }
            });
        }
    });

    // Stage 3-way pipelined video path:
    //   [Hardware Capture Stream (DXGI / SCStream)]
    //        -> [Dedicated Blocking Encode Thread (zero-copy + buffer pool reuse)]
    //        -> [Async QUIC Sender Task (coalesced uni-stream writes)]
    let (vid_tx, mut vid_rx) = mpsc::channel::<QueuedVideoFrame>(3);
    let send_session = session.clone();
    let send_running = running.clone();
    let video_send_task = tokio::spawn(async move {
        while let Some(QueuedVideoFrame {
            header,
            data,
            queued_at,
        }) = vid_rx.recv().await
        {
            if let Some(queued) = queued_at {
                tracing::trace!(target: "entangle_video", display_id = header.display_id,
                    frame_id = header.frame_id, send_queue_us = queued.elapsed().as_micros() as u64,
                    "dequeued encoded frame");
            }
            if send_session.send_video_frame(&header, &data).await.is_err() {
                send_running.store(false, Ordering::Relaxed);
                break;
            }
        }
    });

    let vid_tx_extra = vid_tx.clone();
    let vid_session = session.clone();
    let vid_running = running.clone();
    let vid_capturer = capturer.clone();
    let vid_displays = displays_shared.clone();
    let vid_ctrl_tx = ctrl_out_tx.clone();
    let vid_display = active_display_id.clone();
    let vid_extra_displays = extra_display_ids_shared.clone();
    let vid_events = events_tx.clone();
    let vid_bitrate = target_bitrate_kbps.clone();
    let vid_fps = max_fps.clone();
    let vid_viewer_fps = viewer_fps.clone();
    let vid_viewer_hardware = viewer_hardware.clone();
    let vid_viewer_overloaded = viewer_overloaded.clone();
    let vid_scale = scale_percent.clone();
    let vid_force_kf = force_keyframe.clone();
    let vid_codec_slot = preferred_codec_slot.clone();
    let vid_quality_slot = quality_preset_slot.clone();
    let vid_viewport_slot = viewport_slot.clone();
    let vid_chroma_slot = chroma_mode_slot.clone();
    let vid_mode_mgr = display_mode_mgr.clone();
    let vid_virtual_display = virtual_display_slot.clone();
    let vid_state = state.clone();

    let video_task = tokio::task::spawn_blocking(move || {
        let mut frame_id: u64 = 1;
        let started = Instant::now();
        let mut last_abr_tick = Instant::now();
        let mut abr = AbrController::new(*vid_quality_slot.read());
        let mut refresh = HighRefresh::default();
        let mut local_ceiling = 60;
        let mut refresh_display = None;
        let mut refresh_peer = None;
        let mut capture_limit = 120;
        let mut reported_fps = 0;
        let mut last_network = (0, 0);
        let mut processing_frames = 0u32;
        let mut slow_frames = 0u32;
        let mut sender_pressured = false;
        let mut local_pressure_ticks = 0u8;
        let mut local_recovery_ticks = 0u8;
        let mut encoder = ResilientVideoEncoder::new(*vid_codec_slot.read());

        let mut active_stream: Option<Box<dyn CaptureStream>> = None;
        let mut stream_fps_cap: u8 = 0;
        let mut streaming_supported = true;

        let mut last_applied_display_match: Option<(u32, u32, u32)> = None;
        let mut last_applied_vdisp_spec: Option<(u32, u32, u32)> = None;
        let mut last_raw_frame: Option<(u32, u32, Vec<u8>)> = None;
        let mut last_activity_at = Instant::now();
        let mut last_encoded_at: Option<Instant> = None;
        let mut last_fp: u64 = 0;
        let mut last_dims: (u32, u32) = (0, 0);
        let mut still_refined = false;

        let recycle_saved =
            |stream: &Option<Box<dyn CaptureStream>>, slot: &mut Option<(u32, u32, Vec<u8>)>| {
                if let Some((_, _, buf)) = slot.take()
                    && let Some(s) = stream.as_ref()
                {
                    s.recycle_buffer(buf);
                }
            };

        while vid_running.load(Ordering::Relaxed) {
            let frame_start = Instant::now();

            // Drain any pending exclusive virtual display enable/disable requests on this thread
            // so `active_stream` is always torn down cleanly before creating/dropping the display.
            let mut latest_vdisp_cmd = None;
            while let Ok(cmd) = vdisp_cmd_rx.try_recv() {
                latest_vdisp_cmd = Some(cmd);
            }
            if let Some(cmd) = latest_vdisp_cmd {
                let allow_vdisp = vid_state.config.read().allow_virtual_display;
                let supported_now = vid_capturer.supports_virtual_display() && allow_vdisp;
                match cmd {
                    VirtualDisplayCommand::Enable(spec) => {
                        if !supported_now {
                            let _ = vid_ctrl_tx.try_send(ControlMessage::VirtualDisplayState {
                                supported: false,
                                active: false,
                                display_id: None,
                                reason: Some("被控端未开启或暂不支持主动独享虚拟屏".into()),
                            });
                        } else {
                            // Never disturb physical display modes when activating exclusive virtual display.
                            if last_applied_display_match.take().is_some() {
                                vid_mode_mgr.lock().restore_all();
                            }
                            recycle_saved(&active_stream, &mut last_raw_frame);
                            active_stream = None;

                            let existing_vdisp_id = {
                                let mut slot = vid_virtual_display.lock();
                                if let Some(managed) = slot.as_mut() {
                                    managed.origin = VirtualDisplayOrigin::ExclusiveRequested;
                                    let _ = managed.guard.reconfigure(spec);
                                    Some(managed.guard.display_id())
                                } else {
                                    None
                                }
                            };

                            if let Some(v_id) = existing_vdisp_id {
                                let mut updated = vid_capturer.list_displays().unwrap_or_default();
                                if !updated.iter().any(|d| d.id == v_id) {
                                    let p = vid_virtual_display
                                        .lock()
                                        .as_ref()
                                        .map(|m| m.guard.params());
                                    if let Some(p) = p {
                                        updated.push(DisplayInfo {
                                            id: v_id,
                                            name: "Entangle Virtual Display".into(),
                                            is_primary: updated.is_empty(),
                                            origin_x: 0,
                                            origin_y: 0,
                                            width: p.pixel_width,
                                            height: p.pixel_height,
                                            scale_factor: if p.hidpi { 2.0 } else { 1.0 },
                                        });
                                    }
                                }
                                vid_display.store(v_id, Ordering::Relaxed);
                                *vid_displays.write() = updated.clone();
                                emit_controlled_displays(
                                    &vid_events,
                                    session_id,
                                    v_id,
                                    &vid_extra_displays.read(),
                                    Some(v_id),
                                    &updated,
                                );
                                last_applied_vdisp_spec = Some((
                                    spec.physical_width,
                                    spec.physical_height,
                                    spec.scale_factor.to_bits(),
                                ));
                                streaming_supported = true;
                                vid_force_kf.store(true, Ordering::Relaxed);
                                let _ = vid_ctrl_tx.try_send(ControlMessage::DisplayList(updated));
                                let _ = vid_ctrl_tx.try_send(ControlMessage::VirtualDisplayState {
                                    supported: true,
                                    active: true,
                                    display_id: Some(v_id),
                                    reason: None,
                                });
                            } else {
                                let prev_disp = Some(vid_display.load(Ordering::Relaxed));
                                match vid_capturer.create_virtual_display_with_spec(spec) {
                                    Ok(Some(guard)) => {
                                        let v_id = guard.display_id();
                                        let params = guard.params();
                                        *vid_virtual_display.lock() = Some(ManagedVirtualDisplay {
                                            guard,
                                            origin: VirtualDisplayOrigin::ExclusiveRequested,
                                            previous_display_id: prev_disp,
                                        });
                                        let mut updated =
                                            vid_capturer.list_displays().unwrap_or_default();
                                        if !updated.iter().any(|d| d.id == v_id) {
                                            updated.push(DisplayInfo {
                                                id: v_id,
                                                name: "Entangle Virtual Display".into(),
                                                is_primary: updated.is_empty(),
                                                origin_x: 0,
                                                origin_y: 0,
                                                width: params.pixel_width,
                                                height: params.pixel_height,
                                                scale_factor: if params.hidpi { 2.0 } else { 1.0 },
                                            });
                                        }
                                        vid_display.store(v_id, Ordering::Relaxed);
                                        *vid_displays.write() = updated.clone();
                                        emit_controlled_displays(
                                            &vid_events,
                                            session_id,
                                            v_id,
                                            &vid_extra_displays.read(),
                                            Some(v_id),
                                            &updated,
                                        );
                                        last_applied_vdisp_spec = Some((
                                            spec.physical_width,
                                            spec.physical_height,
                                            spec.scale_factor.to_bits(),
                                        ));
                                        streaming_supported = true;
                                        vid_force_kf.store(true, Ordering::Relaxed);
                                        let _ = vid_ctrl_tx
                                            .try_send(ControlMessage::DisplayList(updated));
                                        let _ = vid_ctrl_tx.try_send(
                                            ControlMessage::VirtualDisplayState {
                                                supported: true,
                                                active: true,
                                                display_id: Some(v_id),
                                                reason: None,
                                            },
                                        );
                                    }
                                    Ok(None) => {
                                        let _ = vid_ctrl_tx.try_send(
                                            ControlMessage::VirtualDisplayState {
                                                supported: false,
                                                active: false,
                                                display_id: None,
                                                reason: Some("当前系统暂不支持主动独享虚拟屏".into()),
                                            },
                                        );
                                    }
                                    Err(e) => {
                                        tracing::warn!("exclusive virtual display creation failed: {e}");
                                        let _ = vid_ctrl_tx.try_send(
                                            ControlMessage::VirtualDisplayState {
                                                supported: true,
                                                active: false,
                                                display_id: None,
                                                reason: Some(format!("创建独享虚拟屏失败: {e}")),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    VirtualDisplayCommand::Disable => {
                        let current_vdisp = vid_virtual_display
                            .lock()
                            .as_ref()
                            .map(|m| (m.guard.display_id(), m.previous_display_id));
                        if let Some((v_id, prev_disp)) = current_vdisp {
                            let all_now = vid_capturer.list_displays().unwrap_or_default();
                            let physical_others: Vec<DisplayInfo> =
                                all_now.into_iter().filter(|d| d.id != v_id).collect();
                            if physical_others.is_empty() {
                                let _ = vid_ctrl_tx.try_send(ControlMessage::VirtualDisplayState {
                                    supported: supported_now,
                                    active: true,
                                    display_id: Some(v_id),
                                    reason: Some(
                                        "当前被控机无物理显示器，无法关闭唯一虚拟屏".into(),
                                    ),
                                });
                            } else {
                                // Stop capture stream first so ScreenCaptureKit releases the virtual display cleanly.
                                recycle_saved(&active_stream, &mut last_raw_frame);
                                active_stream = None;

                                let fallback_id = prev_disp
                                    .filter(|id| physical_others.iter().any(|d| d.id == *id))
                                    .or_else(|| {
                                        physical_others
                                            .iter()
                                            .find(|d| d.is_primary)
                                            .map(|d| d.id)
                                    })
                                    .or_else(|| physical_others.first().map(|d| d.id))
                                    .unwrap_or(1);

                                vid_display.store(fallback_id, Ordering::Relaxed);
                                last_applied_vdisp_spec = None;
                                // Drop guard to tear down the virtual display on WindowServer.
                                vid_virtual_display.lock().take();

                                // Poll briefly until WindowServer removes the virtual display from active list.
                                let wait_until = Instant::now() + Duration::from_millis(400);
                                let mut refreshed =
                                    vid_capturer.list_displays().unwrap_or_else(|_| physical_others.clone());
                                while refreshed.iter().any(|d| d.id == v_id)
                                    && Instant::now() < wait_until
                                {
                                    std::thread::sleep(Duration::from_millis(35));
                                    if let Ok(list) = vid_capturer.list_displays() {
                                        refreshed = list;
                                    }
                                }
                                refreshed.retain(|d| d.id != v_id);
                                if refreshed.is_empty() {
                                    refreshed = physical_others;
                                }
                                *vid_displays.write() = refreshed.clone();
                                emit_controlled_displays(
                                    &vid_events,
                                    session_id,
                                    fallback_id,
                                    &vid_extra_displays.read(),
                                    None,
                                    &refreshed,
                                );
                                streaming_supported = true;
                                vid_force_kf.store(true, Ordering::Relaxed);
                                let _ = vid_ctrl_tx.try_send(ControlMessage::DisplayList(refreshed));
                                let _ = vid_ctrl_tx.try_send(ControlMessage::VirtualDisplayState {
                                    supported: supported_now,
                                    active: false,
                                    display_id: None,
                                    reason: None,
                                });
                            }
                        } else {
                            let _ = vid_ctrl_tx.try_send(ControlMessage::VirtualDisplayState {
                                supported: supported_now,
                                active: false,
                                display_id: None,
                                reason: None,
                            });
                        }
                    }
                }
            }

            let display_id = vid_display.load(Ordering::Relaxed);
            let quality = *vid_quality_slot.read();
            let want_codec = *vid_codec_slot.read();
            let viewer_limit = vid_viewer_fps.load(Ordering::Relaxed);
            let encoder_limit = if supports_high_refresh
                && viewer_limit >= 90
                && vid_viewer_hardware.load(Ordering::Relaxed)
                && streaming_supported
                && matches!(quality, QualityPreset::Auto | QualityPreset::Ultra)
            {
                encoder.refresh_limit(want_codec)
            } else {
                60
            };
            let eligible = encoder_limit >= 90;

            // Periodic 1 Hz ABR adjustment
            if last_abr_tick.elapsed() >= Duration::from_secs(1) {
                last_abr_tick = Instant::now();
                let metrics = vid_session.metrics();
                let was_high = refresh.fps() > 60;
                let was_local = local_ceiling > 60;
                if refresh_display != Some(display_id) {
                    capture_limit = 120;
                }
                refresh_display = Some(display_id);
                refresh_peer = if eligible {
                    vid_session.local_direct_peer()
                } else {
                    None
                };
                local_ceiling = if refresh_peer.is_some() {
                    vid_capturer
                        .display_refresh_rate(display_id)
                        .map_or(60, |hz| {
                            refresh_tier(match hz.round() as u8 {
                                119 => 120,
                                89 => 90,
                                hz => hz,
                            })
                        })
                } else {
                    60
                };
                let host_pressure = sender_pressured
                    || (processing_frames >= 6
                        && slow_frames.saturating_mul(5) >= processing_frames);
                let client_pressure = vid_viewer_overloaded.load(Ordering::Relaxed);
                let link_pressure = metrics.rtt_ms > 45.0
                    || metrics.lost_packets.saturating_sub(last_network.0) >= 5
                    || metrics.congestion_events > last_network.1;
                last_network = (metrics.lost_packets, metrics.congestion_events);
                processing_frames = 0;
                slow_frames = 0;
                sender_pressured = false;

                if abr.preset() != quality
                    || (quality == QualityPreset::Ultra && was_local && local_ceiling == 60)
                {
                    let t = abr.set_preset(quality);
                    vid_bitrate.store(t.bitrate_kbps, Ordering::Relaxed);
                    vid_fps.store(t.max_fps, Ordering::Relaxed);
                    vid_scale.store(t.scale_percent, Ordering::Relaxed);
                } else if was_high {
                    // Shed high-refresh load first. Let ordinary ABR adapt resolution only
                    // if the link is still under pressure after returning to 60 fps.
                    abr.observe_network(&metrics);
                } else if let Some(t) = abr.update_for_session(&metrics, local_ceiling > 60) {
                    vid_bitrate.store(t.bitrate_kbps, Ordering::Relaxed);
                    vid_fps.store(t.max_fps, Ordering::Relaxed);
                    vid_scale.store(t.scale_percent, Ordering::Relaxed);
                }

                if local_ceiling == 60 {
                    local_pressure_ticks = 0;
                    local_recovery_ticks = 0;
                } else if !was_high && (host_pressure || client_pressure) {
                    local_pressure_ticks = local_pressure_ticks.saturating_add(1);
                    local_recovery_ticks = 0;
                } else if !host_pressure && !client_pressure {
                    local_recovery_ticks = local_recovery_ticks.saturating_add(1);
                    if local_recovery_ticks >= 3 {
                        local_pressure_ticks = 0;
                    }
                }

                let ceiling = if vid_fps.load(Ordering::Relaxed) >= 60 && local_pressure_ticks < 2 {
                    local_ceiling
                        .min(viewer_limit)
                        .min(capture_limit)
                        .min(encoder_limit)
                } else {
                    60
                };
                refresh.update(ceiling, host_pressure || client_pressure || link_pressure);
            }

            let vp = *vid_viewport_slot.read();
            let base_fps = vid_fps.load(Ordering::Relaxed).clamp(5, 60);
            let viewer_cap = viewer_limit.clamp(5, 120);
            let capped_base_fps = base_fps.min(viewer_cap);
            let ceiling = if eligible
                && viewer_cap > 60
                && refresh_display == Some(display_id)
                && base_fps == 60
                && (refresh.fps() == 60 || refresh_peer == Some(vid_session.remote_address()))
            {
                viewer_cap.min(capture_limit).min(encoder_limit)
            } else {
                60
            };
            refresh.limit(ceiling);
            let fps = if refresh.fps() > 60 && viewer_cap > 60 {
                refresh.fps().min(viewer_cap)
            } else if local_pressure_ticks >= 2 {
                capped_base_fps.min(30)
            } else {
                capped_base_fps
            };
            if supports_high_refresh
                && fps != reported_fps
                && vid_ctrl_tx
                    .try_send(ControlMessage::VideoFrameRate { target_fps: fps })
                    .is_ok()
            {
                tracing::debug!(display_id, fps, "desktop stream frame-rate target changed");
                reported_fps = fps;
            }

            let active_virtual_info = vid_virtual_display
                .lock()
                .as_ref()
                .map(|m| (m.guard.display_id(), m.origin));
            let viewing_virtual_display =
                active_virtual_info.is_some_and(|(v_id, _)| v_id == display_id);
            let should_auto_reconfigure_virtual = active_virtual_info.is_some_and(|(v_id, orig)| {
                v_id == display_id
                    && (orig == VirtualDisplayOrigin::ExclusiveRequested
                        || vp.adapt_mode == ResolutionAdaptMode::MatchDisplay)
            });

            // Live in-place resolution & HiDPI adaptation for the active virtual display (debounced 400ms).
            // Preserves the same display_id so windows on the virtual screen are never displaced.
            if should_auto_reconfigure_virtual {
                let settled = vp
                    .updated_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(400));
                if settled && vp.physical_width >= 640 && vp.physical_height >= 400 {
                    let spec_key = (
                        vp.physical_width,
                        vp.physical_height,
                        vp.scale_factor.to_bits(),
                    );
                    if last_applied_vdisp_spec != Some(spec_key) {
                        let spec = VirtualDisplaySpec::new(
                            vp.physical_width,
                            vp.physical_height,
                            vp.scale_factor,
                        );
                        recycle_saved(&active_stream, &mut last_raw_frame);
                        active_stream = None;
                        let reconfigured = vid_virtual_display
                            .lock()
                            .as_mut()
                            .and_then(|m| m.guard.reconfigure(spec).ok())
                            .unwrap_or(false);
                        last_applied_vdisp_spec = Some(spec_key);
                        if reconfigured {
                            if let Ok(updated_displays) = vid_capturer.list_displays() {
                                *vid_displays.write() = updated_displays.clone();
                                let _ = vid_ctrl_tx
                                    .try_send(ControlMessage::DisplayList(updated_displays));
                            }
                            vid_force_kf.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }

            // Optional host OS physical display resolution matching (debounced 400ms).
            // Skipped when viewing a virtual display so physical monitors are never disturbed.
            if !viewing_virtual_display && vp.adapt_mode == ResolutionAdaptMode::MatchDisplay {
                let settled = vp
                    .updated_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(400));
                if settled && vp.physical_width >= 640 && vp.physical_height >= 400 {
                    let target_key = (display_id, vp.physical_width, vp.physical_height);
                    if last_applied_display_match != Some(target_key) {
                        let switched = vid_mode_mgr
                            .lock()
                            .match_viewport(
                                display_id,
                                vp.physical_width,
                                vp.physical_height,
                                vp.scale_factor,
                            )
                            .unwrap_or(false);
                        last_applied_display_match = Some(target_key);
                        if switched {
                            // Restart capture stream so DXGI/SCStream binds to the new monitor resolution
                            recycle_saved(&active_stream, &mut last_raw_frame);
                            active_stream = None;
                            if let Ok(updated_displays) = vid_capturer.list_displays() {
                                *vid_displays.write() = updated_displays.clone();
                                emit_controlled_displays(
                                    &vid_events,
                                    session_id,
                                    display_id,
                                    &vid_extra_displays.read(),
                                    vid_virtual_display
                                        .lock()
                                        .as_ref()
                                        .map(|m| m.guard.display_id()),
                                    &updated_displays,
                                );
                                let _ = vid_ctrl_tx
                                    .try_send(ControlMessage::DisplayList(updated_displays));
                            }
                            vid_force_kf.store(true, Ordering::Relaxed);
                        }
                    }
                }
            } else if last_applied_display_match.take().is_some() {
                vid_mode_mgr.lock().restore_all();
                recycle_saved(&active_stream, &mut last_raw_frame);
                active_stream = None;
                if let Ok(updated_displays) = vid_capturer.list_displays() {
                    *vid_displays.write() = updated_displays.clone();
                    emit_controlled_displays(
                        &vid_events,
                        session_id,
                        display_id,
                        &vid_extra_displays.read(),
                        vid_virtual_display
                            .lock()
                            .as_ref()
                            .map(|m| m.guard.display_id()),
                        &updated_displays,
                    );
                    let _ = vid_ctrl_tx.try_send(ControlMessage::DisplayList(updated_displays));
                }
                vid_force_kf.store(true, Ordering::Relaxed);
            }

            // Open or reopen persistent hardware capture stream when display or FPS cap changes
            if streaming_supported {
                let need_reopen = match active_stream.as_ref() {
                    None => true,
                    Some(s) => s.display_id() != display_id || stream_fps_cap != fps,
                };
                if need_reopen {
                    recycle_saved(&active_stream, &mut last_raw_frame);
                    active_stream = None;
                    match vid_capturer.open_desktop_stream(display_id, fps) {
                        Ok(Some(s)) => {
                            active_stream = Some(s);
                            stream_fps_cap = fps;
                            vid_force_kf.store(true, Ordering::Relaxed);
                        }
                        Ok(None) => {
                            streaming_supported = false;
                        }
                        Err(MediaError::DisplayNotFound(_)) => {
                            // Physical display was unplugged mid-session: switch to another
                            // remaining display or spin up a headless virtual display on macOS.
                            let mut current_displays =
                                vid_capturer.list_displays().unwrap_or_default();
                            if current_displays.is_empty()
                                && vid_virtual_display.lock().is_none()
                                && let Ok(Some(guard)) = vid_capturer.create_virtual_display()
                            {
                                let v_id = guard.display_id();
                                tracing::info!(
                                    "last monitor unplugged mid-session: auto-created virtual display (id={v_id})"
                                );
                                *vid_virtual_display.lock() = Some(ManagedVirtualDisplay {
                                    guard,
                                    origin: VirtualDisplayOrigin::HeadlessAuto,
                                    previous_display_id: None,
                                });
                                current_displays = vid_capturer.list_displays().unwrap_or_default();
                                if current_displays.is_empty() {
                                    current_displays = vec![DisplayInfo {
                                        id: v_id,
                                        name: "Entangle Virtual Display".into(),
                                        is_primary: true,
                                        origin_x: 0,
                                        origin_y: 0,
                                        width: 1920,
                                        height: 1080,
                                        scale_factor: 1.0,
                                    }];
                                }
                            }
                            if let Some(target) = current_displays
                                .iter()
                                .find(|d| d.is_primary)
                                .or_else(|| current_displays.first())
                            {
                                let next_id = target.id;
                                vid_display.store(next_id, Ordering::Relaxed);
                                *vid_displays.write() = current_displays.clone();
                                emit_controlled_displays(
                                    &vid_events,
                                    session_id,
                                    next_id,
                                    &vid_extra_displays.read(),
                                    vid_virtual_display
                                        .lock()
                                        .as_ref()
                                        .map(|m| m.guard.display_id()),
                                    &current_displays,
                                );
                                let _ = vid_ctrl_tx
                                    .try_send(ControlMessage::DisplayList(current_displays));
                                vid_force_kf.store(true, Ordering::Relaxed);
                                std::thread::sleep(Duration::from_millis(50));
                                continue;
                            }
                            tracing::warn!(
                                "display {display_id} unavailable and no fallback display found"
                            );
                            streaming_supported = false;
                        }
                        Err(e) => {
                            if fps > 60 {
                                tracing::info!(
                                    fps,
                                    "high-refresh capture unavailable, lowering tier: {e}"
                                );
                                capture_limit = if fps == 120 { 90 } else { 60 };
                                continue;
                            }
                            tracing::warn!(
                                "hardware capture stream open failed, using fallback: {e}"
                            );
                            streaming_supported = false;
                        }
                    }
                }
            }

            let pts_us = started.elapsed().as_micros() as u64;
            let chroma_mode = *vid_chroma_slot.read();
            let scale = vid_scale
                .load(Ordering::Relaxed)
                .min(if local_pressure_ticks >= 4 { 75 } else { 100 });
            let refine_delay = if chroma_mode == ChromaMode::Yuv444 {
                Duration::from_millis(140)
            } else {
                Duration::from_millis(280)
            };

            let next_captured = if let Some(stream) = active_stream.as_mut() {
                let wait = if !still_refined && last_raw_frame.is_some() {
                    refine_delay
                        .saturating_sub(last_activity_at.elapsed())
                        .clamp(Duration::from_millis(10), Duration::from_millis(60))
                } else {
                    Duration::from_millis(50)
                };
                match stream.next_frame(wait, pts_us) {
                    Ok(NextFrame::Frame(f)) => Some(f),
                    Ok(NextFrame::Timeout) => None,
                    Err(e) => {
                        tracing::info!("capture stream ended ({e}); reopening");
                        recycle_saved(&active_stream, &mut last_raw_frame);
                        active_stream = None;
                        std::thread::sleep(Duration::from_millis(30));
                        continue;
                    }
                }
            } else {
                vid_capturer.capture_frame(display_id, pts_us).ok()
            };

            let is_streaming = active_stream.is_some();

            if let Some(frame) = next_captured {
                let measure = local_ceiling > 60;
                let processing_started = measure.then(Instant::now);
                let trace = tracing::enabled!(target: "entangle_video", tracing::Level::TRACE);
                let trace_received = trace.then(Instant::now);
                if fps > 60 && vid_tx.capacity() == 0 {
                    // Skip before encoding so the receiver keeps a complete reference chain.
                    sender_pressured = true;
                    if let Some(s) = active_stream.as_ref() {
                        s.recycle_buffer(frame.rgba);
                    }
                    continue;
                }
                let force_kf = vid_force_kf.swap(false, Ordering::Relaxed) || frame_id == 1;
                // Hard frame-interval gate: guarantees the user's lower FPS cap (<60) is strictly
                // respected even on VSync-driven capture backends (e.g. Windows DXGI).
                if is_streaming
                    && fps < 60
                    && !force_kf
                    && last_encoded_at.is_some_and(|t| {
                        t.elapsed() < Duration::from_micros(900_000 / u64::from(fps))
                    })
                {
                    if let Some(s) = active_stream.as_ref() {
                        s.recycle_buffer(frame.rgba);
                    }
                    continue;
                }
                let (tw, th) = match vp.adapt_mode {
                    ResolutionAdaptMode::ViewportScale
                        if vp.physical_width >= 64 && vp.physical_height >= 64 =>
                    {
                        compute_viewport_target_dims(
                            frame.width,
                            frame.height,
                            vp.physical_width,
                            vp.physical_height,
                            scale,
                        )
                    }
                    _ => {
                        let pct = scale.clamp(25, 100);
                        if pct == 100 {
                            (frame.width & !1, frame.height & !1)
                        } else {
                            (
                                (((frame.width as u64 * pct as u64) / 100) as u32 & !1).max(64),
                                (((frame.height as u64 * pct as u64) / 100) as u32 & !1).max(64),
                            )
                        }
                    }
                };

                // Zero-copy borrow when frame dimensions already match target!
                let (sw, sh, rgba) =
                    scale_rgba_cow(&frame.rgba, frame.width, frame.height, tw, th);

                // Keep ABR bitrate budget proportional to actual encoded resolution
                if let Some(t) = abr.set_source_dimensions(sw, sh) {
                    vid_bitrate.store(t.bitrate_kbps, Ordering::Relaxed);
                    vid_fps.store(t.max_fps, Ordering::Relaxed);
                    vid_scale.store(t.scale_percent, Ordering::Relaxed);
                }

                let raw_bitrate = vid_bitrate.load(Ordering::Relaxed);
                let bitrate = scale_bitrate_for_fps(raw_bitrate, base_fps, fps);

                // In hardware streaming mode (DXGI / SCStream), every delivered frame is an OS
                // compositor update; skip expensive fingerprinting unless using polling fallback.
                let frame_changed = if is_streaming {
                    true
                } else {
                    let fp = frame_fingerprint(&rgba, sw, sh);
                    let changed = force_kf || fp != last_fp || (sw, sh) != last_dims || frame_id == 1;
                    if changed {
                        last_fp = fp;
                    }
                    changed
                };

                if frame_changed {
                    last_dims = (sw, sh);
                    last_activity_at = Instant::now();
                    still_refined = false;

                    if let Some(pkt) =
                        encoder.encode(want_codec, &rgba, sw, sh, bitrate, fps, force_kf)
                    {
                        last_encoded_at = Some(Instant::now());
                        if let Some(received) = trace_received {
                            let captured_work = active_stream
                                .as_ref()
                                .map_or(Duration::ZERO, |s| s.frame_processing_time());
                            tracing::trace!(target: "entangle_video", display_id, frame_id, fps,
                                capture_wait_us = received.duration_since(frame_start).as_micros() as u64,
                                capture_convert_us = captured_work.as_micros() as u64,
                                scale_encode_us = received.elapsed().as_micros() as u64,
                                "encoded desktop frame");
                        }
                        let header = VideoFrameHeader {
                            display_id,
                            codec: pkt.codec,
                            frame_id,
                            pts_us,
                            width: pkt.width,
                            height: pkt.height,
                            is_keyframe: pkt.is_keyframe,
                            payload_len: pkt.data.len() as u32,
                        };
                        frame_id += 1;
                        if vid_tx
                            .blocking_send(QueuedVideoFrame::new(header, pkt.data))
                            .is_err()
                        {
                            break;
                        }
                    }

                    // Keep the latest raw frame for zero-copy still-frame refinement by swapping
                    // buffers and recycling the previous one back to the xcap FrameBufferPool!
                    drop(rgba);
                    if let Some((_, _, old_buf)) =
                        last_raw_frame.replace((frame.width, frame.height, frame.rgba))
                        && let Some(s) = active_stream.as_ref()
                    {
                        s.recycle_buffer(old_buf);
                    }
                } else {
                    // Polling fallback received an unchanged frame: recycle buffer and check refinement
                    if let Some(s) = active_stream.as_ref() {
                        s.recycle_buffer(frame.rgba);
                    }
                }
                if let Some(started) = processing_started {
                    processing_frames += 1;
                    let capture_work = active_stream
                        .as_ref()
                        .map_or(Duration::ZERO, |s| s.frame_processing_time());
                    if started.elapsed() + capture_work
                        >= Duration::from_micros(1_000_000 / u64::from(fps))
                    {
                        slow_frames += 1;
                    }
                }
            }

            // Static-screen lossless 4:4:4 refinement (runs once after `refine_delay` of stillness)
            if !still_refined
                && last_activity_at.elapsed() >= refine_delay
                && let Some((rw, rh, ref raw_buf)) = last_raw_frame
            {
                still_refined = true;
                let (tw, th) = match vp.adapt_mode {
                    ResolutionAdaptMode::ViewportScale
                        if vp.physical_width >= 64 && vp.physical_height >= 64 =>
                    {
                        compute_viewport_target_dims(rw, rh, vp.physical_width, vp.physical_height, scale)
                    }
                    _ => (rw & !1, rh & !1),
                };
                let (sw, sh, rgba) = scale_rgba_cow(raw_buf, rw, rh, tw, th);

                let metrics = vid_session.metrics();
                let allow_lossless = want_codec != VideoCodecKind::RawRgba
                    && want_codec != VideoCodecKind::LosslessRgba
                    && (chroma_mode == ChromaMode::Yuv444
                        || (quality != QualityPreset::LowLatency && metrics.rtt_ms < 60.0));

                let mut sent_refined = false;
                if allow_lossless {
                    let max_bytes = if chroma_mode == ChromaMode::Yuv444 {
                        3_500_000usize
                    } else {
                        1_500_000usize
                    };
                    if let Ok(pkt) = LosslessRgbaEncoder::encode_frame(&rgba, sw, sh)
                        && pkt.data.len() <= max_bytes
                    {
                        let header = VideoFrameHeader {
                            display_id,
                            codec: VideoCodecKind::LosslessRgba,
                            frame_id,
                            pts_us,
                            width: pkt.width,
                            height: pkt.height,
                            is_keyframe: true,
                            payload_len: pkt.data.len() as u32,
                        };
                        frame_id += 1;
                        if vid_tx
                            .blocking_send(QueuedVideoFrame::new(header, pkt.data))
                            .is_err()
                        {
                            break;
                        }
                        sent_refined = true;
                    }
                }

                let effective_br =
                    scale_bitrate_for_fps(vid_bitrate.load(Ordering::Relaxed), base_fps, fps);
                if !sent_refined
                    && let Some(pkt) = encoder.encode(
                        want_codec,
                        &rgba,
                        sw,
                        sh,
                        effective_br,
                        fps,
                        true,
                    )
                {
                    let header = VideoFrameHeader {
                        display_id,
                        codec: pkt.codec,
                        frame_id,
                        pts_us,
                        width: pkt.width,
                        height: pkt.height,
                        is_keyframe: pkt.is_keyframe,
                        payload_len: pkt.data.len() as u32,
                    };
                    frame_id += 1;
                    if vid_tx
                        .blocking_send(QueuedVideoFrame::new(header, pkt.data))
                        .is_err()
                    {
                        break;
                    }
                }
            }

            // If controller explicitly requested a keyframe while screen is static, emit it right away
            if vid_force_kf.load(Ordering::Relaxed)
                && still_refined
                && let Some((rw, rh, ref raw_buf)) = last_raw_frame
            {
                vid_force_kf.store(false, Ordering::Relaxed);
                let (tw, th) = match vp.adapt_mode {
                    ResolutionAdaptMode::ViewportScale
                        if vp.physical_width >= 64 && vp.physical_height >= 64 =>
                    {
                        compute_viewport_target_dims(rw, rh, vp.physical_width, vp.physical_height, scale)
                    }
                    _ => (rw & !1, rh & !1),
                };
                let (sw, sh, rgba) = scale_rgba_cow(raw_buf, rw, rh, tw, th);
                let effective_br =
                    scale_bitrate_for_fps(vid_bitrate.load(Ordering::Relaxed), base_fps, fps);
                if let Some(pkt) = encoder.encode(
                    want_codec,
                    &rgba,
                    sw,
                    sh,
                    effective_br,
                    fps,
                    true,
                ) {
                    let header = VideoFrameHeader {
                        display_id,
                        codec: pkt.codec,
                        frame_id,
                        pts_us,
                        width: pkt.width,
                        height: pkt.height,
                        is_keyframe: pkt.is_keyframe,
                        payload_len: pkt.data.len() as u32,
                    };
                    frame_id += 1;
                    if vid_tx
                        .blocking_send(QueuedVideoFrame::new(header, pkt.data))
                        .is_err()
                    {
                        break;
                    }
                }
            }

            // Polling fallback needs manual pacing; hardware streams self-pace via DXGI / SCStream
            if !is_streaming {
                let frame_budget = Duration::from_micros(1_000_000 / fps as u64);
                let elapsed = frame_start.elapsed();
                if elapsed < frame_budget {
                    std::thread::sleep(frame_budget - elapsed);
                }
            }
        }

        recycle_saved(&active_stream, &mut last_raw_frame);
        drop(active_stream);
    });

    // Optional audio loopback streaming task
    let aud_session = session.clone();
    let aud_running = running.clone();
    let aud_enabled = audio_streaming_enabled.clone();
    let audio_task = tokio::spawn(async move {
        if !aud_enabled.load(Ordering::Relaxed) {
            return;
        }
        let (aud_tx, mut aud_rx) = mpsc::channel(32);
        let _capturer = match SystemAudioCapturer::start(aud_tx) {
            Ok(c) => c,
            Err(e) => {
                tracing::info!("system audio loopback unavailable: {e}");
                return;
            }
        };
        while aud_running.load(Ordering::Relaxed) {
            tokio::select! {
                Some(pkt) = aud_rx.recv() => {
                    if aud_enabled.load(Ordering::Relaxed)
                        && aud_session.send_audio_datagram(&pkt).is_err()
                    {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }
    });

    // Clipboard sync bridge on host (only if permitted & enabled)
    let clipboard_enabled = effective_perms.allow_clipboard;
    let clipboard = Arc::new(parking_lot::Mutex::new(if clipboard_enabled && enable_native_input {
        ClipboardBridge::new()
            .ok()
            .map(|b| b.with_staging_root(clipboard_staging_root.clone()))
    } else {
        None
    }));
    let active_cb_file_cancel: Arc<parking_lot::Mutex<Option<Arc<AtomicBool>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let cb_poll_running = running.clone();
    let cb_poll_bridge = clipboard.clone();
    let cb_poll_vault = clipboard_vault.clone();
    let cb_poll_tx = ctrl_out_tx.clone();
    let clipboard_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(400));
        while cb_poll_running.load(Ordering::Relaxed) {
            tick.tick().await;
            let update = {
                let mut guard = cb_poll_bridge.lock();
                guard.as_mut().and_then(|b| b.poll_local_update())
            };
            match update {
                Some(LocalClipboardUpdate::Inline {
                    content_hash,
                    payload,
                }) => {
                    let _ = cb_poll_tx.try_send(ControlMessage::ClipboardSync {
                        content_hash,
                        payload,
                    });
                }
                Some(LocalClipboardUpdate::Files { paths }) => {
                    let vault = cb_poll_vault.clone();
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
                            if let Some(b) = cb_poll_bridge.lock().as_mut() {
                                b.remember_local_hash(content_hash);
                            }
                            let _ = cb_poll_tx.try_send(ControlMessage::ClipboardSync {
                                content_hash,
                                payload,
                            });
                        }
                        IndexClipboardOutcome::SkippedLimit { reason } => {
                            tracing::info!("host clipboard file sync skipped: {reason}");
                        }
                        IndexClipboardOutcome::Empty => {}
                    }
                }
                None => {}
            }
        }
    });

    // Remote cursor shape sync tracker (polls host OS cursor at ~25Hz, sends only on change)
    let cur_running = running.clone();
    let cur_tx = ctrl_out_tx.clone();
    let cursor_task = tokio::spawn(async move {
        if !enable_native_input {
            return;
        }
        let mut tracker = NativeCursorTracker::new();
        let mut tick = tokio::time::interval(Duration::from_millis(40));
        while cur_running.load(Ordering::Relaxed) {
            tick.tick().await;
            if let Some((visible, shape)) = tracker.poll() {
                let _ = cur_tx.try_send(ControlMessage::CursorUpdate { visible, shape });
            }
        }
    });

    // Native input injector & privacy mode guard (created only when permitted)
    let mut injector = if enable_native_input && effective_perms.allow_input {
        NativeInputInjector::new(controller_os).ok()
    } else {
        None
    };
    let mut privacy_guard = PrivacyModeGuard::new();
    let mut extra_display_workers: std::collections::HashMap<
        u32,
        (Arc<AtomicBool>, tokio::task::JoinHandle<()>),
    > = std::collections::HashMap::new();

    // Main incoming control message loop
    let mut disconnect_reason = "对端已断开".to_string();
    loop {
        let msg: ControlMessage = if let Some(first) = pending_first_msg.take() {
            first
        } else {
            match read_framed(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await {
                Ok(m) => m,
                Err(_) => break,
            }
        };
        match msg {
            ControlMessage::SelectDisplay {
                display_id,
                preferred_codec,
                quality,
            } => {
                active_display_id.store(display_id, Ordering::Relaxed);
                if let Some(c) = preferred_codec {
                    *preferred_codec_slot.write() = c;
                }
                *quality_preset_slot.write() = quality;
                force_keyframe.store(true, Ordering::Relaxed);
                let extra_ids = extra_display_ids_shared.read().clone();
                let current_displays = displays_shared.read().clone();
                let vdisp_id = virtual_display_slot
                    .lock()
                    .as_ref()
                    .map(|m| m.guard.display_id());
                emit_controlled_displays(
                    &events_tx,
                    session_id,
                    display_id,
                    &extra_ids,
                    vdisp_id,
                    &current_displays,
                );
            }
            ControlMessage::RequestKeyFrame { .. } => {
                force_keyframe.store(true, Ordering::Relaxed);
            }
            ControlMessage::VideoConfigUpdate {
                target_bitrate_kbps: br,
                max_fps: fps,
                scale_percent: sc,
            } => {
                target_bitrate_kbps.store(br.clamp(500, 50_000), Ordering::Relaxed);
                max_fps.store(fps.clamp(5, 60), Ordering::Relaxed);
                scale_percent.store(sc.clamp(25, 100), Ordering::Relaxed);
            }
            ControlMessage::ViewerRefreshRate { max_fps } if supports_high_refresh => {
                viewer_fps.store(sanitize_viewer_fps(max_fps), Ordering::Relaxed);
            }
            ControlMessage::ViewerVideoHealth {
                hardware_decoding,
                overloaded,
            } if supports_high_refresh => {
                viewer_hardware.store(hardware_decoding, Ordering::Relaxed);
                viewer_overloaded.store(overloaded, Ordering::Relaxed);
            }
            ControlMessage::AudioControl { enabled } => {
                audio_streaming_enabled
                    .store(enabled && effective_perms.allow_audio, Ordering::Relaxed);
            }
            ControlMessage::Input(ev) => {
                if effective_perms.allow_input
                    && let Some(inj) = injector.as_mut()
                {
                    let current_displays = displays_shared.read().clone();
                    let _ = inj.inject(&ev, &current_displays);
                }
            }
            ControlMessage::ViewportUpdate {
                physical_width,
                physical_height,
                scale_factor,
                adapt_mode,
            } => {
                *viewport_slot.write() = ControllerViewport {
                    physical_width,
                    physical_height,
                    scale_factor,
                    adapt_mode,
                    updated_at: Some(Instant::now()),
                };
                force_keyframe.store(true, Ordering::Relaxed);
            }
            ControlMessage::SetExclusiveVirtualDisplay {
                enabled,
                physical_width,
                physical_height,
                scale_factor,
            } if supports_v3 => {
                if enabled {
                    let spec =
                        VirtualDisplaySpec::new(physical_width, physical_height, scale_factor);
                    let _ = vdisp_cmd_tx.send(VirtualDisplayCommand::Enable(spec));
                } else {
                    let _ = vdisp_cmd_tx.send(VirtualDisplayCommand::Disable);
                }
            }
            ControlMessage::ChromaModeUpdate { mode } => {
                *chroma_mode_slot.write() = mode;
                force_keyframe.store(true, Ordering::Relaxed);
            }
            ControlMessage::PrivacyModeUpdate {
                blank_screen,
                block_local_input,
            } => {
                let prev_blank = privacy_guard.state().0;
                if enable_native_input
                    && effective_perms.allow_input
                    && state.config.read().allow_privacy_mode
                {
                    if let Err(e) = privacy_guard.apply(blank_screen, block_local_input) {
                        tracing::warn!("privacy mode apply failed: {e}");
                    }
                } else {
                    privacy_guard.restore();
                }
                let next_blank = privacy_guard.state().0;
                if next_blank != prev_blank {
                    let _ = events_tx.send(HostEvent::PrivacyBlankChanged {
                        session_id,
                        blank_screen: next_blank,
                    });
                }
            }
            ControlMessage::ChatMessage(msg) if supports_v4 => {
                if let Some(clean) = msg.sanitized() {
                    let _ = events_tx.send(HostEvent::ChatMessageReceived {
                        session_id,
                        message: clean,
                    });
                }
            }
            ControlMessage::ScreenAnnotation(cmd) if supports_v4 => {
                if state.config.read().allow_screen_annotation
                    && !privacy_guard.state().0
                    && let Some(clean) = cmd.sanitized()
                {
                    let current_displays = displays_shared.read().clone();
                    let _ = events_tx.send(HostEvent::ScreenAnnotationReceived {
                        session_id,
                        command: clean,
                        displays: current_displays,
                    });
                }
            }
            ControlMessage::SubscribeDisplays { display_ids } => {
                let primary_id = active_display_id.load(Ordering::Relaxed);
                let desired_extras: std::collections::HashSet<u32> = display_ids
                    .into_iter()
                    .filter(|&id| id != primary_id)
                    .collect();

                // Stop extra display workers that are no longer subscribed
                extra_display_workers.retain(|id, (stop_flag, handle)| {
                    if desired_extras.contains(id) {
                        true
                    } else {
                        stop_flag.store(false, Ordering::Relaxed);
                        handle.abort();
                        false
                    }
                });

                // Spawn lightweight capture+encode workers for newly subscribed secondary displays
                for disp_id in desired_extras {
                    if extra_display_workers.contains_key(&disp_id) {
                        continue;
                    }
                    let worker_running = Arc::new(AtomicBool::new(true));
                    let w_run = worker_running.clone();
                    let s_run = running.clone();
                    let w_cap = capturer.clone();
                    let w_tx = vid_tx_extra.clone();
                    let w_codec_slot = preferred_codec_slot.clone();
                    let w_bitrate = target_bitrate_kbps.clone();
                    let w_fps = max_fps.clone();
                    let w_viewer_fps = viewer_fps.clone();
                    let handle = tokio::task::spawn_blocking(move || {
                        run_secondary_display_worker(
                            disp_id,
                            w_run,
                            s_run,
                            w_cap,
                            w_tx,
                            w_codec_slot,
                            w_bitrate,
                            w_fps,
                            w_viewer_fps,
                        );
                    });
                    extra_display_workers.insert(disp_id, (worker_running, handle));
                }

                let extra_ids: Vec<u32> = extra_display_workers.keys().copied().collect();
                *extra_display_ids_shared.write() = extra_ids.clone();
                let current_displays = displays_shared.read().clone();
                let vdisp_id = virtual_display_slot
                    .lock()
                    .as_ref()
                    .map(|m| m.guard.display_id());
                emit_controlled_displays(
                    &events_tx,
                    session_id,
                    primary_id,
                    &extra_ids,
                    vdisp_id,
                    &current_displays,
                );
            }
            ControlMessage::ClipboardSync {
                content_hash,
                payload,
            } => {
                if !effective_perms.allow_clipboard {
                    continue;
                }
                // Cancel any older in-flight remote clipboard file download so stale offers never overwrite newer clipboard data.
                if let Some(prev) = active_cb_file_cancel.lock().take() {
                    prev.store(true, Ordering::Relaxed);
                }
                match payload {
                    entangle_proto::ClipboardPayload::FileOffer {
                        offer_id,
                        root_names,
                        entries,
                        total_bytes,
                    } => {
                        let should_fetch = {
                            let guard = clipboard.lock();
                            guard
                                .as_ref()
                                .is_some_and(|b| !b.has_seen_hash(content_hash))
                        };
                        if should_fetch {
                            let cancel = Arc::new(AtomicBool::new(false));
                            *active_cb_file_cancel.lock() = Some(cancel.clone());
                            let cb_session = session.clone();
                            let cb_stage = clipboard_staging_root.clone();
                            let cb_bridge = clipboard.clone();
                            tokio::spawn(async move {
                                match fetch_clipboard_file_offer(
                                    &cb_session,
                                    &cb_stage,
                                    offer_id,
                                    &root_names,
                                    &entries,
                                    total_bytes,
                                    cancel.clone(),
                                )
                                .await
                                {
                                    Ok(staged_roots) if !cancel.load(Ordering::Relaxed) => {
                                        let mut guard = cb_bridge.lock();
                                        if let Some(b) = guard.as_mut()
                                            && let Err(e) =
                                                b.apply_remote_files(content_hash, &staged_roots)
                                        {
                                            tracing::warn!(
                                                "failed to apply remote clipboard files on host: {e}"
                                            );
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        tracing::warn!(
                                            "host failed to fetch clipboard file offer {offer_id}: {e}"
                                        );
                                    }
                                }
                            });
                        }
                    }
                    other => {
                        let mut guard = clipboard.lock();
                        if let Some(b) = guard.as_mut() {
                            let _ = b.apply_remote(content_hash, &other);
                        }
                    }
                }
            }
            ControlMessage::Ping { seq, sent_at_us } => {
                let _ = ctrl_out_tx
                    .try_send(ControlMessage::Pong { seq, sent_at_us });
            }
            ControlMessage::Disconnect { reason } => {
                disconnect_reason = reason;
                break;
            }
            _ => {}
        }
    }

    // Cleanup all session tasks, release held keys & guarantee privacy/display restoration
    running.store(false, Ordering::Relaxed);
    privacy_guard.restore();
    if let Some(inj) = injector.as_mut() {
        inj.release_all();
    }
    for (_, (stop_flag, handle)) in extra_display_workers.drain() {
        stop_flag.store(false, Ordering::Relaxed);
        handle.abort();
    }
    video_send_task.abort();
    // Allow the blocking capture worker to stop its active stream cleanly before tearing down
    // any temporarily created virtual display or restoring display modes.
    let _ = tokio::time::timeout(Duration::from_millis(400), video_task).await;
    // Deterministically restore any temporarily switched host display mode immediately on disconnect
    display_mode_mgr.lock().restore_all();
    virtual_display_slot.lock().take();
    audio_task.abort();
    file_task.abort();
    if let Some(prev) = active_cb_file_cancel.lock().take() {
        prev.store(true, Ordering::Relaxed);
    }
    clipboard_task.abort();
    cursor_task.abort();
    ctrl_writer.abort();

    let was_still_active = {
        let mut active = state.active_session.write();
        if active
            .as_ref()
            .is_some_and(|(info, _)| info.session_id == session_id)
        {
            *active = None;
            true
        } else {
            false
        }
    };
    let mut auto_locked = false;
    if was_still_active && enable_native_input && state.config.read().auto_lock_on_disconnect {
        match lock_host_screen() {
            Ok(()) => {
                auto_locked = true;
                tracing::info!("host screen auto-locked after remote controller disconnected");
            }
            Err(e) => {
                tracing::warn!("auto-lock on disconnect failed: {e}");
            }
        }
    }
    record_audit_event(
        &state,
        &events_tx,
        AuditEventKind::SessionEnded {
            session_id,
            device_id,
            device_name,
            route: route_label,
            duration_secs: session_started_at.elapsed().as_secs(),
            reason: disconnect_reason.clone(),
            auto_locked,
        },
    );
    let _ = events_tx.send(HostEvent::ControllerDisconnected {
        session_id,
        reason: disconnect_reason,
    });
    Ok(())
}

pub(crate) fn emit_controlled_displays(
    events_tx: &broadcast::Sender<HostEvent>,
    session_id: u64,
    primary_display_id: u32,
    extra_display_ids: &[u32],
    excluded_virtual_id: Option<u32>,
    displays: &[DisplayInfo],
) {
    let mut active_display_ids = Vec::with_capacity(1 + extra_display_ids.len());
    if Some(primary_display_id) != excluded_virtual_id {
        active_display_ids.push(primary_display_id);
    }
    for &id in extra_display_ids {
        if Some(id) != excluded_virtual_id && !active_display_ids.contains(&id) {
            active_display_ids.push(id);
        }
    }
    let _ = events_tx.send(HostEvent::ControlledDisplaysChanged {
        session_id,
        active_display_ids,
        displays: displays.to_vec(),
    });
}

struct QueuedVideoFrame {
    header: VideoFrameHeader,
    data: Vec<u8>,
    queued_at: Option<Instant>,
}

impl QueuedVideoFrame {
    fn new(header: VideoFrameHeader, data: Vec<u8>) -> Self {
        let queued_at =
            tracing::enabled!(target: "entangle_video", tracing::Level::TRACE).then(Instant::now);
        Self {
            header,
            data,
            queued_at,
        }
    }
}

/// Lightweight capture & encode worker for simultaneously subscribed secondary displays
/// (e.g. when a dual-monitor controller pops out Display 2 in an independent window).
#[allow(clippy::too_many_arguments)]
fn run_secondary_display_worker(
    display_id: u32,
    worker_running: Arc<AtomicBool>,
    session_running: Arc<AtomicBool>,
    capturer: Arc<dyn ScreenCapturer>,
    vid_tx: mpsc::Sender<QueuedVideoFrame>,
    codec_slot: Arc<RwLock<VideoCodecKind>>,
    bitrate_kbps_slot: Arc<AtomicU32>,
    fps_slot: Arc<AtomicU8>,
    viewer_fps_slot: Arc<AtomicU8>,
) {
    let mut frame_id: u64 = 1;
    let started = Instant::now();
    let mut encoder = ResilientVideoEncoder::new(*codec_slot.read());
    let mut last_fp: u64 = 0;
    let mut last_encoded_at: Option<Instant> = None;

    let mut stream_fps_cap = fps_slot
        .load(Ordering::Relaxed)
        .min(viewer_fps_slot.load(Ordering::Relaxed))
        .clamp(5, 30);
    let mut active_stream = capturer
        .open_desktop_stream(display_id, stream_fps_cap)
        .ok()
        .flatten();

    while worker_running.load(Ordering::Relaxed) && session_running.load(Ordering::Relaxed) {
        let frame_start = Instant::now();
        let base_fps = fps_slot.load(Ordering::Relaxed).clamp(5, 30);
        let viewer_cap = viewer_fps_slot.load(Ordering::Relaxed).clamp(5, 120);
        let fps = base_fps.min(viewer_cap);
        if active_stream.is_some() && stream_fps_cap != fps {
            drop(active_stream.take());
            stream_fps_cap = fps;
            active_stream = capturer
                .open_desktop_stream(display_id, stream_fps_cap)
                .ok()
                .flatten();
        }
        let pts_us = started.elapsed().as_micros() as u64;

        let captured = if let Some(stream) = active_stream.as_mut() {
            match stream.next_frame(Duration::from_millis(80), pts_us) {
                Ok(NextFrame::Frame(f)) => Some(f),
                Ok(NextFrame::Timeout) => None,
                Err(_) => {
                    active_stream = None;
                    None
                }
            }
        } else {
            capturer.capture_frame(display_id, pts_us).ok()
        };

        if let Some(frame) = captured {
            let is_first = frame_id == 1;
            if active_stream.is_some()
                && !is_first
                && last_encoded_at
                    .is_some_and(|t| t.elapsed() < Duration::from_micros(900_000 / u64::from(fps)))
            {
                if let Some(s) = active_stream.as_ref() {
                    s.recycle_buffer(frame.rgba);
                }
                continue;
            }
            let fp = frame_fingerprint(&frame.rgba, frame.width, frame.height);
            if !is_first && fp == last_fp {
                if let Some(s) = active_stream.as_ref() {
                    s.recycle_buffer(frame.rgba);
                }
                continue;
            }
            last_fp = fp;

            let desired_codec = *codec_slot.read();
            let base_br = (bitrate_kbps_slot.load(Ordering::Relaxed) / 2).clamp(1_500, 12_000);
            let br = scale_bitrate_for_fps(base_br, base_fps, fps);
            if let Some(pkt) = encoder.encode(
                desired_codec,
                &frame.rgba,
                frame.width,
                frame.height,
                br,
                fps,
                is_first,
            ) {
                last_encoded_at = Some(Instant::now());
                let header = VideoFrameHeader {
                    display_id,
                    codec: pkt.codec,
                    frame_id,
                    pts_us,
                    width: pkt.width,
                    height: pkt.height,
                    is_keyframe: pkt.is_keyframe,
                    payload_len: pkt.data.len() as u32,
                };
                frame_id += 1;
                if vid_tx
                    .blocking_send(QueuedVideoFrame::new(header, pkt.data))
                    .is_err()
                {
                    break;
                }
            }
            if let Some(s) = active_stream.as_ref() {
                s.recycle_buffer(frame.rgba);
            }
        }

        if active_stream.is_none() {
            let budget = Duration::from_micros(1_000_000 / fps as u64);
            let elapsed = frame_start.elapsed();
            if elapsed < budget {
                std::thread::sleep(budget - elapsed);
            }
        }
    }
}

fn refresh_tier(fps: u8) -> u8 {
    match fps {
        120.. => 120,
        90.. => 90,
        _ => 60,
    }
}

/// Sanitize a controller-requested FPS ceiling: preserves arbitrary user bandwidth caps in `5..=60`
/// and snaps high-refresh display tiers (`>= 89`) to `90` / `120`.
pub(crate) fn sanitize_viewer_fps(fps: u8) -> u8 {
    match fps {
        119.. => 120,
        89..=118 => 90,
        60..=88 => 60,
        other => other.clamp(5, 60),
    }
}

/// Scale encoder bitrate proportionally when effective FPS is capped below the preset's nominal FPS
/// so lowering frame rate genuinely reduces network bandwidth while preserving per-frame sharpness.
pub(crate) fn scale_bitrate_for_fps(bitrate_kbps: u32, nominal_fps: u8, effective_fps: u8) -> u32 {
    if nominal_fps == 0 || effective_fps >= nominal_fps {
        return bitrate_kbps;
    }
    let ratio = (f32::from(effective_fps) / f32::from(nominal_fps))
        .clamp(0.1, 1.0)
        .powf(0.65);
    ((bitrate_kbps as f32 * ratio).round() as u32).clamp(800, bitrate_kbps)
}

/// Manages the session encoder, with hardware tier fallback and software fallback at standard rates.
struct ResilientVideoEncoder {
    encoder: Option<Box<dyn VideoEncoder>>,
    requested_codec: VideoCodecKind,
    hw_fallback_for_codec: Option<VideoCodecKind>,
    consecutive_empty: u32,
    configured_fps: u8,
    high_fps_limit: u8,
}

impl ResilientVideoEncoder {
    fn new(initial_codec: VideoCodecKind) -> Self {
        Self {
            encoder: None,
            requested_codec: initial_codec,
            hw_fallback_for_codec: None,
            consecutive_empty: 0,
            configured_fps: 0,
            high_fps_limit: 120,
        }
    }

    fn refresh_limit(&self, codec: VideoCodecKind) -> u8 {
        if self.requested_codec == codec
            && self.encoder.as_ref().is_some_and(|enc| enc.is_hardware())
        {
            self.high_fps_limit
        } else {
            60
        }
    }

    fn reject_high_tier(&mut self, fps: u8) {
        self.high_fps_limit = if fps == 120 { 90 } else { 60 };
    }

    #[allow(clippy::too_many_arguments)]
    fn encode(
        &mut self,
        want_codec: VideoCodecKind,
        rgba: &[u8],
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u8,
        force_keyframe: bool,
    ) -> Option<EncodedPacket> {
        let codec_changed = self.requested_codec != want_codec;
        let rate_changed = self.configured_fps != fps && (fps > 60 || self.configured_fps > 60);
        let mut reconfigured = false;
        if self.encoder.is_none() || codec_changed || rate_changed {
            if codec_changed {
                self.high_fps_limit = 120;
            }
            self.consecutive_empty = 0;
            let use_sw_directly = self.hw_fallback_for_codec == Some(want_codec)
                && matches!(want_codec, VideoCodecKind::H264 | VideoCodecKind::H265);
            let created = if use_sw_directly {
                OpenH264Encoder::new(bitrate_kbps, fps).map(|e| Box::new(e) as Box<dyn VideoEncoder>)
            } else {
                create_video_encoder(want_codec, width, height, bitrate_kbps, fps)
            };
            match created {
                Ok(enc) => {
                    if fps > 60 && !enc.is_hardware() {
                        self.reject_high_tier(fps);
                        return None;
                    }
                    self.encoder = Some(enc);
                    self.requested_codec = want_codec;
                    self.configured_fps = fps;
                    reconfigured = true;
                }
                Err(e) => {
                    tracing::warn!("video encoder init failed for {want_codec:?}: {e}");
                    if fps > 60 {
                        self.reject_high_tier(fps);
                    }
                    return None;
                }
            }
        }

        let enc = self.encoder.as_mut()?;
        enc.set_bitrate_kbps(bitrate_kbps);
        let is_hw = enc.is_hardware();
        let backend = enc.backend_name();

        match enc.encode_rgba(rgba, width, height, force_keyframe || reconfigured) {
            Ok(pkt) if !pkt.data.is_empty() => {
                self.consecutive_empty = 0;
                Some(pkt)
            }
            Ok(_) => {
                self.consecutive_empty += 1;
                if is_hw
                    && self.consecutive_empty >= 5
                    && matches!(want_codec, VideoCodecKind::H264 | VideoCodecKind::H265)
                {
                    if fps > 60 {
                        self.reject_high_tier(fps);
                        self.encoder = None;
                        return None;
                    }
                    tracing::warn!(
                        "hardware encoder ({backend}) emitted {} empty packets in a row; falling back to OpenH264",
                        self.consecutive_empty
                    );
                    self.fallback_to_openh264(want_codec, rgba, width, height, bitrate_kbps, fps)
                } else {
                    None
                }
            }
            Err(e) => {
                tracing::warn!("video encoder ({backend}) failed: {e}");
                if fps > 60 {
                    self.reject_high_tier(fps);
                    self.encoder = None;
                    return None;
                }
                if is_hw && matches!(want_codec, VideoCodecKind::H264 | VideoCodecKind::H265) {
                    self.fallback_to_openh264(want_codec, rgba, width, height, bitrate_kbps, fps)
                } else {
                    None
                }
            }
        }
    }

    fn fallback_to_openh264(
        &mut self,
        want_codec: VideoCodecKind,
        rgba: &[u8],
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u8,
    ) -> Option<EncodedPacket> {
        self.hw_fallback_for_codec = Some(want_codec);
        self.consecutive_empty = 0;
        match OpenH264Encoder::new(bitrate_kbps, fps) {
            Ok(mut sw) => {
                tracing::info!("switched video encoder to {} software fallback", sw.backend_name());
                let res = sw.encode_rgba(rgba, width, height, true);
                self.encoder = Some(Box::new(sw));
                match res {
                    Ok(pkt) if !pkt.data.is_empty() => Some(pkt),
                    Ok(_) => None,
                    Err(e) => {
                        tracing::warn!("OpenH264 fallback encode failed: {e}");
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!("OpenH264 fallback init failed: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entangle_media::MediaError;

    struct FailingHwEncoder;

    impl VideoEncoder for FailingHwEncoder {
        fn codec_kind(&self) -> VideoCodecKind {
            VideoCodecKind::H264
        }
        fn backend_name(&self) -> &'static str {
            "Mock Failing HW"
        }
        fn is_hardware(&self) -> bool {
            true
        }
        fn encode_rgba(
            &mut self,
            _rgba: &[u8],
            _width: u32,
            _height: u32,
            _force_keyframe: bool,
        ) -> Result<EncodedPacket, MediaError> {
            Err(MediaError::Codec("simulated Intel MFT ProcessInput failure".into()))
        }
        fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) {}
    }

    struct StalledHwEncoder;

    impl VideoEncoder for StalledHwEncoder {
        fn codec_kind(&self) -> VideoCodecKind {
            VideoCodecKind::H264
        }
        fn backend_name(&self) -> &'static str {
            "Mock Stalled HW"
        }
        fn is_hardware(&self) -> bool {
            true
        }
        fn encode_rgba(
            &mut self,
            _rgba: &[u8],
            width: u32,
            height: u32,
            _force_keyframe: bool,
        ) -> Result<EncodedPacket, MediaError> {
            Ok(EncodedPacket {
                codec: VideoCodecKind::H264,
                is_keyframe: false,
                width,
                height,
                data: Vec::new(),
            })
        }
        fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) {}
    }

    #[test]
    fn failing_hw_encoder_falls_back_immediately_to_openh264() {
        let mut mgr = ResilientVideoEncoder::new(VideoCodecKind::H264);
        mgr.encoder = Some(Box::new(FailingHwEncoder));
        let rgba = vec![128u8; 64 * 64 * 4];

        let pkt = mgr
            .encode(VideoCodecKind::H264, &rgba, 64, 64, 2_000, 30, true)
            .expect("OpenH264 fallback should produce a valid H.264 packet");
        assert_eq!(pkt.codec, VideoCodecKind::H264);
        assert!(pkt.is_keyframe);
        assert!(!pkt.data.is_empty());
        assert!(!mgr.encoder.as_ref().unwrap().is_hardware());
    }

    #[test]
    fn stalled_hw_encoder_never_emits_empty_packets_and_falls_back() {
        let mut mgr = ResilientVideoEncoder::new(VideoCodecKind::H264);
        mgr.encoder = Some(Box::new(StalledHwEncoder));
        let rgba = vec![64u8; 64 * 64 * 4];

        for _ in 0..4 {
            assert!(mgr
                .encode(VideoCodecKind::H264, &rgba, 64, 64, 2_000, 30, false)
                .is_none());
        }
        let pkt = mgr
            .encode(VideoCodecKind::H264, &rgba, 64, 64, 2_000, 30, false)
            .expect("5th consecutive empty packet should trigger OpenH264 fallback");
        assert_eq!(pkt.codec, VideoCodecKind::H264);
        assert!(pkt.is_keyframe);
        assert!(!pkt.data.is_empty());
        assert!(!mgr.encoder.as_ref().unwrap().is_hardware());
    }

    #[test]
    fn sanitize_viewer_fps_preserves_low_caps_and_snaps_high_refresh_tiers() {
        assert_eq!(sanitize_viewer_fps(1), 5);
        assert_eq!(sanitize_viewer_fps(15), 15);
        assert_eq!(sanitize_viewer_fps(20), 20);
        assert_eq!(sanitize_viewer_fps(30), 30);
        assert_eq!(sanitize_viewer_fps(60), 60);
        assert_eq!(sanitize_viewer_fps(75), 60);
        assert_eq!(sanitize_viewer_fps(90), 90);
        assert_eq!(sanitize_viewer_fps(120), 120);
        assert_eq!(sanitize_viewer_fps(144), 120);
    }

    #[test]
    fn scale_bitrate_for_fps_reduces_bandwidth_when_capped_below_nominal() {
        // Uncapped stays intact
        assert_eq!(scale_bitrate_for_fps(12_000, 60, 60), 12_000);
        assert_eq!(scale_bitrate_for_fps(12_000, 60, 90), 12_000);

        // 60 -> 30 fps saves ~36% bitrate
        let br30 = scale_bitrate_for_fps(12_000, 60, 30);
        assert!((7_400..=7_900).contains(&br30), "br30={br30}");

        // 60 -> 15 fps saves ~59% bitrate
        let br15 = scale_bitrate_for_fps(12_000, 60, 15);
        assert!((4_600..=5_100).contains(&br15), "br15={br15}");
        assert!(br15 < br30);

        // Never drops below minimum readability floor (800 kbps)
        assert_eq!(scale_bitrate_for_fps(1_200, 60, 5), 800);
    }
}
