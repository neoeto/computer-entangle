//! Machine-wide System Service supporting:
//! - Pre-login & lock-screen remote access over LAN, WAN P2P, and Cloudflare WSS Relay
//! - Strict per-device Ed25519 approval & live revocation
//! - Windows `SendSAS` (`Ctrl+Alt+Del`) policy checking & cross-session rate-limiting
//! - Console session lifecycle monitoring (Windows WTS / macOS ConsoleUser & LockScreen) with
//!   immediate stream/input teardown on lock, logoff, user switch, or unauthorized UAC desktop

use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use entangle_identity::{DeviceId, DeviceIdentity, generate_salt, verify_session_challenge};
use entangle_media::supported_video_codecs;
use entangle_proto::{
    AuthMethod, BiStreamKind, ConsoleSessionPhase, ConsoleSessionStatus, ControlMessage,
    DEFAULT_SYSTEM_SERVICE_PORT, HostCapabilities, LEGACY_PROTOCOL_VERSION, OsKind, PROTOCOL_V2,
    PROTOCOL_V3, PROTOCOL_V4, PROTOCOL_VERSION, ProtoError, SystemSasAvailability, SystemSasOutcome,
    read_framed, write_framed,
};
use entangle_transport::{LanDiscovery, QuicTransport, TransportSession, WanSettings};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{interval, timeout};

use crate::CoreError;
use crate::system_broker::{
    BrokerToWorker, ConsoleBackend, ConsoleBridgeEvent, ConsoleDesktopBridge, ConsoleSnapshot,
};

const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const APPROVAL_POLL: Duration = Duration::from_secs(1);
const CONFIG_RELOAD_INTERVAL: Duration = Duration::from_secs(2);
const DESKTOP_RETRY_INTERVAL: Duration = Duration::from_secs(3);
pub(crate) const CONTROL_LIMIT: usize = 65_536;
const MAX_SESSIONS: usize = 32;
const SAS_INTERVAL: Duration = Duration::from_secs(2);

/// Supplied only by an OS service that supports the platform's secure attention sequence.
pub trait SystemSas: Send + Sync {
    fn availability(&self) -> SystemSasAvailability;
    fn request(&self) -> SystemSasOutcome;
}

struct SasControl {
    backend: Box<dyn SystemSas>,
    last_request: Mutex<Option<Instant>>,
}

impl SasControl {
    fn request(&self, still_approved: impl FnOnce() -> bool) -> Option<SystemSasOutcome> {
        let mut last = self.last_request.lock();
        if !still_approved() {
            return None;
        }
        if last.is_some_and(|at| at.elapsed() < SAS_INTERVAL) {
            return Some(SystemSasOutcome::RateLimited);
        }
        *last = Some(Instant::now());
        Some(self.backend.request())
    }
}

/// Optional public-internet (WAN) signaling & relay configuration for the System Service.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceWanConfig {
    pub enabled: bool,
    pub signaling_url: String,
    #[serde(default)]
    pub auth_token: String,
    #[serde(default)]
    pub stun_servers: Vec<String>,
}

/// Files below the administrator-owned directory installed for the service.
/// Each approval is a separate file so changes to different devices cannot overwrite each other.
#[derive(Clone)]
pub struct SystemServiceDirectory(PathBuf);

#[derive(Clone, Serialize, Deserialize)]
struct ServiceConfig {
    name: String,
    secret: [u8; 32],
    #[serde(default)]
    wan: Option<ServiceWanConfig>,
    #[serde(default)]
    allow_uac_desktop: bool,
}

impl SystemServiceDirectory {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn initialize(&self, name: &str) -> io::Result<()> {
        if name.trim().is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Service name must contain 1–80 bytes of printable text",
            ));
        }

        fs::create_dir_all(self.0.join("approved"))?;
        if self.0.join("service.json").try_exists()? {
            self.load()?;
            return Ok(());
        }

        write_new_file(
            &self.0.join("service.json"),
            &serde_json::to_vec(&ServiceConfig {
                name: name.to_owned(),
                secret: DeviceIdentity::generate().secret_bytes(),
                wan: None,
                allow_uac_desktop: false,
            })?,
        )?;
        self.load()?;
        Ok(())
    }

    fn load(&self) -> io::Result<ServiceConfig> {
        Ok(serde_json::from_reader(fs::File::open(
            self.0.join("service.json"),
        )?)?)
    }

    fn save(&self, config: &ServiceConfig) -> io::Result<()> {
        write_replace_file(&self.0.join("service.json"), &serde_json::to_vec(config)?)
    }

    pub fn info(&self) -> io::Result<(String, DeviceId)> {
        let config = self.load()?;
        let identity = DeviceIdentity::from_secret_bytes(config.secret);
        Ok((config.name, identity.device_id().clone()))
    }

    pub fn wan_config(&self) -> io::Result<Option<ServiceWanConfig>> {
        Ok(self.load()?.wan)
    }

    pub fn set_wan(&self, wan: Option<ServiceWanConfig>) -> io::Result<()> {
        if let Some(cfg) = &wan
            && cfg.enabled
            && cfg.signaling_url.trim().is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WAN signaling URL must not be empty",
            ));
        }
        let mut config = self.load()?;
        config.wan = wan;
        self.save(&config)
    }

    pub fn allow_uac_desktop(&self) -> io::Result<bool> {
        Ok(self.load()?.allow_uac_desktop)
    }

    pub fn set_allow_uac_desktop(&self, allow: bool) -> io::Result<()> {
        let mut config = self.load()?;
        config.allow_uac_desktop = allow;
        self.save(&config)
    }

    pub fn set_approved(&self, key: &[u8; 32], approved: bool) -> io::Result<()> {
        self.load()?;
        let path = self.approval_path(key);
        if approved {
            write_new_file(&path, &generate_salt())
        } else {
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }
    }

    pub fn approved_devices(&self) -> io::Result<Vec<[u8; 32]>> {
        let mut keys = Vec::new();
        for entry in fs::read_dir(self.0.join("approved"))? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(name) = entry.file_name().to_str()
                && let Ok(key) = decode_device_key(name)
                && self.approval(&key).is_some()
            {
                keys.push(key);
            }
        }
        keys.sort_unstable();
        Ok(keys)
    }

    fn approval_path(&self, key: &[u8; 32]) -> PathBuf {
        self.0.join("approved").join(hex::encode(key))
    }

    fn approval(&self, key: &[u8; 32]) -> Option<[u8; 32]> {
        let path = self.approval_path(key);
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == 32) {
            return None;
        }
        fs::read(path).ok()?.try_into().ok()
    }
}

fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing service directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

fn write_replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing service directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map(|_| ()).map_err(|e| e.error)
}

pub fn decode_device_key(value: &str) -> io::Result<[u8; 32]> {
    let mut key = [0; 32];
    hex::decode_to_slice(value, &mut key).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a 64-digit device public key",
        )
    })?;
    Ok(key)
}

pub struct SystemService {
    transport: QuicTransport,
    directory: SystemServiceDirectory,
    name: String,
    sas: Option<Arc<SasControl>>,
    console: Option<Arc<dyn ConsoleBackend>>,
}

