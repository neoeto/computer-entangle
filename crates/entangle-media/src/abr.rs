//! Adaptive Bitrate (ABR) & frame-rate controller driven by QUIC connection telemetry.
//!
//! Designed for sharp desktop/UI readability:
//! - Scales target bitrate with actual source resolution (1080p vs 2K vs 4K/Retina).
//! - Prioritizes preserving 100% spatial resolution over 60 FPS during mild congestion.
//! - Recovers resolution promptly once packet loss and congestion subside (without requiring <20ms RTT).

use entangle_proto::QualityPreset;
use entangle_transport::ConnectionMetrics;

const BASE_1080P_PIXELS: f32 = 1920.0 * 1080.0;
const MIN_BITRATE_KBPS: u32 = 2_000;
const MAX_BITRATE_KBPS: u32 = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamTarget {
    pub bitrate_kbps: u32,
    pub max_fps: u8,
    pub scale_percent: u8,
}

#[derive(Debug, Clone)]
pub struct AbrController {
    preset: QualityPreset,
    source_pixels: f32,
    current: StreamTarget,
    last_lost_packets: u64,
    last_congestion_events: u64,
    stable_ticks: u32,
}

impl AbrController {
    pub fn new(preset: QualityPreset) -> Self {
        let source_pixels = BASE_1080P_PIXELS;
        let initial = Self::initial_for_preset(preset, source_pixels);
        Self {
            preset,
            source_pixels,
            current: initial,
            last_lost_packets: 0,
            last_congestion_events: 0,
            stable_ticks: 0,
        }
    }

    /// Update source resolution so target bitrates scale proportionally for 2K / 4K / Retina displays.
    /// Returns `Some(new_target)` if the target bitrate changed meaningfully.
    pub fn set_source_dimensions(&mut self, width: u32, height: u32) -> Option<StreamTarget> {
        let pixels = (width.max(320) as f32) * (height.max(240) as f32);
        if (pixels - self.source_pixels).abs() / self.source_pixels.max(1.0) < 0.15 {
            return None;
        }
        self.source_pixels = pixels;
        let ideal = Self::initial_for_preset(self.preset, self.source_pixels);
        let prev = self.current;
        if self.preset == QualityPreset::Auto {
            // Re-center bitrate cleanly toward the resolution-appropriate ceiling while preserving
            // current FPS/scale congestion state.
            let max_br = Self::max_bitrate_for_pixels(self.source_pixels);
            self.current.bitrate_kbps = ideal.bitrate_kbps.min(max_br);
        } else {
            self.current = ideal;
        }
        if self.current != prev {
            Some(self.current)
        } else {
            None
        }
    }

    pub fn set_preset(&mut self, preset: QualityPreset) -> StreamTarget {
        self.preset = preset;
        self.current = Self::initial_for_preset(preset, self.source_pixels);
        self.stable_ticks = 0;
        self.current
    }

    pub fn current_target(&self) -> StreamTarget {
        self.current
    }

    pub fn preset(&self) -> QualityPreset {
        self.preset
    }

    fn resolution_bitrate_multiplier(source_pixels: f32) -> f32 {
        (source_pixels / BASE_1080P_PIXELS)
            .clamp(0.5, 4.0)
            .powf(0.75)
    }

    fn max_bitrate_for_pixels(source_pixels: f32) -> u32 {
        let scaled = (25_000.0 * Self::resolution_bitrate_multiplier(source_pixels)) as u32;
        scaled.clamp(12_000, MAX_BITRATE_KBPS)
    }

    fn initial_for_preset(preset: QualityPreset, source_pixels: f32) -> StreamTarget {
        let mul = Self::resolution_bitrate_multiplier(source_pixels);
        let scale_br = |base_1080p: f32| -> u32 {
            ((base_1080p * mul) as u32).clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS)
        };
        match preset {
            QualityPreset::Auto => StreamTarget {
                bitrate_kbps: scale_br(12_000.0),
                max_fps: 60,
                scale_percent: 100,
            },
            QualityPreset::Ultra => StreamTarget {
                bitrate_kbps: scale_br(28_000.0),
                max_fps: 60,
                scale_percent: 100,
            },
            QualityPreset::Balanced => StreamTarget {
                bitrate_kbps: scale_br(10_000.0),
                max_fps: 30,
                scale_percent: 100,
            },
            QualityPreset::LowLatency => StreamTarget {
                bitrate_kbps: scale_br(6_000.0),
                max_fps: 60,
                scale_percent: 100,
            },
        }
    }

    /// Update bitrate/FPS/scale target based on periodic (e.g. 1 Hz) QUIC connection telemetry.
    /// Returns `Some(new_target)` when an adjustment should be pushed to the encoder.
    pub fn update(&mut self, metrics: &ConnectionMetrics) -> Option<StreamTarget> {
        self.update_for_session(metrics, false)
    }

    /// Keep congestion protection available to Ultra on high-refresh sessions.
    pub fn update_for_session(
        &mut self,
        metrics: &ConnectionMetrics,
        protect_ultra: bool,
    ) -> Option<StreamTarget> {
        let delta_lost = metrics.lost_packets.saturating_sub(self.last_lost_packets);
        let delta_cong = metrics
            .congestion_events
            .saturating_sub(self.last_congestion_events);
        self.observe_network(metrics);

        let protect_ultra = protect_ultra && self.preset == QualityPreset::Ultra;
        if self.preset != QualityPreset::Auto && !protect_ultra {
            return None;
        }

        let prev = self.current;
        let max_br = if protect_ultra {
            Self::initial_for_preset(self.preset, self.source_pixels).bitrate_kbps
        } else {
            Self::max_bitrate_for_pixels(self.source_pixels)
        };

        // Severe sustained congestion -> drop bitrate & FPS first; only drop resolution as last resort.
        if metrics.rtt_ms > 180.0 || delta_lost >= 25 || delta_cong >= 4 {
            self.stable_ticks = 0;
            self.current.bitrate_kbps =
                (((self.current.bitrate_kbps as f32) * 0.72) as u32).max(MIN_BITRATE_KBPS);
            if self.current.max_fps > 30 {
                self.current.max_fps = 30;
            } else if metrics.rtt_ms > 220.0 || delta_lost >= 40 {
                // Only reduce spatial resolution if already at <= 30 FPS and still heavily congested
                self.current.scale_percent = 75;
            }
        } else if metrics.rtt_ms > 90.0 || delta_lost >= 6 || delta_cong >= 2 {
            // Mild congestion -> reduce bitrate moderately, keep 100% spatial resolution crisp
            self.stable_ticks = 0;
            self.current.bitrate_kbps =
                (((self.current.bitrate_kbps as f32) * 0.88) as u32).max(2_500);
            if metrics.rtt_ms > 120.0 && self.current.max_fps > 30 {
                self.current.max_fps = 30;
            }
        } else if delta_lost == 0 && delta_cong == 0 {
            // Clean link (works over both LAN and WAN!) -> recover sharpness first after 3 clean ticks
            self.stable_ticks += 1;
            if self.stable_ticks >= 3 {
                self.stable_ticks = 0;
                if self.current.scale_percent < 100 && metrics.rtt_ms < 120.0 {
                    self.current.scale_percent = 100;
                }
                let step = (max_br / 12).max(1_500);
                self.current.bitrate_kbps = (self.current.bitrate_kbps + step).min(max_br);
                if self.current.max_fps < 60 && metrics.rtt_ms < 60.0 {
                    self.current.max_fps = 60;
                }
            }
        } else {
            self.stable_ticks = 0;
        }

        if self.current != prev {
            Some(self.current)
        } else {
            None
        }
    }

    /// Consume counters while the high-refresh controller is stepping down first.
    pub fn observe_network(&mut self, metrics: &ConnectionMetrics) {
        self.last_lost_packets = metrics.lost_packets;
        self.last_congestion_events = metrics.congestion_events;
    }
}

