/**
 * Auto-fading remote technical support screen annotations for the Web Controller.
 *
 * Mirrors the desktop client (`crates/entangle-app/src/annotation/mod.rs`) and protocol
 * (`crates/entangle-proto/src/support.rs`) so both ends render identical shapes, colors,
 * and hold + quadratic ease-out fade timing.
 */

export type AnnotationTool = "ellipse" | "arrow" | "freehand" | "eraser";

export interface NormalizedPoint {
  x: number;
  y: number;
}

export type AnnotationShape =
  | { kind: "ellipse"; start: NormalizedPoint; end: NormalizedPoint }
  | { kind: "arrow"; start: NormalizedPoint; end: NormalizedPoint }
  | { kind: "freehand"; points: NormalizedPoint[] };

export type RgbaColor = [number, number, number, number];

export interface AnnotationStroke {
  id: number;
  display_id: number;
  shape: AnnotationShape;
  color_rgba: RgbaColor;
  stroke_width: number;
  in_progress: boolean;
  hold_ms: number;
  fade_ms: number;
}

export interface AnnotationColorPreset {
  label: string;
  hex: string;
  rgba: RgbaColor;
}

export const MAX_ANNOTATION_POINTS = 128;
export const MAX_ACTIVE_STROKES = 256;
/** `0` means persist indefinitely until erased or cleared. */
export const DEFAULT_ANNOTATION_HOLD_MS = 0;
export const DEFAULT_ANNOTATION_FADE_MS = 0;
export const DEFAULT_ANNOTATION_STROKE_WIDTH = 4.5;
export const DEFAULT_ERASER_RADIUS = 0.022;
export const STALE_IN_PROGRESS_TIMEOUT_MS = 15_000;
export const FREEHAND_MIN_POINT_DIST = 0.004;

export const ANNOTATION_COLOR_PRESETS: readonly AnnotationColorPreset[] = [
  { label: "激光红", hex: "#EF4444", rgba: [239, 68, 68, 255] },
  { label: "琥珀黄", hex: "#F59E0B", rgba: [245, 158, 11, 255] },
  { label: "天青蓝", hex: "#38BDF8", rgba: [56, 189, 248, 255] },
  { label: "荧光绿", hex: "#22C55E", rgba: [34, 197, 94, 255] },
];

export function annotationToolLabel(tool: AnnotationTool): string {
  switch (tool) {
    case "ellipse":
      return "红圈";
    case "arrow":
      return "箭头";
    case "freehand":
      return "画笔";
    case "eraser":
      return "橡皮擦";
  }
}

export function clampNormalizedPoint(pt: NormalizedPoint): NormalizedPoint {
  return {
    x: Number.isFinite(pt.x) ? Math.max(0, Math.min(1, pt.x)) : 0.5,
    y: Number.isFinite(pt.y) ? Math.max(0, Math.min(1, pt.y)) : 0.5,
  };
}

/**
 * Append a point to a freehand stroke if it moved far enough from the last vertex
 * and has not exceeded `MAX_ANNOTATION_POINTS`. Returns `true` if added.
 */
export function appendFreehandPoint(
  points: NormalizedPoint[],
  next: NormalizedPoint,
): boolean {
  if (points.length >= MAX_ANNOTATION_POINTS) {
    return false;
  }
  const clean = clampNormalizedPoint(next);
  const last = points[points.length - 1];
  if (last && Math.hypot(last.x - clean.x, last.y - clean.y) < FREEHAND_MIN_POINT_DIST) {
    return false;
  }
  points.push(clean);
  return true;
}

export function cloneAnnotationStroke(stroke: AnnotationStroke): AnnotationStroke {
  const shape: AnnotationShape =
    stroke.shape.kind === "freehand"
      ? { kind: "freehand", points: stroke.shape.points.map((p) => ({ x: p.x, y: p.y })) }
      : stroke.shape.kind === "ellipse"
        ? {
            kind: "ellipse",
            start: { ...stroke.shape.start },
            end: { ...stroke.shape.end },
          }
        : {
            kind: "arrow",
            start: { ...stroke.shape.start },
            end: { ...stroke.shape.end },
          };
  return {
    ...stroke,
    shape,
    color_rgba: [...stroke.color_rgba] as RgbaColor,
  };
}

