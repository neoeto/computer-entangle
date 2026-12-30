//! Native smooth/inertial scrolling, two-finger pinch-to-zoom, smart magnify, and
//! navigation gesture injection for macOS (CoreGraphics) and Windows (`SendInput`).

use std::time::{Duration, Instant};

use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};

use crate::InputError;

/// Sub-pixel / sub-notch scroll remainder accumulator so slow trackpad movement and
/// inertial momentum tails never get dropped to zero by integer rounding.
#[derive(Debug, Default)]
pub struct ScrollAccumulator {
    rem_x: f32,
    rem_y: f32,
    last_at: Option<Instant>,
}

impl ScrollAccumulator {
    const IDLE_RESET: Duration = Duration::from_millis(150);

    pub fn add_and_take(
        &mut self,
        dx: f32,
        dy: f32,
        reset_before: bool,
        reset_after: bool,
        now: Instant,
    ) -> (i32, i32) {
        if reset_before
            || self
                .last_at
                .is_some_and(|t| now.saturating_duration_since(t) > Self::IDLE_RESET)
        {
            self.rem_x = 0.0;
            self.rem_y = 0.0;
        }
        self.last_at = Some(now);

        self.rem_x += dx;
        self.rem_y += dy;

        let out_x = self.rem_x.trunc() as i32;
        let out_y = self.rem_y.trunc() as i32;
        self.rem_x -= out_x as f32;
        self.rem_y -= out_y as f32;

        if reset_after {
            self.rem_x = 0.0;
            self.rem_y = 0.0;
        }

        (out_x, out_y)
    }

    pub fn reset(&mut self) {
        self.rem_x = 0.0;
        self.rem_y = 0.0;
        self.last_at = None;
    }
}

/// Actions computed by [`PinchToWheelSynth`] for Windows `Ctrl + high-res WM_MOUSEWHEEL` zoom.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PinchWheelActions {
    pub press_ctrl: bool,
    pub wheel_delta: i32,
    pub release_ctrl: bool,
}

/// Converts continuous trackpad pinch-to-zoom deltas into high-resolution Windows
/// `Ctrl + MOUSEEVENTF_WHEEL` increments while guaranteeing synthetic `Ctrl` never gets stuck.
#[derive(Debug, Default)]
pub struct PinchToWheelSynth {
    active: bool,
    ctrl_synthetic_held: bool,
    accum_units: f32,
    last_event_at: Option<Instant>,
}

impl PinchToWheelSynth {
    /// 0.20 magnification delta ≈ 120 Win32 WHEEL_DELTA units (one standard zoom step).
    pub const WHEEL_UNITS_PER_MAGNIFICATION: f32 = 600.0;
    /// Emit once accumulated delta reaches at least 1/10th of a wheel notch for smooth zoom.
    pub const MIN_EMIT_UNITS: f32 = 12.0;
    /// Safety auto-release window in case `GesturePhase::Ended` is dropped in transit.
    pub const IDLE_RELEASE_TIMEOUT: Duration = Duration::from_millis(350);

    pub fn process(
        &mut self,
        delta: f32,
        phase: GesturePhase,
        physical_ctrl_held: bool,
        now: Instant,
    ) -> PinchWheelActions {
        let mut actions = PinchWheelActions::default();

        match phase {
            GesturePhase::MayBegin => {
                return actions;
            }
            GesturePhase::Began => {
                self.active = true;
                self.accum_units = 0.0;
                self.last_event_at = Some(now);
                if !physical_ctrl_held && !self.ctrl_synthetic_held {
                    self.ctrl_synthetic_held = true;
                    actions.press_ctrl = true;
                }
            }
            GesturePhase::Changed | GesturePhase::None => {
                if !self.active {
                    self.active = true;
                    self.accum_units = 0.0;
                }
                self.last_event_at = Some(now);
                if !physical_ctrl_held && !self.ctrl_synthetic_held {
                    self.ctrl_synthetic_held = true;
                    actions.press_ctrl = true;
                }
            }
            GesturePhase::Ended | GesturePhase::Cancelled => {
                // Flush any remaining sub-step only on normal Ended, never on Cancelled.
                if phase == GesturePhase::Ended && delta.is_finite() && delta.abs() > 1e-4 {
                    self.accum_units += delta * Self::WHEEL_UNITS_PER_MAGNIFICATION;
                    if self.accum_units.abs() >= Self::MIN_EMIT_UNITS {
                        let emit = self.accum_units.trunc() as i32;
                        actions.wheel_delta = emit;
                    }
                }
                self.active = false;
                self.accum_units = 0.0;
                self.last_event_at = None;
                if self.ctrl_synthetic_held {
                    self.ctrl_synthetic_held = false;
                    actions.release_ctrl = !physical_ctrl_held;
                }
                return actions;
            }
        }

        if delta.is_finite() && delta.abs() > 1e-5 {
            self.accum_units += delta * Self::WHEEL_UNITS_PER_MAGNIFICATION;
            if self.accum_units.abs() >= Self::MIN_EMIT_UNITS {
                let emit = self.accum_units.trunc() as i32;
                self.accum_units -= emit as f32;
                actions.wheel_delta = emit;
            }
        }

        actions
    }

