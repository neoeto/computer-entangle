use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use entangle_core::{
    ActiveControllerInfo, ClientSessionHandle, ConnectRequest, DisconnectKind, HostEvent,
    HostServiceHandle, PendingApprovalInfo, PermissionStatus, check_permissions,
    open_accessibility_settings, open_screen_recording_settings,
};
use entangle_files::{
    TransferProgress, collect_local_files_recursive, default_home_dir, list_dir, list_roots,
};
use entangle_identity::{
    AddressBookEntry, AppConfig, AuditLogEntry, ConfigStore, DeviceId, DeviceIdentity, ThemeMode,
};
use entangle_proto::{
    AnnotationCommand, AnnotationShape, AnnotationStroke, CanonicalKey, ChromaMode,
    DEFAULT_ANNOTATION_COLOR_RGBA, DEFAULT_ANNOTATION_FADE_MS, DEFAULT_ANNOTATION_HOLD_MS,
    DEFAULT_ANNOTATION_STROKE_WIDTH, DisplayInfo, FileControlRequest, FileControlResponse,
    FileEntry, InputEvent, KeyMapMode, MAX_ANNOTATION_POINTS, NormalizedPoint, OsKind,
    QualityPreset, ResolutionAdaptMode, SessionMode, SessionPermissions, SpecialCombo,
    TransferDirection, VideoCodecKind,
};
use entangle_transport::{
    DiscoveredPeer, EndpointLocator, LanDiscovery, QuicTransport, WanSettings, WanSignalingStatus,
    format_mac_address, local_lan_ipv4_addrs, parse_mac_address, send_wake_on_lan,
};
use iced::widget;
use iced::{Element, Event, Size, Subscription, Task, Theme, keyboard, window};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::annotation::overlay::HostAnnotationOverlay;
use crate::annotation::raster::{PixelOrder, rasterize_strokes};
use crate::annotation::{AnnotationStore, AnnotationTool, DEFAULT_ERASER_RADIUS};
use crate::autostart;
use crate::glow_overlay::HostGlowOverlay;
use crate::keymap::{physical_to_canonical, physical_to_navigation};
use crate::message::{
    AuditFilter, ConnectIntent, ConnectedSessionPayload, HomeTab, Message, OpenedTerminalPayload,
    PermissionKind, SessionToolbarMenu,
};
use crate::native_gestures::{
    NativeCanvasSlot, NativeCanvasTarget, NativeGestureKind, SideButtonMode,
};
use crate::path_complete::{
    PathBarSide, PathDropdownState, TabCompletionOutcome, append_trailing_sep,
    compute_tab_completion, split_path_for_completion,
};
use crate::renderer::map_logical_point_to_normalized;
use crate::renderer::pipeline::{AnnotationOverlayFrame, ViewScaleMode};
use crate::terminal_keys::encode_terminal_key;
use crate::tray::{AppTray, TrayAction};
use crate::ui::support::SessionChatState;
use crate::ui::terminal::{
    TerminalLifecycleEvent, TerminalPanelState, TerminalSelection, TerminalTabState,
    TerminalTabStatus, TerminalTarget, TerminalWindowState, default_terminal_dims,
};
use crate::ui::{files, home, session, support, terminal, theme};
use crate::updater::{
    DEFAULT_GITHUB_REPO, ReleaseUpdateInfo, check_for_github_update, open_url_in_browser,
};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-256.png");
#[cfg(target_os = "macos")]
const APP_ICON_DOCK_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

fn app_window_icon() -> Option<window::Icon> {
    window::icon::from_file_data(APP_ICON_PNG, None).ok()
}

