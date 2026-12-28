//! Translates Iced keyboard events into VT100 / xterm-256color byte sequences.

use iced::keyboard;
use iced::keyboard::key::{Code, Named, Physical};

/// Encode a key press into PTY stdin bytes according to xterm / VT100 conventions.
///
/// Returns `None` for pure modifier keys or unmapped non-text keys.
pub fn encode_terminal_key(
    key: &keyboard::Key,
    physical: Physical,
    modifiers: keyboard::Modifiers,
    text: Option<&str>,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    // Ignore OS command shortcuts (Cmd+... on macOS); clipboard/window actions handle those.
    if modifiers.logo() {
        return None;
    }

    if let keyboard::Key::Named(named) = key {
        match named {
            Named::Enter => return Some(b"\r".to_vec()),
            Named::Backspace => {
                return Some(if modifiers.alt() {
                    b"\x1b\x7f".to_vec()
                } else {
                    b"\x7f".to_vec()
                });
            }
            Named::Tab => {
                return Some(if modifiers.shift() {
                    b"\x1b[Z".to_vec()
                } else {
                    b"\t".to_vec()
                });
            }
            Named::Escape => return Some(b"\x1b".to_vec()),
            Named::Space => {
                return Some(if modifiers.control() {
                    vec![0x00]
                } else if modifiers.alt() {
                    b"\x1b ".to_vec()
                } else {
                    b" ".to_vec()
                });
            }
            Named::ArrowUp => return Some(encode_cursor_key('A', modifiers, app_cursor)),
            Named::ArrowDown => return Some(encode_cursor_key('B', modifiers, app_cursor)),
            Named::ArrowRight => return Some(encode_cursor_key('C', modifiers, app_cursor)),
            Named::ArrowLeft => return Some(encode_cursor_key('D', modifiers, app_cursor)),
            Named::Home => return Some(encode_cursor_key('H', modifiers, app_cursor)),
            Named::End => return Some(encode_cursor_key('F', modifiers, app_cursor)),
            Named::Insert => return Some(encode_tilde_key(2, modifiers)),
            Named::Delete => return Some(encode_tilde_key(3, modifiers)),
            Named::PageUp => return Some(encode_tilde_key(5, modifiers)),
            Named::PageDown => return Some(encode_tilde_key(6, modifiers)),
            Named::F1 => return Some(encode_ss3_fn_key('P', modifiers)),
            Named::F2 => return Some(encode_ss3_fn_key('Q', modifiers)),
            Named::F3 => return Some(encode_ss3_fn_key('R', modifiers)),
            Named::F4 => return Some(encode_ss3_fn_key('S', modifiers)),
            Named::F5 => return Some(encode_tilde_key(15, modifiers)),
            Named::F6 => return Some(encode_tilde_key(17, modifiers)),
            Named::F7 => return Some(encode_tilde_key(18, modifiers)),
            Named::F8 => return Some(encode_tilde_key(19, modifiers)),
            Named::F9 => return Some(encode_tilde_key(20, modifiers)),
            Named::F10 => return Some(encode_tilde_key(21, modifiers)),
            Named::F11 => return Some(encode_tilde_key(23, modifiers)),
            Named::F12 => return Some(encode_tilde_key(24, modifiers)),
            Named::Shift
            | Named::Control
            | Named::Alt
            | Named::Super
            | Named::CapsLock
            | Named::NumLock
            | Named::ScrollLock => return None,
            _ => {}
        }
    }

    // Ctrl + key -> ASCII control code (0x00..=0x1F)
    if modifiers.control() {
        if let Some(ctrl_byte) = ctrl_byte_for_key(key, physical) {
            return Some(if modifiers.alt() {
                vec![0x1b, ctrl_byte]
            } else {
                vec![ctrl_byte]
            });
        }
        return None;
    }

    // Alt + ASCII key -> ESC-prefixed sequence (Meta key in bash/zsh/emacs/vim)
    if modifiers.alt() {
        if let Some(txt) = text
            && !txt.is_empty()
        {
            if txt.is_ascii() {
                let mut out = Vec::with_capacity(1 + txt.len());
                out.push(0x1b);
                out.extend_from_slice(txt.as_bytes());
                return Some(out);
            }
            // Allow Option-composed Unicode characters on macOS
            return Some(txt.as_bytes().to_vec());
        }
        if let keyboard::Key::Character(s) = key
            && s.is_ascii()
            && !s.is_empty()
        {
            let mut out = Vec::with_capacity(1 + s.len());
            out.push(0x1b);
            out.extend_from_slice(s.as_bytes());
            return Some(out);
        }
        return None;
    }

    // Regular UTF-8 text input
    if let Some(txt) = text
        && !txt.is_empty()
        && !txt.chars().all(|c| c.is_control())
    {
        return Some(txt.as_bytes().to_vec());
    }

    if let keyboard::Key::Character(s) = key
        && !s.is_empty()
    {
        return Some(s.as_bytes().to_vec());
    }

    None
}

