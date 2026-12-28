use serde::{Deserialize, Serialize};

use crate::{
    AnnotationCommand, ChromaMode, InputEvent, OsKind, QualityPreset, ResolutionAdaptMode,
    SessionChatMessage, VideoCodecKind,
};

/// Information about a physical or virtual display on the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    pub is_primary: bool,
    /// Origin in host virtual desktop coordinates (logical points on macOS, physical px on Windows).
    pub origin_x: i32,
    pub origin_y: i32,
    /// Physical pixel width.
    pub width: u32,
    /// Physical pixel height.
    pub height: u32,
    /// Backing scale factor (e.g., 2.0 on Retina macOS, 1.5 on 150% Windows DPI).
    pub scale_factor: f32,
}

/// Authentication method required by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMethod {
    /// Controller's Ed25519 key is already trusted; sign challenge directly.
    TrustedKey,
    /// Require 6-digit PIN or fixed password proof (bound to TLS exporter secret).
    PinOrPassword,
    /// Host requires interactive user approval on top of PIN.
    PinAndManualApproval,
    /// Machine-wide system service. Only explicitly approved device keys may connect.
    SystemServiceKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemSasAvailability {
    Available,
    PolicyBlocked,
    NoActiveConsole,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemSasOutcome {
    /// The service called the OS API. It cannot observe whether Windows acted on the request.
    Requested,
    Unavailable(SystemSasAvailability),
    RateLimited,
}

/// Physical console session phase reported by the machine-wide System Service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleSessionPhase {
    /// No active physical console session is attached.
    NoActiveConsole,
    /// Booted or logged out; waiting at the OS login screen (Windows LogonUI / macOS LoginWindow).
    PreLogin,
    /// A user is logged in, but the physical screen is locked.
    Locked,
    /// Logged-in user desktop is active and unlocked on the physical console.
    Unlocked,
    /// Windows UAC elevated secure desktop (`winsta0\Winlogon`) is active.
    SecureDesktopUac,
    /// Console is transitioning between sessions or desktops; previous stream stopped.
    Transitioning,
}

/// Snapshot of the host physical console state pushed by `SystemService`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleSessionStatus {
    pub phase: ConsoleSessionPhase,
    /// `true` only while live screen capture is actively attached for this phase.
    pub desktop_streaming: bool,
    /// `true` only while remote mouse/keyboard input is permitted for this phase.
    pub input_allowed: bool,
    /// Optional human-readable OS/policy detail (e.g., macOS TCC/FileVault or Windows UAC notice).
    pub detail: Option<String>,
}

/// Session operating mode negotiated between controller and host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SessionMode {
    /// Full interactive desktop session (video, audio, input, clipboard, files, terminal).
    #[default]
    Desktop,
    /// Headless utility session (file transfer & remote terminal only; skips screen capture,
    /// virtual display creation, video encoding, audio loopback, cursor polling, clipboard, and input).
    Headless,
}

/// Fine-grained capability permissions granted by the Host to a Controller session.
/// All fields default to `true` for backward compatibility with existing trusted devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPermissions {
    /// Allow mouse, keyboard, IME & special shortcut injection (`false` = View-Only).
    #[serde(default = "default_perm_true")]
    pub allow_input: bool,
    /// Allow browsing, uploading, downloading, renaming, creating & deleting files.
    #[serde(default = "default_perm_true")]
    pub allow_file_transfer: bool,
    /// Allow bidirectional text/image/file clipboard synchronization.
    #[serde(default = "default_perm_true")]
    pub allow_clipboard: bool,
    /// Allow system audio loopback streaming.
    #[serde(default = "default_perm_true")]
    pub allow_audio: bool,
    /// Allow opening remote PTY shell terminals (also gated by host global setting).
    #[serde(default = "default_perm_true")]
    pub allow_terminal: bool,
}

const fn default_perm_true() -> bool {
    true
}

impl Default for SessionPermissions {
    fn default() -> Self {
        Self::full()
    }
}

impl SessionPermissions {
    pub const fn full() -> Self {
        Self {
            allow_input: true,
            allow_file_transfer: true,
            allow_clipboard: true,
            allow_audio: true,
            allow_terminal: true,
        }
    }

    pub const fn view_only() -> Self {
        Self {
            allow_input: false,
            allow_file_transfer: false,
            allow_clipboard: false,
            allow_audio: true,
            allow_terminal: false,
        }
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self {
            allow_input: self.allow_input && other.allow_input,
            allow_file_transfer: self.allow_file_transfer && other.allow_file_transfer,
            allow_clipboard: self.allow_clipboard && other.allow_clipboard,
            allow_audio: self.allow_audio && other.allow_audio,
            allow_terminal: self.allow_terminal && other.allow_terminal,
        }
    }

