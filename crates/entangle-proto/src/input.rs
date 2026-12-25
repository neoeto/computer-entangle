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
    /// Smooth or notched scroll delta (positive y scrolls up, positive x scrolls right).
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
}
