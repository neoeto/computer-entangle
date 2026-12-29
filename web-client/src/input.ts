/**
 * Browser pointer, wheel, keyboard, IME, and touch input capture mapped cleanly to
 * Computer Entangle's normalized coordinate space & W3C `KeyboardEvent.code` protocol.
 */

export type ClientOs = "macos" | "windows" | "linux" | "other";

export function detectBrowserOs(): ClientOs {
  const ua = typeof navigator !== "undefined" ? navigator.userAgent.toLowerCase() : "";
  if (ua.includes("mac os") || ua.includes("macintosh")) return "macos";
  if (ua.includes("windows")) return "windows";
  if (ua.includes("linux") && !ua.includes("android")) return "linux";
  return "other";
}

export function mapMouseButton(button: number): string | null {
  switch (button) {
    case 0:
      return "left";
    case 1:
      return "middle";
    case 2:
      return "right";
    case 3:
      return "back";
    case 4:
      return "forward";
    default:
      return null;
  }
}

export interface RectLike {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * Map viewport client coordinates `(clientX, clientY)` onto `[0.0, 1.0]` normalized display space
 * inside the rendered video canvas rect.
 */
export function mapClientCoordsToNormalized(
  clientX: number,
  clientY: number,
  rect: RectLike,
): { nx: number; ny: number } | null {
  if (rect.width <= 0 || rect.height <= 0) {
    return null;
  }
  const nx = (clientX - rect.left) / rect.width;
  const ny = (clientY - rect.top) / rect.height;
  return {
    nx: Math.max(0, Math.min(1, nx)),
    ny: Math.max(0, Math.min(1, ny)),
  };
}

const SUPPORTED_W3C_CODES = new Set([
  "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ",
  "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT",
  "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
  "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
  "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
  "Escape", "Tab", "CapsLock", "Space", "Enter", "NumpadEnter", "Backspace", "Delete", "Insert",
  "Home", "End", "PageUp", "PageDown", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
  "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon", "Quote",
  "Backquote", "Comma", "Period", "Slash",
  "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight", "AltLeft", "AltRight",
  "MetaLeft", "MetaRight", "OSLeft", "OSRight",
]);

export function isSupportedW3cKeyCode(code: string): boolean {
  return SUPPORTED_W3C_CODES.has(code);
}

export type ScrollUnitStr = "pixel" | "line";
export type GesturePhaseStr = "none" | "may_begin" | "began" | "changed" | "ended" | "cancelled";

export interface WheelClassification {
  kind: "pinch" | "scroll";
  dx: number;
  dy: number;
  unit: ScrollUnitStr;
  pinchDelta: number;
}

/**
 * Classify a browser `WheelEvent` into either a trackpad pinch-to-zoom (`ctrlKey === true`)
 * or a smooth pixel / discrete line scroll preserving exact sub-pixel deltas.
 */
export function classifyWheelEvent(e: {
  ctrlKey: boolean;
  deltaMode: number;
  deltaX: number;
  deltaY: number;
}): WheelClassification {
  if (e.ctrlKey) {
    // Chrome, Edge, Firefox, and Safari emit synthetic Ctrl+Wheel for trackpad 2-finger pinch.
    const pinchDelta = Math.max(-0.5, Math.min(0.5, -e.deltaY * 0.01));
    return { kind: "pinch", dx: 0, dy: 0, unit: "pixel", pinchDelta };
  }
  const unit: ScrollUnitStr = e.deltaMode === 1 ? "line" : "pixel";
  if (unit === "line") {
    return {
      kind: "scroll",
      dx: Math.max(-12, Math.min(12, e.deltaX)),
      dy: Math.max(-12, Math.min(12, -e.deltaY)),
      unit,
      pinchDelta: 0,
    };
  }
  return {
    kind: "scroll",
    dx: Math.max(-400, Math.min(400, e.deltaX)),
    dy: Math.max(-400, Math.min(400, -e.deltaY)),
    unit,
    pinchDelta: 0,
  };
}

/** Compute incremental magnification delta between consecutive two-finger touch distances. */
export function computeTouchPinchDelta(prevDist: number, currDist: number): number {
  if (prevDist <= 1 || currDist <= 1) return 0;
  return Math.max(-1.0, Math.min(1.0, currDist / prevDist - 1.0));
}

export interface InputCallbacks {
  isViewOnly: () => boolean;
  isModalOpen: () => boolean;
  getKeyMapMode: () => "smart" | "raw";
  getActiveDisplayId: () => number;
  sendMouseMove: (displayId: number, nx: number, ny: number) => void;
  sendMouseButton: (
    displayId: number,
    nx: number,
    ny: number,
    button: string,
    pressed: boolean,
  ) => void;
  sendMouseWheel: (dx: number, dy: number) => void;
  sendSmoothScroll?: (
    displayId: number,
    nx: number,
    ny: number,
    dx: number,
    dy: number,
    unit: ScrollUnitStr,
    phase?: GesturePhaseStr,
  ) => void;
  sendPinchGesture?: (
    displayId: number,
    nx: number,
    ny: number,
    delta: number,
    phase: GesturePhaseStr,
  ) => void;
  sendNavigateGesture?: (
    displayId: number,
    nx: number,
    ny: number,
    direction: "back" | "forward",
  ) => void;
  sendKey: (code: string, pressed: boolean, mode: "smart" | "raw") => void;
  sendTextInput: (text: string) => void;
  sendReleaseAll: () => void;
}

/**
 * Attach pointer, wheel, keyboard, IME, and touch handlers to the remote desktop canvas.
 * Returns a cleanup disposer.
 */
export function attachCanvasInput(
  canvas: HTMLCanvasElement,
  imeInput: HTMLInputElement,
  cb: InputCallbacks,
): () => void {
  let lastMoveSent = 0;
  let isComposing = false;
  let longPressTimer: number | null = null;
  let lastTouchMid: { x: number; y: number } | null = null;
  let lastTouchDist: number | null = null;
  let touchPinchActive = false;
  let wheelPinchActive = false;
  let wheelPinchEndTimer: number | null = null;
  let lastPinchCoords = { nx: 0.5, ny: 0.5 };
  let safariGestureActive = false;
  let safariPrevScale = 1.0;

  const focusSurface = () => {
    if (!cb.isModalOpen()) {
      imeInput.focus({ preventScroll: true });
    }
  };

  const onPointerMove = (e: PointerEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    const now = performance.now();
    if (now - lastMoveSent < 8 && e.buttons === 0) return; // ~120Hz throttle when hovering
    lastMoveSent = now;
    const coords = mapClientCoordsToNormalized(e.clientX, e.clientY, canvas.getBoundingClientRect());
    if (coords) {
      cb.sendMouseMove(cb.getActiveDisplayId(), coords.nx, coords.ny);
    }
  };

  const onPointerDown = (e: PointerEvent) => {
    focusSurface();
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (e.pointerType === "touch") return; // handled by touch handlers for long-press/scroll
    e.preventDefault();
    const btn = mapMouseButton(e.button);
    const coords = mapClientCoordsToNormalized(e.clientX, e.clientY, canvas.getBoundingClientRect());
    if (btn && coords) {
      canvas.setPointerCapture?.(e.pointerId);
      cb.sendMouseButton(cb.getActiveDisplayId(), coords.nx, coords.ny, btn, true);
    }
  };

  const onPointerUp = (e: PointerEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (e.pointerType === "touch") return;
    e.preventDefault();
    const btn = mapMouseButton(e.button);
    const coords = mapClientCoordsToNormalized(e.clientX, e.clientY, canvas.getBoundingClientRect());
    if (btn && coords) {
      cb.sendMouseButton(cb.getActiveDisplayId(), coords.nx, coords.ny, btn, false);
    }
  };

  const onWheel = (e: WheelEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    e.preventDefault();
    const coords = mapClientCoordsToNormalized(e.clientX, e.clientY, canvas.getBoundingClientRect()) ?? {
      nx: 0.5,
      ny: 0.5,
    };
    const classified = classifyWheelEvent(e);
    if (classified.kind === "pinch") {
      if (safariGestureActive || !cb.sendPinchGesture) return;
      lastPinchCoords = coords;
      if (Math.abs(classified.pinchDelta) > 1e-4) {
        const phase: GesturePhaseStr = wheelPinchActive ? "changed" : "began";
        wheelPinchActive = true;
        cb.sendPinchGesture(cb.getActiveDisplayId(), coords.nx, coords.ny, classified.pinchDelta, phase);
        if (wheelPinchEndTimer) clearTimeout(wheelPinchEndTimer);
        wheelPinchEndTimer = window.setTimeout(() => {
          wheelPinchEndTimer = null;
          if (wheelPinchActive) {
            wheelPinchActive = false;
            cb.sendPinchGesture?.(
              cb.getActiveDisplayId(),
              lastPinchCoords.nx,
              lastPinchCoords.ny,
              0,
              "ended",
            );
          }
        }, 120);
      }
      return;
    }

    if (Math.abs(classified.dx) > 0.01 || Math.abs(classified.dy) > 0.01) {
      if (cb.sendSmoothScroll) {
        cb.sendSmoothScroll(
          cb.getActiveDisplayId(),
          coords.nx,
          coords.ny,
          classified.dx,
          classified.dy,
          classified.unit,
          "none",
        );
      } else {
        const scale = classified.unit === "line" ? 1.0 : 1 / 40;
        cb.sendMouseWheel(classified.dx * scale, classified.dy * scale);
      }
    }
  };

  // Safari macOS / iPadOS native trackpad & touch gesture events
  type SafariGestureEvent = Event & { scale?: number; clientX?: number; clientY?: number };
  const onSafariGestureStart = (ev: Event) => {
    if (cb.isViewOnly() || cb.isModalOpen() || !cb.sendPinchGesture) return;
    ev.preventDefault();
    const g = ev as SafariGestureEvent;
    safariGestureActive = true;
    safariPrevScale = typeof g.scale === "number" && g.scale > 0 ? g.scale : 1.0;
    const coords =
      typeof g.clientX === "number" && typeof g.clientY === "number"
        ? mapClientCoordsToNormalized(g.clientX, g.clientY, canvas.getBoundingClientRect()) ?? {
            nx: 0.5,
            ny: 0.5,
          }
        : lastPinchCoords;
    lastPinchCoords = coords;
    cb.sendPinchGesture(cb.getActiveDisplayId(), coords.nx, coords.ny, 0, "began");
  };

  const onSafariGestureChange = (ev: Event) => {
    if (!safariGestureActive || cb.isViewOnly() || cb.isModalOpen() || !cb.sendPinchGesture) return;
    ev.preventDefault();
    const g = ev as SafariGestureEvent;
    const scale = typeof g.scale === "number" && g.scale > 0 ? g.scale : safariPrevScale;
    const delta = Math.max(-1.0, Math.min(1.0, scale / safariPrevScale - 1.0));
    safariPrevScale = scale;
    if (Math.abs(delta) > 1e-4) {
      cb.sendPinchGesture(
        cb.getActiveDisplayId(),
        lastPinchCoords.nx,
        lastPinchCoords.ny,
        delta,
        "changed",
      );
    }
  };

  const onSafariGestureEnd = (ev: Event) => {
    if (!safariGestureActive) return;
    ev.preventDefault();
    safariGestureActive = false;
    safariPrevScale = 1.0;
    cb.sendPinchGesture?.(
      cb.getActiveDisplayId(),
      lastPinchCoords.nx,
      lastPinchCoords.ny,
      0,
      "ended",
    );
  };

  const onAuxClick = (e: MouseEvent) => {
    // Prevent browser Back/Forward navigation when clicking mouse side buttons (3/4) on the canvas.
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
    }
  };