impl SystemService {
    fn bind(
        directory: SystemServiceDirectory,
        address: SocketAddr,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let config = directory.load()?;
        let transport =
            QuicTransport::bind_addr(DeviceIdentity::from_secret_bytes(config.secret), address)?;
        let port = address.port();
        if port != 0 && transport.local_addr().port() != port {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("System service UDP port {port} is unavailable"),
            )
            .into());
        }
        Ok(Self {
            transport,
            directory,
            name: config.name,
            sas: None,
            console: None,
        })
    }

    pub fn port(&self) -> u16 {
        self.transport.local_addr().port()
    }

    pub fn bind_default(
        directory: SystemServiceDirectory,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::bind(
            directory,
            (Ipv4Addr::UNSPECIFIED, DEFAULT_SYSTEM_SERVICE_PORT).into(),
        )
    }

    pub fn with_sas(mut self, backend: impl SystemSas + 'static) -> Self {
        self.sas = Some(Arc::new(SasControl {
            backend: Box::new(backend),
            last_request: Mutex::new(None),
        }));
        self
    }

    pub fn with_console(mut self, backend: impl ConsoleBackend + 'static) -> Self {
        self.console = Some(Arc::new(backend));
        self
    }

    pub async fn run(self, stop: impl Future<Output = ()>, advertise: bool) {
        let discovery = advertise.then(|| {
            LanDiscovery::start(
                self.transport.identity().device_id().clone(),
                self.name.clone(),
                self.port(),
                true,
            )
        });
        if let Some(Err(error)) = &discovery {
            tracing::warn!(%error, "System service LAN discovery unavailable; direct connection still works");
        }

        let mut applied_wan: Option<ServiceWanConfig> = None;
        sync_service_wan(&self.transport, &self.directory, &mut applied_wan);

        let next_session_id = Arc::new(AtomicU64::new(1));
        let (active_owner_tx, active_owner_rx) = watch::channel(0u64);
        let mut config_poll = interval(CONFIG_RELOAD_INTERVAL);
        let mut sessions = JoinSet::new();
        tokio::pin!(stop);

        loop {
            tokio::select! {
                () = &mut stop => break,
                _ = config_poll.tick() => {
                    sync_service_wan(&self.transport, &self.directory, &mut applied_wan);
                }
                result = self.transport.accept() => match result {
                    Ok(session) => {
                        while sessions.try_join_next().is_some() {}
                        if sessions.len() >= MAX_SESSIONS {
                            session.close("system service busy");
                            continue;
                        }
                        let identity = self.transport.identity().clone();
                        let name = self.name.clone();
                        let directory = self.directory.clone();
                        let sas = self.sas.clone();
                        let console = self.console.clone();
                        let sess_id = next_session_id.fetch_add(1, Ordering::Relaxed);
                        let owner_tx = active_owner_tx.clone();
                        let owner_rx = active_owner_rx.clone();
                        sessions.spawn(async move {
                            if let Err(error) = serve_session(
                                &session,
                                sess_id,
                                &identity,
                                &name,
                                &directory,
                                sas.as_deref(),
                                console.as_deref(),
                                &owner_tx,
                                owner_rx,
                            )
                            .await
                            {
                                tracing::debug!(%error, "System service session ended");
                            }
                            session.close("system service session ended");
                        });
                    }
                    Err(entangle_transport::TransportError::EndpointClosed) => break,
                    Err(error) => tracing::debug!(%error, "System service transport handshake failed"),
                }
            }
        }

        self.transport.disable_wan();
        self.transport.close();
        sessions.shutdown().await;
        if let Some(Ok(discovery)) = discovery {
            discovery.shutdown();
        }
    }
}

fn sync_service_wan(
    transport: &QuicTransport,
    directory: &SystemServiceDirectory,
    applied: &mut Option<ServiceWanConfig>,
) {
    let desired = directory.wan_config().ok().flatten();
    if desired == *applied {
        return;
    }
    match &desired {
        Some(cfg) if cfg.enabled && !cfg.signaling_url.trim().is_empty() => {
            let settings = WanSettings {
                signaling_url: cfg.signaling_url.clone(),
                auth_token: cfg.auth_token.clone(),
                stun_servers: cfg.stun_servers.clone(),
            };
            match transport.enable_wan(settings) {
                Ok(()) => {
                    tracing::info!(
                        signaling_url = %cfg.signaling_url,
                        device_id = %transport.identity().device_id().as_str(),
                        "System service WAN signaling & relay enabled"
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, "System service WAN configuration invalid");
                }
            }
        }
        _ => {
            transport.disable_wan();
            if applied.as_ref().is_some_and(|w| w.enabled) {
                tracing::info!("System service WAN disabled");
            }
        }
    }
    *applied = desired;
}

