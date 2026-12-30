//! Dynamic macOS virtual display creation & live reconfiguration via `CGVirtualDisplay`.
//!
//! Supports two modes on macOS 11+:
//! 1. **Headless auto-creation**: when a macOS host has zero physical monitors connected, spins up
//!    a default GPU-backed virtual display so screen capture can start immediately.
//! 2. **Active exclusive virtual display**: even when physical monitors are connected, creates an
//!    independent extended virtual display sized to the controller's exact viewport resolution and
//!    HiDPI scale factor (`2x` Retina or `1x`), and reconfigures it in-place via `applySettings:`
//!    on viewport resize without disturbing physical monitor window layouts.

use crate::MediaError;

/// Standard 60 Hz display modes registered on the headless fallback virtual display.
/// The first entry (`1920x1080`) serves as the default initial resolution; the remaining entries
/// allow `ResolutionAdaptMode::MatchDisplay` to switch cleanly across 16:9, 16:10, and 4K viewports.
pub const DEFAULT_VIRTUAL_DISPLAY_MODES: &[(u32, u32, f64)] = &[
    (1920, 1080, 60.0),
    (2560, 1440, 60.0),
    (2560, 1600, 60.0),
    (1920, 1200, 60.0),
    (1680, 1050, 60.0),
    (1440, 900, 60.0),
    (1280, 800, 60.0),
    (1280, 720, 60.0),
    (3840, 2160, 60.0),
];

/// Desired viewport resolution & scaling specification for a dynamic virtual display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VirtualDisplaySpec {
    /// Controller canvas width in physical pixels.
    pub physical_width: u32,
    /// Controller canvas height in physical pixels.
    pub physical_height: u32,
    /// Controller backing scale factor (e.g. `2.0` on Retina macOS, `1.5` on 150% Windows, `1.0` standard).
    pub scale_factor: f32,
    /// Target refresh rate in Hz (defaults to `60.0`).
    pub refresh_hz: f64,
}

impl VirtualDisplaySpec {
    pub fn new(physical_width: u32, physical_height: u32, scale_factor: f32) -> Self {
        Self {
            physical_width,
            physical_height,
            scale_factor,
            refresh_hz: 60.0,
        }
    }
}

impl Default for VirtualDisplaySpec {
    fn default() -> Self {
        Self::new(1920, 1080, 1.0)
    }
}

/// Normalized CoreGraphics virtual display mode parameters derived from a [`VirtualDisplaySpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VirtualDisplayParams {
    /// Logical mode width passed to `CGVirtualDisplayMode initWithWidth:height:refreshRate:`.
    pub mode_width: u32,
    /// Logical mode height passed to `CGVirtualDisplayMode initWithWidth:height:refreshRate:`.
    pub mode_height: u32,
    /// Whether `CGVirtualDisplaySettings.hiDPI` is enabled (`true` => 2x Retina backing store).
    pub hidpi: bool,
    /// Backing framebuffer pixel width (`mode_width * 2` when `hidpi`, else `mode_width`).
    pub pixel_width: u32,
    /// Backing framebuffer pixel height (`mode_height * 2` when `hidpi`, else `mode_height`).
    pub pixel_height: u32,
    /// Generous descriptor maximum pixel bounds so live `reconfigure()` never needs teardown.
    pub max_pixels_wide: u32,
    pub max_pixels_high: u32,
    /// Proportional physical panel geometry in millimeters (~110 logical PPI).
    pub size_mm_width: f64,
    pub size_mm_height: f64,
    pub refresh_hz: f64,
}

