//! Native host-side click-through, capture-excluded outer-border glow indicator.
//!
//! Visually notifies the local user which physical display(s) are currently being remotely
//! controlled without interfering with local mouse/keyboard input or entering the remote video
//! stream.
//!
//! - **macOS**: Per-display borderless transparent `NSWindow` (`ignoresMouseEvents = true`,
//!   `level = 999` just below screen annotations, `NSWindowSharingNone`) driven 100% by WindowServer
//!   GPU Core Animation (`CAGradientLayer` exponential edge mask + `CABasicAnimation`), yielding
//!   0% CPU usage and native 60/120Hz ProMotion smoothness.
//! - **Windows**: Dedicated Win32 layered-window thread creating 4 disjoint thin edge windows
//!   (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`,
//!   `WDA_EXCLUDEFROMCAPTURE`). `Static` and `Breathing` modes rasterize once and modulate GPU
//!   `SourceConstantAlpha` with zero pixel copies; `Flowing` updates only the 4 thin strips.

use entangle_identity::{ControlGlowColor, ControlGlowConfig, ControlGlowIntensity};
use entangle_proto::DisplayInfo;

/// Cross-platform handle managing host-side screen border glow overlays.
pub struct HostGlowOverlay {
    inner: platform::PlatformGlowOverlay,
}

impl HostGlowOverlay {
    pub fn new() -> Self {
        Self {
            inner: platform::PlatformGlowOverlay::new(),
        }
    }

    /// Synchronize native glow overlays to match `active_display_ids`, their `displays` geometry,
    /// and the active `config`. Passing an empty `active_display_ids` or `config.enabled == false`
    /// hides all overlays immediately.
    pub fn sync(
        &mut self,
        active_display_ids: &[u32],
        displays: &[DisplayInfo],
        config: ControlGlowConfig,
    ) {
        if !config.enabled || active_display_ids.is_empty() {
            self.inner.clear_all();
            return;
        }
        let targets: Vec<DisplayInfo> = active_display_ids
            .iter()
            .filter_map(|&id| {
                displays
                    .iter()
                    .find(|d| d.id == id)
                    .or_else(|| (active_display_ids.len() == 1).then(|| displays.first()).flatten())
                    .cloned()
            })
            .collect();
        if targets.is_empty() {
            self.inner.clear_all();
            return;
        }
        self.inner.sync(&targets, config);
    }

    /// Immediately hide and release all native glow overlay windows.
    pub fn clear_all(&mut self) {
        self.inner.clear_all();
    }
}

impl Default for HostGlowOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HostGlowOverlay {
    fn drop(&mut self) {
        self.clear_all();
    }
}

// ============================================================================
// Shared optical falloff, palette, and animation math (unit-tested cross-platform)
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub(crate) struct GlowVisualParams {
    pub logical_thickness: f32,
    pub rim_alpha: f32,
    pub halo_alpha: f32,
}

pub(crate) const BREATHING_CYCLE_SECS: f64 = 3.2;
pub(crate) const BREATHING_MIN_OPACITY: f32 = 0.36;
pub(crate) const BREATHING_MAX_OPACITY: f32 = 1.00;
pub(crate) const STATIC_OPACITY: f32 = 0.78;
pub(crate) const FLOWING_CYCLE_SECS: f64 = 6.5;

pub(crate) fn visual_params(intensity: ControlGlowIntensity) -> GlowVisualParams {
    match intensity {
        ControlGlowIntensity::Subtle => GlowVisualParams {
            logical_thickness: 16.0,
            rim_alpha: 0.42,
            halo_alpha: 0.18,
        },
        ControlGlowIntensity::Standard => GlowVisualParams {
            logical_thickness: 24.0,
            rim_alpha: 0.62,
            halo_alpha: 0.30,
        },
        ControlGlowIntensity::Vivid => GlowVisualParams {
            logical_thickness: 34.0,
            rim_alpha: 0.80,
            halo_alpha: 0.44,
        },
    }
}

/// Normalized inward distance `t` in `[0.0, 1.0]` (0 = bezel edge, 1 = inner fade-to-zero boundary)
/// mapped to a subtle optical alpha combining a crisp luminous rim with exponential halo decay.
pub(crate) fn glow_edge_alpha(t: f32, params: GlowVisualParams) -> f32 {
    if t >= 1.0 {
        return 0.0;
    }
    let t = t.clamp(0.0, 1.0);
    // Crisp ~1.5px outer rim that smoothly tapers into the exponential inward halo
    let rim_width = (1.6 / params.logical_thickness.max(4.0)).clamp(0.04, 0.20);
    let rim = if t < rim_width {
        let u = 1.0 - (t / rim_width);
        params.rim_alpha * u * u
    } else {
        0.0
    };
    let halo = params.halo_alpha * (1.0 - t).powf(2.6);
    (rim + halo).clamp(0.0, 0.92)
}

/// Screen-blend two perpendicular edge alphas at display corners:
/// C-infinity continuous with zero diagonal crease or rectangular corner over-brightening.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn corner_screen_blend(ax: f32, ay: f32) -> f32 {
    let ax = ax.clamp(0.0, 1.0);
    let ay = ay.clamp(0.0, 1.0);
    1.0 - (1.0 - ax) * (1.0 - ay)
}

/// Normalized RGB tuple `[r, g, b]` in `0.0..=1.0` for primary, companion, and soft highlight tones.
pub(crate) fn glow_palette_f32(color: ControlGlowColor) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let (p, s) = color.rgb_pair();
    let c1 = [
        f32::from(p[0]) / 255.0,
        f32::from(p[1]) / 255.0,
        f32::from(p[2]) / 255.0,
    ];
    let c2 = [
        f32::from(s[0]) / 255.0,
        f32::from(s[1]) / 255.0,
        f32::from(s[2]) / 255.0,
    ];
    // Lift companion color slightly toward white for the flowing wave crest
    let hi = [
        c2[0] + (1.0 - c2[0]) * 0.42,
        c2[1] + (1.0 - c2[1]) * 0.42,
        c2[2] + (1.0 - c2[2]) * 0.42,
    ];
    (c1, c2, hi)
}