  const onContextMenu = (e: MouseEvent) => {
    e.preventDefault();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (isComposing || e.isComposing || e.keyCode === 229) return;
    if (e.code === "BrowserBack" || e.code === "BrowserForward") {
      e.preventDefault();
      e.stopPropagation();
      cb.sendNavigateGesture?.(
        cb.getActiveDisplayId(),
        0.5,
        0.5,
        e.code === "BrowserBack" ? "back" : "forward",
      );
      return;
    }
    if (!isSupportedW3cKeyCode(e.code)) return;

    // Prevent browser default shortcuts (Tab, Space, Backspace, Ctrl/Cmd+S/R/W/F/A/C/V)
    e.preventDefault();
    e.stopPropagation();
    cb.sendKey(e.code, true, cb.getKeyMapMode());
  };

  const onKeyUp = (e: KeyboardEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (isComposing || e.isComposing) return;
    if (e.code === "BrowserBack" || e.code === "BrowserForward") {
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (!isSupportedW3cKeyCode(e.code)) return;
    e.preventDefault();
    e.stopPropagation();
    cb.sendKey(e.code, false, cb.getKeyMapMode());
  };

  const onCompositionStart = () => {
    isComposing = true;
  };

  const onCompositionEnd = (e: CompositionEvent) => {
    isComposing = false;
    if (!cb.isViewOnly() && !cb.isModalOpen() && e.data) {
      cb.sendTextInput(e.data);
    }
    imeInput.value = "";
  };

  const onBlur = () => {
    isComposing = false;
    if (wheelPinchEndTimer) {
      clearTimeout(wheelPinchEndTimer);
      wheelPinchEndTimer = null;
    }
    wheelPinchActive = false;
    safariGestureActive = false;
    touchPinchActive = false;
    cb.sendReleaseAll();
  };

  // Touch support for tablets / iPad: tap = left click, long-press = right click,
  // 2-finger pan = smooth scroll, 2-finger spread/pinch = pinch-to-zoom.
  const onTouchStart = (e: TouchEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (e.touches.length === 1) {
      const t = e.touches[0];
      const coords = mapClientCoordsToNormalized(t.clientX, t.clientY, canvas.getBoundingClientRect());
      if (!coords) return;
      cb.sendMouseMove(cb.getActiveDisplayId(), coords.nx, coords.ny);
      longPressTimer = window.setTimeout(() => {
        longPressTimer = null;
        cb.sendMouseButton(cb.getActiveDisplayId(), coords.nx, coords.ny, "right", true);
        cb.sendMouseButton(cb.getActiveDisplayId(), coords.nx, coords.ny, "right", false);
      }, 550);
    } else if (e.touches.length === 2) {
      if (longPressTimer) {
        clearTimeout(longPressTimer);
        longPressTimer = null;
      }
      const t0 = e.touches[0];
      const t1 = e.touches[1];
      lastTouchMid = { x: (t0.clientX + t1.clientX) / 2, y: (t0.clientY + t1.clientY) / 2 };
      lastTouchDist = Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY);
      touchPinchActive = false;
    }
  };

