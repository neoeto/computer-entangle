//! Cross-platform screen capture abstraction + native OS and Mock implementations.

pub mod display_mode;
#[cfg(target_os = "macos")]
mod macos_legacy;
pub mod mock;
pub mod native;
pub mod virtual_display;

pub use display_mode::{DisplayModeCandidate, DisplayModeManager, select_best_display_mode};
pub use mock::MockScreenCapturer;
pub use native::NativeScreenCapturer;
pub use virtual_display::{DEFAULT_VIRTUAL_DISPLAY_MODES, VirtualDisplayGuard};

use std::time::Duration;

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

/// Outcome of polling a persistent streaming capturer.
#[derive(Debug)]
pub enum NextFrame {
    /// A fresh updated frame arrived from the OS compositor.
    Frame(CapturedFrame),
    /// No screen update occurred within the requested timeout (desktop is static).
    Timeout,
}

/// Persistent low-latency screen capture stream:
/// - Windows: DXGI Desktop Duplication (`IDXGIOutputDuplication`)
/// - macOS: ScreenCaptureKit (`SCStream`) with NEON SIMD conversion
pub trait CaptureStream {
    /// Block until a fresh frame arrives or `timeout` elapses.
    fn next_frame(&mut self, timeout: Duration, pts_us: u64) -> Result<NextFrame, MediaError>;

    /// Return a consumed RGBA buffer back to the stream's reusable buffer pool.
    fn recycle_buffer(&self, _buf: Vec<u8>) {}

    /// Display ID currently being captured.
    fn display_id(&self) -> u32;
}

/// Abstract screen capturer implemented by native OS backends and headless mocks.
pub trait ScreenCapturer: Send + Sync {
    /// Enumerate all active physical displays with geometry and DPI scaling.
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError>;

    /// Capture one frame on demand from the specified display ID.
    fn capture_frame(&self, display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError>;

    /// Open a persistent hardware-backed streaming capturer (`SCStream` on macOS, DXGI on Windows).
    /// Returns `Ok(None)` if this capturer only supports on-demand polling.
    fn open_stream(
        &self,
        _display_id: u32,
        _max_fps: u8,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        Ok(None)
    }

    /// Create a temporary OS virtual display when running headless (no active displays found).
    /// Returns `Ok(None)` on platforms or mock capturers that do not support built-in virtual displays.
    fn create_virtual_display(&self) -> Result<Option<VirtualDisplayGuard>, MediaError> {
        Ok(None)
    }
}
