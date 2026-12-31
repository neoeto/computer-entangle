//! Cross-platform screen capture abstraction + native OS and Mock implementations.

pub mod display_mode;
pub mod excluded_windows;
#[cfg(any(target_os = "windows", test))]
mod hdr;
#[cfg(target_os = "macos")]
mod macos_legacy;
#[cfg(target_os = "macos")]
mod macos_sck;
pub mod mock;
pub mod native;
pub mod virtual_display;

pub use display_mode::{DisplayModeCandidate, DisplayModeManager, select_best_display_mode};
pub use excluded_windows::{
    notify_excluded_capture_windows_changed, register_excluded_capture_window,
    unregister_excluded_capture_window,
};
pub use mock::MockScreenCapturer;
pub use native::NativeScreenCapturer;
pub use virtual_display::{
    DEFAULT_VIRTUAL_DISPLAY_MODES, VirtualDisplayBackend, VirtualDisplayGuard,
    VirtualDisplayParams, VirtualDisplaySpec, compute_virtual_display_params,
};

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

    /// Processing after receipt from the compositor, excluding the wait for a new frame.
    fn frame_processing_time(&self) -> Duration {
        Duration::ZERO
    }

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

    /// Open a persistent hardware-backed stream optionally downscaled on the OS compositor GPU
    /// to `target_dims` (`(width, height)` in pixels) before copying to CPU memory.
    /// Backends without compositor-side scaling fall back to `open_stream`.
    fn open_stream_with_target_size(
        &self,
        display_id: u32,
        max_fps: u8,
        _target_dims: Option<(u32, u32)>,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        self.open_stream(display_id, max_fps)
    }

    /// Open the native desktop stream, converting HDR to the existing SDR pixel format.
    fn open_desktop_stream(
        &self,
        display_id: u32,
        max_fps: u8,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        self.open_stream(display_id, max_fps)
    }

    /// Active source display refresh rate, when known.
    fn display_refresh_rate(&self, _display_id: u32) -> Option<f32> {
        None
    }

    /// Returns `true` when this host capturer supports on-demand exclusive virtual displays.
    fn supports_virtual_display(&self) -> bool {
        false
    }

    /// Create a temporary OS virtual display when running headless (no active displays found).
    /// Returns `Ok(None)` on platforms or mock capturers that do not support built-in virtual displays.
    fn create_virtual_display(&self) -> Result<Option<VirtualDisplayGuard>, MediaError> {
        Ok(None)
    }

    /// Create a temporary OS virtual display configured to match a controller viewport & HiDPI scale.
    fn create_virtual_display_with_spec(
        &self,
        _spec: VirtualDisplaySpec,
    ) -> Result<Option<VirtualDisplayGuard>, MediaError> {
        self.create_virtual_display()
    }
}
