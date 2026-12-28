use std::path::PathBuf;
use std::time::Instant;

use entangle_core::ClientSessionHandle;
use entangle_identity::{DeviceId, RecentPeer, ThemeMode, TrustedDevice};
use entangle_proto::{
    ChromaMode, FileEntry, InputEvent, KeyMapMode, QualityPreset, ResolutionAdaptMode,
    SpecialCombo, VideoCodecKind,
};
use entangle_transport::DiscoveredPeer;
use iced::{Event, window};

use crate::renderer::pipeline::ViewScaleMode;
use crate::tray::TrayAction;
use crate::updater::ReleaseUpdateInfo;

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
    WindowClosed(window::Id),
    SystemEvent(window::Id, Event),
    SystemThemeChanged(iced::theme::Mode),

    // Background polling / ticks
    Tick,
    RadarAnimFrame(Instant),
    AppQuitRequested,
    VideoFrameReady(u64),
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
    RefreshPermissions,
    OpenScreenRecordingSettings,
    OpenAccessibilitySettings,

    // Outbound connection form
    ConnectAddrChanged(String),
    ConnectPinChanged(String),
    ToggleRememberTrust(bool),
    SelectDiscoveredPeer(DiscoveredPeer),
    SelectRecentAddr(String),
    ConnectSubmitted,
    ConnectFinished {
        target_addr: String,
        result: Result<ConnectedSessionPayload, String>,
    },

    // Active Remote Desktop Session controls
    SessionInput(window::Id, InputEvent),
    SessionToggleToolbarMenu(window::Id, SessionToolbarMenu),
    SessionCloseToolbarMenu(window::Id),
    SessionSelectDisplay(window::Id, u32),
    SessionPopOutDisplay(window::Id, u32),
    SessionSetQuality(window::Id, QualityPreset),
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
    SessionReconnectNow(window::Id),
    SessionReconnectFinished {
        window_id: window::Id,
        result: Result<ConnectedSessionPayload, String>,
    },
    SessionDisconnect(window::Id),

    // File Transfer Window controls
    FilesClose(window::Id),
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
    SettingFixedPasswordChanged(String),
    SettingToggleManualApproval(bool),
    SettingToggleMinimizeToTray(bool),
    SettingToggleAutoStart(bool),
    SettingToggleAllowPrivacyMode(bool),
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
    SettingToggleDefaultAudio(bool),
    SettingToggleDefaultClipboard(bool),
    SettingToggleWanEnabled(bool),
    SettingWanSignalingChanged(String),
    SettingWanAuthTokenChanged(String),
    SettingWanStunChanged(String),
    SettingSave,
    RevokeTrustedDevice(DeviceId),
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
