//! Shared screen annotation state, auto-fade lifecycle, SDF rasterizer, and native host overlays.

pub mod overlay;
pub mod raster;

use std::time::{Duration, Instant};

use entangle_proto::{
    AnnotationCommand, AnnotationShape, AnnotationStroke, DEFAULT_ANNOTATION_COLOR_RGBA,
    NormalizedPoint,
};

/// Maximum number of concurrent strokes retained in one store (bounds draw & memory cost).
const MAX_ACTIVE_STROKES: usize = 256;

/// Default normalized eraser brush radius (in screen-height units).
pub const DEFAULT_ERASER_RADIUS: f32 = 0.022;

/// Safety cap for legacy auto-fading (`hold_ms > 0`) in-progress strokes that stop updating.
const STALE_IN_PROGRESS_TIMEOUT: Duration = Duration::from_secs(15);

/// Interactive drawing tool selectable in the Controller annotation bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotationTool {
    #[default]
    Ellipse,
    Arrow,
    Freehand,
    Eraser,
}

impl AnnotationTool {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ellipse => "红圈",
            Self::Arrow => "箭头",
            Self::Freehand => "画笔",
            Self::Eraser => "橡皮擦",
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
    /// Whether this stroke has a finite auto-fade lifetime (`hold_ms > 0`).
    pub fn is_expiring(&self) -> bool {
        self.stroke.hold_ms > 0
    }

