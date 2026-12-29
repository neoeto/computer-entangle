use serde::{Deserialize, Serialize};

/// Mouse buttons supported across macOS and Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Cross-OS keyboard shortcut translation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KeyMapMode {
    /// Automatically swap Cmd <-> Ctrl for standard shortcuts when macOS <-> Windows.
    #[default]
    SmartCrossOs,
    /// Pass physical modifiers through 1:1 without translation.
    Raw,
}

/// Platform-independent physical/logical key identifier (aligned with W3C KeyboardEvent.code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CanonicalKey {
    // Letters
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    // Digits
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    // Navigation & editing
    Escape,
    Tab,
    CapsLock,
    Space,
    Enter,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    // Punctuation
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Backquote,
    Comma,
    Period,
    Slash,
    // Modifiers
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    MetaLeft,
    MetaRight,
}

/// Special composite key actions triggered from the viewer toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpecialCombo {
    CtrlAltDelete,
    LockScreen,
    SpotlightOrStart,
    TaskSwitch,
}

/// Scroll delta unit for `InputEvent::SmoothScroll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScrollUnit {
    /// Pixel / point-level continuous trackpad or high-resolution scroll.
    /// `(dx, dy)` are in logical points (positive y scrolls up, positive x scrolls right).
    #[default]
    Pixel,
    /// Discrete mouse wheel notches (`1.0` = one standard wheel detent = 120 Win32 `WHEEL_DELTA`).
    Line,
}

/// Phase of a continuous trackpad gesture or inertial scroll stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GesturePhase {
    /// Discrete / non-phased event (e.g. notched mouse wheel or legacy source).
    #[default]
    None,
    /// Fingers touched / gesture may begin (macOS `NSEventPhaseMayBegin`).
    MayBegin,
    /// Active finger gesture began.
    Began,
    /// Active finger gesture updated.
    Changed,
    /// Fingers lifted / active gesture or momentum ended.
    Ended,
    /// Gesture was cancelled by the OS.
    Cancelled,
}

/// High-level navigation / side-button gesture direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NavigationGesture {
    /// Navigate back (e.g., side Back button, 3-finger swipe back, or `WM_APPCOMMAND` backward).
    Back,
    /// Navigate forward (e.g., side Forward button, 3-finger swipe forward, or `WM_APPCOMMAND` forward).
    Forward,
}

/// Input event sent from controller to host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Absolute normalized pointer coordinates in `[0.0, 1.0]` within the active display.
    MouseMove {
        display_id: u32,
        nx: f32,
        ny: f32,
    },
    MouseButton {
        display_id: u32,
        nx: f32,
        ny: f32,
        button: MouseButton,
        pressed: bool,
    },
    /// Legacy smooth or notched scroll delta (positive y scrolls up, positive x scrolls right).
    MouseWheel {
        dx: f32,
        dy: f32,
    },
    Key {
        key: CanonicalKey,
        pressed: bool,
        mode: KeyMapMode,
    },
    /// Direct Unicode text input (for IME-composed characters).
    TextInput {
        text: String,
    },
    SpecialCombo(SpecialCombo),
    /// Release all currently pressed keys/buttons (e.g. on focus loss or disconnect).
    ReleaseAll,
    /// High-precision smooth & inertial scroll event (protocol v5+).
    /// Sign convention matches `MouseWheel`: positive `dy` scrolls up, positive `dx` scrolls right.
    SmoothScroll {
        display_id: u32,
        nx: f32,
        ny: f32,
        dx: f32,
        dy: f32,
        unit: ScrollUnit,
        phase: GesturePhase,
        momentum_phase: GesturePhase,
    },
    /// Two-finger trackpad pinch-to-zoom gesture (protocol v5+).
    /// `delta` is incremental magnification change (`> 0` zooms in, `< 0` zooms out),
    /// matching macOS `NSEvent.magnification` and `winit` `PinchGesture`.
    PinchGesture {
        display_id: u32,
        nx: f32,
        ny: f32,
        delta: f32,
        phase: GesturePhase,
    },
    /// Two-finger double-tap smart zoom (macOS `NSEventTypeSmartMagnify`, protocol v5+).
    SmartMagnify {
        display_id: u32,
        nx: f32,
        ny: f32,
    },
    /// Trackpad or side-button navigation gesture (Back / Forward, protocol v5+).
    NavigateGesture {
        display_id: u32,
        nx: f32,
        ny: f32,
        direction: NavigationGesture,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postcard_roundtrip_v5_gesture_events() {
        let events = vec![
            InputEvent::SmoothScroll {
                display_id: 2,
                nx: 0.42,
                ny: 0.75,
                dx: -1.5,
                dy: 12.25,
                unit: ScrollUnit::Pixel,
                phase: GesturePhase::Changed,
                momentum_phase: GesturePhase::None,
            },
            InputEvent::SmoothScroll {
                display_id: 2,
                nx: 0.42,
                ny: 0.75,
                dx: 0.0,
                dy: 0.0,
                unit: ScrollUnit::Pixel,
                phase: GesturePhase::None,
                momentum_phase: GesturePhase::Ended,
            },
            InputEvent::PinchGesture {
                display_id: 1,
                nx: 0.5,
                ny: 0.5,
                delta: 0.085,
                phase: GesturePhase::Changed,
            },
            InputEvent::SmartMagnify {
                display_id: 1,
                nx: 0.3,
                ny: 0.6,
            },
            InputEvent::NavigateGesture {
                display_id: 1,
                nx: 0.5,
                ny: 0.5,
                direction: NavigationGesture::Back,
            },
        ];

        for ev in events {
            let bytes = postcard::to_allocvec(&ev).expect("serialize");
            let decoded: InputEvent = postcard::from_bytes(&bytes).expect("deserialize");
            assert_eq!(decoded, ev);
        }
    }

    #[test]
    fn legacy_input_event_discriminants_remain_stable() {
        // Ensure pre-v5 variants keep their exact positional postcard indices (0..=6).
        let wheel = postcard::to_allocvec(&InputEvent::MouseWheel { dx: 1.0, dy: -2.0 }).unwrap();
        assert_eq!(wheel[0], 2);
        let release = postcard::to_allocvec(&InputEvent::ReleaseAll).unwrap();
        assert_eq!(release, vec![6]);
        let smooth = postcard::to_allocvec(&InputEvent::SmoothScroll {
            display_id: 0,
            nx: 0.0,
            ny: 0.0,
            dx: 0.0,
            dy: 0.0,
            unit: ScrollUnit::Pixel,
            phase: GesturePhase::None,
            momentum_phase: GesturePhase::None,
        })
        .unwrap();
        assert_eq!(smooth[0], 7);
    }
}
