//! Cross-platform screen capture abstraction + native OS and Mock implementations.

pub mod display_mode;
pub mod mock;
pub mod native;

pub use display_mode::{DisplayModeCandidate, DisplayModeManager, select_best_display_mode};
pub use mock::MockScreenCapturer;
pub use native::NativeScreenCapturer;

use entangle_proto::DisplayInfo;

use crate::MediaError;

/// Raw captured desktop frame in RGBA8 layout.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub rgba: Vec<u8>,
}

/// Abstract screen capturer implemented by native OS backends and headless mocks.
pub trait ScreenCapturer: Send + Sync {
    /// Enumerate all active physical displays with geometry and DPI scaling.
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError>;

    /// Capture one frame from the specified display ID.
    fn capture_frame(&self, display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError>;
}