#[allow(clippy::too_many_arguments)]
async fn serve_session(
    session: &TransportSession,
    session_id: u64,
    identity: &DeviceIdentity,
    name: &str,
    directory: &SystemServiceDirectory,
    sas: Option<&SasControl>,
    console: Option<&dyn ConsoleBackend>,
    active_owner_tx: &watch::Sender<u64>,
    mut active_owner_rx: watch::Receiver<u64>,
) -> Result<(), CoreError> {
    let peer_key = session.peer_public_key()?;
    let handshake = async {
        let (kind, mut send, mut recv) = session.accept_bi_stream().await?;
        if kind != BiStreamKind::Control {
            return Err(CoreError::AuthRejected("expected control stream".into()));
        }
        let ControlMessage::AuthHello {
            protocol_version,
            device_id,
            os: controller_os,
            public_key,
            ..
        } = read_framed(&mut recv, CONTROL_LIMIT).await?
        else {
            return Err(CoreError::AuthRejected("expected AuthHello".into()));
        };

        let approval = directory.approval(&peer_key);
        if !matches!(
            protocol_version,
            PROTOCOL_VERSION | PROTOCOL_V4 | PROTOCOL_V3 | PROTOCOL_V2 | LEGACY_PROTOCOL_VERSION
        ) || public_key != peer_key
            || DeviceId::from_public_key(&peer_key).as_str() != device_id
            || approval.is_none()
        {
            write_framed(
                &mut send,
                &ControlMessage::AuthResult {
                    accepted: false,
                    reason: Some("此设备未获准连接系统服务".into()),
                    capabilities: None,
                    displays: vec![],
                },
                CONTROL_LIMIT,
            )
            .await?;
            let _ = send.finish();
            let _ = send.stopped().await;
            return Err(CoreError::AuthRejected(
                "unauthorized system service connection".into(),
            ));
        }

        let salt = generate_salt();
        write_framed(
            &mut send,
            &ControlMessage::AuthChallenge {
                method: AuthMethod::SystemServiceKey,
                salt,
                host_device_id: identity.device_id().as_str().to_owned(),
                host_name: name.to_owned(),
                host_os: OsKind::current(),
                host_public_key: identity.public_key_bytes(),
            },
            CONTROL_LIMIT,
        )
        .await?;

        let ControlMessage::AuthResponse {
            key_signature,
            pin_proof: None,
            request_trust: false,
        } = read_framed(&mut recv, CONTROL_LIMIT).await?
        else {
            return Err(CoreError::AuthRejected(
                "expected approved device key proof".into(),
            ));
        };
        if verify_session_challenge(
            &peer_key,
            &session.tls_exporter_secret()?,
            &salt,
            &key_signature,
        )
        .is_err()
            || directory.approval(&peer_key) != approval
        {
            return Err(CoreError::AuthRejected(
                "system service key proof rejected".into(),
            ));
        }

        let codecs = if console.is_some() {
            supported_video_codecs()
        } else {
            vec![]
        };

        write_framed(
            &mut send,
            &ControlMessage::AuthResult {
                accepted: true,
                reason: None,
                capabilities: Some(HostCapabilities {
                    os: OsKind::current(),
                    host_name: name.to_owned(),
                    supported_video_codecs: codecs,
                    supports_audio: false,
                    supports_file_transfer: false,
                    supports_clipboard: false,
                }),
                displays: vec![],
            },
            CONTROL_LIMIT,
        )
        .await?;
        Ok((send, recv, approval, controller_os))
    };

    let (mut send, mut recv, approved_at, controller_os) = timeout(AUTH_TIMEOUT, handshake)
        .await
        .map_err(|_| CoreError::AuthRejected("system service authentication timed out".into()))??;
    let device_id = DeviceId::from_public_key(&peer_key);
    tracing::info!(
        device = %device_id.as_str(),
        route = ?session.route_kind(),
        "System service connection approved"
    );

    // Claim interactive desktop ownership when a console backend is present.
    if console.is_some() {
        let _ = active_owner_tx.send(session_id);
        let _ = active_owner_rx.borrow_and_update();
    }

    let mut console_rx = console.map(ConsoleBackend::subscribe);
    let mut current_snapshot = console_rx
        .as_ref()
        .map(|rx| rx.borrow().clone())
        .unwrap_or_else(ConsoleSnapshot::no_console);
    let mut active_bridge: Option<Box<dyn ConsoleDesktopBridge>> = None;
    let mut current_status = ConsoleSessionStatus {
        phase: current_snapshot.phase,
        desktop_streaming: false,
        input_allowed: false,
        detail: None,
    };
    let mut last_allow_uac = directory.allow_uac_desktop().unwrap_or(false);
    let mut uac_override_active = false;

    // Initial console attachment (when ConsoleBackend is wired)
    if let Some(backend) = console {
        attach_or_report(
            backend,
            &current_snapshot,
            controller_os,
            last_allow_uac,
            &mut active_bridge,
            &mut current_status,
            &mut send,
        )
        .await?;
    }

    let mut approval = interval(APPROVAL_POLL);
    let mut retry_attach = interval(DESKTOP_RETRY_INTERVAL);
    let mut revoked = false;
    let mut control_eof = false;

    loop {
        tokio::select! {
            () = session.closed() => break,
            _ = approval.tick() => {
                if directory.approval(&peer_key) != approved_at {
                    revoked = true;
                    break;
                }
                // Detect live UAC policy toggle while in SecureDesktopUac
                let now_allow_uac = directory.allow_uac_desktop().unwrap_or(false);
                if now_allow_uac != last_allow_uac {
                    last_allow_uac = now_allow_uac;
                    if let Some(backend) = console
                        && current_snapshot.phase == ConsoleSessionPhase::SecureDesktopUac
                    {
                        active_bridge = None;
                        attach_or_report(
                            backend,
                            &current_snapshot,
                            controller_os,
                            last_allow_uac,
                            &mut active_bridge,
                            &mut current_status,
                            &mut send,
                        )
                        .await?;
                    }
                }
            }
            Ok(()) = active_owner_rx.changed(), if console.is_some() => {
                if *active_owner_rx.borrow_and_update() != session_id && active_bridge.is_some() {
                    // Another approved controller took over interactive desktop streaming
                    active_bridge = None;
                    current_status = ConsoleSessionStatus {
                        phase: current_snapshot.phase,
                        desktop_streaming: false,
                        input_allowed: false,
                        detail: Some("另一台已授权主控已接管物理控制台桌面串流。".into()),
                    };
                    write_framed(
                        &mut send,
                        &ControlMessage::ConsoleSessionUpdate(current_status.clone()),
                        CONTROL_LIMIT,
                    )
                    .await?;
                }
            }
            Ok(()) = async {
                match console_rx.as_mut() {
                    Some(rx) => rx.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                let next_snapshot = console_rx
                    .as_mut()
                    .map(|rx| rx.borrow_and_update().clone())
                    .unwrap_or_else(ConsoleSnapshot::no_console);
                if current_snapshot.crosses_security_boundary(&next_snapshot) || uac_override_active {
                    // SECURITY INVARIANT: immediately drop previous desktop worker on ANY lock,
                    // logoff, user switch, or session change before attempting next attachment!
                    uac_override_active = false;
                    active_bridge = None;
                    current_snapshot = next_snapshot;
                    let transition_status = ConsoleSessionStatus {
                        phase: current_snapshot.phase,
                        desktop_streaming: false,
                        input_allowed: false,
                        detail: None,
                    };
                    current_status = transition_status.clone();
                    write_framed(
                        &mut send,
                        &ControlMessage::ConsoleSessionUpdate(transition_status),
                        CONTROL_LIMIT,
                    )
                    .await?;

                    if let Some(backend) = console
                        && *active_owner_rx.borrow() == session_id
                    {
                        attach_or_report(
                            backend,
                            &current_snapshot,
                            controller_os,
                            last_allow_uac,
                            &mut active_bridge,
                            &mut current_status,
                            &mut send,
                        )
                        .await?;
                    }
                }
            }
            _ = retry_attach.tick(), if console.is_some() && active_bridge.is_none() => {
                if *active_owner_rx.borrow() == session_id
                    && matches!(
                        current_snapshot.phase,
                        ConsoleSessionPhase::Unlocked
                            | ConsoleSessionPhase::PreLogin
                            | ConsoleSessionPhase::Locked
                            | ConsoleSessionPhase::SecureDesktopUac
                    )
                    && let Some(backend) = console
                {
                    attach_or_report(
                        backend,
                        &current_snapshot,
                        controller_os,
                        last_allow_uac,
                        &mut active_bridge,
                        &mut current_status,
                        &mut send,
                    )
                    .await?;
                }
            }
            ev = async {
                match active_bridge.as_mut() {
                    Some(b) => b.recv_event().await,
                    None => std::future::pending().await,
                }
            } => {
                match ev {
                    Some(ConsoleBridgeEvent::VideoFrame { header, payload }) => {
                        let _ = session.send_video_frame(&header, &payload).await;
                    }
                    Some(ConsoleBridgeEvent::DisplayList(displays)) => {
                        write_framed(&mut send, &ControlMessage::DisplayList(displays), CONTROL_LIMIT)
                            .await?;
                    }
                    Some(ConsoleBridgeEvent::CursorUpdate { visible, shape }) => {
                        let _ = write_framed(
                            &mut send,
                            &ControlMessage::CursorUpdate { visible, shape },
                            CONTROL_LIMIT,
                        )
                        .await;
                    }
                    Some(ConsoleBridgeEvent::DesktopChanged { desktop_name }) => {
                        tracing::info!(%desktop_name, "Console active desktop switched");
                        active_bridge = None;
                        if desktop_name.eq_ignore_ascii_case("Winlogon")
                            && current_snapshot.phase == ConsoleSessionPhase::Unlocked
                        {
                            uac_override_active = true;
                            current_snapshot.phase = ConsoleSessionPhase::SecureDesktopUac;
                            current_snapshot.desktop_name = Some(desktop_name);
                        } else if desktop_name.eq_ignore_ascii_case("Default") && uac_override_active {
                            uac_override_active = false;
                            current_snapshot.phase = ConsoleSessionPhase::Unlocked;
                            current_snapshot.desktop_name = Some(desktop_name);
                        }
                        if let Some(backend) = console {
                            attach_or_report(
                                backend,
                                &current_snapshot,
                                controller_os,
                                last_allow_uac,
                                &mut active_bridge,
                                &mut current_status,
                                &mut send,
                            )
                            .await?;
                        }
                    }
                    Some(ConsoleBridgeEvent::CaptureUnavailable { reason }) => {
                        active_bridge = None;
                        current_status = ConsoleSessionStatus {
                            phase: current_snapshot.phase,
                            desktop_streaming: false,
                            input_allowed: false,
                            detail: Some(reason),
                        };
                        write_framed(
                            &mut send,
                            &ControlMessage::ConsoleSessionUpdate(current_status.clone()),
                            CONTROL_LIMIT,
                        )
                        .await?;
                    }
                    None => {
                        // Worker exited (e.g. desktop switch / crash / UAC exit); clear stream cleanly
                        active_bridge = None;
                        if uac_override_active {
                            uac_override_active = false;
                            if let Some(rx) = console_rx.as_ref() {
                                current_snapshot = rx.borrow().clone();
                            }
                        }
                        current_status = ConsoleSessionStatus {
                            phase: current_snapshot.phase,
                            desktop_streaming: false,
                            input_allowed: false,
                            detail: Some("控制台桌面代理已断开，正在等待会话恢复。".into()),
                        };
                        let _ = write_framed(
                            &mut send,
                            &ControlMessage::ConsoleSessionUpdate(current_status.clone()),
                            CONTROL_LIMIT,
                        )
                        .await;
                    }
                }
            }
            read_res = read_framed::<_, ControlMessage>(&mut recv, CONTROL_LIMIT), if !control_eof => {
                let message = match read_res {
                    Ok(m) => m,
                    // First-gen client finishes its send stream after auth; keep status session alive.
                    Err(ProtoError::UnexpectedEof) => {
                        control_eof = true;
                        continue;
                    }
                    Err(error) => return Err(CoreError::from(error)),
                };

                if directory.approval(&peer_key) != approved_at {
                    revoked = true;
                    break;
                }

                match message {
                    ControlMessage::Ping { seq, sent_at_us } => {
                        write_framed(&mut send, &ControlMessage::Pong { seq, sent_at_us }, CONTROL_LIMIT)
                            .await?;
                    }
                    ControlMessage::Disconnect { .. } => break,
                    ControlMessage::SystemSasQuery => {
                        let reply = ControlMessage::SystemSasAvailability(
                            sas.map_or(SystemSasAvailability::Unavailable, |s| {
                                s.backend.availability()
                            }),
                        );
                        write_framed(&mut send, &reply, CONTROL_LIMIT).await?;
                    }
                    ControlMessage::SystemSasRequest { request_id } => {
                        let outcome = match sas {
                            Some(s) => {
                                let Some(outcome) =
                                    s.request(|| directory.approval(&peer_key) == approved_at)
                                else {
                                    revoked = true;
                                    break;
                                };
                                outcome
                            }
                            None => {
                                SystemSasOutcome::Unavailable(SystemSasAvailability::Unavailable)
                            }
                        };
                        tracing::info!(device = %device_id.as_str(), ?outcome, "System service SAS request");
                        write_framed(
                            &mut send,
                            &ControlMessage::SystemSasResult {
                                request_id,
                                outcome,
                            },
                            CONTROL_LIMIT,
                        )
                        .await?;
                    }
                    // Desktop streaming & input commands are strictly gated on live attached bridge
                    ControlMessage::Input(ev) => {
                        if current_status.desktop_streaming
                            && current_status.input_allowed
                            && let Some(bridge) = active_bridge.as_ref()
                        {
                            let _ = bridge.send_command(BrokerToWorker::Input(ev));
                        }
                    }
                    ControlMessage::SelectDisplay {
                        display_id,
                        preferred_codec,
                        quality,
                    } => {
                        if let Some(bridge) = active_bridge.as_ref() {
                            let _ = bridge.send_command(BrokerToWorker::SelectDisplay {
                                display_id,
                                preferred_codec,
                                quality,
                            });
                        }
                    }
                    ControlMessage::ViewportUpdate {
                        physical_width,
                        physical_height,
                        scale_factor,
                        adapt_mode,
                    } => {
                        if let Some(bridge) = active_bridge.as_ref() {
                            let _ = bridge.send_command(BrokerToWorker::ViewportUpdate {
                                physical_width,
                                physical_height,
                                scale_factor,
                                adapt_mode,
                            });
                        }
                    }
                    ControlMessage::VideoConfigUpdate {
                        target_bitrate_kbps,
                        max_fps,
                        scale_percent,
                    } => {
                        if let Some(bridge) = active_bridge.as_ref() {
                            let _ = bridge.send_command(BrokerToWorker::VideoConfigUpdate {
                                target_bitrate_kbps,
                                max_fps,
                                scale_percent,
                            });
                        }
                    }
                    ControlMessage::RequestKeyFrame { display_id } => {
                        if let Some(bridge) = active_bridge.as_ref() {
                            let _ = bridge.send_command(BrokerToWorker::RequestKeyFrame { display_id });
                        }
                    }
                    ControlMessage::ViewerRefreshRate { max_fps } => {
                        if let Some(bridge) = active_bridge.as_ref() {
                            let _ = bridge.send_command(BrokerToWorker::SetMaxFps {
                                max_fps: max_fps.clamp(5, 60),
                            });
                        }
                    }
                    // Ignore harmless viewer telemetry/negotiation frames on system service
                    ControlMessage::ViewerVideoHealth { .. }
                    | ControlMessage::ChromaModeUpdate { .. }
                    | ControlMessage::AudioControl { .. } => {}
                    _ => {
                        return Err(CoreError::AuthRejected(
                            "unsupported system service command".into(),
                        ));
                    }
                }
            }
        }
    }

    // Guarantee desktop worker stops immediately on disconnect or revocation
    drop(active_bridge);

    if revoked {
        let _ = timeout(APPROVAL_POLL, async {
            let _ = write_framed(
                &mut send,
                &ControlMessage::Disconnect {
                    reason: "系统服务访问权限已撤销".into(),
                },
                CONTROL_LIMIT,
            )
            .await;
            let _ = send.finish();
            let _ = send.stopped().await;
        })
        .await;
    }
    Ok(())
}

async fn attach_or_report<W: tokio::io::AsyncWrite + Unpin>(
    backend: &dyn ConsoleBackend,
    snapshot: &ConsoleSnapshot,
    controller_os: OsKind,
    allow_uac_desktop: bool,
    active_bridge: &mut Option<Box<dyn ConsoleDesktopBridge>>,
    current_status: &mut ConsoleSessionStatus,
    send: &mut W,
) -> Result<(), CoreError> {
    match backend
        .attach_desktop(snapshot, controller_os, allow_uac_desktop)
        .await
    {
        Ok(bridge) => {
            let displays = bridge.displays();
            *active_bridge = Some(bridge);
            let detail = match snapshot.phase {
                ConsoleSessionPhase::SecureDesktopUac => {
                    Some("当前处于 Windows UAC 安全桌面（由管理员策略允许远程交互）".into())
                }
                ConsoleSessionPhase::PreLogin => {
                    Some("已连接登录前控制台界面，可直接完成操作系统认证".into())
                }
                ConsoleSessionPhase::Locked => {
                    Some("已连接锁屏控制台界面，解锁后将自动衔接至桌面".into())
                }
                _ => None,
            };
            *current_status = ConsoleSessionStatus {
                phase: snapshot.phase,
                desktop_streaming: true,
                input_allowed: true,
                detail,
            };
            write_framed(send, &ControlMessage::DisplayList(displays), CONTROL_LIMIT).await?;
            write_framed(
                send,
                &ControlMessage::ConsoleSessionUpdate(current_status.clone()),
                CONTROL_LIMIT,
            )
            .await?;
        }
        Err(denied) => {
            *active_bridge = None;
            *current_status = ConsoleSessionStatus {
                phase: snapshot.phase,
                desktop_streaming: false,
                input_allowed: false,
                detail: Some(denied.detail),
            };
            write_framed(
                send,
                &ControlMessage::ConsoleSessionUpdate(current_status.clone()),
                CONTROL_LIMIT,
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use entangle_media::{MockScreenCapturer, ScreenCapturer};
    use entangle_proto::{InputEvent, MouseButton, VideoCodecKind};
    use entangle_transport::EndpointLocator;
    use entangle_transport::wan::{ClientSignalMessage, ServerSignalMessage};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, oneshot};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    use super::*;
    use crate::system_broker::{
        BoxFuture, ConsoleAttachDenied, ConsoleDesktopKind, IpcDesktopBridge, run_console_worker,
    };
    use crate::{
        ClientSessionHandle, ConnectRequest, DisconnectKind, SystemSasFeedback, SystemSasStatus,
    };

    #[tokio::test]
    async fn system_service_requires_individual_approval_and_disconnects_revoked_devices() {
        let temp = tempfile::tempdir().unwrap();
        let directory = SystemServiceDirectory::new(temp.path().to_path_buf());
        directory.initialize("Test system service").unwrap();
        let (_, host_id) = directory.info().unwrap();
        directory.initialize("Reinstall").unwrap();
        assert_eq!(directory.info().unwrap().1, host_id);

        let approved = DeviceIdentity::generate();
        let unapproved = DeviceIdentity::generate();
        directory
            .set_approved(&approved.public_key_bytes(), true)
            .unwrap();

        let loopback = (Ipv4Addr::LOCALHOST, 0).into();
        let service = SystemService::bind(directory.clone(), loopback).unwrap();
        let port = service.port();
        let locator = EndpointLocator::LanDirect {
            addr: (Ipv4Addr::LOCALHOST, port).into(),
            expected_device_id: Some(host_id),
        };
        let (stop_tx, stop_rx) = oneshot::channel();
        let server = tokio::spawn(service.run(
            async {
                let _ = stop_rx.await;
            },
            false,
        ));

        let request = ConnectRequest {
            locator,
            pin_or_password: Some("123456".into()),
            request_trust: true,
            device_name: "Test controller".into(),
            preferred_codec: None,
            enable_audio: true,
            enable_clipboard: true,
            session_mode: entangle_proto::SessionMode::Desktop,
        };
        let unapproved_transport = QuicTransport::bind_addr(unapproved.clone(), loopback).unwrap();
        let rejected =
            ClientSessionHandle::connect(&unapproved_transport, &unapproved, request.clone()).await;
        assert!(
            matches!(rejected, Err(CoreError::AuthRejected(reason)) if reason.contains("未获准"))
        );

        let transport = QuicTransport::bind_addr(approved.clone(), loopback).unwrap();
        let session = ClientSessionHandle::connect(&transport, &approved, request.clone())
            .await
            .unwrap();
        assert!(session.is_connected());
        assert!(session.is_system_service_only());
        assert!(session.displays().is_empty());
        assert!(!session.capabilities.supports_file_transfer);
        assert!(!session.capabilities.supports_clipboard);
        assert!(!session.capabilities.supports_audio);
        assert!(matches!(
            session
                .file_control(entangle_proto::FileControlRequest::ListRoots)
                .await,
            Err(CoreError::DesktopUnavailable)
        ));

        directory
            .set_approved(&approved.public_key_bytes(), false)
            .unwrap();
        timeout(Duration::from_secs(4), async {
            while session.is_connected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            session.disconnect_kind(),
            DisconnectKind::RemoteClosed(_)
        ));

        let rejected = ClientSessionHandle::connect(&transport, &approved, request).await;
        assert!(matches!(rejected, Err(CoreError::AuthRejected(_))));
        stop_tx.send(()).unwrap();
        server.await.unwrap();
    }

    struct MockSas {
        allowed: Arc<AtomicBool>,
        calls: Arc<AtomicUsize>,
    }

    impl SystemSas for MockSas {
        fn availability(&self) -> SystemSasAvailability {
            if self.allowed.load(Ordering::Relaxed) {
                SystemSasAvailability::Available
            } else {
                SystemSasAvailability::PolicyBlocked
            }
        }

        fn request(&self) -> SystemSasOutcome {
            let status = self.availability();
            if status != SystemSasAvailability::Available {
                return SystemSasOutcome::Unavailable(status);
            }
            self.calls.fetch_add(1, Ordering::Relaxed);
            SystemSasOutcome::Requested
        }
    }

    async fn wait_for_sas_status(
        session: &ClientSessionHandle,
        matches: impl Fn(SystemSasStatus) -> bool,
    ) {
        timeout(Duration::from_secs(6), async {
            loop {
                if session.system_sas_status().is_some_and(&matches) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("expected system SAS status");
    }

    #[tokio::test]
    async fn system_sas_checks_policy_on_request_and_rate_limits_across_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let directory = SystemServiceDirectory::new(temp.path().to_path_buf());
        directory.initialize("Test SAS service").unwrap();
        let controller = DeviceIdentity::generate();
        directory
            .set_approved(&controller.public_key_bytes(), true)
            .unwrap();
        let allowed = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let bind = (Ipv4Addr::LOCALHOST, 0).into();
        let service = SystemService::bind(directory.clone(), bind)
            .unwrap()
            .with_sas(MockSas {
                allowed: allowed.clone(),
                calls: calls.clone(),
            });
        let request = ConnectRequest {
            locator: EndpointLocator::LanDirect {
                addr: (Ipv4Addr::LOCALHOST, service.port()).into(),
                expected_device_id: Some(directory.info().unwrap().1),
            },
            pin_or_password: None,
            request_trust: false,
            device_name: "Test SAS controller".into(),
            preferred_codec: None,
            enable_audio: false,
            enable_clipboard: false,
            session_mode: entangle_proto::SessionMode::Desktop,
        };
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(service.run(
            async {
                let _ = stopped.await;
            },
            false,
        ));
        let transport = QuicTransport::bind_addr(controller.clone(), bind).unwrap();
        let first = ClientSessionHandle::connect(&transport, &controller, request.clone())
            .await
            .unwrap();
        let second = ClientSessionHandle::connect(&transport, &controller, request)
            .await
            .unwrap();
        let ready =
            |status: SystemSasStatus| status.availability == Some(SystemSasAvailability::Available);
        wait_for_sas_status(&first, ready).await;
        wait_for_sas_status(&second, ready).await;

        // A previously advertised capability cannot authorize a later request.
        allowed.store(false, Ordering::Relaxed);
        first.request_system_sas();
        wait_for_sas_status(&first, |status| {
            status.feedback
                == SystemSasFeedback::Reply(SystemSasOutcome::Unavailable(
                    SystemSasAvailability::PolicyBlocked,
                ))
        })
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        allowed.store(true, Ordering::Relaxed);
        wait_for_sas_status(&first, ready).await;
        first.request_system_sas();
        wait_for_sas_status(&first, |status| {
            status.feedback == SystemSasFeedback::Reply(SystemSasOutcome::Requested)
        })
        .await;
        second.request_system_sas();
        wait_for_sas_status(&second, |status| {
            status.feedback == SystemSasFeedback::Reply(SystemSasOutcome::RateLimited)
        })
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        stop.send(()).unwrap();
        server.await.unwrap();
    }

    struct MockConsoleBackend {
        tx: watch::Sender<ConsoleSnapshot>,
        live_workers: Arc<AtomicUsize>,
        attach_calls: Arc<AtomicUsize>,
        received_inputs: Arc<AtomicUsize>,
    }

    impl MockConsoleBackend {
        fn new(initial: ConsoleSnapshot) -> Self {
            let (tx, _) = watch::channel(initial);
            Self {
                tx,
                live_workers: Arc::new(AtomicUsize::new(0)),
                attach_calls: Arc::new(AtomicUsize::new(0)),
                received_inputs: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn set_snapshot(&self, next: ConsoleSnapshot) {
            let _ = self.tx.send(next);
        }
    }

    struct LiveWorkerCounter(Arc<AtomicUsize>);
    impl Drop for LiveWorkerCounter {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct CountingBridge {
        inner: IpcDesktopBridge,
        inputs: Arc<AtomicUsize>,
    }

    impl ConsoleDesktopBridge for CountingBridge {
        fn displays(&self) -> Vec<entangle_proto::DisplayInfo> {
            self.inner.displays()
        }

        fn supported_codecs(&self) -> Vec<VideoCodecKind> {
            self.inner.supported_codecs()
        }

        fn send_command(&self, cmd: BrokerToWorker) -> Result<(), String> {
            if matches!(cmd, BrokerToWorker::Input(_)) {
                self.inputs.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.send_command(cmd)
        }

        fn recv_event(&mut self) -> BoxFuture<'_, Option<ConsoleBridgeEvent>> {
            self.inner.recv_event()
        }
    }

    impl ConsoleBackend for MockConsoleBackend {
        fn subscribe(&self) -> watch::Receiver<ConsoleSnapshot> {
            self.tx.subscribe()
        }

        fn attach_desktop(
            &self,
            snapshot: &ConsoleSnapshot,
            controller_os: OsKind,
            allow_uac_desktop: bool,
        ) -> BoxFuture<'_, Result<Box<dyn ConsoleDesktopBridge>, ConsoleAttachDenied>> {
            let snap = snapshot.clone();
            let live = self.live_workers.clone();
            let calls = self.attach_calls.clone();
            let inputs = self.received_inputs.clone();
            Box::pin(async move {
                match snap.phase {
                    ConsoleSessionPhase::PreLogin => Err(ConsoleAttachDenied {
                        detail: "登录界面受系统保护，完成登录后自动恢复".into(),
                    }),
                    ConsoleSessionPhase::Locked => Err(ConsoleAttachDenied {
                        detail: "屏幕已锁定，上一桌面数据已停止".into(),
                    }),
                    ConsoleSessionPhase::SecureDesktopUac if !allow_uac_desktop => {
                        Err(ConsoleAttachDenied {
                            detail: "UAC 安全桌面受策略保护".into(),
                        })
                    }
                    ConsoleSessionPhase::Unlocked | ConsoleSessionPhase::SecureDesktopUac => {
                        calls.fetch_add(1, Ordering::SeqCst);
                        live.fetch_add(1, Ordering::SeqCst);
                        let guard = LiveWorkerCounter(live);
                        let (daemon_end, worker_end) = tokio::io::duplex(2 * 1024 * 1024);
                        let cap: Arc<dyn ScreenCapturer> =
                            Arc::new(MockScreenCapturer::new(320, 180));
                        tokio::spawn(run_console_worker(
                            worker_end,
                            cap,
                            false,
                            ConsoleDesktopKind::UserDesktop,
                            false,
                            None,
                        ));
                        let bridge = IpcDesktopBridge::connect(
                            daemon_end,
                            controller_os,
                            VideoCodecKind::H264,
                            Some(Box::new(guard)),
                        )
                        .await?;
                        Ok(Box::new(CountingBridge {
                            inner: bridge,
                            inputs,
                        }) as Box<dyn ConsoleDesktopBridge>)
                    }
                    _ => Err(ConsoleAttachDenied {
                        detail: "等待物理控制台".into(),
                    }),
                }
            })
        }
    }

    #[tokio::test]
    async fn console_lifecycle_resumes_after_login_and_stops_immediately_on_lock_logoff_and_uac() {
        let temp = tempfile::tempdir().unwrap();
        let directory = SystemServiceDirectory::new(temp.path().to_path_buf());
        directory.initialize("Console Lifecycle Service").unwrap();
        let controller = DeviceIdentity::generate();
        directory
            .set_approved(&controller.public_key_bytes(), true)
            .unwrap();

        let backend = Arc::new(MockConsoleBackend::new(ConsoleSnapshot {
            session_id: Some(1),
            phase: ConsoleSessionPhase::PreLogin,
            desktop_name: Some("LoginWindow".into()),
            user_uid: None,
        }));
        struct SharedBackend(Arc<MockConsoleBackend>);
        impl ConsoleBackend for SharedBackend {
            fn subscribe(&self) -> watch::Receiver<ConsoleSnapshot> {
                self.0.subscribe()
            }
            fn attach_desktop(
                &self,
                snapshot: &ConsoleSnapshot,
                controller_os: OsKind,
                allow_uac_desktop: bool,
            ) -> BoxFuture<'_, Result<Box<dyn ConsoleDesktopBridge>, ConsoleAttachDenied>> {
                self.0
                    .attach_desktop(snapshot, controller_os, allow_uac_desktop)
            }
        }

        let bind = (Ipv4Addr::LOCALHOST, 0).into();
        let service = SystemService::bind(directory.clone(), bind)
            .unwrap()
            .with_console(SharedBackend(backend.clone()));
        let port = service.port();
        let (stop_tx, stop_rx) = oneshot::channel();
        let server = tokio::spawn(service.run(
            async {
                let _ = stop_rx.await;
            },
            false,
        ));

        let transport = QuicTransport::bind_addr(controller.clone(), bind).unwrap();
        let session = ClientSessionHandle::connect(
            &transport,
            &controller,
            ConnectRequest {
                locator: EndpointLocator::LanDirect {
                    addr: (Ipv4Addr::LOCALHOST, port).into(),
                    expected_device_id: Some(directory.info().unwrap().1),
                },
                pin_or_password: None,
                request_trust: false,
                device_name: "Lifecycle Controller".into(),
                preferred_codec: Some(VideoCodecKind::H264),
                enable_audio: false,
                enable_clipboard: false,
                session_mode: entangle_proto::SessionMode::Desktop,
            },
        )
        .await
        .unwrap();

        // 1. Starts in PreLogin (protected): no desktop worker running, input blocked
        timeout(Duration::from_secs(3), async {
            while session
                .console_status()
                .is_none_or(|s| s.phase != ConsoleSessionPhase::PreLogin)
            {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("should observe PreLogin console status");
        assert!(!session.console_status().unwrap().desktop_streaming);
        assert_eq!(backend.live_workers.load(Ordering::SeqCst), 0);
        session.send_input(InputEvent::MouseButton {
            display_id: 1,
            nx: 0.5,
            ny: 0.5,
            button: MouseButton::Left,
            pressed: true,
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(backend.received_inputs.load(Ordering::SeqCst), 0);

        // 2. Local login completes -> resumes streaming the same physical console!
        backend.set_snapshot(ConsoleSnapshot {
            session_id: Some(1),
            phase: ConsoleSessionPhase::Unlocked,
            desktop_name: Some("Default".into()),
            user_uid: Some(501),
        });
        timeout(Duration::from_secs(4), async {
            while !session
                .console_status()
                .is_some_and(|s| s.phase == ConsoleSessionPhase::Unlocked && s.desktop_streaming)
                || session.latest_frame().is_none()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("desktop streaming should resume after login");
        assert_eq!(backend.live_workers.load(Ordering::SeqCst), 1);

        session.send_input(InputEvent::MouseButton {
            display_id: 1,
            nx: 0.5,
            ny: 0.5,
            button: MouseButton::Left,
            pressed: true,
        });
        timeout(Duration::from_secs(2), async {
            while backend.received_inputs.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("input should flow when unlocked");

        // 3. Screen locks -> worker immediately torn down, controller frame buffer cleared, input blocked!
        let inputs_before_lock = backend.received_inputs.load(Ordering::SeqCst);
        backend.set_snapshot(ConsoleSnapshot {
            session_id: Some(1),
            phase: ConsoleSessionPhase::Locked,
            desktop_name: Some("Winlogon".into()),
            user_uid: Some(501),
        });
        timeout(Duration::from_secs(3), async {
            while !session
                .console_status()
                .is_some_and(|s| s.phase == ConsoleSessionPhase::Locked && !s.desktop_streaming)
                || backend.live_workers.load(Ordering::SeqCst) != 0
            {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("lock must tear down worker immediately");
        assert!(
            session.latest_frame().is_none(),
            "stale frame must be cleared on lock"
        );
        session.send_input(InputEvent::MouseMove {
            display_id: 1,
            nx: 0.2,
            ny: 0.2,
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            backend.received_inputs.load(Ordering::SeqCst),
            inputs_before_lock
        );

        // 4. UAC secure desktop blocked by default, then permitted when admin enables policy!
        backend.set_snapshot(ConsoleSnapshot {
            session_id: Some(1),
            phase: ConsoleSessionPhase::SecureDesktopUac,
            desktop_name: Some("Winlogon".into()),
            user_uid: Some(501),
        });
        timeout(Duration::from_secs(3), async {
            while !session
                .console_status()
                .is_some_and(|s| s.phase == ConsoleSessionPhase::SecureDesktopUac)
            {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("should observe UAC secure desktop blocked");
        assert!(!session.console_status().unwrap().desktop_streaming);

        directory.set_allow_uac_desktop(true).unwrap();
        timeout(Duration::from_secs(4), async {
            while !session
                .console_status()
                .is_some_and(|s| s.phase == ConsoleSessionPhase::SecureDesktopUac && s.desktop_streaming)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("enabling UAC policy should allow streaming UAC desktop");

        // 5. User switch tears down previous worker and spawns isolated worker for new UID
        let attaches_before_switch = backend.attach_calls.load(Ordering::SeqCst);
        backend.set_snapshot(ConsoleSnapshot {
            session_id: Some(2),
            phase: ConsoleSessionPhase::Unlocked,
            desktop_name: Some("Default".into()),
            user_uid: Some(502),
        });
        timeout(Duration::from_secs(4), async {
            while backend.attach_calls.load(Ordering::SeqCst) <= attaches_before_switch {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("user switch must attach a fresh worker");
        assert_eq!(backend.live_workers.load(Ordering::SeqCst), 1);

        session.disconnect();
        stop_tx.send(()).unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn system_service_wan_authorization_and_revocation_end_to_end() {
        // 1. Local mock Cloudflare signaling + encrypted WSS relay server
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_port = listener.local_addr().unwrap().port();
        let base_url = format!("ws://127.0.0.1:{server_port}");

        type PresenceMap = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>;
        type RelayRoomsMap =
            Arc<Mutex<HashMap<String, HashMap<String, mpsc::UnboundedSender<bytes::Bytes>>>>>;

        let presence: PresenceMap = Arc::new(Mutex::new(HashMap::new()));
        let rooms: RelayRoomsMap = Arc::new(Mutex::new(HashMap::new()));
        let p_srv = presence.clone();
        let r_srv = rooms.clone();
        let srv_base = base_url.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let p_map = p_srv.clone();
                let r_map = r_srv.clone();
                let base = srv_base.clone();
                tokio::spawn(async move {
                    let mut req_path = String::new();
                    let ws = tokio_tungstenite::accept_hdr_async(
                        stream,
                        |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                            req_path = req.uri().to_string();
                            Ok(resp)
                        },
                    )
                    .await
                    .unwrap();
                    let parsed = url::Url::parse(&format!("http://localhost{req_path}")).unwrap();
                    let (mut sink, mut read) = ws.split();

                    if parsed.path() == "/ws" {
                        let device_id = parsed
                            .query_pairs()
                            .find(|(k, _)| k == "device_id")
                            .map(|(_, v)| v.into_owned())
                            .unwrap();
                        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                        p_map.lock().insert(device_id.clone(), tx);
                        let welcome = ServerSignalMessage::Registered {
                            device_id: device_id.clone(),
                            stun_servers: vec![],
                        };
                        let _ = sink
                            .send(WsMessage::Text(serde_json::to_string(&welcome).unwrap().into()))
                            .await;

                        loop {
                            tokio::select! {
                                Some(out) = rx.recv() => {
                                    if sink.send(WsMessage::Text(out.into())).await.is_err() {
                                        break;
                                    }
                                }
                                msg = read.next() => match msg {
                                    Some(Ok(WsMessage::Text(txt))) => {
                                        if txt == "ping" {
                                            let _ = sink.send(WsMessage::Text("pong".into())).await;
                                            continue;
                                        }
                                        if let Ok(sig) = serde_json::from_str::<ClientSignalMessage>(&txt) {
                                            match sig {
                                                ClientSignalMessage::Offer { session_id, target_device_id, candidates, mode } => {
                                                    let fwd = ServerSignalMessage::Offer {
                                                        session_id: session_id.clone(),
                                                        from_device_id: device_id.clone(),
                                                        candidates,
                                                        relay_url: format!("{base}/relay/{session_id}"),
                                                        relay_token: "test-token".into(),
                                                        mode: mode.unwrap_or_default(),
                                                    };
                                                    if let Some(t) = p_map.lock().get(&target_device_id) {
                                                        let _ = t.send(serde_json::to_string(&fwd).unwrap());
                                                    }
                                                }
                                                ClientSignalMessage::Answer { session_id, target_device_id, candidates, mode } => {
                                                    let fwd = ServerSignalMessage::Answer {
                                                        session_id: session_id.clone(),
                                                        from_device_id: device_id.clone(),
                                                        candidates,
                                                        relay_url: format!("{base}/relay/{session_id}"),
                                                        relay_token: "test-token".into(),
                                                        mode: mode.unwrap_or_default(),
                                                    };
                                                    if let Some(t) = p_map.lock().get(&target_device_id) {
                                                        let _ = t.send(serde_json::to_string(&fwd).unwrap());
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    _ => break,
                                }
                            }
                        }
                        p_map.lock().remove(&device_id);
                    } else if let Some(session_id) = parsed.path().strip_prefix("/relay/") {
                        let role = parsed
                            .query_pairs()
                            .find(|(k, _)| k == "role")
                            .map(|(_, v)| v.into_owned())
                            .unwrap();
                        let peer_role = if role == "controller" { "host" } else { "controller" };
                        let (tx, mut rx) = mpsc::unbounded_channel::<bytes::Bytes>();
                        r_map
                            .lock()
                            .entry(session_id.to_string())
                            .or_default()
                            .insert(role, tx);

                        loop {
                            tokio::select! {
                                Some(pkt) = rx.recv() => {
                                    if sink.send(WsMessage::Binary(pkt)).await.is_err() {
                                        break;
                                    }
                                }
                                msg = read.next() => match msg {
                                    Some(Ok(WsMessage::Binary(data))) => {
                                        if let Some(peer_tx) = r_map
                                            .lock()
                                            .get(session_id)
                                            .and_then(|m| m.get(peer_role))
                                        {
                                            let _ = peer_tx.send(data);
                                        }
                                    }
                                    Some(Ok(WsMessage::Text(_))) => {}
                                    _ => break,
                                }
                            }
                        }
                    }
                });
            }
        });

        // 2. Start SystemService with WAN configured + MockConsoleBackend in Unlocked state
        let temp = tempfile::tempdir().unwrap();
        let directory = SystemServiceDirectory::new(temp.path().to_path_buf());
        directory.initialize("WAN System Service").unwrap();
        directory
            .set_wan(Some(ServiceWanConfig {
                enabled: true,
                signaling_url: base_url.clone(),
                auth_token: String::new(),
                stun_servers: vec![],
            }))
            .unwrap();
        let (_, service_device_id) = directory.info().unwrap();

        let approved = DeviceIdentity::generate();
        let unapproved = DeviceIdentity::generate();
        directory
            .set_approved(&approved.public_key_bytes(), true)
            .unwrap();

        let bind = (Ipv4Addr::LOCALHOST, 0).into();
        let service = SystemService::bind(directory.clone(), bind)
            .unwrap()
            .with_console(MockConsoleBackend::new(ConsoleSnapshot {
                session_id: Some(1),
                phase: ConsoleSessionPhase::Unlocked,
                desktop_name: Some("Default".into()),
                user_uid: Some(501),
            }));
        let (stop_tx, stop_rx) = oneshot::channel();
        let server = tokio::spawn(service.run(
            async {
                let _ = stop_rx.await;
            },
            false,
        ));

        // Wait briefly for the service to register with the mock WAN signaling server
        timeout(Duration::from_secs(3), async {
            while !presence.lock().contains_key(service_device_id.as_str()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("system service must register on WAN signaling server");

        let wan_locator = EndpointLocator::WanPeer {
            device_id: service_device_id.clone(),
            signaling_url: base_url.clone(),
            ice_servers: vec![],
            relay_fallback: None,
        };
        let req = ConnectRequest {
            locator: wan_locator,
            pin_or_password: None,
            request_trust: false,
            device_name: "WAN Controller".into(),
            preferred_codec: Some(VideoCodecKind::H264),
            enable_audio: false,
            enable_clipboard: false,
            session_mode: entangle_proto::SessionMode::Desktop,
        };

        // 3. Unapproved device rejected over WAN
        let unapproved_ep = QuicTransport::bind_addr(unapproved.clone(), bind).unwrap();
        unapproved_ep
            .enable_wan(WanSettings {
                signaling_url: base_url.clone(),
                auth_token: String::new(),
                stun_servers: vec![],
            })
            .unwrap();
        timeout(Duration::from_secs(3), async {
            while unapproved_ep.wan_status() != entangle_transport::WanSignalingStatus::Connected {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let rejected = ClientSessionHandle::connect(&unapproved_ep, &unapproved, req.clone()).await;
        assert!(matches!(
            rejected,
            Err(CoreError::AuthRejected(r)) if r.contains("未获准")
        ));
        unapproved_ep.disable_wan();

        // 4. Approved device connects strictly by DeviceId over WAN & receives live frames
        let approved_ep = QuicTransport::bind_addr(approved.clone(), bind).unwrap();
        approved_ep
            .enable_wan(WanSettings {
                signaling_url: base_url.clone(),
                auth_token: String::new(),
                stun_servers: vec![],
            })
            .unwrap();
        timeout(Duration::from_secs(3), async {
            while approved_ep.wan_status() != entangle_transport::WanSignalingStatus::Connected {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        let session = ClientSessionHandle::connect(&approved_ep, &approved, req.clone())
            .await
            .expect("approved controller should connect over WAN");
        assert!(session.is_system_service_only());
        timeout(Duration::from_secs(4), async {
            while session.latest_frame().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("WAN system service session should stream video frames");

        // 5. Revoking mid-session disconnects over WAN and blocks reconnect
        directory
            .set_approved(&approved.public_key_bytes(), false)
            .unwrap();
        timeout(Duration::from_secs(4), async {
            while session.is_connected() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("revoked WAN session should disconnect promptly");
        assert!(matches!(
            session.disconnect_kind(),
            DisconnectKind::RemoteClosed(_)
        ));

        let re_rejected = ClientSessionHandle::connect(&approved_ep, &approved, req).await;
        assert!(matches!(re_rejected, Err(CoreError::AuthRejected(_))));

        approved_ep.disable_wan();
        stop_tx.send(()).unwrap();
        server.await.unwrap();
    }
}
