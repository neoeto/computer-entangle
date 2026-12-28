//! Shared screen annotation state, auto-fade lifecycle, SDF rasterizer, and native host overlays.

pub mod overlay;
pub mod raster;

use std::time::{Duration, Instant};

use entangle_proto::{AnnotationCommand, AnnotationStroke, DEFAULT_ANNOTATION_COLOR_RGBA};

/// Maximum number of concurrent strokes retained in one store (bounds draw & memory cost).
const MAX_ACTIVE_STROKES: usize = 64;

/// Safety cap: if an `in_progress` stroke stops receiving updates (e.g. abrupt drop),
/// begin fading it automatically after 15 seconds so nothing gets stuck on screen.
const STALE_IN_PROGRESS_TIMEOUT: Duration = Duration::from_secs(15);

/// Interactive drawing tool selectable in the Controller annotation bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotationTool {
    #[default]
    Ellipse,
    Arrow,
    Freehand,
}

impl AnnotationTool {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ellipse => "红圈",
            Self::Arrow => "箭头",
            Self::Freehand => "画笔",
        }
    }
}

/// Curated high-visibility annotation color presets `(label, rgba)`.
pub const ANNOTATION_COLOR_PRESETS: &[(&str, [u8; 4])] = &[
    ("激光红", DEFAULT_ANNOTATION_COLOR_RGBA), // #EF4444
    ("琥珀黄", [245, 158, 11, 255]),           // #F59E0B
    ("天青蓝", [56, 189, 248, 255]),           // #38BDF8
    ("荧光绿", [34, 197, 94, 255]),            // #22C55E
];

#[derive(Debug, Clone)]
pub struct ActiveAnnotation {
    pub stroke: AnnotationStroke,
    pub updated_at: Instant,
    pub completed_at: Option<Instant>,
}

impl ActiveAnnotation {
    /// Compute current opacity in `[0.0, 1.0]` using hold + quadratic ease-out fade curve.
    pub fn opacity_at(&self, now: Instant) -> f32 {
        let fade_start = if self.stroke.in_progress {
            let stale_at = self.updated_at + STALE_IN_PROGRESS_TIMEOUT;
            if now < stale_at {
                return 1.0;
            }
            stale_at
        } else {
            let completed = self.completed_at.unwrap_or(self.updated_at);
            let hold = Duration::from_millis(u64::from(self.stroke.hold_ms));
            let start = completed + hold;
            if now <= start {
                return 1.0;
            }
            start
        };

        let fade_ms = self.stroke.fade_ms.max(1) as f32;
        let elapsed_ms = now.saturating_duration_since(fade_start).as_secs_f32() * 1000.0;
        if elapsed_ms >= fade_ms {
            0.0
        } else {
            let remaining = (1.0 - elapsed_ms / fade_ms).clamp(0.0, 1.0);
            // Smooth ease-out fade
            remaining * remaining
        }
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        self.opacity_at(now) <= 0.002
    }
}

/// Manages active auto-fading screen annotations (used identically on both Controller & Host).
#[derive(Debug, Default)]
pub struct AnnotationStore {
    strokes: Vec<ActiveAnnotation>,
}

impl AnnotationStore {
    pub fn apply_command(&mut self, command: AnnotationCommand, now: Instant) {
        match command {
            AnnotationCommand::Upsert(stroke) => {
                let Some(stroke) = stroke.sanitized() else {
                    return;
                };
                let completed_at = if stroke.in_progress { None } else { Some(now) };
                if let Some(existing) = self.strokes.iter_mut().find(|s| s.stroke.id == stroke.id) {
                    existing.stroke = stroke;
                    existing.updated_at = now;
                    existing.completed_at = completed_at;
                } else {
                    if self.strokes.len() >= MAX_ACTIVE_STROKES {
                        self.strokes.remove(0);
                    }
                    self.strokes.push(ActiveAnnotation {
                        stroke,
                        updated_at: now,
                        completed_at,
                    });
                }
            }
            AnnotationCommand::Clear { display_id } => match display_id {
                Some(id) => self.strokes.retain(|s| s.stroke.display_id != id),
                None => self.strokes.clear(),
            },
        }
    }

