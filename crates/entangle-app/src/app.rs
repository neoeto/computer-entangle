use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use entangle_core::{
    ActiveControllerInfo, ClientSessionHandle, ConnectRequest, HostEvent, HostServiceHandle,
    PendingApprovalInfo, PermissionStatus, check_permissions, open_accessibility_settings,
    open_screen_recording_settings,
};
use entangle_files::{TransferProgress, default_home_dir, list_dir, list_roots};
use entangle_identity::{AppConfig, ConfigStore, DeviceIdentity};
use entangle_proto::{
    ChromaMode, FileControlRequest, FileControlResponse, FileEntry, InputEvent, KeyMapMode,
    QualityPreset, ResolutionAdaptMode, TransferDirection,
};
use entangle_transport::{
    DiscoveredPeer, EndpointLocator, LanDiscovery, QuicTransport, WanSettings, WanSignalingStatus,
    local_lan_ipv4_addrs,
};
use iced::{Element, Event, Size, Subscription, Task, Theme, keyboard, window};
use tokio::sync::mpsc;

use crate::keymap::physical_to_canonical;
use crate::message::{ConnectedSessionPayload, HomeTab, Message, next_quality_preset};
use crate::renderer::pipeline::ViewScaleMode;
use crate::ui::{files, home, session, theme};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-256.png");
#[cfg(target_os = "macos")]
const APP_ICON_DOCK_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

fn app_window_icon() -> Option<window::Icon> {
    window::icon::from_file_data(APP_ICON_PNG, None).ok()
}