  const onTouchMove = (e: TouchEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (longPressTimer) {
      clearTimeout(longPressTimer);
      longPressTimer = null;
    }
    if (e.touches.length === 2 && lastTouchMid !== null && lastTouchDist !== null) {
      e.preventDefault();
      const t0 = e.touches[0];
      const t1 = e.touches[1];
      const midX = (t0.clientX + t1.clientX) / 2;
      const midY = (t0.clientY + t1.clientY) / 2;
      const dist = Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY);
      const coords = mapClientCoordsToNormalized(midX, midY, canvas.getBoundingClientRect()) ?? {
        nx: 0.5,
        ny: 0.5,
      };
      const pinchDelta = computeTouchPinchDelta(lastTouchDist, dist);
      const moveX = midX - lastTouchMid.x;
      const moveY = midY - lastTouchMid.y;
      lastTouchMid = { x: midX, y: midY };
      lastTouchDist = dist;

      if (!safariGestureActive && cb.sendPinchGesture && Math.abs(pinchDelta) > 0.015) {
        const phase: GesturePhaseStr = touchPinchActive ? "changed" : "began";
        touchPinchActive = true;
        lastPinchCoords = coords;
        cb.sendPinchGesture(cb.getActiveDisplayId(), coords.nx, coords.ny, pinchDelta, phase);
      } else if (!touchPinchActive && (Math.abs(moveX) > 0.5 || Math.abs(moveY) > 0.5)) {
        if (cb.sendSmoothScroll) {
          cb.sendSmoothScroll(
            cb.getActiveDisplayId(),
            coords.nx,
            coords.ny,
            -moveX,
            moveY,
            "pixel",
            "changed",
          );
        } else {
          cb.sendMouseWheel(-moveX / 20, moveY / 20);
        }
      }
    }
  };

  const onTouchEnd = (e: TouchEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (longPressTimer) {
      clearTimeout(longPressTimer);
      longPressTimer = null;
      const t = e.changedTouches[0];
      if (t) {
        const coords = mapClientCoordsToNormalized(t.clientX, t.clientY, canvas.getBoundingClientRect());
        if (coords) {
          cb.sendMouseButton(cb.getActiveDisplayId(), coords.nx, coords.ny, "left", true);
          cb.sendMouseButton(cb.getActiveDisplayId(), coords.nx, coords.ny, "left", false);
        }
      }
    }
    if (e.touches.length < 2) {
      if (touchPinchActive) {
        touchPinchActive = false;
        cb.sendPinchGesture?.(
          cb.getActiveDisplayId(),
          lastPinchCoords.nx,
          lastPinchCoords.ny,
          0,
          "ended",
        );
      }
      lastTouchMid = null;
      lastTouchDist = null;
    }
  };

  canvas.addEventListener("pointermove", onPointerMove);
  canvas.addEventListener("pointerdown", onPointerDown);
  canvas.addEventListener("pointerup", onPointerUp);
  canvas.addEventListener("auxclick", onAuxClick);
  canvas.addEventListener("wheel", onWheel, { passive: false });
  canvas.addEventListener("gesturestart", onSafariGestureStart, { passive: false });
  canvas.addEventListener("gesturechange", onSafariGestureChange, { passive: false });
  canvas.addEventListener("gestureend", onSafariGestureEnd, { passive: false });
  canvas.addEventListener("contextmenu", onContextMenu);
  canvas.addEventListener("touchstart", onTouchStart, { passive: true });
  canvas.addEventListener("touchmove", onTouchMove, { passive: false });
  canvas.addEventListener("touchend", onTouchEnd, { passive: true });
  window.addEventListener("keydown", onKeyDown, true);
  window.addEventListener("keyup", onKeyUp, true);
  window.addEventListener("blur", onBlur);
  imeInput.addEventListener("compositionstart", onCompositionStart);
  imeInput.addEventListener("compositionend", onCompositionEnd);

  return () => {
    if (longPressTimer) clearTimeout(longPressTimer);
    if (wheelPinchEndTimer) clearTimeout(wheelPinchEndTimer);
    canvas.removeEventListener("pointermove", onPointerMove);
    canvas.removeEventListener("pointerdown", onPointerDown);
    canvas.removeEventListener("pointerup", onPointerUp);
    canvas.removeEventListener("auxclick", onAuxClick);
    canvas.removeEventListener("wheel", onWheel);
    canvas.removeEventListener("gesturestart", onSafariGestureStart);
    canvas.removeEventListener("gesturechange", onSafariGestureChange);
    canvas.removeEventListener("gestureend", onSafariGestureEnd);
    canvas.removeEventListener("contextmenu", onContextMenu);
    canvas.removeEventListener("touchstart", onTouchStart);
    canvas.removeEventListener("touchmove", onTouchMove);
    canvas.removeEventListener("touchend", onTouchEnd);
    window.removeEventListener("keydown", onKeyDown, true);
    window.removeEventListener("keyup", onKeyUp, true);
    window.removeEventListener("blur", onBlur);
    imeInput.removeEventListener("compositionstart", onCompositionStart);
    imeInput.removeEventListener("compositionend", onCompositionEnd);
  };
}