    pub fn clear_all(&mut self) {
        self.strokes.clear();
    }

    /// Remove fully faded strokes and return whether any strokes remain active.
    pub fn prune_expired(&mut self, now: Instant) -> bool {
        self.strokes.retain(|s| !s.is_expired(now));
        !self.strokes.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }

    /// Return `(stroke, opacity)` pairs currently visible on `display_id`.
    pub fn active_for_display(
        &self,
        display_id: u32,
        now: Instant,
    ) -> Vec<(&AnnotationStroke, f32)> {
        self.strokes
            .iter()
            .filter(|s| s.stroke.display_id == display_id)
            .filter_map(|s| {
                let alpha = s.opacity_at(now);
                (alpha > 0.002).then_some((&s.stroke, alpha))
            })
            .collect()
    }

    /// Distinct display IDs that currently have at least one active stroke.
    pub fn active_display_ids(&self, now: Instant) -> Vec<u32> {
        let mut ids = Vec::new();
        for s in &self.strokes {
            if !s.is_expired(now) && !ids.contains(&s.stroke.display_id) {
                ids.push(s.stroke.display_id);
            }
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entangle_proto::{AnnotationShape, NormalizedPoint};

    fn sample_stroke(id: u64, display_id: u32, in_progress: bool) -> AnnotationStroke {
        AnnotationStroke {
            id,
            display_id,
            shape: AnnotationShape::Ellipse {
                start: NormalizedPoint::new(0.2, 0.2),
                end: NormalizedPoint::new(0.5, 0.5),
            },
            color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
            stroke_width: 4.5,
            in_progress,
            hold_ms: 3_000,
            fade_ms: 1_000,
        }
    }

    #[test]
    fn hold_and_fade_lifecycle_works_accurately() {
        let t0 = Instant::now();
        let mut store = AnnotationStore::default();
        store.apply_command(AnnotationCommand::Upsert(sample_stroke(1, 10, true)), t0);
        // While dragging: full opacity even after 5 seconds
        assert_eq!(store.active_for_display(10, t0 + Duration::from_secs(5))[0].1, 1.0);
        // Safety stale timeout kicks in after 15s + fade_ms
        assert!(store.active_for_display(10, t0 + Duration::from_secs(17)).is_empty());

        // Complete the stroke at t0 + 1s
        let t_done = t0 + Duration::from_secs(1);
        store.apply_command(
            AnnotationCommand::Upsert(sample_stroke(1, 10, false)),
            t_done,
        );
        // During hold phase (0..3s): opacity stays 1.0
        assert_eq!(
            store.active_for_display(10, t_done + Duration::from_millis(2900))[0].1,
            1.0
        );
        // Mid-fade (3.5s -> 50% fade elapsed): quadratic ease-out = 0.25
        let mid_alpha = store.active_for_display(10, t_done + Duration::from_millis(3500))[0].1;
        assert!((mid_alpha - 0.25).abs() < 0.02, "mid_alpha={mid_alpha}");
        // After hold + fade (4.1s): expired and pruned
        assert!(!store.prune_expired(t_done + Duration::from_millis(4100)));
        assert!(store.is_empty());
    }

    #[test]
    fn clear_display_respects_display_isolation() {
        let t0 = Instant::now();
        let mut store = AnnotationStore::default();
        store.apply_command(AnnotationCommand::Upsert(sample_stroke(1, 1, false)), t0);
        store.apply_command(AnnotationCommand::Upsert(sample_stroke(2, 2, false)), t0);
        store.apply_command(AnnotationCommand::Clear { display_id: Some(1) }, t0);
        assert!(store.active_for_display(1, t0).is_empty());
        assert_eq!(store.active_for_display(2, t0).len(), 1);
    }
}
