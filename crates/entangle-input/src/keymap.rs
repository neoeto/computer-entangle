use enigo::Key;
use entangle_proto::{CanonicalKey, DisplayInfo, KeyMapMode, OsKind};

/// Translate a canonical key according to controller/host OS and user's `KeyMapMode`.
/// In `SmartCrossOs` mode between macOS and Windows/Linux, swaps Meta (Cmd) <-> Control
/// so natural copy/paste/undo/save shortcuts work seamlessly across platforms.
pub fn translate_key(
    key: CanonicalKey,
    controller_os: OsKind,
    host_os: OsKind,
    mode: KeyMapMode,
) -> CanonicalKey {
    if mode != KeyMapMode::SmartCrossOs {
        return key;
    }
    let cross_mac_non_mac = matches!(
        (controller_os, host_os),
        (OsKind::MacOs, OsKind::Windows | OsKind::Linux)
            | (OsKind::Windows | OsKind::Linux, OsKind::MacOs)
    );
    if !cross_mac_non_mac {
        return key;
    }

    match key {
        CanonicalKey::MetaLeft => CanonicalKey::ControlLeft,
        CanonicalKey::MetaRight => CanonicalKey::ControlRight,
        CanonicalKey::ControlLeft => CanonicalKey::MetaLeft,
        CanonicalKey::ControlRight => CanonicalKey::MetaRight,
        other => other,
    }
}

/// Convert normalized pointer coordinates `(nx, ny)` in `[0.0, 1.0]` within `display`
/// into absolute virtual desktop coordinates expected by `enigo::Mouse::move_mouse(..., Coordinate::Abs)`.
///
/// - On macOS, CoreGraphics absolute coordinates use logical points (`physical / scale_factor`).
/// - On Windows, `enigo` maps absolute coordinates in physical virtual desktop pixels.
pub fn map_normalized_to_display_coords(
    display: &DisplayInfo,
    host_os: OsKind,
    nx: f32,
    ny: f32,
) -> (i32, i32) {
    let cx = nx.clamp(0.0, 1.0);
    let cy = ny.clamp(0.0, 1.0);
    let scale = if display.scale_factor > 0.1 {
        display.scale_factor
    } else {
        1.0
    };

    match host_os {
        OsKind::MacOs => {
            let logical_w = (display.width as f32) / scale;
            let logical_h = (display.height as f32) / scale;
            let x = display.origin_x as f32 + cx * logical_w;
            let y = display.origin_y as f32 + cy * logical_h;
            (x.round() as i32, y.round() as i32)
        }
        _ => {
            let x = display.origin_x as f32 + cx * (display.width as f32);
            let y = display.origin_y as f32 + cy * (display.height as f32);
            (x.round() as i32, y.round() as i32)
        }
    }
}