interface ActiveAnnotation {
  stroke: AnnotationStroke;
  updatedAtMs: number;
  completedAtMs: number | null;
}

/**
 * Compute stroke opacity in `[0, 1]`.
 * Strokes with `hold_ms === 0` persist indefinitely at full opacity until erased or cleared.
 */
export function computeAnnotationOpacity(
  stroke: AnnotationStroke,
  updatedAtMs: number,
  completedAtMs: number | null,
  nowMs: number,
): number {
  if (stroke.hold_ms === 0) {
    return 1.0;
  }

  let fadeStartMs: number;
  if (stroke.in_progress) {
    const staleAtMs = updatedAtMs + STALE_IN_PROGRESS_TIMEOUT_MS;
    if (nowMs < staleAtMs) {
      return 1.0;
    }
    fadeStartMs = staleAtMs;
  } else {
    const completed = completedAtMs ?? updatedAtMs;
    const start = completed + Math.max(500, stroke.hold_ms);
    if (nowMs <= start) {
      return 1.0;
    }
    fadeStartMs = start;
  }

  const fadeMs = Math.max(1, stroke.fade_ms);
  const elapsedMs = Math.max(0, nowMs - fadeStartMs);
  if (elapsedMs >= fadeMs) {
    return 0;
  }
  const remaining = Math.max(0, Math.min(1, 1 - elapsedMs / fadeMs));
  return remaining * remaining;
}

/**
 * Manages active screen annotations for the Web Controller preview overlay.
 */
export class AnnotationStore {
  private strokes: ActiveAnnotation[] = [];

  upsert(stroke: AnnotationStroke, nowMs = performance.now()): void {
    const copy = cloneAnnotationStroke(stroke);
    const completedAtMs = copy.in_progress ? null : nowMs;
    const existing = this.strokes.find((s) => s.stroke.id === copy.id);
    if (existing) {
      existing.stroke = copy;
      existing.updatedAtMs = nowMs;
      existing.completedAtMs = completedAtMs;
      return;
    }
    if (this.strokes.length >= MAX_ACTIVE_STROKES) {
      this.strokes.shift();
    }
    this.strokes.push({
      stroke: copy,
      updatedAtMs: nowMs,
      completedAtMs,
    });
  }

  erase(strokeIds: readonly number[]): boolean {
    if (strokeIds.length === 0) return false;
    const removeSet = new Set(strokeIds);
    const before = this.strokes.length;
    this.strokes = this.strokes.filter((s) => !removeSet.has(s.stroke.id));
    return this.strokes.length !== before;
  }

  clear(displayId: number | null): void {
    if (displayId === null) {
      this.strokes = [];
    } else {
      this.strokes = this.strokes.filter((s) => s.stroke.display_id !== displayId);
    }
  }

  clearAll(): void {
    this.strokes = [];
  }

  isEmpty(): boolean {
    return this.strokes.length === 0;
  }

  /** Returns `true` only if any stored stroke uses finite auto-fade timing (`hold_ms > 0`). */
  hasExpiringStrokes(): boolean {
    return this.strokes.some((s) => s.stroke.hold_ms > 0);
  }

  /**
   * Hit-test strokes on `displayId` touched by an eraser drag segment `(from -> to)`.
   */
  hitTestIds(
    displayId: number,
    from: NormalizedPoint,
    to: NormalizedPoint,
    aspectRatio: number,
    hitRadius = DEFAULT_ERASER_RADIUS,
  ): number[] {
    const aspect = Number.isFinite(aspectRatio) && aspectRatio > 0.1 ? aspectRatio : 16 / 9;
    const radius = Math.max(0.006, Math.min(0.12, hitRadius));
    const segLen = Math.hypot((to.x - from.x) * aspect, to.y - from.y);
    const steps = Math.max(1, Math.min(32, Math.ceil(segLen / (radius * 0.5))));

    const hitIds: number[] = [];
    for (const entry of this.strokes) {
      if (entry.stroke.display_id !== displayId) continue;
      const strokePad = Math.max(0.002, Math.min(0.02, entry.stroke.stroke_width / 900));
      const tol = radius + strokePad;
      let touched = false;
      for (let i = 0; i <= steps; i++) {
        const t = i / steps;
        const px = from.x + (to.x - from.x) * t;
        const py = from.y + (to.y - from.y) * t;
        if (pointHitsShape(entry.stroke.shape, px, py, aspect, tol)) {
          touched = true;
          break;
        }
      }
      if (touched) {
        hitIds.push(entry.stroke.id);
      }
    }
    return hitIds;
  }

