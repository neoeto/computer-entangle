//! Adaptive Bitrate (ABR) & frame-rate controller driven by QUIC connection telemetry.

use entangle_proto::QualityPreset;
use entangle_transport::ConnectionMetrics;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamTarget {
    pub bitrate_kbps: u32,
    pub max_fps: u8,
    pub scale_percent: u8,
}

#[derive(Debug, Clone)]
pub struct AbrController {
    preset: QualityPreset,
    current: StreamTarget,
    last_lost_packets: u64,
    last_congestion_events: u64,
    stable_ticks: u32,
}

impl AbrController {
    pub fn new(preset: QualityPreset) -> Self {
        let initial = Self::initial_for_preset(preset);
        Self {
            preset,
            current: initial,
            last_lost_packets: 0,
            last_congestion_events: 0,
            stable_ticks: 0,
        }
    }

    pub fn set_preset(&mut self, preset: QualityPreset) -> StreamTarget {
        self.preset = preset;
        self.current = Self::initial_for_preset(preset);
        self.stable_ticks = 0;
        self.current
    }

    pub fn current_target(&self) -> StreamTarget {
        self.current
    }

    pub fn preset(&self) -> QualityPreset {
        self.preset
    }

    fn initial_for_preset(preset: QualityPreset) -> StreamTarget {
        match preset {
            QualityPreset::Auto => StreamTarget {
                bitrate_kbps: 10_000,
                max_fps: 60,
                scale_percent: 100,
            },
            QualityPreset::Ultra => StreamTarget {
                bitrate_kbps: 24_000,
                max_fps: 60,
                scale_percent: 100,
            },
            QualityPreset::Balanced => StreamTarget {
                bitrate_kbps: 8_000,
                max_fps: 30,
                scale_percent: 100,
            },
            QualityPreset::LowLatency => StreamTarget {
                bitrate_kbps: 4_000,
                max_fps: 60,
                scale_percent: 75,
            },
        }
    }

    /// Update bitrate/FPS target based on periodic (e.g. 1 Hz) QUIC connection telemetry.
    /// Returns `Some(new_target)` when an adjustment should be pushed to the encoder.
    pub fn update(&mut self, metrics: &ConnectionMetrics) -> Option<StreamTarget> {
        let delta_lost = metrics.lost_packets.saturating_sub(self.last_lost_packets);
        let delta_cong = metrics
            .congestion_events
            .saturating_sub(self.last_congestion_events);
        self.last_lost_packets = metrics.lost_packets;
        self.last_congestion_events = metrics.congestion_events;

        if self.preset != QualityPreset::Auto {
            return None;
        }

        let prev = self.current;

        // Severe congestion or high RTT -> back off quickly
        if metrics.rtt_ms > 80.0 || delta_lost >= 15 || delta_cong >= 3 {
            self.stable_ticks = 0;
            self.current.bitrate_kbps = ((self.current.bitrate_kbps as f32) * 0.72) as u32;
            self.current.bitrate_kbps = self.current.bitrate_kbps.max(1_500);
            if metrics.rtt_ms > 120.0 {
                self.current.max_fps = 30;
                self.current.scale_percent = 75;
            }
        } else if metrics.rtt_ms > 35.0 || delta_lost >= 4 || delta_cong >= 1 {
            // Mild congestion -> modest reduction
            self.stable_ticks = 0;
            self.current.bitrate_kbps = ((self.current.bitrate_kbps as f32) * 0.88) as u32;
            self.current.bitrate_kbps = self.current.bitrate_kbps.max(2_000);
        } else {
            // Healthy link -> probe upward gradually after 3 consecutive clean ticks
            self.stable_ticks += 1;
            if self.stable_ticks >= 3 {
                self.stable_ticks = 0;
                self.current.bitrate_kbps = (self.current.bitrate_kbps + 1_500).min(25_000);
                if self.current.scale_percent < 100 && metrics.rtt_ms < 20.0 {
                    self.current.scale_percent = 100;
                }
                if self.current.max_fps < 60 && metrics.rtt_ms < 25.0 {
                    self.current.max_fps = 60;
                }
            }
        }

        if self.current != prev {
            Some(self.current)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abr_backs_off_on_congestion_and_recovers_on_clean_lan() {
        let mut abr = AbrController::new(QualityPreset::Auto);
        let start_bitrate = abr.current_target().bitrate_kbps;

        let congested = ConnectionMetrics {
            rtt_ms: 130.0,
            lost_packets: 25,
            congestion_events: 4,
            ..Default::default()
        };
        let reduced = abr.update(&congested).expect("should back off");
        assert!(reduced.bitrate_kbps < start_bitrate);
        assert_eq!(reduced.max_fps, 30);
        assert_eq!(reduced.scale_percent, 75);

        let healthy = ConnectionMetrics {
            rtt_ms: 2.5,
            lost_packets: 25,
            congestion_events: 4,
            ..Default::default()
        };
        assert!(abr.update(&healthy).is_none());
        assert!(abr.update(&healthy).is_none());
        let recovered = abr.update(&healthy).expect("should recover on 3rd clean tick");
        assert!(recovered.bitrate_kbps > reduced.bitrate_kbps);
        assert_eq!(recovered.max_fps, 60);
        assert_eq!(recovered.scale_percent, 100);
    }
}
