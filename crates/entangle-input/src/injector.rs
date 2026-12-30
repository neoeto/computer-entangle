use std::collections::HashSet;

use enigo::{Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use entangle_proto::{
    CanonicalKey, DisplayInfo, GesturePhase, InputEvent, MouseButton, NavigationGesture, OsKind,
    ScrollUnit, SpecialCombo,
};

use crate::InputError;
use crate::gestures::GestureInjectorState;
use crate::keymap::{map_normalized_to_display_coords, to_enigo_key, translate_key};

/// Cross-platform host input injector abstraction (implemented by native X11/macOS/Windows
/// `NativeInputInjector` and Linux Wayland Portal/EIS session injectors).
pub trait InputInjector: Send {
    fn inject(&mut self, event: &InputEvent, displays: &[DisplayInfo]) -> Result<(), InputError>;
    fn release_all(&mut self);
}

/// Host-side input injector tracking pressed keys/buttons so nothing gets stuck on disconnect.
pub struct NativeInputInjector {
    enigo: Enigo,
    controller_os: OsKind,
    host_os: OsKind,
    pressed_keys: HashSet<CanonicalKey>,
    pressed_buttons: HashSet<MouseButton>,
    gestures: GestureInjectorState,
}

impl NativeInputInjector {
    pub fn new(controller_os: OsKind) -> Result<Self, InputError> {
        let enigo =
            Enigo::new(&Settings::default()).map_err(|e| InputError::Inject(e.to_string()))?;
        Ok(Self {
            enigo,
            controller_os,
            host_os: OsKind::current(),
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            gestures: GestureInjectorState::default(),
        })
    }

    fn physical_ctrl_held(&self) -> bool {
        self.pressed_keys.contains(&CanonicalKey::ControlLeft)
            || self.pressed_keys.contains(&CanonicalKey::ControlRight)
    }

    pub fn inject(&mut self, event: &InputEvent, displays: &[DisplayInfo]) -> Result<(), InputError> {
        if !matches!(event, InputEvent::PinchGesture { .. }) {
            self.gestures.expire_pinch_if_idle(self.physical_ctrl_held());
        }

        match event {
            InputEvent::MouseMove { display_id, nx, ny } => {
                if let Some(d) = find_display(displays, *display_id) {
                    let (x, y) = map_normalized_to_display_coords(d, self.host_os, *nx, *ny);
                    self.gestures.record_cursor(*display_id, *nx, *ny);
                    self.enigo
                        .move_mouse(x, y, Coordinate::Abs)
                        .map_err(|e| InputError::Inject(e.to_string()))?;
                }
            }
            InputEvent::MouseButton {
                display_id,
                nx,
                ny,
                button,
                pressed,
            } => {
                if let Some(d) = find_display(displays, *display_id) {
                    let (x, y) = map_normalized_to_display_coords(d, self.host_os, *nx, *ny);
                    self.gestures.record_cursor(*display_id, *nx, *ny);
                    let _ = self.enigo.move_mouse(x, y, Coordinate::Abs);
                }
                let btn = to_enigo_button(*button);
                let dir = if *pressed {
                    self.pressed_buttons.insert(*button);
                    Direction::Press
                } else {
                    self.pressed_buttons.remove(button);
                    Direction::Release
                };
                self.enigo
                    .button(btn, dir)
                    .map_err(|e| InputError::Inject(e.to_string()))?;
            }
            InputEvent::MouseWheel { dx, dy } => {
                // Legacy v1-v4 clients pre-multiplied standard wheel notches by 3.0.
                self.gestures.inject_smooth_scroll(
                    *dx / 3.0,
                    *dy / 3.0,
                    ScrollUnit::Line,
                    GesturePhase::None,
                    GesturePhase::None,
                    None,
                )?;
            }
            InputEvent::SmoothScroll {
                display_id,
                nx,
                ny,
                dx,
                dy,
                unit,
                phase,
                momentum_phase,
            } => {
                let host_pt = find_display(displays, *display_id).map(|d| {
                    let (x, y) = map_normalized_to_display_coords(d, self.host_os, *nx, *ny);
                    if self.gestures.should_reposition(*display_id, *nx, *ny) {
                        let _ = self.enigo.move_mouse(x, y, Coordinate::Abs);
                    }
                    (x as f64, y as f64)
                });
                self.gestures.inject_smooth_scroll(
                    *dx,
                    *dy,
                    *unit,
                    *phase,
                    *momentum_phase,
                    host_pt,
                )?;
            }
            InputEvent::PinchGesture {
                display_id,
                nx,
                ny,
                delta,
                phase,
            } => {
                let host_pt = find_display(displays, *display_id).map(|d| {
                    let (x, y) = map_normalized_to_display_coords(d, self.host_os, *nx, *ny);
                    if self.gestures.should_reposition(*display_id, *nx, *ny) {
                        let _ = self.enigo.move_mouse(x, y, Coordinate::Abs);
                    }
                    (x as f64, y as f64)
                });
                self.gestures
                    .inject_pinch(*delta, *phase, host_pt, self.physical_ctrl_held())?;
            }
            InputEvent::SmartMagnify {
                display_id,
                nx,
                ny,
            } => {
                let host_pt = find_display(displays, *display_id).map(|d| {
                    let (x, y) = map_normalized_to_display_coords(d, self.host_os, *nx, *ny);
                    self.gestures.record_cursor(*display_id, *nx, *ny);
                    let _ = self.enigo.move_mouse(x, y, Coordinate::Abs);
                    (x as f64, y as f64)
                });
                self.gestures.inject_smart_magnify(host_pt)?;
            }
            InputEvent::NavigateGesture {
                display_id,
                nx,
                ny,
                direction,
            } => {
                if let Some(d) = find_display(displays, *display_id) {
                    let (x, y) = map_normalized_to_display_coords(d, self.host_os, *nx, *ny);
                    self.gestures.record_cursor(*display_id, *nx, *ny);
                    let _ = self.enigo.move_mouse(x, y, Coordinate::Abs);
                }
                if !self.gestures.inject_navigate_native(*direction)? {
                    self.inject_navigate_shortcut(*direction)?;
                }
            }
            InputEvent::Key { key, pressed, mode } => {
                let mapped = translate_key(*key, self.controller_os, self.host_os, *mode);
                let ek = to_enigo_key(mapped);
                let dir = if *pressed {
                    self.pressed_keys.insert(mapped);
                    Direction::Press
                } else {
                    self.pressed_keys.remove(&mapped);
                    Direction::Release
                };
                self.enigo
                    .key(ek, dir)
                    .map_err(|e| InputError::Inject(e.to_string()))?;
            }
            InputEvent::TextInput { text } => {
                if !text.is_empty() {
                    // Normalize CRLF -> LF and chunk into <= 16 UTF-16 code units per injection
                    // so macOS CGEventKeyboardSetUnicodeString (20-UniChar limit) and Windows
                    // SendInput(KEYEVENTF_UNICODE) both handle long CJK & Emoji strings reliably.
                    let normalized = text.replace("\r\n", "\n");
                    for chunk in chunk_unicode_for_os(&normalized, 16) {
                        self.enigo
                            .text(chunk)
                            .map_err(|e| InputError::Inject(e.to_string()))?;
                    }
                }
            }
            InputEvent::SpecialCombo(combo) => {
                self.inject_special_combo(*combo)?;
            }
            InputEvent::ReleaseAll => {
                self.release_all();
            }
        }
        Ok(())
    }

    fn inject_navigate_shortcut(&mut self, direction: NavigationGesture) -> Result<(), InputError> {
        let seq: [Key; 2] = match (self.host_os, direction) {
            (OsKind::MacOs, NavigationGesture::Back) => [Key::Meta, Key::Unicode('[')],
            (OsKind::MacOs, NavigationGesture::Forward) => [Key::Meta, Key::Unicode(']')],
            (_, NavigationGesture::Back) => [Key::Alt, Key::LeftArrow],
            (_, NavigationGesture::Forward) => [Key::Alt, Key::RightArrow],
        };
        for k in &seq {
            let _ = self.enigo.key(*k, Direction::Press);
        }
        for k in seq.iter().rev() {
            let _ = self.enigo.key(*k, Direction::Release);
        }
        Ok(())
    }

    fn inject_special_combo(&mut self, combo: SpecialCombo) -> Result<(), InputError> {
        let seq: Vec<Key> = match (combo, self.host_os) {
            (SpecialCombo::CtrlAltDelete, _) => vec![Key::LControl, Key::Alt, Key::Delete],
            (SpecialCombo::LockScreen, OsKind::MacOs) => {
                vec![Key::LControl, Key::Meta, Key::Unicode('q')]
            }
            (SpecialCombo::LockScreen, _) => vec![Key::Meta, Key::Unicode('l')],
            (SpecialCombo::SpotlightOrStart, OsKind::MacOs) => vec![Key::Meta, Key::Space],
            (SpecialCombo::SpotlightOrStart, _) => vec![Key::Meta],
            (SpecialCombo::TaskSwitch, OsKind::MacOs) => vec![Key::Meta, Key::Tab],
            (SpecialCombo::TaskSwitch, _) => vec![Key::Alt, Key::Tab],
        };

        for k in &seq {
            let _ = self.enigo.key(*k, Direction::Press);
        }
        for k in seq.iter().rev() {
            let _ = self.enigo.key(*k, Direction::Release);
        }
        Ok(())
    }

    /// Release every currently held key and mouse button (called on focus loss or disconnect).
    pub fn release_all(&mut self) {
        self.gestures.release_all(self.physical_ctrl_held());
        for key in self.pressed_keys.drain() {
            let _ = self.enigo.key(to_enigo_key(key), Direction::Release);
        }
        for btn in self.pressed_buttons.drain() {
            let _ = self.enigo.button(to_enigo_button(btn), Direction::Release);
        }
    }
}

impl Drop for NativeInputInjector {
    fn drop(&mut self) {
        self.release_all();
    }
}

impl InputInjector for NativeInputInjector {
    fn inject(&mut self, event: &InputEvent, displays: &[DisplayInfo]) -> Result<(), InputError> {
        NativeInputInjector::inject(self, event, displays)
    }

    fn release_all(&mut self) {
        NativeInputInjector::release_all(self)
    }
}

fn find_display(displays: &[DisplayInfo], id: u32) -> Option<&DisplayInfo> {
    displays
        .iter()
        .find(|d| d.id == id)
        .or_else(|| displays.first())
}

fn to_enigo_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
        MouseButton::Back => Button::Back,
        MouseButton::Forward => Button::Forward,
    }
}

/// Split a UTF-8 string into contiguous slices whose UTF-16 length does not exceed `max_utf16_units`.
/// Never splits a UTF-8 codepoint or a UTF-16 surrogate pair (e.g. Emoji).
fn chunk_unicode_for_os(s: &str, max_utf16_units: usize) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let limit = max_utf16_units.max(2);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut units = 0usize;
    for (idx, ch) in s.char_indices() {
        let ch_units = ch.len_utf16();
        if units > 0 && units + ch_units > limit {
            chunks.push(&s[start..idx]);
            start = idx;
            units = 0;
        }
        units += ch_units;
    }
    if start < s.len() {
        chunks.push(&s[start..]);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_unicode_preserves_cjk_and_emoji_surrogates() {
        let text = "你好世界！这是一段跨越二十个字符限制的中文和表情测试🚀🎉✨，确保完整直通。";
        let chunks = chunk_unicode_for_os(text, 16);
        assert!(chunks.len() >= 2);
        for c in &chunks {
            assert!(c.encode_utf16().count() <= 16);
        }
        assert_eq!(chunks.concat(), text);
    }
}