fn open_main_window() -> Task<Message> {
    let (_, open_task) = window::open(window::Settings {
        size: Size::new(1140.0, 720.0),
        maximized: true,
        min_size: Some(Size::new(900.0, 580.0)),
        icon: app_window_icon(),
        ..window::Settings::default()
    });
    open_task.map(Message::MainWindowOpened)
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
    pub minimized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerOnlineState {
    LanOnline,
    WanOnline,
    Offline,
    Unknown,
}

#[derive(Debug, Clone, Default)]
pub struct AddressBookEditor {
    pub editing_id: Option<String>,
    pub alias: String,
    pub device_id: String,
    pub addr: String,
    pub group: String,
    pub mac_address: String,
    pub broadcast_addr: String,
    pub note: String,
    pub os: OsKind,
    pub pinned: bool,
}

#[derive(Debug, Clone)]
pub struct ReconnectState {
    pub attempt: u32,
    pub next_retry_at: Instant,
    pub in_flight: bool,
    pub last_error: Option<String>,
}

pub fn reconnect_backoff_secs(attempt: u32) -> u64 {
    match attempt {
        0 => 1,
        1 => 2,
        2 => 4,
        3 => 8,
        _ => 15,
    }
}

pub enum WindowKind {
    Main,
    Session(Box<SessionWindowState>),
    Files(Box<FilesWindowState>),
    Terminal(Box<TerminalWindowState>),
    HostSupportChat,
}

pub enum PendingTerminalInit {
    New {
        handle: ClientSessionHandle,
        cwd: Option<String>,
    },
    Migrated {
        handle: ClientSessionHandle,
        panel: TerminalPanelState,
    },
}

const TOOLBAR_LOGICAL_HEIGHT: f32 = 42.0;

pub struct SessionWindowState {
    pub session_key: u64,
    pub handle: ClientSessionHandle,
    pub active_display_id: u32,
    pub quality: QualityPreset,
    /// Optional user-selected maximum FPS cap (`None` = auto / follow screen & quality).
    pub max_fps_cap: Option<u8>,
    /// Last probed local display refresh rate (60 / 90 / 120 Hz).
    monitor_refresh_hz: u8,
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
    pub ime_passthrough: bool,
    pub trackpad_gestures: bool,
    pub side_button_mode: SideButtonMode,
    pub native_canvas_slot: NativeCanvasSlot,
    pub ime_preedit: String,
    pub suppressed_keys: HashSet<CanonicalKey>,
    pub view_only: bool,
    pub privacy_mode: bool,
    pub exclusive_virtual_display: bool,
    pub auto_virtual_display_sent: bool,
    pub known_virtual_display_id: Option<u32>,
    pub has_window_geometry: bool,
    pub is_secondary_display_window: bool,
    pub recording_started_at: Option<Instant>,
    pub session_notice: Option<String>,
    pub session_notice_at: Option<Instant>,
    pub toolbar_visible: bool,
    pub open_toolbar_menu: Option<SessionToolbarMenu>,
    pub terminal_drawer: Option<TerminalPanelState>,
    // Remote support: persistent screen annotation & quick chat
    pub annotation_mode: bool,
    pub annotation_tool: AnnotationTool,
    pub annotation_color: [u8; 4],
    pub active_drag_stroke: Option<AnnotationStroke>,
    pub last_eraser_point: Option<NormalizedPoint>,
    pub annotations: AnnotationStore,
    pub annotation_overlay_cache: Option<Arc<AnnotationOverlayFrame>>,
    pub annotation_overlay_version: u64,
    pub chat_open: bool,
    pub chat_focused: bool,
    pub last_frame_id: u64,
    last_refresh_probe: Option<Instant>,
    pub reconnect: Option<ReconnectState>,
}

impl SessionWindowState {
    fn canvas_physical_viewport(&self) -> (u32, u32, f32) {
        let sf = self.scale_factor.max(0.5);
        let canvas_h = if self.toolbar_visible {
            (self.logical_size.height - TOOLBAR_LOGICAL_HEIGHT).max(200.0)
        } else {
            self.logical_size.height.max(200.0)
        };
        let canvas_h = if self.terminal_drawer.is_some() {
            (canvas_h * 0.6).max(200.0)
        } else {
            canvas_h
        };
        let phys_w = ((self.logical_size.width * sf).round() as u32 & !1).max(640);
        let phys_h = ((canvas_h * sf).round() as u32 & !1).max(400);
        (phys_w, phys_h, sf)
    }

    fn sync_viewport_to_host(&self) {
        if self.is_secondary_display_window {
            return;
        }
        let (phys_w, phys_h, sf) = self.canvas_physical_viewport();
        self.handle
            .update_viewport(phys_w, phys_h, sf, self.adapt_mode);
    }

    fn effective_max_fps(&self) -> u8 {
        resolve_effective_max_fps(self.max_fps_cap, self.monitor_refresh_hz)
    }

    fn sync_max_fps_to_host(&self) {
        if !self.is_secondary_display_window {
            self.handle.set_viewer_refresh_rate(self.effective_max_fps());
        }
    }

    fn restore_state_to_host(&self, preferred_codec: VideoCodecKind) {
        self.handle
            .select_display(self.active_display_id, Some(preferred_codec), self.quality);
        self.sync_max_fps_to_host();
        self.sync_viewport_to_host();
        self.handle.set_chroma_mode(self.chroma_mode);
        self.handle.set_audio_muted(self.audio_muted);
        self.handle.set_audio_volume(self.audio_volume);
        self.handle.set_clipboard_enabled(self.clipboard_enabled);
        if self.privacy_mode {
            self.handle.set_privacy_mode(true, true);
        }
        if self.exclusive_virtual_display && !self.is_secondary_display_window {
            let (phys_w, phys_h, sf) = self.canvas_physical_viewport();
            self.handle
                .set_exclusive_virtual_display(true, phys_w, phys_h, sf);
        }
    }

    fn set_notice(&mut self, msg: impl Into<String>) {
        self.session_notice = Some(msg.into());
        self.session_notice_at = Some(Instant::now());
    }

    fn refresh_annotation_overlay(&mut self, now: Instant) {
        self.annotations.prune_expired(now);
        let active = self
            .annotations
            .active_for_display(self.active_display_id, now);
        if active.is_empty() {
            self.annotation_overlay_cache = None;
            return;
        }
        let (src_w, src_h) = self
            .handle
            .latest_frame_for_display(self.active_display_id)
            .map(|f| (f.width.max(64), f.height.max(64)))
            .unwrap_or((1280, 720));
        let aspect = (src_h as f32) / (src_w as f32).max(1.0);
        let bmp_w = src_w.clamp(320, 1440);
        let bmp_h = ((bmp_w as f32) * aspect).round().clamp(180.0, 960.0) as u32;
        let mut rgba = Vec::new();
        rasterize_strokes(&active, bmp_w, bmp_h, PixelOrder::PremulRgba, &mut rgba);
        self.annotation_overlay_version = self.annotation_overlay_version.wrapping_add(1).max(1);
        self.annotation_overlay_cache = Some(Arc::new(AnnotationOverlayFrame {
            version: self.annotation_overlay_version,
            width: bmp_w,
            height: bmp_h,
            rgba,
        }));
    }
}

#[derive(Debug, Clone)]
pub enum FileActionDialog {
    CreateDir {
        is_remote: bool,
        name: String,
    },
    Rename {
        is_remote: bool,
        original_path: String,
        new_name: String,
    },
    ConfirmDelete {
        is_remote: bool,
        /// `(full_path, display_name, is_dir)`
        targets: Vec<(String, String, bool)>,
    },
}

impl FileActionDialog {
    pub fn is_remote(&self) -> bool {
        match self {
            Self::CreateDir { is_remote, .. }
            | Self::Rename { is_remote, .. }
            | Self::ConfirmDelete { is_remote, .. } => *is_remote,
        }
    }
}

pub struct FilesWindowState {
    pub handle: ClientSessionHandle,
    pub local_dir: PathBuf,
    pub local_path_input: String,
    pub local_path_input_id: widget::Id,
    pub local_path_dropdown: PathDropdownState,
    pub local_roots: Vec<FileEntry>,
    pub local_entries: Vec<FileEntry>,
    pub local_error: Option<String>,
    pub selected_local: BTreeSet<PathBuf>,
    pub remote_dir: String,
    pub remote_path_input: String,
    pub remote_path_input_id: widget::Id,
    pub remote_path_dropdown: PathDropdownState,
    pub keep_remote_dropdown_on_load: bool,
    pub active_path_bar: Option<PathBarSide>,
    pub remote_roots: Vec<FileEntry>,
    pub remote_entries: Vec<FileEntry>,
    pub remote_error: Option<String>,
    pub selected_remote: BTreeSet<String>,
    pub dialog: Option<FileActionDialog>,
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
    /// `(handle, optional forced display_id for secondary pop-out window)`
    pub pending_sessions: BTreeMap<u64, (ClientSessionHandle, Option<u32>)>,
    pub pending_files: BTreeMap<u64, ClientSessionHandle>,
    pub pending_terminals: BTreeMap<u64, PendingTerminalInit>,
    pub next_session_key: u64,
    pub next_terminal_tab_id: u64,
    pub next_annotation_id: u64,

    // Remote technical support: controller chat states (keyed by session_uid) & host overlay/chat
    pub session_chats: HashMap<u64, SessionChatState>,
    pub host_chat_window: Option<window::Id>,
    pub host_chat_opening: bool,
    pub host_chat_state: SessionChatState,
    pub host_privacy_blanked: bool,
    pub host_annotations: AnnotationStore,
    pub host_annotation_displays: Vec<DisplayInfo>,
    pub host_overlay: HostAnnotationOverlay,
    pub host_controlled_display_ids: Vec<u32>,
    pub host_controlled_displays: Vec<DisplayInfo>,
    pub host_glow_preview_until: Option<Instant>,
    pub host_glow_preview_displays: Vec<DisplayInfo>,
    pub host_glow_overlay: HostGlowOverlay,

    // Home UI state
    pub system_theme_mode: iced::theme::Mode,
    pub home_tab: HomeTab,
    pub host_enabled: bool,
    pub current_pin: String,
    pub show_pin: bool,
    pub active_controller: Option<ActiveControllerInfo>,
    pub pending_approval: Option<PendingApprovalInfo>,
    pub approval_draft_perms: SessionPermissions,
    pub audit_entries: Vec<AuditLogEntry>,
    pub audit_filter: AuditFilter,
    pub permissions: PermissionStatus,
    last_permission_check: Instant,
    pub wan_status: WanSignalingStatus,
    pub device_name_draft: String,
    pub fixed_password_draft: String,
    pub wan_signaling_url_draft: String,
    pub wan_auth_token_draft: String,
    pub wan_stun_input: String,
    pub wan_presence: HashMap<DeviceId, bool>,
    last_presence_poll: Instant,
    last_ip_poll: Instant,
    pub discovered_peers: Vec<DiscoveredPeer>,
    radar_started_at: Instant,
    pub radar_angle: f32,
    pub address_book_editor: Option<AddressBookEditor>,
    pub connect_addr: String,
    pub connect_pin: String,
    pub remember_trust: bool,
    pub connecting: bool,
    pub connect_error: Option<String>,
    pub status_banner: Option<String>,
    pub status_banner_at: Option<Instant>,
    pub copied_feedback: Option<(&'static str, Instant)>,
    pub selected_peer_id: Option<entangle_identity::DeviceId>,
    pub available_update: Option<ReleaseUpdateInfo>,
    pub update_banner_dismissed: bool,
    pub checking_update: bool,

    // System tray / menu bar handle & action channel
    tray: Option<AppTray>,
    tray_init_attempted: bool,
    tray_tx: mpsc::UnboundedSender<TrayAction>,
    tray_rx: mpsc::UnboundedReceiver<TrayAction>,

    // Event receiver from HostService, File Transfers & Remote Terminals
    host_events_rx: tokio::sync::broadcast::Receiver<HostEvent>,
    transfer_progress_tx: mpsc::Sender<(window::Id, TransferProgress)>,
    transfer_progress_rx: mpsc::Receiver<(window::Id, TransferProgress)>,
    terminal_lifecycle_tx: mpsc::UnboundedSender<(u64, TerminalLifecycleEvent)>,
    terminal_lifecycle_rx: mpsc::UnboundedReceiver<(u64, TerminalLifecycleEvent)>,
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
        let device_name_draft = config.device_name.clone();
        let fixed_password_draft = config.fixed_password.clone().unwrap_or_default();
        let wan_signaling_url_draft = config.wan.signaling_url.clone();
        let wan_auth_token_draft = config.wan.auth_token.clone();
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
        let audit_entries = host.audit_log().load_recent(200);
        let (transfer_progress_tx, transfer_progress_rx) = mpsc::channel(128);
        let (terminal_lifecycle_tx, terminal_lifecycle_rx) = mpsc::unbounded_channel();
        let (tray_tx, tray_rx) = mpsc::unbounded_channel();

        // Sync auto_start toggle with actual OS login-item state
        config.auto_start = autostart::is_auto_start_enabled();

        let initial_tab = if !config.address_book.is_empty() {
            HomeTab::AddressBook
        } else {
            HomeTab::LanDiscovery
        };

        let mut boot_tasks = vec![iced::system::theme().map(Message::SystemThemeChanged)];
        if args.minimized {
            boot_tasks.push(Task::done(Message::Tick));
        } else {
            boot_tasks.push(open_main_window());
        }
        let check_updates_now = config.check_updates_on_startup;
        if check_updates_now {
            boot_tasks.push(Task::perform(
                async { check_for_github_update(DEFAULT_GITHUB_REPO).await },
                |result| Message::UpdateCheckFinished {
                    manual: false,
                    result,
                },
            ));
        }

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
            pending_terminals: BTreeMap::new(),
            next_session_key: 1,
            next_terminal_tab_id: 1,
            next_annotation_id: 1,
            session_chats: HashMap::new(),
            host_chat_window: None,
            host_chat_opening: false,
            host_chat_state: SessionChatState::default(),
            host_privacy_blanked: false,
            host_annotations: AnnotationStore::default(),
            host_annotation_displays: Vec::new(),
            host_overlay: HostAnnotationOverlay::new(),
            host_controlled_display_ids: Vec::new(),
            host_controlled_displays: Vec::new(),
            host_glow_preview_until: None,
            host_glow_preview_displays: Vec::new(),
            host_glow_overlay: HostGlowOverlay::new(),
            system_theme_mode: iced::theme::Mode::None,
            home_tab: initial_tab,
            host_enabled,
            current_pin,
            show_pin: true,
            active_controller: None,
            pending_approval: None,
            approval_draft_perms: SessionPermissions::full(),
            audit_entries,
            audit_filter: AuditFilter::All,
            permissions: check_permissions(),
            last_permission_check: Instant::now(),
            wan_status,
            device_name_draft,
            fixed_password_draft,
            wan_signaling_url_draft,
            wan_auth_token_draft,
            wan_stun_input,
            wan_presence: HashMap::new(),
            last_presence_poll: Instant::now() - Duration::from_secs(60),
            last_ip_poll: Instant::now(),
            discovered_peers: Vec::new(),
            radar_started_at: Instant::now(),
            radar_angle: 0.0,
            address_book_editor: None,
            connect_addr: String::new(),
            connect_pin: String::new(),
            remember_trust: true,
            connecting: false,
            connect_error: None,
            status_banner: None,
            status_banner_at: None,
            copied_feedback: None,
            selected_peer_id: None,
            available_update: None,
            update_banner_dismissed: false,
            checking_update: check_updates_now,
            tray: None,
            tray_init_attempted: false,
            tray_tx,
            tray_rx,
            host_events_rx,
            transfer_progress_tx,
            transfer_progress_rx,
            terminal_lifecycle_tx,
            terminal_lifecycle_rx,
        };

        apply_macos_dock_icon();
        (app, Task::batch(boot_tasks))
    }

    pub fn title(&self, window_id: window::Id) -> String {
        match self.windows.get(&window_id) {
            Some(WindowKind::Main) => {
                format!("Computer Entangle — {}", self.config.device_name)
            }
            Some(WindowKind::Session(s)) => {
                let kind = if s.handle.is_system_service_only() {
                    "系统服务"
                } else {
                    "远程控制"
                };
                format!("{kind} · {} ({})", s.handle.host_name, s.handle.host_device_id)
            }
            Some(WindowKind::Files(f)) => {
                if f.handle.is_headless() {
                    format!("文件传输 (免画面) · {}", f.handle.host_name)
                } else {
                    format!("文件传输 · {}", f.handle.host_name)
                }
            }
            Some(WindowKind::Terminal(t)) => {
                if t.handle.is_headless() {
                    format!("远程终端 (免画面) · {}", t.handle.host_name)
                } else {
                    format!("远程终端 · {}", t.handle.host_name)
                }
            }
            Some(WindowKind::HostSupportChat) => {
                if let Some(ctrl) = &self.active_controller {
                    format!("远程协助聊天 · {}", ctrl.device_name)
                } else {
                    "远程协助聊天".into()
                }
            }
            None => "Computer Entangle".into(),
        }
    }

    pub fn resolved_dark(&self) -> bool {
        match self.config.theme_mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => !matches!(self.system_theme_mode, iced::theme::Mode::Light),
        }
    }

    pub fn palette(&self) -> &'static theme::UiPalette {
        theme::palette(self.resolved_dark())
    }

    pub fn theme(&self, _window_id: window::Id) -> Theme {
        theme::entangle_theme(self.resolved_dark())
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
            iced::system::theme_changes().map(Message::SystemThemeChanged),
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
            // Graceful OS signal handler (Ctrl+C / SIGTERM) so mDNS goodbye packets flush cleanly
            Subscription::run(build_exit_signal_stream),
            // Platform-native trackpad smooth inertial scroll, pinch-to-zoom & navigation gestures
            Subscription::run(crate::native_gestures::build_native_gesture_stream),
            // Event-driven HostService wakeup so screen annotations, chat & approvals react in <1ms
            Subscription::run_with(
                HostEventWatchSubscription {
                    host: self.host.clone(),
                },
                build_host_event_watch_stream,
            ),
        ];

        // Smooth vsync radar sweep animation ONLY while the LAN scanning empty state is visible
        if self.main_window.is_some()
            && self.home_tab == HomeTab::LanDiscovery
            && self.discovered_peers.is_empty()
        {
            subs.push(window::frames().map(Message::RadarAnimFrame));
        }

        // Smooth 30fps auto-fade animation tick ONLY when legacy expiring strokes (`hold_ms > 0`) exist.
        // Persistent annotations (`hold_ms == 0`) require zero idle timer ticks.
        let has_expiring_annotations = self.host_annotations.has_expiring_strokes()
            || self.windows.values().any(|kind| {
                matches!(kind, WindowKind::Session(s) if s.annotations.has_expiring_strokes())
            });
        if has_expiring_annotations {
            subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::AnnotationTick));
        }

        // Event-driven video frame, cursor shape, chat & terminal PTY output wakeup:
        // renders immediately on arrival with ~0% idle CPU when static.
        for kind in self.windows.values() {
            match kind {
                WindowKind::Session(s) => {
                    let data = FrameWatchSubscription {
                        session_key: s.session_key,
                        rx: s.handle.frame_subscription(),
                    };
                    subs.push(Subscription::run_with(data, build_frame_watch_stream));

                    let cur_data = CursorWatchSubscription {
                        session_key: s.session_key,
                        rx: s.handle.cursor_subscription(),
                    };
                    subs.push(Subscription::run_with(cur_data, build_cursor_watch_stream));

                    if s.handle.supports_support_tools() {
                        let chat_data = ChatWatchSubscription {
                            session_key: s.session_key,
                            session_uid: s.handle.session_uid(),
                            rx: s.handle.chat_subscription(),
                        };
                        subs.push(Subscription::run_with(chat_data, build_chat_watch_stream));
                    }

                    if let Some(panel) = &s.terminal_drawer {
                        for tab in &panel.tabs {
                            subs.push(Subscription::run_with(
                                TerminalWatchSubscription {
                                    tab_id: tab.tab_id,
                                    rx: tab.version_rx.clone(),
                                },
                                build_terminal_watch_stream,
                            ));
                        }
                    }
                }
                WindowKind::Terminal(t) => {
                    for tab in &t.panel.tabs {
                        subs.push(Subscription::run_with(
                            TerminalWatchSubscription {
                                tab_id: tab.tab_id,
                                rx: tab.version_rx.clone(),
                            },
                            build_terminal_watch_stream,
                        ));
                    }
                }
                WindowKind::Main | WindowKind::Files(_) | WindowKind::HostSupportChat => {}
            }
        }

        Subscription::batch(subs)
    }

    pub fn view(&self, window_id: window::Id) -> Element<'_, Message> {
        let p = self.palette();
        match self.windows.get(&window_id) {
            Some(WindowKind::Main) => home::view_home(self),
            Some(WindowKind::Session(s)) => {
                let chat = self.session_chats.get(&s.handle.session_uid());
                session::view_session(window_id, s, chat, p)
            }
            Some(WindowKind::Files(f)) => files::view_files(window_id, f, p),
            Some(WindowKind::Terminal(t)) => terminal::view_terminal_window(window_id, t, p),
            Some(WindowKind::HostSupportChat) => {
                let ctrl_name = self
                    .active_controller
                    .as_ref()
                    .map(|c| c.device_name.as_str())
                    .unwrap_or("远端协助方");
                support::view_host_support_chat_window(
                    window_id,
                    ctrl_name,
                    &self.host_chat_state,
                    self.host.active_session_supports_chat(),
                    p,
                )
            }
            None => home::view_home(self),
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NoOp => Task::none(),
            Message::SystemThemeChanged(mode) => {
                self.system_theme_mode = mode;
                Task::none()
            }
            Message::SettingSelectTheme(mode) => {
                if self.config.theme_mode != mode {
                    self.config.theme_mode = mode;
                    self.persist_config();
                }
                Task::none()
            }
            Message::CycleThemeMode => {
                let next = self.config.theme_mode.next();
                self.config.theme_mode = next;
                self.persist_config();
                self.set_status_banner(format!("外观主题已切换为「{}」", next.label()));
                Task::none()
            }
            Message::MainWindowOpened(id) => {
                apply_macos_dock_icon();
                self.ensure_tray_initialized();
                self.main_window = Some(id);
                self.windows.insert(id, WindowKind::Main);
                Task::none()
            }
            Message::SessionWindowOpened {
                window_id,
                session_key,
            } => {
                if let Some((handle, forced_display_id)) =
                    self.pending_sessions.remove(&session_key)
                {
                    let displays = handle.displays();
                    let is_secondary = forced_display_id.is_some();
                    let active_display_id = forced_display_id.unwrap_or_else(|| {
                        displays
                            .iter()
                            .find(|d| d.is_primary)
                            .or_else(|| displays.first())
                            .map(|d| d.id)
                            .unwrap_or(1)
                    });
                    let default_sf = if cfg!(target_os = "macos") { 2.0 } else { 1.0 };
                    let granted = handle.granted_permissions();
                    let native_canvas_slot =
                        Arc::new(Mutex::new(NativeCanvasTarget::new(window_id, default_sf)));
                    let state = SessionWindowState {
                        session_key,
                        handle,
                        active_display_id,
                        quality: QualityPreset::Auto,
                        max_fps_cap: self.config.default_max_fps,
                        monitor_refresh_hz: 60,
                        scale_mode: ViewScaleMode::Fit,
                        pan: (0.5, 0.5),
                        adapt_mode: ResolutionAdaptMode::ViewportScale,
                        chroma_mode: ChromaMode::Yuv420,
                        sharpen_enabled: true,
                        logical_size: Size::new(1280.0, 780.0),
                        scale_factor: default_sf,
                        fullscreen: false,
                        audio_muted: !self.config.audio_enabled || !granted.allow_audio,
                        audio_volume: 1.0,
                        clipboard_enabled: self.config.clipboard_sync_enabled
                            && granted.allow_clipboard,
                        keymap_mode: KeyMapMode::SmartCrossOs,
                        ime_passthrough: true,
                        trackpad_gestures: true,
                        side_button_mode: SideButtonMode::NativePassthrough,
                        native_canvas_slot: native_canvas_slot.clone(),
                        ime_preedit: String::new(),
                        suppressed_keys: HashSet::new(),
                        view_only: !granted.allow_input,
                        privacy_mode: false,
                        exclusive_virtual_display: false,
                        auto_virtual_display_sent: false,
                        known_virtual_display_id: None,
                        has_window_geometry: false,
                        is_secondary_display_window: is_secondary,
                        recording_started_at: None,
                        session_notice: None,
                        session_notice_at: None,
                        toolbar_visible: true,
                        open_toolbar_menu: None,
                        terminal_drawer: None,
                        annotation_mode: false,
                        annotation_tool: AnnotationTool::Ellipse,
                        annotation_color: DEFAULT_ANNOTATION_COLOR_RGBA,
                        active_drag_stroke: None,
                        last_eraser_point: None,
                        annotations: AnnotationStore::default(),
                        annotation_overlay_cache: None,
                        annotation_overlay_version: 0,
                        chat_open: false,
                        chat_focused: false,
                        last_frame_id: 0,
                        last_refresh_probe: None,
                        reconnect: None,
                    };
                    state.sync_max_fps_to_host();
                    state.sync_viewport_to_host();
                    self.windows
                        .insert(window_id, WindowKind::Session(Box::new(state)));
                    if let Some(WindowKind::Session(s)) = self.windows.get(&window_id) {
                        self.session_chats.entry(s.handle.session_uid()).or_default();
                    }

                    if is_secondary {
                        self.sync_subscribed_displays_for_host(window_id);
                    }

                    let attach_slot = native_canvas_slot;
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
                        window::run(window_id, move |win| {
                            crate::native_gestures::attach_window(win, attach_slot)
                        })
                        .map(move |ok| Message::SessionNativeHookAttached(window_id, ok)),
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
                        s.has_window_geometry = true;
                    }
                    if let Some(sf) = scale_factor {
                        s.scale_factor = sf.max(0.5);
                    }
                    s.sync_viewport_to_host();
                }
                Task::none()
            }
            Message::SessionWindowRefreshRate {
                window_id,
                session_key,
                max_fps,
            } => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&window_id)
                    && s.session_key == session_key
                    && !s.is_secondary_display_window
                {
                    s.monitor_refresh_hz = max_fps.clamp(60, 120);
                    s.sync_max_fps_to_host();
                }
                Task::none()
            }
            Message::FilesWindowOpened {
                window_id,
                session_key,
            } => {
                if let Some(handle) = self.pending_files.remove(&session_key) {
                    let local_dir = default_home_dir();
                    let local_path_input = local_dir.to_string_lossy().into_owned();
                    let local_entries = list_dir(&local_dir).unwrap_or_default();
                    let local_roots = list_roots();
                    let state = FilesWindowState {
                        handle: handle.clone(),
                        local_dir,
                        local_path_input,
                        local_path_input_id: widget::Id::unique(),
                        local_path_dropdown: PathDropdownState::default(),
                        local_roots,
                        local_entries,
                        local_error: None,
                        selected_local: BTreeSet::new(),
                        remote_dir: String::new(),
                        remote_path_input: String::new(),
                        remote_path_input_id: widget::Id::unique(),
                        remote_path_dropdown: PathDropdownState::default(),
                        keep_remote_dropdown_on_load: false,
                        active_path_bar: None,
                        remote_roots: Vec::new(),
                        remote_entries: Vec::new(),
                        remote_error: None,
                        selected_remote: BTreeSet::new(),
                        dialog: None,
                        transfers: Vec::new(),
                        cancel_flags: BTreeMap::new(),
                    };
                    self.windows
                        .insert(window_id, WindowKind::Files(Box::new(state)));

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
            Message::TerminalWindowOpened {
                window_id,
                session_key,
            } => {
                if let Some(init) = self.pending_terminals.remove(&session_key) {
                    match init {
                        PendingTerminalInit::New { handle, cwd } => {
                            let (cols, rows) = default_terminal_dims();
                            let tab_id = self.next_terminal_tab_id;
                            self.next_terminal_tab_id += 1;
                            let tab = TerminalTabState::new(tab_id, cols, rows, cwd.clone());
                            let state = TerminalWindowState {
                                handle: handle.clone(),
                                panel: TerminalPanelState::new(tab),
                                disconnect_notice: None,
                            };
                            self.windows
                                .insert(window_id, WindowKind::Terminal(Box::new(state)));
                            return spawn_open_terminal_task(
                                TerminalTarget::Window(window_id),
                                handle,
                                tab_id,
                                cols,
                                rows,
                                cwd,
                            );
                        }
                        PendingTerminalInit::Migrated { handle, mut panel } => {
                            panel.focused = true;
                            let state = TerminalWindowState {
                                handle,
                                panel,
                                disconnect_notice: None,
                            };
                            self.windows
                                .insert(window_id, WindowKind::Terminal(Box::new(state)));
                        }
                    }
                }
                Task::none()
            }
            Message::HostChatWindowOpened(window_id) => {
                self.host_chat_opening = false;
                self.host_chat_window = Some(window_id);
                self.host_chat_state.mark_read();
                self.windows.insert(window_id, WindowKind::HostSupportChat);
                Task::none()
            }
            Message::WindowClosed(id) => {
                if let Some(kind) = self.windows.remove(&id) {
                    match kind {
                        WindowKind::Main => {
                            self.main_window = None;
                            // Keep running quietly in the menu bar / system tray when enabled
                            if self.config.minimize_to_tray && self.tray.is_some() {
                                return Task::none();
                            }
                            return self.shutdown_and_exit();
                        }
                        WindowKind::Session(mut s) => {
                            crate::native_gestures::detach_window(id);
                            if let Some(panel) = &mut s.terminal_drawer {
                                panel.close_all();
                            }
                            let host_id = s.handle.host_device_id.clone();
                            let was_secondary = s.is_secondary_display_window;
                            let session_uid = s.handle.session_uid();
                            if was_secondary {
                                // Only unsubscribe the secondary display; keep primary session alive!
                                self.sync_subscribed_displays_by_host_id(&host_id, &s.handle);
                            } else {
                                if s.privacy_mode {
                                    s.handle.set_privacy_mode(false, false);
                                }
                                s.handle
                                    .send_annotation(AnnotationCommand::Clear { display_id: None });
                                s.handle.send_input(InputEvent::ReleaseAll);
                                s.handle.disconnect();
                                self.session_chats.remove(&session_uid);
                            }
                        }
                        WindowKind::HostSupportChat => {
                            if self.host_chat_window == Some(id) {
                                self.host_chat_window = None;
                            }
                            self.host_chat_opening = false;
                        }
                        WindowKind::Files(f) => {
                            for flag in f.cancel_flags.values() {
                                flag.store(true, Ordering::Relaxed);
                            }
                            if f.handle.is_headless()
                                && !self.has_window_using_session(f.handle.session_uid())
                            {
                                f.handle.disconnect();
                            }
                        }
                        WindowKind::Terminal(mut t) => {
                            t.panel.close_all();
                            if t.handle.is_headless()
                                && !self.has_window_using_session(t.handle.session_uid())
                            {
                                t.handle.disconnect();
                            }
                        }
                    }
                }
                if self.windows.is_empty() && !(self.config.minimize_to_tray && self.tray.is_some())
                {
                    self.shutdown_and_exit()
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

                // Main window shortcuts: ensure Cmd+Q on macOS runs graceful shutdown (mDNS goodbye)
                #[cfg(target_os = "macos")]
                if matches!(self.windows.get(&window_id), Some(WindowKind::Main))
                    && let Event::Keyboard(keyboard::Event::KeyPressed {
                        physical_key,
                        modifiers,
                        ..
                    }) = &event
                    && modifiers.logo()
                    && physical_to_canonical(*physical_key) == Some(CanonicalKey::KeyQ)
                {
                    return self.shutdown_and_exit();
                }

                // Files window events: drag-and-drop uploads, path-bar Tab/Arrow/Esc completion,
                // & Cmd+W / Ctrl+W close shortcuts
                if matches!(self.windows.get(&window_id), Some(WindowKind::Files(_))) {
                    match event {
                        Event::Window(window::Event::FileDropped(local_path)) => {
                            return self.enqueue_local_upload_path(window_id, local_path);
                        }
                        Event::Keyboard(keyboard::Event::KeyPressed {
                            physical_key,
                            modifiers,
                            ..
                        }) => {
                            if let Some(key) = physical_to_canonical(physical_key) {
                                if key == CanonicalKey::KeyW
                                    && (modifiers.logo() || modifiers.control())
                                {
                                    return window::close(window_id);
                                }
                                if key == CanonicalKey::Tab
                                    && !modifiers.control()
                                    && !modifiers.logo()
                                    && !modifiers.alt()
                                {
                                    let (active_bar, dialog_open, local_id, remote_id) =
                                        match self.windows.get(&window_id) {
                                            Some(WindowKind::Files(f)) => (
                                                f.active_path_bar,
                                                f.dialog.is_some(),
                                                f.local_path_input_id.clone(),
                                                f.remote_path_input_id.clone(),
                                            ),
                                            _ => return Task::none(),
                                        };
                                    if dialog_open {
                                        return Task::none();
                                    }
                                    if let Some(side) = active_bar {
                                        return self.handle_files_path_tab(window_id, side);
                                    }
                                    return Task::batch([
                                        widget::operation::is_focused(local_id).map(move |focused| {
                                            Message::FilesPathFocusProbed {
                                                window_id,
                                                is_remote: false,
                                                focused,
                                            }
                                        }),
                                        widget::operation::is_focused(remote_id).map(
                                            move |focused| Message::FilesPathFocusProbed {
                                                window_id,
                                                is_remote: true,
                                                focused,
                                            },
                                        ),
                                    ]);
                                }
                                if key == CanonicalKey::ArrowDown || key == CanonicalKey::ArrowUp {
                                    let delta = if key == CanonicalKey::ArrowDown { 1 } else { -1 };
                                    if let Some(WindowKind::Files(f)) =
                                        self.windows.get_mut(&window_id)
                                        && f.dialog.is_none()
                                    {
                                        if f.local_path_dropdown.open {
                                            f.local_path_dropdown.move_highlight(delta);
                                            return Task::none();
                                        }
                                        if f.remote_path_dropdown.open {
                                            f.remote_path_dropdown.move_highlight(delta);
                                            return Task::none();
                                        }
                                    }
                                }
                                if key == CanonicalKey::Escape {
                                    if let Some(WindowKind::Files(f)) =
                                        self.windows.get_mut(&window_id)
                                    {
                                        if f.local_path_dropdown.open || f.remote_path_dropdown.open
                                        {
                                            f.local_path_dropdown.close();
                                            f.remote_path_dropdown.close();
                                            return Task::none();
                                        }
                                        if f.dialog.is_some() {
                                            f.dialog = None;
                                            return Task::none();
                                        }
                                    }
                                    return window::close(window_id);
                                }
                            }
                        }
                        _ => {}
                    }
                    return Task::none();
                }

                // Terminal window events: direct keyboard input, copy/paste, tab & window shortcuts
                if matches!(self.windows.get(&window_id), Some(WindowKind::Terminal(_))) {
                    return self.handle_terminal_window_event(window_id, event);
                }

                let Some(WindowKind::Session(sess)) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                if sess.handle.is_system_service_only() && !sess.handle.is_system_service_streaming()
                {
                    match event {
                        Event::Window(window::Event::Resized(new_size)) => {
                            sess.logical_size = new_size;
                        }
                        Event::Window(window::Event::Rescaled(new_sf)) => {
                            sess.scale_factor = new_sf.max(0.5);
                        }
                        _ => {}
                    }
                    return Task::none();
                }
                // Route keyboard events away from remote desktop when chat panel has focus
                if sess.chat_open && sess.chat_focused {
                    match &event {
                        Event::Keyboard(keyboard::Event::KeyPressed { physical_key, .. }) => {
                            if physical_to_canonical(*physical_key) == Some(CanonicalKey::Escape) {
                                sess.chat_focused = false;
                                sess.chat_open = false;
                            }
                            return Task::none();
                        }
                        Event::Keyboard(keyboard::Event::KeyReleased { .. }) => {
                            return Task::none();
                        }
                        _ => {}
                    }
                }
                // Route keyboard events to the in-session terminal drawer while it has focus
                if sess.terminal_drawer.as_ref().is_some_and(|p| p.focused) {
                    match &event {
                        Event::Keyboard(keyboard::Event::KeyPressed { .. }) => {
                            let target = TerminalTarget::SessionDrawer(window_id);
                            return self.handle_terminal_key_event(target, event);
                        }
                        Event::Keyboard(keyboard::Event::KeyReleased { .. }) => {
                            return Task::none();
                        }
                        _ => {}
                    }
                }
                match event {
                    Event::Window(window::Event::Resized(new_size)) => {
                        sess.logical_size = new_size;
                        sess.sync_viewport_to_host();
                    }
                    Event::Window(window::Event::Rescaled(new_sf)) => {
                        sess.scale_factor = new_sf.max(0.5);
                        sess.sync_viewport_to_host();
                    }
                    Event::Keyboard(keyboard::Event::KeyPressed {
                        physical_key,
                        modifiers,
                        text,
                        ..
                    }) => {
                        if let Some(nav_dir) = physical_to_navigation(physical_key) {
                            if !sess.view_only
                                && sess.handle.granted_permissions().allow_input
                                && sess.open_toolbar_menu.is_none()
                                && !sess.annotation_mode
                                && sess.trackpad_gestures
                            {
                                sess.handle.send_input(InputEvent::NavigateGesture {
                                    display_id: sess.active_display_id,
                                    nx: 0.5,
                                    ny: 0.5,
                                    direction: nav_dir,
                                });
                            }
                            return Task::none();
                        }
                        if let Some(key) = physical_to_canonical(physical_key) {
                            // Local hotkey: Ctrl/Cmd + Alt + 1..9 switches remote display rapidly
                            if modifiers.alt() && (modifiers.control() || modifiers.logo())
                                && let Some(slot_idx) = digit_key_index(key)
                            {
                                let displays = sess.handle.displays();
                                if let Some(target_disp) = displays.get(slot_idx) {
                                    let disp_id = target_disp.id;
                                    return Task::done(Message::SessionSelectDisplay(
                                        window_id, disp_id,
                                    ));
                                }
                            }
                            if sess.open_toolbar_menu.is_some() {
                                if key == CanonicalKey::Escape {
                                    sess.open_toolbar_menu = None;
                                }
                                sess.suppressed_keys.insert(key);
                                return Task::none();
                            }
                            if sess.annotation_mode {
                                if key == CanonicalKey::Escape {
                                    sess.annotation_mode = false;
                                    sess.active_drag_stroke = None;
                                    sess.last_eraser_point = None;
                                }
                                sess.suppressed_keys.insert(key);
                                return Task::none();
                            }
                            if sess.view_only || !sess.handle.granted_permissions().allow_input {
                                return Task::none();
                            }
                            let has_shortcut_mod =
                                modifiers.control() || modifiers.logo() || modifiers.alt();
                            if sess.ime_passthrough && !has_shortcut_mod {
                                // While IME is actively composing preedit text, suppress non-modifier
                                // keystrokes so pinyin/kana keys do not leak to the remote desktop.
                                if !sess.ime_preedit.is_empty() && !is_modifier_key(key) {
                                    sess.suppressed_keys.insert(key);
                                    return Task::none();
                                }
                                // Direct non-ASCII Unicode punctuation/characters (e.g. "，。！？")
                                // emitted without a preedit step are forwarded via TextInput.
                                if let Some(txt) = text.as_deref()
                                    && !txt.is_empty()
                                    && txt.chars().any(|c| !c.is_ascii() && !c.is_control())
                                {
                                    sess.suppressed_keys.insert(key);
                                    sess.handle.send_input(InputEvent::TextInput {
                                        text: txt.to_string(),
                                    });
                                    return Task::none();
                                }
                            }
                            sess.handle.send_input(InputEvent::Key {
                                key,
                                pressed: true,
                                mode: sess.keymap_mode,
                            });
                        }
                    }
                    Event::Keyboard(keyboard::Event::KeyReleased { physical_key, .. }) => {
                        if sess.view_only || !sess.handle.granted_permissions().allow_input {
                            return Task::none();
                        }
                        if let Some(key) = physical_to_canonical(physical_key) {
                            if sess.suppressed_keys.remove(&key) {
                                return Task::none();
                            }
                            sess.handle.send_input(InputEvent::Key {
                                key,
                                pressed: false,
                                mode: sess.keymap_mode,
                            });
                        }
                    }
                    Event::Window(window::Event::Unfocused) => {
                        sess.open_toolbar_menu = None;
                        sess.ime_preedit.clear();
                        sess.suppressed_keys.clear();
                        sess.handle.send_input(InputEvent::ReleaseAll);
                    }
                    Event::Window(window::Event::FileDropped(local_path))
                        if local_path.exists() =>
                    {
                        if !sess.handle.granted_permissions().allow_file_transfer {
                            sess.set_notice("被控端未授予文件传输权限，无法拖放上传");
                            return Task::none();
                        }
                        let handle = sess.handle.clone();
                        return Task::perform(
                            async move {
                                // Upload dropped file or folder recursively into remote Downloads / Home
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
                                upload_local_path_to_remote_dir(
                                    handle,
                                    local_path,
                                    target_dir,
                                    None,
                                )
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
            Message::TerminalOutputReady(_tab_id) => {
                self.drain_terminal_lifecycle_events();
                Task::none()
            }
            Message::CursorShapeChanged => {
                // Redraw session view so Iced immediately applies updated mouse::Interaction
                Task::none()
            }
            Message::TrayActionReceived(action) => self.handle_tray_action(action),
            Message::Tick => {
                // Lazily initialize tray on main UI thread once Iced event loop is active
                self.ensure_tray_initialized();

                // Drain any pending tray menu / icon interactions
                let mut tray_actions = Vec::new();
                while let Ok(act) = self.tray_rx.try_recv() {
                    tray_actions.push(act);
                }
                if !tray_actions.is_empty() {
                    let tasks: Vec<Task<Message>> = tray_actions
                        .into_iter()
                        .map(|a| self.handle_tray_action(a))
                        .collect();
                    return Task::batch(tasks);
                }

                if !self.permissions.all_granted()
                    && self.last_permission_check.elapsed() >= Duration::from_secs(1)
                {
                    self.permissions = check_permissions();
                    self.last_permission_check = Instant::now();
                }

                // Refresh local LAN IPv4 addresses every 3s so Wi-Fi/hotspot switches reflect immediately
                if self.last_ip_poll.elapsed() >= Duration::from_secs(3) {
                    self.last_ip_poll = Instant::now();
                    self.local_ips = local_lan_ipv4_addrs();
                }

                // Poll mDNS discovered peers & WAN signaling status
                if let Some(disc) = &self.discovery {
                    self.discovered_peers = disc.snapshot();
                }
                let prev_wan = self.wan_status.clone();
                self.wan_status = self.transport.wan_status();
                self.wan_presence = self.transport.wan_presence_snapshot();

                if self.wan_status == WanSignalingStatus::Connected
                    && (prev_wan != WanSignalingStatus::Connected
                        || self.last_presence_poll.elapsed() >= Duration::from_secs(15))
                {
                    self.query_all_saved_presence();
                }

                // Drain HostService events
                let mut tasks: Vec<Task<Message>> = Vec::new();
                while let Ok(ev) = self.host_events_rx.try_recv() {
                    tasks.push(self.handle_host_event(ev));
                }
                // Drain file transfer progress updates, chat messages & remote terminal lifecycle events
                while let Ok((win_id, prog)) = self.transfer_progress_rx.try_recv() {
                    self.apply_transfer_progress(win_id, prog);
                }
                self.drain_terminal_lifecycle_events();
                self.drain_all_session_chats();
                for chat in self.session_chats.values_mut() {
                    chat.prune_expired_toast();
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
                if let Some(until) = self.host_glow_preview_until
                    && Instant::now() >= until
                {
                    self.host_glow_preview_until = None;
                    self.host_glow_preview_displays.clear();
                    self.sync_host_glow();
                }

                // Inspect active session windows: handle graceful closes vs network-loss auto-reconnect
                let mut close_windows = Vec::new();
                let mut reconnect_launches: Vec<(window::Id, ConnectRequest)> = Vec::new();
                let mut remote_close_notice: Option<String> = None;
                let now = Instant::now();

                for (wid, kind) in &mut self.windows {
                    match kind {
                        WindowKind::Files(f) if f.handle.is_headless() && !f.handle.is_connected() => {
                            if f.remote_error.is_none() {
                                let msg = match f.handle.disconnect_kind() {
                                    DisconnectKind::RemoteClosed(r) => {
                                        format!("{} 已断开免画面直连: {r}", f.handle.host_name)
                                    }
                                    _ => format!("与 {} 的免画面直连已断开", f.handle.host_name),
                                };
                                f.remote_error = Some(msg);
                            }
                            continue;
                        }
                        WindowKind::Terminal(t) if !t.handle.is_connected() => {
                            if t.disconnect_notice.is_none() {
                                let msg = match t.handle.disconnect_kind() {
                                    DisconnectKind::RemoteClosed(r) => {
                                        format!("{} 已结束连接: {r}", t.handle.host_name)
                                    }
                                    _ => format!("与 {} 的连接已断开", t.handle.host_name),
                                };
                                t.disconnect_notice = Some(msg);
                            }
                            continue;
                        }
                        _ => {}
                    }
                    let WindowKind::Session(s) = kind else {
                        continue;
                    };
                    if let Some(at) = s.session_notice_at
                        && at.elapsed() >= Duration::from_secs(4)
                    {
                        s.session_notice = None;
                        s.session_notice_at = None;
                    }
                    if s.handle.is_connected() {
                        if s.handle.is_system_service_only() {
                            let displays = s.handle.displays();
                            if !displays.is_empty()
                                && !displays.iter().any(|d| d.id == s.active_display_id)
                                && let Some(primary) = displays
                                    .iter()
                                    .find(|d| d.is_primary)
                                    .or_else(|| displays.first())
                            {
                                s.active_display_id = primary.id;
                                s.sync_viewport_to_host();
                            }
                        }
                        if !s.is_secondary_display_window
                            && s.handle.supports_high_refresh()
                            && s.last_refresh_probe
                                .is_none_or(|last| now - last >= Duration::from_secs(1))
                        {
                            s.last_refresh_probe = Some(now);
                            let window_id = *wid;
                            let session_key = s.session_key;
                            tasks.push(
                                window::run(window_id, crate::window_refresh::refresh_rate).map(
                                    move |max_fps| Message::SessionWindowRefreshRate {
                                        window_id,
                                        session_key,
                                        max_fps,
                                    },
                                ),
                            );
                        }
                        if let Some(cb_msg) = s.handle.take_clipboard_notice() {
                            s.set_notice(cb_msg);
                        }
                        if let Some(vdisp_msg) = s.handle.take_virtual_display_notice() {
                            s.set_notice(vdisp_msg);
                        }
                        if !s.is_secondary_display_window {
                            let vdisp = s.handle.virtual_display_status();
                            if vdisp.active {
                                s.exclusive_virtual_display = true;
                                if let Some(v_id) = vdisp.display_id
                                    && s.known_virtual_display_id != Some(v_id)
                                {
                                    s.known_virtual_display_id = Some(v_id);
                                    s.active_display_id = v_id;
                                }
                            } else {
                                if let Some(old_v_id) = s.known_virtual_display_id.take() {
                                    s.exclusive_virtual_display = false;
                                    if s.active_display_id == old_v_id {
                                        let displays = s.handle.displays();
                                        if let Some(fallback) = displays
                                            .iter()
                                            .find(|d| d.is_primary)
                                            .or_else(|| displays.first())
                                        {
                                            s.active_display_id = fallback.id;
                                        }
                                    }
                                }
                                // Auto-enable exclusive virtual display if user opted in via settings
                                if self.config.prefer_exclusive_virtual_display
                                    && vdisp.supported
                                    && s.has_window_geometry
                                    && !s.auto_virtual_display_sent
                                {
                                    s.auto_virtual_display_sent = true;
                                    let (phys_w, phys_h, sf) = s.canvas_physical_viewport();
                                    s.handle
                                        .set_exclusive_virtual_display(true, phys_w, phys_h, sf);
                                }
                            }
                        }
                        if let Some(frame) = s.handle.latest_frame_for_display(s.active_display_id)
                        {
                            s.last_frame_id = frame.frame_id;
                        }
                        continue;
                    }

                    // Secondary popped-out monitor windows simply close when primary session drops
                    if s.is_secondary_display_window {
                        close_windows.push(*wid);
                        continue;
                    }

                    // Already in auto-reconnect cycle?
                    if let Some(rc) = &mut s.reconnect {
                        if !rc.in_flight && now >= rc.next_retry_at {
                            rc.in_flight = true;
                            rc.attempt += 1;
                            reconnect_launches.push((*wid, s.handle.connect_request.clone()));
                        }
                        continue;
                    }

                    match s.handle.disconnect_kind() {
                        DisconnectKind::UserClosed => {
                            close_windows.push(*wid);
                        }
                        DisconnectKind::RemoteClosed(reason) => {
                            remote_close_notice = Some(format!(
                                "{} 已结束会话: {reason}",
                                s.handle.host_name
                            ));
                            close_windows.push(*wid);
                        }
                        DisconnectKind::NetworkLost | DisconnectKind::StillConnected => {
                            // Unexpected network drop -> enter exponential-backoff auto-reconnect!
                            s.reconnect = Some(ReconnectState {
                                attempt: 0,
                                next_retry_at: now + Duration::from_secs(reconnect_backoff_secs(0)),
                                in_flight: false,
                                last_error: None,
                            });
                        }
                    }
                }

                if let Some(msg) = remote_close_notice {
                    self.set_status_banner(msg);
                }
                for wid in close_windows {
                    tasks.push(window::close(wid));
                }
                for (wid, req) in reconnect_launches {
                    tasks.push(self.spawn_reconnect_task(wid, req));
                }
                Task::batch(tasks)
            }
            Message::HostEventsReady => {
                let mut tasks: Vec<Task<Message>> = Vec::new();
                while let Ok(ev) = self.host_events_rx.try_recv() {
                    tasks.push(self.handle_host_event(ev));
                }
                Task::batch(tasks)
            }
            Message::AnnotationTick => {
                let now = Instant::now();
                for kind in self.windows.values_mut() {
                    if let WindowKind::Session(s) = kind
                        && !s.annotations.is_empty()
                    {
                        s.refresh_annotation_overlay(now);
                    }
                }
                if !self.host_annotations.is_empty() {
                    self.host_annotations.prune_expired(now);
                    self.host_overlay.sync(
                        &self.host_annotations,
                        &self.host_annotation_displays,
                        now,
                    );
                }
                Task::none()
            }
            Message::SessionChatReady(session_uid) => {
                self.drain_session_chat_by_uid(session_uid);
                Task::none()
            }
            Message::RadarAnimFrame(now) => {
                // One full 360-degree clockwise sweep every 2.6 seconds.
                const SWEEP_PERIOD_SECS: f32 = 2.6;
                let elapsed = now
                    .saturating_duration_since(self.radar_started_at)
                    .as_secs_f32();
                self.radar_angle =
                    (elapsed * std::f32::consts::TAU / SWEEP_PERIOD_SECS) % std::f32::consts::TAU;
                Task::none()
            }
            Message::AppQuitRequested => self.shutdown_and_exit(),
            Message::SelectHomeTab(tab) => {
                if tab == HomeTab::LanDiscovery && self.home_tab != HomeTab::LanDiscovery {
                    self.radar_started_at = Instant::now();
                }
                self.home_tab = tab;
                Task::none()
            }
            Message::LanRefreshDiscovery => {
                self.local_ips = local_lan_ipv4_addrs();
                self.last_ip_poll = Instant::now();
                if let Some(disc) = &self.discovery {
                    match disc.refresh() {
                        Ok(()) => {
                            self.discovered_peers = disc.snapshot();
                            self.set_status_banner("正在重新扫描局域网设备...");
                        }
                        Err(e) => {
                            self.set_status_banner(format!("局域网刷新失败: {e}"));
                        }
                    }
                } else {
                    // Retry starting LAN discovery if it failed on boot
                    self.discovery = LanDiscovery::start(
                        self.identity.device_id().clone(),
                        self.config.device_name.clone(),
                        self.listen_port,
                        self.host_enabled,
                    )
                    .ok();
                    if let Some(disc) = &self.discovery {
                        self.discovered_peers = disc.snapshot();
                        self.set_status_banner("已重新启动局域网扫描");
                    } else {
                        self.set_status_banner("无法启动局域网 mDNS 扫描");
                    }
                }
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
                self.sync_tray_state();
                Task::none()
            }
            Message::ToggleShowPin => {
                self.show_pin = !self.show_pin;
                Task::none()
            }
            Message::RotatePin => {
                self.current_pin = self.host.rotate_pin();
                self.sync_tray_state();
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
                self.sync_tray_state();
                Task::none()
            }
            Message::RespondApproval { request_id, allow } => {
                let perms = self.approval_draft_perms;
                self.host
                    .respond_approval_with_permissions(request_id, allow, perms);
                self.pending_approval = None;
                self.approval_draft_perms = SessionPermissions::full();
                Task::none()
            }
            Message::RespondApprovalViewOnly(request_id) => {
                self.host.respond_approval_with_permissions(
                    request_id,
                    true,
                    SessionPermissions::view_only(),
                );
                self.pending_approval = None;
                self.approval_draft_perms = SessionPermissions::full();
                Task::none()
            }
            Message::ToggleApprovalPermission(kind) => {
                toggle_permission_kind(&mut self.approval_draft_perms, kind);
                Task::none()
            }
            Message::ToggleTrustedDevicePermission { device_id, kind } => {
                if let Some(dev) = self
                    .config
                    .trusted_devices
                    .iter_mut()
                    .find(|d| d.device_id == device_id)
                {
                    toggle_permission_kind(&mut dev.permissions, kind);
                    let dev_name = dev.name.clone();
                    let summary = dev.permissions.summary_label();
                    self.persist_config();
                    self.host.record_policy_audit(format!(
                        "调整可信设备 {dev_name} ({device_id}) 权限为: {summary}"
                    ));
                    self.set_status_banner(format!("已更新 {dev_name} 权限: {summary}"));
                }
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
            Message::LanQuickConnect { peer, intent } => {
                self.connect_addr = peer.addr.to_string();
                self.selected_peer_id = Some(peer.device_id);
                self.connect_error = None;
                self.start_connect(intent)
            }
            Message::SelectRecentAddr(addr) => {
                self.connect_addr = addr;
                self.selected_peer_id = None;
                self.connect_error = None;
                Task::none()
            }
            Message::ConnectSubmitted => self.start_connect(ConnectIntent::Desktop),
            Message::ConnectWithIntent(intent) => self.start_connect(intent),
            Message::ConnectFinished {
                target_addr,
                intent,
                result,
            } => {
                self.connecting = false;
                match result {
                    Ok(payload) => {
                        let handle = payload.handle;
                        let discovered_mac = self
                            .discovered_peers
                            .iter()
                            .find(|p| p.device_id == handle.host_device_id)
                            .and_then(|p| p.mac_address.clone());
                        self.config.record_recent_peer(
                            Some(handle.host_device_id.clone()),
                            handle.host_name.clone(),
                            target_addr,
                            handle.host_os,
                            discovered_mac,
                        );
                        let _ = self.store.save(&self.config);
                        self.host.update_config(|c| *c = self.config.clone());

                        match intent {
                            ConnectIntent::Desktop => {
                                let session_key = self.next_session_key;
                                self.next_session_key += 1;
                                let size = if handle.is_system_service_only()
                                    && handle.capabilities.supported_video_codecs.is_empty()
                                {
                                    Size::new(640.0, 420.0)
                                } else {
                                    Size::new(1280.0, 780.0)
                                };
                                self.pending_sessions.insert(session_key, (handle, None));

                                let (_id, open_task) = window::open(window::Settings {
                                    size,
                                    min_size: Some(Size::new(640.0, 420.0)),
                                    icon: app_window_icon(),
                                    ..window::Settings::default()
                                });
                                open_task.map(move |window_id| Message::SessionWindowOpened {
                                    window_id,
                                    session_key,
                                })
                            }
                            ConnectIntent::FilesOnly => self.open_files_window_for_handle(handle),
                            ConnectIntent::TerminalOnly => {
                                if !handle.supports_terminal() {
                                    handle.disconnect();
                                    self.connect_error = Some(
                                        "被控端未开启轻量远程终端（请在对方「设置」中启用）".into(),
                                    );
                                    return Task::none();
                                }
                                self.open_terminal_window_for_handle(handle, None)
                            }
                        }
                    }
                    Err(err) => {
                        self.connect_error = Some(format!("连接失败: {err}"));
                        Task::none()
                    }
                }
            }

            // --- Remote Session Controls ---
            Message::SessionInput(win_id, event) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id)
                    && !s.view_only
                    && s.handle.granted_permissions().allow_input
                    && s.open_toolbar_menu.is_none()
                {
                    s.handle.send_input(event);
                }
                Task::none()
            }
            Message::SessionNativeHookAttached(win_id, attached) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id) {
                    s.native_canvas_slot.lock().native_hook_attached = attached;
                }
                Task::none()
            }
            Message::SessionNativeGesture(ev) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&ev.window_id)
                    && !s.view_only
                    && s.handle.granted_permissions().allow_input
                    && s.open_toolbar_menu.is_none()
                    && !s.annotation_mode
                {
                    let bounds = s.native_canvas_slot.lock().bounds;
                    let frame_dims = s
                        .handle
                        .latest_frame_for_display(s.active_display_id)
                        .map(|f| (f.width as f32, f.height as f32));
                    let (nx, ny) = map_logical_point_to_normalized(
                        ev.logical_pos,
                        bounds,
                        frame_dims,
                        s.scale_mode,
                        s.pan,
                        s.scale_factor,
                    )
                    .unwrap_or((0.5, 0.5));
                    let display_id = s.active_display_id;
                    let input_ev = match ev.kind {
                        NativeGestureKind::SmoothScroll {
                            dx,
                            dy,
                            unit,
                            phase,
                            momentum_phase,
                        } => Some(InputEvent::SmoothScroll {
                            display_id,
                            nx,
                            ny,
                            dx,
                            dy,
                            unit,
                            phase,
                            momentum_phase,
                        }),
                        NativeGestureKind::Pinch { delta, phase } if s.trackpad_gestures => {
                            Some(InputEvent::PinchGesture {
                                display_id,
                                nx,
                                ny,
                                delta,
                                phase,
                            })
                        }
                        NativeGestureKind::SmartMagnify if s.trackpad_gestures => {
                            Some(InputEvent::SmartMagnify { display_id, nx, ny })
                        }
                        NativeGestureKind::Navigate(direction) if s.trackpad_gestures => {
                            Some(InputEvent::NavigateGesture {
                                display_id,
                                nx,
                                ny,
                                direction,
                            })
                        }
                        _ => None,
                    };
                    if let Some(input_ev) = input_ev {
                        s.handle.send_input(input_ev);
                    }
                }
                Task::none()
            }
            Message::SessionToggleToolbarMenu(win_id, menu) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    if s.open_toolbar_menu == Some(menu) {
                        s.open_toolbar_menu = None;
                    } else {
                        s.open_toolbar_menu = Some(menu);
                        s.ime_preedit.clear();
                        s.handle.send_input(InputEvent::ReleaseAll);
                    }
                }
                Task::none()
            }
            Message::SessionCloseToolbarMenu(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                }
                Task::none()
            }
            Message::SessionSelectDisplay(win_id, display_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.active_display_id = display_id;
                    s.active_drag_stroke = None;
                    s.last_eraser_point = None;
                    s.refresh_annotation_overlay(Instant::now());
                    if !s.is_secondary_display_window {
                        s.handle.select_display(
                            display_id,
                            Some(self.config.preferred_codec),
                            s.quality,
                        );
                    }
                }
                self.sync_subscribed_displays_for_host(win_id);
                Task::none()
            }
            Message::SessionPopOutDisplay(win_id, display_id) => {
                let handle = if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    s.handle.clone()
                } else {
                    return Task::none();
                };
                let session_key = self.next_session_key;
                self.next_session_key += 1;
                self.pending_sessions
                    .insert(session_key, (handle, Some(display_id)));

                let (_id, open_task) = window::open(window::Settings {
                    size: Size::new(1180.0, 720.0),
                    min_size: Some(Size::new(640.0, 420.0)),
                    icon: app_window_icon(),
                    ..window::Settings::default()
                });
                open_task.map(move |window_id| Message::SessionWindowOpened {
                    window_id,
                    session_key,
                })
            }
            Message::SessionToggleExclusiveVirtualDisplay(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    let vdisp = s.handle.virtual_display_status();
                    if !vdisp.supported {
                        s.set_notice("当前被控端未开启或不支持主动独享虚拟屏");
                        return Task::none();
                    }
                    let want_enable = !vdisp.active;
                    let (phys_w, phys_h, sf) = s.canvas_physical_viewport();
                    s.exclusive_virtual_display = want_enable;
                    s.handle
                        .set_exclusive_virtual_display(want_enable, phys_w, phys_h, sf);
                    if want_enable {
                        s.set_notice(format!(
                            "正在创建 macOS 独享虚拟屏 ({phys_w}×{phys_h} @ {:.0}x)...",
                            if sf >= 1.5 { 2.0 } else { 1.0 }
                        ));
                    } else {
                        s.set_notice("正在关闭独享虚拟屏并切回物理显示器...");
                    }
                }
                Task::none()
            }
            Message::SessionSetQuality(win_id, quality) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                    && s.quality != quality
                {
                    s.quality = quality;
                    s.handle.select_display(
                        s.active_display_id,
                        Some(self.config.preferred_codec),
                        s.quality,
                    );
                }
                Task::none()
            }
            Message::SessionSetMaxFpsCap(win_id, cap) => {
                let normalized = cap.map(|v| v.clamp(5, 120));
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                    && s.max_fps_cap != normalized
                {
                    s.max_fps_cap = normalized;
                    s.sync_max_fps_to_host();
                    if let Some(fps) = normalized {
                        s.set_notice(format!("最高帧率已设为 {fps} fps（已同步降低码率节省带宽）"));
                    } else {
                        s.set_notice("最高帧率已恢复为自动（跟随屏幕与画质档位）");
                    }
                }
                Task::none()
            }
            Message::SessionSetScaleMode(win_id, mode) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                    && s.scale_mode != mode
                {
                    s.scale_mode = mode;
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
            Message::SessionSetAdaptMode(win_id, mode) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                    && s.adapt_mode != mode
                {
                    s.adapt_mode = mode;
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
            Message::SessionSetChromaMode(win_id, mode) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                    && s.chroma_mode != mode
                {
                    s.chroma_mode = mode;
                    s.handle.set_chroma_mode(s.chroma_mode);
                }
                Task::none()
            }
            Message::SessionToggleFullscreen(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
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
                    if !s.handle.granted_permissions().allow_audio {
                        s.audio_muted = true;
                        s.set_notice("被控端未授予远程音频权限");
                        return Task::none();
                    }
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
                    if !s.handle.granted_permissions().allow_clipboard {
                        s.clipboard_enabled = false;
                        s.set_notice("被控端未授予剪贴板同步权限");
                        return Task::none();
                    }
                    s.clipboard_enabled = !s.clipboard_enabled;
                    s.handle.set_clipboard_enabled(s.clipboard_enabled);
                }
                Task::none()
            }
            Message::SessionSetKeyMapMode(win_id, mode) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.keymap_mode = mode;
                }
                Task::none()
            }
            Message::SessionSetImePassthrough(win_id, enabled) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                    && s.ime_passthrough != enabled
                {
                    s.ime_passthrough = enabled;
                    s.ime_preedit.clear();
                    s.suppressed_keys.clear();
                    // Release any held keys cleanly when switching input mode
                    s.handle.send_input(InputEvent::ReleaseAll);
                }
                Task::none()
            }
            Message::SessionSetTrackpadGestures(win_id, enabled) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.trackpad_gestures = enabled;
                    s.native_canvas_slot.lock().gestures_enabled = enabled;
                }
                Task::none()
            }
            Message::SessionSetSideButtonMode(win_id, mode) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.side_button_mode = mode;
                }
                Task::none()
            }
            Message::SessionToggleViewOnly(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    if !s.handle.granted_permissions().allow_input {
                        s.view_only = true;
                        s.set_notice("被控端仅授予只读观摩权限，无法开启键鼠操作");
                        return Task::none();
                    }
                    s.view_only = !s.view_only;
                    if s.view_only {
                        s.ime_preedit.clear();
                        s.suppressed_keys.clear();
                        s.handle.send_input(InputEvent::ReleaseAll);
                        s.set_notice("已切换为只读观摩模式（禁用远端键鼠）");
                    } else {
                        s.set_notice("已恢复完整远程控制");
                    }
                }
                Task::none()
            }
            Message::SessionTogglePrivacyMode(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.privacy_mode = !s.privacy_mode;
                    s.handle.set_privacy_mode(s.privacy_mode, s.privacy_mode);
                    if s.privacy_mode {
                        s.set_notice("已请求开启被控端隐私黑屏与本地键鼠锁定（连按 3 次 Esc 可恢复）");
                    } else {
                        s.set_notice("已关闭被控端隐私防窥模式");
                    }
                }
                Task::none()
            }
            Message::SessionTakeScreenshot(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    if let Some(frame) = s.handle.latest_frame_for_display(s.active_display_id) {
                        match save_screenshot_and_copy(&frame, &s.handle.host_name) {
                            Ok((path, copied_cb)) => {
                                let name = path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                                if copied_cb {
                                    s.set_notice(format!("已截屏并写入剪贴板: {name}"));
                                } else {
                                    s.set_notice(format!("已保存原画截屏: {name}"));
                                }
                            }
                            Err(e) => {
                                s.set_notice(format!("截屏失败: {e}"));
                            }
                        }
                    } else {
                        s.set_notice("暂无可截取的远端画面");
                    }
                }
                Task::none()
            }
            Message::SessionToggleRecording(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    if s.recording_started_at.is_some() {
                        s.recording_started_at = None;
                        match s.handle.stop_recording() {
                            Ok(Some((path, frames))) => {
                                let name = path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                                s.set_notice(format!("已保存 MP4 录屏 ({frames} 帧): {name}"));
                            }
                            Ok(None) => s.set_notice("录屏已停止"),
                            Err(e) => s.set_notice(format!("保存录屏失败: {e}")),
                        }
                    } else {
                        let out_path = default_recording_path(&s.handle.host_name);
                        match s.handle.start_recording(s.active_display_id, out_path) {
                            Ok(()) => {
                                s.recording_started_at = Some(Instant::now());
                                s.set_notice("已开始零开销 MP4 本地录屏");
                            }
                            Err(e) => {
                                s.set_notice(format!("启动录屏失败: {e}"));
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::SessionImePreedit(win_id, text) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.ime_preedit = text;
                }
                Task::none()
            }
            Message::SessionImeCommit(win_id, text) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.ime_preedit.clear();
                    if !s.view_only
                        && s.handle.granted_permissions().allow_input
                        && !text.is_empty()
                    {
                        s.handle.send_input(InputEvent::TextInput { text });
                    }
                }
                Task::none()
            }
            Message::SessionImeClosed(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.ime_preedit.clear();
                    s.suppressed_keys.clear();
                }
                Task::none()
            }
            Message::SessionSendSpecial(win_id, combo) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    if s.handle.is_system_service_only() {
                        if combo == SpecialCombo::CtrlAltDelete {
                            s.handle.request_system_sas();
                        }
                    } else if !s.view_only && s.handle.granted_permissions().allow_input {
                        s.handle.send_input(InputEvent::SpecialCombo(combo));
                    }
                }
                Task::none()
            }
            Message::SessionToggleToolbar(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    s.toolbar_visible = !s.toolbar_visible;
                    s.sync_viewport_to_host();
                }
                Task::none()
            }
            Message::SessionOpenFileManager(win_id) => {
                let handle = if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    if !s.handle.granted_permissions().allow_file_transfer {
                        s.set_notice("被控端未授予文件传输权限");
                        return Task::none();
                    }
                    s.handle.clone()
                } else {
                    return Task::none();
                };
                self.open_files_window_for_handle(handle)
            }
            Message::SessionToggleTerminalDrawer(win_id) => {
                let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) else {
                    return Task::none();
                };
                s.open_toolbar_menu = None;
                if let Some(mut panel) = s.terminal_drawer.take() {
                    panel.close_all();
                    s.sync_viewport_to_host();
                    return Task::none();
                }
                if !s.handle.supports_terminal() {
                    s.set_notice("对端未开启或不支持轻量远程终端");
                    return Task::none();
                }
                let (cols, rows) = default_terminal_dims();
                let tab_id = self.next_terminal_tab_id;
                self.next_terminal_tab_id += 1;
                let tab = TerminalTabState::new(tab_id, cols, rows, None);
                s.ime_preedit.clear();
                s.suppressed_keys.clear();
                s.handle.send_input(InputEvent::ReleaseAll);
                s.terminal_drawer = Some(TerminalPanelState::new(tab));
                s.sync_viewport_to_host();
                let handle = s.handle.clone();
                spawn_open_terminal_task(
                    TerminalTarget::SessionDrawer(win_id),
                    handle,
                    tab_id,
                    cols,
                    rows,
                    None,
                )
            }
            Message::SessionPopOutTerminal(win_id) => {
                let (handle, panel) =
                    if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                        let Some(panel) = s.terminal_drawer.take() else {
                            return Task::none();
                        };
                        s.sync_viewport_to_host();
                        (s.handle.clone(), panel)
                    } else {
                        return Task::none();
                    };
                let session_key = self.next_session_key;
                self.next_session_key += 1;
                self.pending_terminals
                    .insert(session_key, PendingTerminalInit::Migrated { handle, panel });
                let (_id, open_task) = window::open(window::Settings {
                    size: Size::new(920.0, 580.0),
                    min_size: Some(Size::new(620.0, 380.0)),
                    icon: app_window_icon(),
                    ..window::Settings::default()
                });
                open_task.map(move |window_id| Message::TerminalWindowOpened {
                    window_id,
                    session_key,
                })
            }
            Message::SessionToggleAnnotationMode(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    s.annotation_mode = !s.annotation_mode;
                    if s.annotation_mode {
                        s.chat_focused = false;
                        s.handle.send_input(InputEvent::ReleaseAll);
                    } else {
                        s.active_drag_stroke = None;
                        s.last_eraser_point = None;
                    }
                }
                Task::none()
            }
            Message::SessionSetAnnotationTool(win_id, tool) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.annotation_tool = tool;
                    s.active_drag_stroke = None;
                    s.last_eraser_point = None;
                }
                Task::none()
            }
            Message::SessionSetAnnotationColor(win_id, rgba) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.annotation_color = rgba;
                }
                Task::none()
            }
            Message::SessionClearAnnotations(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.active_drag_stroke = None;
                    s.last_eraser_point = None;
                    let cmd = AnnotationCommand::Clear { display_id: None };
                    s.annotations.apply_command(cmd.clone(), Instant::now());
                    s.annotation_overlay_cache = None;
                    s.handle.send_annotation(cmd);
                }
                Task::none()
            }
            Message::SessionAnnotationStart {
                window_id,
                display_id,
                point,
            } => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&window_id) {
                    if s.annotation_tool == AnnotationTool::Eraser {
                        s.active_drag_stroke = None;
                        s.last_eraser_point = Some(point);
                        let aspect = s
                            .handle
                            .latest_frame_for_display(display_id)
                            .map(|f| (f.width.max(1) as f32) / (f.height.max(1) as f32))
                            .unwrap_or(16.0 / 9.0);
                        let hit_ids = s.annotations.hit_test_ids(
                            display_id,
                            point,
                            point,
                            aspect,
                            DEFAULT_ERASER_RADIUS,
                        );
                        if !hit_ids.is_empty() {
                            let cmd = AnnotationCommand::Erase { stroke_ids: hit_ids };
                            let now = Instant::now();
                            s.annotations.apply_command(cmd.clone(), now);
                            s.refresh_annotation_overlay(now);
                            s.handle.send_annotation(cmd);
                        }
                        return Task::none();
                    }
                    let id = self.next_annotation_id;
                    self.next_annotation_id = self.next_annotation_id.wrapping_add(1).max(1);
                    let shape = match s.annotation_tool {
                        AnnotationTool::Ellipse => AnnotationShape::Ellipse {
                            start: point,
                            end: point,
                        },
                        AnnotationTool::Arrow => AnnotationShape::Arrow {
                            start: point,
                            end: point,
                        },
                        AnnotationTool::Freehand => AnnotationShape::Freehand {
                            points: vec![point],
                        },
                        AnnotationTool::Eraser => unreachable!(),
                    };
                    let stroke = AnnotationStroke {
                        id,
                        display_id,
                        shape,
                        color_rgba: s.annotation_color,
                        stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
                        in_progress: true,
                        hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
                        fade_ms: DEFAULT_ANNOTATION_FADE_MS,
                    };
                    s.active_drag_stroke = Some(stroke.clone());
                    let now = Instant::now();
                    let cmd = AnnotationCommand::Upsert(stroke);
                    s.annotations.apply_command(cmd.clone(), now);
                    s.refresh_annotation_overlay(now);
                    s.handle.send_annotation(cmd);
                }
                Task::none()
            }
            Message::SessionAnnotationMove { window_id, point } => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&window_id) {
                    if s.annotation_tool == AnnotationTool::Eraser {
                        let prev = s.last_eraser_point.replace(point).unwrap_or(point);
                        let disp_id = s.active_display_id;
                        let aspect = s
                            .handle
                            .latest_frame_for_display(disp_id)
                            .map(|f| (f.width.max(1) as f32) / (f.height.max(1) as f32))
                            .unwrap_or(16.0 / 9.0);
                        let hit_ids = s.annotations.hit_test_ids(
                            disp_id,
                            prev,
                            point,
                            aspect,
                            DEFAULT_ERASER_RADIUS,
                        );
                        if !hit_ids.is_empty() {
                            let cmd = AnnotationCommand::Erase { stroke_ids: hit_ids };
                            let now = Instant::now();
                            s.annotations.apply_command(cmd.clone(), now);
                            s.refresh_annotation_overlay(now);
                            s.handle.send_annotation(cmd);
                        }
                        return Task::none();
                    }
                    if let Some(stroke) = s.active_drag_stroke.as_mut() {
                        let changed = match &mut stroke.shape {
                            AnnotationShape::Ellipse { end, .. }
                            | AnnotationShape::Arrow { end, .. } => {
                                *end = point;
                                true
                            }
                            AnnotationShape::Freehand { points } => {
                                let far_enough = points.last().is_none_or(|last| {
                                    (last.x - point.x).hypot(last.y - point.y) >= 0.004
                                });
                                if far_enough && points.len() < MAX_ANNOTATION_POINTS {
                                    points.push(point);
                                    true
                                } else {
                                    false
                                }
                            }
                        };
                        if changed {
                            let cmd = AnnotationCommand::Upsert(stroke.clone());
                            let now = Instant::now();
                            s.annotations.apply_command(cmd.clone(), now);
                            s.refresh_annotation_overlay(now);
                            s.handle.send_annotation(cmd);
                        }
                    }
                }
                Task::none()
            }
            Message::SessionAnnotationEnd { window_id, point } => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&window_id) {
                    if s.annotation_tool == AnnotationTool::Eraser {
                        let prev = s.last_eraser_point.take();
                        if let (Some(prev), Some(end_pt)) = (prev, point) {
                            let disp_id = s.active_display_id;
                            let aspect = s
                                .handle
                                .latest_frame_for_display(disp_id)
                                .map(|f| (f.width.max(1) as f32) / (f.height.max(1) as f32))
                                .unwrap_or(16.0 / 9.0);
                            let hit_ids = s.annotations.hit_test_ids(
                                disp_id,
                                prev,
                                end_pt,
                                aspect,
                                DEFAULT_ERASER_RADIUS,
                            );
                            if !hit_ids.is_empty() {
                                let cmd = AnnotationCommand::Erase { stroke_ids: hit_ids };
                                let now = Instant::now();
                                s.annotations.apply_command(cmd.clone(), now);
                                s.refresh_annotation_overlay(now);
                                s.handle.send_annotation(cmd);
                            }
                        }
                        return Task::none();
                    }
                    if let Some(mut stroke) = s.active_drag_stroke.take() {
                        if let Some(pt) = point {
                            match &mut stroke.shape {
                                AnnotationShape::Ellipse { end, .. }
                                | AnnotationShape::Arrow { end, .. } => {
                                    *end = pt;
                                }
                                AnnotationShape::Freehand { points } => {
                                    if points.len() < MAX_ANNOTATION_POINTS {
                                        points.push(pt);
                                    }
                                }
                            }
                        }
                        stroke.in_progress = false;
                        let cmd = AnnotationCommand::Upsert(stroke);
                        let now = Instant::now();
                        s.annotations.apply_command(cmd.clone(), now);
                        s.refresh_annotation_overlay(now);
                        s.handle.send_annotation(cmd);
                    }
                }
                Task::none()
            }
            Message::SessionToggleChat(win_id) => {
                let uid_and_open = if let Some(WindowKind::Session(s)) =
                    self.windows.get_mut(&win_id)
                {
                    s.open_toolbar_menu = None;
                    s.chat_open = !s.chat_open;
                    s.chat_focused = s.chat_open;
                    if s.chat_open {
                        s.handle.send_input(InputEvent::ReleaseAll);
                    }
                    Some((s.handle.session_uid(), s.chat_open))
                } else {
                    None
                };
                if let Some((uid, true)) = uid_and_open {
                    self.session_chats.entry(uid).or_default().mark_read();
                }
                Task::none()
            }
            Message::SessionFocusChat(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.chat_focused = true;
                    s.handle.send_input(InputEvent::ReleaseAll);
                }
                Task::none()
            }
            Message::SessionBlurChat(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.chat_focused = false;
                }
                Task::none()
            }
            Message::SessionDismissChatToast(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id)
                    && let Some(chat) = self.session_chats.get_mut(&s.handle.session_uid())
                {
                    chat.latest_toast = None;
                }
                Task::none()
            }
            Message::SessionChatDraftChanged(win_id, value) => {
                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.chat_focused = true;
                    let uid = s.handle.session_uid();
                    self.session_chats.entry(uid).or_default().draft = value;
                }
                Task::none()
            }
            Message::SessionChatSubmit(win_id) => {
                let info = self.windows.get(&win_id).and_then(|k| match k {
                    WindowKind::Session(s) => Some((s.handle.clone(), s.handle.session_uid())),
                    _ => None,
                });
                if let Some((handle, uid)) = info {
                    let text = self
                        .session_chats
                        .entry(uid)
                        .or_default()
                        .draft
                        .trim()
                        .to_string();
                    if !text.is_empty() {
                        match handle.send_chat_message(self.config.device_name.clone(), text) {
                            Ok(msg) => {
                                let chat = self.session_chats.entry(uid).or_default();
                                chat.draft.clear();
                                chat.push_self(msg);
                            }
                            Err(e) => {
                                if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                                    s.set_notice(e);
                                }
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::SessionChatSendQuick(win_id, phrase) => {
                let info = self.windows.get(&win_id).and_then(|k| match k {
                    WindowKind::Session(s) => Some((s.handle.clone(), s.handle.session_uid())),
                    _ => None,
                });
                if let Some((handle, uid)) = info {
                    match handle.send_chat_message(self.config.device_name.clone(), phrase) {
                        Ok(msg) => {
                            self.session_chats.entry(uid).or_default().push_self(msg);
                        }
                        Err(e) => {
                            if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                                s.set_notice(e);
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::HostChatOpen => self.open_host_chat_window(),
            Message::HostChatClose(win_id) => window::close(win_id),
            Message::HostChatDraftChanged(value) => {
                self.host_chat_state.draft = value;
                Task::none()
            }
            Message::HostChatSubmit => {
                let text = self.host_chat_state.draft.trim().to_string();
                if !text.is_empty() {
                    match self.host.send_chat_message(text) {
                        Ok(msg) => {
                            self.host_chat_state.draft.clear();
                            self.host_chat_state.push_self(msg);
                        }
                        Err(e) => {
                            self.set_status_banner(e);
                        }
                    }
                }
                Task::none()
            }
            Message::SupportOpenLink(url) => {
                open_url_in_browser(&url);
                Task::none()
            }
            Message::SessionReconnectNow(win_id) => {
                let req = if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                    s.open_toolbar_menu = None;
                    if let Some(rc) = &mut s.reconnect {
                        if rc.in_flight {
                            return Task::none();
                        }
                        rc.in_flight = true;
                        rc.attempt += 1;
                        Some(s.handle.connect_request.clone())
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(req) = req {
                    self.spawn_reconnect_task(win_id, req)
                } else {
                    Task::none()
                }
            }
            Message::SessionReconnectFinished { window_id, result } => {
                let Some(WindowKind::Session(s)) = self.windows.get_mut(&window_id) else {
                    if let Ok(payload) = result {
                        payload.handle.disconnect();
                    }
                    return Task::none();
                };
                match result {
                    Ok(payload) => {
                        let old_uid = s.handle.session_uid();
                        let new_uid = payload.handle.session_uid();
                        let host_name = payload.handle.host_name.clone();
                        s.handle = payload.handle;
                        s.reconnect = None;
                        s.annotations.clear_all();
                        s.annotation_overlay_cache = None;
                        s.active_drag_stroke = None;
                        s.last_eraser_point = None;
                        // Bump session_key so frame, cursor & chat watch subscriptions rebind to the new handle
                        self.next_session_key += 1;
                        s.session_key = self.next_session_key;
                        s.last_frame_id = 0;
                        s.last_refresh_probe = None;
                        s.restore_state_to_host(self.config.preferred_codec);
                        if let Some(chat) = self.session_chats.remove(&old_uid) {
                            self.session_chats.insert(new_uid, chat);
                        } else {
                            self.session_chats.entry(new_uid).or_default();
                        }
                        self.set_status_banner(format!("已自动恢复与 {host_name} 的连接"));
                        Task::none()
                    }
                    Err(err) => {
                        // Permanent auth/rejection errors should not keep spinning indefinitely
                        let permanent = err.contains("连接码")
                            || err.contains("密码")
                            || err.contains("拒绝")
                            || err.contains("证书");
                        if permanent {
                            self.set_status_banner(format!("重连被拒绝: {err}"));
                            return window::close(window_id);
                        }
                        let attempt = s.reconnect.as_ref().map(|r| r.attempt).unwrap_or(1);
                        let delay = reconnect_backoff_secs(attempt);
                        s.reconnect = Some(ReconnectState {
                            attempt,
                            next_retry_at: Instant::now() + Duration::from_secs(delay),
                            in_flight: false,
                            last_error: Some(err),
                        });
                        Task::none()
                    }
                }
            }
            Message::SessionDisconnect(win_id) => {
                if let Some(WindowKind::Session(s)) = self.windows.get(&win_id) {
                    s.handle.disconnect();
                }
                window::close(win_id)
            }

            // --- File Manager Window ---
            Message::FilesClose(win_id) => window::close(win_id),
            Message::FilesOpenTerminal { window_id, cwd } => {
                let handle = match self.windows.get(&window_id) {
                    Some(WindowKind::Files(f)) => f.handle.clone(),
                    _ => return Task::none(),
                };
                if !handle.supports_terminal() {
                    if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                        f.remote_error = Some("对端未开启或不支持轻量远程终端".into());
                    }
                    return Task::none();
                }
                self.open_terminal_window_for_handle(handle, cwd)
            }
            Message::FilesLocalNavigate(win_id, path) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.local_path_dropdown.close();
                    f.remote_path_dropdown.close();
                    match list_dir(&path) {
                        Ok(entries) => {
                            let path_str = path.to_string_lossy().into_owned();
                            f.local_path_input = path_str.clone();
                            f.local_path_dropdown.cached_dir = Some((path_str, entries.clone()));
                            f.local_dir = path;
                            f.local_entries = entries;
                            f.selected_local.clear();
                            f.local_error = None;
                        }
                        Err(e) => {
                            f.local_error =
                                Some(format!("无法打开目录 \"{}\": {e}", path.display()));
                        }
                    }
                }
                Task::none()
            }
            Message::FilesLocalPathInputChanged(win_id, val) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.local_path_input = val;
                    f.active_path_bar = Some(PathBarSide::Local);
                    f.remote_path_dropdown.close();
                    refresh_local_path_dropdown(f, false);
                }
                Task::none()
            }
            Message::FilesLocalPathSubmit(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    let chosen_from_dropdown = f
                        .local_path_dropdown
                        .keyboard_selected_suggestion()
                        .map(|s| s.nav_path.clone());
                    f.local_path_dropdown.close();
                    let raw = chosen_from_dropdown.unwrap_or_else(|| {
                        f.local_path_input
                            .trim()
                            .trim_matches('"')
                            .trim_matches('\'')
                            .trim()
                            .to_string()
                    });
                    if raw.is_empty() {
                        f.local_path_input = f.local_dir.to_string_lossy().into_owned();
                        return Task::none();
                    }
                    let target = expand_local_path(&raw);
                    match list_dir(&target) {
                        Ok(entries) => {
                            let path_str = target.to_string_lossy().into_owned();
                            f.local_path_input = path_str.clone();
                            f.local_path_dropdown.cached_dir = Some((path_str, entries.clone()));
                            f.local_dir = target;
                            f.local_entries = entries;
                            f.selected_local.clear();
                            f.local_error = None;
                        }
                        Err(e) => {
                            f.local_error =
                                Some(format!("无法打开路径 \"{}\": {e}", target.display()));
                        }
                    }
                }
                Task::none()
            }
            Message::FilesLocalUp(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id)
                    && let Some(parent) = f.local_dir.parent().map(|p| p.to_path_buf())
                {
                    f.local_path_dropdown.close();
                    match list_dir(&parent) {
                        Ok(entries) => {
                            let path_str = parent.to_string_lossy().into_owned();
                            f.local_path_input = path_str.clone();
                            f.local_path_dropdown.cached_dir = Some((path_str, entries.clone()));
                            f.local_dir = parent;
                            f.local_entries = entries;
                            f.selected_local.clear();
                            f.local_error = None;
                        }
                        Err(e) => {
                            f.local_error =
                                Some(format!("无法打开上级目录 \"{}\": {e}", parent.display()));
                        }
                    }
                }
                Task::none()
            }
            Message::FilesLocalRefresh(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.local_path_dropdown.close();
                    let path_str = f.local_dir.to_string_lossy().into_owned();
                    f.local_path_input = path_str.clone();
                    match list_dir(&f.local_dir) {
                        Ok(entries) => {
                            f.local_path_dropdown.cached_dir = Some((path_str, entries.clone()));
                            f.local_entries = entries;
                            f.selected_local.retain(|p| {
                                f.local_entries
                                    .iter()
                                    .any(|e| std::path::Path::new(&e.path) == p.as_path())
                            });
                            f.local_error = None;
                        }
                        Err(e) => {
                            f.local_error = Some(format!("刷新目录失败: {e}"));
                        }
                    }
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
            Message::FilesRemoteNavigate(win_id, path) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.local_path_dropdown.close();
                    f.remote_path_dropdown.close();
                    f.keep_remote_dropdown_on_load = false;
                }
                self.load_remote_dir(win_id, path)
            }
            Message::FilesRemotePathInputChanged(win_id, val) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.remote_path_input = val;
                    f.active_path_bar = Some(PathBarSide::Remote);
                    f.local_path_dropdown.close();
                }
                self.refresh_remote_path_dropdown(win_id, false, false)
            }
            Message::FilesRemotePathSubmit(win_id) => {
                let target = if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    let chosen_from_dropdown = f
                        .remote_path_dropdown
                        .keyboard_selected_suggestion()
                        .map(|s| s.nav_path.clone());
                    f.remote_path_dropdown.close();
                    f.keep_remote_dropdown_on_load = false;
                    let raw = chosen_from_dropdown.unwrap_or_else(|| {
                        f.remote_path_input
                            .trim()
                            .trim_matches('"')
                            .trim_matches('\'')
                            .trim()
                            .to_string()
                    });
                    if raw.is_empty() {
                        f.remote_path_input = f.remote_dir.clone();
                        None
                    } else {
                        Some(raw)
                    }
                } else {
                    None
                };
                if let Some(path) = target {
                    self.load_remote_dir(win_id, path)
                } else {
                    Task::none()
                }
            }
            Message::FilesRemoteUp(win_id) => {
                let parent = self.windows.get_mut(&win_id).and_then(|w| match w {
                    WindowKind::Files(f) => {
                        f.remote_path_dropdown.close();
                        f.keep_remote_dropdown_on_load = false;
                        parent_remote_path(&f.remote_dir)
                    }
                    _ => None,
                });
                if let Some(p) = parent {
                    self.load_remote_dir(win_id, p)
                } else {
                    Task::none()
                }
            }
            Message::FilesRemoteRefresh(win_id) => {
                let current = self.windows.get_mut(&win_id).and_then(|w| match w {
                    WindowKind::Files(f) if !f.remote_dir.is_empty() => {
                        f.remote_path_dropdown.close();
                        f.remote_path_dropdown.cached_dir = None;
                        f.keep_remote_dropdown_on_load = false;
                        Some(f.remote_dir.clone())
                    }
                    _ => None,
                });
                if let Some(p) = current {
                    self.load_remote_dir(win_id, p)
                } else {
                    Task::none()
                }
            }
            Message::FilesTogglePathDropdown {
                window_id,
                is_remote,
            } => {
                if !is_remote {
                    let focus_id = if let Some(WindowKind::Files(f)) =
                        self.windows.get_mut(&window_id)
                    {
                        f.remote_path_dropdown.close();
                        if f.local_path_dropdown.open {
                            f.local_path_dropdown.close();
                            None
                        } else {
                            f.active_path_bar = Some(PathBarSide::Local);
                            let exact_dir = expand_local_path(f.local_path_input.trim()).is_dir();
                            refresh_local_path_dropdown(f, exact_dir);
                            Some(f.local_path_input_id.clone())
                        }
                    } else {
                        None
                    };
                    if let Some(id) = focus_id {
                        return Task::batch([
                            widget::operation::focus(id.clone()),
                            widget::operation::move_cursor_to_end(id),
                        ]);
                    }
                    return Task::none();
                }

                let (should_open, browse_exact, focus_id) =
                    if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                        f.local_path_dropdown.close();
                        if f.remote_path_dropdown.open {
                            f.remote_path_dropdown.close();
                            (false, false, None)
                        } else {
                            f.active_path_bar = Some(PathBarSide::Remote);
                            let trimmed = f.remote_path_input.trim().trim_end_matches(['/', '\\']);
                            let cur_dir = f.remote_dir.trim_end_matches(['/', '\\']);
                            let exact = !trimmed.is_empty() && trimmed == cur_dir;
                            (true, exact, Some(f.remote_path_input_id.clone()))
                        }
                    } else {
                        (false, false, None)
                    };
                if should_open {
                    let fetch = self.refresh_remote_path_dropdown(window_id, browse_exact, false);
                    if let Some(id) = focus_id {
                        return Task::batch([
                            fetch,
                            widget::operation::focus(id.clone()),
                            widget::operation::move_cursor_to_end(id),
                        ]);
                    }
                    return fetch;
                }
                Task::none()
            }
            Message::FilesClosePathDropdown(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.local_path_dropdown.close();
                    f.remote_path_dropdown.close();
                    f.keep_remote_dropdown_on_load = false;
                }
                Task::none()
            }
            Message::FilesSelectPathSuggestion {
                window_id,
                is_remote,
                nav_path,
                input_path,
            } => {
                if !is_remote {
                    let focus_id = if let Some(WindowKind::Files(f)) =
                        self.windows.get_mut(&window_id)
                    {
                        f.active_path_bar = Some(PathBarSide::Local);
                        f.remote_path_dropdown.close();
                        let target = expand_local_path(&nav_path);
                        match list_dir(&target) {
                            Ok(entries) => {
                                let sep = if cfg!(windows) { '\\' } else { '/' };
                                let next_input = append_trailing_sep(&input_path, sep);
                                let target_str = target.to_string_lossy().into_owned();
                                f.local_dir = target;
                                f.local_path_input = next_input;
                                f.local_path_dropdown.cached_dir =
                                    Some((target_str, entries.clone()));
                                f.local_entries = entries;
                                f.selected_local.clear();
                                f.local_error = None;
                                refresh_local_path_dropdown(f, false);
                                if f.local_path_dropdown.suggestions.is_empty() {
                                    f.local_path_dropdown.close();
                                }
                            }
                            Err(e) => {
                                f.local_path_dropdown.close();
                                f.local_error =
                                    Some(format!("无法打开路径 \"{}\": {e}", target.display()));
                            }
                        }
                        Some(f.local_path_input_id.clone())
                    } else {
                        None
                    };
                    if let Some(id) = focus_id {
                        return Task::batch([
                            widget::operation::focus(id.clone()),
                            widget::operation::move_cursor_to_end(id),
                        ]);
                    }
                    return Task::none();
                }

                let focus_id =
                    if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                        f.active_path_bar = Some(PathBarSide::Remote);
                        f.local_path_dropdown.close();
                        f.remote_path_input = input_path;
                        f.remote_path_dropdown.open = true;
                        f.remote_path_dropdown.loading = true;
                        f.remote_path_dropdown.suggestions.clear();
                        f.remote_path_dropdown.highlighted = None;
                        f.remote_path_dropdown.keyboard_selected = false;
                        f.keep_remote_dropdown_on_load = true;
                        Some(f.remote_path_input_id.clone())
                    } else {
                        None
                    };
                let load_task = self.load_remote_dir(window_id, nav_path);
                if let Some(id) = focus_id {
                    return Task::batch([
                        load_task,
                        widget::operation::focus(id.clone()),
                        widget::operation::move_cursor_to_end(id),
                    ]);
                }
                load_task
            }
            Message::FilesPathFocusProbed {
                window_id,
                is_remote,
                focused,
            } => {
                if !focused {
                    return Task::none();
                }
                let side = if is_remote {
                    PathBarSide::Remote
                } else {
                    PathBarSide::Local
                };
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    f.active_path_bar = Some(side);
                }
                self.handle_files_path_tab(window_id, side)
            }
            Message::FilesRemoteCompletionLoaded {
                window_id,
                request_seq,
                query_dir,
                result,
                auto_tab,
            } => {
                let mut should_run_tab = false;
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    if f.remote_path_dropdown.request_seq != request_seq {
                        return Task::none();
                    }
                    f.remote_path_dropdown.loading = false;
                    match result {
                        Ok(entries) => {
                            f.remote_path_dropdown.cached_dir =
                                Some((query_dir.clone(), entries.clone()));
                            let is_win = f.handle.host_os == OsKind::Windows;
                            let trimmed = f.remote_path_input.trim().trim_end_matches(['/', '\\']);
                            let browse_exact = !trimmed.is_empty()
                                && trimmed == query_dir.trim_end_matches(['/', '\\'])
                                && !f.remote_path_input.ends_with(['/', '\\']);
                            if let Some(split) = split_path_for_completion(
                                &f.remote_path_input,
                                is_win,
                                browse_exact,
                            ) {
                                f.remote_path_dropdown.update_from_entries(&split, &entries);
                                should_run_tab = auto_tab;
                            }
                        }
                        Err(_) => {
                            f.remote_path_dropdown.suggestions.clear();
                            f.remote_path_dropdown.highlighted = None;
                        }
                    }
                }
                if should_run_tab {
                    return self.handle_files_path_tab(window_id, PathBarSide::Remote);
                }
                Task::none()
            }
            Message::FilesRemoteLoaded {
                window_id,
                path,
                result,
            } => {
                let mut focus_end_id: Option<widget::Id> = None;
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    let keep_dropdown = f.keep_remote_dropdown_on_load;
                    f.keep_remote_dropdown_on_load = false;
                    match result {
                        Ok(entries) => {
                            f.remote_path_dropdown.cached_dir =
                                Some((path.clone(), entries.clone()));
                            f.remote_dir = path.clone();
                            f.remote_entries = entries.clone();
                            f.selected_remote.clear();
                            f.remote_error = None;
                            if keep_dropdown {
                                let sep = if f.handle.host_os == OsKind::Windows
                                    || path.contains('\\')
                                {
                                    '\\'
                                } else {
                                    '/'
                                };
                                f.remote_path_input = append_trailing_sep(&path, sep);
                                if let Some(split) = split_path_for_completion(
                                    &f.remote_path_input,
                                    f.handle.host_os == OsKind::Windows,
                                    false,
                                ) {
                                    f.remote_path_dropdown.open = true;
                                    f.remote_path_dropdown.update_from_entries(&split, &entries);
                                    if f.remote_path_dropdown.suggestions.is_empty() {
                                        f.remote_path_dropdown.close();
                                    }
                                }
                                focus_end_id = Some(f.remote_path_input_id.clone());
                            } else {
                                f.remote_path_input = path;
                                f.remote_path_dropdown.close();
                            }
                        }
                        Err(e) => {
                            f.remote_path_dropdown.close();
                            f.remote_error = Some(e);
                        }
                    }
                }
                if let Some(id) = focus_end_id {
                    return Task::batch([
                        widget::operation::focus(id.clone()),
                        widget::operation::move_cursor_to_end(id),
                    ]);
                }
                Task::none()
            }
            Message::FilesToggleSelectLocal(win_id, path) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id)
                    && !f.selected_local.remove(&path)
                {
                    f.selected_local.insert(path);
                }
                Task::none()
            }
            Message::FilesToggleSelectAllLocal(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    if !f.local_entries.is_empty()
                        && f.selected_local.len() == f.local_entries.len()
                    {
                        f.selected_local.clear();
                    } else {
                        f.selected_local = f
                            .local_entries
                            .iter()
                            .map(|e| PathBuf::from(&e.path))
                            .collect();
                    }
                }
                Task::none()
            }
            Message::FilesToggleSelectRemote(win_id, path) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id)
                    && !f.selected_remote.remove(&path)
                {
                    f.selected_remote.insert(path);
                }
                Task::none()
            }
            Message::FilesToggleSelectAllRemote(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    if !f.remote_entries.is_empty()
                        && f.selected_remote.len() == f.remote_entries.len()
                    {
                        f.selected_remote.clear();
                    } else {
                        f.selected_remote =
                            f.remote_entries.iter().map(|e| e.path.clone()).collect();
                    }
                }
                Task::none()
            }
            Message::FilesPromptCreateDir {
                window_id,
                is_remote,
            } => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    f.dialog = Some(FileActionDialog::CreateDir {
                        is_remote,
                        name: String::new(),
                    });
                }
                Task::none()
            }
            Message::FilesPromptRename {
                window_id,
                is_remote,
            } => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    if is_remote {
                        if let Some(path) = f.selected_remote.iter().next().cloned()
                            && let Some(entry) = f.remote_entries.iter().find(|e| e.path == path)
                        {
                            f.dialog = Some(FileActionDialog::Rename {
                                is_remote: true,
                                original_path: path,
                                new_name: entry.name.clone(),
                            });
                        }
                    } else if let Some(path) = f.selected_local.iter().next().cloned()
                        && let Some(entry) = f
                            .local_entries
                            .iter()
                            .find(|e| std::path::Path::new(&e.path) == path.as_path())
                    {
                        f.dialog = Some(FileActionDialog::Rename {
                            is_remote: false,
                            original_path: entry.path.clone(),
                            new_name: entry.name.clone(),
                        });
                    }
                }
                Task::none()
            }
            Message::FilesPromptDelete {
                window_id,
                is_remote,
            } => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    let targets: Vec<(String, String, bool)> = if is_remote {
                        f.remote_entries
                            .iter()
                            .filter(|e| f.selected_remote.contains(&e.path))
                            .map(|e| (e.path.clone(), e.name.clone(), e.is_dir))
                            .collect()
                    } else {
                        f.local_entries
                            .iter()
                            .filter(|e| f.selected_local.contains(&PathBuf::from(&e.path)))
                            .map(|e| (e.path.clone(), e.name.clone(), e.is_dir))
                            .collect()
                    };
                    if !targets.is_empty() {
                        f.dialog = Some(FileActionDialog::ConfirmDelete { is_remote, targets });
                    }
                }
                Task::none()
            }
            Message::FilesDialogInputChanged(win_id, val) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    match &mut f.dialog {
                        Some(FileActionDialog::CreateDir { name, .. }) => *name = val,
                        Some(FileActionDialog::Rename { new_name, .. }) => *new_name = val,
                        _ => {}
                    }
                }
                Task::none()
            }
            Message::FilesDialogCancel(win_id) => {
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&win_id) {
                    f.dialog = None;
                }
                Task::none()
            }
            Message::FilesDialogConfirm(win_id) => self.confirm_file_dialog(win_id),
            Message::FilesRemoteMutated { window_id, result } => {
                let mut refresh_dir = None;
                if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                    match result {
                        Ok(()) => {
                            f.remote_error = None;
                            f.selected_remote.clear();
                            if !f.remote_dir.is_empty() {
                                refresh_dir = Some(f.remote_dir.clone());
                            }
                        }
                        Err(e) => {
                            f.remote_error = Some(e);
                        }
                    }
                }
                if let Some(dir) = refresh_dir {
                    self.load_remote_dir(window_id, dir)
                } else {
                    Task::none()
                }
            }
            Message::FilesUpload {
                window_id,
                local_path,
            } => self.enqueue_local_upload_path(window_id, local_path),
            Message::FilesUploadBatch(win_id) => {
                let paths: Vec<PathBuf> = match self.windows.get_mut(&win_id) {
                    Some(WindowKind::Files(f)) => {
                        let selected: Vec<PathBuf> = f.selected_local.iter().cloned().collect();
                        f.selected_local.clear();
                        selected
                    }
                    _ => Vec::new(),
                };
                let tasks: Vec<Task<Message>> = paths
                    .into_iter()
                    .map(|p| self.enqueue_local_upload_path(win_id, p))
                    .collect();
                Task::batch(tasks)
            }
            Message::FilesDownload {
                window_id,
                remote_entry,
            } => self.enqueue_remote_download_entry(window_id, remote_entry),
            Message::FilesDownloadBatch(win_id) => {
                let entries: Vec<FileEntry> = match self.windows.get_mut(&win_id) {
                    Some(WindowKind::Files(f)) => {
                        let selected: Vec<FileEntry> = f
                            .remote_entries
                            .iter()
                            .filter(|e| f.selected_remote.contains(&e.path))
                            .cloned()
                            .collect();
                        f.selected_remote.clear();
                        selected
                    }
                    _ => Vec::new(),
                };
                let tasks: Vec<Task<Message>> = entries
                    .into_iter()
                    .map(|e| self.enqueue_remote_download_entry(win_id, e))
                    .collect();
                Task::batch(tasks)
            }
            Message::FilesDownloadDirPrepared {
                window_id,
                local_base,
                rel_dirs,
                files,
            } => {
                let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                let _ = std::fs::create_dir_all(&local_base);
                for rel_dir in rel_dirs {
                    let _ = std::fs::create_dir_all(join_local_rel(&local_base, &rel_dir));
                }
                if files.is_empty() {
                    f.local_entries = list_dir(&f.local_dir).unwrap_or_default();
                    return Task::none();
                }

                let mut queue_items = Vec::with_capacity(files.len());
                let root_name = local_base
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();

                for (remote_full, rel_posix, size) in files {
                    let tid = f.handle.next_transfer_id();
                    let cancel = Arc::new(AtomicBool::new(false));
                    f.cancel_flags.insert(tid, cancel.clone());
                    let display_name = if root_name.is_empty() {
                        rel_posix.clone()
                    } else {
                        format!("{root_name}/{rel_posix}")
                    };
                    f.transfers.insert(
                        0,
                        TransferProgress {
                            transfer_id: tid,
                            direction: TransferDirection::Download,
                            file_name: display_name.clone(),
                            bytes_done: 0,
                            total_bytes: size,
                            speed_bytes_per_sec: 0,
                            status: entangle_files::TransferStatus::Running,
                        },
                    );
                    let local_dest = join_local_rel(&local_base, &rel_posix);
                    queue_items.push((tid, remote_full, local_dest, display_name, size, cancel));
                }

                let handle = f.handle.clone();
                let ui_tx = self.transfer_progress_tx.clone();
                tokio::spawn(async move {
                    for (tid, remote_full, local_dest, display_name, size, cancel) in queue_items {
                        if cancel.load(Ordering::Relaxed) {
                            let _ = ui_tx
                                .send((
                                    window_id,
                                    TransferProgress {
                                        transfer_id: tid,
                                        direction: TransferDirection::Download,
                                        file_name: display_name,
                                        bytes_done: 0,
                                        total_bytes: size,
                                        speed_bytes_per_sec: 0,
                                        status: entangle_files::TransferStatus::Cancelled,
                                    },
                                ))
                                .await;
                            continue;
                        }
                        let (ptx, mut prx) = mpsc::channel::<TransferProgress>(32);
                        let forward_tx = ui_tx.clone();
                        let label = display_name.clone();
                        let fwd = tokio::spawn(async move {
                            while let Some(mut p) = prx.recv().await {
                                p.file_name = label.clone();
                                let _ = forward_tx.send((window_id, p)).await;
                            }
                        });
                        if let Err(e) = handle
                            .download_file(tid, remote_full, &local_dest, cancel, Some(ptx))
                            .await
                        {
                            tracing::warn!("recursive download failed for {display_name}: {e}");
                            let _ = ui_tx
                                .send((
                                    window_id,
                                    TransferProgress {
                                        transfer_id: tid,
                                        direction: TransferDirection::Download,
                                        file_name: display_name,
                                        bytes_done: 0,
                                        total_bytes: size,
                                        speed_bytes_per_sec: 0,
                                        status: entangle_files::TransferStatus::Failed(
                                            e.to_string(),
                                        ),
                                    },
                                ))
                                .await;
                        }
                        let _ = fwd.await;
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

            // --- Lightweight Remote Terminal ---
            Message::TerminalCloseWindow(win_id) => window::close(win_id),
            Message::TerminalOpenFileManager(win_id) => {
                let handle = match self.windows.get(&win_id) {
                    Some(WindowKind::Terminal(t)) => t.handle.clone(),
                    _ => return Task::none(),
                };
                self.open_files_window_for_handle(handle)
            }
            Message::TerminalSelectTab { target, index } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && index < panel.tabs.len()
                {
                    panel.active_tab = index;
                    panel.focused = true;
                }
                Task::none()
            }
            Message::TerminalNewTab { target, cwd } => {
                let Some(handle) = self.terminal_session_handle(target) else {
                    return Task::none();
                };
                let tab_id = self.next_terminal_tab_id;
                self.next_terminal_tab_id += 1;
                let (cols, rows) = self
                    .terminal_panel_mut(target)
                    .and_then(|p| p.active().map(|t| (t.cols, t.rows)))
                    .unwrap_or_else(default_terminal_dims);
                let tab = TerminalTabState::new(tab_id, cols, rows, cwd.clone());
                if let Some(panel) = self.terminal_panel_mut(target) {
                    panel.tabs.push(tab);
                    panel.active_tab = panel.tabs.len() - 1;
                    panel.focused = true;
                }
                spawn_open_terminal_task(target, handle, tab_id, cols, rows, cwd)
            }
            Message::TerminalCloseTab { target, tab_id } => {
                let mut should_close_container = false;
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(pos) = panel.tabs.iter().position(|t| t.tab_id == tab_id)
                {
                    let mut removed = panel.tabs.remove(pos);
                    removed.close();
                    if panel.tabs.is_empty() {
                        should_close_container = true;
                    } else if panel.active_tab >= panel.tabs.len() {
                        panel.active_tab = panel.tabs.len() - 1;
                    }
                }
                if should_close_container {
                    match target {
                        TerminalTarget::Window(win_id) => return window::close(win_id),
                        TerminalTarget::SessionDrawer(win_id) => {
                            if let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id) {
                                s.terminal_drawer = None;
                                s.sync_viewport_to_host();
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::TerminalRestartTab { target, tab_id } => {
                let Some(handle) = self.terminal_session_handle(target) else {
                    return Task::none();
                };
                let (cols, rows, cwd) = {
                    let Some(panel) = self.terminal_panel_mut(target) else {
                        return Task::none();
                    };
                    let Some(tab) = panel.tab_by_id_mut(tab_id) else {
                        return Task::none();
                    };
                    tab.reset_for_reconnect();
                    (tab.cols, tab.rows, tab.requested_cwd.clone())
                };
                spawn_open_terminal_task(target, handle, tab_id, cols, rows, cwd)
            }
            Message::TerminalStreamReady {
                target,
                tab_id,
                result,
            } => {
                let lifecycle_tx = self.terminal_lifecycle_tx.clone();
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    match result {
                        Ok(payload) => {
                            if let Some(ev_rx) = payload.events.lock().take() {
                                tab.attach_stream(payload.stream, ev_rx, lifecycle_tx);
                            }
                        }
                        Err(e) => {
                            tab.status = TerminalTabStatus::Error(e);
                        }
                    }
                }
                Task::none()
            }
            Message::TerminalResized {
                target,
                tab_id,
                cols,
                rows,
            } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.resize(cols, rows);
                }
                Task::none()
            }
            Message::TerminalFocus(target, focused) => {
                if let Some(panel) = self.terminal_panel_mut(target) {
                    panel.focused = focused;
                }
                if focused
                    && let TerminalTarget::SessionDrawer(win_id) = target
                    && let Some(WindowKind::Session(s)) = self.windows.get_mut(&win_id)
                {
                    s.ime_preedit.clear();
                    s.suppressed_keys.clear();
                    s.handle.send_input(InputEvent::ReleaseAll);
                }
                Task::none()
            }
            Message::TerminalSelectionStart {
                target,
                tab_id,
                pos,
            } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.selection = Some(TerminalSelection {
                        start: pos,
                        end: pos,
                    });
                    tab.selecting = true;
                }
                Task::none()
            }
            Message::TerminalSelectionUpdate {
                target,
                tab_id,
                pos,
            } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                    && tab.selecting
                    && let Some(sel) = &mut tab.selection
                {
                    sel.end = pos;
                }
                Task::none()
            }
            Message::TerminalSelectionEnd { target, tab_id } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.selecting = false;
                    if tab.selection.is_some_and(|s| s.is_single_cell()) {
                        tab.selection = None;
                    }
                }
                Task::none()
            }
            Message::TerminalScroll {
                target,
                tab_id,
                delta_lines,
            } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.scroll_by(delta_lines);
                }
                Task::none()
            }
            Message::TerminalScrollToBottom { target, tab_id } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.set_scrollback(0);
                }
                Task::none()
            }
            Message::TerminalCopySelection(target) => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.active_mut()
                    && let Some(text) = tab.selected_text()
                {
                    tab.selection = None;
                    return iced::clipboard::write(text);
                }
                Task::none()
            }
            Message::TerminalPasteClipboard(target) => {
                iced::clipboard::read().map(move |text| Message::TerminalPasteText { target, text })
            }
            Message::TerminalPasteText { target, text } => {
                if let Some(txt) = text
                    && let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.active_mut()
                {
                    tab.send_paste(&txt);
                }
                Task::none()
            }
            Message::TerminalZoom { target, delta } => {
                if let Some(panel) = self.terminal_panel_mut(target) {
                    panel.font_size = (panel.font_size + delta).clamp(10.0, 22.0);
                }
                Task::none()
            }
            Message::TerminalImePreedit {
                target,
                tab_id,
                text,
            } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.ime_preedit = text;
                }
                Task::none()
            }
            Message::TerminalImeCommit {
                target,
                tab_id,
                text,
            } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.ime_preedit.clear();
                    if !text.is_empty() {
                        tab.send_bytes(text.into_bytes());
                    }
                }
                Task::none()
            }
            Message::TerminalImeClosed { target, tab_id } => {
                if let Some(panel) = self.terminal_panel_mut(target)
                    && let Some(tab) = panel.tab_by_id_mut(tab_id)
                {
                    tab.ime_preedit.clear();
                }
                Task::none()
            }

            // --- Address Book & Wake-on-LAN ---
            Message::AddressBookStartAdd => {
                self.address_book_editor = Some(AddressBookEditor::default());
                Task::none()
            }
            Message::AddressBookStartEdit(id) => {
                if let Some(entry) = self.config.address_book.iter().find(|e| e.id == id) {
                    self.address_book_editor = Some(AddressBookEditor {
                        editing_id: Some(entry.id.clone()),
                        alias: entry.alias.clone(),
                        device_id: entry
                            .device_id
                            .as_ref()
                            .map(|d| d.as_str().to_string())
                            .unwrap_or_default(),
                        addr: entry.addr.clone(),
                        group: entry.group.clone(),
                        mac_address: entry.mac_address.clone().unwrap_or_default(),
                        broadcast_addr: entry.broadcast_addr.clone().unwrap_or_default(),
                        note: entry.note.clone(),
                        os: entry.os,
                        pinned: entry.pinned,
                    });
                }
                Task::none()
            }
            Message::AddressBookSaveFromDiscovered(peer) => {
                let entry = AddressBookEntry {
                    id: peer.device_id.as_str().to_string(),
                    device_id: Some(peer.device_id.clone()),
                    alias: peer.name.clone(),
                    group: "局域网".into(),
                    note: String::new(),
                    addr: peer.addr.to_string(),
                    os: peer.os,
                    mac_address: peer.mac_address,
                    broadcast_addr: None,
                    pinned: false,
                    last_connected_unix_secs: 0,
                };
                self.config.upsert_address_book_entry(entry);
                self.persist_config();
                self.query_all_saved_presence();
                self.set_status_banner(format!("已将「{}」加入设备地址簿", peer.name));
                Task::none()
            }
            Message::AddressBookSaveFromRecent(peer) => {
                let id = peer
                    .device_id
                    .as_ref()
                    .map(|d| d.as_str().to_string())
                    .unwrap_or_else(|| peer.addr.clone());
                let entry = AddressBookEntry {
                    id,
                    device_id: peer.device_id,
                    alias: peer.name.clone(),
                    group: String::new(),
                    note: String::new(),
                    addr: peer.addr,
                    os: peer.os,
                    mac_address: peer.mac_address,
                    broadcast_addr: None,
                    pinned: false,
                    last_connected_unix_secs: peer.last_connected_unix_secs,
                };
                self.config.upsert_address_book_entry(entry);
                self.persist_config();
                self.query_all_saved_presence();
                self.set_status_banner(format!("已将「{}」加入设备地址簿", peer.name));
                Task::none()
            }
            Message::AddressBookSaveFromTrusted(dev) => {
                let entry = AddressBookEntry {
                    id: dev.device_id.as_str().to_string(),
                    device_id: Some(dev.device_id.clone()),
                    alias: dev.name.clone(),
                    group: "可信".into(),
                    note: String::new(),
                    addr: dev.device_id.as_str().to_string(),
                    os: dev.os,
                    mac_address: None,
                    broadcast_addr: None,
                    pinned: false,
                    last_connected_unix_secs: 0,
                };
                self.config.upsert_address_book_entry(entry);
                self.persist_config();
                self.query_all_saved_presence();
                self.set_status_banner(format!("已将「{}」加入设备地址簿", dev.name));
                Task::none()
            }
            Message::AddressBookFormAliasChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.alias = v;
                }
                Task::none()
            }
            Message::AddressBookFormDeviceIdChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.device_id = v;
                }
                Task::none()
            }
            Message::AddressBookFormAddrChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.addr = v;
                }
                Task::none()
            }
            Message::AddressBookFormGroupChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.group = v;
                }
                Task::none()
            }
            Message::AddressBookFormMacChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.mac_address = v;
                }
                Task::none()
            }
            Message::AddressBookFormBroadcastChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.broadcast_addr = v;
                }
                Task::none()
            }
            Message::AddressBookFormNoteChanged(v) => {
                if let Some(ed) = &mut self.address_book_editor {
                    ed.note = v;
                }
                Task::none()
            }
            Message::AddressBookFormCancel => {
                self.address_book_editor = None;
                Task::none()
            }
            Message::AddressBookFormSave => {
                let Some(ed) = self.address_book_editor.clone() else {
                    return Task::none();
                };
                let alias = ed.alias.trim().to_string();
                if alias.is_empty() {
                    self.connect_error = Some("请填写设备别名".into());
                    return Task::none();
                }
                let dev_id = if ed.device_id.trim().is_empty() {
                    None
                } else if let Some(parsed) = parse_wan_device_id(&ed.device_id) {
                    Some(parsed)
                } else {
                    self.connect_error = Some(
                        "设备码格式不正确（应为 ENT-XXX-XXX-XXX，或留空仅使用局域网地址）".into(),
                    );
                    return Task::none();
                };
                let addr = ed.addr.trim().to_string();
                if dev_id.is_none() && addr.is_empty() {
                    self.connect_error = Some("公网设备码与局域网地址至少填写一项".into());
                    return Task::none();
                }
                let mac_address = if ed.mac_address.trim().is_empty() {
                    None
                } else if let Some(parsed) = parse_mac_address(&ed.mac_address) {
                    Some(format_mac_address(parsed))
                } else {
                    self.connect_error =
                        Some("MAC 地址格式无效（示例: AA:BB:CC:DD:EE:FF）".into());
                    return Task::none();
                };
                let broadcast_addr = {
                    let b = ed.broadcast_addr.trim();
                    if b.is_empty() {
                        None
                    } else {
                        Some(b.to_string())
                    }
                };
                let id = ed.editing_id.unwrap_or_else(|| {
                    dev_id
                        .as_ref()
                        .map(|d| d.as_str().to_string())
                        .unwrap_or_else(|| format!("addr-{}", uuid::Uuid::new_v4()))
                });

                self.config.upsert_address_book_entry(AddressBookEntry {
                    id,
                    device_id: dev_id,
                    alias: alias.clone(),
                    group: ed.group.trim().to_string(),
                    note: ed.note.trim().to_string(),
                    addr,
                    os: ed.os,
                    mac_address,
                    broadcast_addr,
                    pinned: ed.pinned,
                    last_connected_unix_secs: 0,
                });
                self.persist_config();
                self.address_book_editor = None;
                self.connect_error = None;
                self.query_all_saved_presence();
                self.set_status_banner(format!("已保存地址簿设备「{alias}」"));
                Task::none()
            }
            Message::AddressBookTogglePin(id) => {
                if self.config.toggle_address_book_pin(&id) {
                    self.persist_config();
                }
                Task::none()
            }
            Message::AddressBookDelete(id) => {
                if self.config.remove_address_book_entry(&id) {
                    self.persist_config();
                    self.set_status_banner("已从地址簿移除设备");
                }
                Task::none()
            }
            Message::AddressBookConnect(id) => {
                self.connect_address_book_entry(&id, ConnectIntent::Desktop)
            }
            Message::AddressBookConnectWithIntent(id, intent) => {
                self.connect_address_book_entry(&id, intent)
            }
            Message::AddressBookRefreshPresence => {
                self.query_all_saved_presence();
                self.set_status_banner("已刷新设备在线状态");
                Task::none()
            }
            Message::WakeOnLanSend {
                name,
                mac,
                broadcast,
            } => {
                match send_wake_on_lan(&mac, broadcast.as_deref()) {
                    Ok(pkts) => {
                        self.set_status_banner(format!(
                            "已向「{name}」({mac}) 发送 {pkts} 个 Wake-on-LAN 唤醒包"
                        ));
                    }
                    Err(e) => {
                        self.connect_error = Some(format!("唤醒失败: {e}"));
                    }
                }
                Task::none()
            }

            // --- Settings ---
            Message::SettingDeviceNameChanged(v) => {
                self.device_name_draft = v;
                Task::none()
            }
            Message::SettingSaveDeviceName => {
                let trimmed = self.device_name_draft.trim().to_string();
                if trimmed.is_empty() {
                    self.device_name_draft = self.config.device_name.clone();
                    self.set_status_banner("本机显示名称不能为空");
                    return Task::none();
                }
                self.device_name_draft = trimmed.clone();
                if self.config.device_name != trimmed {
                    self.config.device_name = trimmed;
                    self.persist_config();
                    if self.host_enabled
                        && let Some(disc) = &self.discovery
                    {
                        let _ = disc.advertise(
                            self.identity.device_id(),
                            &self.config.device_name,
                            self.listen_port,
                        );
                    }
                    self.set_status_banner("本机显示名称已保存并生效");
                }
                Task::none()
            }
            Message::SettingFixedPasswordChanged(v) => {
                self.fixed_password_draft = v;
                Task::none()
            }
            Message::SettingSaveFixedPassword => {
                let next = if self.fixed_password_draft.is_empty() {
                    None
                } else {
                    Some(self.fixed_password_draft.clone())
                };
                if self.config.fixed_password != next {
                    let cleared = next.is_none();
                    self.config.fixed_password = next;
                    self.persist_config();
                    self.set_status_banner(if cleared {
                        "已清除固定访问密码（仅使用 6 位动态连接码）"
                    } else {
                        "固定访问密码已保存并生效"
                    });
                }
                Task::none()
            }
            Message::SettingToggleManualApproval(v) => {
                self.config.require_manual_approval = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleAutoLockOnDisconnect(v) => {
                self.config.auto_lock_on_disconnect = v;
                self.persist_config();
                self.host.record_policy_audit(if v {
                    "开启主控断开后自动锁屏"
                } else {
                    "关闭主控断开后自动锁屏"
                });
                self.set_status_banner(if v {
                    "已开启主控断开连接后自动锁定本机屏幕"
                } else {
                    "已关闭断连自动锁屏"
                });
                Task::none()
            }
            Message::SettingToggleMinimizeToTray(v) => {
                self.config.minimize_to_tray = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleAutoStart(v) => {
                match autostart::set_auto_start_enabled(v) {
                    Ok(()) => {
                        self.config.auto_start = v;
                        self.persist_config();
                        self.set_status_banner(if v {
                            "已开启开机自动启动（登录后静默驻留托盘）"
                        } else {
                            "已关闭开机自动启动"
                        });
                    }
                    Err(e) => {
                        self.set_status_banner(format!("设置开机自启失败: {e}"));
                    }
                }
                Task::none()
            }
            Message::SettingToggleAllowPrivacyMode(v) => {
                self.config.allow_privacy_mode = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleAllowRemoteTerminal(v) => {
                self.config.allow_remote_terminal = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleAllowVirtualDisplay(v) => {
                self.config.allow_virtual_display = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleAllowScreenAnnotation(v) => {
                self.config.allow_screen_annotation = v;
                self.persist_config();
                if !v {
                    self.host_annotations.clear_all();
                    self.host_overlay.clear_all();
                }
                Task::none()
            }
            Message::SettingToggleControlGlowEnabled(v) => {
                self.config.control_glow.enabled = v;
                if !v {
                    self.host_glow_preview_until = None;
                    self.host_glow_preview_displays.clear();
                }
                self.persist_config();
                self.sync_host_glow();
                Task::none()
            }
            Message::SettingSelectControlGlowStyle(style) => {
                if self.config.control_glow.style != style {
                    self.config.control_glow.style = style;
                    self.persist_config();
                }
                if self.host_glow_preview_until.is_some() {
                    self.host_glow_preview_until = Some(Instant::now() + Duration::from_secs(3));
                }
                self.sync_host_glow();
                Task::none()
            }
            Message::SettingSelectControlGlowColor(color) => {
                if self.config.control_glow.color != color {
                    self.config.control_glow.color = color;
                    self.persist_config();
                }
                if self.host_glow_preview_until.is_some() {
                    self.host_glow_preview_until = Some(Instant::now() + Duration::from_secs(3));
                }
                self.sync_host_glow();
                Task::none()
            }
            Message::SettingSelectControlGlowIntensity(intensity) => {
                if self.config.control_glow.intensity != intensity {
                    self.config.control_glow.intensity = intensity;
                    self.persist_config();
                }
                if self.host_glow_preview_until.is_some() {
                    self.host_glow_preview_until = Some(Instant::now() + Duration::from_secs(3));
                }
                self.sync_host_glow();
                Task::none()
            }
            Message::SettingPreviewControlGlow => {
                if !self.config.control_glow.enabled {
                    return Task::none();
                }
                if self.host_glow_preview_until.is_some() {
                    self.host_glow_preview_until = None;
                    self.host_glow_preview_displays.clear();
                } else {
                    let displays = self.host.list_displays();
                    if displays.is_empty() {
                        self.set_status_banner("未检测到可用于预览的本地显示器");
                        return Task::none();
                    }
                    self.host_glow_preview_displays = displays;
                    self.host_glow_preview_until = Some(Instant::now() + Duration::from_secs(3));
                }
                self.sync_host_glow();
                Task::none()
            }
            Message::SettingTogglePreferExclusiveVirtualDisplay(v) => {
                self.config.prefer_exclusive_virtual_display = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleLanWebEnabled(v) => {
                self.config.lan_web_enabled = v;
                self.host.set_lan_web_enabled(v);
                self.persist_config();
                if v {
                    if let Some(url) = self.host.lan_web_urls().into_iter().next() {
                        self.set_status_banner(format!("已开启局域网 Web 直连：{url}"));
                    } else {
                        self.set_status_banner("已开启局域网 Web 直连服务");
                    }
                } else {
                    self.set_status_banner("已关闭局域网 Web 直连服务");
                }
                Task::none()
            }
            Message::SettingToggleCheckUpdatesOnStartup(v) => {
                self.config.check_updates_on_startup = v;
                self.persist_config();
                Task::none()
            }
            Message::CheckForUpdatesManual => {
                if self.checking_update {
                    return Task::none();
                }
                self.checking_update = true;
                Task::perform(
                    async { check_for_github_update(DEFAULT_GITHUB_REPO).await },
                    |result| Message::UpdateCheckFinished {
                        manual: true,
                        result,
                    },
                )
            }
            Message::UpdateCheckFinished { manual, result } => {
                self.checking_update = false;
                match result {
                    Ok(Some(info)) => {
                        self.update_banner_dismissed = false;
                        if manual {
                            self.set_status_banner(format!("发现新版本 {}", info.latest_tag));
                        }
                        self.available_update = Some(info);
                    }
                    Ok(None) => {
                        self.available_update = None;
                        if manual {
                            self.set_status_banner("当前已是最新版本");
                        }
                    }
                    Err(e) => {
                        if manual {
                            self.set_status_banner(format!("检查更新失败: {e}"));
                        }
                    }
                }
                Task::none()
            }
            Message::OpenUpdateDownload(url) => {
                open_url_in_browser(&url);
                Task::none()
            }
            Message::DismissUpdateBanner => {
                self.update_banner_dismissed = true;
                Task::none()
            }
            Message::SettingSelectCodec(c) => {
                if self.config.preferred_codec != c {
                    self.config.preferred_codec = c;
                    self.persist_config();
                }
                Task::none()
            }
            Message::SettingSetDefaultMaxFps(cap) => {
                let normalized = cap.map(|v| v.clamp(5, 120));
                if self.config.default_max_fps != normalized {
                    self.config.default_max_fps = normalized;
                    self.persist_config();
                }
                Task::none()
            }
            Message::SettingToggleDefaultAudio(v) => {
                self.config.audio_enabled = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleDefaultClipboard(v) => {
                self.config.clipboard_sync_enabled = v;
                self.persist_config();
                Task::none()
            }
            Message::SettingToggleWanEnabled(v) => {
                if v {
                    self.apply_wan_draft_to_config();
                }
                self.config.wan.enabled = v;
                self.persist_config();
                if v {
                    if !self.config.wan.signaling_url.trim().is_empty() {
                        match self.transport.enable_wan(WanSettings {
                            signaling_url: self.config.wan.signaling_url.clone(),
                            auth_token: self.config.wan.auth_token.clone(),
                            stun_servers: self.config.wan.stun_servers.clone(),
                        }) {
                            Ok(()) => {
                                self.set_status_banner("已启用公网远程控制，正在连接信令服务器...");
                            }
                            Err(e) => {
                                self.set_status_banner(format!("公网配置无效: {e}"));
                            }
                        }
                    } else {
                        self.transport.disable_wan();
                        self.set_status_banner("已开启公网开关，请填写 Worker URL 后点击应用");
                    }
                } else {
                    self.transport.disable_wan();
                    self.set_status_banner("已关闭公网远程控制");
                }
                self.wan_status = self.transport.wan_status();
                Task::none()
            }
            Message::SettingWanSignalingChanged(v) => {
                self.wan_signaling_url_draft = v;
                Task::none()
            }
            Message::SettingWanAuthTokenChanged(v) => {
                self.wan_auth_token_draft = v;
                Task::none()
            }
            Message::SettingWanStunChanged(v) => {
                self.wan_stun_input = v;
                Task::none()
            }
            Message::SettingApplyWanConfig => {
                self.apply_wan_draft_to_config();
                self.persist_config();
                if self.config.wan.enabled {
                    if !self.config.wan.signaling_url.trim().is_empty() {
                        match self.transport.enable_wan(WanSettings {
                            signaling_url: self.config.wan.signaling_url.clone(),
                            auth_token: self.config.wan.auth_token.clone(),
                            stun_servers: self.config.wan.stun_servers.clone(),
                        }) {
                            Ok(()) => {
                                self.set_status_banner("公网配置已应用，正在连接信令服务器...");
                            }
                            Err(e) => {
                                self.set_status_banner(format!("公网配置无效: {e}"));
                            }
                        }
                    } else {
                        self.transport.disable_wan();
                        self.set_status_banner("公网参数已保存（Worker URL 为空，未连接）");
                    }
                } else {
                    self.set_status_banner("公网参数已保存");
                }
                self.wan_status = self.transport.wan_status();
                Task::none()
            }
            Message::RevokeTrustedDevice(device_id) => {
                if self.config.revoke_trusted_device(&device_id) {
                    let _ = self.store.save(&self.config);
                    self.host.update_config(|c| *c = self.config.clone());
                    self.host
                        .record_policy_audit(format!("移除可信设备 {device_id}"));
                    self.set_status_banner(format!("已移除可信设备 {device_id}"));
                }
                Task::none()
            }
            Message::AuditLogFilterChanged(filter) => {
                self.audit_filter = filter;
                Task::none()
            }
            Message::AuditLogRefresh => {
                self.audit_entries = self.host.audit_log().load_recent(200);
                self.set_status_banner("已刷新安全审计日志");
                Task::none()
            }
            Message::AuditLogExport => {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let home = default_home_dir();
                let desktop = home.join("Desktop");
                let base_dir = if desktop.is_dir() { desktop } else { home };
                let dest = base_dir.join(format!("entangle-audit-{ts}.json"));
                match self.host.audit_log().export_json(&dest) {
                    Ok(count) => {
                        self.set_status_banner(format!(
                            "已导出 {count} 条审计日志至 {}",
                            dest.display()
                        ));
                    }
                    Err(e) => {
                        self.set_status_banner(format!("导出审计日志失败: {e}"));
                    }
                }
                Task::none()
            }
            Message::AuditLogClear => {
                match self.host.audit_log().clear() {
                    Ok(()) => {
                        self.audit_entries.clear();
                        self.set_status_banner("已清空本地安全审计日志");
                    }
                    Err(e) => {
                        self.set_status_banner(format!("清空审计日志失败: {e}"));
                    }
                }
                Task::none()
            }
        }
    }

    fn handle_host_event(&mut self, ev: HostEvent) -> Task<Message> {
        match ev {
            HostEvent::Listening { port } => {
                self.listen_port = port;
                Task::none()
            }
            HostEvent::PinChanged(pin) => {
                self.current_pin = pin;
                self.sync_tray_state();
                Task::none()
            }
            HostEvent::ApprovalRequested(info) => {
                self.approval_draft_perms = SessionPermissions::full();
                self.pending_approval = Some(info);
                Task::none()
            }
            HostEvent::ControllerConnected(info) => {
                self.pending_approval = None;
                self.active_controller = Some(info);
                self.host_privacy_blanked = false;
                self.host_chat_state.clear();
                self.host_annotations.clear_all();
                self.host_overlay.clear_all();
                self.host_controlled_display_ids.clear();
                self.host_controlled_displays.clear();
                self.host_glow_preview_until = None;
                self.host_glow_preview_displays.clear();
                self.sync_host_glow();
                self.sync_tray_state();
                Task::none()
            }
            HostEvent::ControllerDisconnected { reason, .. } => {
                self.active_controller = None;
                self.host_privacy_blanked = false;
                self.host_annotations.clear_all();
                self.host_overlay.clear_all();
                self.host_controlled_display_ids.clear();
                self.host_controlled_displays.clear();
                self.host_glow_preview_until = None;
                self.host_glow_preview_displays.clear();
                self.sync_host_glow();
                self.host_chat_state.clear();
                self.sync_tray_state();
                self.set_status_banner(format!("被控会话已结束: {reason}"));
                if let Some(chat_win) = self.host_chat_window.take() {
                    self.host_chat_opening = false;
                    return window::close(chat_win);
                }
                self.host_chat_opening = false;
                Task::none()
            }
            HostEvent::ControlledDisplaysChanged {
                active_display_ids,
                displays,
                ..
            } => {
                self.host_controlled_display_ids = active_display_ids;
                self.host_controlled_displays = displays;
                self.host_glow_preview_until = None;
                self.host_glow_preview_displays.clear();
                self.sync_host_glow();
                Task::none()
            }
            HostEvent::ChatMessageReceived { message, .. } => {
                let win_open = self.host_chat_window.is_some();
                self.host_chat_state.push_peer(message, win_open);
                if !self.host_privacy_blanked {
                    self.open_host_chat_window()
                } else {
                    Task::none()
                }
            }
            HostEvent::ScreenAnnotationReceived {
                command, displays, ..
            } => {
                if !self.host_privacy_blanked && self.config.allow_screen_annotation {
                    let now = Instant::now();
                    self.host_annotation_displays = displays;
                    self.host_annotations.apply_command(command, now);
                    self.host_overlay.sync(
                        &self.host_annotations,
                        &self.host_annotation_displays,
                        now,
                    );
                }
                Task::none()
            }
            HostEvent::PrivacyBlankChanged { blank_screen, .. } => {
                self.host_privacy_blanked = blank_screen;
                if blank_screen {
                    self.host_annotations.clear_all();
                    self.host_overlay.clear_all();
                }
                self.sync_host_glow();
                Task::none()
            }
            HostEvent::SecurityAlert(msg) => {
                self.set_status_banner(format!("安全告警: {msg}"));
                Task::none()
            }
            HostEvent::AuditLogUpdated => {
                self.audit_entries = self.host.audit_log().load_recent(200);
                Task::none()
            }
            HostEvent::Error(e) => {
                self.set_status_banner(format!("被控服务告警: {e}"));
                Task::none()
            }
        }
    }

    fn sync_host_glow(&mut self) {
        if !self.config.control_glow.enabled || self.host_privacy_blanked {
            self.host_glow_overlay.clear_all();
            return;
        }
        if !self.host_controlled_display_ids.is_empty() {
            self.host_glow_overlay.sync(
                &self.host_controlled_display_ids,
                &self.host_controlled_displays,
                self.config.control_glow,
            );
            return;
        }
        if self
            .host_glow_preview_until
            .is_some_and(|until| Instant::now() < until)
            && !self.host_glow_preview_displays.is_empty()
        {
            let primary_id = self
                .host_glow_preview_displays
                .iter()
                .find(|d| d.is_primary)
                .or_else(|| self.host_glow_preview_displays.first())
                .map(|d| d.id);
            if let Some(id) = primary_id {
                self.host_glow_overlay.sync(
                    &[id],
                    &self.host_glow_preview_displays,
                    self.config.control_glow,
                );
                return;
            }
        }
        self.host_glow_overlay.clear_all();
    }

    fn open_host_chat_window(&mut self) -> Task<Message> {
        if let Some(id) = self.host_chat_window {
            self.host_chat_state.mark_read();
            return window::gain_focus(id);
        }
        if self.host_chat_opening {
            return Task::none();
        }
        self.host_chat_opening = true;
        let (_id, open_task) = window::open(window::Settings {
            size: Size::new(370.0, 420.0),
            min_size: Some(Size::new(310.0, 260.0)),
            level: window::Level::AlwaysOnTop,
            icon: app_window_icon(),
            ..window::Settings::default()
        });
        open_task.map(Message::HostChatWindowOpened)
    }

    fn drain_all_session_chats(&mut self) {
        let uids: Vec<u64> = self
            .windows
            .values()
            .filter_map(|k| match k {
                WindowKind::Session(s) if s.handle.supports_support_tools() => {
                    Some(s.handle.session_uid())
                }
                _ => None,
            })
            .collect();
        for uid in uids {
            self.drain_session_chat_by_uid(uid);
        }
    }

    fn drain_session_chat_by_uid(&mut self, session_uid: u64) {
        let mut handle_opt = None;
        let mut any_chat_open = false;
        for kind in self.windows.values() {
            if let WindowKind::Session(s) = kind
                && s.handle.session_uid() == session_uid
            {
                if handle_opt.is_none() {
                    handle_opt = Some(s.handle.clone());
                }
                if s.chat_open {
                    any_chat_open = true;
                }
            }
        }
        let Some(handle) = handle_opt else {
            return;
        };
        let incoming = handle.drain_incoming_chat();
        if incoming.is_empty() {
            return;
        }
        let chat = self.session_chats.entry(session_uid).or_default();
        for msg in incoming {
            chat.push_peer(msg, any_chat_open);
        }
    }

    fn persist_config(&self) {
        let _ = self.store.save(&self.config);
        self.host.update_config(|c| *c = self.config.clone());
    }

    fn apply_wan_draft_to_config(&mut self) {
        self.config.wan.signaling_url = self.wan_signaling_url_draft.trim().to_string();
        self.wan_signaling_url_draft = self.config.wan.signaling_url.clone();
        self.config.wan.auth_token = self.wan_auth_token_draft.clone();
        self.config.wan.stun_servers = parse_stun_input(&self.wan_stun_input);
    }

    pub fn wan_draft_dirty(&self) -> bool {
        self.wan_signaling_url_draft.trim() != self.config.wan.signaling_url.trim()
            || self.wan_auth_token_draft != self.config.wan.auth_token
            || parse_stun_input(&self.wan_stun_input) != self.config.wan.stun_servers
    }

    fn ensure_tray_initialized(&mut self) {
        if self.tray_init_attempted {
            return;
        }
        self.tray_init_attempted = true;
        match AppTray::init(
            APP_ICON_PNG,
            self.identity.device_id().as_str(),
            &self.current_pin,
            self.host_enabled,
            self.tray_tx.clone(),
        ) {
            Ok(tray) => {
                self.tray = Some(tray);
                self.sync_tray_state();
            }
            Err(e) => {
                tracing::warn!("system tray initialization skipped: {e}");
            }
        }
    }

    fn sync_tray_state(&self) {
        if let Some(tray) = &self.tray {
            tray.sync_state(
                self.host_enabled,
                self.identity.device_id().as_str(),
                &self.current_pin,
                self.active_controller
                    .as_ref()
                    .map(|c| c.device_name.as_str()),
            );
        }
    }

    fn handle_tray_action(&mut self, action: TrayAction) -> Task<Message> {
        match action {
            TrayAction::ShowMainWindow => {
                if let Some(id) = self.main_window {
                    window::gain_focus(id)
                } else {
                    open_main_window()
                }
            }
            TrayAction::ToggleHostEnabled => {
                let next = !self.host_enabled;
                self.update(Message::ToggleHostEnabled(next))
            }
            TrayAction::CopyDeviceId => {
                let val = self.identity.device_id().as_str().to_string();
                self.update(Message::CopyText {
                    value: val,
                    tag: "device_id",
                    label: "设备码",
                })
            }
            TrayAction::CopyPin => {
                let val = self.current_pin.clone();
                self.update(Message::CopyText {
                    value: val,
                    tag: "pin",
                    label: "连接码",
                })
            }
            TrayAction::RotatePin => self.update(Message::RotatePin),
            TrayAction::KickActiveController => self.update(Message::KickActiveController),
            TrayAction::QuitApp => self.shutdown_and_exit(),
        }
    }

    fn shutdown_and_exit(&mut self) -> Task<Message> {
        self.tray = None;
        self.host_annotations.clear_all();
        self.host_overlay.clear_all();
        self.host_glow_overlay.clear_all();
        for w in self.windows.values_mut() {
            match w {
                WindowKind::Session(s) => {
                    if let Some(panel) = &mut s.terminal_drawer {
                        panel.close_all();
                    }
                    s.handle.disconnect();
                }
                WindowKind::Files(f) if f.handle.is_headless() => {
                    f.handle.disconnect();
                }
                WindowKind::Terminal(t) => {
                    t.panel.close_all();
                    if t.handle.is_headless() {
                        t.handle.disconnect();
                    }
                }
                WindowKind::Main | WindowKind::Files(_) | WindowKind::HostSupportChat => {}
            }
        }
        if let Some(disc) = self.discovery.take() {
            disc.shutdown();
        }
        self.transport.close();
        iced::exit()
    }

    fn start_connect(&mut self, intent: ConnectIntent) -> Task<Message> {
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
                    "通过设备码跨公网连接前，请先在「设置与安全」启用并配置 Cloudflare 信令服务器"
                        .into(),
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

        let session_mode = match intent {
            ConnectIntent::Desktop => SessionMode::Desktop,
            ConnectIntent::FilesOnly | ConnectIntent::TerminalOnly => SessionMode::Headless,
        };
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
            enable_audio: session_mode == SessionMode::Desktop && self.config.audio_enabled,
            enable_clipboard: session_mode == SessionMode::Desktop
                && self.config.clipboard_sync_enabled,
            session_mode,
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
                intent,
                result,
            },
        )
    }

    fn connect_address_book_entry(&mut self, id: &str, intent: ConnectIntent) -> Task<Message> {
        let Some(entry) = self
            .config
            .address_book
            .iter()
            .find(|e| e.id == id)
            .cloned()
        else {
            return Task::none();
        };
        // Smart route selection: prefer live LAN mDNS address -> WAN DeviceId -> saved addr
        let lan_peer = self.discovered_peers.iter().find(|p| {
            entry.device_id.as_ref() == Some(&p.device_id)
                || (!entry.addr.is_empty() && p.addr.to_string() == entry.addr)
        });
        if let Some(peer) = lan_peer {
            self.connect_addr = peer.addr.to_string();
            self.selected_peer_id = Some(peer.device_id.clone());
        } else if let Some(ref dev_id) = entry.device_id
            && self.config.wan.enabled
            && !self.config.wan.signaling_url.trim().is_empty()
        {
            self.connect_addr = dev_id.as_str().to_string();
            self.selected_peer_id = Some(dev_id.clone());
        } else if !entry.addr.is_empty() {
            self.connect_addr = entry.addr;
            self.selected_peer_id = entry.device_id;
        } else if let Some(dev_id) = entry.device_id {
            self.connect_addr = dev_id.as_str().to_string();
            self.selected_peer_id = Some(dev_id);
        }
        self.connect_error = None;
        self.start_connect(intent)
    }

    fn has_window_using_session(&self, session_uid: u64) -> bool {
        self.windows.values().any(|kind| match kind {
            WindowKind::Session(s) => s.handle.session_uid() == session_uid,
            WindowKind::Files(f) => f.handle.session_uid() == session_uid,
            WindowKind::Terminal(t) => t.handle.session_uid() == session_uid,
            WindowKind::Main | WindowKind::HostSupportChat => false,
        })
    }

    fn open_files_window_for_handle(&mut self, handle: ClientSessionHandle) -> Task<Message> {
        if let Some((&existing_id, _)) = self.windows.iter().find(|(_, kind)| {
            matches!(kind, WindowKind::Files(f) if f.handle.session_uid() == handle.session_uid())
        }) {
            return window::gain_focus(existing_id);
        }
        let session_key = self.next_session_key;
        self.next_session_key += 1;
        self.pending_files.insert(session_key, handle);
        let (_id, open_task) = window::open(window::Settings {
            size: Size::new(980.0, 620.0),
            min_size: Some(Size::new(720.0, 480.0)),
            icon: app_window_icon(),
            ..window::Settings::default()
        });
        open_task.map(move |window_id| Message::FilesWindowOpened {
            window_id,
            session_key,
        })
    }

    fn open_terminal_window_for_handle(
        &mut self,
        handle: ClientSessionHandle,
        cwd: Option<String>,
    ) -> Task<Message> {
        if let Some((&existing_id, _)) = self.windows.iter().find(|(_, kind)| {
            matches!(kind, WindowKind::Terminal(t) if t.handle.session_uid() == handle.session_uid())
        }) {
            let focus = window::gain_focus(existing_id);
            if cwd.is_some() {
                return Task::batch([
                    focus,
                    Task::done(Message::TerminalNewTab {
                        target: TerminalTarget::Window(existing_id),
                        cwd,
                    }),
                ]);
            }
            return focus;
        }
        let session_key = self.next_session_key;
        self.next_session_key += 1;
        self.pending_terminals
            .insert(session_key, PendingTerminalInit::New { handle, cwd });
        let (_id, open_task) = window::open(window::Settings {
            size: Size::new(920.0, 580.0),
            min_size: Some(Size::new(620.0, 380.0)),
            icon: app_window_icon(),
            ..window::Settings::default()
        });
        open_task.map(move |window_id| Message::TerminalWindowOpened {
            window_id,
            session_key,
        })
    }

    fn terminal_panel_mut(&mut self, target: TerminalTarget) -> Option<&mut TerminalPanelState> {
        match target {
            TerminalTarget::Window(win_id) => match self.windows.get_mut(&win_id) {
                Some(WindowKind::Terminal(t)) => Some(&mut t.panel),
                _ => None,
            },
            TerminalTarget::SessionDrawer(win_id) => match self.windows.get_mut(&win_id) {
                Some(WindowKind::Session(s)) => s.terminal_drawer.as_mut(),
                _ => None,
            },
        }
    }

    fn terminal_session_handle(&self, target: TerminalTarget) -> Option<ClientSessionHandle> {
        match target {
            TerminalTarget::Window(win_id) => match self.windows.get(&win_id) {
                Some(WindowKind::Terminal(t)) => Some(t.handle.clone()),
                _ => None,
            },
            TerminalTarget::SessionDrawer(win_id) => match self.windows.get(&win_id) {
                Some(WindowKind::Session(s)) => Some(s.handle.clone()),
                _ => None,
            },
        }
    }

    fn drain_terminal_lifecycle_events(&mut self) {
        while let Ok((tab_id, ev)) = self.terminal_lifecycle_rx.try_recv() {
            for kind in self.windows.values_mut() {
                match kind {
                    WindowKind::Terminal(t) => {
                        if let Some(tab) = t.panel.tab_by_id_mut(tab_id) {
                            tab.apply_lifecycle(ev);
                            break;
                        }
                    }
                    WindowKind::Session(s) => {
                        if let Some(panel) = &mut s.terminal_drawer
                            && let Some(tab) = panel.tab_by_id_mut(tab_id)
                        {
                            tab.apply_lifecycle(ev);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn handle_terminal_window_event(
        &mut self,
        window_id: window::Id,
        event: Event,
    ) -> Task<Message> {
        match event {
            Event::Window(window::Event::Focused) => {
                if let Some(WindowKind::Terminal(t)) = self.windows.get_mut(&window_id) {
                    t.panel.focused = true;
                }
                Task::none()
            }
            Event::Window(window::Event::Unfocused) => {
                if let Some(WindowKind::Terminal(t)) = self.windows.get_mut(&window_id) {
                    t.panel.focused = false;
                    if let Some(tab) = t.panel.active_mut() {
                        tab.ime_preedit.clear();
                    }
                }
                Task::none()
            }
            Event::Keyboard(keyboard::Event::KeyPressed { .. }) => {
                self.handle_terminal_key_event(TerminalTarget::Window(window_id), event)
            }
            _ => Task::none(),
        }
    }

    fn handle_terminal_key_event(
        &mut self,
        target: TerminalTarget,
        event: Event,
    ) -> Task<Message> {
        let Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            physical_key,
            modifiers,
            text,
            ..
        }) = event
        else {
            return Task::none();
        };

        let canonical = physical_to_canonical(physical_key);
        let is_macos = cfg!(target_os = "macos");

        // Window / tab / clipboard shortcuts
        if matches!(target, TerminalTarget::Window(_))
            && is_macos
            && modifiers.logo()
            && canonical == Some(CanonicalKey::KeyW)
        {
            return window::close(target.window_id());
        }
        if (is_macos && modifiers.logo() && canonical == Some(CanonicalKey::KeyT))
            || (!is_macos
                && modifiers.control()
                && modifiers.shift()
                && canonical == Some(CanonicalKey::KeyT))
        {
            return Task::done(Message::TerminalNewTab { target, cwd: None });
        }
        if (is_macos && modifiers.logo() && canonical == Some(CanonicalKey::KeyC))
            || (modifiers.control() && modifiers.shift() && canonical == Some(CanonicalKey::KeyC))
        {
            return Task::done(Message::TerminalCopySelection(target));
        }
        if (is_macos && modifiers.logo() && canonical == Some(CanonicalKey::KeyV))
            || (modifiers.control() && modifiers.shift() && canonical == Some(CanonicalKey::KeyV))
        {
            return Task::done(Message::TerminalPasteClipboard(target));
        }
        if (is_macos && modifiers.logo()) || (!is_macos && modifiers.control() && modifiers.shift())
        {
            if canonical == Some(CanonicalKey::Equal) {
                return Task::done(Message::TerminalZoom { target, delta: 1.0 });
            }
            if canonical == Some(CanonicalKey::Minus) {
                return Task::done(Message::TerminalZoom {
                    target,
                    delta: -1.0,
                });
            }
        }

        if let Some(panel) = self.terminal_panel_mut(target)
            && let Some(tab) = panel.active_mut()
        {
            // While IME is actively composing preedit text, do not send raw pinyin/kana keys
            if !tab.ime_preedit.is_empty() && !modifiers.control() && !modifiers.alt() {
                return Task::none();
            }
            let app_cursor = tab.app_cursor_mode();
            if let Some(bytes) = encode_terminal_key(
                &key,
                physical_key,
                modifiers,
                text.as_deref(),
                app_cursor,
            ) {
                tab.send_bytes(bytes);
            }
        }
        Task::none()
    }

    fn spawn_reconnect_task(&self, window_id: window::Id, req: ConnectRequest) -> Task<Message> {
        let transport = self.transport.clone();
        let identity = self.identity.clone();
        Task::perform(
            async move {
                ClientSessionHandle::connect(&transport, &identity, req)
                    .await
                    .map(|handle| ConnectedSessionPayload { handle })
                    .map_err(|e| e.to_string())
            },
            move |result| Message::SessionReconnectFinished { window_id, result },
        )
    }

    fn sync_subscribed_displays_for_host(&self, window_id: window::Id) {
        let Some(WindowKind::Session(s)) = self.windows.get(&window_id) else {
            return;
        };
        self.sync_subscribed_displays_by_host_id(&s.handle.host_device_id, &s.handle);
    }

    fn sync_subscribed_displays_by_host_id(
        &self,
        host_id: &DeviceId,
        handle: &ClientSessionHandle,
    ) {
        let mut ids: Vec<u32> = Vec::new();
        for kind in self.windows.values() {
            if let WindowKind::Session(s) = kind
                && s.handle.host_device_id == *host_id
                && !ids.contains(&s.active_display_id)
            {
                ids.push(s.active_display_id);
            }
        }
        handle.subscribe_displays(ids);
    }

    fn query_all_saved_presence(&mut self) {
        self.last_presence_poll = Instant::now();
        let mut ids: Vec<DeviceId> = self
            .config
            .address_book
            .iter()
            .filter_map(|e| e.device_id.clone())
            .collect();
        for td in &self.config.trusted_devices {
            if !ids.contains(&td.device_id) {
                ids.push(td.device_id.clone());
            }
        }
        if !ids.is_empty() {
            self.transport.query_wan_presence(&ids);
        }
    }

    pub fn peer_online_state(&self, device_id: Option<&DeviceId>, addr: &str) -> PeerOnlineState {
        let on_lan = self.discovered_peers.iter().any(|p| {
            (device_id.is_some() && device_id == Some(&p.device_id))
                || (!addr.is_empty() && p.addr.to_string() == addr)
        });
        if on_lan {
            return PeerOnlineState::LanOnline;
        }
        if let Some(id) = device_id
            && let Some(&online) = self.wan_presence.get(id)
        {
            return if online {
                PeerOnlineState::WanOnline
            } else {
                PeerOnlineState::Offline
            };
        }
        if self.wan_status == WanSignalingStatus::Connected && device_id.is_some() {
            PeerOnlineState::Offline
        } else {
            PeerOnlineState::Unknown
        }
    }

    fn confirm_file_dialog(&mut self, window_id: window::Id) -> Task<Message> {
        let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let Some(dialog) = f.dialog.take() else {
            return Task::none();
        };

        match dialog {
            FileActionDialog::CreateDir { is_remote, name } => {
                let trimmed = name.trim();
                if trimmed.is_empty() || trimmed.contains(['/', '\\']) {
                    let err = "目录名不能为空且不能包含路径分隔符".to_string();
                    if is_remote {
                        f.remote_error = Some(err);
                    } else {
                        f.local_error = Some(err);
                    }
                    return Task::none();
                }
                if is_remote {
                    if f.remote_dir.is_empty() {
                        return Task::none();
                    }
                    let target = join_remote_path(&f.remote_dir, trimmed);
                    let handle = f.handle.clone();
                    Task::perform(
                        async move {
                            match handle
                                .file_control(FileControlRequest::CreateDir { path: target })
                                .await
                            {
                                Ok(FileControlResponse::Ok) => Ok(()),
                                Ok(FileControlResponse::Error(e)) => Err(e),
                                Ok(_) => Err("远端返回了意外响应".into()),
                                Err(e) => Err(e.to_string()),
                            }
                        },
                        move |result| Message::FilesRemoteMutated { window_id, result },
                    )
                } else {
                    let target = f.local_dir.join(trimmed);
                    match std::fs::create_dir_all(&target) {
                        Ok(()) => {
                            f.local_entries = list_dir(&f.local_dir).unwrap_or_default();
                            f.local_error = None;
                        }
                        Err(e) => {
                            f.local_error = Some(format!("新建目录失败: {e}"));
                        }
                    }
                    Task::none()
                }
            }
            FileActionDialog::Rename {
                is_remote,
                original_path,
                new_name,
            } => {
                let trimmed = new_name.trim();
                if trimmed.is_empty() || trimmed.contains(['/', '\\']) {
                    let err = "新名称不能为空且不能包含路径分隔符".to_string();
                    if is_remote {
                        f.remote_error = Some(err);
                    } else {
                        f.local_error = Some(err);
                    }
                    return Task::none();
                }
                if is_remote {
                    let target = join_remote_path(&f.remote_dir, trimmed);
                    let handle = f.handle.clone();
                    Task::perform(
                        async move {
                            match handle
                                .file_control(FileControlRequest::Rename {
                                    from: original_path,
                                    to: target,
                                })
                                .await
                            {
                                Ok(FileControlResponse::Ok) => Ok(()),
                                Ok(FileControlResponse::Error(e)) => Err(e),
                                Ok(_) => Err("远端返回了意外响应".into()),
                                Err(e) => Err(e.to_string()),
                            }
                        },
                        move |result| Message::FilesRemoteMutated { window_id, result },
                    )
                } else {
                    let src = PathBuf::from(&original_path);
                    let dst = f.local_dir.join(trimmed);
                    if dst.exists() {
                        f.local_error = Some("目标名称已存在".into());
                    } else {
                        match std::fs::rename(&src, &dst) {
                            Ok(()) => {
                                f.selected_local.clear();
                                f.local_entries = list_dir(&f.local_dir).unwrap_or_default();
                                f.local_error = None;
                            }
                            Err(e) => {
                                f.local_error = Some(format!("重命名失败: {e}"));
                            }
                        }
                    }
                    Task::none()
                }
            }
            FileActionDialog::ConfirmDelete { is_remote, targets } => {
                if is_remote {
                    let handle = f.handle.clone();
                    Task::perform(
                        async move {
                            let mut errors = Vec::new();
                            for (path, name, is_dir) in targets {
                                match handle
                                    .file_control(FileControlRequest::Delete {
                                        path,
                                        recursive: is_dir,
                                    })
                                    .await
                                {
                                    Ok(FileControlResponse::Ok) => {}
                                    Ok(FileControlResponse::Error(e)) => {
                                        errors.push(format!("{name}: {e}"));
                                    }
                                    Ok(_) => errors.push(format!("{name}: 意外响应")),
                                    Err(e) => errors.push(format!("{name}: {e}")),
                                }
                            }
                            if errors.is_empty() {
                                Ok(())
                            } else {
                                Err(errors.join("; "))
                            }
                        },
                        move |result| Message::FilesRemoteMutated { window_id, result },
                    )
                } else {
                    let mut errors = Vec::new();
                    for (path, name, is_dir) in targets {
                        let p = PathBuf::from(&path);
                        let res = if is_dir {
                            std::fs::remove_dir_all(&p)
                        } else {
                            std::fs::remove_file(&p)
                        };
                        if let Err(e) = res {
                            errors.push(format!("{name}: {e}"));
                        }
                    }
                    f.selected_local.clear();
                    f.local_entries = list_dir(&f.local_dir).unwrap_or_default();
                    f.local_error = if errors.is_empty() {
                        None
                    } else {
                        Some(errors.join("; "))
                    };
                    Task::none()
                }
            }
        }
    }

    fn enqueue_local_upload_path(
        &mut self,
        window_id: window::Id,
        local_path: PathBuf,
    ) -> Task<Message> {
        let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        if f.remote_dir.is_empty() || !local_path.exists() {
            return Task::none();
        }

        let root_name = local_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "upload".into());
        let remote_base = join_remote_path(&f.remote_dir, &root_name);

        if local_path.is_file() {
            let tid = f.handle.next_transfer_id();
            let cancel = Arc::new(AtomicBool::new(false));
            f.cancel_flags.insert(tid, cancel.clone());
            let size = std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
            f.transfers.insert(
                0,
                TransferProgress {
                    transfer_id: tid,
                    direction: TransferDirection::Upload,
                    file_name: root_name.clone(),
                    bytes_done: 0,
                    total_bytes: size,
                    speed_bytes_per_sec: 0,
                    status: entangle_files::TransferStatus::Running,
                },
            );

            let handle = f.handle.clone();
            let ui_tx = self.transfer_progress_tx.clone();
            tokio::spawn(async move {
                let (ptx, mut prx) = mpsc::channel(32);
                let forward_tx = ui_tx.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(p) = prx.recv().await {
                        let _ = forward_tx.send((window_id, p)).await;
                    }
                });
                if let Err(e) = handle
                    .upload_file(tid, local_path, remote_base, cancel, Some(ptx))
                    .await
                {
                    tracing::warn!("upload failed: {e}");
                    let _ = ui_tx
                        .send((
                            window_id,
                            TransferProgress {
                                transfer_id: tid,
                                direction: TransferDirection::Upload,
                                file_name: root_name,
                                bytes_done: 0,
                                total_bytes: size,
                                speed_bytes_per_sec: 0,
                                status: entangle_files::TransferStatus::Failed(e.to_string()),
                            },
                        ))
                        .await;
                }
                let _ = fwd.await;
            });
            return Task::none();
        }

        // Recursive directory upload
        let (rel_dirs, files) = match collect_local_files_recursive(&local_path) {
            Ok(pair) => pair,
            Err(e) => {
                f.local_error = Some(format!("扫描本地目录失败: {e}"));
                return Task::none();
            }
        };

        let mut queue_items = Vec::with_capacity(files.len());
        for (abs_path, rel_posix, size) in files {
            let tid = f.handle.next_transfer_id();
            let cancel = Arc::new(AtomicBool::new(false));
            f.cancel_flags.insert(tid, cancel.clone());
            let display_name = format!("{root_name}/{rel_posix}");
            let remote_path = join_remote_rel(&remote_base, &rel_posix);
            f.transfers.insert(
                0,
                TransferProgress {
                    transfer_id: tid,
                    direction: TransferDirection::Upload,
                    file_name: display_name.clone(),
                    bytes_done: 0,
                    total_bytes: size,
                    speed_bytes_per_sec: 0,
                    status: entangle_files::TransferStatus::Running,
                },
            );
            queue_items.push((tid, abs_path, remote_path, display_name, size, cancel));
        }

        let handle = f.handle.clone();
        let ui_tx = self.transfer_progress_tx.clone();
        tokio::spawn(async move {
            let _ = handle
                .file_control(FileControlRequest::CreateDir {
                    path: remote_base.clone(),
                })
                .await;
            for rel_dir in rel_dirs {
                let target_dir = join_remote_rel(&remote_base, &rel_dir);
                let _ = handle
                    .file_control(FileControlRequest::CreateDir { path: target_dir })
                    .await;
            }
            for (tid, abs_path, remote_path, display_name, size, cancel) in queue_items {
                if cancel.load(Ordering::Relaxed) {
                    let _ = ui_tx
                        .send((
                            window_id,
                            TransferProgress {
                                transfer_id: tid,
                                direction: TransferDirection::Upload,
                                file_name: display_name,
                                bytes_done: 0,
                                total_bytes: size,
                                speed_bytes_per_sec: 0,
                                status: entangle_files::TransferStatus::Cancelled,
                            },
                        ))
                        .await;
                    continue;
                }
                let (ptx, mut prx) = mpsc::channel::<TransferProgress>(32);
                let forward_tx = ui_tx.clone();
                let label = display_name.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(mut p) = prx.recv().await {
                        p.file_name = label.clone();
                        let _ = forward_tx.send((window_id, p)).await;
                    }
                });
                if let Err(e) = handle
                    .upload_file(tid, abs_path, remote_path, cancel, Some(ptx))
                    .await
                {
                    tracing::warn!("recursive upload failed for {display_name}: {e}");
                    let _ = ui_tx
                        .send((
                            window_id,
                            TransferProgress {
                                transfer_id: tid,
                                direction: TransferDirection::Upload,
                                file_name: display_name,
                                bytes_done: 0,
                                total_bytes: size,
                                speed_bytes_per_sec: 0,
                                status: entangle_files::TransferStatus::Failed(e.to_string()),
                            },
                        ))
                        .await;
                }
                let _ = fwd.await;
            }
        });
        Task::none()
    }

    fn enqueue_remote_download_entry(
        &mut self,
        window_id: window::Id,
        remote_entry: FileEntry,
    ) -> Task<Message> {
        let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let local_dest = f.local_dir.join(&remote_entry.name);

        if remote_entry.is_dir {
            let handle = f.handle.clone();
            let remote_path = remote_entry.path;
            return Task::perform(
                async move {
                    handle
                        .collect_remote_files_recursive(&remote_path)
                        .await
                        .unwrap_or_default()
                },
                move |(rel_dirs, files)| Message::FilesDownloadDirPrepared {
                    window_id,
                    local_base: local_dest,
                    rel_dirs,
                    files,
                },
            );
        }

        let transfer_id = f.handle.next_transfer_id();
        let cancel = Arc::new(AtomicBool::new(false));
        f.cancel_flags.insert(transfer_id, cancel.clone());
        let size = remote_entry.size;
        let file_name = remote_entry.name.clone();
        f.transfers.insert(
            0,
            TransferProgress {
                transfer_id,
                direction: TransferDirection::Download,
                file_name: file_name.clone(),
                bytes_done: 0,
                total_bytes: size,
                speed_bytes_per_sec: 0,
                status: entangle_files::TransferStatus::Running,
            },
        );

        let handle = f.handle.clone();
        let ui_tx = self.transfer_progress_tx.clone();
        tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::channel(32);
            let forward_tx = ui_tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(p) = prx.recv().await {
                    let _ = forward_tx.send((window_id, p)).await;
                }
            });
            if let Err(e) = handle
                .download_file(transfer_id, remote_entry.path, &local_dest, cancel, Some(ptx))
                .await
            {
                tracing::warn!("download failed: {e}");
                let _ = ui_tx
                    .send((
                        window_id,
                        TransferProgress {
                            transfer_id,
                            direction: TransferDirection::Download,
                            file_name,
                            bytes_done: 0,
                            total_bytes: size,
                            speed_bytes_per_sec: 0,
                            status: entangle_files::TransferStatus::Failed(e.to_string()),
                        },
                    ))
                    .await;
            }
            let _ = fwd.await;
        });
        Task::none()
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

    fn refresh_remote_path_dropdown(
        &mut self,
        window_id: window::Id,
        browse_children_if_exact: bool,
        auto_tab: bool,
    ) -> Task<Message> {
        let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let is_win = f.handle.host_os == OsKind::Windows;
        let Some(split) = split_path_for_completion(
            &f.remote_path_input,
            is_win,
            browse_children_if_exact,
        ) else {
            f.remote_path_dropdown.close();
            return Task::none();
        };

        // Fast path 1: current remote_dir already loaded
        if !f.remote_dir.is_empty() && same_dir_key(&f.remote_dir, &split.query_dir, is_win) {
            f.remote_path_dropdown.open = true;
            let entries = f.remote_entries.clone();
            f.remote_path_dropdown.update_from_entries(&split, &entries);
            return Task::none();
        }

        // Fast path 2: cached parent directory matches
        if let Some((cached_dir, cached_entries)) = f.remote_path_dropdown.cached_dir.clone()
            && same_dir_key(&cached_dir, &split.query_dir, is_win)
        {
            f.remote_path_dropdown.open = true;
            f.remote_path_dropdown
                .update_from_entries(&split, &cached_entries);
            return Task::none();
        }

        // Async remote ListDir lookup
        f.remote_path_dropdown.open = true;
        f.remote_path_dropdown.loading = true;
        f.remote_path_dropdown.query_dir = split.query_dir.clone();
        f.remote_path_dropdown.display_parent = split.display_parent.clone();
        f.remote_path_dropdown.prefix = split.prefix.clone();
        f.remote_path_dropdown.sep = split.sep;
        f.remote_path_dropdown.suggestions.clear();
        f.remote_path_dropdown.highlighted = None;
        f.remote_path_dropdown.keyboard_selected = false;
        f.remote_path_dropdown.request_seq =
            f.remote_path_dropdown.request_seq.wrapping_add(1).max(1);

        let request_seq = f.remote_path_dropdown.request_seq;
        let query_dir = split.query_dir;
        let target = query_dir.clone();
        let handle = f.handle.clone();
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
            move |result| Message::FilesRemoteCompletionLoaded {
                window_id,
                request_seq,
                query_dir,
                result,
                auto_tab,
            },
        )
    }

    fn handle_files_path_tab(&mut self, window_id: window::Id, side: PathBarSide) -> Task<Message> {
        match side {
            PathBarSide::Local => {
                let focus_id =
                    if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                        f.remote_path_dropdown.close();
                        if !f.local_path_dropdown.open {
                            let exact_dir = expand_local_path(f.local_path_input.trim()).is_dir();
                            refresh_local_path_dropdown(f, exact_dir);
                        }
                        let outcome = compute_tab_completion(
                            &f.local_path_dropdown.suggestions,
                            &f.local_path_dropdown.display_parent,
                            &f.local_path_dropdown.prefix,
                            f.local_path_dropdown.highlighted,
                            f.local_path_dropdown.keyboard_selected,
                        );
                        match outcome {
                            TabCompletionOutcome::CompletedDir { input_path, .. }
                            | TabCompletionOutcome::ExtendedPrefix { input_path } => {
                                f.local_path_input = input_path;
                                refresh_local_path_dropdown(f, false);
                            }
                            TabCompletionOutcome::NoMatch => {}
                        }
                        Some(f.local_path_input_id.clone())
                    } else {
                        None
                    };
                if let Some(id) = focus_id {
                    return Task::batch([
                        widget::operation::focus(id.clone()),
                        widget::operation::move_cursor_to_end(id),
                    ]);
                }
                Task::none()
            }
            PathBarSide::Remote => {
                let (needs_fetch, browse_exact, focus_id) =
                    if let Some(WindowKind::Files(f)) = self.windows.get_mut(&window_id) {
                        f.local_path_dropdown.close();
                        let is_win = f.handle.host_os == OsKind::Windows;
                        let trimmed = f.remote_path_input.trim().trim_end_matches(['/', '\\']);
                        let cur_dir = f.remote_dir.trim_end_matches(['/', '\\']);
                        let exact = !f.remote_path_dropdown.open
                            && !trimmed.is_empty()
                            && trimmed == cur_dir;
                        let split = split_path_for_completion(&f.remote_path_input, is_win, exact);
                        let ready = split.as_ref().is_some_and(|sp| {
                            !f.remote_path_dropdown.loading
                                && f.remote_path_dropdown.open
                                && same_dir_key(
                                    &f.remote_path_dropdown.query_dir,
                                    &sp.query_dir,
                                    is_win,
                                )
                        });
                        (!ready, exact, Some(f.remote_path_input_id.clone()))
                    } else {
                        return Task::none();
                    };

                if needs_fetch {
                    let fetch = self.refresh_remote_path_dropdown(window_id, browse_exact, true);
                    let still_loading = matches!(
                        self.windows.get(&window_id),
                        Some(WindowKind::Files(f)) if f.remote_path_dropdown.loading
                    );
                    if still_loading {
                        if let Some(id) = focus_id {
                            return Task::batch([
                                fetch,
                                widget::operation::focus(id.clone()),
                                widget::operation::move_cursor_to_end(id),
                            ]);
                        }
                        return fetch;
                    }
                }

                let updated_input = if let Some(WindowKind::Files(f)) =
                    self.windows.get_mut(&window_id)
                {
                    let outcome = compute_tab_completion(
                        &f.remote_path_dropdown.suggestions,
                        &f.remote_path_dropdown.display_parent,
                        &f.remote_path_dropdown.prefix,
                        f.remote_path_dropdown.highlighted,
                        f.remote_path_dropdown.keyboard_selected,
                    );
                    match outcome {
                        TabCompletionOutcome::CompletedDir { input_path, .. }
                        | TabCompletionOutcome::ExtendedPrefix { input_path } => {
                            f.remote_path_input = input_path;
                            true
                        }
                        TabCompletionOutcome::NoMatch => false,
                    }
                } else {
                    false
                };

                let mut tasks: Vec<Task<Message>> = Vec::new();
                if updated_input {
                    tasks.push(self.refresh_remote_path_dropdown(window_id, false, false));
                }
                if let Some(id) = focus_id {
                    tasks.push(widget::operation::focus(id.clone()));
                    tasks.push(widget::operation::move_cursor_to_end(id));
                }
                Task::batch(tasks)
            }
        }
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