    pub const fn is_view_only(self) -> bool {
        !self.allow_input
    }

    pub fn summary_label(self) -> String {
        let mut items = Vec::new();
        if self.allow_input {
            items.push("键鼠");
        } else {
            items.push("仅观看");
        }
        if self.allow_file_transfer {
            items.push("文件");
        }
        if self.allow_clipboard {
            items.push("剪贴板");
        }
        if self.allow_audio {
            items.push("音频");
        }
        if self.allow_terminal {
            items.push("终端");
        }
        items.join(" · ")
    }
}

/// Capabilities negotiated upon successful authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub os: OsKind,
    pub host_name: String,
    pub supported_video_codecs: Vec<VideoCodecKind>,
    pub supports_audio: bool,
    pub supports_file_transfer: bool,
    pub supports_clipboard: bool,
}

/// Metadata for a single file or directory included in a cross-device clipboard file offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFileEntry {
    /// Relative POSIX `/` path under the clipboard staging root (e.g., `"notes.txt"` or `"folder/a.png"`).
    pub rel_path: String,
    /// `true` when this entry represents a directory (including empty directories).
    pub is_dir: bool,
    /// File size in bytes (`0` for directories).
    pub size: u64,
    /// Source modification timestamp in Unix seconds (informational / change tracking).
    pub modified_unix_secs: u64,
}

/// Clipboard content synchronized between peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardPayload {
    Text(String),
    /// PNG-encoded RGBA image bytes.
    ImagePng(Vec<u8>),
    /// Cross-device file/directory clipboard offer. The receiver pulls referenced files over
    /// dedicated `BiStreamKind::ClipboardFile` QUIC streams into a local staging directory
    /// and writes the staged paths into its OS file clipboard (`NSPasteboard` / `CF_HDROP`).
    FileOffer {
        /// Monotonic offer ID assigned by the sender's `ClipboardFileVault`.
        offer_id: u64,
        /// Top-level entry names (files or directories) to place on the receiver's OS clipboard.
        root_names: Vec<String>,
        /// Flattened list of directories and files to materialize under the staging directory.
        entries: Vec<ClipboardFileEntry>,
        /// Aggregate byte size of all files in `entries`.
        total_bytes: u64,
    },
}

/// Remote cursor shape hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    Arrow,
    IBeam,
    Pointer,
    Crosshair,
    ResizeEw,
    ResizeNs,
    ResizeNwSe,
    ResizeNeSw,
    Grab,
    Grabbing,
    Hidden,
}