    /// Returns `true` if synthetic `Ctrl` timed out and should be released immediately.
    pub fn expire_if_idle(&mut self, physical_ctrl_held: bool, now: Instant) -> bool {
        if !self.ctrl_synthetic_held {
            return false;
        }
        if self
            .last_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= Self::IDLE_RELEASE_TIMEOUT)
        {
            self.active = false;
            self.accum_units = 0.0;
            self.last_event_at = None;
            self.ctrl_synthetic_held = false;
            return !physical_ctrl_held;
        }
        false
    }

    /// Force-release synthetic `Ctrl` (e.g. on focus loss, disconnect, or `Drop`).
    pub fn force_release(&mut self, physical_ctrl_held: bool) -> bool {
        self.active = false;
        self.accum_units = 0.0;
        self.last_event_at = None;
        if self.ctrl_synthetic_held {
            self.ctrl_synthetic_held = false;
            !physical_ctrl_held
        } else {
            false
        }
    }

    pub fn is_ctrl_synthetic_held(&self) -> bool {
        self.ctrl_synthetic_held
    }
}

/// Host-side state for gesture & smooth scroll injection.
#[derive(Debug, Default)]
pub struct GestureInjectorState {
    pub pixel_scroll: ScrollAccumulator,
    pub line_scroll: ScrollAccumulator,
    pub pinch_synth: PinchToWheelSynth,
    pub last_cursor_norm: Option<(u32, f32, f32)>,
}

impl GestureInjectorState {
    /// Returns `true` when pointer target moved enough to warrant repositioning the host cursor
    /// before injecting a scroll/gesture event (avoids redundant cursor moves at 120Hz).
    pub fn should_reposition(&mut self, display_id: u32, nx: f32, ny: f32) -> bool {
        let moved = match self.last_cursor_norm {
            Some((prev_d, prev_x, prev_y)) => {
                prev_d != display_id || (prev_x - nx).abs() > 0.002 || (prev_y - ny).abs() > 0.002
            }
            None => true,
        };
        if moved {
            self.last_cursor_norm = Some((display_id, nx, ny));
        }
        moved
    }

    pub fn record_cursor(&mut self, display_id: u32, nx: f32, ny: f32) {
        self.last_cursor_norm = Some((display_id, nx, ny));
    }

    pub fn expire_pinch_if_idle(&mut self, physical_ctrl_held: bool) {
        if self
            .pinch_synth
            .expire_if_idle(physical_ctrl_held, Instant::now())
        {
            platform::release_synthetic_ctrl();
        }
    }

    pub fn release_all(&mut self, physical_ctrl_held: bool) {
        self.pixel_scroll.reset();
        self.line_scroll.reset();
        self.last_cursor_norm = None;
        if self.pinch_synth.force_release(physical_ctrl_held) {
            platform::release_synthetic_ctrl();
        }
    }

    pub fn inject_smooth_scroll(
        &mut self,
        dx: f32,
        dy: f32,
        unit: ScrollUnit,
        phase: GesturePhase,
        momentum_phase: GesturePhase,
        host_pt: Option<(f64, f64)>,
    ) -> Result<(), InputError> {
        platform::inject_smooth_scroll(self, dx, dy, unit, phase, momentum_phase, host_pt)
    }

    pub fn inject_pinch(
        &mut self,
        delta: f32,
        phase: GesturePhase,
        host_pt: Option<(f64, f64)>,
        physical_ctrl_held: bool,
    ) -> Result<(), InputError> {
        platform::inject_pinch(self, delta, phase, host_pt, physical_ctrl_held)
    }

    pub fn inject_smart_magnify(&mut self, host_pt: Option<(f64, f64)>) -> Result<(), InputError> {
        platform::inject_smart_magnify(host_pt)
    }

    pub fn inject_navigate_native(
        &mut self,
        direction: NavigationGesture,
    ) -> Result<bool, InputError> {
        platform::inject_navigate_native(direction)
    }
}

