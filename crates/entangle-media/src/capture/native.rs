//! Native cross-platform screen capture backed by `xcap`
//! (macOS ScreenCaptureKit/CoreGraphics & Windows DXGI/WGC).

use entangle_proto::DisplayInfo;
use xcap::Monitor;

use crate::MediaError;
use crate::capture::{CapturedFrame, ScreenCapturer};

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
            let width = m.width().unwrap_or(1920);
            let height = m.height().unwrap_or(1080);
            let scale_factor = m.scale_factor().unwrap_or(1.0);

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
}
