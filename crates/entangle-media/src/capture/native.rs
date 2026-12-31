//! Native cross-platform screen capture backed by `xcap`:
//! - Persistent streaming mode (`open_stream`): Windows DXGI Desktop Duplication & macOS ScreenCaptureKit
//!   with `FrameBufferPool` buffer reuse (1-3ms per frame, 60 FPS capable).
//! - On-demand fallback (`capture_frame`): single-frame snapshot for initial static desktops.

use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use entangle_proto::DisplayInfo;
#[cfg(target_os = "windows")]
use xcap::DynamicRange;
use xcap::Monitor;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use xcap::{FrameBufferPool, FrameReceiver, VideoRecorder, VideoRecorderOptions};

use crate::MediaError;
use crate::capture::{
    CaptureStream, CapturedFrame, NextFrame, ScreenCapturer, VirtualDisplayGuard,
    VirtualDisplaySpec,
};

pub struct NativeScreenCapturer;

impl NativeScreenCapturer {
    pub fn new() -> Self {
        Self
    }
}

impl Default for NativeScreenCapturer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct NativeCaptureStream {
    display_id: u32,
    recorder: VideoRecorder,
    receiver: FrameReceiver,
    pool: FrameBufferPool,
    received_any: bool,
    #[cfg(target_os = "windows")]
    tone_mapper: super::hdr::ToneMapper,
    #[cfg(target_os = "windows")]
    frame_processing_time: Duration,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl CaptureStream for NativeCaptureStream {
    fn next_frame(&mut self, timeout: Duration, pts_us: u64) -> Result<NextFrame, MediaError> {
        // On the very first frame (e.g. completely static Windows desktop under DXGI),
        // wait briefly for a pushed frame and fall back to a one-shot snapshot so the
        // controller displays the remote desktop immediately upon connecting.
        let effective_timeout = if self.received_any {
            timeout
        } else {
            timeout.min(Duration::from_millis(120))
        };

        match self.receiver.recv_timeout(effective_timeout) {
            Ok(mut frame) => {
                // Drain any newer frame that arrived while we were waking up so latency stays minimal
                while let Ok(newer) = self.receiver.try_recv() {
                    if !frame.raw.is_empty() {
                        self.pool.recycle(frame.raw);
                    }
                    frame = newer;
                }
                #[cfg(target_os = "windows")]
                {
                    self.frame_processing_time = Duration::ZERO;
                    if let Some(hdr) = frame.hdr.take() {
                        let started = std::time::Instant::now();
                        let mut rgba = self.pool.take(hdr.as_bytes().len() / 6 * 4);
                        self.tone_mapper.map(&hdr, &mut rgba);
                        frame.raw = rgba;
                        self.frame_processing_time = started.elapsed();
                    }
                }
                self.received_any = true;
                Ok(NextFrame::Frame(CapturedFrame {
                    display_id: self.display_id,
                    width: frame.width,
                    height: frame.height,
                    pts_us,
                    rgba: frame.raw,
                }))
            }
            Err(RecvTimeoutError::Timeout) => {
                if !self.received_any
                    && let Ok(initial) = capture_single_monitor(self.display_id, pts_us)
                {
                    self.received_any = true;
                    return Ok(NextFrame::Frame(initial));
                }
                Ok(NextFrame::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => Err(MediaError::Capture(
                "native video capture stream disconnected (e.g. display mode changed)".into(),
            )),
        }
    }

    fn recycle_buffer(&self, buf: Vec<u8>) {
        self.pool.recycle(buf);
    }

    #[cfg(target_os = "windows")]
    fn frame_processing_time(&self) -> Duration {
        self.frame_processing_time
    }

    fn display_id(&self) -> u32 {
        self.display_id
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl Drop for NativeCaptureStream {
    fn drop(&mut self) {
        let _ = self.recorder.stop();
    }
}

pub(crate) fn capture_single_monitor(display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError> {
    let monitors = Monitor::all().map_err(|e| MediaError::Capture(e.to_string()))?;
    let monitor = monitors
        .into_iter()
        .find(|m| m.id().ok() == Some(display_id))
        .ok_or(MediaError::DisplayNotFound(display_id))?;

    let img = monitor.capture_image().map_err(|e| {
        let msg = e.to_string();
        if msg.to_lowercase().contains("permission") {
            MediaError::PermissionDenied(msg)
        } else {
            MediaError::Capture(msg)
        }
    })?;

    let width = img.width();
    let height = img.height();
    Ok(CapturedFrame {
        display_id,
        width,
        height,
        pts_us,
        rgba: img.into_raw(),
    })
}

impl ScreenCapturer for NativeScreenCapturer {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError> {
        let monitors = Monitor::all().map_err(|e| MediaError::Capture(e.to_string()))?;
        let mut out = Vec::with_capacity(monitors.len());
        for (idx, m) in monitors.into_iter().enumerate() {
            let id = m.id().unwrap_or((idx + 1) as u32);
            let name = m
                .name()
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Display {}", idx + 1));
            let is_primary = m.is_primary().unwrap_or(idx == 0);
            let origin_x = m.x().unwrap_or(0);
            let origin_y = m.y().unwrap_or(0);
            let raw_width = m.width().unwrap_or(1920);
            let raw_height = m.height().unwrap_or(1080);
            let scale_factor = m.scale_factor().unwrap_or(1.0);
            let (width, height) =
                normalize_monitor_physical_size(raw_width, raw_height, scale_factor);

            out.push(DisplayInfo {
                id,
                name,
                is_primary,
                origin_x,
                origin_y,
                width,
                height,
                scale_factor,
            });
        }
        Ok(out)
    }

    fn capture_frame(&self, display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError> {
        capture_single_monitor(display_id, pts_us)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn open_stream(
        &self,
        display_id: u32,
        max_fps: u8,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        open_native_stream(display_id, max_fps, false, None)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn open_stream_with_target_size(
        &self,
        display_id: u32,
        max_fps: u8,
        target_dims: Option<(u32, u32)>,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        open_native_stream(display_id, max_fps, false, target_dims)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn open_desktop_stream(
        &self,
        display_id: u32,
        max_fps: u8,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        open_native_stream(display_id, max_fps, true, None)
    }

    fn display_refresh_rate(&self, display_id: u32) -> Option<f32> {
        Monitor::all()
            .ok()?
            .into_iter()
            .find(|m| m.id().ok() == Some(display_id))?
            .frequency()
            .ok()
    }

    fn supports_virtual_display(&self) -> bool {
        VirtualDisplayGuard::is_supported()
    }

    fn create_virtual_display(&self) -> Result<Option<VirtualDisplayGuard>, MediaError> {
        if !VirtualDisplayGuard::is_supported() {
            return Ok(None);
        }
        VirtualDisplayGuard::create_default().map(Some)
    }

    fn create_virtual_display_with_spec(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<Option<VirtualDisplayGuard>, MediaError> {
        if !VirtualDisplayGuard::is_supported() {
            return Ok(None);
        }
        VirtualDisplayGuard::create_with_spec(spec).map(Some)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn open_native_stream(
    display_id: u32,
    max_fps: u8,
    desktop: bool,
    target_dims: Option<(u32, u32)>,
) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
    let monitors = Monitor::all().map_err(|e| MediaError::Capture(e.to_string()))?;
    let monitor = monitors
        .into_iter()
        .find(|m| m.id().ok() == Some(display_id))
        .ok_or(MediaError::DisplayNotFound(display_id))?;

    // On macOS:
    // - macOS 12.3+: use our native ScreenCaptureKit stream so host-side overlay windows
    //   (remote-control border glow & annotations) are excluded individually via
    //   `SCContentFilter(display:excludingWindows:)` with live hot-reloading, and optionally
    //   downscaled directly in the WindowServer GPU compositor when `target_dims` is provided.
    // - macOS < 12.3: use CGDisplayStream + IOSurface for GPU-backed capture.
    #[cfg(target_os = "macos")]
    {
        let raw_w = monitor.width().unwrap_or(1920);
        let raw_h = monitor.height().unwrap_or(1080);
        let sf = monitor.scale_factor().unwrap_or(1.0);
        let (phys_w, phys_h) = normalize_monitor_physical_size(raw_w, raw_h, sf);
        let (out_w, out_h) = match target_dims {
            Some((tw, th)) if tw >= 64 && th >= 64 && tw <= phys_w && th <= phys_h => {
                (tw & !1, th & !1)
            }
            _ => (phys_w, phys_h),
        };
        if crate::macos_compat::supports_screencapturekit() {
            if let Some(stream) =
                super::macos_sck::open_sck_stream(display_id, out_w, out_h, max_fps)?
            {
                return Ok(Some(stream));
            }
        } else {
            return super::macos_legacy::open_cg_display_stream(display_id, out_w, out_h, max_fps);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = target_dims;

    let pool = FrameBufferPool::new(3);
    let options = VideoRecorderOptions::default()
        .fps(max_fps.clamp(5, 120) as u32)
        .captures_cursor(false)
        .excludes_own_windows(false)
        .channel_capacity(1)
        .buffer_pool(pool.clone());
    #[cfg(target_os = "windows")]
    let options = if desktop {
        // xcap selects the ordinary 8-bit duplication stream for SDR outputs.
        options.dynamic_range(DynamicRange::Hdr)
    } else {
        options
    };
    #[cfg(not(target_os = "windows"))]
    let _ = desktop;

    let (recorder, receiver) = monitor.video_recorder_with_options(options).map_err(|e| {
        let msg = e.to_string();
        if msg.to_lowercase().contains("permission") {
            MediaError::PermissionDenied(msg)
        } else {
            MediaError::Capture(msg)
        }
    })?;

    recorder.start().map_err(|e| {
        let msg = e.to_string();
        if msg.to_lowercase().contains("permission") {
            MediaError::PermissionDenied(msg)
        } else {
            MediaError::Capture(msg)
        }
    })?;

    tracing::info!(
        "started native hardware capture stream for display {display_id} (cap {max_fps} fps)"
    );
    Ok(Some(Box::new(NativeCaptureStream {
        display_id,
        recorder,
        receiver,
        pool,
        received_any: false,
        #[cfg(target_os = "windows")]
        tone_mapper: super::hdr::ToneMapper::default(),
        #[cfg(target_os = "windows")]
        frame_processing_time: Duration::ZERO,
    })))
}

/// Convert `xcap::Monitor::width()/height()` into physical pixel dimensions required by `DisplayInfo`.
///
/// - On macOS, `xcap` reads `CGDisplayBounds`, which returns logical points rather than physical pixels.
/// - On Windows/Linux, `xcap` already reports physical pixel dimensions (`DEVMODEW.dmPelsWidth/Height`).
fn normalize_monitor_physical_size(
    raw_width: u32,
    raw_height: u32,
    scale_factor: f32,
) -> (u32, u32) {
    #[cfg(target_os = "macos")]
    {
        let scale = if scale_factor.is_finite() && scale_factor > 0.1 {
            scale_factor
        } else {
            1.0
        };
        (
            (raw_width as f32 * scale).round().max(1.0) as u32,
            (raw_height as f32 * scale).round().max(1.0) as u32,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = scale_factor;
        (raw_width, raw_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_physical_size_normalizes_macos_logical_points() {
        let (w, h) = normalize_monitor_physical_size(1512, 982, 2.0);
        #[cfg(target_os = "macos")]
        assert_eq!((w, h), (3024, 1964));
        #[cfg(not(target_os = "macos"))]
        assert_eq!((w, h), (1512, 982));
    }
}