/// Convert `GesturePhase` to macOS CoreGraphics `CGScrollPhase` integer value.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn to_cg_scroll_phase(phase: GesturePhase) -> i64 {
    match phase {
        GesturePhase::None => 0,
        GesturePhase::Began => 1,
        GesturePhase::Changed => 2,
        GesturePhase::Ended => 4,
        GesturePhase::Cancelled => 8,
        GesturePhase::MayBegin => 128,
    }
}

/// Convert `GesturePhase` to macOS CoreGraphics `CGMomentumScrollPhase` integer value.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn to_cg_momentum_phase(phase: GesturePhase) -> i64 {
    match phase {
        GesturePhase::None => 0,
        GesturePhase::MayBegin | GesturePhase::Began => 1,
        GesturePhase::Changed => 2,
        GesturePhase::Ended | GesturePhase::Cancelled => 3,
    }
}

/// Scale factor converting logical scroll points (`ScrollUnit::Pixel`) to Win32 `WHEEL_DELTA` units.
/// `40 logical px == 120 WHEEL_DELTA` (1 standard 3-line detent), giving lossless 1:1 round-trip
/// with Windows Precision Touchpad capture (`delta_raw / 3.0`).
#[cfg(any(target_os = "windows", test))]
pub(crate) const WIN_WHEEL_UNITS_PER_PIXEL: f32 = 3.0;