/// Smooth breathing opacity envelope in `[BREATHING_MIN_OPACITY, BREATHING_MAX_OPACITY]`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn breathing_opacity(elapsed_secs: f64) -> f32 {
    let phase = (elapsed_secs / BREATHING_CYCLE_SECS) * std::f64::consts::TAU;
    let wave = (0.5 - 0.5 * phase.cos()) as f32;
    BREATHING_MIN_OPACITY + (BREATHING_MAX_OPACITY - BREATHING_MIN_OPACITY) * wave
}

/// Evaluate the flowing perimeter tint & alpha multiplier at normalized angle `u` in `[0.0, 1.0)`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn sample_flowing_stop(u: f32, color: ControlGlowColor) -> ([f32; 3], f32) {
    let (c1, c2, hi) = glow_palette_f32(color);
    let u = u.rem_euclid(1.0);
    // Single graceful highlight crest over an always-visible soft ambient base
    let dist = ((u - 0.5).abs() * 2.0).clamp(0.0, 1.0);
    let wave = (1.0 - dist).powf(2.2);
    let crest = (1.0 - (dist * 2.2).min(1.0)).powf(2.0);

    let r = c1[0] * (1.0 - wave) + c2[0] * wave;
    let g = c1[1] * (1.0 - wave) + c2[1] * wave;
    let b = c1[2] * (1.0 - wave) + c2[2] * wave;

    let rgb = [
        r + (hi[0] - r) * crest,
        g + (hi[1] - g) * crest,
        b + (hi[2] - b) * crest,
    ];
    let alpha_mul = 0.46 + 0.54 * wave;
    (rgb, alpha_mul)
}

// ============================================================================
// macOS Implementation: Pure GPU Core Animation (0% CPU, 60/120Hz ProMotion)
// ============================================================================

#[cfg(target_os = "macos")]
mod platform {
    use std::collections::HashMap;
    use std::ffi::{CStr, c_void};
    use std::ptr;