  /** Remove fully faded strokes and return whether any strokes remain active. */
  pruneExpired(nowMs = performance.now()): boolean {
    this.strokes = this.strokes.filter(
      (s) => computeAnnotationOpacity(s.stroke, s.updatedAtMs, s.completedAtMs, nowMs) > 0.002,
    );
    return this.strokes.length > 0;
  }

  /** Return visible `(stroke, opacity)` pairs for `displayId` at `nowMs`. */
  activeForDisplay(
    displayId: number,
    nowMs = performance.now(),
  ): Array<{ stroke: AnnotationStroke; opacity: number }> {
    const result: Array<{ stroke: AnnotationStroke; opacity: number }> = [];
    for (const entry of this.strokes) {
      if (entry.stroke.display_id !== displayId) continue;
      const opacity = computeAnnotationOpacity(
        entry.stroke,
        entry.updatedAtMs,
        entry.completedAtMs,
        nowMs,
      );
      if (opacity > 0.002) {
        result.push({ stroke: entry.stroke, opacity });
      }
    }
    return result;
  }
}

/**
 * Render active annotations onto a 2D overlay canvas covering the remote video frame.
 */
export function renderAnnotationsToCanvas(
  canvas: HTMLCanvasElement,
  strokes: Array<{ stroke: AnnotationStroke; opacity: number }>,
  cssWidth: number,
  cssHeight: number,
  dpr = window.devicePixelRatio || 1,
): void {
  const safeDpr = Math.max(1, Math.min(2, dpr));
  const targetW = Math.max(1, Math.round(cssWidth * safeDpr));
  const targetH = Math.max(1, Math.round(cssHeight * safeDpr));

  if (canvas.width !== targetW || canvas.height !== targetH) {
    canvas.width = targetW;
    canvas.height = targetH;
  }

  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.clearRect(0, 0, targetW, targetH);

  if (strokes.length === 0 || cssWidth <= 0 || cssHeight <= 0) {
    return;
  }

  ctx.save();
  ctx.scale(safeDpr, safeDpr);

  // Match desktop SDF rasterizer proportion relative to ~900px reference height
  const resScale = Math.max(0.75, Math.min(2.25, cssHeight / 900));

  for (const { stroke, opacity } of strokes) {
    const baseAlpha = (stroke.color_rgba[3] / 255) * Math.max(0, Math.min(1, opacity));
    if (baseAlpha <= 0.002) continue;

    const [r, g, b] = stroke.color_rgba;
    const strokeCss = `rgba(${r}, ${g}, ${b}, 1)`;
    const lineWidth = Math.max(2.5, Math.min(36, stroke.stroke_width * resScale));
    const haloWidth = lineWidth + Math.max(3, lineWidth * 0.65);

    ctx.save();
    ctx.globalAlpha = baseAlpha;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";

    if (stroke.shape.kind === "ellipse") {
      drawEllipseStroke(
        ctx,
        stroke.shape.start.x * cssWidth,
        stroke.shape.start.y * cssHeight,
        stroke.shape.end.x * cssWidth,
        stroke.shape.end.y * cssHeight,
        strokeCss,
        lineWidth,
        haloWidth,
      );
    } else if (stroke.shape.kind === "arrow") {
      drawArrowStroke(
        ctx,
        stroke.shape.start.x * cssWidth,
        stroke.shape.start.y * cssHeight,
        stroke.shape.end.x * cssWidth,
        stroke.shape.end.y * cssHeight,
        strokeCss,
        lineWidth,
        haloWidth,
      );
    } else if (stroke.shape.kind === "freehand") {
      drawFreehandStroke(
        ctx,
        stroke.shape.points,
        cssWidth,
        cssHeight,
        strokeCss,
        lineWidth,
        haloWidth,
      );
    }

    ctx.restore();
  }

  ctx.restore();
}