/// Compute normalized `CGVirtualDisplay` creation/reconfiguration parameters for a controller viewport.
pub fn compute_virtual_display_params(spec: VirtualDisplaySpec) -> VirtualDisplayParams {
    let phys_w = spec.physical_width.clamp(640, 5120);
    let phys_h = spec.physical_height.clamp(400, 3200);
    let scale = if spec.scale_factor.is_finite() && spec.scale_factor >= 0.5 {
        spec.scale_factor.clamp(0.5, 4.0)
    } else {
        1.0
    };
    let refresh_hz = if spec.refresh_hz.is_finite() && (24.0..=120.0).contains(&spec.refresh_hz) {
        spec.refresh_hz
    } else {
        60.0
    };

    let hidpi = scale >= 1.5;
    let (mode_width, mode_height, pixel_width, pixel_height) = if hidpi {
        let raw_w = ((phys_w as f32) / scale).round().max(640.0) as u32;
        let raw_h = ((phys_h as f32) / scale).round().max(400.0) as u32;
        let lw = (raw_w & !1).clamp(640, 3072);
        let lh = (raw_h & !1).clamp(400, 1920);
        (lw, lh, lw * 2, lh * 2)
    } else {
        let pw = (phys_w & !1).clamp(640, 5120);
        let ph = (phys_h & !1).clamp(400, 3200);
        (pw, ph, pw, ph)
    };

    let max_pixels_wide = pixel_width.max(6144);
    let max_pixels_high = pixel_height.max(3840);
    let size_mm_width = ((mode_width as f64) / 110.0 * 25.4).clamp(200.0, 1200.0);
    let size_mm_height = ((mode_height as f64) / 110.0 * 25.4).clamp(120.0, 800.0);

    VirtualDisplayParams {
        mode_width,
        mode_height,
        hidpi,
        pixel_width,
        pixel_height,
        max_pixels_wide,
        max_pixels_high,
        size_mm_width,
        size_mm_height,
        refresh_hz,
    }
}

/// Internal backend abstraction allowing both real macOS `CGVirtualDisplay` and deterministic mocks.
pub trait VirtualDisplayBackend: Send {
    fn display_id(&self) -> u32;
    fn params(&self) -> VirtualDisplayParams;
    fn reconfigure(&mut self, spec: VirtualDisplaySpec) -> Result<bool, MediaError>;
}

/// RAII guard owning a temporary OS virtual display.
/// Dropping this guard immediately tears down the virtual display so no phantom screen remains
/// when nobody is connected or when the user disables exclusive virtual display mode.
pub struct VirtualDisplayGuard {
    inner: Box<dyn VirtualDisplayBackend>,
}

impl VirtualDisplayGuard {
    /// Returns `true` if this OS runtime supports built-in virtual displays.
    pub fn is_supported() -> bool {
        platform::is_supported()
    }

    /// Create a temporary GPU-backed virtual display using `DEFAULT_VIRTUAL_DISPLAY_MODES`
    /// (`1920x1080 @ 60Hz` default, up to `6144x3840` ceiling for future live reconfiguration).
    pub fn create_default() -> Result<Self, MediaError> {
        let inner = platform::PlatformVirtualDisplay::create_default()?;
        Ok(Self {
            inner: Box::new(inner),
        })
    }

    /// Create a temporary GPU-backed virtual display matching the controller's exact viewport
    /// resolution and HiDPI scale factor without affecting any connected physical monitors.
    pub fn create_with_spec(spec: VirtualDisplaySpec) -> Result<Self, MediaError> {
        let inner = platform::PlatformVirtualDisplay::create_with_spec(spec)?;
        Ok(Self {
            inner: Box::new(inner),
        })
    }

    /// Construct a guard backed by a custom backend (used by integration tests).
    pub fn from_backend(backend: Box<dyn VirtualDisplayBackend>) -> Self {
        Self { inner: backend }
    }

    /// OS display identifier (`CGDirectDisplayID` on macOS) assigned to this virtual display.
    pub fn display_id(&self) -> u32 {
        self.inner.display_id()
    }

    /// Active normalized mode parameters of this virtual display.
    pub fn params(&self) -> VirtualDisplayParams {
        self.inner.params()
    }

