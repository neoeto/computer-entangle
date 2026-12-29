//! Platform-native trackpad gesture, smooth inertial scroll, and side-button / navigation
//! event capture for remote desktop session windows.
//!
//! Why native hooks are needed on top of Iced 0.14:
//! - `iced_winit 0.14` drops `winit`'s `PinchGesture`, `DoubleTapGesture`, and `MouseWheel`
//!   touch/momentum phases (`NSEventPhase`).
//! - On macOS, `NSEvent::addLocalMonitorForEventsMatchingMask` captures full-fidelity
//!   `ScrollWheel` (with `hasPreciseScrollingDeltas`, `phase`, `momentumPhase`), `Magnify`,
//!   `SmartMagnify`, and `Swipe` events strictly inside the remote video canvas, leaving
//!   toolbar / terminal / chat widgets untouched.
//! - On Windows, a per-window `SetWindowSubclass` hook attaches `DirectManipulation` for
//!   Precision Touchpad smooth inertial scrolling + two-finger pinch-to-zoom (without fake
//!   `VK_CONTROL`), plus high-resolution `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL`, `WM_GESTURE`
//!   (`GID_ZOOM`), and `WM_APPCOMMAND` (`BROWSER_BACKWARD` / `BROWSER_FORWARD`).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};
use iced::{Point, Rectangle, window};
use parking_lot::Mutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::message::Message;

/// Policy for physical mouse side buttons (`Back` / `Forward`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SideButtonMode {
    /// Pass physical side buttons 1:1 (`OtherMouse(3/4)` on macOS, `XBUTTON1/2` on Windows).
    #[default]
    NativePassthrough,
    /// Convert side buttons into OS navigation gestures (`Cmd+[`/`Cmd+]` on macOS for Safari/Finder,
    /// `XBUTTON1/2` on Windows).
    NavigateShortcut,
}

/// Event emitted by the native macOS/Windows window hook into the Iced event loop.
#[derive(Debug, Clone)]
pub struct NativeGestureEvent {
    pub window_id: window::Id,
    /// Pointer position in top-left logical window coordinates (matching Iced widget `bounds`).
    pub logical_pos: Point,
    pub kind: NativeGestureKind,
}

#[derive(Debug, Clone)]
pub enum NativeGestureKind {
    SmoothScroll {
        dx: f32,
        dy: f32,
        unit: ScrollUnit,
        phase: GesturePhase,
        momentum_phase: GesturePhase,
    },
    Pinch {
        delta: f32,
        phase: GesturePhase,
    },
    SmartMagnify,
    Navigate(NavigationGesture),
}

/// Shared state updated by `VideoCanvasProgram` so the native UI-thread hook knows the exact
/// current video canvas rectangle and whether input capture is active.
#[derive(Debug, Clone)]
pub struct NativeCanvasTarget {
    pub window_id: window::Id,
    /// Video canvas bounds in top-left logical window coordinates.
    pub bounds: Rectangle,
    /// `true` only when the remote video canvas should intercept scroll/gesture events.
    pub capture_enabled: bool,
    /// `true` when pinch-to-zoom / smart-magnify / swipe gestures are enabled for this session.
    pub gestures_enabled: bool,
    pub scale_factor: f32,
    /// `true` once the native platform hook has attached to this window (suppresses fallback wheel).
    pub native_hook_attached: bool,
}

impl NativeCanvasTarget {
    pub fn new(window_id: window::Id, scale_factor: f32) -> Self {
        Self {
            window_id,
            bounds: Rectangle::new(Point::ORIGIN, iced::Size::ZERO),
            capture_enabled: false,
            gestures_enabled: true,
            scale_factor,
            native_hook_attached: false,
        }
    }

    /// Returns `true` when `logical_pos` falls inside the live video canvas while capture is enabled.
    pub fn hit_test(&self, logical_pos: Point) -> bool {
        self.capture_enabled
            && self.bounds.width > 1.0
            && self.bounds.height > 1.0
            && self.bounds.contains(logical_pos)
    }
}

pub type NativeCanvasSlot = Arc<Mutex<NativeCanvasTarget>>;

struct GestureBus {
    tx: UnboundedSender<NativeGestureEvent>,
    rx: Arc<tokio::sync::Mutex<UnboundedReceiver<NativeGestureEvent>>>,
}