struct CursorWatchSubscription {
    session_key: u64,
    rx: tokio::sync::watch::Receiver<(bool, entangle_proto::CursorShape)>,
}

impl Hash for CursorWatchSubscription {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0xC050u64.hash(state);
        self.session_key.hash(state);
    }
}

fn build_cursor_watch_stream(
    sub: &CursorWatchSubscription,
) -> impl iced::futures::Stream<Item = Message> + use<> {
    let rx = sub.rx.clone();
    iced::futures::stream::unfold(rx, |mut rx| async move {
        rx.changed().await.ok()?;
        let _ = *rx.borrow_and_update();
        Some((Message::CursorShapeChanged, rx))
    })
}

struct HostEventWatchSubscription {
    host: HostServiceHandle,
}

impl Hash for HostEventWatchSubscription {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0x484F_5354u64.hash(state);
    }
}

fn build_host_event_watch_stream(
    sub: &HostEventWatchSubscription,
) -> impl iced::futures::Stream<Item = Message> + use<> {
    let rx = sub.host.subscribe();
    iced::futures::stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                Some((Message::HostEventsReady, rx))
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
        }
    })
}

struct ChatWatchSubscription {
    session_key: u64,
    session_uid: u64,
    rx: tokio::sync::watch::Receiver<u64>,
}

