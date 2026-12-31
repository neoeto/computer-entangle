use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use entangle_core::{ClientSessionHandle, TerminalEvent, TerminalStreamHandle};
use entangle_identity::{
    ControlGlowColor, ControlGlowIntensity, ControlGlowStyle, DeviceId, RecentPeer, ThemeMode,
    TrustedDevice,
};
use entangle_proto::{
    ChromaMode, FileEntry, InputEvent, KeyMapMode, NormalizedPoint, QualityPreset,
    ResolutionAdaptMode, SpecialCombo, VideoCodecKind,
};
use entangle_transport::DiscoveredPeer;
use iced::{Event, window};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::annotation::AnnotationTool;
use crate::native_gestures::{NativeGestureEvent, SideButtonMode};
use crate::renderer::pipeline::ViewScaleMode;
use crate::tray::TrayAction;
use crate::ui::terminal::{TerminalCellPos, TerminalTarget};
use crate::updater::ReleaseUpdateInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectIntent {
    /// Full remote desktop control session.
    Desktop,
    /// Headless file-transfer-only direct connection (skips screen capture & video encoding).
    FilesOnly,
    /// Headless lightweight remote terminal direct connection (skips screen capture & video encoding).
    TerminalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeTab {
    AddressBook,
    LanDiscovery,
    Recent,
    Trusted,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionToolbarMenu {
    Display,
    Input,
    Audio,
    Tools,
    Telemetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    Input,
    FileTransfer,
    Clipboard,
    Audio,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditFilter {
    All,
    Session,
    File,
    Security,
}

#[derive(Debug, Clone)]
pub enum Message {
    NoOp,
    // Window lifecycle
    MainWindowOpened(window::Id),
    SessionWindowOpened {
        window_id: window::Id,
        session_key: u64,
    },
    SessionWindowGeometry {
        window_id: window::Id,
        size: Option<iced::Size>,
        scale_factor: Option<f32>,
    },
    SessionWindowRefreshRate {
        window_id: window::Id,
        session_key: u64,
        max_fps: u8,
    },
    FilesWindowOpened {
        window_id: window::Id,
        session_key: u64,
    },
    TerminalWindowOpened {
        window_id: window::Id,
        session_key: u64,
    },
    HostChatWindowOpened(window::Id),
    WindowClosed(window::Id),
    SystemEvent(window::Id, Event),
    SystemThemeChanged(iced::theme::Mode),

    // Background polling / ticks
    Tick,
    AnnotationTick,
    RadarAnimFrame(Instant),
    AppQuitRequested,
    VideoFrameReady(u64),
    TerminalOutputReady(u64),
    SessionChatReady(u64),
    CursorShapeChanged,
    TrayActionReceived(TrayAction),

    // Home / Dashboard controls
    SelectHomeTab(HomeTab),
    LanRefreshDiscovery,
    ToggleHostEnabled(bool),
    ToggleShowPin,
    RotatePin,
    CopyText {
        value: String,
        tag: &'static str,
        label: &'static str,
    },
    DismissStatusBanner,
    DismissConnectError,
    KickActiveController,
    RespondApproval { request_id: u64, allow: bool },
    RespondApprovalViewOnly(u64),
    ToggleApprovalPermission(PermissionKind),
    ToggleTrustedDevicePermission {
        device_id: DeviceId,
        kind: PermissionKind,
    },
    RefreshPermissions,
    OpenScreenRecordingSettings,
    OpenAccessibilitySettings,

    // Outbound connection form
    ConnectAddrChanged(String),
    ConnectPinChanged(String),
    ToggleRememberTrust(bool),
    SelectDiscoveredPeer(DiscoveredPeer),
    LanQuickConnect {
        peer: DiscoveredPeer,
        intent: ConnectIntent,
    },
    SelectRecentAddr(String),
    ConnectSubmitted,
    ConnectWithIntent(ConnectIntent),
    ConnectFinished {
        target_addr: String,
        intent: ConnectIntent,
        result: Result<ConnectedSessionPayload, String>,
    },

    // Active Remote Desktop Session controls
    SessionInput(window::Id, InputEvent),
    SessionNativeGesture(NativeGestureEvent),
    SessionNativeHookAttached(window::Id, bool),
    SessionToggleToolbarMenu(window::Id, SessionToolbarMenu),
    SessionCloseToolbarMenu(window::Id),
    SessionSelectDisplay(window::Id, u32),
    SessionPopOutDisplay(window::Id, u32),
    SessionToggleExclusiveVirtualDisplay(window::Id),
    SessionSetQuality(window::Id, QualityPreset),
    SessionSetMaxFpsCap(window::Id, Option<u8>),
    SessionSetScaleMode(window::Id, ViewScaleMode),
    SessionSetPan(window::Id, (f32, f32)),
    SessionSetAdaptMode(window::Id, ResolutionAdaptMode),
    SessionToggleSharpen(window::Id),
    SessionSetChromaMode(window::Id, ChromaMode),
    SessionToggleFullscreen(window::Id),
    SessionToggleAudioMute(window::Id),
    SessionAudioVolume(window::Id, f32),
    SessionToggleClipboard(window::Id),
    SessionSetKeyMapMode(window::Id, KeyMapMode),
    SessionSetImePassthrough(window::Id, bool),
    SessionSetTrackpadGestures(window::Id, bool),
    SessionSetSideButtonMode(window::Id, SideButtonMode),
    SessionToggleViewOnly(window::Id),
    SessionTogglePrivacyMode(window::Id),
    SessionTakeScreenshot(window::Id),
    SessionToggleRecording(window::Id),
    SessionImePreedit(window::Id, String),
    SessionImeCommit(window::Id, String),
    SessionImeClosed(window::Id),
    SessionSendSpecial(window::Id, SpecialCombo),
    SessionToggleToolbar(window::Id),
    SessionOpenFileManager(window::Id),
    SessionToggleTerminalDrawer(window::Id),
    SessionPopOutTerminal(window::Id),

    // Remote technical support: Screen Annotation Brush & Quick Chat / Link Bubbles
    SessionToggleAnnotationMode(window::Id),
    SessionSetAnnotationTool(window::Id, AnnotationTool),
    SessionSetAnnotationColor(window::Id, [u8; 4]),
    SessionClearAnnotations(window::Id),
    SessionAnnotationStart {
        window_id: window::Id,
        display_id: u32,
        point: NormalizedPoint,
    },
    SessionAnnotationMove {
        window_id: window::Id,
        point: NormalizedPoint,
    },
    SessionAnnotationEnd {
        window_id: window::Id,
        point: Option<NormalizedPoint>,
    },
    SessionToggleChat(window::Id),
    SessionFocusChat(window::Id),
    SessionBlurChat(window::Id),
    SessionDismissChatToast(window::Id),
    SessionChatDraftChanged(window::Id, String),
    SessionChatSubmit(window::Id),
    SessionChatSendQuick(window::Id, String),
    HostChatOpen,
    HostEventsReady,
    HostChatClose(window::Id),
    HostChatDraftChanged(String),
    HostChatSubmit,
    SupportOpenLink(String),

    SessionReconnectNow(window::Id),
    SessionReconnectFinished {
        window_id: window::Id,
        result: Result<ConnectedSessionPayload, String>,
    },
    SessionDisconnect(window::Id),

    // File Transfer Window controls
    FilesClose(window::Id),
    FilesOpenTerminal {
        window_id: window::Id,
        cwd: Option<String>,
    },
    FilesLocalNavigate(window::Id, PathBuf),
    FilesLocalPathInputChanged(window::Id, String),
    FilesLocalPathSubmit(window::Id),
    FilesLocalUp(window::Id),
    FilesLocalRefresh(window::Id),
    FilesRemoteNavigate(window::Id, String),
    FilesRemotePathInputChanged(window::Id, String),
    FilesRemotePathSubmit(window::Id),
    FilesRemoteUp(window::Id),
    FilesRemoteRefresh(window::Id),
    FilesTogglePathDropdown {
        window_id: window::Id,
        is_remote: bool,
    },
    FilesClosePathDropdown(window::Id),
    FilesSelectPathSuggestion {
        window_id: window::Id,
        is_remote: bool,
        nav_path: String,
        input_path: String,
    },
    FilesPathFocusProbed {
        window_id: window::Id,
        is_remote: bool,
        focused: bool,
    },
    FilesRemoteCompletionLoaded {
        window_id: window::Id,
        request_seq: u64,
        query_dir: String,
        result: Result<Vec<FileEntry>, String>,
        auto_tab: bool,
    },
    FilesRemoteLoaded {
        window_id: window::Id,
        path: String,
        result: Result<Vec<FileEntry>, String>,
    },
    FilesRemoteRootsLoaded {
        window_id: window::Id,
        result: Result<Vec<FileEntry>, String>,
    },
    FilesToggleSelectLocal(window::Id, PathBuf),
    FilesToggleSelectAllLocal(window::Id),
    FilesToggleSelectRemote(window::Id, String),
    FilesToggleSelectAllRemote(window::Id),
    FilesPromptCreateDir {
        window_id: window::Id,
        is_remote: bool,
    },
    FilesPromptRename {
        window_id: window::Id,
        is_remote: bool,
    },
    FilesPromptDelete {
        window_id: window::Id,
        is_remote: bool,
    },
    FilesDialogInputChanged(window::Id, String),
    FilesDialogCancel(window::Id),
    FilesDialogConfirm(window::Id),
    FilesRemoteMutated {
        window_id: window::Id,
        result: Result<(), String>,
    },
    FilesUpload {
        window_id: window::Id,
        local_path: PathBuf,
    },
    FilesUploadBatch(window::Id),
    FilesDownload {
        window_id: window::Id,
        remote_entry: FileEntry,
    },
    FilesDownloadBatch(window::Id),
    FilesDownloadDirPrepared {
        window_id: window::Id,
        local_base: PathBuf,
        rel_dirs: Vec<String>,
        files: Vec<(String, String, u64)>,
    },
    FilesCancelTransfer(window::Id, u64),

    // Lightweight Remote Terminal controls (both standalone window & in-session drawer)
    TerminalCloseWindow(window::Id),
    TerminalOpenFileManager(window::Id),
    TerminalSelectTab {
        target: TerminalTarget,
        index: usize,
    },
    TerminalNewTab {
        target: TerminalTarget,
        cwd: Option<String>,
    },
    TerminalCloseTab {
        target: TerminalTarget,
        tab_id: u64,
    },
    TerminalRestartTab {
        target: TerminalTarget,
        tab_id: u64,
    },
    TerminalStreamReady {
        target: TerminalTarget,
        tab_id: u64,
        result: Result<OpenedTerminalPayload, String>,
    },
    TerminalResized {
        target: TerminalTarget,
        tab_id: u64,
        cols: u16,
        rows: u16,
    },
    TerminalFocus(TerminalTarget, bool),
    TerminalSelectionStart {
        target: TerminalTarget,
        tab_id: u64,
        pos: TerminalCellPos,
    },
    TerminalSelectionUpdate {
        target: TerminalTarget,
        tab_id: u64,
        pos: TerminalCellPos,
    },
    TerminalSelectionEnd {
        target: TerminalTarget,
        tab_id: u64,
    },
    TerminalScroll {
        target: TerminalTarget,
        tab_id: u64,
        delta_lines: isize,
    },
    TerminalScrollToBottom {
        target: TerminalTarget,
        tab_id: u64,
    },
    TerminalCopySelection(TerminalTarget),
    TerminalPasteClipboard(TerminalTarget),
    TerminalPasteText {
        target: TerminalTarget,
        text: Option<String>,
    },
    TerminalZoom {
        target: TerminalTarget,
        delta: f32,
    },
    TerminalImePreedit {
        target: TerminalTarget,
        tab_id: u64,
        text: String,
    },
    TerminalImeCommit {
        target: TerminalTarget,
        tab_id: u64,
        text: String,
    },
    TerminalImeClosed {
        target: TerminalTarget,
        tab_id: u64,
    },

    // Address Book & Wake-on-LAN
    AddressBookStartAdd,
    AddressBookStartEdit(String),
    AddressBookSaveFromDiscovered(DiscoveredPeer),
    AddressBookSaveFromRecent(RecentPeer),
    AddressBookSaveFromTrusted(TrustedDevice),
    AddressBookFormAliasChanged(String),
    AddressBookFormDeviceIdChanged(String),
    AddressBookFormAddrChanged(String),
    AddressBookFormGroupChanged(String),
    AddressBookFormMacChanged(String),
    AddressBookFormBroadcastChanged(String),
    AddressBookFormNoteChanged(String),
    AddressBookFormSave,
    AddressBookFormCancel,
    AddressBookTogglePin(String),
    AddressBookDelete(String),
    AddressBookConnect(String),
    AddressBookConnectWithIntent(String, ConnectIntent),
    AddressBookRefreshPresence,
    WakeOnLanSend {
        name: String,
        mac: String,
        broadcast: Option<String>,
    },

    // Settings & Updates
    SettingSelectTheme(ThemeMode),
    CycleThemeMode,
    SettingDeviceNameChanged(String),
    SettingSaveDeviceName,
    SettingFixedPasswordChanged(String),
    SettingSaveFixedPassword,
    SettingToggleManualApproval(bool),
    SettingToggleAutoLockOnDisconnect(bool),
    SettingToggleMinimizeToTray(bool),
    SettingToggleAutoStart(bool),
    SettingToggleAllowPrivacyMode(bool),
    SettingToggleAllowRemoteTerminal(bool),
    SettingToggleAllowVirtualDisplay(bool),
    SettingToggleAllowScreenAnnotation(bool),
    SettingToggleControlGlowEnabled(bool),
    SettingSelectControlGlowStyle(ControlGlowStyle),
    SettingSelectControlGlowColor(ControlGlowColor),
    SettingSelectControlGlowIntensity(ControlGlowIntensity),
    SettingPreviewControlGlow,
    SettingTogglePreferExclusiveVirtualDisplay(bool),
    SettingToggleLanWebEnabled(bool),
    SettingToggleCheckUpdatesOnStartup(bool),
    CheckForUpdatesManual,
    UpdateCheckFinished {
        manual: bool,
        result: Result<Option<ReleaseUpdateInfo>, String>,
    },
    OpenUpdateDownload(String),
    DismissUpdateBanner,
    SettingSelectCodec(VideoCodecKind),
    SettingSetDefaultMaxFps(Option<u8>),
    SettingToggleDefaultAudio(bool),
    SettingToggleDefaultClipboard(bool),
    SettingToggleWanEnabled(bool),
    SettingWanSignalingChanged(String),
    SettingWanAuthTokenChanged(String),
    SettingWanStunChanged(String),
    SettingApplyWanConfig,
    RevokeTrustedDevice(DeviceId),
    AuditLogFilterChanged(AuditFilter),
    AuditLogRefresh,
    AuditLogExport,
    AuditLogClear,
}

/// Wrapper so `ClientSessionHandle` can travel inside `Message` (requires `Debug + Clone`).
#[derive(Clone)]
pub struct ConnectedSessionPayload {
    pub handle: ClientSessionHandle,
}

impl std::fmt::Debug for ConnectedSessionPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectedSessionPayload")
            .field("host_name", &self.handle.host_name)
            .finish()
    }
}

/// Wrapper so a newly opened PTY stream + receiver can travel inside Iced's `Clone` `Message`.
#[derive(Clone)]
pub struct OpenedTerminalPayload {
    pub stream: TerminalStreamHandle,
    pub events: Arc<Mutex<Option<mpsc::UnboundedReceiver<TerminalEvent>>>>,
}

impl std::fmt::Debug for OpenedTerminalPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedTerminalPayload").finish()
    }
}