#[cfg(any(target_os = "windows", test))]
pub(crate) const WIN_WHEEL_DELTA: f32 = 120.0;

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;
    use std::time::Instant;

    use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};

    use super::{GestureInjectorState, to_cg_momentum_phase, to_cg_scroll_phase};
    use crate::InputError;

    type CGEventRef = *mut c_void;
    type CGEventSourceRef = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;
    const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

    const K_CG_SCROLL_WHEEL_EVENT_IS_CONTINUOUS: u32 = 88;
    const K_CG_SCROLL_WHEEL_EVENT_FIXED_PT_DELTA_AXIS1: u32 = 93;
    const K_CG_SCROLL_WHEEL_EVENT_FIXED_PT_DELTA_AXIS2: u32 = 94;
    const K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS1: u32 = 96;
    const K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS2: u32 = 97;
    const K_CG_SCROLL_WHEEL_EVENT_SCROLL_PHASE: u32 = 99;
    const K_CG_SCROLL_WHEEL_EVENT_MOMENTUM_PHASE: u32 = 123;

    // Verified against macOS CoreGraphics + AppKit `+[NSEvent eventWithCGEvent:]`:
    // CGEventType(29) with field 55 = 29 maps field 110 = 8 -> NSEventTypeMagnify (30)
    // and field 110 = 22 -> NSEventTypeSmartMagnify (32).
    const K_CG_EVENT_GESTURE: u32 = 29;
    const K_CG_EVENT_FIELD_GESTURE_TYPE: u32 = 55;
    const K_CG_EVENT_FIELD_GESTURE_HID_SUBTYPE: u32 = 110;
    const K_CG_EVENT_FIELD_GESTURE_MAGNIFICATION: u32 = 113;
    const K_CG_EVENT_FIELD_GESTURE_PHASE: u32 = 132;
    const K_CG_GESTURE_SUBTYPE_MAGNIFY: i64 = 8;
    const K_CG_GESTURE_SUBTYPE_SMART_MAGNIFY: i64 = 22;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
        fn CGEventCreateScrollWheelEvent2(
            source: CGEventSourceRef,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> CGEventRef;
        fn CGEventSetType(event: CGEventRef, event_type: u32);
        fn CGEventSetLocation(event: CGEventRef, location: CGPoint);
        fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
        fn CGEventSetDoubleValueField(event: CGEventRef, field: u32, value: f64);
        fn CGEventPost(tap: u32, event: CGEventRef);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub fn inject_smooth_scroll(
        state: &mut GestureInjectorState,
        dx: f32,
        dy: f32,
        unit: ScrollUnit,
        phase: GesturePhase,
        momentum_phase: GesturePhase,
        host_pt: Option<(f64, f64)>,
    ) -> Result<(), InputError> {
        let now = Instant::now();
        let reset_before = matches!(phase, GesturePhase::Began | GesturePhase::MayBegin)
            || matches!(momentum_phase, GesturePhase::Began);
        let reset_after = matches!(phase, GesturePhase::Ended | GesturePhase::Cancelled)
            || matches!(momentum_phase, GesturePhase::Ended | GesturePhase::Cancelled);
        let is_phase_boundary = !matches!(phase, GesturePhase::None | GesturePhase::Changed)
            || !matches!(momentum_phase, GesturePhase::None | GesturePhase::Changed);

        // Protocol convention: +dy scrolls up, +dx scrolls right.
        // CoreGraphics wheel1 > 0 scrolls up; wheel2 < 0 scrolls right.
        let (cg_unit, is_continuous, w1_i32, w2_i32, w1_f64, w2_f64) = match unit {
            ScrollUnit::Pixel => {
                let (ix, iy) =
                    state
                        .pixel_scroll
                        .add_and_take(dx, dy, reset_before, reset_after, now);
                if ix == 0 && iy == 0 && !is_phase_boundary {
                    return Ok(());
                }
                (
                    K_CG_SCROLL_EVENT_UNIT_PIXEL,
                    1i64,
                    iy,
                    -ix,
                    dy as f64,
                    -(dx as f64),
                )
            }
            ScrollUnit::Line => {
                let (ix, iy) = state.line_scroll.add_and_take(
                    dx * 3.0,
                    dy * 3.0,
                    reset_before,
                    reset_after,
                    now,
                );
                if ix == 0 && iy == 0 && !is_phase_boundary {
                    return Ok(());
                }
                (
                    K_CG_SCROLL_EVENT_UNIT_LINE,
                    0i64,
                    iy,
                    -ix,
                    (dy * 3.0) as f64,
                    -(dx * 3.0) as f64,
                )
            }
        };

        unsafe {
            let ev = CGEventCreateScrollWheelEvent2(ptr::null(), cg_unit, 2, w1_i32, w2_i32, 0);
            if ev.is_null() {
                return Err(InputError::Inject(
                    "CGEventCreateScrollWheelEvent2 returned null".into(),
                ));
            }
            if let Some((x, y)) = host_pt {
                CGEventSetLocation(ev, CGPoint { x, y });
            }
            CGEventSetIntegerValueField(ev, K_CG_SCROLL_WHEEL_EVENT_IS_CONTINUOUS, is_continuous);
            if is_continuous != 0 {
                CGEventSetIntegerValueField(
                    ev,
                    K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS1,
                    w1_i32 as i64,
                );
                CGEventSetIntegerValueField(
                    ev,
                    K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS2,
                    w2_i32 as i64,
                );
                CGEventSetDoubleValueField(ev, K_CG_SCROLL_WHEEL_EVENT_FIXED_PT_DELTA_AXIS1, w1_f64);
                CGEventSetDoubleValueField(ev, K_CG_SCROLL_WHEEL_EVENT_FIXED_PT_DELTA_AXIS2, w2_f64);
            }
            let cg_phase = to_cg_scroll_phase(phase);
            if cg_phase != 0 {
                CGEventSetIntegerValueField(ev, K_CG_SCROLL_WHEEL_EVENT_SCROLL_PHASE, cg_phase);
            }
            let cg_mom = to_cg_momentum_phase(momentum_phase);
            if cg_mom != 0 {
                CGEventSetIntegerValueField(ev, K_CG_SCROLL_WHEEL_EVENT_MOMENTUM_PHASE, cg_mom);
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev.cast());
        }
        Ok(())
    }

    pub fn inject_pinch(
        _state: &mut GestureInjectorState,
        delta: f32,
        phase: GesturePhase,
        host_pt: Option<(f64, f64)>,
        _physical_ctrl_held: bool,
    ) -> Result<(), InputError> {
        if !delta.is_finite() {
            return Ok(());
        }
        let cg_phase = match phase {
            GesturePhase::None => 2, // Changed
            other => to_cg_scroll_phase(other),
        };
        unsafe {
            let ev = CGEventCreate(ptr::null());
            if ev.is_null() {
                return Err(InputError::Inject("CGEventCreate returned null".into()));
            }
            CGEventSetType(ev, K_CG_EVENT_GESTURE);
            if let Some((x, y)) = host_pt {
                CGEventSetLocation(ev, CGPoint { x, y });
            }
            CGEventSetIntegerValueField(ev, K_CG_EVENT_FIELD_GESTURE_TYPE, K_CG_EVENT_GESTURE as i64);
            CGEventSetIntegerValueField(
                ev,
                K_CG_EVENT_FIELD_GESTURE_HID_SUBTYPE,
                K_CG_GESTURE_SUBTYPE_MAGNIFY,
            );
            CGEventSetDoubleValueField(
                ev,
                K_CG_EVENT_FIELD_GESTURE_MAGNIFICATION,
                delta.clamp(-2.0, 2.0) as f64,
            );
            CGEventSetIntegerValueField(ev, K_CG_EVENT_FIELD_GESTURE_PHASE, cg_phase);
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev.cast());
        }
        Ok(())
    }

    pub fn inject_smart_magnify(host_pt: Option<(f64, f64)>) -> Result<(), InputError> {
        unsafe {
            let ev = CGEventCreate(ptr::null());
            if ev.is_null() {
                return Err(InputError::Inject("CGEventCreate returned null".into()));
            }
            CGEventSetType(ev, K_CG_EVENT_GESTURE);
            if let Some((x, y)) = host_pt {
                CGEventSetLocation(ev, CGPoint { x, y });
            }
            CGEventSetIntegerValueField(ev, K_CG_EVENT_FIELD_GESTURE_TYPE, K_CG_EVENT_GESTURE as i64);
            CGEventSetIntegerValueField(
                ev,
                K_CG_EVENT_FIELD_GESTURE_HID_SUBTYPE,
                K_CG_GESTURE_SUBTYPE_SMART_MAGNIFY,
            );
            CGEventSetIntegerValueField(ev, K_CG_EVENT_FIELD_GESTURE_PHASE, 1);
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev.cast());
        }
        Ok(())
    }

    pub fn inject_navigate_native(_direction: NavigationGesture) -> Result<bool, InputError> {
        // Handled via Cmd+[ / Cmd+] in `NativeInputInjector` for universal Safari/Finder/Chrome support.
        Ok(false)
    }

    pub fn release_synthetic_ctrl() {}
}