function drawEllipseStroke(
  ctx: CanvasRenderingContext2D,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  color: string,
  lineWidth: number,
  haloWidth: number,
): void {
  const cx = (x0 + x1) * 0.5;
  const cy = (y0 + y1) * 0.5;
  const rx = Math.max(3, Math.abs(x1 - x0) * 0.5);
  const ry = Math.max(3, Math.abs(y1 - y0) * 0.5);

  ctx.beginPath();
  ctx.ellipse(cx, cy, rx, ry, 0, 0, Math.PI * 2);
  ctx.strokeStyle = "rgba(8, 12, 22, 0.58)";
  ctx.lineWidth = haloWidth;
  ctx.stroke();

  ctx.strokeStyle = color;
  ctx.lineWidth = lineWidth;
  ctx.stroke();
}

function drawArrowStroke(
  ctx: CanvasRenderingContext2D,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  color: string,
  lineWidth: number,
  haloWidth: number,
): void {
  const dx = x1 - x0;
  const dy = y1 - y0;
  const len = Math.hypot(dx, dy);

  if (len < 2) {
    // Tiny click: render crisp laser target dot
    const radius = Math.max(4, lineWidth * 0.85);
    ctx.beginPath();
    ctx.arc(x0, y0, radius + 2, 0, Math.PI * 2);
    ctx.fillStyle = "rgba(8, 12, 22, 0.55)";
    ctx.fill();

    ctx.beginPath();
    ctx.arc(x0, y0, radius, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
    return;
  }

  const ux = dx / len;
  const uy = dy / len;
  const nx = -uy;
  const ny = ux;

  const headLen = Math.min(len * 0.45, Math.max(14, lineWidth * 3.6));
  const headHalfW = headLen * 0.52;
  const baseX = x1 - ux * headLen;
  const baseY = y1 - uy * headLen;
  const leftX = baseX + nx * headHalfW;
  const leftY = baseY + ny * headHalfW;
  const rightX = baseX - nx * headHalfW;
  const rightY = baseY - ny * headHalfW;

  // Shaft with dark contrast halo
  const shaftEndX = x1 - ux * (headLen * 0.72);
  const shaftEndY = y1 - uy * (headLen * 0.72);

  ctx.beginPath();
  ctx.moveTo(x0, y0);
  ctx.lineTo(shaftEndX, shaftEndY);
  ctx.strokeStyle = "rgba(8, 12, 22, 0.58)";
  ctx.lineWidth = haloWidth;
  ctx.stroke();

  // Arrowhead dark halo
  ctx.beginPath();
  ctx.moveTo(x1, y1);
  ctx.lineTo(leftX, leftY);
  ctx.lineTo(rightX, rightY);
  ctx.closePath();
  ctx.strokeStyle = "rgba(8, 12, 22, 0.58)";
  ctx.lineWidth = Math.max(3, lineWidth * 0.7);
  ctx.stroke();

  // Shaft foreground
  ctx.beginPath();
  ctx.moveTo(x0, y0);
  ctx.lineTo(shaftEndX, shaftEndY);
  ctx.strokeStyle = color;
  ctx.lineWidth = lineWidth;
  ctx.stroke();

  // Arrowhead foreground
  ctx.beginPath();
  ctx.moveTo(x1, y1);
  ctx.lineTo(leftX, leftY);
  ctx.lineTo(rightX, rightY);
  ctx.closePath();
  ctx.fillStyle = color;
  ctx.fill();
}

function drawFreehandStroke(
  ctx: CanvasRenderingContext2D,
  points: NormalizedPoint[],
  cssWidth: number,
  cssHeight: number,
  color: string,
  lineWidth: number,
  haloWidth: number,
): void {
  if (points.length === 0) return;

  if (points.length === 1) {
    const x = points[0].x * cssWidth;
    const y = points[0].y * cssHeight;
    const r = Math.max(2.5, lineWidth * 0.55);
    ctx.beginPath();
    ctx.arc(x, y, r + 1.5, 0, Math.PI * 2);
    ctx.fillStyle = "rgba(8, 12, 22, 0.55)";
    ctx.fill();

    ctx.beginPath();
    ctx.arc(x, y, r, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
    return;
  }

  const tracePath = () => {
    ctx.beginPath();
    const p0x = points[0].x * cssWidth;
    const p0y = points[0].y * cssHeight;
    ctx.moveTo(p0x, p0y);

    if (points.length === 2) {
      ctx.lineTo(points[1].x * cssWidth, points[1].y * cssHeight);
      return;
    }

    for (let i = 1; i < points.length - 1; i++) {
      const cx = points[i].x * cssWidth;
      const cy = points[i].y * cssHeight;
      const nx = points[i + 1].x * cssWidth;
      const ny = points[i + 1].y * cssHeight;
      ctx.quadraticCurveTo(cx, cy, (cx + nx) * 0.5, (cy + ny) * 0.5);
    }
    const last = points[points.length - 1];
    ctx.lineTo(last.x * cssWidth, last.y * cssHeight);
  };

  tracePath();
  ctx.strokeStyle = "rgba(8, 12, 22, 0.58)";
  ctx.lineWidth = haloWidth;
  ctx.stroke();

  tracePath();
  ctx.strokeStyle = color;
  ctx.lineWidth = lineWidth;
  ctx.stroke();
}

function pointToSegmentDist(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number,
): number {
  const abx = bx - ax;
  const aby = by - ay;
  const lenSq = abx * abx + aby * aby;
  if (lenSq <= 1e-8) {
    return Math.hypot(px - ax, py - ay);
  }
  const t = Math.max(0, Math.min(1, ((px - ax) * abx + (py - ay) * aby) / lenSq));
  return Math.hypot(px - (ax + abx * t), py - (ay + aby * t));
}

function pointHitsShape(
  shape: AnnotationShape,
  px: number,
  py: number,
  aspect: number,
  tol: number,
): boolean {
  const spx = px * aspect;
  const spy = py;
  if (shape.kind === "ellipse") {
    const cx = (shape.start.x + shape.end.x) * 0.5 * aspect;
    const cy = (shape.start.y + shape.end.y) * 0.5;
    const rx = Math.abs(shape.end.x - shape.start.x) * 0.5 * aspect;
    const ry = Math.abs(shape.end.y - shape.start.y) * 0.5;
    if (rx < 0.004 && ry < 0.004) {
      return Math.hypot(spx - cx, spy - cy) <= tol;
    }
    if (rx < 0.004) {
      return pointToSegmentDist(spx, spy, cx, cy - ry, cx, cy + ry) <= tol;
    }
    if (ry < 0.004) {
      return pointToSegmentDist(spx, spy, cx - rx, cy, cx + rx, cy) <= tol;
    }
    const dx = spx - cx;
    const dy = spy - cy;
    const k = Math.hypot(dx / rx, dy / ry);
    if (k < 1e-5) {
      return Math.min(rx, ry) <= tol;
    }
    const gx = dx / (rx * rx);
    const gy = dy / (ry * ry);
    const grad = Math.hypot(gx, gy);
    if (grad <= 1e-6) {
      return Math.min(rx, ry) <= tol;
    }
    const dist = (Math.abs(k - 1) * k) / grad;
    return dist <= tol;
  }
  if (shape.kind === "arrow") {
    const ax = shape.start.x * aspect;
    const ay = shape.start.y;
    const bx = shape.end.x * aspect;
    const by = shape.end.y;
    if (pointToSegmentDist(spx, spy, ax, ay, bx, by) <= tol) {
      return true;
    }
    return Math.hypot(spx - bx, spy - by) <= tol + 0.014;
  }
  const pts = shape.points;
  if (pts.length === 0) return false;
  if (pts.length === 1) {
    return Math.hypot(spx - pts[0].x * aspect, spy - pts[0].y) <= tol;
  }
  for (let i = 0; i < pts.length - 1; i++) {
    const d = pointToSegmentDist(
      spx,
      spy,
      pts[i].x * aspect,
      pts[i].y,
      pts[i + 1].x * aspect,
      pts[i + 1].y,
    );
    if (d <= tol) return true;
  }
  return false;
}