impl Hash for ChatWatchSubscription {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0xC4A7u64.hash(state);
        self.session_key.hash(state);
    }
}

fn build_chat_watch_stream(
    sub: &ChatWatchSubscription,
) -> impl iced::futures::Stream<Item = Message> + use<> {
    let rx = sub.rx.clone();
    let uid = sub.session_uid;
    iced::futures::stream::unfold(rx, move |mut rx| async move {
        rx.changed().await.ok()?;
        let _ = *rx.borrow_and_update();
        Some((Message::SessionChatReady(uid), rx))
    })
}

struct TerminalWatchSubscription {
    tab_id: u64,
    rx: tokio::sync::watch::Receiver<u64>,
}

impl Hash for TerminalWatchSubscription {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0x7E51u64.hash(state);
        self.tab_id.hash(state);
    }
}

fn build_terminal_watch_stream(
    sub: &TerminalWatchSubscription,
) -> impl iced::futures::Stream<Item = Message> + use<> {
    let tab_id = sub.tab_id;
    let rx = sub.rx.clone();
    iced::futures::stream::unfold(rx, move |mut rx| async move {
        rx.changed().await.ok()?;
        let _ = *rx.borrow_and_update();
        Some((Message::TerminalOutputReady(tab_id), rx))
    })
}

