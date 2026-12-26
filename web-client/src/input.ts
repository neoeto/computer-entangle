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
  let lastTouchY: number | null = null;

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
    const scale = e.deltaMode === 1 ? 1.0 : 1 / 40;
    const dx = Math.max(-10, Math.min(10, e.deltaX * scale));
    const dy = Math.max(-10, Math.min(10, -e.deltaY * scale));
    if (Math.abs(dx) > 0.01 || Math.abs(dy) > 0.01) {
      cb.sendMouseWheel(dx, dy);
    }
  };

  const onContextMenu = (e: MouseEvent) => {
    e.preventDefault();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (isComposing || e.isComposing || e.keyCode === 229) return;
    if (!isSupportedW3cKeyCode(e.code)) return;

    // Prevent browser default shortcuts (Tab, Space, Backspace, Ctrl/Cmd+S/R/W/F/A/C/V)
    e.preventDefault();
    e.stopPropagation();
    cb.sendKey(e.code, true, cb.getKeyMapMode());
  };

  const onKeyUp = (e: KeyboardEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (isComposing || e.isComposing) return;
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
    cb.sendReleaseAll();
  };

  // Touch support for tablets / iPad: tap = left click, long-press = right click, 2-finger = scroll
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
      lastTouchY = (e.touches[0].clientY + e.touches[1].clientY) / 2;
    }
  };

  const onTouchMove = (e: TouchEvent) => {
    if (cb.isViewOnly() || cb.isModalOpen()) return;
    if (longPressTimer) {
      clearTimeout(longPressTimer);
      longPressTimer = null;
    }
    if (e.touches.length === 2 && lastTouchY !== null) {
      e.preventDefault();
      const midY = (e.touches[0].clientY + e.touches[1].clientY) / 2;
      const dy = (midY - lastTouchY) / 20;
      lastTouchY = midY;
      if (Math.abs(dy) > 0.05) {
        cb.sendMouseWheel(0, dy);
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
      lastTouchY = null;
    }
  };

  canvas.addEventListener("pointermove", onPointerMove);
  canvas.addEventListener("pointerdown", onPointerDown);
  canvas.addEventListener("pointerup", onPointerUp);
  canvas.addEventListener("wheel", onWheel, { passive: false });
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
    canvas.removeEventListener("pointermove", onPointerMove);
    canvas.removeEventListener("pointerdown", onPointerDown);
    canvas.removeEventListener("pointerup", onPointerUp);
    canvas.removeEventListener("wheel", onWheel);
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