/// Convert a `CanonicalKey` into an `enigo::Key`.
pub fn to_enigo_key(key: CanonicalKey) -> Key {
    match key {
        CanonicalKey::KeyA => Key::Unicode('a'),
        CanonicalKey::KeyB => Key::Unicode('b'),
        CanonicalKey::KeyC => Key::Unicode('c'),
        CanonicalKey::KeyD => Key::Unicode('d'),
        CanonicalKey::KeyE => Key::Unicode('e'),
        CanonicalKey::KeyF => Key::Unicode('f'),
        CanonicalKey::KeyG => Key::Unicode('g'),
        CanonicalKey::KeyH => Key::Unicode('h'),
        CanonicalKey::KeyI => Key::Unicode('i'),
        CanonicalKey::KeyJ => Key::Unicode('j'),
        CanonicalKey::KeyK => Key::Unicode('k'),
        CanonicalKey::KeyL => Key::Unicode('l'),
        CanonicalKey::KeyM => Key::Unicode('m'),
        CanonicalKey::KeyN => Key::Unicode('n'),
        CanonicalKey::KeyO => Key::Unicode('o'),
        CanonicalKey::KeyP => Key::Unicode('p'),
        CanonicalKey::KeyQ => Key::Unicode('q'),
        CanonicalKey::KeyR => Key::Unicode('r'),
        CanonicalKey::KeyS => Key::Unicode('s'),
        CanonicalKey::KeyT => Key::Unicode('t'),
        CanonicalKey::KeyU => Key::Unicode('u'),
        CanonicalKey::KeyV => Key::Unicode('v'),
        CanonicalKey::KeyW => Key::Unicode('w'),
        CanonicalKey::KeyX => Key::Unicode('x'),
        CanonicalKey::KeyY => Key::Unicode('y'),
        CanonicalKey::KeyZ => Key::Unicode('z'),
        CanonicalKey::Digit0 => Key::Unicode('0'),
        CanonicalKey::Digit1 => Key::Unicode('1'),
        CanonicalKey::Digit2 => Key::Unicode('2'),
        CanonicalKey::Digit3 => Key::Unicode('3'),
        CanonicalKey::Digit4 => Key::Unicode('4'),
        CanonicalKey::Digit5 => Key::Unicode('5'),
        CanonicalKey::Digit6 => Key::Unicode('6'),
        CanonicalKey::Digit7 => Key::Unicode('7'),
        CanonicalKey::Digit8 => Key::Unicode('8'),
        CanonicalKey::Digit9 => Key::Unicode('9'),
        CanonicalKey::F1 => Key::F1,
        CanonicalKey::F2 => Key::F2,
        CanonicalKey::F3 => Key::F3,
        CanonicalKey::F4 => Key::F4,
        CanonicalKey::F5 => Key::F5,
        CanonicalKey::F6 => Key::F6,
        CanonicalKey::F7 => Key::F7,
        CanonicalKey::F8 => Key::F8,
        CanonicalKey::F9 => Key::F9,
        CanonicalKey::F10 => Key::F10,
        CanonicalKey::F11 => Key::F11,
        CanonicalKey::F12 => Key::F12,
        CanonicalKey::Escape => Key::Escape,
        CanonicalKey::Tab => Key::Tab,
        CanonicalKey::CapsLock => Key::CapsLock,
        CanonicalKey::Space => Key::Space,
        CanonicalKey::Enter => Key::Return,
        CanonicalKey::Backspace => Key::Backspace,
        CanonicalKey::Delete => Key::Delete,
        CanonicalKey::Insert => {
            #[cfg(target_os = "macos")]
            {
                Key::Help
            }
            #[cfg(not(target_os = "macos"))]
            {
                Key::Insert
            }
        }
        CanonicalKey::Home => Key::Home,
        CanonicalKey::End => Key::End,
        CanonicalKey::PageUp => Key::PageUp,
        CanonicalKey::PageDown => Key::PageDown,
        CanonicalKey::ArrowUp => Key::UpArrow,
        CanonicalKey::ArrowDown => Key::DownArrow,
        CanonicalKey::ArrowLeft => Key::LeftArrow,
        CanonicalKey::ArrowRight => Key::RightArrow,
        CanonicalKey::Minus => Key::Unicode('-'),
        CanonicalKey::Equal => Key::Unicode('='),
        CanonicalKey::BracketLeft => Key::Unicode('['),
        CanonicalKey::BracketRight => Key::Unicode(']'),
        CanonicalKey::Backslash => Key::Unicode('\\'),
        CanonicalKey::Semicolon => Key::Unicode(';'),
        CanonicalKey::Quote => Key::Unicode('\''),
        CanonicalKey::Backquote => Key::Unicode('`'),
        CanonicalKey::Comma => Key::Unicode(','),
        CanonicalKey::Period => Key::Unicode('.'),
        CanonicalKey::Slash => Key::Unicode('/'),
        CanonicalKey::ShiftLeft => Key::LShift,
        CanonicalKey::ShiftRight => Key::RShift,
        CanonicalKey::ControlLeft => Key::LControl,
        CanonicalKey::ControlRight => Key::RControl,
        CanonicalKey::AltLeft => Key::Alt,
        CanonicalKey::AltRight => Key::Alt,
        CanonicalKey::MetaLeft => Key::Meta,
        CanonicalKey::MetaRight => Key::Meta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_cross_os_swaps_cmd_and_ctrl_only_between_mac_and_win() {
        assert_eq!(
            translate_key(
                CanonicalKey::MetaLeft,
                OsKind::MacOs,
                OsKind::Windows,
                KeyMapMode::SmartCrossOs
            ),
            CanonicalKey::ControlLeft
        );
        assert_eq!(
            translate_key(
                CanonicalKey::ControlLeft,
                OsKind::Windows,
                OsKind::MacOs,
                KeyMapMode::SmartCrossOs
            ),
            CanonicalKey::MetaLeft
        );
        // Same OS keeps Meta unchanged
        assert_eq!(
            translate_key(
                CanonicalKey::MetaLeft,
                OsKind::MacOs,
                OsKind::MacOs,
                KeyMapMode::SmartCrossOs
            ),
            CanonicalKey::MetaLeft
        );
        // Raw mode never translates
        assert_eq!(
            translate_key(
                CanonicalKey::MetaLeft,
                OsKind::MacOs,
                OsKind::Windows,
                KeyMapMode::Raw
            ),
            CanonicalKey::MetaLeft
        );
        // macOS <-> Linux swaps Cmd and Ctrl; Windows <-> Linux keeps Ctrl as Ctrl
        assert_eq!(
            translate_key(
                CanonicalKey::MetaLeft,
                OsKind::MacOs,
                OsKind::Linux,
                KeyMapMode::SmartCrossOs
            ),
            CanonicalKey::ControlLeft
        );
        assert_eq!(
            translate_key(
                CanonicalKey::ControlLeft,
                OsKind::Linux,
                OsKind::MacOs,
                KeyMapMode::SmartCrossOs
            ),
            CanonicalKey::MetaLeft
        );
        assert_eq!(
            translate_key(
                CanonicalKey::ControlLeft,
                OsKind::Windows,
                OsKind::Linux,
                KeyMapMode::SmartCrossOs
            ),
            CanonicalKey::ControlLeft
        );
    }

    #[test]
    fn dpi_coordinate_mapping_handles_retina_and_secondary_monitors() {
        let mac_retina = DisplayInfo {
            id: 1,
            name: "Built-in".into(),
            is_primary: true,
            origin_x: 0,
            origin_y: 0,
            width: 3024,
            height: 1964,
            scale_factor: 2.0,
        };
        assert_eq!(
            map_normalized_to_display_coords(&mac_retina, OsKind::MacOs, 0.5, 0.5),
            (756, 491)
        );

        let win_left = DisplayInfo {
            id: 2,
            name: "Left Monitor".into(),
            is_primary: false,
            origin_x: -1920,
            origin_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.5,
        };
        assert_eq!(
            map_normalized_to_display_coords(&win_left, OsKind::Windows, 0.5, 0.5),
            (-960, 540)
        );
    }
}