    use entangle_identity::{ControlGlowConfig, ControlGlowStyle};
    use entangle_media::{
        notify_excluded_capture_windows_changed, register_excluded_capture_window,
        unregister_excluded_capture_window,
    };
    use entangle_proto::DisplayInfo;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit::{
        NSBackingStoreType, NSColor, NSScreen, NSWindow, NSWindowCollectionBehavior,
        NSWindowSharingType, NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use super::{
        BREATHING_CYCLE_SECS, BREATHING_MAX_OPACITY, BREATHING_MIN_OPACITY, FLOWING_CYCLE_SECS,
        STATIC_OPACITY, glow_edge_alpha, glow_palette_f32, visual_params,
    };

    /// Just below `HostAnnotationOverlay` (1000) so remote annotations always render on top
    /// while remaining above all standard apps, Dock, menu bar, and full-screen spaces.
    const GLOW_WINDOW_LEVEL: isize = 999;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CGColorSpaceRef = *mut c_void;
    type CGColorRef = *mut c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeArrayCallBacks: c_void;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const i8,
            encoding: u32,
        ) -> CFStringRef;
        fn CFNumberCreate(
            allocator: *const c_void,
            the_type: isize,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            num_values: isize,
            callbacks: *const c_void,
        ) -> CFArrayRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
        fn CGColorSpaceRelease(space: CGColorSpaceRef);
        fn CGColorCreate(space: CGColorSpaceRef, components: *const f64) -> CGColorRef;
        fn CGColorRelease(color: CGColorRef);
    }

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {}

    struct OwnedCf(CFTypeRef);

    impl OwnedCf {
        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    struct OwnedCgColor(CGColorRef);

    impl OwnedCgColor {
        fn as_ptr(&self) -> CGColorRef {
            self.0
        }
    }

    impl Drop for OwnedCgColor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGColorRelease(self.0) };
            }
        }
    }

    fn cf_string(s: &CStr) -> OwnedCf {
        let ptr = unsafe {
            CFStringCreateWithCString(ptr::null(), s.as_ptr(), K_CF_STRING_ENCODING_UTF8)
        };
        OwnedCf(ptr)
    }

    fn cf_f64(val: f64) -> OwnedCf {
        let ptr = unsafe {
            CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_FLOAT64_TYPE,
                (&val as *const f64).cast::<c_void>(),
            )
        };
        OwnedCf(ptr)
    }

    fn cf_array(items: &[*const c_void]) -> OwnedCf {
        let ptr = unsafe {
            CFArrayCreate(
                ptr::null(),
                items.as_ptr(),
                items.len() as isize,
                &kCFTypeArrayCallBacks as *const c_void,
            )
        };
        OwnedCf(ptr)
    }

    fn make_cg_color(space: CGColorSpaceRef, r: f32, g: f32, b: f32, a: f32) -> OwnedCgColor {
        let comps: [f64; 4] = [f64::from(r), f64::from(g), f64::from(b), f64::from(a)];
        OwnedCgColor(unsafe { CGColorCreate(space, comps.as_ptr()) })
    }

    struct DisplayGlowWindow {
        window: Retained<NSWindow>,
        excluded_window_id: Option<u32>,
        frame: NSRect,
        applied_config: Option<ControlGlowConfig>,
        visible: bool,
    }

    impl DisplayGlowWindow {
        fn register_capture_exclusion(&mut self, notify_if_existing: bool) {
            let win_num = self.window.windowNumber();
            if let Ok(wid) = u32::try_from(win_num)
                && wid > 0
            {
                if self.excluded_window_id != Some(wid) {
                    if let Some(old) = self.excluded_window_id.replace(wid) {
                        unregister_excluded_capture_window(old);
                    }
                    register_excluded_capture_window(wid);
                } else if notify_if_existing {
                    notify_excluded_capture_windows_changed();
                }
            }
        }

        fn unregister_capture_exclusion(&mut self) {
            if let Some(wid) = self.excluded_window_id.take() {
                unregister_excluded_capture_window(wid);
            }
        }
    }

    pub struct PlatformGlowOverlay {
        windows: HashMap<u32, DisplayGlowWindow>,
    }

    impl PlatformGlowOverlay {
        pub fn new() -> Self {
            Self {
                windows: HashMap::new(),
            }
        }

        pub fn sync(&mut self, targets: &[DisplayInfo], config: ControlGlowConfig) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };

            let active_ids: Vec<u32> = targets.iter().map(|d| d.id).collect();
            for (&disp_id, entry) in self.windows.iter_mut() {
                if !active_ids.contains(&disp_id) && entry.visible {
                    entry.window.orderOut(None);
                    entry.visible = false;
                    entry.unregister_capture_exclusion();
                }
            }

            let primary_h = primary_screen_height(mtm);

            autoreleasepool(|_| {
                for display in targets {
                    let target_rect = resolve_screen_frame(mtm, display, primary_h);
                    let entry = self
                        .windows
                        .entry(display.id)
                        .or_insert_with(|| create_glow_window(mtm, target_rect));

                    let frame_changed = !rects_close(entry.frame, target_rect);
                    if frame_changed {
                        entry.window.setFrame_display(target_rect, false);
                        entry.frame = target_rect;
                    }

                    if frame_changed || entry.applied_config != Some(config) || !entry.visible {
                        configure_glow_layers(&entry.window, target_rect.size, config);
                        entry.applied_config = Some(config);
                    }

                    if !entry.visible {
                        entry.register_capture_exclusion(false);
                        entry.window.orderFrontRegardless();
                        entry.visible = true;
                        entry.register_capture_exclusion(true);
                    }
                }
            });
        }

        pub fn clear_all(&mut self) {
            for (_, mut entry) in self.windows.drain() {
                entry.unregister_capture_exclusion();
                if let Some(view) = entry.window.contentView() {
                    unsafe {
                        let layer: *mut AnyObject = msg_send![&*view, layer];
                        if !layer.is_null() {
                            let _: () = msg_send![layer, removeAllAnimations];
                            let _: () = msg_send![layer, setSublayers: ptr::null::<AnyObject>()];
                            let _: () = msg_send![layer, setMask: ptr::null::<AnyObject>()];
                        }
                    }
                }
                entry.window.orderOut(None);
                entry.window.close();
            }
        }
    }

    fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
        NSScreen::screens(mtm)
            .firstObject()
            .map(|s| s.frame().size.height)
            .unwrap_or(1080.0)
    }

    fn resolve_screen_frame(mtm: MainThreadMarker, display: &DisplayInfo, primary_h: f64) -> NSRect {
        let screens = NSScreen::screens(mtm);
        let key = cf_string(c"NSScreenNumber");
        for screen in screens {
            unsafe {
                let desc: *mut AnyObject = msg_send![&*screen, deviceDescription];
                if !desc.is_null() {
                    let num: *mut AnyObject = msg_send![desc, objectForKey: key.as_ptr()];
                    if !num.is_null() {
                        let screen_id: u32 = msg_send![num, unsignedIntValue];
                        if screen_id == display.id {
                            return screen.frame();
                        }
                    }
                }
            }
        }

        let scale = if display.scale_factor > 0.1 {
            f64::from(display.scale_factor)
        } else {
            1.0
        };
        let logical_w = (f64::from(display.width) / scale).round().max(1.0);
        let logical_h = (f64::from(display.height) / scale).round().max(1.0);
        let appkit_x = f64::from(display.origin_x);
        let appkit_y = primary_h - f64::from(display.origin_y) - logical_h;
        NSRect::new(
            NSPoint::new(appkit_x, appkit_y),
            NSSize::new(logical_w, logical_h),
        )
    }

    fn rects_close(a: NSRect, b: NSRect) -> bool {
        (a.origin.x - b.origin.x).abs() < 1.0
            && (a.origin.y - b.origin.y).abs() < 1.0
            && (a.size.width - b.size.width).abs() < 1.0
            && (a.size.height - b.size.height).abs() < 1.0
    }

    fn create_glow_window(mtm: MainThreadMarker, rect: NSRect) -> DisplayGlowWindow {
        let window = unsafe {
            let win = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            win.setReleasedWhenClosed(false);
            win
        };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        window.setLevel(GLOW_WINDOW_LEVEL);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setSharingType(NSWindowSharingType::None);
        if let Some(view) = window.contentView() {
            view.setWantsLayer(true);
        }

        let mut entry = DisplayGlowWindow {
            window,
            excluded_window_id: None,
            frame: rect,
            applied_config: None,
            visible: false,
        };
        entry.register_capture_exclusion(false);
        entry
    }

    fn configure_glow_layers(window: &NSWindow, size: NSSize, config: ControlGlowConfig) {
        let Some(view) = window.contentView() else {
            return;
        };
        let Some(cls_layer) = AnyClass::get(c"CALayer") else {
            return;
        };
        let Some(cls_grad) = AnyClass::get(c"CAGradientLayer") else {
            return;
        };
        let Some(cls_anim) = AnyClass::get(c"CABasicAnimation") else {
            return;
        };
        let cls_tf = AnyClass::get(c"CAMediaTimingFunction");
        let cls_tx = AnyClass::get(c"CATransaction");

        let w = size.width.max(1.0);
        let h = size.height.max(1.0);
        let backing_scale = window.backingScaleFactor().max(1.0);
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h));
        let params = visual_params(config.intensity);
        let thickness = f64::from(params.logical_thickness).min(w * 0.25).min(h * 0.25);

        let space = unsafe { CGColorSpaceCreateDeviceRGB() };
        if space.is_null() {
            return;
        }

        unsafe {
            let root: *mut AnyObject = msg_send![&*view, layer];
            if root.is_null() {
                CGColorSpaceRelease(space);
                return;
            }

            if let Some(tx) = cls_tx {
                let _: () = msg_send![tx, begin];
                let _: () = msg_send![tx, setDisableActions: true];
            }

            let _: () = msg_send![root, removeAllAnimations];
            let _: () = msg_send![root, setSublayers: ptr::null::<AnyObject>()];
            let _: () = msg_send![root, setMasksToBounds: true];

            // Dedicated child container avoids touching AppKit's view-managed root layer mask.
            let container: *mut AnyObject = msg_send![cls_layer, layer];
            let _: () = msg_send![container, setFrame: bounds];
            let _: () = msg_send![container, setMasksToBounds: true];
            let _: () = msg_send![container, setGeometryFlipped: false];
            let _: () = msg_send![container, setContentsScale: backing_scale];

            // 1. Build reusable 4-edge alpha mask (Porter-Duff SourceOver == corner screen blend!)
            let mask_layer: *mut AnyObject = msg_send![cls_layer, layer];
            let _: () = msg_send![mask_layer, setFrame: bounds];
            let _: () = msg_send![mask_layer, setGeometryFlipped: false];
            let _: () = msg_send![mask_layer, setContentsScale: backing_scale];

            let stop_ts: [f32; 7] = [0.0, 0.06, 0.14, 0.28, 0.48, 0.72, 1.0];
            let mask_colors: Vec<OwnedCgColor> = stop_ts
                .iter()
                .map(|&t| make_cg_color(space, 1.0, 1.0, 1.0, glow_edge_alpha(t, params)))
                .collect();
            let mask_color_ptrs: Vec<*const c_void> =
                mask_colors.iter().map(|c| c.as_ptr().cast_const()).collect();
            let mask_colors_arr = cf_array(&mask_color_ptrs);

            let mask_locs: Vec<OwnedCf> = stop_ts.iter().map(|&t| cf_f64(f64::from(t))).collect();
            let mask_loc_ptrs: Vec<*const c_void> = mask_locs.iter().map(|n| n.as_ptr()).collect();
            let mask_locs_arr = cf_array(&mask_loc_ptrs);

            let edges: [(NSRect, NSPoint, NSPoint); 4] = [
                // Bottom edge (y = 0 -> inward +y)
                (
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, thickness)),
                    NSPoint::new(0.5, 0.0),
                    NSPoint::new(0.5, 1.0),
                ),
                // Top edge (y = h -> inward -y)
                (
                    NSRect::new(NSPoint::new(0.0, h - thickness), NSSize::new(w, thickness)),
                    NSPoint::new(0.5, 1.0),
                    NSPoint::new(0.5, 0.0),
                ),
                // Left edge (x = 0 -> inward +x)
                (
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(thickness, h)),
                    NSPoint::new(0.0, 0.5),
                    NSPoint::new(1.0, 0.5),
                ),
                // Right edge (x = w -> inward -x)
                (
                    NSRect::new(NSPoint::new(w - thickness, 0.0), NSSize::new(thickness, h)),
                    NSPoint::new(1.0, 0.5),
                    NSPoint::new(0.0, 0.5),
                ),
            ];

            for (edge_rect, start_pt, end_pt) in edges {
                let edge: *mut AnyObject = msg_send![cls_grad, layer];
                let _: () = msg_send![edge, setGeometryFlipped: false];
                let _: () = msg_send![edge, setContentsScale: backing_scale];
                let _: () = msg_send![edge, setFrame: edge_rect];
                let _: () = msg_send![edge, setColors: mask_colors_arr.as_ptr()];
                let _: () = msg_send![edge, setLocations: mask_locs_arr.as_ptr()];
                let _: () = msg_send![edge, setStartPoint: start_pt];
                let _: () = msg_send![edge, setEndPoint: end_pt];
                let _: () = msg_send![mask_layer, addSublayer: edge];
            }

            // 2. Build color/animation content layer clipped by the 4-edge alpha mask
            let (c1, c2, hi) = glow_palette_f32(config.color);
            let content_layer: *mut AnyObject = match config.style {
                ControlGlowStyle::Static | ControlGlowStyle::Breathing => {
                    let grad: *mut AnyObject = msg_send![cls_grad, layer];
                    let _: () = msg_send![grad, setFrame: bounds];
                    let _: () = msg_send![grad, setGeometryFlipped: false];
                    let col_a = make_cg_color(space, c1[0], c1[1], c1[2], 1.0);
                    let col_b = make_cg_color(space, c2[0], c2[1], c2[2], 1.0);
                    let arr = cf_array(&[col_a.as_ptr().cast_const(), col_b.as_ptr().cast_const()]);
                    let _: () = msg_send![grad, setColors: arr.as_ptr()];
                    let _: () = msg_send![grad, setStartPoint: NSPoint::new(0.0, 1.0)];
                    let _: () = msg_send![grad, setEndPoint: NSPoint::new(1.0, 0.0)];

                    if config.style == ControlGlowStyle::Static {
                        let _: () = msg_send![grad, setOpacity: STATIC_OPACITY];
                    } else {
                        let _: () = msg_send![grad, setOpacity: BREATHING_MAX_OPACITY];
                        let kp = cf_string(c"opacity");
                        let anim: *mut AnyObject =
                            msg_send![cls_anim, animationWithKeyPath: kp.as_ptr()];
                        let from_v = cf_f64(f64::from(BREATHING_MIN_OPACITY));
                        let to_v = cf_f64(f64::from(BREATHING_MAX_OPACITY));
                        let _: () = msg_send![anim, setFromValue: from_v.as_ptr()];
                        let _: () = msg_send![anim, setToValue: to_v.as_ptr()];
                        let _: () = msg_send![anim, setDuration: BREATHING_CYCLE_SECS * 0.5];
                        let _: () = msg_send![anim, setAutoreverses: true];
                        let _: () = msg_send![anim, setRepeatCount: f32::INFINITY];
                        let _: () = msg_send![anim, setRemovedOnCompletion: false];
                        if let Some(tf_cls) = cls_tf {
                            let tf_name = cf_string(c"easeInEaseOut");
                            let tf: *mut AnyObject =
                                msg_send![tf_cls, functionWithName: tf_name.as_ptr()];
                            if !tf.is_null() {
                                let _: () = msg_send![anim, setTimingFunction: tf];
                            }
                        }
                        let anim_key = cf_string(c"entangleGlowBreath");
                        let _: () = msg_send![grad, addAnimation: anim, forKey: anim_key.as_ptr()];
                    }
                    grad
                }
                ControlGlowStyle::Flowing => {
                    let conic: *mut AnyObject = msg_send![cls_grad, layer];
                    let diag = (w * w + h * h).sqrt().ceil() + 4.0;
                    let conic_bounds =
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(diag, diag));
                    let _: () = msg_send![conic, setBounds: conic_bounds];
                    let _: () = msg_send![conic, setPosition: NSPoint::new(w * 0.5, h * 0.5)];
                    let _: () = msg_send![conic, setGeometryFlipped: false];

                    let conic_type = cf_string(c"conic");
                    let _: () = msg_send![conic, setType: conic_type.as_ptr()];
                    let _: () = msg_send![conic, setStartPoint: NSPoint::new(0.5, 0.5)];
                    let _: () = msg_send![conic, setEndPoint: NSPoint::new(0.5, 1.0)];

                    let cols = [
                        make_cg_color(space, c1[0], c1[1], c1[2], 0.46),
                        make_cg_color(space, c1[0], c1[1], c1[2], 0.52),
                        make_cg_color(space, c2[0], c2[1], c2[2], 0.84),
                        make_cg_color(space, hi[0], hi[1], hi[2], 1.00),
                        make_cg_color(space, c2[0], c2[1], c2[2], 0.84),
                        make_cg_color(space, c1[0], c1[1], c1[2], 0.52),
                        make_cg_color(space, c1[0], c1[1], c1[2], 0.46),
                    ];
                    let col_ptrs: Vec<*const c_void> =
                        cols.iter().map(|c| c.as_ptr().cast_const()).collect();
                    let col_arr = cf_array(&col_ptrs);

                    let locs = [0.0, 0.22, 0.38, 0.50, 0.62, 0.78, 1.0];
                    let loc_objs: Vec<OwnedCf> = locs.iter().map(|&v| cf_f64(v)).collect();
                    let loc_ptrs: Vec<*const c_void> =
                        loc_objs.iter().map(|n| n.as_ptr()).collect();
                    let loc_arr = cf_array(&loc_ptrs);

                    let _: () = msg_send![conic, setColors: col_arr.as_ptr()];
                    let _: () = msg_send![conic, setLocations: loc_arr.as_ptr()];

                    let kp = cf_string(c"transform.rotation.z");
                    let anim: *mut AnyObject =
                        msg_send![cls_anim, animationWithKeyPath: kp.as_ptr()];
                    let from_v = cf_f64(0.0);
                    let to_v = cf_f64(-std::f64::consts::TAU);
                    let _: () = msg_send![anim, setFromValue: from_v.as_ptr()];
                    let _: () = msg_send![anim, setToValue: to_v.as_ptr()];
                    let _: () = msg_send![anim, setDuration: FLOWING_CYCLE_SECS];
                    let _: () = msg_send![anim, setRepeatCount: f32::INFINITY];
                    let _: () = msg_send![anim, setRemovedOnCompletion: false];
                    if let Some(tf_cls) = cls_tf {
                        let tf_name = cf_string(c"linear");
                        let tf: *mut AnyObject =
                            msg_send![tf_cls, functionWithName: tf_name.as_ptr()];
                        if !tf.is_null() {
                            let _: () = msg_send![anim, setTimingFunction: tf];
                        }
                    }
                    let anim_key = cf_string(c"entangleGlowFlow");
                    let _: () = msg_send![conic, addAnimation: anim, forKey: anim_key.as_ptr()];
                    conic
                }
            };

            let _: () = msg_send![content_layer, setContentsScale: backing_scale];
            let _: () = msg_send![container, addSublayer: content_layer];
            let _: () = msg_send![container, setMask: mask_layer];
            let _: () = msg_send![root, addSublayer: container];

            if let Some(tx) = cls_tx {
                let _: () = msg_send![tx, commit];
            }
            CGColorSpaceRelease(space);
        }
    }
}