fn spawn_open_terminal_task(
    target: TerminalTarget,
    handle: ClientSessionHandle,
    tab_id: u64,
    cols: u16,
    rows: u16,
    cwd: Option<String>,
) -> Task<Message> {
    Task::perform(
        async move {
            handle
                .open_terminal(cols, rows, None, cwd)
                .await
                .map(|(stream, ev_rx)| OpenedTerminalPayload {
                    stream,
                    events: Arc::new(Mutex::new(Some(ev_rx))),
                })
                .map_err(|e| e.to_string())
        },
        move |result| Message::TerminalStreamReady {
            target,
            tab_id,
            result,
        },
    )
}

fn build_exit_signal_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::futures::stream::unfold(false, |fired| async move {
        if fired {
            return None;
        }
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        Some((Message::AppQuitRequested, true))
    })
}

impl Drop for EntangleApp {
    fn drop(&mut self) {
        if let Some(disc) = self.discovery.take() {
            disc.shutdown();
        }
    }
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

fn digit_key_index(key: CanonicalKey) -> Option<usize> {
    match key {
        CanonicalKey::Digit1 => Some(0),
        CanonicalKey::Digit2 => Some(1),
        CanonicalKey::Digit3 => Some(2),
        CanonicalKey::Digit4 => Some(3),
        CanonicalKey::Digit5 => Some(4),
        CanonicalKey::Digit6 => Some(5),
        CanonicalKey::Digit7 => Some(6),
        CanonicalKey::Digit8 => Some(7),
        CanonicalKey::Digit9 => Some(8),
        _ => None,
    }
}

fn sanitize_filename_part(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "remote".into()
    } else {
        trimmed.chars().take(32).collect()
    }
}

