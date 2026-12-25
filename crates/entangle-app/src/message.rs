use std::path::PathBuf;

use entangle_core::ClientSessionHandle;
use entangle_identity::DeviceId;
use entangle_proto::{FileEntry, InputEvent, QualityPreset, SpecialCombo, VideoCodecKind};
use entangle_transport::DiscoveredPeer;
use iced::{Event, window};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeTab {
    LanDiscovery,
    Recent,
    Trusted,
    Settings,
}

#[derive(Debug, Clone)]
pub enum Message {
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
    FilesWindowOpened {
        window_id: window::Id,
        session_key: u64,
    },
    WindowClosed(window::Id),
    SystemEvent(window::Id, Event),

    // Background polling / ticks
    Tick,
    VideoFrameReady(u64),

    // Home / Dashboard controls
    SelectHomeTab(HomeTab),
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
    SessionSelectDisplay(window::Id, u32),
    SessionCycleQuality(window::Id),
    SessionCycleScaleMode(window::Id),
    SessionSetPan(window::Id, (f32, f32)),
    SessionCycleAdaptMode(window::Id),
    SessionToggleSharpen(window::Id),
    SessionToggleChromaMode(window::Id),
    SessionToggleFullscreen(window::Id),
    SessionToggleAudioMute(window::Id),
    SessionAudioVolume(window::Id, f32),
    SessionToggleClipboard(window::Id),
    SessionToggleKeyMapMode(window::Id),
    SessionSendSpecial(window::Id, SpecialCombo),
    SessionToggleToolbar(window::Id),
    SessionOpenFileManager(window::Id),
    SessionDisconnect(window::Id),

    // File Transfer Window controls
    FilesLocalNavigate(window::Id, PathBuf),
    FilesLocalUp(window::Id),
    FilesLocalRefresh(window::Id),
    FilesRemoteNavigate(window::Id, String),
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
    FilesUpload {
        window_id: window::Id,
        local_path: PathBuf,
    },
    FilesDownload {
        window_id: window::Id,
        remote_entry: FileEntry,
    },
    FilesCancelTransfer(window::Id, u64),

    // Settings
    SettingDeviceNameChanged(String),
    SettingFixedPasswordChanged(String),
    SettingToggleManualApproval(bool),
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

pub fn next_quality_preset(current: QualityPreset) -> QualityPreset {
    match current {
        QualityPreset::Auto => QualityPreset::Ultra,
        QualityPreset::Ultra => QualityPreset::Balanced,
        QualityPreset::Balanced => QualityPreset::LowLatency,
        QualityPreset::LowLatency => QualityPreset::Auto,
    }
}