#[cfg(target_os = "windows")]
mod platform {
    use std::time::Instant;

    use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VK_CONTROL,
    };

    use super::{GestureInjectorState, WIN_WHEEL_DELTA, WIN_WHEEL_UNITS_PER_PIXEL};
    use crate::InputError;

    const XBUTTON1: u32 = 1;
    const XBUTTON2: u32 = 2;

    fn send_inputs(inputs: &[INPUT]) -> Result<(), InputError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent == 0 {
            return Err(InputError::Inject("Win32 SendInput failed".into()));
        }
        Ok(())
    }

    fn mouse_input(flags: u32, mouse_data: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn ctrl_key_input(release: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: if release { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub fn inject_smooth_scroll(
        state: &mut GestureInjectorState,
        dx: f32,
        dy: f32,
        unit: ScrollUnit,
        phase: GesturePhase,
        momentum_phase: GesturePhase,
        _host_pt: Option<(f64, f64)>,
    ) -> Result<(), InputError> {
        let now = Instant::now();
        let reset_before = matches!(phase, GesturePhase::Began | GesturePhase::MayBegin)
            || matches!(momentum_phase, GesturePhase::Began);
        let reset_after = matches!(phase, GesturePhase::Ended | GesturePhase::Cancelled)
            || matches!(momentum_phase, GesturePhase::Ended | GesturePhase::Cancelled);

        let (wx, wy) = match unit {
            ScrollUnit::Pixel => state.pixel_scroll.add_and_take(
                dx * WIN_WHEEL_UNITS_PER_PIXEL,
                dy * WIN_WHEEL_UNITS_PER_PIXEL,
                reset_before,
                reset_after,
                now,
            ),
            ScrollUnit::Line => state.line_scroll.add_and_take(
                dx * WIN_WHEEL_DELTA,
                dy * WIN_WHEEL_DELTA,
                reset_before,
                reset_after,
                now,
            ),
        };

        let mut inputs = Vec::with_capacity(2);
        if wy != 0 {
            inputs.push(mouse_input(MOUSEEVENTF_WHEEL, wy as u32));
        }
        if wx != 0 {
            inputs.push(mouse_input(MOUSEEVENTF_HWHEEL, wx as u32));
        }
        send_inputs(&inputs)
    }

    pub fn inject_pinch(
        state: &mut GestureInjectorState,
        delta: f32,
        phase: GesturePhase,
        _host_pt: Option<(f64, f64)>,
        physical_ctrl_held: bool,
    ) -> Result<(), InputError> {
        let actions = state
            .pinch_synth
            .process(delta, phase, physical_ctrl_held, Instant::now());
        let mut inputs = Vec::with_capacity(3);
        if actions.press_ctrl {
            inputs.push(ctrl_key_input(false));
        }
        if actions.wheel_delta != 0 {
            inputs.push(mouse_input(MOUSEEVENTF_WHEEL, actions.wheel_delta as u32));
        }
        if actions.release_ctrl {
            inputs.push(ctrl_key_input(true));
        }
        send_inputs(&inputs)
    }

    pub fn inject_smart_magnify(_host_pt: Option<(f64, f64)>) -> Result<(), InputError> {
        // Windows has no universal system-level smart-zoom gesture; ignore cleanly.
        Ok(())
    }

    pub fn inject_navigate_native(direction: NavigationGesture) -> Result<bool, InputError> {
        let xbtn = match direction {
            NavigationGesture::Back => XBUTTON1,
            NavigationGesture::Forward => XBUTTON2,
        };
        let inputs = [
            mouse_input(MOUSEEVENTF_XDOWN, xbtn),
            mouse_input(MOUSEEVENTF_XUP, xbtn),
        ];
        send_inputs(&inputs)?;
        Ok(true)
    }

    pub fn release_synthetic_ctrl() {
        let _ = send_inputs(&[ctrl_key_input(true)]);
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::OnceLock;
    use std::time::Instant;

    use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::ConnectionExt as _;
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    use super::GestureInjectorState;
    use crate::InputError;

    /// Logical pixels per X11 discrete wheel click (matches Windows `40px` convention).
    const LINUX_PX_PER_NOTCH: f32 = 40.0;
    const XTEST_KEY_PRESS: u8 = 2;
    const XTEST_KEY_RELEASE: u8 = 3;
    const XTEST_BUTTON_PRESS: u8 = 4;
    const XTEST_BUTTON_RELEASE: u8 = 5;
    const XK_CONTROL_L: u32 = 0xffe3;
    const XK_0: u32 = 0x0030;

    fn x11_conn() -> Option<&'static (RustConnection, usize)> {
        static CONN: OnceLock<Option<(RustConnection, usize)>> = OnceLock::new();
        CONN.get_or_init(|| RustConnection::connect(None).ok())
            .as_ref()
    }

    fn find_keycode(conn: &RustConnection, target_keysym: u32) -> Option<u8> {
        let setup = conn.setup();
        let min_kc = setup.min_keycode;
        let max_kc = setup.max_keycode;
        let count = max_kc.saturating_sub(min_kc).saturating_add(1);
        let reply = conn.get_keyboard_mapping(min_kc, count).ok()?.reply().ok()?;
        let per = reply.keysyms_per_keycode as usize;
        if per == 0 {
            return None;
        }
        for (idx, chunk) in reply.keysyms.chunks(per).enumerate() {
            if chunk.contains(&target_keysym) {
                return Some(min_kc.saturating_add(idx as u8));
            }
        }
        None
    }

    fn xtest_click_button(button: u8, count: i32) -> Result<(), InputError> {
        let Some((conn, _)) = x11_conn() else {
            return Ok(());
        };
        let root = x11rb::NONE;
        for _ in 0..count.abs().min(32) {
            conn.xtest_fake_input(XTEST_BUTTON_PRESS, button, 0, root, 0, 0, 0)
                .map_err(|e| InputError::Inject(format!("XTest scroll press failed: {e}")))?;
            conn.xtest_fake_input(XTEST_BUTTON_RELEASE, button, 0, root, 0, 0, 0)
                .map_err(|e| InputError::Inject(format!("XTest scroll release failed: {e}")))?;
        }
        let _ = conn.flush();
        Ok(())
    }

    fn xtest_key(keysym: u32, pressed: bool) -> Result<(), InputError> {
        let Some((conn, _)) = x11_conn() else {
            return Ok(());
        };
        let Some(keycode) = find_keycode(conn, keysym) else {
            return Ok(());
        };
        let ev_type = if pressed {
            XTEST_KEY_PRESS
        } else {
            XTEST_KEY_RELEASE
        };
        conn.xtest_fake_input(ev_type, keycode, 0, x11rb::NONE, 0, 0, 0)
            .map_err(|e| InputError::Inject(format!("XTest key failed: {e}")))?;
        let _ = conn.flush();
        Ok(())
    }

    pub fn inject_smooth_scroll(
        state: &mut GestureInjectorState,
        dx: f32,
        dy: f32,
        unit: ScrollUnit,
        phase: GesturePhase,
        momentum_phase: GesturePhase,
        _host_pt: Option<(f64, f64)>,
    ) -> Result<(), InputError> {
        if !dx.is_finite() || !dy.is_finite() {
            return Ok(());
        }
        let reset_before = phase == GesturePhase::Began;
        let reset_after = matches!(phase, GesturePhase::Ended | GesturePhase::Cancelled)
            && matches!(
                momentum_phase,
                GesturePhase::None | GesturePhase::Ended | GesturePhase::Cancelled
            );
        let now = Instant::now();

        let (notches_x, notches_y) = match unit {
            ScrollUnit::Pixel => state.pixel_scroll.add_and_take(
                dx / LINUX_PX_PER_NOTCH,
                dy / LINUX_PX_PER_NOTCH,
                reset_before,
                reset_after,
                now,
            ),
            ScrollUnit::Line => {
                state
                    .line_scroll
                    .add_and_take(dx, dy, reset_before, reset_after, now)
            }
        };

        // X11 convention: button 4 = up (dy > 0), button 5 = down (dy < 0)
        if notches_y > 0 {
            xtest_click_button(4, notches_y)?;
        } else if notches_y < 0 {
            xtest_click_button(5, -notches_y)?;
        }
        // X11 convention: button 6 = left (dx > 0 natural / left), button 7 = right
        if notches_x > 0 {
            xtest_click_button(6, notches_x)?;
        } else if notches_x < 0 {
            xtest_click_button(7, -notches_x)?;
        }
        Ok(())
    }

    pub fn inject_pinch(
        state: &mut GestureInjectorState,
        delta: f32,
        phase: GesturePhase,
        _host_pt: Option<(f64, f64)>,
        physical_ctrl_held: bool,
    ) -> Result<(), InputError> {
        let actions = state
            .pinch_synth
            .process(delta, phase, physical_ctrl_held, Instant::now());

        if actions.press_ctrl {
            xtest_key(XK_CONTROL_L, true)?;
        }
        if actions.wheel_delta != 0 {
            // Convert Win32-scale WHEEL_DELTA (120 per notch) into X11 discrete notches via accumulator
            let notches = state.line_scroll.add_and_take(
                0.0,
                actions.wheel_delta as f32 / 120.0,
                false,
                false,
                Instant::now(),
            );
            if notches.1 > 0 {
                xtest_click_button(4, notches.1)?;
            } else if notches.1 < 0 {
                xtest_click_button(5, -notches.1)?;
            }
        }
        if actions.release_ctrl {
            xtest_key(XK_CONTROL_L, false)?;
        }
        Ok(())
    }

    pub fn inject_smart_magnify(_host_pt: Option<(f64, f64)>) -> Result<(), InputError> {
        // Ctrl+0 resets zoom in most Linux browsers, terminals, and editors
        xtest_key(XK_CONTROL_L, true)?;
        xtest_key(XK_0, true)?;
        xtest_key(XK_0, false)?;
        xtest_key(XK_CONTROL_L, false)?;
        Ok(())
    }

    pub fn inject_navigate_native(direction: NavigationGesture) -> Result<bool, InputError> {
        let Some(_) = x11_conn() else {
            return Ok(false);
        };
        // X11 standard side buttons: 8 = Back, 9 = Forward
        let btn = match direction {
            NavigationGesture::Back => 8,
            NavigationGesture::Forward => 9,
        };
        xtest_click_button(btn, 1)?;
        Ok(true)
    }

    pub fn release_synthetic_ctrl() {
        let _ = xtest_key(XK_CONTROL_L, false);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};

    use super::GestureInjectorState;
    use crate::InputError;

    pub fn inject_smooth_scroll(
        _state: &mut GestureInjectorState,
        _dx: f32,
        _dy: f32,
        _unit: ScrollUnit,
        _phase: GesturePhase,
        _momentum_phase: GesturePhase,
        _host_pt: Option<(f64, f64)>,
    ) -> Result<(), InputError> {
        Ok(())
    }

    pub fn inject_pinch(
        _state: &mut GestureInjectorState,
        _delta: f32,
        _phase: GesturePhase,
        _host_pt: Option<(f64, f64)>,
        _physical_ctrl_held: bool,
    ) -> Result<(), InputError> {
        Ok(())
    }

    pub fn inject_smart_magnify(_host_pt: Option<(f64, f64)>) -> Result<(), InputError> {
        Ok(())
    }

    pub fn inject_navigate_native(_direction: NavigationGesture) -> Result<bool, InputError> {
        Ok(false)
    }

    pub fn release_synthetic_ctrl() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_accumulator_preserves_subpixel_deltas_and_resets_on_idle_or_phase() {
        let mut acc = ScrollAccumulator::default();
        let t0 = Instant::now();

        // Three small 0.4px steps should accumulate to 1px rather than all dropping to 0.
        assert_eq!(acc.add_and_take(0.0, 0.4, false, false, t0), (0, 0));
        assert_eq!(
            acc.add_and_take(0.0, 0.4, false, false, t0 + Duration::from_millis(8)),
            (0, 0)
        );
        assert_eq!(
            acc.add_and_take(0.0, 0.4, false, false, t0 + Duration::from_millis(16)),
            (0, 1)
        );
        // Residual 0.2 + 0.8 = 1.0
        assert_eq!(
            acc.add_and_take(0.0, 0.8, false, false, t0 + Duration::from_millis(24)),
            (0, 1)
        );

        // Idle gap > 150ms discards stale sub-pixel remainder.
        assert_eq!(
            acc.add_and_take(0.5, 0.5, false, false, t0 + Duration::from_millis(300)),
            (0, 0)
        );
        // reset_before clears remainder before accumulating.
        assert_eq!(
            acc.add_and_take(0.6, 0.6, true, false, t0 + Duration::from_millis(308)),
            (0, 0)
        );
        // reset_after clears remainder after emitting.
        assert_eq!(
            acc.add_and_take(1.6, -2.4, false, true, t0 + Duration::from_millis(316)),
            (2, -1)
        );
        assert_eq!(
            acc.add_and_take(0.5, -0.5, false, false, t0 + Duration::from_millis(324)),
            (0, 0)
        );
    }

    #[test]
    fn pinch_to_wheel_synth_holds_and_releases_ctrl_safely() {
        let mut synth = PinchToWheelSynth::default();
        let t0 = Instant::now();

        let a1 = synth.process(0.0, GesturePhase::Began, false, t0);
        assert_eq!(
            a1,
            PinchWheelActions {
                press_ctrl: true,
                wheel_delta: 0,
                release_ctrl: false,
            }
        );
        assert!(synth.is_ctrl_synthetic_held());

        // Small delta below threshold accumulates without releasing Ctrl.
        let a2 = synth.process(0.01, GesturePhase::Changed, false, t0 + Duration::from_millis(8));
        assert_eq!(
            a2,
            PinchWheelActions {
                press_ctrl: false,
                wheel_delta: 0,
                release_ctrl: false,
            }
        );

        // Next delta pushes past 12 units (0.01 + 0.025 = 0.035 * 600 = 21).
        let a3 = synth.process(0.025, GesturePhase::Changed, false, t0 + Duration::from_millis(16));
        assert_eq!(
            a3,
            PinchWheelActions {
                press_ctrl: false,
                wheel_delta: 21,
                release_ctrl: false,
            }
        );

        // Ended releases synthetic Ctrl.
        let a4 = synth.process(0.0, GesturePhase::Ended, false, t0 + Duration::from_millis(24));
        assert_eq!(
            a4,
            PinchWheelActions {
                press_ctrl: false,
                wheel_delta: 0,
                release_ctrl: true,
            }
        );
        assert!(!synth.is_ctrl_synthetic_held());
    }

    #[test]
    fn pinch_to_wheel_synth_respects_physical_ctrl_and_idle_expiry() {
        let mut synth = PinchToWheelSynth::default();
        let t0 = Instant::now();

        // If user physically holds Ctrl, synth must neither press nor release Ctrl.
        let a1 = synth.process(0.05, GesturePhase::Changed, true, t0);
        assert!(!a1.press_ctrl);
        assert_eq!(a1.wheel_delta, 30);
        let a2 = synth.process(0.0, GesturePhase::Ended, true, t0 + Duration::from_millis(10));
        assert!(!a2.release_ctrl);

        // Dropped Ended packet is recovered by idle expiry.
        let a3 = synth.process(0.05, GesturePhase::Began, false, t0 + Duration::from_millis(20));
        assert!(a3.press_ctrl);
        assert!(!synth.expire_if_idle(false, t0 + Duration::from_millis(200)));
        assert!(synth.expire_if_idle(false, t0 + Duration::from_millis(400)));
        assert!(!synth.is_ctrl_synthetic_held());
    }

    #[test]
    fn cg_phase_mappings_match_macos_sdk_constants() {
        assert_eq!(to_cg_scroll_phase(GesturePhase::None), 0);
        assert_eq!(to_cg_scroll_phase(GesturePhase::Began), 1);
        assert_eq!(to_cg_scroll_phase(GesturePhase::Changed), 2);
        assert_eq!(to_cg_scroll_phase(GesturePhase::Ended), 4);
        assert_eq!(to_cg_scroll_phase(GesturePhase::Cancelled), 8);
        assert_eq!(to_cg_scroll_phase(GesturePhase::MayBegin), 128);

        assert_eq!(to_cg_momentum_phase(GesturePhase::None), 0);
        assert_eq!(to_cg_momentum_phase(GesturePhase::Began), 1);
        assert_eq!(to_cg_momentum_phase(GesturePhase::Changed), 2);
        assert_eq!(to_cg_momentum_phase(GesturePhase::Ended), 3);
    }

    #[test]
    fn windows_wheel_scaling_roundtrips_one_detent_to_forty_logical_px() {
        assert!((WIN_WHEEL_DELTA / WIN_WHEEL_UNITS_PER_PIXEL - 40.0).abs() < 1e-5);
    }
}