// ============================================================================
// Windows Implementation: Dedicated Win32 thread with 4 disjoint edge windows
// ============================================================================

#[cfg(target_os = "windows")]
mod platform {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Instant;

    use entangle_identity::{ControlGlowConfig, ControlGlowStyle};
    use entangle_media::{
        notify_excluded_capture_windows_changed, register_excluded_capture_window,
        unregister_excluded_capture_window,
    };
    use entangle_proto::DisplayInfo;

    use super::{
        FLOWING_CYCLE_SECS, STATIC_OPACITY, breathing_opacity, corner_screen_blend,
        glow_edge_alpha, glow_palette_f32, sample_flowing_stop, visual_params,
    };

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const WM_QUIT: u32 = 0x0012;
    const WM_TIMER: u32 = 0x0113;
    const WM_APP_UPDATE: u32 = 0x8000 + 2;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const AC_SRC_OVER: u8 = 0x00;
    const AC_SRC_ALPHA: u8 = 0x01;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const ANIM_TIMER_MS: u32 = 33;

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    struct PointI {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct SizeI {
        cx: i32,
        cy: i32,
    }

    #[repr(C)]
    struct BlendFunction {
        blend_op: u8,
        blend_flags: u8,
        source_constant_alpha: u8,
        alpha_format: u8,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn ShowWindow(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn SetWindowDisplayAffinity(hwnd: *mut c_void, dw_affinity: u32) -> i32;
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
        fn UpdateLayeredWindow(
            hwnd: *mut c_void,
            hdc_dst: *mut c_void,
            ppt_dst: *const PointI,
            psize: *const SizeI,
            hdc_src: *mut c_void,
            ppt_src: *const PointI,
            cr_key: u32,
            pblend: *const BlendFunction,
            dw_flags: u32,
        ) -> i32;
        fn GetMessageW(lp_msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
        fn PostThreadMessageW(id_thread: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn SetTimer(
            hwnd: *mut c_void,
            id_event: usize,
            u_elapse: u32,
            lp_timer_func: *const c_void,
        ) -> usize;
        fn KillTimer(hwnd: *mut c_void, u_id_event: usize) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn CreateDIBSection(
            hdc: *mut c_void,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    unsafe extern "system" fn glow_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
    }

    #[derive(Clone)]
    struct DesiredGlowState {
        targets: Vec<DisplayInfo>,
        config: ControlGlowConfig,
    }

    struct WinStripSurface {
        hwnd: *mut c_void,
        mem_dc: *mut c_void,
        dib: *mut c_void,
        old_obj: *mut c_void,
        dib_bits: *mut u8,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        visible: bool,
    }

    impl WinStripSurface {
        unsafe fn destroy(self) {
            unsafe {
                if !self.mem_dc.is_null() {
                    if !self.old_obj.is_null() {
                        let _ = SelectObject(self.mem_dc, self.old_obj);
                    }
                    let _ = DeleteDC(self.mem_dc);
                }
                if !self.dib.is_null() {
                    let _ = DeleteObject(self.dib);
                }
                if !self.hwnd.is_null() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }

        unsafe fn present_full(&mut self, const_alpha: u8) {
            let pt_dst = PointI {
                x: self.x,
                y: self.y,
            };
            let size = SizeI {
                cx: self.w,
                cy: self.h,
            };
            let pt_src = PointI { x: 0, y: 0 };
            let blend = BlendFunction {
                blend_op: AC_SRC_OVER,
                blend_flags: 0,
                source_constant_alpha: const_alpha,
                alpha_format: AC_SRC_ALPHA,
            };
            unsafe {
                let _ = UpdateLayeredWindow(
                    self.hwnd,
                    ptr::null_mut(),
                    &pt_dst,
                    &size,
                    self.mem_dc,
                    &pt_src,
                    0,
                    &blend,
                    ULW_ALPHA,
                );
                if !self.visible {
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        self.x,
                        self.y,
                        self.w,
                        self.h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    self.visible = true;
                }
            }
        }

        /// Zero-copy GPU alpha update for Breathing mode (no DIB upload).
        unsafe fn update_alpha_only(&self, const_alpha: u8) {
            if !self.visible {
                return;
            }
            let blend = BlendFunction {
                blend_op: AC_SRC_OVER,
                blend_flags: 0,
                source_constant_alpha: const_alpha,
                alpha_format: AC_SRC_ALPHA,
            };
            unsafe {
                let _ = UpdateLayeredWindow(
                    self.hwnd,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null(),
                    0,
                    &blend,
                    ULW_ALPHA,
                );
            }
        }

        unsafe fn hide(&mut self) {
            if self.visible {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                self.visible = false;
            }
        }
    }

    struct WinDisplayGlow {
        display: DisplayInfo,
        thickness: i32,
        config: ControlGlowConfig,
        falloff_lut: Vec<f32>,
        // Order: Top, Bottom, Left, Right
        strips: [WinStripSurface; 4],
    }

    impl WinDisplayGlow {
        unsafe fn destroy(self) {
            for s in self.strips {
                unsafe { s.destroy() };
            }
        }

        unsafe fn hide(&mut self) {
            for s in &mut self.strips {
                unsafe { s.hide() };
            }
        }
    }

    pub struct PlatformGlowOverlay {
        shared: Arc<Mutex<DesiredGlowState>>,
        thread_id: Arc<AtomicU32>,
        worker: Option<JoinHandle<()>>,
    }

    impl PlatformGlowOverlay {
        pub fn new() -> Self {
            Self {
                shared: Arc::new(Mutex::new(DesiredGlowState {
                    targets: Vec::new(),
                    config: ControlGlowConfig::default(),
                })),
                thread_id: Arc::new(AtomicU32::new(0)),
                worker: None,
            }
        }

        fn ensure_worker(&mut self) {
            if self.worker.is_some() {
                return;
            }
            let shared = self.shared.clone();
            let tid_slot = self.thread_id.clone();
            let handle = std::thread::Builder::new()
                .name("entangle-win-glow".into())
                .spawn(move || run_win_glow_loop(shared, tid_slot));
            match handle {
                Ok(h) => {
                    self.worker = Some(h);
                    for _ in 0..40 {
                        if self.thread_id.load(Ordering::Acquire) != 0 {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
                Err(e) => {
                    tracing::warn!("failed to start Windows glow overlay thread: {e}");
                }
            }
        }

        pub fn sync(&mut self, targets: &[DisplayInfo], config: ControlGlowConfig) {
            self.ensure_worker();
            if let Ok(mut guard) = self.shared.lock() {
                guard.targets = targets.to_vec();
                guard.config = config;
            }
            let tid = self.thread_id.load(Ordering::Acquire);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_APP_UPDATE, 0, 0);
                }
            }
        }

        pub fn clear_all(&mut self) {
            if let Ok(mut guard) = self.shared.lock() {
                guard.targets.clear();
            }
            let tid = self.thread_id.swap(0, Ordering::AcqRel);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, 0, 0);
                }
            }
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
        }
    }

    fn run_win_glow_loop(shared: Arc<Mutex<DesiredGlowState>>, tid_slot: Arc<AtomicU32>) {
        let tid = unsafe { GetCurrentThreadId() };
        let class_name: Vec<u16> = "EntangleControlGlowOverlay\0".encode_utf16().collect();
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: glow_wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: ptr::null_mut(),
            h_cursor: ptr::null_mut(),
            hbr_background: ptr::null_mut(),
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let mut overlays: HashMap<u32, WinDisplayGlow> = HashMap::new();
        let mut active_config = ControlGlowConfig::default();
        let mut anim_timer: usize = 0;
        let started_at = Instant::now();
        tid_slot.store(tid, Ordering::Release);

        let mut msg = Msg {
            hwnd: ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt_x: 0,
            pt_y: 0,
        };

        loop {
            let rc = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
            if rc <= 0 {
                break;
            }
            if msg.message == WM_APP_UPDATE {
                let desired = shared.lock().map(|g| g.clone()).unwrap_or(DesiredGlowState {
                    targets: Vec::new(),
                    config: active_config,
                });
                active_config = desired.config;
                sync_win_overlays(
                    &mut overlays,
                    &desired.targets,
                    desired.config,
                    started_at.elapsed().as_secs_f64(),
                    hinst,
                    class_name.as_ptr(),
                );
                let need_timer = !desired.targets.is_empty()
                    && desired.config.enabled
                    && desired.config.style != ControlGlowStyle::Static;
                if need_timer && anim_timer == 0 {
                    anim_timer = unsafe { SetTimer(ptr::null_mut(), 0, ANIM_TIMER_MS, ptr::null()) };
                } else if !need_timer && anim_timer != 0 {
                    unsafe {
                        let _ = KillTimer(ptr::null_mut(), anim_timer);
                    }
                    anim_timer = 0;
                }
                continue;
            }
            if msg.message == WM_TIMER {
                let elapsed = started_at.elapsed().as_secs_f64();
                tick_win_animation(&mut overlays, active_config, elapsed);
                continue;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if anim_timer != 0 {
            unsafe {
                let _ = KillTimer(ptr::null_mut(), anim_timer);
            }
        }
        for (_, ov) in overlays.drain() {
            unsafe { ov.destroy() };
        }
        tid_slot.store(0, Ordering::Release);
    }

    fn sync_win_overlays(
        overlays: &mut HashMap<u32, WinDisplayGlow>,
        targets: &[DisplayInfo],
        config: ControlGlowConfig,
        elapsed_secs: f64,
        hinst: *mut c_void,
        class_name: *const u16,
    ) {
        let active_ids: Vec<u32> = targets.iter().map(|d| d.id).collect();
        for (&disp_id, ov) in overlays.iter_mut() {
            if !active_ids.contains(&disp_id) {
                unsafe { ov.hide() };
            }
        }

        let params = visual_params(config.intensity);
        for d in targets {
            let w = (d.width as i32).max(16);
            let h = (d.height as i32).max(16);
            let scale = if d.scale_factor > 0.1 {
                d.scale_factor
            } else {
                1.0
            };
            let thickness = ((params.logical_thickness * scale).round() as i32)
                .clamp(4, (w / 4).min(h / 4).max(4));

            let need_recreate = overlays.get(&d.id).is_none_or(|ov| {
                ov.display.origin_x != d.origin_x
                    || ov.display.origin_y != d.origin_y
                    || ov.display.width != d.width
                    || ov.display.height != d.height
                    || ov.thickness != thickness
                    || ov.config.intensity != config.intensity
            });

            if need_recreate {
                if let Some(old) = overlays.remove(&d.id) {
                    unsafe { old.destroy() };
                }
                if let Some(created) =
                    unsafe { create_win_display_glow(hinst, class_name, d, thickness, config) }
                {
                    overlays.insert(d.id, created);
                }
            }

            let Some(ov) = overlays.get_mut(&d.id) else {
                continue;
            };
            ov.config = config;
            render_and_present_display(ov, config, elapsed_secs);
        }
    }

    fn tick_win_animation(
        overlays: &mut HashMap<u32, WinDisplayGlow>,
        config: ControlGlowConfig,
        elapsed_secs: f64,
    ) {
        match config.style {
            ControlGlowStyle::Static => {}
            ControlGlowStyle::Breathing => {
                let alpha = (breathing_opacity(elapsed_secs) * 255.0).round().clamp(0.0, 255.0) as u8;
                for ov in overlays.values() {
                    for s in &ov.strips {
                        unsafe { s.update_alpha_only(alpha) };
                    }
                }
            }
            ControlGlowStyle::Flowing => {
                for ov in overlays.values_mut() {
                    if ov.strips[0].visible {
                        render_and_present_display(ov, config, elapsed_secs);
                    }
                }
            }
        }
    }

    fn render_and_present_display(
        ov: &mut WinDisplayGlow,
        config: ControlGlowConfig,
        elapsed_secs: f64,
    ) {
        let w = ov.display.width as i32;
        let h = ov.display.height as i32;
        let t = ov.thickness;
        let (c1, c2, _) = glow_palette_f32(config.color);
        let phase_offset = ((elapsed_secs / FLOWING_CYCLE_SECS).rem_euclid(1.0)) as f32;
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;

        let const_alpha: u8 = match config.style {
            ControlGlowStyle::Static => (STATIC_OPACITY * 255.0).round() as u8,
            ControlGlowStyle::Breathing => {
                (breathing_opacity(elapsed_secs) * 255.0).round().clamp(0.0, 255.0) as u8
            }
            ControlGlowStyle::Flowing => 255,
        };

        let is_flowing = config.style == ControlGlowStyle::Flowing;

        for (strip_idx, strip) in ov.strips.iter_mut().enumerate() {
            if strip.dib_bits.is_null() || strip.w <= 0 || strip.h <= 0 {
                continue;
            }
            let sw = strip.w as usize;
            let sh = strip.h as usize;
            let buf = unsafe { std::slice::from_raw_parts_mut(strip.dib_bits, sw * sh * 4) };
            let gx_off = strip.x - ov.display.origin_x;
            let gy_off = strip.y - ov.display.origin_y;

            for py in 0..sh {
                let gy = gy_off + py as i32;
                let row_off = py * sw * 4;
                for px in 0..sw {
                    let gx = gx_off + px as i32;
                    let alpha = match strip_idx {
                        // Top strip: blends left/right corners seamlessly
                        0 => {
                            let ay = ov.falloff_lut[(py).min(t as usize - 1)];
                            let dx = gx.min(w - 1 - gx);
                            if dx < t {
                                corner_screen_blend(ov.falloff_lut[dx as usize], ay)
                            } else {
                                ay
                            }
                        }
                        // Bottom strip: blends left/right corners seamlessly
                        1 => {
                            let dy = (sh - 1 - py).min(t as usize - 1);
                            let ay = ov.falloff_lut[dy];
                            let dx = gx.min(w - 1 - gx);
                            if dx < t {
                                corner_screen_blend(ov.falloff_lut[dx as usize], ay)
                            } else {
                                ay
                            }
                        }
                        // Left middle strip (disjoint from top/bottom corners)
                        2 => ov.falloff_lut[px.min(t as usize - 1)],
                        // Right middle strip
                        _ => ov.falloff_lut[(sw - 1 - px).min(t as usize - 1)],
                    };

                    let (rgb, eff_alpha) = if is_flowing {
                        let angle = (gy as f32 - cy).atan2(gx as f32 - cx);
                        let u = (angle / std::f32::consts::TAU) - phase_offset;
                        let (c, am) = sample_flowing_stop(u, config.color);
                        (c, alpha * am)
                    } else {
                        let diag = ((gx as f32 / w.max(1) as f32) + (gy as f32 / h.max(1) as f32))
                            * 0.5;
                        let rgb = [
                            c1[0] + (c2[0] - c1[0]) * diag,
                            c1[1] + (c2[1] - c1[1]) * diag,
                            c1[2] + (c2[2] - c1[2]) * diag,
                        ];
                        (rgb, alpha)
                    };

                    let a = eff_alpha.clamp(0.0, 1.0);
                    let idx = row_off + px * 4;
                    // Premultiplied BGRA for Win32 UpdateLayeredWindow
                    buf[idx] = (rgb[2] * a * 255.0).round().clamp(0.0, 255.0) as u8;
                    buf[idx + 1] = (rgb[1] * a * 255.0).round().clamp(0.0, 255.0) as u8;
                    buf[idx + 2] = (rgb[0] * a * 255.0).round().clamp(0.0, 255.0) as u8;
                    buf[idx + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }

            unsafe { strip.present_full(const_alpha) };
        }
    }

    unsafe fn create_win_display_glow(
        hinst: *mut c_void,
        class_name: *const u16,
        d: &DisplayInfo,
        thickness: i32,
        config: ControlGlowConfig,
    ) -> Option<WinDisplayGlow> {
        let w = (d.width as i32).max(16);
        let h = (d.height as i32).max(16);
        let t = thickness.clamp(4, (w / 4).min(h / 4).max(4));
        let side_h = (h - 2 * t).max(1);

        let rects = [
            (d.origin_x, d.origin_y, w, t),                         // Top
            (d.origin_x, d.origin_y + h - t, w, t),                 // Bottom
            (d.origin_x, d.origin_y + t, t, side_h),                // Left
            (d.origin_x + w - t, d.origin_y + t, t, side_h),        // Right
        ];

        let mut created = Vec::with_capacity(4);
        for (x, y, rw, rh) in rects {
            match unsafe { create_win_strip(hinst, class_name, x, y, rw, rh) } {
                Some(s) => created.push(s),
                None => {
                    for s in created {
                        unsafe { s.destroy() };
                    }
                    return None;
                }
            }
        }
        let strips: [WinStripSurface; 4] = created.try_into().ok()?;

        let params = visual_params(config.intensity);
        let denom = (t as f32).max(1.0);
        let falloff_lut: Vec<f32> = (0..t as usize)
            .map(|i| glow_edge_alpha((i as f32 + 0.5) / denom, params))
            .collect();

        Some(WinDisplayGlow {
            display: d.clone(),
            thickness: t,
            config,
            falloff_lut,
            strips,
        })
    }

    unsafe fn create_win_strip(
        hinst: *mut c_void,
        class_name: *const u16,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> Option<WinStripSurface> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                class_name,
                class_name,
                WS_POPUP,
                x,
                y,
                w,
                h,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        let screen_dc = unsafe { GetDC(ptr::null_mut()) };
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        unsafe {
            let _ = ReleaseDC(ptr::null_mut(), screen_dc);
        }
        if mem_dc.is_null() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return None;
        }

        let bmi = BitmapInfo {
            bmi_header: BitmapInfoHeader {
                bi_size: size_of::<BitmapInfoHeader>() as u32,
                bi_width: w,
                bi_height: -h,
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: 0,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            bmi_colors: [0],
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let dib = unsafe {
            CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                ptr::null_mut(),
                0,
            )
        };
        if dib.is_null() || bits.is_null() {
            unsafe {
                let _ = DeleteDC(mem_dc);
                let _ = DestroyWindow(hwnd);
            }
            return None;
        }
        let old_obj = unsafe { SelectObject(mem_dc, dib) };

        Some(WinStripSurface {
            hwnd,
            mem_dc,
            dib,
            old_obj,
            dib_bits: bits.cast::<u8>(),
            x,
            y,
            w,
            h,
            visible: false,
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use entangle_identity::ControlGlowConfig;
    use entangle_proto::DisplayInfo;

    pub struct PlatformGlowOverlay;

    impl PlatformGlowOverlay {
        pub fn new() -> Self {
            Self
        }

        pub fn sync(&mut self, _targets: &[DisplayInfo], _config: ControlGlowConfig) {}

        pub fn clear_all(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_falloff_is_monotonic_and_zero_at_inner_boundary() {
        for intensity in ControlGlowIntensity::ALL {
            let params = visual_params(intensity);
            let a0 = glow_edge_alpha(0.0, params);
            let a_mid = glow_edge_alpha(0.5, params);
            let a_end = glow_edge_alpha(1.0, params);

            assert!(a0 > a_mid, "bezel edge must be brighter than mid halo");
            assert!(a_mid > 0.0, "mid halo must remain smoothly visible");
            assert_eq!(a_end, 0.0, "inner boundary must fade to exact zero");
            assert!(a0 <= 0.92, "outer glow must remain translucent");
        }
    }

    #[test]
    fn corner_screen_blend_is_bounded_and_symmetric() {
        assert!((corner_screen_blend(0.0, 0.4) - 0.4).abs() < 1e-6);
        assert!((corner_screen_blend(0.4, 0.0) - 0.4).abs() < 1e-6);
        assert!((corner_screen_blend(0.3, 0.5) - corner_screen_blend(0.5, 0.3)).abs() < 1e-6);
        let c = corner_screen_blend(0.5, 0.5);
        assert!(c > 0.5 && c < 1.0);
    }

    #[test]
    fn breathing_and_flowing_curves_stay_within_valid_ranges() {
        for step in 0..32 {
            let t = f64::from(step) * 0.2;
            let op = breathing_opacity(t);
            assert!(op >= BREATHING_MIN_OPACITY - 1e-5 && op <= BREATHING_MAX_OPACITY + 1e-5);
        }
        for color in ControlGlowColor::ALL {
            for step in 0..16 {
                let u = step as f32 / 16.0;
                let (rgb, am) = sample_flowing_stop(u, color);
                for ch in rgb {
                    assert!((0.0..=1.0).contains(&ch));
                }
                assert!((0.40..=1.0).contains(&am));
            }
        }
    }
}