/// On macOS, `winit` ignores per-window icons; when running a bare binary via `cargo run`
/// (outside an `.app` bundle), we must explicitly set the AppKit Dock & Cmd+Tab icon.
#[cfg(target_os = "macos")]
fn apply_macos_dock_icon() {
    use objc2::AnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData};

    if let Some(mtm) = MainThreadMarker::new() {
        let data = NSData::with_bytes(APP_ICON_DOCK_PNG);
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            let app = NSApplication::sharedApplication(mtm);
            unsafe {
                app.setApplicationIconImage(Some(&image));
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn apply_macos_dock_icon() {}

#[derive(Debug, Clone)]
pub struct LaunchArgs {
    pub profile: Option<String>,
    pub port_override: Option<u16>,
}

pub enum WindowKind {
    Main,
    Session(SessionWindowState),
    Files(FilesWindowState),
}

const TOOLBAR_LOGICAL_HEIGHT: f32 = 42.0;

pub struct SessionWindowState {
    pub session_key: u64,
    pub handle: ClientSessionHandle,
    pub active_display_id: u32,
    pub quality: QualityPreset,
    pub scale_mode: ViewScaleMode,
    pub pan: (f32, f32),
    pub adapt_mode: ResolutionAdaptMode,
    pub chroma_mode: ChromaMode,
    pub sharpen_enabled: bool,
    pub logical_size: Size,
    pub scale_factor: f32,
    pub fullscreen: bool,
    pub audio_muted: bool,
    pub audio_volume: f32,
    pub clipboard_enabled: bool,
    pub keymap_mode: KeyMapMode,
    pub toolbar_visible: bool,
    pub last_frame_id: u64,
}

impl SessionWindowState {
    fn sync_viewport_to_host(&self) {
        let sf = self.scale_factor.max(0.5);
        let canvas_h = if self.toolbar_visible {
            (self.logical_size.height - TOOLBAR_LOGICAL_HEIGHT).max(200.0)
        } else {
            self.logical_size.height.max(200.0)
        };
        let phys_w = ((self.logical_size.width * sf).round() as u32 & !1).max(320);
        let phys_h = ((canvas_h * sf).round() as u32 & !1).max(200);
        self.handle
            .update_viewport(phys_w, phys_h, sf, self.adapt_mode);
    }
}

pub struct FilesWindowState {
    pub handle: ClientSessionHandle,
    pub local_dir: PathBuf,
    pub local_roots: Vec<FileEntry>,
    pub local_entries: Vec<FileEntry>,
    pub remote_dir: String,
    pub remote_roots: Vec<FileEntry>,
    pub remote_entries: Vec<FileEntry>,
    pub remote_error: Option<String>,
    pub transfers: Vec<TransferProgress>,
    pub cancel_flags: BTreeMap<u64, Arc<AtomicBool>>,
}

pub struct EntangleApp {
    pub store: ConfigStore,
    pub config: AppConfig,
    pub identity: DeviceIdentity,
    pub transport: QuicTransport,
    pub host: HostServiceHandle,
    pub discovery: Option<LanDiscovery>,
    pub local_ips: Vec<IpAddr>,
    pub listen_port: u16,

    // Multi-window registry
    pub windows: BTreeMap<window::Id, WindowKind>,
    pub main_window: Option<window::Id>,
    pub pending_sessions: BTreeMap<u64, ClientSessionHandle>,
    pub pending_files: BTreeMap<u64, ClientSessionHandle>,
    pub next_session_key: u64,

    // Home UI state
    pub home_tab: HomeTab,
    pub host_enabled: bool,
    pub current_pin: String,
    pub show_pin: bool,
    pub active_controller: Option<ActiveControllerInfo>,
    pub pending_approval: Option<PendingApprovalInfo>,
    pub permissions: PermissionStatus,
    last_permission_check: Instant,
    pub wan_status: WanSignalingStatus,
    pub wan_stun_input: String,
    pub discovered_peers: Vec<DiscoveredPeer>,
    pub connect_addr: String,
    pub connect_pin: String,
    pub remember_trust: bool,
    pub connecting: bool,
    pub connect_error: Option<String>,
    pub status_banner: Option<String>,
    pub status_banner_at: Option<Instant>,
    pub copied_feedback: Option<(&'static str, Instant)>,
    pub selected_peer_id: Option<entangle_identity::DeviceId>,

    // Event receiver from HostService & File Transfers
    host_events_rx: tokio::sync::broadcast::Receiver<HostEvent>,
    transfer_progress_tx: mpsc::Sender<(window::Id, TransferProgress)>,
    transfer_progress_rx: mpsc::Receiver<(window::Id, TransferProgress)>,
}

impl EntangleApp {
    pub fn boot(args: LaunchArgs) -> (Self, Task<Message>) {
        let store = ConfigStore::default_for_profile(args.profile.as_deref())
            .expect("config directory available");
        let mut config = store.load_or_create().expect("load or create config");
        if let Some(p) = args.port_override {
            config.listen_port = p;
        }
        let identity = config.identity().expect("valid Ed25519 identity");

        let transport = QuicTransport::bind(identity.clone(), config.listen_port)
            .expect("failed to bind QUIC UDP socket");
        let actual_port = transport.local_addr().port();

        if config.wan.enabled && !config.wan.signaling_url.trim().is_empty() {
            let _ = transport.enable_wan(WanSettings {
                signaling_url: config.wan.signaling_url.clone(),
                auth_token: config.wan.auth_token.clone(),
                stun_servers: config.wan.stun_servers.clone(),
            });
        }
        let wan_status = transport.wan_status();
        let wan_stun_input = config.wan.stun_servers.join(", ");

        let discovery = LanDiscovery::start(
            identity.device_id().clone(),
            config.device_name.clone(),
            actual_port,
            config.host_enabled,
        )
        .ok();

        let host = HostServiceHandle::start(
            transport.clone(),
            store.clone(),
            config.clone(),
            None,
            true,
        );
        let host_events_rx = host.subscribe();
        let current_pin = host.current_pin();
        let host_enabled = host.is_host_enabled();
        let (transfer_progress_tx, transfer_progress_rx) = mpsc::channel(128);

        let (_id, open_task) = window::open(window::Settings {
            size: Size::new(1140.0, 720.0),
            min_size: Some(Size::new(900.0, 580.0)),
            icon: app_window_icon(),
            ..window::Settings::default()
        });

        let app = Self {
            store,
            config,
            identity,
            transport,
            host,
            discovery,
            local_ips: local_lan_ipv4_addrs(),
            listen_port: actual_port,
            windows: BTreeMap::new(),
            main_window: None,
            pending_sessions: BTreeMap::new(),
            pending_files: BTreeMap::new(),
            next_session_key: 1,
            home_tab: HomeTab::LanDiscovery,
            host_enabled,
            current_pin,
            show_pin: true,
            active_controller: None,
            pending_approval: None,
            permissions: check_permissions(),
            last_permission_check: Instant::now(),
            wan_status,
            wan_stun_input,
            discovered_peers: Vec::new(),
            connect_addr: String::new(),
            connect_pin: String::new(),
            remember_trust: true,
            connecting: false,
            connect_error: None,
            status_banner: None,
            status_banner_at: None,
            copied_feedback: None,
            selected_peer_id: None,
            host_events_rx,
            transfer_progress_tx,
            transfer_progress_rx,
        };

        apply_macos_dock_icon();
        (app, open_task.map(Message::MainWindowOpened))
    }

    pub fn title(&self, window_id: window::Id) -> String {
        match self.windows.get(&window_id) {
            Some(WindowKind::Main) => {
                format!("Computer Entangle — {}", self.config.device_name)
            }
            Some(WindowKind::Session(s)) => {
                format!("远程控制 · {} ({})", s.handle.host_name, s.handle.host_device_id)
            }
            Some(WindowKind::Files(f)) => {
                format!("文件传输 · {}", f.handle.host_name)
            }
            None => "Computer Entangle".into(),
        }
    }

    pub fn theme(&self, _window_id: window::Id) -> Theme {
        theme::entangle_theme()
    }

    pub fn is_copied(&self, tag: &str) -> bool {
        self.copied_feedback
            .is_some_and(|(t, at)| t == tag && at.elapsed() < Duration::from_secs(2))
    }

    fn set_status_banner(&mut self, msg: impl Into<String>) {
        self.status_banner = Some(msg.into());
        self.status_banner_at = Some(Instant::now());
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            window::close_events().map(Message::WindowClosed),
            iced::event::listen_with(|event, _status, id| match event {
                Event::Keyboard(_)
                | Event::Window(window::Event::FileDropped(_))
                | Event::Window(window::Event::Focused)
                | Event::Window(window::Event::Unfocused)
                | Event::Window(window::Event::Resized(_))
                | Event::Window(window::Event::Rescaled(_)) => {
                    Some(Message::SystemEvent(id, event))
                }
                _ => None,
            }),
            // Background housekeeping tick (mDNS, host events, transfer progress, liveness)
            iced::time::every(Duration::from_millis(250)).map(|_| Message::Tick),
        ];

        // Event-driven video frame wakeup: renders immediately when each decoded frame arrives
        // with zero fixed-interval polling jitter and ~0% idle CPU when the desktop is static.
        for kind in self.windows.values() {
            if let WindowKind::Session(s) = kind {
                let data = FrameWatchSubscription {
                    session_key: s.session_key,
                    rx: s.handle.frame_subscription(),
                };
                subs.push(Subscription::run_with(data, build_frame_watch_stream));
            }
        }

        Subscription::batch(subs)
    }

    pub fn view(&self, window_id: window::Id) -> Element<'_, Message> {
        match self.windows.get(&window_id) {
            Some(WindowKind::Main) => home::view_home(self),
            Some(WindowKind::Session(s)) => session::view_session(window_id, s),
            Some(WindowKind::Files(f)) => files::view_files(window_id, f),
            None => home::view_home(self),
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::MainWindowOpened(id) => {
                apply_macos_dock_icon();
                self.main_window = Some(id);
                self.windows.insert(id, WindowKind::Main);
                Task::none()
            }
            Message::SessionWindowOpened {
                window_id,
                session_key,
            } => {
                if let Some(handle) = self.pending_sessions.remove(&session_key) {
                    let displays = handle.displays();
                    let active_display_id = displays
                        .iter()
                        .find(|d| d.is_primary)
                        .or_else(|| displays.first())
                        .map(|d| d.id)
                        .unwrap_or(1);
                    let default_sf = if cfg!(target_os = "macos") { 2.0 } else { 1.0 };
                    let state = SessionWindowState {
                        session_key,
                        handle,
                        active_display_id,
                        quality: QualityPreset::Auto,
                        scale_mode: ViewScaleMode::Fit,
                        pan: (0.5, 0.5),
                        adapt_mode: ResolutionAdaptMode::ViewportScale,
                        chroma_mode: ChromaMode::Yuv420,
                        sharpen_enabled: true,
                        logical_size: Size::new(1280.0, 780.0),
                        scale_factor: default_sf,
                        fullscreen: false,
                        audio_muted: !self.config.audio_enabled,
                        audio_volume: 1.0,
                        clipboard_enabled: self.config.clipboard_sync_enabled,
                        keymap_mode: KeyMapMode::SmartCrossOs,
                        toolbar_visible: true,
                        last_frame_id: 0,
                    };
                    state.sync_viewport_to_host();
                    self.windows.insert(window_id, WindowKind::Session(state));

                    return Task::batch([
                        window::size(window_id).map(move |sz| Message::SessionWindowGeometry {
                            window_id,
                            size: Some(sz),
                            scale_factor: None,
                        }),
                        window::scale_factor(window_id).map(move |sf| {
                            Message::SessionWindowGeometry {
                                window_id,
                                size: None,
                                scale_factor: Some(sf),
                            }
                        }),
                    ]);
                }
                Task::none()
            }
            Message::SessionWindowGeometry {
                window_id,
                size,
                scale_factor,
            } => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&window_id) {
                    if let Some(sz) = size {
                        s.logical_size = sz;
                    }
                    if let Some(sf) = scale_factor {
                        s.scale_factor = sf.max(0.5);
                    }
                    s.sync_viewport_to_host();
                }
                Task::none()
            }
            Message::FilesWindowOpened {
                window_id,
                session_key,
            } => {
                if let Some(handle) = self.pending_files.remove(&session_key) {
                    let local_dir = default_home_dir();
                    let local_entries = list_dir(&local_dir).unwrap_or_default();
                    let local_roots = list_roots();
                    let state = FilesWindowState {
                        handle: handle.clone(),
                        local_dir,
                        local_roots,
                        local_entries,
                        remote_dir: String::new(),
                        remote_roots: Vec::new(),
                        remote_entries: Vec::new(),
                        remote_error: None,
                        transfers: Vec::new(),
                        cancel_flags: BTreeMap::new(),
                    };
                    self.windows.insert(window_id, WindowKind::Files(state));

                    return Task::perform(
                        async move {
                            match handle.file_control(FileControlRequest::ListRoots).await {
                                Ok(FileControlResponse::Roots(r)) => Ok(r),
                                Ok(FileControlResponse::Error(e)) => Err(e),
                                Ok(_) => Err("远端返回了意外的根目录响应".into()),
                                Err(e) => Err(e.to_string()),
                            }
                        },
                        move |result| Message::FilesRemoteRootsLoaded { window_id, result },
                    );
                }
                Task::none()
            }
            Message::WindowClosed(id) => {
                if let Some(kind) = self.windows.remove(&id) {
                    match kind {
                        WindowKind::Main => {
                            self.main_window = None;
                            // Disconnect all active outbound sessions and exit app
                            for w in self.windows.values() {
                                if let WindowKind::Session(s) = w {
                                    s.handle.disconnect();
                                }
                            }
                            self.transport.close();
                            return iced::exit();
                        }
                        WindowKind::Session(s) => {
                            s.handle.send_input(InputEvent::ReleaseAll);
                            s.handle.disconnect();
                        }
                        WindowKind::Files(f) => {
                            for flag in f.cancel_flags.values() {
                                flag.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                }
                if self.windows.is_empty() {
                    iced::exit()
                } else {
                    Task::none()
                }
            }
            Message::SystemEvent(window_id, event) => {
                if matches!(event, Event::Window(window::Event::Focused))
                    && !self.permissions.all_granted()
                {
                    self.permissions = check_permissions();
                    self.last_permission_check = Instant::now();
                }
                let Some(WindowKind::Session(sess)) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                match event {
                    Event::Window(window::Event::Resized(new_size)) => {
                        sess.logical_size = new_size;
                        sess.sync_viewport_to_host();
                    }
                    Event::Window(window::Event::Rescaled(new_sf)) => {
                        sess.scale_factor = new_sf.max(0.5);
                        sess.sync_viewport_to_host();
                    }
                    Event::Keyboard(keyboard::Event::KeyPressed { physical_key, .. }) => {
                        if let Some(key) = physical_to_canonical(physical_key) {
                            sess.handle.send_input(InputEvent::Key {
                                key,
                                pressed: true,
                                mode: sess.keymap_mode,
                            });
                        }
                    }
                    Event::Keyboard(keyboard::Event::KeyReleased { physical_key, .. }) => {
                        if let Some(key) = physical_to_canonical(physical_key) {
                            sess.handle.send_input(InputEvent::Key {
                                key,
                                pressed: false,
                                mode: sess.keymap_mode,
                            });
                        }
                    }
                    Event::Window(window::Event::Unfocused) => {
                        sess.handle.send_input(InputEvent::ReleaseAll);
                    }
                    Event::Window(window::Event::FileDropped(local_path))
                        if local_path.is_file() =>
                    {
                        let handle = sess.handle.clone();
                        let file_name = local_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "uploaded.bin".into());
                        let tid = handle.next_transfer_id();
                        let cancel = Arc::new(AtomicBool::new(false));
                        return Task::perform(
                            async move {
                                // Upload dropped file into remote user's Downloads or Home root
                                let target_dir = match handle
                                    .file_control(FileControlRequest::ListRoots)
                                    .await
                                {
                                    Ok(FileControlResponse::Roots(roots)) => roots
                                        .iter()
                                        .find(|r| r.name == "Downloads")
                                        .or_else(|| roots.first())
                                        .map(|r| r.path.clone())
                                        .unwrap_or_else(|| ".".into()),
                                    _ => ".".into(),
                                };
                                let remote_path = join_remote_path(&target_dir, &file_name);
                                let _ = handle
                                    .upload_file(tid, local_path, remote_path, cancel, None)
                                    .await;
                            },
                            |_| Message::Tick,
                        );
                    }
                    _ => {}
                }
                Task::none()
            }
            Message::VideoFrameReady(_frame_id) => {
                // Lightweight redraw trigger woken directly by decoded video frames
                for kind in self.windows.values_mut() {
                    if let WindowKind::Session(s) = kind
                        && let Some(frame) = s.handle.latest_frame()
                    {
                        s.last_frame_id = frame.frame_id;
                    }
                }
                Task::none()
            }
            Message::Tick => {
                if !self.permissions.all_granted()
                    && self.last_permission_check.elapsed() >= Duration::from_secs(1)
                {
                    self.permissions = check_permissions();
                    self.last_permission_check = Instant::now();
                }
                // Poll mDNS discovered peers & WAN signaling status
                if let Some(disc) = &self.discovery {
                    self.discovered_peers = disc.snapshot();
                }
                self.wan_status = self.transport.wan_status();
                // Drain HostService events
                while let Ok(ev) = self.host_events_rx.try_recv() {
                    self.handle_host_event(ev);
                }
                // Drain file transfer progress updates
                while let Ok((win_id, prog)) = self.transfer_progress_rx.try_recv() {
                    self.apply_transfer_progress(win_id, prog);
                }
                // Auto-dismiss transient UI feedback states
                if let Some((_, at)) = self.copied_feedback
                    && at.elapsed() >= Duration::from_secs(2)
                {
                    self.copied_feedback = None;
                }
                if let Some(at) = self.status_banner_at
                    && at.elapsed() >= Duration::from_secs(4)
                {
                    self.status_banner = None;
                    self.status_banner_at = None;
                }
                // Update last_frame_id on active session windows & auto-close disconnected ones
                let mut dead_sessions = Vec::new();
                for (wid, kind) in &mut self.windows {
                    if let WindowKind::Session(s) = kind {
                        if !s.handle.is_connected() {
                            dead_sessions.push(*wid);
                        } else if let Some(frame) = s.handle.latest_frame() {
                            s.last_frame_id = frame.frame_id;
                        }
                    }
                }
                if !dead_sessions.is_empty() {
                    let tasks: Vec<Task<Message>> =
                        dead_sessions.into_iter().map(window::close).collect();
                    return Task::batch(tasks);
                }
                Task::none()
            }
            Message::SelectHomeTab(tab) => {
                self.home_tab = tab;
                Task::none()
            }
            Message::ToggleHostEnabled(enabled) => {
                self.host_enabled = enabled;
                self.config.host_enabled = enabled;
                self.host.set_host_enabled(enabled);
                if let Some(disc) = &self.discovery {
                    if enabled {
                        let _ = disc.advertise(
                            self.identity.device_id(),
                            &self.config.device_name,
                            self.listen_port,
                        );
                    } else {
                        disc.stop_advertising();
                    }
                }
                Task::none()
            }
            Message::ToggleShowPin => {
                self.show_pin = !self.show_pin;
                Task::none()
            }
            Message::RotatePin => {
                self.current_pin = self.host.rotate_pin();
                self.set_status_banner("已刷新 6 位临时连接码");
                Task::none()
            }
            Message::CopyText { value, tag, label } => {
                self.copied_feedback = Some((tag, Instant::now()));
                self.set_status_banner(format!("已复制{label} {value}"));
                iced::clipboard::write(value)
            }
            Message::DismissStatusBanner => {
                self.status_banner = None;
                self.status_banner_at = None;
                Task::none()
            }
            Message::DismissConnectError => {
                self.connect_error = None;
                Task::none()
            }
            Message::KickActiveController => {
                self.host.disconnect_active_controller("本机主动断开");
                self.active_controller = None;
                Task::none()
            }
            Message::RespondApproval { request_id, allow } => {
                self.host.respond_approval(request_id, allow);
                self.pending_approval = None;
                Task::none()
            }
            Message::RefreshPermissions => {
                self.permissions = check_permissions();
                self.last_permission_check = Instant::now();
                if self.permissions.all_granted() {
                    self.set_status_banner("系统权限检查已全部通过");
                } else {
                    self.set_status_banner("权限仍未生效：若开关已开启请移除旧项后重新添加并重启应用");
                }
                Task::none()
            }
            Message::OpenScreenRecordingSettings => {
                open_screen_recording_settings();
                self.permissions = check_permissions();
                self.last_permission_check = Instant::now();
                Task::none()
            }
            Message::OpenAccessibilitySettings => {
                open_accessibility_settings();
                self.permissions = check_permissions();
                self.last_permission_check = Instant::now();
                Task::none()
            }
            Message::ConnectAddrChanged(v) => {
                self.connect_addr = v;
                self.selected_peer_id = None;
                self.connect_error = None;
                Task::none()
            }
            Message::ConnectPinChanged(v) => {
                self.connect_pin = v;
                self.connect_error = None;
                Task::none()
            }
            Message::ToggleRememberTrust(v) => {
                self.remember_trust = v;
                Task::none()
            }
            Message::SelectDiscoveredPeer(peer) => {
                self.connect_addr = peer.addr.to_string();
                self.selected_peer_id = Some(peer.device_id);
                self.connect_error = None;
                Task::none()
            }
            Message::SelectRecentAddr(addr) => {
                self.connect_addr = addr;
                self.selected_peer_id = None;
                self.connect_error = None;
                Task::none()
            }
            Message::ConnectSubmitted => {
                if self.connecting {
                    return Task::none();
                }
                let raw = self.connect_addr.trim().to_string();
                if raw.is_empty() {
                    self.connect_error =
                        Some("请输入目标局域网 IP:端口 或公网设备码 (ENT-XXX-XXX-XXX)".into());
                    return Task::none();
                }

                let (locator, display_target) = if let Some(dev_id) = parse_wan_device_id(&raw) {
                    if !self.config.wan.enabled || self.config.wan.signaling_url.trim().is_empty() {
                        self.connect_error = Some(
                            "通过设备码跨公网连接前，请先在「设置与安全」启用并配置 Cloudflare 信令服务器".into(),
                        );
                        return Task::none();
                    }
                    let target_str = dev_id.as_str().to_string();
                    (
                        EndpointLocator::WanPeer {
                            device_id: dev_id,
                            signaling_url: self.config.wan.signaling_url.clone(),
                            ice_servers: self.config.wan.stun_servers.clone(),
                            relay_fallback: None,
                        },
                        target_str,
                    )
                } else {
                    let normalized = if raw.contains(':') {
                        raw.clone()
                    } else {
                        format!("{raw}:{}", entangle_proto::DEFAULT_PORT)
                    };
                    let addr: SocketAddr = match normalized.parse() {
                        Ok(a) => a,
                        Err(_) => {
                            self.connect_error = Some(format!(
                                "无效的地址或设备码: {normalized}（示例: 192.168.1.20:29480 或 ENT-123-456-789）"
                            ));
                            return Task::none();
                        }
                    };
                    (
                        EndpointLocator::LanDirect {
                            addr,
                            expected_device_id: self.selected_peer_id.clone(),
                        },
                        normalized,
                    )
                };

                self.connecting = true;
                self.connect_error = None;

                let transport = self.transport.clone();
                let identity = self.identity.clone();
                let req = ConnectRequest {
                    locator,
                    pin_or_password: if self.connect_pin.trim().is_empty() {
                        None
                    } else {
                        Some(self.connect_pin.trim().to_string())
                    },
                    request_trust: self.remember_trust,
                    device_name: self.config.device_name.clone(),
                    preferred_codec: Some(self.config.preferred_codec),
                    enable_audio: self.config.audio_enabled,
                    enable_clipboard: self.config.clipboard_sync_enabled,
                };

                Task::perform(
                    async move {
                        ClientSessionHandle::connect(&transport, &identity, req)
                            .await
                            .map(|handle| ConnectedSessionPayload { handle })
                            .map_err(|e| e.to_string())
                    },
                    move |result| Message::ConnectFinished {
                        target_addr: display_target,
                        result,
                    },
                )
            }
            Message::ConnectFinished {
                target_addr,
                result,
            } => {
                self.connecting = false;
                match result {
                    Ok(payload) => {
                        let handle = payload.handle;
                        self.config.record_recent_peer(
                            Some(handle.host_device_id.clone()),
                            handle.host_name.clone(),
                            target_addr,
                            handle.host_os,
                        );
                        let _ = self.store.save(&self.config);
                        self.host.update_config(|c| *c = self.config.clone());

                        let session_key = self.next_session_key;
                        self.next_session_key += 1;
                        self.pending_sessions.insert(session_key, handle);

                        let (_id, open_task) = window::open(window::Settings {
                            size: Size::new(1280.0, 780.0),
                            min_size: Some(Size::new(640.0, 420.0)),
                            icon: app_window_icon(),
                            ..window::Settings::default()
                        });
                        open_task.map(move |window_id| Message::SessionWindowOpened {
                            window_id,
                            session_key,
                        })
                    }
                    Err(err) => {
                        self.connect_error = Some(format!("连接失败: {err}"));
                        Task::none()
                    }
                }
            }

            // --- Remote Session Controls ---
            Message::SessionInput(win_id, event) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id) {
                    s.handle.send_input(event);
                }
                Task::none()
            }
            Message::SessionSelectDisplay(win_id, display_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.active_display_id = display_id;
                    s.handle.select_display(
                        display_id,
                        Some(self.config.preferred_codec),
                        s.quality,
                    );
                }
                Task::none()
            }
            Message::SessionCycleQuality(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.quality = next_quality_preset(s.quality);
                    s.handle.select_display(
                        s.active_display_id,
                        Some(self.config.preferred_codec),
                        s.quality,
                    );
                }
                Task::none()
            }
            Message::SessionCycleScaleMode(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.scale_mode = s.scale_mode.next();
                    s.pan = (0.5, 0.5);
                }
                Task::none()
            }
            Message::SessionSetPan(win_id, pan) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.pan = (pan.0.clamp(0.0, 1.0), pan.1.clamp(0.0, 1.0));
                }
                Task::none()
            }
            Message::SessionCycleAdaptMode(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.adapt_mode = s.adapt_mode.next();
                    s.sync_viewport_to_host();
                }
                Task::none()
            }
            Message::SessionToggleSharpen(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.sharpen_enabled = !s.sharpen_enabled;
                }
                Task::none()
            }
            Message::SessionToggleChromaMode(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.chroma_mode = s.chroma_mode.toggle();
                    s.handle.set_chroma_mode(s.chroma_mode);
                }
                Task::none()
            }
            Message::SessionToggleFullscreen(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.fullscreen = !s.fullscreen;
                    let mode = if s.fullscreen {
                        window::Mode::Fullscreen
                    } else {
                        window::Mode::Windowed
                    };
                    return window::set_mode(win_id, mode);
                }
                Task::none()
            }
            Message::SessionToggleAudioMute(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.audio_muted = !s.audio_muted;
                    s.handle.set_audio_muted(s.audio_muted);
                }
                Task::none()
            }
            Message::SessionAudioVolume(win_id, vol) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.audio_volume = vol;
                    s.handle.set_audio_volume(vol);
                }
                Task::none()
            }
            Message::SessionToggleClipboard(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.clipboard_enabled = !s.clipboard_enabled;
                    s.handle.set_clipboard_enabled(s.clipboard_enabled);
                }
                Task::none()
            }
            Message::SessionToggleKeyMapMode(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.keymap_mode = match s.keymap_mode {
                        KeyMapMode::SmartCrossOs => KeyMapMode::Raw,
                        KeyMapMode::Raw => KeyMapMode::SmartCrossOs,
                    };
                }
                Task::none()
            }
            Message::SessionSendSpecial(win_id, combo) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id) {
                    s.handle.send_input(InputEvent::SpecialCombo(combo));
                }
                Task::none()
            }
            Message::SessionToggleToolbar(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.toolbar_visible = !s.toolbar_visible;
                    s.sync_viewport_to_host();
                }
                Task::none()
            }
            Message::SessionOpenFileManager(win_id) => {
                let Some(WindowKind::Session(s)) = self.windows.get(&win_id) else {
                    return Task::none();
                };
                let key = s.session_key;
                let handle = s.handle.clone();
                self.pending_files.insert(key, handle);
                let (_id, open_task) = window::open(window::Settings {
                    size: Size::new(980.0, 620.0),
                    min_size: Some(Size::new(720.0, 480.0)),
                    icon: app_window_icon(),
                    ..window::Settings::default()
                });
                open_task.map(move |window_id| Message::FilesWindowOpened {
                    window_id,
                    session_key: key,
                })
            }
            Message::SessionDisconnect(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id) {
                    s.handle.disconnect();
                }
                window::close(win_id)
            }

            // --- File Manager Window ---
            Message::FilesLocalNavigate(win_id, path) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id)
                    && let Ok(entries) = list_dir(&path)
                {
                    f.local_dir = path;
                    f.local_entries = entries;
                }
                Task::none()
            }
            Message::FilesLocalUp(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id)
                    && let Some(parent) = f.local_dir.parent().map(|p| p.to_path_buf())
                    && let Ok(entries) = list_dir(&parent)
                {
                    f.local_dir = parent;
                    f.local_entries = entries;
                }
                Task::none()
            }
            Message::FilesLocalRefresh(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.local_entries = list_dir(&f.local_dir).unwrap_or_default();
                }
                Task::none()
            }
            Message::FilesRemoteRootsLoaded { window_id, result } => {
                match result {
                    Ok(roots) => {
                        let initial = roots.first().map(|r| r.path.clone());
                        if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                            f.remote_roots = roots;
                            f.remote_error = None;
                        }
                        if let Some(path) = initial {
                            return self.load_remote_dir(window_id, path);
                        }
                    }
                    Err(e) => {
                        if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                            f.remote_error = Some(e);
                        }
                    }
                }
                Task::none()
            }
            Message::FilesRemoteNavigate(win_id, path) => self.load_remote_dir(win_id, path),
            Message::FilesRemoteUp(win_id) => {
                let parent = self.windows.get(&win_id).and_then(|w| match w {
                    WindowKind::Files(f) => parent_remote_path(&f.remote_dir),
                    _ => None,
                });
                if let Some(p) = parent {
                    self.load_remote_dir(win_id, p)
                } else {
                    Task::none()
                }
            }
            Message::FilesRemoteRefresh(win_id) => {
                let current = self.windows.get(&win_id).and_then(|w| match w {
                    WindowKind::Files(f) if !f.remote_dir.is_empty() => Some(f.remote_dir.clone()),
                    _ => None,
                });
                if let Some(p) = current {
                    self.load_remote_dir(win_id, p)
                } else {
                    Task::none()
                }
            }
            Message::FilesRemoteLoaded {
                window_id,
                path,
                result,
            } => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    match result {
                        Ok(entries) => {
                            f.remote_dir = path;
                            f.remote_entries = entries;
                            f.remote_error = None;
                        }
                        Err(e) => {
                            f.remote_error = Some(e);
                        }
                    }
                }
                Task::none()
            }
            Message::FilesUpload {
                window_id,
                local_path,
            } => {
                let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                if f.remote_dir.is_empty() {
                    return Task::none();
                }
                let file_name = local_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file.bin".into());
                let remote_path = join_remote_path(&f.remote_dir, &file_name);
                let transfer_id = f.handle.next_transfer_id();
                let cancel = Arc::new(AtomicBool::new(false));
                f.cancel_flags.insert(transfer_id, cancel.clone());
                f.transfers.insert(
                    0,
                    TransferProgress {
                        transfer_id,
                        direction: TransferDirection::Upload,
                        file_name,
                        bytes_done: 0,
                        total_bytes: std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0),
                        speed_bytes_per_sec: 0,
                        status: entangle_files::TransferStatus::Running,
                    },
                );

                let handle = f.handle.clone();
                let ui_tx = self.transfer_progress_tx.clone();
                tokio::spawn(async move {
                    let (ptx, mut prx) = mpsc::channel(32);
                    let forward_tx = ui_tx.clone();
                    tokio::spawn(async move {
                        while let Some(p) = prx.recv().await {
                            let _ = forward_tx.send((window_id, p)).await;
                        }
                    });
                    if let Err(e) = handle
                        .upload_file(transfer_id, local_path, remote_path, cancel, Some(ptx))
                        .await
                    {
                        tracing::warn!("upload failed: {e}");
                    }
                });
                Task::none()
            }
            Message::FilesDownload {
                window_id,
                remote_entry,
            } => {
                let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                let local_dest = f.local_dir.join(&remote_entry.name);
                let transfer_id = f.handle.next_transfer_id();
                let cancel = Arc::new(AtomicBool::new(false));
                f.cancel_flags.insert(transfer_id, cancel.clone());
                f.transfers.insert(
                    0,
                    TransferProgress {
                        transfer_id,
                        direction: TransferDirection::Download,
                        file_name: remote_entry.name.clone(),
                        bytes_done: 0,
                        total_bytes: remote_entry.size,
                        speed_bytes_per_sec: 0,
                        status: entangle_files::TransferStatus::Running,
                    },
                );

                let handle = f.handle.clone();
                let ui_tx = self.transfer_progress_tx.clone();
                tokio::spawn(async move {
                    let (ptx, mut prx) = mpsc::channel(32);
                    let forward_tx = ui_tx.clone();
                    tokio::spawn(async move {
                        while let Some(p) = prx.recv().await {
                            let _ = forward_tx.send((window_id, p)).await;
                        }
                    });
                    if let Err(e) = handle
                        .download_file(
                            transfer_id,
                            remote_entry.path,
                            &local_dest,
                            cancel,
                            Some(ptx),
                        )
                        .await
                    {
                        tracing::warn!("download failed: {e}");
                    }
                });
                Task::none()
            }
            Message::FilesCancelTransfer(win_id, tid) => {
                if let Some(WindowKind::Files(f)) = self.windows.get(&win_id)
                    && let Some(flag) = f.cancel_flags.get(&tid)
                {
                    flag.store(true, Ordering::Relaxed);
                }
                Task::none()
            }

            // --- Settings ---
            Message::SettingDeviceNameChanged(v) => {
                self.config.device_name = v;
                Task::none()
            }
            Message::SettingFixedPasswordChanged(v) => {
                self.config.fixed_password = if v.is_empty() { None } else { Some(v) };
                Task::none()
            }
            Message::SettingToggleManualApproval(v) => {
                self.config.require_manual_approval = v;
                Task::none()
            }
            Message::SettingSelectCodec(c) => {
                self.config.preferred_codec = c;
                Task::none()
            }
            Message::SettingToggleDefaultAudio(v) => {
                self.config.audio_enabled = v;
                Task::none()
            }
            Message::SettingToggleDefaultClipboard(v) => {
                self.config.clipboard_sync_enabled = v;
                Task::none()
            }
            Message::SettingToggleWanEnabled(v) => {
                self.config.wan.enabled = v;
                Task::none()
            }
            Message::SettingWanSignalingChanged(v) => {
                self.config.wan.signaling_url = v;
                Task::none()
            }
            Message::SettingWanAuthTokenChanged(v) => {
                self.config.wan.auth_token = v;
                Task::none()
            }
            Message::SettingWanStunChanged(v) => {
                self.wan_stun_input = v.clone();
                self.config.wan.stun_servers = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                Task::none()
            }
            Message::SettingSave => {
                let _ = self.store.save(&self.config);
                self.host.update_config(|c| *c = self.config.clone());
                if self.config.wan.enabled && !self.config.wan.signaling_url.trim().is_empty() {
                    match self.transport.enable_wan(WanSettings {
                        signaling_url: self.config.wan.signaling_url.clone(),
                        auth_token: self.config.wan.auth_token.clone(),
                        stun_servers: self.config.wan.stun_servers.clone(),
                    }) {
                        Ok(()) => {
                            self.set_status_banner("配置已保存，正在连接公网信令服务器...");
                        }
                        Err(e) => {
                            self.set_status_banner(format!("公网配置无效: {e}"));
                        }
                    }
                } else {
                    self.transport.disable_wan();
                    self.set_status_banner("配置已保存");
                }
                self.wan_status = self.transport.wan_status();
                Task::none()
            }
            Message::RevokeTrustedDevice(device_id) => {
                if self.config.revoke_trusted_device(&device_id) {
                    let _ = self.store.save(&self.config);
                    self.host.update_config(|c| *c = self.config.clone());
                    self.set_status_banner(format!("已移除可信设备 {device_id}"));
                }
                Task::none()
            }
        }
    }

    fn handle_host_event(&mut self, ev: HostEvent) {
        match ev {
            HostEvent::Listening { port } => {
                self.listen_port = port;
            }
            HostEvent::PinChanged(pin) => {
                self.current_pin = pin;
            }
            HostEvent::ApprovalRequested(info) => {
                self.pending_approval = Some(info);
            }
            HostEvent::ControllerConnected(info) => {
                self.pending_approval = None;
                self.active_controller = Some(info);
            }
            HostEvent::ControllerDisconnected { reason, .. } => {
                self.active_controller = None;
                self.set_status_banner(format!("被控会话已结束: {reason}"));
            }
            HostEvent::Error(e) => {
                self.set_status_banner(format!("被控服务告警: {e}"));
            }
        }
    }

    fn load_remote_dir(&self, window_id: window::Id, path: String) -> Task<Message> {
        let Some(WindowKind::Files(f)) = self.windows.get(&window_id) else {
            return Task::none();
        };
        let handle = f.handle.clone();
        let target = path.clone();
        Task::perform(
            async move {
                match handle
                    .file_control(FileControlRequest::ListDir { path: target })
                    .await
                {
                    Ok(FileControlResponse::DirEntries { entries, .. }) => Ok(entries),
                    Ok(FileControlResponse::Error(e)) => Err(e),
                    Ok(_) => Err("远端返回了意外的目录响应".into()),
                    Err(e) => Err(e.to_string()),
                }
            },
            move |result| Message::FilesRemoteLoaded {
                window_id,
                path,
                result,
            },
        )
    }

    fn apply_transfer_progress(&mut self, win_id: window::Id, prog: TransferProgress) {
        if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
            if let Some(existing) = f
                .transfers
                .iter_mut()
                .find(|t| t.transfer_id == prog.transfer_id)
            {
                *existing = prog.clone();
            } else {
                f.transfers.insert(0, prog.clone());
            }
            if prog.status == entangle_files::TransferStatus::Completed {
                f.local_entries = list_dir(&f.local_dir).unwrap_or_default();
            }
        }
    }
}