fn gesture_bus() -> &'static GestureBus {
    static BUS: OnceLock<GestureBus> = OnceLock::new();
    BUS.get_or_init(|| {
        let (tx, rx) = unbounded_channel();
        GestureBus {
            tx,
            rx: Arc::new(tokio::sync::Mutex::new(rx)),
        }
    })
}

fn emit_gesture(ev: NativeGestureEvent) {
    let _ = gesture_bus().tx.send(ev);
}

#[allow(dead_code)]
fn window_registry() -> &'static Mutex<HashMap<usize, NativeCanvasSlot>> {
    static REG: OnceLock<Mutex<HashMap<usize, NativeCanvasSlot>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Iced subscription stream delivering native macOS/Windows trackpad gestures & smooth scroll.
pub fn build_native_gesture_stream() -> impl iced::futures::Stream<Item = Message> {
    let rx = gesture_bus().rx.clone();
    iced::futures::stream::unfold(rx, |rx| async move {
        let mut guard = rx.lock().await;
        let ev = guard.recv().await?;
        drop(guard);
        Some((Message::SessionNativeGesture(ev), rx))
    })
}

/// Attach platform-native gesture & smooth-scroll capture to a session window.
/// Intended to be invoked inside `iced::window::run(window_id, ...)`.
pub fn attach_window(window: &dyn iced::window::Window, slot: NativeCanvasSlot) -> bool {
    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let attached = platform::attach(handle.as_raw(), slot.clone());
    slot.lock().native_hook_attached = attached;
    attached
}

/// Detach any native hook registered for `window_id` when the session window closes.
pub fn detach_window(window_id: window::Id) {
    platform::detach(window_id);
}

/// Flip macOS AppKit bottom-left coordinates `(x, y)` into Iced top-left logical coordinates.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn flip_appkit_point(x: f64, y: f64, content_height: f64) -> Point {
    Point::new(x as f32, (content_height - y) as f32)
}

/// Convert Win32 raw wheel delta (`1/120` detent units) into `(ScrollUnit, scaled_delta)`.
/// High-resolution Precision Touchpad / smooth mouse wheel deltas (`|raw| % 120 != 0`) are kept
/// in pixel units (`raw / 3.0`, matching `120 units = 40 logical px`); notched wheels stay `Line`.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn classify_win_wheel_delta(raw: i16) -> (ScrollUnit, f32) {
    let raw_f = raw as f32;
    if raw % 120 != 0 {
        (ScrollUnit::Pixel, raw_f / 3.0)
    } else {
        (ScrollUnit::Line, raw_f / 120.0)
    }
}