/// Reliable control-channel messages exchanged over the primary bidirectional QUIC stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    // --- Handshake & Authentication ---
    AuthHello {
        protocol_version: u16,
        device_id: String,
        device_name: String,
        os: OsKind,
        public_key: [u8; 32],
    },
    AuthChallenge {
        method: AuthMethod,
        salt: [u8; 32],
        host_device_id: String,
        host_name: String,
        host_os: OsKind,
        host_public_key: [u8; 32],
    },
    AuthResponse {
        /// Ed25519 signature over (tls_exporter_secret || salt).
        key_signature: Vec<u8>,
        /// Optional HMAC-SHA256(Argon2(pin, salt), tls_exporter_secret) for PIN/password auth.
        pin_proof: Option<[u8; 32]>,
        /// Controller asks host to remember this device in its trusted list.
        request_trust: bool,
    },
    AuthResult {
        accepted: bool,
        reason: Option<String>,
        capabilities: Option<HostCapabilities>,
        displays: Vec<DisplayInfo>,
    },

    // --- Session & Video Control ---
    DisplayList(Vec<DisplayInfo>),
    SelectDisplay {
        display_id: u32,
        preferred_codec: Option<VideoCodecKind>,
        quality: QualityPreset,
    },
    RequestKeyFrame {
        display_id: u32,
    },
    VideoConfigUpdate {
        target_bitrate_kbps: u32,
        max_fps: u8,
        scale_percent: u8,
    },
    AudioControl {
        enabled: bool,
    },

    // --- Input & Cursor ---
    Input(InputEvent),
    CursorUpdate {
        visible: bool,
        shape: CursorShape,
    },

    // --- Clipboard ---
    ClipboardSync {
        /// SHA-256 of canonical clipboard content for deduplication / loop prevention.
        content_hash: [u8; 32],
        payload: ClipboardPayload,
    },

    // --- Keepalive & Telemetry ---
    Ping {
        seq: u64,
        sent_at_us: u64,
    },
    Pong {
        seq: u64,
        sent_at_us: u64,
    },
    Disconnect {
        reason: String,
    },

    // --- Viewport & Sharpness Negotiation ---
    ViewportUpdate {
        /// Controller video canvas width in physical pixels.
        physical_width: u32,
        /// Controller video canvas height in physical pixels.
        physical_height: u32,
        /// Controller display DPI scale factor (e.g., 2.0 on Retina).
        scale_factor: f32,
        /// Desired host resolution adaptation strategy.
        adapt_mode: ResolutionAdaptMode,
    },
    ChromaModeUpdate {
        mode: ChromaMode,
    },

    // --- Privacy & Multi-Display Streaming ---
    PrivacyModeUpdate {
        blank_screen: bool,
        block_local_input: bool,
    },
    SubscribeDisplays {
        display_ids: Vec<u32>,
    },

    // Appended for postcard compatibility. Only exchanged on protocol v2 sessions.
    ViewerRefreshRate {
        max_fps: u8,
    },
    ViewerVideoHealth {
        hardware_decoding: bool,
        overloaded: bool,
    },
    VideoFrameRate {
        target_fps: u8,
    },

    // Negotiated after system-service authentication. Older services ignore the query.
    SystemSasQuery,
    SystemSasAvailability(SystemSasAvailability),
    SystemSasRequest {
        request_id: u64,
    },
    SystemSasResult {
        request_id: u64,
        outcome: SystemSasOutcome,
    },

    // Appended for protocol v3 (headless file/terminal sessions & remote PTY capability flags).
    EnterHeadlessMode,
    HeadlessModeAck {
        supports_file_transfer: bool,
        supports_terminal: bool,
    },
    HostFeatureFlags {
        supports_headless: bool,
        supports_terminal: bool,
    },

    // Appended for on-demand exclusive virtual display (macOS CGVirtualDisplay).
    VirtualDisplayState {
        supported: bool,
        active: bool,
        display_id: Option<u32>,
        reason: Option<String>,
    },
    SetExclusiveVirtualDisplay {
        enabled: bool,
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
    },

    // Appended for protocol v4 (in-session quick chat / link bubbles & auto-fading screen annotations).
    ChatMessage(SessionChatMessage),
    ScreenAnnotation(AnnotationCommand),

    // Appended for System Service console session lifecycle & desktop streaming handoff.
    ConsoleSessionUpdate(ConsoleSessionStatus),

    // Appended for fine-grained host-enforced session permissions (Phase 4.5).
    SessionPermissionsUpdate(SessionPermissions),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAX_CONTROL_FRAME_BYTES, encode_framed, read_framed};

    #[tokio::test]
    async fn roundtrip_console_session_update_variants() {
        for phase in [
            ConsoleSessionPhase::NoActiveConsole,
            ConsoleSessionPhase::PreLogin,
            ConsoleSessionPhase::Locked,
            ConsoleSessionPhase::Unlocked,
            ConsoleSessionPhase::SecureDesktopUac,
            ConsoleSessionPhase::Transitioning,
        ] {
            let msg = ControlMessage::ConsoleSessionUpdate(ConsoleSessionStatus {
                phase,
                desktop_streaming: matches!(
                    phase,
                    ConsoleSessionPhase::Unlocked | ConsoleSessionPhase::SecureDesktopUac
                ),
                input_allowed: phase == ConsoleSessionPhase::Unlocked,
                detail: Some(format!("phase={phase:?}")),
            });
            let encoded = encode_framed(&msg, MAX_CONTROL_FRAME_BYTES).unwrap();
            let mut cur = std::io::Cursor::new(encoded);
            let decoded: ControlMessage =
                read_framed(&mut cur, MAX_CONTROL_FRAME_BYTES).await.unwrap();
            assert_eq!(msg, decoded);
        }

        let perms = SessionPermissions::view_only();
        assert_eq!(
            perms.intersect(SessionPermissions::full()),
            SessionPermissions::view_only()
        );
        let perm_msg = ControlMessage::SessionPermissionsUpdate(perms);
        let encoded = encode_framed(&perm_msg, MAX_CONTROL_FRAME_BYTES).unwrap();
        let mut cur = std::io::Cursor::new(encoded);
        let decoded: ControlMessage =
            read_framed(&mut cur, MAX_CONTROL_FRAME_BYTES).await.unwrap();
        assert_eq!(perm_msg, decoded);
    }
}