struct FrameWatchSubscription {
    session_key: u64,
    rx: tokio::sync::watch::Receiver<u64>,
}

impl Hash for FrameWatchSubscription {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.session_key.hash(state);
    }
}

fn build_frame_watch_stream(
    sub: &FrameWatchSubscription,
) -> impl iced::futures::Stream<Item = Message> + use<> {
    let rx = sub.rx.clone();
    iced::futures::stream::unfold(rx, |mut rx| async move {
        rx.changed().await.ok()?;
        let frame_id = *rx.borrow_and_update();
        Some((Message::VideoFrameReady(frame_id), rx))
    })
}

fn parse_wan_device_id(input: &str) -> Option<entangle_identity::DeviceId> {
    let upper = input.trim().to_ascii_uppercase();
    let parts: Vec<&str> = upper.split('-').collect();
    if parts.len() == 4
        && parts[0] == "ENT"
        && parts[1..].iter().all(|p| p.len() == 3 && p.chars().all(|c| c.is_ascii_digit()))
    {
        Some(entangle_identity::DeviceId(upper))
    } else {
        None
    }
}

fn join_remote_path(dir: &str, name: &str) -> String {
    let sep = if dir.contains('\\') { '\\' } else { '/' };
    if dir.ends_with('/') || dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}{sep}{name}")
    }
}

fn parent_remote_path(dir: &str) -> Option<String> {
    let trimmed = dir.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pos) = trimmed.rfind(['/', '\\']) {
        if pos == 0 {
            return Some("/".into());
        }
        let parent = &trimmed[..pos];
        if parent.ends_with(':') {
            return Some(format!("{parent}\\"));
        }
        return Some(parent.to_string());
    }
    None
}