fn unix_timestamp_label() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn default_screenshot_path(host_name: &str) -> PathBuf {
    let base = directories::UserDirs::new()
        .and_then(|u| {
            u.picture_dir()
                .or_else(|| u.download_dir())
                .or_else(|| u.desktop_dir())
                .map(|p| p.to_path_buf())
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Computer Entangle").join(format!(
        "screenshot-{}-{}.png",
        sanitize_filename_part(host_name),
        unix_timestamp_label()
    ))
}

fn default_recording_path(host_name: &str) -> PathBuf {
    let base = directories::UserDirs::new()
        .and_then(|u| {
            u.video_dir()
                .or_else(|| u.download_dir())
                .or_else(|| u.desktop_dir())
                .map(|p| p.to_path_buf())
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Computer Entangle").join(format!(
        "recording-{}-{}.mp4",
        sanitize_filename_part(host_name),
        unix_timestamp_label()
    ))
}

fn save_screenshot_and_copy(
    frame: &entangle_media::DecodedFrame,
    host_name: &str,
) -> Result<(PathBuf, bool), String> {
    let rgba = frame.to_rgba8();
    let path = default_screenshot_path(host_name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建截图目录失败: {e}"))?;
    }
    image::save_buffer_with_format(
        &path,
        &rgba,
        frame.width,
        frame.height,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|e| format!("保存 PNG 失败: {e}"))?;

    let copied = arboard::Clipboard::new()
        .and_then(|mut cb| {
            cb.set_image(arboard::ImageData {
                width: frame.width as usize,
                height: frame.height as usize,
                bytes: std::borrow::Cow::Owned(rgba),
            })
        })
        .is_ok();

    Ok((path, copied))
}