    /// Compute current opacity in `[0.0, 1.0]`.
    /// Strokes with `hold_ms == 0` persist at full opacity until erased or cleared.
    pub fn opacity_at(&self, now: Instant) -> f32 {
        if self.stroke.hold_ms == 0 {
            return 1.0;
        }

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

/// Manages active screen annotations (used identically on both Controller & Host).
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
            AnnotationCommand::Erase { stroke_ids } => {
                self.strokes.retain(|s| !stroke_ids.contains(&s.stroke.id));
            }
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

    /// Returns `true` only if any stored stroke uses finite auto-fade timing (`hold_ms > 0`).
    pub fn has_expiring_strokes(&self) -> bool {
        self.strokes.iter().any(ActiveAnnotation::is_expiring)
    }

    /// Hit-test strokes on `display_id` touched by an eraser segment `(from -> to)`.
    ///
    /// `aspect_ratio` is `display_width / display_height` (defaults cleanly if non-finite)
    /// so the eraser radius stays circular across ultrawide/portrait screens.
    pub fn hit_test_ids(
        &self,
        display_id: u32,
        from: NormalizedPoint,
        to: NormalizedPoint,
        aspect_ratio: f32,
        hit_radius: f32,
    ) -> Vec<u64> {
        let aspect = if aspect_ratio.is_finite() && aspect_ratio > 0.1 {
            aspect_ratio
        } else {
            16.0 / 9.0
        };
        let radius = hit_radius.clamp(0.006, 0.12);
        let seg_len = ((to.x - from.x) * aspect).hypot(to.y - from.y);
        let steps = ((seg_len / (radius * 0.5)).ceil() as usize).clamp(1, 32);

        let mut hit_ids = Vec::new();
        for entry in &self.strokes {
            if entry.stroke.display_id != display_id {
                continue;
            }
            let stroke_pad = (entry.stroke.stroke_width / 900.0).clamp(0.002, 0.02);
            let tol = radius + stroke_pad;
            let mut touched = false;
            for i in 0..=steps {
                let t = (i as f32) / (steps as f32);
                let px = from.x + (to.x - from.x) * t;
                let py = from.y + (to.y - from.y) * t;
                if point_hits_shape(&entry.stroke.shape, px, py, aspect, tol) {
                    touched = true;
                    break;
                }
            }
            if touched {
                hit_ids.push(entry.stroke.id);
            }
        }
        hit_ids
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

fn point_to_segment_dist(
    px: f32,
    py: f32,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-8 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0);
    let proj_x = ax + abx * t;
    let proj_y = ay + aby * t;
    (px - proj_x).hypot(py - proj_y)
}

fn point_hits_shape(
    shape: &AnnotationShape,
    px: f32,
    py: f32,
    aspect: f32,
    tol: f32,
) -> bool {
    let spx = px * aspect;
    let spy = py;
    match shape {
        AnnotationShape::Ellipse { start, end } => {
            let cx = (start.x + end.x) * 0.5 * aspect;
            let cy = (start.y + end.y) * 0.5;
            let rx = (end.x - start.x).abs() * 0.5 * aspect;
            let ry = (end.y - start.y).abs() * 0.5;
            if rx < 0.004 && ry < 0.004 {
                return (spx - cx).hypot(spy - cy) <= tol;
            }
            if rx < 0.004 {
                return point_to_segment_dist(spx, spy, cx, cy - ry, cx, cy + ry) <= tol;
            }
            if ry < 0.004 {
                return point_to_segment_dist(spx, spy, cx - rx, cy, cx + rx, cy) <= tol;
            }
            let dx = spx - cx;
            let dy = spy - cy;
            let k = (dx / rx).hypot(dy / ry);
            if k < 1e-5 {
                return rx.min(ry) <= tol;
            }
            let gx = dx / (rx * rx);
            let gy = dy / (ry * ry);
            let grad = gx.hypot(gy);
            if grad <= 1e-6 {
                return rx.min(ry) <= tol;
            }
            let dist = ((k - 1.0).abs() * k) / grad;
            dist <= tol
        }
        AnnotationShape::Arrow { start, end } => {
            let ax = start.x * aspect;
            let ay = start.y;
            let bx = end.x * aspect;
            let by = end.y;
            if point_to_segment_dist(spx, spy, ax, ay, bx, by) <= tol {
                return true;
            }
            // Also check arrowhead wing area near the tip
            (spx - bx).hypot(spy - by) <= tol + 0.014
        }
        AnnotationShape::Freehand { points } => {
            if points.is_empty() {
                return false;
            }
            if points.len() == 1 {
                return (spx - points[0].x * aspect).hypot(spy - points[0].y) <= tol;
            }
            for w in points.windows(2) {
                let d = point_to_segment_dist(
                    spx,
                    spy,
                    w[0].x * aspect,
                    w[0].y,
                    w[1].x * aspect,
                    w[1].y,
                );
                if d <= tol {
                    return true;
                }
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn persistent_stroke(id: u64, display_id: u32, shape: AnnotationShape) -> AnnotationStroke {
        AnnotationStroke {
            id,
            display_id,
            shape,
            color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
            stroke_width: 4.5,
            in_progress: false,
            hold_ms: 0,
            fade_ms: 0,
        }
    }

    #[test]
    fn persistent_strokes_never_expire_and_can_be_erased_or_cleared() {
        let t0 = Instant::now();
        let mut store = AnnotationStore::default();
        store.apply_command(
            AnnotationCommand::Upsert(persistent_stroke(
                1,
                1,
                AnnotationShape::Ellipse {
                    start: NormalizedPoint::new(0.2, 0.2),
                    end: NormalizedPoint::new(0.6, 0.6),
                },
            )),
            t0,
        );
        store.apply_command(
            AnnotationCommand::Upsert(persistent_stroke(
                2,
                1,
                AnnotationShape::Arrow {
                    start: NormalizedPoint::new(0.1, 0.8),
                    end: NormalizedPoint::new(0.4, 0.8),
                },
            )),
            t0,
        );
        store.apply_command(
            AnnotationCommand::Upsert(persistent_stroke(
                3,
                1,
                AnnotationShape::Freehand {
                    points: vec![
                        NormalizedPoint::new(0.75, 0.2),
                        NormalizedPoint::new(0.85, 0.4),
                    ],
                },
            )),
            t0,
        );

        assert!(!store.has_expiring_strokes());
        // Still full opacity hours later
        let later = t0 + Duration::from_secs(3600);
        assert!(store.prune_expired(later));
        assert_eq!(store.active_for_display(1, later).len(), 3);
        assert_eq!(store.active_for_display(1, later)[0].1, 1.0);

        // Clicking inside the large ellipse center does NOT erase its outline
        assert!(store
            .hit_test_ids(
                1,
                NormalizedPoint::new(0.4, 0.4),
                NormalizedPoint::new(0.4, 0.4),
                16.0 / 9.0,
                DEFAULT_ERASER_RADIUS,
            )
            .is_empty());

        // Sweeping over the ellipse top edge hits stroke 1
        assert_eq!(
            store.hit_test_ids(
                1,
                NormalizedPoint::new(0.4, 0.18),
                NormalizedPoint::new(0.4, 0.22),
                16.0 / 9.0,
                DEFAULT_ERASER_RADIUS,
            ),
            vec![1]
        );
        // Sweeping across the arrow hits stroke 2
        assert_eq!(
            store.hit_test_ids(
                1,
                NormalizedPoint::new(0.25, 0.78),
                NormalizedPoint::new(0.25, 0.82),
                16.0 / 9.0,
                DEFAULT_ERASER_RADIUS,
            ),
            vec![2]
        );
        // Touching the freehand segment hits stroke 3
        assert_eq!(
            store.hit_test_ids(
                1,
                NormalizedPoint::new(0.8, 0.3),
                NormalizedPoint::new(0.8, 0.3),
                16.0 / 9.0,
                DEFAULT_ERASER_RADIUS,
            ),
            vec![3]
        );

        // Erase only stroke 2
        store.apply_command(AnnotationCommand::Erase { stroke_ids: vec![2] }, later);
        let remaining: Vec<u64> = store
            .active_for_display(1, later)
            .into_iter()
            .map(|(s, _)| s.id)
            .collect();
        assert_eq!(remaining, vec![1, 3]);

        // Clear all removes everything
        store.apply_command(AnnotationCommand::Clear { display_id: None }, later);
        assert!(store.is_empty());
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