/// Compute incremental magnification delta from consecutive DirectManipulation scale values
/// (matching macOS `NSEvent.magnification`: positive = zoom in, negative = zoom out).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn compute_scale_magnification_delta(prev_scale: f32, current_scale: f32) -> f32 {
    if prev_scale <= 1e-4 || !prev_scale.is_finite() || !current_scale.is_finite() {
        return 0.0;
    }
    ((current_scale / prev_scale) - 1.0).clamp(-1.5, 1.5)
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ptr::{self, NonNull};
    use std::sync::Once;

    use block2::RcBlock;
    use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};
    use iced::window;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventPhase, NSEventType, NSView};
    use raw_window_handle::RawWindowHandle;

    use super::{
        NativeCanvasSlot, NativeGestureEvent, NativeGestureKind, emit_gesture, flip_appkit_point,
        window_registry,
    };

    fn map_ns_phase(phase: NSEventPhase) -> GesturePhase {
        if phase.contains(NSEventPhase::Cancelled) {
            GesturePhase::Cancelled
        } else if phase.contains(NSEventPhase::Ended) {
            GesturePhase::Ended
        } else if phase.contains(NSEventPhase::Changed) {
            GesturePhase::Changed
        } else if phase.contains(NSEventPhase::Began) {
            GesturePhase::Began
        } else if phase.contains(NSEventPhase::MayBegin) {
            GesturePhase::MayBegin
        } else {
            GesturePhase::None
        }
    }

    fn ensure_local_monitor_installed() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            let mask = NSEventMask::ScrollWheel
                | NSEventMask::Magnify
                | NSEventMask::SmartMagnify
                | NSEventMask::Swipe;

            let handler = RcBlock::new(|ev_ptr: NonNull<NSEvent>| -> *mut NSEvent {
                let Some(mtm) = MainThreadMarker::new() else {
                    return ev_ptr.as_ptr();
                };
                let event = unsafe { ev_ptr.as_ref() };
                let Some(ns_win) = event.window(mtm) else {
                    return ev_ptr.as_ptr();
                };
                let win_key = Retained::as_ptr(&ns_win) as usize;
                let slot = {
                    let reg = window_registry().lock();
                    reg.get(&win_key).cloned()
                };
                let Some(slot) = slot else {
                    return ev_ptr.as_ptr();
                };

                let loc = event.locationInWindow();
                let content_h = ns_win
                    .contentView()
                    .map(|v| v.bounds().size.height)
                    .unwrap_or_else(|| ns_win.frame().size.height);
                let logical_pos = flip_appkit_point(loc.x, loc.y, content_h);

                let (window_id, hit, gestures_enabled) = {
                    let t = slot.lock();
                    (t.window_id, t.hit_test(logical_pos), t.gestures_enabled)
                };
                if !hit {
                    return ev_ptr.as_ptr();
                }

                let ev_type = event.r#type();
                let kind = if ev_type == NSEventType::ScrollWheel {
                    let unit = if event.hasPreciseScrollingDeltas() {
                        ScrollUnit::Pixel
                    } else {
                        ScrollUnit::Line
                    };
                    // Protocol convention: +dx scrolls right, +dy scrolls up.
                    // macOS scrollingDeltaX > 0 moves content right (= scrolls left), so negate X.
                    let dx = -(event.scrollingDeltaX() as f32);
                    let dy = event.scrollingDeltaY() as f32;
                    let phase = map_ns_phase(event.phase());
                    let momentum_phase = map_ns_phase(event.momentumPhase());
                    Some(NativeGestureKind::SmoothScroll {
                        dx,
                        dy,
                        unit,
                        phase,
                        momentum_phase,
                    })
                } else if ev_type == NSEventType::Magnify && gestures_enabled {
                    let delta = event.magnification() as f32;
                    let phase = map_ns_phase(event.phase());
                    Some(NativeGestureKind::Pinch { delta, phase })
                } else if ev_type == NSEventType::SmartMagnify && gestures_enabled {
                    Some(NativeGestureKind::SmartMagnify)
                } else if ev_type == NSEventType::Swipe && gestures_enabled {
                    // macOS NSEvent.deltaX: -1.0 = swipe right (Back), +1.0 = swipe left (Forward).
                    let dx = event.deltaX() as f32;
                    if dx < -0.1 {
                        Some(NativeGestureKind::Navigate(NavigationGesture::Back))
                    } else if dx > 0.1 {
                        Some(NativeGestureKind::Navigate(NavigationGesture::Forward))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(kind) = kind {
                    emit_gesture(NativeGestureEvent {
                        window_id,
                        logical_pos,
                        kind,
                    });
                    // Consume the event so winit/iced does not double-deliver WheelScrolled.
                    ptr::null_mut()
                } else {
                    ev_ptr.as_ptr()
                }
            });

            // Keep the monitor token alive for the lifetime of the app process.
            if let Some(monitor) =
                unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
            {
                std::mem::forget(monitor);
            }
            std::mem::forget(handler);
        });
    }

    pub fn attach(raw: RawWindowHandle, slot: NativeCanvasSlot) -> bool {
        let RawWindowHandle::AppKit(handle) = raw else {
            return false;
        };
        if MainThreadMarker::new().is_none() {
            return false;
        }
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let Some(ns_win) = view.window() else {
            return false;
        };
        let win_key = Retained::as_ptr(&ns_win) as usize;
        window_registry().lock().insert(win_key, slot);
        ensure_local_monitor_installed();
        true
    }

    pub fn detach(window_id: window::Id) {
        window_registry()
            .lock()
            .retain(|_, slot| slot.lock().window_id != window_id);
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::rc::Rc;

    use entangle_proto::{GesturePhase, NavigationGesture, ScrollUnit};
    use iced::{Point, window};
    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::{HWND as WinHwnd, RECT};
    use windows::Win32::Graphics::DirectManipulation::{
        DIRECTMANIPULATION_CONFIGURATION_INTERACTION, DIRECTMANIPULATION_CONFIGURATION_SCALING,
        DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA,
        DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X,
        DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y, DIRECTMANIPULATION_INERTIA,
        DIRECTMANIPULATION_READY, DIRECTMANIPULATION_RUNNING, DIRECTMANIPULATION_STATUS,
        DirectManipulationManager, IDirectManipulationContent, IDirectManipulationManager,
        IDirectManipulationUpdateManager, IDirectManipulationViewport,
        IDirectManipulationViewportEventHandler, IDirectManipulationViewportEventHandler_Impl,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::{Ref, Result as WinResult, implement};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::Touch::{
        CloseGestureInfoHandle, GESTUREINFO, GID_ZOOM, GetGestureInfo, HGESTUREINFO,
    };
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DM_POINTERHITTEST, GF_BEGIN, GF_END, KillTimer, SetTimer, WM_APPCOMMAND, WM_GESTURE,
        WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_NCDESTROY, WM_TIMER,
    };

    const APPCOMMAND_BROWSER_BACKWARD: u32 = 1;
    const APPCOMMAND_BROWSER_FORWARD: u32 = 2;

    use super::{
        NativeCanvasSlot, NativeGestureEvent, NativeGestureKind, classify_win_wheel_delta,
        compute_scale_magnification_delta, emit_gesture, window_registry,
    };

    const SUBCLASS_ID: usize = 0x454E_5447; // "ENTG"
    const DM_TIMER_ID: usize = 0x454E_5448;
    const IDENTITY_MATRIX: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

    struct DmTracking {
        slot: NativeCanvasSlot,
        last_logical_pos: Point,
        prev_scale: f32,
        prev_tx: f32,
        prev_ty: f32,
        in_inertia: bool,
        pinch_active: bool,
        scroll_active: bool,
        timer_running: bool,
    }

    #[implement(IDirectManipulationViewportEventHandler)]
    struct DmEventHandler {
        state: Rc<RefCell<DmTracking>>,
    }

    impl IDirectManipulationViewportEventHandler_Impl for DmEventHandler_Impl {
        fn OnViewportStatusChanged(
            &self,
            viewport: Ref<'_, IDirectManipulationViewport>,
            current: DIRECTMANIPULATION_STATUS,
            previous: DIRECTMANIPULATION_STATUS,
        ) -> WinResult<()> {
            let mut st = self.state.borrow_mut();
            let (window_id, capture_enabled, gestures_enabled) = {
                let t = st.slot.lock();
                (t.window_id, t.capture_enabled, t.gestures_enabled)
            };
            let pos = st.last_logical_pos;

            if current == DIRECTMANIPULATION_RUNNING && previous != DIRECTMANIPULATION_RUNNING {
                st.prev_scale = 1.0;
                st.prev_tx = 0.0;
                st.prev_ty = 0.0;
                st.in_inertia = false;
                st.pinch_active = false;
                st.scroll_active = false;
            } else if current == DIRECTMANIPULATION_INERTIA {
                if st.scroll_active && capture_enabled {
                    emit_gesture(NativeGestureEvent {
                        window_id,
                        logical_pos: pos,
                        kind: NativeGestureKind::SmoothScroll {
                            dx: 0.0,
                            dy: 0.0,
                            unit: ScrollUnit::Pixel,
                            phase: GesturePhase::Ended,
                            momentum_phase: GesturePhase::None,
                        },
                    });
                }
                if st.pinch_active && capture_enabled && gestures_enabled {
                    emit_gesture(NativeGestureEvent {
                        window_id,
                        logical_pos: pos,
                        kind: NativeGestureKind::Pinch {
                            delta: 0.0,
                            phase: GesturePhase::Ended,
                        },
                    });
                    st.pinch_active = false;
                }
                st.in_inertia = true;
            } else if current == DIRECTMANIPULATION_READY {
                if capture_enabled {
                    if st.pinch_active && gestures_enabled {
                        emit_gesture(NativeGestureEvent {
                            window_id,
                            logical_pos: pos,
                            kind: NativeGestureKind::Pinch {
                                delta: 0.0,
                                phase: GesturePhase::Ended,
                            },
                        });
                    }
                    if st.scroll_active {
                        emit_gesture(NativeGestureEvent {
                            window_id,
                            logical_pos: pos,
                            kind: NativeGestureKind::SmoothScroll {
                                dx: 0.0,
                                dy: 0.0,
                                unit: ScrollUnit::Pixel,
                                phase: if st.in_inertia {
                                    GesturePhase::None
                                } else {
                                    GesturePhase::Ended
                                },
                                momentum_phase: if st.in_inertia {
                                    GesturePhase::Ended
                                } else {
                                    GesturePhase::None
                                },
                            },
                        });
                    }
                }
                st.in_inertia = false;
                st.pinch_active = false;
                st.scroll_active = false;
                st.prev_scale = 1.0;
                st.prev_tx = 0.0;
                st.prev_ty = 0.0;
                if let Some(vp) = viewport.as_ref() {
                    if let Ok(content) = unsafe { vp.GetPrimaryContent::<IDirectManipulationContent>() }
                    {
                        let _ = unsafe { content.SyncContentTransform(&IDENTITY_MATRIX) };
                    }
                }
            }
            Ok(())
        }

        fn OnViewportUpdated(&self, _viewport: Ref<'_, IDirectManipulationViewport>) -> WinResult<()> {
            Ok(())
        }

        fn OnContentUpdated(
            &self,
            _viewport: Ref<'_, IDirectManipulationViewport>,
            content: Ref<'_, IDirectManipulationContent>,
        ) -> WinResult<()> {
            let Some(content) = content.as_ref() else {
                return Ok(());
            };
            let mut matrix = IDENTITY_MATRIX;
            if unsafe { content.GetContentTransform(&mut matrix) }.is_err() {
                return Ok(());
            }

            let mut st = self.state.borrow_mut();
            let (window_id, capture_enabled, gestures_enabled, sf) = {
                let t = st.slot.lock();
                (
                    t.window_id,
                    t.capture_enabled,
                    t.gestures_enabled,
                    t.scale_factor.max(0.5),
                )
            };
            if !capture_enabled {
                return Ok(());
            }
            let pos = st.last_logical_pos;

            let scale = matrix[0];
            let tx = matrix[4];
            let ty = matrix[5];

            let pinch_delta = compute_scale_magnification_delta(st.prev_scale, scale);
            let dtx = (tx - st.prev_tx) / sf;
            let dty = (ty - st.prev_ty) / sf;
            st.prev_scale = scale;
            st.prev_tx = tx;
            st.prev_ty = ty;

            if gestures_enabled && pinch_delta.abs() > 1e-4 {
                let phase = if !st.pinch_active {
                    st.pinch_active = true;
                    GesturePhase::Began
                } else {
                    GesturePhase::Changed
                };
                emit_gesture(NativeGestureEvent {
                    window_id,
                    logical_pos: pos,
                    kind: NativeGestureKind::Pinch {
                        delta: pinch_delta,
                        phase,
                    },
                });
                return Ok(());
            }

            if dtx.abs() > 0.05 || dty.abs() > 0.05 {
                let (phase, momentum_phase) = if st.in_inertia {
                    let mp = if !st.scroll_active {
                        st.scroll_active = true;
                        GesturePhase::Began
                    } else {
                        GesturePhase::Changed
                    };
                    (GesturePhase::None, mp)
                } else {
                    let p = if !st.scroll_active {
                        st.scroll_active = true;
                        GesturePhase::Began
                    } else {
                        GesturePhase::Changed
                    };
                    (p, GesturePhase::None)
                };

                // DirectManipulation content translation: positive ty moves content down (= scroll up),
                // positive tx moves content right (= scroll left, so negate for protocol +dx = right).
                emit_gesture(NativeGestureEvent {
                    window_id,
                    logical_pos: pos,
                    kind: NativeGestureKind::SmoothScroll {
                        dx: -dtx,
                        dy: dty,
                        unit: ScrollUnit::Pixel,
                        phase,
                        momentum_phase,
                    },
                });
            }
            Ok(())
        }
    }

    struct DirectManipulationSession {
        manager: IDirectManipulationManager,
        update_manager: IDirectManipulationUpdateManager,
        viewport: IDirectManipulationViewport,
        cookie: u32,
        tracking: Rc<RefCell<DmTracking>>,
    }

    impl DirectManipulationSession {
        fn new(hwnd: HWND, slot: NativeCanvasSlot) -> Option<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let manager: IDirectManipulationManager =
                    CoCreateInstance(&DirectManipulationManager, None, CLSCTX_INPROC_SERVER).ok()?;
                let win_hwnd = WinHwnd(hwnd);
                manager.Activate(win_hwnd).ok()?;
                let update_manager: IDirectManipulationUpdateManager =
                    manager.GetUpdateManager().ok()?;
                let viewport: IDirectManipulationViewport =
                    manager.CreateViewport(None, win_hwnd).ok()?;

                let config = DIRECTMANIPULATION_CONFIGURATION_INTERACTION
                    | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X
                    | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y
                    | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA
                    | DIRECTMANIPULATION_CONFIGURATION_SCALING;
                viewport.ActivateConfiguration(config).ok()?;

                let tracking = Rc::new(RefCell::new(DmTracking {
                    slot,
                    last_logical_pos: Point::ORIGIN,
                    prev_scale: 1.0,
                    prev_tx: 0.0,
                    prev_ty: 0.0,
                    in_inertia: false,
                    pinch_active: false,
                    scroll_active: false,
                    timer_running: false,
                }));
                let handler: IDirectManipulationViewportEventHandler = DmEventHandler {
                    state: tracking.clone(),
                }
                .into();
                let cookie = viewport.AddEventHandler(Some(win_hwnd), &handler).ok()?;
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: 4096,
                    bottom: 4096,
                };
                let _ = viewport.SetViewportRect(&rect);
                viewport.Enable().ok()?;

                Some(Self {
                    manager,
                    update_manager,
                    viewport,
                    cookie,
                    tracking,
                })
            }
        }

        fn teardown(&mut self, hwnd: HWND) {
            unsafe {
                let _ = self.viewport.RemoveEventHandler(self.cookie);
                let _ = self.viewport.Abandon();
                let _ = self.manager.Deactivate(WinHwnd(hwnd));
            }
        }
    }

    struct WinSubclassData {
        slot: NativeCanvasSlot,
        dm: Option<DirectManipulationSession>,
        prev_gesture_zoom_dist: Option<f32>,
    }

    fn window_scale_factor(hwnd: HWND, fallback: f32) -> f32 {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi >= 48 {
            (dpi as f32) / 96.0
        } else {
            fallback.max(0.5)
        }
    }

    fn screen_lparam_to_logical(hwnd: HWND, lparam: LPARAM, fallback_sf: f32) -> Point {
        let sx = (lparam & 0xFFFF) as i16 as i32;
        let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
        let mut pt = POINT { x: sx, y: sy };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut pt);
        }
        let sf = window_scale_factor(hwnd, fallback_sf);
        Point::new((pt.x as f32) / sf, (pt.y as f32) / sf)
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _uid_subclass: usize,
        ref_data: usize,
    ) -> LRESULT {
        if ref_data == 0 {
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        let data = unsafe { &mut *(ref_data as *mut WinSubclassData) };

        match msg {
            DM_POINTERHITTEST => {
                if let Some(dm) = data.dm.as_mut() {
                    let (hit, sf, bounds) = {
                        let t = data.slot.lock();
                        let pos = screen_lparam_to_logical(hwnd, lparam, t.scale_factor);
                        (t.hit_test(pos), t.scale_factor, (pos, t.bounds))
                    };
                    if hit {
                        let (pos, rect_bounds) = bounds;
                        let px_sf = window_scale_factor(hwnd, sf);
                        let vp_rect = RECT {
                            left: (rect_bounds.x * px_sf).round() as i32,
                            top: (rect_bounds.y * px_sf).round() as i32,
                            right: ((rect_bounds.x + rect_bounds.width) * px_sf).round() as i32,
                            bottom: ((rect_bounds.y + rect_bounds.height) * px_sf).round() as i32,
                        };
                        {
                            let mut tr = dm.tracking.borrow_mut();
                            tr.last_logical_pos = pos;
                            if !tr.timer_running {
                                tr.timer_running = true;
                                unsafe {
                                    let _ = SetTimer(hwnd, DM_TIMER_ID, 8, None);
                                }
                            }
                        }
                        let pointer_id = (wparam & 0xFFFF) as u32;
                        unsafe {
                            let _ = dm.viewport.SetViewportRect(&vp_rect);
                            let _ = dm.viewport.SetContact(pointer_id);
                            let _ = dm.update_manager.Update(None);
                        }
                    }
                }
            }
            WM_TIMER if wparam == DM_TIMER_ID => {
                if let Some(dm) = data.dm.as_mut() {
                    unsafe {
                        let _ = dm.update_manager.Update(None);
                    }
                    let still_active = {
                        let tr = dm.tracking.borrow();
                        tr.scroll_active || tr.pinch_active || tr.in_inertia
                    };
                    if !still_active {
                        dm.tracking.borrow_mut().timer_running = false;
                        unsafe {
                            let _ = KillTimer(hwnd, DM_TIMER_ID);
                        }
                    }
                }
                return 0;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let (window_id, hit, pos) = {
                    let t = data.slot.lock();
                    let pos = screen_lparam_to_logical(hwnd, lparam, t.scale_factor);
                    (t.window_id, t.hit_test(pos), pos)
                };
                if hit {
                    let raw = ((wparam >> 16) & 0xFFFF) as i16;
                    let (unit, scaled) = classify_win_wheel_delta(raw);
                    let (dx, dy) = if msg == WM_MOUSEWHEEL {
                        (0.0, scaled)
                    } else {
                        (scaled, 0.0)
                    };
                    emit_gesture(NativeGestureEvent {
                        window_id,
                        logical_pos: pos,
                        kind: NativeGestureKind::SmoothScroll {
                            dx,
                            dy,
                            unit,
                            phase: GesturePhase::None,
                            momentum_phase: GesturePhase::None,
                        },
                    });
                    return 0;
                }
            }
            WM_GESTURE => {
                let mut gi: GESTUREINFO = unsafe { std::mem::zeroed() };
                gi.cbSize = std::mem::size_of::<GESTUREINFO>() as u32;
                let hgi = lparam as HGESTUREINFO;
                if unsafe { GetGestureInfo(hgi, &mut gi) } != 0 && gi.dwID == GID_ZOOM {
                    let mut pt = POINT {
                        x: gi.ptsLocation.x as i32,
                        y: gi.ptsLocation.y as i32,
                    };
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut pt);
                    }
                    let (window_id, hit, gestures_enabled, pos) = {
                        let t = data.slot.lock();
                        let sf = window_scale_factor(hwnd, t.scale_factor);
                        let pos = Point::new((pt.x as f32) / sf, (pt.y as f32) / sf);
                        (t.window_id, t.hit_test(pos), t.gestures_enabled, pos)
                    };
                    if hit && gestures_enabled {
                        let dist = (gi.ullArguments as f32).max(1.0);
                        let is_begin = (gi.dwFlags & GF_BEGIN) != 0;
                        let is_end = (gi.dwFlags & GF_END) != 0;
                        let (delta, phase) = if is_begin {
                            data.prev_gesture_zoom_dist = Some(dist);
                            (0.0, GesturePhase::Began)
                        } else if is_end {
                            let d = data
                                .prev_gesture_zoom_dist
                                .take()
                                .map(|prev| compute_scale_magnification_delta(prev, dist))
                                .unwrap_or(0.0);
                            (d, GesturePhase::Ended)
                        } else {
                            let d = data
                                .prev_gesture_zoom_dist
                                .replace(dist)
                                .map(|prev| compute_scale_magnification_delta(prev, dist))
                                .unwrap_or(0.0);
                            (d, GesturePhase::Changed)
                        };
                        emit_gesture(NativeGestureEvent {
                            window_id,
                            logical_pos: pos,
                            kind: NativeGestureKind::Pinch { delta, phase },
                        });
                        unsafe {
                            let _ = CloseGestureInfoHandle(hgi);
                        }
                        return 0;
                    }
                }
            }
            WM_APPCOMMAND => {
                let cmd = (((lparam as usize) >> 16) & 0x0FFF) as u32;
                let dir = if cmd == APPCOMMAND_BROWSER_BACKWARD {
                    Some(NavigationGesture::Back)
                } else if cmd == APPCOMMAND_BROWSER_FORWARD {
                    Some(NavigationGesture::Forward)
                } else {
                    None
                };
                if let Some(direction) = dir {
                    let (window_id, capture_enabled, gestures_enabled, center) = {
                        let t = data.slot.lock();
                        let c = Point::new(
                            t.bounds.x + t.bounds.width * 0.5,
                            t.bounds.y + t.bounds.height * 0.5,
                        );
                        (t.window_id, t.capture_enabled, t.gestures_enabled, c)
                    };
                    if capture_enabled && gestures_enabled {
                        emit_gesture(NativeGestureEvent {
                            window_id,
                            logical_pos: center,
                            kind: NativeGestureKind::Navigate(direction),
                        });
                        return 1;
                    }
                }
            }
            WM_NCDESTROY => {
                let key = hwnd as usize;
                window_registry().lock().remove(&key);
                unsafe {
                    let _ = KillTimer(hwnd, DM_TIMER_ID);
                    let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID);
                }
                if let Some(mut dm) = data.dm.take() {
                    dm.teardown(hwnd);
                }
                unsafe {
                    drop(Box::from_raw(ref_data as *mut WinSubclassData));
                }
                return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            }
            _ => {}
        }

        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    pub fn attach(raw: RawWindowHandle, slot: NativeCanvasSlot) -> bool {
        let RawWindowHandle::Win32(handle) = raw else {
            return false;
        };
        let hwnd: HWND = handle.hwnd.get() as *mut c_void;
        let key = hwnd as usize;
        if window_registry().lock().contains_key(&key) {
            return true;
        }
        let dm = DirectManipulationSession::new(hwnd, slot.clone());
        let data = Box::new(WinSubclassData {
            slot: slot.clone(),
            dm,
            prev_gesture_zoom_dist: None,
        });
        let raw_ptr = Box::into_raw(data) as usize;
        let ok = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, raw_ptr) } != 0;
        if ok {
            window_registry().lock().insert(key, slot);
            true
        } else {
            unsafe {
                drop(Box::from_raw(raw_ptr as *mut WinSubclassData));
            }
            false
        }
    }

    pub fn detach(window_id: window::Id) {
        window_registry()
            .lock()
            .retain(|_, slot| slot.lock().window_id != window_id);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use iced::window;
    use raw_window_handle::RawWindowHandle;

    use super::NativeCanvasSlot;

    pub fn attach(_raw: RawWindowHandle, _slot: NativeCanvasSlot) -> bool {
        false
    }

    pub fn detach(_window_id: window::Id) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appkit_coordinate_flip_and_canvas_hit_test() {
        let pos = flip_appkit_point(200.0, 500.0, 780.0);
        assert_eq!(pos, Point::new(200.0, 280.0));

        let mut target = NativeCanvasTarget::new(window::Id::unique(), 2.0);
        target.bounds = Rectangle::new(Point::new(0.0, 42.0), iced::Size::new(1280.0, 738.0));
        target.capture_enabled = true;

        // Inside video canvas
        assert!(target.hit_test(Point::new(200.0, 280.0)));
        // Over top toolbar (y < 42) must NOT hit canvas
        assert!(!target.hit_test(Point::new(200.0, 20.0)));
        // Disabled capture never hits
        target.capture_enabled = false;
        assert!(!target.hit_test(Point::new(200.0, 280.0)));
    }

    #[test]
    fn windows_wheel_classification_and_scale_delta() {
        let (u1, d1) = classify_win_wheel_delta(120);
        assert_eq!(u1, ScrollUnit::Line);
        assert!((d1 - 1.0).abs() < 1e-5);

        let (u2, d2) = classify_win_wheel_delta(-24);
        assert_eq!(u2, ScrollUnit::Pixel);
        assert!((d2 - (-8.0)).abs() < 1e-5);

        let m_in = compute_scale_magnification_delta(1.0, 1.15);
        assert!((m_in - 0.15).abs() < 1e-5);
        let m_out = compute_scale_magnification_delta(1.0, 0.85);
        assert!((m_out - (-0.15)).abs() < 1e-5);
        assert_eq!(compute_scale_magnification_delta(0.0, 1.0), 0.0);
    }
}