fn is_modifier_key(key: CanonicalKey) -> bool {
    matches!(
        key,
        CanonicalKey::ShiftLeft
            | CanonicalKey::ShiftRight
            | CanonicalKey::ControlLeft
            | CanonicalKey::ControlRight
            | CanonicalKey::AltLeft
            | CanonicalKey::AltRight
            | CanonicalKey::MetaLeft
            | CanonicalKey::MetaRight
            | CanonicalKey::CapsLock
    )
}

async fn upload_local_path_to_remote_dir(
    handle: ClientSessionHandle,
    local_path: PathBuf,
    remote_parent_dir: String,
    _progress_tx: Option<mpsc::Sender<TransferProgress>>,
) {
    let root_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "uploaded.bin".into());
    let remote_base = join_remote_path(&remote_parent_dir, &root_name);

    if local_path.is_file() {
        let tid = handle.next_transfer_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let _ = handle
            .upload_file(tid, local_path, remote_base, cancel, None)
            .await;
        return;
    }

    if let Ok((rel_dirs, files)) = collect_local_files_recursive(&local_path) {
        let _ = handle
            .file_control(FileControlRequest::CreateDir {
                path: remote_base.clone(),
            })
            .await;
        for rel_dir in rel_dirs {
            let target = join_remote_rel(&remote_base, &rel_dir);
            let _ = handle
                .file_control(FileControlRequest::CreateDir { path: target })
                .await;
        }
        for (abs_path, rel_posix, _size) in files {
            let tid = handle.next_transfer_id();
            let cancel = Arc::new(AtomicBool::new(false));
            let remote_path = join_remote_rel(&remote_base, &rel_posix);
            if let Err(e) = handle
                .upload_file(tid, abs_path, remote_path, cancel, None)
                .await
            {
                tracing::warn!("dropped folder upload failed for {rel_posix}: {e}");
            }
        }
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

fn join_remote_rel(base: &str, rel_posix: &str) -> String {
    let sep = if base.contains('\\') { '\\' } else { '/' };
    let converted = if sep == '\\' {
        rel_posix.replace('/', "\\")
    } else {
        rel_posix.to_string()
    };
    join_remote_path(base, &converted)
}

fn join_local_rel(base: &std::path::Path, rel_posix: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in rel_posix.split('/') {
        if !seg.is_empty() && seg != "." && seg != ".." {
            out.push(seg);
        }
    }
    out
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

fn same_dir_key(a: &str, b: &str, case_insensitive: bool) -> bool {
    let norm = |s: &str| {
        let t = s.trim();
        if t == "/" || t == "\\" {
            t.to_string()
        } else {
            let stripped = t.trim_end_matches(['/', '\\']);
            if stripped.ends_with(':') {
                format!("{stripped}\\")
            } else {
                stripped.to_string()
            }
        }
    };
    let na = norm(a);
    let nb = norm(b);
    if case_insensitive {
        na.eq_ignore_ascii_case(&nb)
    } else {
        na == nb
    }
}

fn refresh_local_path_dropdown(f: &mut FilesWindowState, browse_children_if_exact: bool) {
    let Some(split) =
        split_path_for_completion(&f.local_path_input, cfg!(windows), browse_children_if_exact)
    else {
        f.local_path_dropdown.close();
        return;
    };

    let target = expand_local_path(&split.query_dir);
    let target_str = target.to_string_lossy().into_owned();

    let entries = if same_dir_key(
        &f.local_dir.to_string_lossy(),
        &target_str,
        cfg!(windows),
    ) {
        Some(f.local_entries.clone())
    } else if let Some((cached_dir, cached_entries)) = &f.local_path_dropdown.cached_dir
        && same_dir_key(cached_dir, &target_str, cfg!(windows))
    {
        Some(cached_entries.clone())
    } else {
        match list_dir(&target) {
            Ok(list) => {
                f.local_path_dropdown.cached_dir = Some((target_str, list.clone()));
                Some(list)
            }
            Err(_) => None,
        }
    };

    f.local_path_dropdown.open = true;
    if let Some(entries) = entries {
        f.local_path_dropdown.update_from_entries(&split, &entries);
    } else {
        f.local_path_dropdown.query_dir = split.query_dir;
        f.local_path_dropdown.display_parent = split.display_parent;
        f.local_path_dropdown.prefix = split.prefix;
        f.local_path_dropdown.sep = split.sep;
        f.local_path_dropdown.loading = false;
        f.local_path_dropdown.suggestions.clear();
        f.local_path_dropdown.highlighted = None;
        f.local_path_dropdown.keyboard_selected = false;
    }
}

fn expand_local_path(raw: &str) -> PathBuf {
    if raw == "~" {
        return default_home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return default_home_dir().join(rest);
    }
    PathBuf::from(raw)
}

fn toggle_permission_kind(perms: &mut SessionPermissions, kind: PermissionKind) {
    match kind {
        PermissionKind::Input => perms.allow_input = !perms.allow_input,
        PermissionKind::FileTransfer => perms.allow_file_transfer = !perms.allow_file_transfer,
        PermissionKind::Clipboard => perms.allow_clipboard = !perms.allow_clipboard,
        PermissionKind::Audio => perms.allow_audio = !perms.allow_audio,
        PermissionKind::Terminal => perms.allow_terminal = !perms.allow_terminal,
    }
}

fn parse_stun_input(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn resolve_effective_max_fps(user_cap: Option<u8>, monitor_hz: u8) -> u8 {
    let mon = monitor_hz.clamp(60, 120);
    match user_cap {
        Some(cap) => cap.clamp(5, 120).min(mon),
        None => mon,
    }
}

#[cfg(test)]
mod max_fps_tests {
    use super::resolve_effective_max_fps;

    #[test]
    fn user_fps_cap_is_never_overridden_by_high_refresh_monitor_probe() {
        assert_eq!(resolve_effective_max_fps(None, 60), 60);
        assert_eq!(resolve_effective_max_fps(None, 120), 120);
        assert_eq!(resolve_effective_max_fps(Some(60), 120), 60);
        assert_eq!(resolve_effective_max_fps(Some(30), 120), 30);
        assert_eq!(resolve_effective_max_fps(Some(20), 90), 20);
        assert_eq!(resolve_effective_max_fps(Some(15), 120), 15);
        assert_eq!(resolve_effective_max_fps(Some(120), 60), 60);
    }
}
