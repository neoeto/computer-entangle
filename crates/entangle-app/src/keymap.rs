//! Translates Iced physical keyboard events into `entangle_proto::CanonicalKey`
//! and browser navigation keys (`BrowserBack` / `BrowserForward`).

use entangle_proto::{CanonicalKey, NavigationGesture};
use iced::keyboard::key::{Code, Physical};

/// Detect dedicated hardware/mouse-driver `BrowserBack` / `BrowserForward` keys.
pub fn physical_to_navigation(physical: Physical) -> Option<NavigationGesture> {
    let Physical::Code(code) = physical else {
        return None;
    };
    match code {
        Code::BrowserBack => Some(NavigationGesture::Back),
        Code::BrowserForward => Some(NavigationGesture::Forward),
        _ => None,
    }
}

pub fn physical_to_canonical(physical: Physical) -> Option<CanonicalKey> {
    let Physical::Code(code) = physical else {
        return None;
    };
    Some(match code {
        Code::KeyA => CanonicalKey::KeyA,
        Code::KeyB => CanonicalKey::KeyB,
        Code::KeyC => CanonicalKey::KeyC,
        Code::KeyD => CanonicalKey::KeyD,
        Code::KeyE => CanonicalKey::KeyE,
        Code::KeyF => CanonicalKey::KeyF,
        Code::KeyG => CanonicalKey::KeyG,
        Code::KeyH => CanonicalKey::KeyH,
        Code::KeyI => CanonicalKey::KeyI,
        Code::KeyJ => CanonicalKey::KeyJ,
        Code::KeyK => CanonicalKey::KeyK,
        Code::KeyL => CanonicalKey::KeyL,
        Code::KeyM => CanonicalKey::KeyM,
        Code::KeyN => CanonicalKey::KeyN,
        Code::KeyO => CanonicalKey::KeyO,
        Code::KeyP => CanonicalKey::KeyP,
        Code::KeyQ => CanonicalKey::KeyQ,
        Code::KeyR => CanonicalKey::KeyR,
        Code::KeyS => CanonicalKey::KeyS,
        Code::KeyT => CanonicalKey::KeyT,
        Code::KeyU => CanonicalKey::KeyU,
        Code::KeyV => CanonicalKey::KeyV,
        Code::KeyW => CanonicalKey::KeyW,
        Code::KeyX => CanonicalKey::KeyX,
        Code::KeyY => CanonicalKey::KeyY,
        Code::KeyZ => CanonicalKey::KeyZ,
        Code::Digit0 => CanonicalKey::Digit0,
        Code::Digit1 => CanonicalKey::Digit1,
        Code::Digit2 => CanonicalKey::Digit2,
        Code::Digit3 => CanonicalKey::Digit3,
        Code::Digit4 => CanonicalKey::Digit4,
        Code::Digit5 => CanonicalKey::Digit5,
        Code::Digit6 => CanonicalKey::Digit6,
        Code::Digit7 => CanonicalKey::Digit7,
        Code::Digit8 => CanonicalKey::Digit8,
        Code::Digit9 => CanonicalKey::Digit9,
        Code::F1 => CanonicalKey::F1,
        Code::F2 => CanonicalKey::F2,
        Code::F3 => CanonicalKey::F3,
        Code::F4 => CanonicalKey::F4,
        Code::F5 => CanonicalKey::F5,
        Code::F6 => CanonicalKey::F6,
        Code::F7 => CanonicalKey::F7,
        Code::F8 => CanonicalKey::F8,
        Code::F9 => CanonicalKey::F9,
        Code::F10 => CanonicalKey::F10,
        Code::F11 => CanonicalKey::F11,
        Code::F12 => CanonicalKey::F12,
        Code::Escape => CanonicalKey::Escape,
        Code::Tab => CanonicalKey::Tab,
        Code::CapsLock => CanonicalKey::CapsLock,
        Code::Space => CanonicalKey::Space,
        Code::Enter => CanonicalKey::Enter,
        Code::Backspace => CanonicalKey::Backspace,
        Code::Delete => CanonicalKey::Delete,
        Code::Insert => CanonicalKey::Insert,
        Code::Home => CanonicalKey::Home,
        Code::End => CanonicalKey::End,
        Code::PageUp => CanonicalKey::PageUp,
        Code::PageDown => CanonicalKey::PageDown,
        Code::ArrowUp => CanonicalKey::ArrowUp,
        Code::ArrowDown => CanonicalKey::ArrowDown,
        Code::ArrowLeft => CanonicalKey::ArrowLeft,
        Code::ArrowRight => CanonicalKey::ArrowRight,
        Code::Minus => CanonicalKey::Minus,
        Code::Equal => CanonicalKey::Equal,
        Code::BracketLeft => CanonicalKey::BracketLeft,
        Code::BracketRight => CanonicalKey::BracketRight,
        Code::Backslash => CanonicalKey::Backslash,
        Code::Semicolon => CanonicalKey::Semicolon,
        Code::Quote => CanonicalKey::Quote,
        Code::Backquote => CanonicalKey::Backquote,
        Code::Comma => CanonicalKey::Comma,
        Code::Period => CanonicalKey::Period,
        Code::Slash => CanonicalKey::Slash,
        Code::ShiftLeft => CanonicalKey::ShiftLeft,
        Code::ShiftRight => CanonicalKey::ShiftRight,
        Code::ControlLeft => CanonicalKey::ControlLeft,
        Code::ControlRight => CanonicalKey::ControlRight,
        Code::AltLeft => CanonicalKey::AltLeft,
        Code::AltRight => CanonicalKey::AltRight,
        Code::SuperLeft => CanonicalKey::MetaLeft,
        Code::SuperRight => CanonicalKey::MetaRight,
        _ => return None,
    })
}