    /// Update this live virtual display's resolution and HiDPI mode in-place (preserving its
    /// `display_id` so windows placed on the virtual display stay intact).
    /// Returns `Ok(true)` if the OS display mode was actually updated.
    pub fn reconfigure(&mut self, spec: VirtualDisplaySpec) -> Result<bool, MediaError> {
        self.inner.reconfigure(spec)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_void};
    use std::ptr;
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, sel};
    use objc2_core_foundation::{CGPoint, CGSize};
    use objc2_foundation::{NSArray, NSString};

    use super::{
        DEFAULT_VIRTUAL_DISPLAY_MODES, VirtualDisplayBackend, VirtualDisplayParams,
        VirtualDisplaySpec, compute_virtual_display_params,
    };
    use crate::MediaError;

    const DISPLAY_WAIT_TIMEOUT: Duration = Duration::from_millis(1_500);
    const MODE_WAIT_TIMEOUT: Duration = Duration::from_millis(400);
    const DISPLAY_POLL_INTERVAL: Duration = Duration::from_millis(40);
    const K_CG_CONFIGURE_FOR_SESSION: u32 = 1;

    type CGDirectDisplayID = u32;
    type CGDisplayModeRef = *mut c_void;
    type CGDisplayConfigRef = *mut c_void;
    type CGError = i32;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFTypeRef = *const c_void;

    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
        fn dispatch_release(object: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayIsActive(display: CGDirectDisplayID) -> u32;
        fn CGDisplayIsOnline(display: CGDirectDisplayID) -> u32;
        fn CGDisplayCopyDisplayMode(display: CGDirectDisplayID) -> CGDisplayModeRef;
        fn CGDisplayCopyAllDisplayModes(
            display: CGDirectDisplayID,
            options: CFDictionaryRef,
        ) -> CFArrayRef;
        fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetHeight(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeRelease(mode: CGDisplayModeRef);
        fn CGBeginDisplayConfiguration(config: *mut CGDisplayConfigRef) -> CGError;
        fn CGConfigureDisplayWithDisplayMode(
            config: CGDisplayConfigRef,
            display: CGDirectDisplayID,
            mode: CGDisplayModeRef,
            options: CFDictionaryRef,
        ) -> CGError;
        fn CGCompleteDisplayConfiguration(
            config: CGDisplayConfigRef,
            option: u32,
        ) -> CGError;
        fn CGCancelDisplayConfiguration(config: CGDisplayConfigRef) -> CGError;
    }

    struct VirtualDisplayClasses {
        descriptor: &'static AnyClass,
        settings: &'static AnyClass,
        mode: &'static AnyClass,
        display: &'static AnyClass,
    }

    fn resolve_classes() -> Option<VirtualDisplayClasses> {
        // Ensure CoreGraphics is loaded (linked above) before querying Objective-C classes.
        let _ = unsafe { CGDisplayIsOnline(0) };
        Some(VirtualDisplayClasses {
            descriptor: AnyClass::get(c"CGVirtualDisplayDescriptor")?,
            settings: AnyClass::get(c"CGVirtualDisplaySettings")?,
            mode: AnyClass::get(c"CGVirtualDisplayMode")?,
            display: AnyClass::get(c"CGVirtualDisplay")?,
        })
    }

    pub fn is_supported() -> bool {
        resolve_classes().is_some()
    }

    pub struct PlatformVirtualDisplay {
        display: Option<Retained<AnyObject>>,
        queue: *mut c_void,
        _termination_handler: RcBlock<dyn Fn(*mut AnyObject, *mut AnyObject)>,
        display_id: u32,
        params: VirtualDisplayParams,
        max_pixels_wide: u32,
        max_pixels_high: u32,
    }

    // SAFETY: `CGVirtualDisplay` is an Objective-C object backed by CoreGraphics WindowServer IPC;
    // ownership is exclusive to this guard and only released in `Drop`.
    unsafe impl Send for PlatformVirtualDisplay {}

    impl PlatformVirtualDisplay {
        pub fn create_default() -> Result<Self, MediaError> {
            let params = compute_virtual_display_params(VirtualDisplaySpec::default());
            Self::create_internal(
                "Entangle Virtual Display",
                params,
                DEFAULT_VIRTUAL_DISPLAY_MODES,
            )
        }

        pub fn create_with_spec(spec: VirtualDisplaySpec) -> Result<Self, MediaError> {
            let params = compute_virtual_display_params(spec);
            let modes = [(params.mode_width, params.mode_height, params.refresh_hz)];
            Self::create_internal("Entangle Virtual Display", params, &modes)
        }

        fn create_internal(
            name: &str,
            params: VirtualDisplayParams,
            modes: &[(u32, u32, f64)],
        ) -> Result<Self, MediaError> {
            let classes = resolve_classes().ok_or_else(|| {
                MediaError::Capture(
                    "macOS CGVirtualDisplay classes are unavailable on this OS version".into(),
                )
            })?;

            let queue = unsafe {
                dispatch_queue_create(c"io.entangle.virtual-display".as_ptr(), ptr::null())
            };
            if queue.is_null() {
                return Err(MediaError::Capture(
                    "failed to create dispatch queue for CGVirtualDisplay".into(),
                ));
            }

            let termination_handler =
                RcBlock::new(|_disp: *mut AnyObject, err: *mut AnyObject| {
                    if err.is_null() {
                        tracing::info!("macOS virtual display terminated cleanly");
                    } else {
                        tracing::warn!("macOS virtual display terminated with an OS error");
                    }
                });

            let result = unsafe {
                // 1. Configure CGVirtualDisplayDescriptor with generous max pixel ceiling
                let desc_alloc: *mut AnyObject = msg_send![classes.descriptor, alloc];
                let desc_raw: *mut AnyObject = msg_send![desc_alloc, init];
                let desc = Retained::from_raw(desc_raw).ok_or_else(|| {
                    MediaError::Capture("CGVirtualDisplayDescriptor init failed".into())
                })?;

                let ns_name = NSString::from_str(name);
                let () = msg_send![&*desc, setName: &*ns_name];
                let () = msg_send![&*desc, setMaxPixelsWide: params.max_pixels_wide];
                let () = msg_send![&*desc, setMaxPixelsHigh: params.max_pixels_high];
                let size_mm = CGSize {
                    width: params.size_mm_width,
                    height: params.size_mm_height,
                };
                let () = msg_send![&*desc, setSizeInMillimeters: size_mm];
                let () = msg_send![&*desc, setVendorID: 0x454Eu32];
                let () = msg_send![&*desc, setProductID: 0x0001u32];
                let has_serial_num: bool =
                    msg_send![&*desc, respondsToSelector: sel!(setSerialNum:)];
                if has_serial_num {
                    let () = msg_send![&*desc, setSerialNum: 0x0001u32];
                } else {
                    let () = msg_send![&*desc, setSerialNumber: 0x0001u32];
                }
                // Standard sRGB / Rec.709 CIE 1931 chromaticity coordinates
                let () = msg_send![&*desc, setRedPrimary: CGPoint { x: 0.64, y: 0.33 }];
                let () = msg_send![&*desc, setGreenPrimary: CGPoint { x: 0.30, y: 0.60 }];
                let () = msg_send![&*desc, setBluePrimary: CGPoint { x: 0.15, y: 0.06 }];
                let () = msg_send![&*desc, setWhitePoint: CGPoint { x: 0.3127, y: 0.3290 }];
                let () = msg_send![&*desc, setQueue: queue as *mut AnyObject];
                let () = msg_send![&*desc, setTerminationHandler: &*termination_handler];

                // 2. Instantiate CGVirtualDisplay
                let disp_alloc: *mut AnyObject = msg_send![classes.display, alloc];
                let disp_raw: *mut AnyObject =
                    msg_send![disp_alloc, initWithDescriptor: &*desc];
                let display = Retained::from_raw(disp_raw).ok_or_else(|| {
                    MediaError::Capture(
                        "CGVirtualDisplay initWithDescriptor returned nil (virtual display creation rejected by macOS)".into(),
                    )
                })?;

                // 3. Apply initial modes & HiDPI setting
                apply_virtual_settings(
                    &display,
                    &classes,
                    params.hidpi,
                    params.max_pixels_wide,
                    params.max_pixels_high,
                    modes,
                )?;

                let display_id: u32 = msg_send![&*display, displayID];
                if display_id == 0 {
                    return Err(MediaError::Capture(
                        "CGVirtualDisplay reported displayID=0".into(),
                    ));
                }

                Ok((display, display_id))
            };

            let (display, display_id) = match result {
                Ok(v) => v,
                Err(e) => {
                    unsafe { dispatch_release(queue) };
                    return Err(e);
                }
            };

            // Wait briefly for WindowServer to activate the new virtual display.
            let deadline = Instant::now() + DISPLAY_WAIT_TIMEOUT;
            while Instant::now() < deadline {
                if unsafe { CGDisplayIsActive(display_id) } != 0 {
                    break;
                }
                std::thread::sleep(DISPLAY_POLL_INTERVAL);
            }

            // Ensure the exact requested mode/HiDPI is selected on WindowServer.
            ensure_active_mode(display_id, params);

            tracing::info!(
                "created macOS virtual display '{}' (display_id={display_id}, mode={}x{}, hidpi={}, backing={}x{})",
                name,
                params.mode_width,
                params.mode_height,
                params.hidpi,
                params.pixel_width,
                params.pixel_height,
            );

            Ok(Self {
                display: Some(display),
                queue,
                _termination_handler: termination_handler,
                display_id,
                params,
                max_pixels_wide: params.max_pixels_wide,
                max_pixels_high: params.max_pixels_high,
            })
        }
    }

    impl VirtualDisplayBackend for PlatformVirtualDisplay {
        fn display_id(&self) -> u32 {
            self.display_id
        }

        fn params(&self) -> VirtualDisplayParams {
            self.params
        }

        fn reconfigure(&mut self, spec: VirtualDisplaySpec) -> Result<bool, MediaError> {
            let mut next = compute_virtual_display_params(spec);
            // Respect the descriptor ceiling established at creation time.
            if next.hidpi {
                let max_lw = (self.max_pixels_wide / 2) & !1;
                let max_lh = (self.max_pixels_high / 2) & !1;
                next.mode_width = next.mode_width.min(max_lw).max(640);
                next.mode_height = next.mode_height.min(max_lh).max(400);
                next.pixel_width = next.mode_width * 2;
                next.pixel_height = next.mode_height * 2;
            } else {
                next.mode_width = next.mode_width.min(self.max_pixels_wide & !1).max(640);
                next.mode_height = next.mode_height.min(self.max_pixels_high & !1).max(400);
                next.pixel_width = next.mode_width;
                next.pixel_height = next.mode_height;
            }

            if next.mode_width.abs_diff(self.params.mode_width) <= 4
                && next.mode_height.abs_diff(self.params.mode_height) <= 4
                && next.hidpi == self.params.hidpi
            {
                return Ok(false);
            }

            let Some(display) = self.display.as_ref() else {
                return Err(MediaError::Capture("virtual display already released".into()));
            };
            let classes = resolve_classes().ok_or_else(|| {
                MediaError::Capture("macOS CGVirtualDisplay classes unavailable".into())
            })?;

            let modes = [(next.mode_width, next.mode_height, next.refresh_hz)];
            unsafe {
                apply_virtual_settings(
                    display,
                    &classes,
                    next.hidpi,
                    self.max_pixels_wide,
                    self.max_pixels_high,
                    &modes,
                )?;
            }

            ensure_active_mode(self.display_id, next);
            self.params = next;

            tracing::info!(
                "reconfigured macOS virtual display {} in-place to mode={}x{} (hidpi={}, backing={}x{})",
                self.display_id,
                next.mode_width,
                next.mode_height,
                next.hidpi,
                next.pixel_width,
                next.pixel_height,
            );
            Ok(true)
        }
    }

    unsafe fn apply_virtual_settings(
        display: &AnyObject,
        classes: &VirtualDisplayClasses,
        hidpi: bool,
        max_pixels_wide: u32,
        max_pixels_high: u32,
        modes: &[(u32, u32, f64)],
    ) -> Result<(), MediaError> {
        unsafe {
            let scale_mul = if hidpi { 2 } else { 1 };
            let mut mode_objs: Vec<Retained<AnyObject>> = Vec::with_capacity(modes.len());
            for &(w, h, hz) in modes {
                if w.saturating_mul(scale_mul) > max_pixels_wide
                    || h.saturating_mul(scale_mul) > max_pixels_high
                {
                    continue;
                }
                let m_alloc: *mut AnyObject = msg_send![classes.mode, alloc];
                let m_raw: *mut AnyObject =
                    msg_send![m_alloc, initWithWidth: w, height: h, refreshRate: hz];
                if let Some(m) = Retained::from_raw(m_raw) {
                    mode_objs.push(m);
                }
            }
            if mode_objs.is_empty() {
                return Err(MediaError::Capture(
                    "failed to instantiate any CGVirtualDisplayMode".into(),
                ));
            }

            let ns_modes = NSArray::from_retained_slice(&mode_objs);
            let settings_alloc: *mut AnyObject = msg_send![classes.settings, alloc];
            let settings_raw: *mut AnyObject = msg_send![settings_alloc, init];
            let settings = Retained::from_raw(settings_raw).ok_or_else(|| {
                MediaError::Capture("CGVirtualDisplaySettings init failed".into())
            })?;
            let hidpi_flag: u32 = if hidpi { 1 } else { 0 };
            let () = msg_send![&*settings, setHiDPI: hidpi_flag];
            let () = msg_send![&*settings, setModes: &*ns_modes];

            let applied: bool = msg_send![display, applySettings: &*settings];
            if !applied {
                return Err(MediaError::Capture(
                    "CGVirtualDisplay applySettings returned false".into(),
                ));
            }
            Ok(())
        }
    }

    fn ensure_active_mode(display_id: CGDirectDisplayID, target: VirtualDisplayParams) {
        let deadline = Instant::now() + MODE_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            unsafe {
                let current = CGDisplayCopyDisplayMode(display_id);
                if !current.is_null() {
                    let cur_w = CGDisplayModeGetWidth(current) as u32;
                    let cur_h = CGDisplayModeGetHeight(current) as u32;
                    let cur_pw = CGDisplayModeGetPixelWidth(current) as u32;
                    let cur_ph = CGDisplayModeGetPixelHeight(current) as u32;
                    CGDisplayModeRelease(current);
                    if cur_w == target.mode_width
                        && cur_h == target.mode_height
                        && cur_pw == target.pixel_width
                        && cur_ph == target.pixel_height
                    {
                        return;
                    }
                }

                // Actively select the matching mode if WindowServer kept an older mode selected.
                let modes_arr = CGDisplayCopyAllDisplayModes(display_id, ptr::null());
                if !modes_arr.is_null() {
                    let count = CFArrayGetCount(modes_arr).max(0) as usize;
                    let mut chosen: CGDisplayModeRef = ptr::null_mut();
                    for i in 0..count {
                        let m = CFArrayGetValueAtIndex(modes_arr, i as isize) as CGDisplayModeRef;
                        if m.is_null() {
                            continue;
                        }
                        let lw = CGDisplayModeGetWidth(m) as u32;
                        let lh = CGDisplayModeGetHeight(m) as u32;
                        let pw = CGDisplayModeGetPixelWidth(m) as u32;
                        let ph = CGDisplayModeGetPixelHeight(m) as u32;
                        if lw == target.mode_width
                            && lh == target.mode_height
                            && pw == target.pixel_width
                            && ph == target.pixel_height
                        {
                            chosen = m;
                            break;
                        }
                    }
                    if !chosen.is_null() {
                        let mut config: CGDisplayConfigRef = ptr::null_mut();
                        if CGBeginDisplayConfiguration(&mut config) == 0 && !config.is_null() {
                            if CGConfigureDisplayWithDisplayMode(
                                config,
                                display_id,
                                chosen,
                                ptr::null(),
                            ) == 0
                            {
                                let _ = CGCompleteDisplayConfiguration(
                                    config,
                                    K_CG_CONFIGURE_FOR_SESSION,
                                );
                            } else {
                                CGCancelDisplayConfiguration(config);
                            }
                        }
                    }
                    CFRelease(modes_arr);
                }
            }
            std::thread::sleep(DISPLAY_POLL_INTERVAL);
        }
    }

    impl Drop for PlatformVirtualDisplay {
        fn drop(&mut self) {
            // Release the CGVirtualDisplay object first so WindowServer tears down the virtual
            // monitor cleanly, then release our reference to the serial dispatch queue.
            let id = self.display_id;
            drop(self.display.take());
            if !self.queue.is_null() {
                unsafe { dispatch_release(self.queue) };
                self.queue = ptr::null_mut();
            }
            tracing::info!("released macOS virtual display (display_id={id})");
        }
    }
}