fn xterm_modifier_param(modifiers: keyboard::Modifiers) -> Option<u8> {
    let mut code = 1u8;
    if modifiers.shift() {
        code += 1;
    }
    if modifiers.alt() {
        code += 2;
    }
    if modifiers.control() {
        code += 4;
    }
    (code > 1).then_some(code)
}

fn encode_cursor_key(final_char: char, modifiers: keyboard::Modifiers, app_cursor: bool) -> Vec<u8> {
    if let Some(m) = xterm_modifier_param(modifiers) {
        format!("\x1b[1;{m}{final_char}").into_bytes()
    } else if app_cursor {
        format!("\x1bO{final_char}").into_bytes()
    } else {
        format!("\x1b[{final_char}").into_bytes()
    }
}

fn encode_ss3_fn_key(final_char: char, modifiers: keyboard::Modifiers) -> Vec<u8> {
    if let Some(m) = xterm_modifier_param(modifiers) {
        format!("\x1b[1;{m}{final_char}").into_bytes()
    } else {
        format!("\x1bO{final_char}").into_bytes()
    }
}

fn encode_tilde_key(num: u8, modifiers: keyboard::Modifiers) -> Vec<u8> {
    if let Some(m) = xterm_modifier_param(modifiers) {
        format!("\x1b[{num};{m}~").into_bytes()
    } else {
        format!("\x1b[{num}~").into_bytes()
    }
}

fn ctrl_byte_for_key(key: &keyboard::Key, physical: Physical) -> Option<u8> {
    if let keyboard::Key::Character(s) = key
        && let Some(ch) = s.chars().next()
        && s.chars().count() == 1
    {
        let upper = ch.to_ascii_uppercase();
        if upper.is_ascii_uppercase() {
            return Some((upper as u8) - b'@');
        }
        return match ch {
            '@' | ' ' => Some(0x00),
            '[' => Some(0x1b),
            '\\' => Some(0x1c),
            ']' => Some(0x1d),
            '^' => Some(0x1e),
            '_' | '/' => Some(0x1f),
            _ => None,
        };
    }

    let Physical::Code(code) = physical else {
        return None;
    };
    match code {
        Code::KeyA => Some(0x01),
        Code::KeyB => Some(0x02),
        Code::KeyC => Some(0x03),
        Code::KeyD => Some(0x04),
        Code::KeyE => Some(0x05),
        Code::KeyF => Some(0x06),
        Code::KeyG => Some(0x07),
        Code::KeyH => Some(0x08),
        Code::KeyI => Some(0x09),
        Code::KeyJ => Some(0x0a),
        Code::KeyK => Some(0x0b),
        Code::KeyL => Some(0x0c),
        Code::KeyM => Some(0x0d),
        Code::KeyN => Some(0x0e),
        Code::KeyO => Some(0x0f),
        Code::KeyP => Some(0x10),
        Code::KeyQ => Some(0x11),
        Code::KeyR => Some(0x12),
        Code::KeyS => Some(0x13),
        Code::KeyT => Some(0x14),
        Code::KeyU => Some(0x15),
        Code::KeyV => Some(0x16),
        Code::KeyW => Some(0x17),
        Code::KeyX => Some(0x18),
        Code::KeyY => Some(0x19),
        Code::KeyZ => Some(0x1a),
        Code::BracketLeft => Some(0x1b),
        Code::Backslash => Some(0x1c),
        Code::BracketRight => Some(0x1d),
        Code::Digit6 => Some(0x1e),
        Code::Minus => Some(0x1f),
        Code::Digit2 => Some(0x00),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_ctrl_sequences_and_arrows() {
        let ctrl = keyboard::Modifiers::CTRL;
        assert_eq!(
            encode_terminal_key(
                &keyboard::Key::Character("c".into()),
                Physical::Code(Code::KeyC),
                ctrl,
                None,
                false,
            ),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_terminal_key(
                &keyboard::Key::Named(Named::ArrowUp),
                Physical::Code(Code::ArrowUp),
                keyboard::Modifiers::empty(),
                None,
                false,
            ),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_terminal_key(
                &keyboard::Key::Named(Named::ArrowUp),
                Physical::Code(Code::ArrowUp),
                keyboard::Modifiers::empty(),
                None,
                true,
            ),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_terminal_key(
                &keyboard::Key::Named(Named::Tab),
                Physical::Code(Code::Tab),
                keyboard::Modifiers::SHIFT,
                None,
                false,
            ),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_terminal_key(
                &keyboard::Key::Character("你好".into()),
                Physical::Code(Code::KeyA),
                keyboard::Modifiers::empty(),
                Some("你好"),
                false,
            ),
            Some("你好".as_bytes().to_vec())
        );
    }
}
