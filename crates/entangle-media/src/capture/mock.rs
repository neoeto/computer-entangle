use std::sync::atomic::{AtomicU64, Ordering};

use entangle_proto::DisplayInfo;

use crate::MediaError;
use crate::capture::{CapturedFrame, ScreenCapturer};

/// Deterministic synthetic screen capturer for automated CI and loopback testing
/// without requiring macOS Screen Recording permissions or a physical display.
pub struct MockScreenCapturer {
    displays: Vec<DisplayInfo>,
    frame_counter: AtomicU64,
}

impl MockScreenCapturer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            displays: vec![
                DisplayInfo {
                    id: 1,
                    name: "Mock Primary Display".into(),
                    is_primary: true,
                    origin_x: 0,
                    origin_y: 0,
                    width,
                    height,
                    scale_factor: 1.0,
                },
                DisplayInfo {
                    id: 2,
                    name: "Mock Secondary Display".into(),
                    is_primary: false,
                    origin_x: width as i32,
                    origin_y: 0,
                    width,
                    height,
                    scale_factor: 2.0,
                },
            ],
            frame_counter: AtomicU64::new(0),
        }
    }
}

impl ScreenCapturer for MockScreenCapturer {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError> {
        Ok(self.displays.clone())
    }

    fn capture_frame(&self, display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError> {
        let display = self
            .displays
            .iter()
            .find(|d| d.id == display_id)
            .ok_or(MediaError::DisplayNotFound(display_id))?;

        let tick = self.frame_counter.fetch_add(1, Ordering::Relaxed);
        let w = display.width as usize;
        let h = display.height as usize;
        let mut rgba = vec![0u8; w * h * 4];
        let bar_x = ((tick as usize) * 8) % w.max(1);

        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                let in_bar = x >= bar_x && x < (bar_x + 24).min(w);
                if in_bar {
                    rgba[idx] = 240;
                    rgba[idx + 1] = 180;
                    rgba[idx + 2] = 40;
                } else {
                    rgba[idx] = ((x * 255) / w.max(1)) as u8;
                    rgba[idx + 1] = ((y * 255) / h.max(1)) as u8;
                    rgba[idx + 2] = if display_id == 1 { 140 } else { 80 };
                }
                rgba[idx + 3] = 255;
            }
        }

        Ok(CapturedFrame {
            display_id,
            width: display.width,
            height: display.height,
            pts_us,
            rgba,
        })
    }
}