/// Session-local high-refresh headroom. A downgrade takes one pressured sample,
/// while an upgrade needs consecutive clean samples.
pub struct HighRefresh {
    fps: u8,
    clean_ticks: u8,
}

impl Default for HighRefresh {
    fn default() -> Self {
        Self {
            fps: 60,
            clean_ticks: 0,
        }
    }
}

impl HighRefresh {
    pub fn fps(&self) -> u8 {
        self.fps
    }

    pub fn limit(&mut self, ceiling: u8) {
        if ceiling < 90 || self.fps > ceiling {
            self.fps = if ceiling >= 90 { 90 } else { 60 };
            self.clean_ticks = 0;
        }
    }

    pub fn update(&mut self, ceiling: u8, pressured: bool) {
        self.limit(ceiling);
        if pressured {
            self.fps = if self.fps == 120 { 90 } else { 60 };
            self.clean_ticks = 0;
        } else if self.fps < ceiling {
            self.clean_ticks += 1;
            if self.clean_ticks >= 3 {
                self.fps = if self.fps == 60 { 90 } else { 120 };
                self.clean_ticks = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_refresh_steps_up_slowly_and_backs_off_promptly() {
        let mut rate = HighRefresh::default();
        for expected in [60, 60, 90, 90, 90, 120] {
            rate.update(120, false);
            assert_eq!(rate.fps(), expected);
        }
        rate.update(120, true);
        assert_eq!(rate.fps(), 90);
        rate.update(120, true);
        assert_eq!(rate.fps(), 60);
        for _ in 0..3 {
            rate.update(120, false);
        }
        assert_eq!(rate.fps(), 90);
        rate.limit(60);
        assert_eq!(rate.fps(), 60);
    }

    #[test]
    fn abr_scales_bitrate_with_resolution() {
        let mut abr = AbrController::new(QualityPreset::Auto);
        let br_1080 = abr.current_target().bitrate_kbps;
        let t_4k = abr
            .set_source_dimensions(3840, 2160)
            .expect("4K should raise bitrate target");
        assert!(t_4k.bitrate_kbps > br_1080 * 2);
    }

    #[test]
    fn abr_recovers_scale_even_on_wan_rtt() {
        let mut abr = AbrController::new(QualityPreset::Auto);

        // First severe tick drops FPS to 30 (preserving 100% sharpness)
        let congested1 = ConnectionMetrics {
            rtt_ms: 230.0,
            lost_packets: 45,
            congestion_events: 5,
            ..Default::default()
        };
        let t1 = abr.update(&congested1).expect("should back off");
        assert_eq!(t1.max_fps, 30);
        assert_eq!(t1.scale_percent, 100);

        // Second severe tick drops scale to 75%
        let congested2 = ConnectionMetrics {
            rtt_ms: 240.0,
            lost_packets: 90,
            congestion_events: 10,
            ..Default::default()
        };
        let t2 = abr.update(&congested2).expect("should drop scale");
        assert_eq!(t2.scale_percent, 75);

        // Clean WAN link with 45ms RTT (previously stuck at 75% forever!) must recover to 100%
        let clean_wan = ConnectionMetrics {
            rtt_ms: 45.0,
            lost_packets: 90,
            congestion_events: 10,
            ..Default::default()
        };
        assert!(abr.update(&clean_wan).is_none());
        assert!(abr.update(&clean_wan).is_none());
        let recovered = abr.update(&clean_wan).expect("should recover on 3rd clean tick");
        assert_eq!(recovered.scale_percent, 100);
        assert_eq!(recovered.max_fps, 60);
    }
}