/// Build `Xvfb` command-line arguments for a managed headless Linux virtual display.
pub fn build_xvfb_args(display_num: u32, width: u32, height: u32) -> Vec<String> {
    let even_w = width.clamp(640, 4096) & !1;
    let even_h = height.clamp(400, 2160) & !1;
    vec![
        format!(":{display_num}"),
        "-screen".into(),
        "0".into(),
        format!("{even_w}x{even_h}x24"),
        "-ac".into(),
        "+extension".into(),
        "RANDR".into(),
        "+extension".into(),
        "MIT-SHM".into(),
        "+extension".into(),
        "DAMAGE".into(),
        "-nolisten".into(),
        "tcp".into(),
    ]
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use super::{
        VirtualDisplayBackend, VirtualDisplayParams, VirtualDisplaySpec, build_xvfb_args,
        compute_virtual_display_params,
    };
    use crate::MediaError;

    fn xvfb_available() -> bool {
        Command::new("Xvfb")
            .arg("-help")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    }

    pub fn is_supported() -> bool {
        !crate::capture::linux_x11::is_wayland_session() && xvfb_available()
    }

    fn pick_free_display_num() -> Option<u32> {
        (90..=120).find(|n| !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists())
    }

    pub struct PlatformVirtualDisplay {
        child: Option<Child>,
        display_num: u32,
        previous_display: Option<String>,
        params: VirtualDisplayParams,
    }

    impl PlatformVirtualDisplay {
        pub fn create_default() -> Result<Self, MediaError> {
            Self::create_with_spec(VirtualDisplaySpec::default())
        }

        pub fn create_with_spec(spec: VirtualDisplaySpec) -> Result<Self, MediaError> {
            if !is_supported() {
                return Err(MediaError::Capture(
                    "Linux 虚拟显示器需要安装 Xvfb（且当前不在 Wayland 会话中）".into(),
                ));
            }
            let params = compute_virtual_display_params(spec);
            let display_num = pick_free_display_num()
                .ok_or_else(|| MediaError::Capture("无可用 Xvfb 显示编号 (:90-:120)".into()))?;
            let args = build_xvfb_args(display_num, params.pixel_width, params.pixel_height);

            let child = Command::new("Xvfb")
                .args(&args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| MediaError::Capture(format!("启动 Xvfb 虚拟显示器失败: {e}")))?;

            let sock = format!("/tmp/.X11-unix/X{display_num}");
            let deadline = Instant::now() + Duration::from_secs(3);
            while !Path::new(&sock).exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }

            let previous_display = std::env::var("DISPLAY").ok();
            // SAFETY: Virtual display lifecycle is owned sequentially by HostService on Linux headless setups.
            unsafe {
                std::env::set_var("DISPLAY", format!(":{display_num}"));
            }
            tracing::info!(
                display = format!(":{display_num}"),
                width = params.pixel_width,
                height = params.pixel_height,
                "started Linux Xvfb headless virtual display"
            );

            Ok(Self {
                child: Some(child),
                display_num,
                previous_display,
                params,
            })
        }
    }

    impl VirtualDisplayBackend for PlatformVirtualDisplay {
        fn display_id(&self) -> u32 {
            1
        }

        fn params(&self) -> VirtualDisplayParams {
            self.params
        }

        fn reconfigure(&mut self, _spec: VirtualDisplaySpec) -> Result<bool, MediaError> {
            Ok(false)
        }
    }

    impl Drop for PlatformVirtualDisplay {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            unsafe {
                if let Some(prev) = &self.previous_display {
                    std::env::set_var("DISPLAY", prev);
                } else {
                    std::env::remove_var("DISPLAY");
                }
            }
            tracing::info!(display = format!(":{}", self.display_num), "stopped Linux Xvfb virtual display");
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use super::{
        VirtualDisplayBackend, VirtualDisplayParams, VirtualDisplaySpec,
        compute_virtual_display_params,
    };
    use crate::MediaError;

    pub fn is_supported() -> bool {
        false
    }

    pub struct PlatformVirtualDisplay;

    impl PlatformVirtualDisplay {
        pub fn create_default() -> Result<Self, MediaError> {
            Err(MediaError::Capture(
                "built-in virtual display is only supported on macOS and Linux (Xvfb)".into(),
            ))
        }

        pub fn create_with_spec(_spec: VirtualDisplaySpec) -> Result<Self, MediaError> {
            Err(MediaError::Capture(
                "built-in virtual display is only supported on macOS and Linux (Xvfb)".into(),
            ))
        }
    }

    impl VirtualDisplayBackend for PlatformVirtualDisplay {
        fn display_id(&self) -> u32 {
            0
        }

        fn params(&self) -> VirtualDisplayParams {
            compute_virtual_display_params(VirtualDisplaySpec::default())
        }

        fn reconfigure(&mut self, _spec: VirtualDisplaySpec) -> Result<bool, MediaError> {
            Err(MediaError::Capture(
                "built-in virtual display is only supported on macOS and Linux (Xvfb)".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_virtual_display_modes_are_valid_even_60hz() {
        assert!(!DEFAULT_VIRTUAL_DISPLAY_MODES.is_empty());
        assert_eq!(DEFAULT_VIRTUAL_DISPLAY_MODES[0], (1920, 1080, 60.0));
        for &(w, h, hz) in DEFAULT_VIRTUAL_DISPLAY_MODES {
            assert!((1280..=3840).contains(&w) && w % 2 == 0);
            assert!((720..=2160).contains(&h) && h % 2 == 0);
            assert!((hz - 60.0).abs() < f64::EPSILON);
        }
    }

    #[test]
    fn computes_exact_retina_hidpi_and_standard_params() {
        // macOS Retina 14" (2.0x): 1:1 physical pixel match
        let retina = compute_virtual_display_params(VirtualDisplaySpec::new(3024, 1964, 2.0));
        assert!(retina.hidpi);
        assert_eq!((retina.mode_width, retina.mode_height), (1512, 982));
        assert_eq!((retina.pixel_width, retina.pixel_height), (3024, 1964));
        assert!(retina.max_pixels_wide >= 6144 && retina.max_pixels_high >= 3840);

        // Windows 2K @ 150% DPI: enables 2x HiDPI with matching logical UI scale
        let win_150 = compute_virtual_display_params(VirtualDisplaySpec::new(2560, 1440, 1.5));
        assert!(win_150.hidpi);
        assert_eq!((win_150.mode_width, win_150.mode_height), (1706, 960));
        assert_eq!((win_150.pixel_width, win_150.pixel_height), (3412, 1920));

        // Standard 1x 1080p monitor: 1:1 non-HiDPI pixels
        let std_1x = compute_virtual_display_params(VirtualDisplaySpec::new(1921, 1081, 1.0));
        assert!(!std_1x.hidpi);
        assert_eq!((std_1x.mode_width, std_1x.mode_height), (1920, 1080));
        assert_eq!((std_1x.pixel_width, std_1x.pixel_height), (1920, 1080));

        // Tiny / invalid inputs clamp safely to even bounds
        let tiny = compute_virtual_display_params(VirtualDisplaySpec::new(100, 100, f32::NAN));
        assert!(!tiny.hidpi);
        assert_eq!((tiny.mode_width, tiny.mode_height), (640, 400));
    }

    #[test]
    fn builds_valid_linux_xvfb_arguments() {
        let args = build_xvfb_args(99, 1921, 1081);
        assert_eq!(args[0], ":99");
        assert!(args.contains(&"1920x1080x24".to_string()));
        assert!(args.contains(&"MIT-SHM".to_string()));
        assert!(args.contains(&"RANDR".to_string()));
        assert!(args.contains(&"tcp".to_string()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cg_virtual_display_classes_are_resolvable() {
        assert!(VirtualDisplayGuard::is_supported());
    }

    /// Manual live verification test (ignored by default so normal `cargo test` runs do not
    /// briefly flash the developer's active macOS desktop arrangement).
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn live_creates_reconfigures_and_tears_down_macos_hidpi_virtual_display() {
        let mut guard = VirtualDisplayGuard::create_with_spec(VirtualDisplaySpec::new(
            2560, 1600, 2.0,
        ))
        .expect("create HiDPI virtual display");
        assert_ne!(guard.display_id(), 0);
        assert!(guard.params().hidpi);
        assert_eq!(
            (guard.params().pixel_width, guard.params().pixel_height),
            (2560, 1600)
        );
        let changed = guard
            .reconfigure(VirtualDisplaySpec::new(3024, 1964, 2.0))
            .expect("reconfigure in-place");
        assert!(changed);
        assert_eq!(
            (guard.params().pixel_width, guard.params().pixel_height),
            (3024, 1964)
        );
        drop(guard);
    }
}
