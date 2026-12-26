//! Automatic headless virtual display creation for macOS via `CGVirtualDisplay`.
//!
//! When a macOS host has no physical monitor connected (e.g. a headless Mac mini or Mac Studio),
//! `CGGetActiveDisplayList` returns zero displays and screen capture cannot start. This module
//! dynamically resolves CoreGraphics' `CGVirtualDisplay*` Objective-C classes at runtime (zero
//! hard-linked private symbols) and spins up a GPU-backed virtual display for the duration of the
//! remote session, tearing it down cleanly on `Drop`.

use crate::MediaError;

/// Standard 60 Hz display modes registered on the virtual display.
/// The first entry (`1920x1080`) serves as the default initial resolution; the remaining entries
/// allow the controller's "Match Resolution" (`ResolutionAdaptMode::MatchDisplay`) to switch cleanly
/// across 16:9, 16:10, and 4K viewports.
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

/// RAII guard owning a temporary OS virtual display.
/// Dropping this guard immediately tears down the virtual display so no phantom screen remains
/// when nobody is connected or after a physical monitor is plugged back in.
pub struct VirtualDisplayGuard {
    inner: platform::PlatformVirtualDisplay,
}

impl VirtualDisplayGuard {
    /// Returns `true` if this OS runtime supports built-in headless virtual displays.
    pub fn is_supported() -> bool {
        platform::is_supported()
    }

    /// Create a temporary GPU-backed virtual display using `DEFAULT_VIRTUAL_DISPLAY_MODES`
    /// (`1920x1080 @ 60Hz` default, up to `3840x2160`) and wait briefly until WindowServer
    /// registers it as an active display.
    pub fn create_default() -> Result<Self, MediaError> {
        let inner = platform::PlatformVirtualDisplay::create(
            "Entangle Virtual Display",
            3840,
            2160,
            DEFAULT_VIRTUAL_DISPLAY_MODES,
        )?;
        Ok(Self { inner })
    }

    /// OS display identifier (`CGDirectDisplayID` on macOS) assigned to this virtual display.
    pub fn display_id(&self) -> u32 {
        self.inner.display_id()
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

    use crate::MediaError;

    const DISPLAY_WAIT_TIMEOUT: Duration = Duration::from_millis(1_500);
    const DISPLAY_POLL_INTERVAL: Duration = Duration::from_millis(50);

    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
        fn dispatch_release(object: *mut c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayIsActive(display: u32) -> u32;
        fn CGDisplayIsOnline(display: u32) -> u32;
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
    }

    // SAFETY: `CGVirtualDisplay` is an Objective-C object backed by CoreGraphics WindowServer IPC;
    // ownership is exclusive to this guard and only released in `Drop`.
    unsafe impl Send for PlatformVirtualDisplay {}

    impl PlatformVirtualDisplay {
        pub fn create(
            name: &str,
            max_width: u32,
            max_height: u32,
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
                // 1. Configure CGVirtualDisplayDescriptor
                let desc_alloc: *mut AnyObject = msg_send![classes.descriptor, alloc];
                let desc_raw: *mut AnyObject = msg_send![desc_alloc, init];
                let desc = Retained::from_raw(desc_raw).ok_or_else(|| {
                    MediaError::Capture("CGVirtualDisplayDescriptor init failed".into())
                })?;

                let ns_name = NSString::from_str(name);
                let () = msg_send![&*desc, setName: &*ns_name];
                let () = msg_send![&*desc, setMaxPixelsWide: max_width];
                let () = msg_send![&*desc, setMaxPixelsHigh: max_height];
                // Standard 24-inch 16:9 physical geometry in millimeters
                let size_mm = CGSize {
                    width: 527.0,
                    height: 296.0,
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
                        "CGVirtualDisplay initWithDescriptor returned nil (headless creation rejected by macOS)".into(),
                    )
                })?;

                // 3. Build CGVirtualDisplayMode array and apply CGVirtualDisplaySettings
                let mut mode_objs: Vec<Retained<AnyObject>> = Vec::with_capacity(modes.len());
                for &(w, h, hz) in modes {
                    if w > max_width || h > max_height {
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
                let () = msg_send![&*settings, setHiDPI: 0u32];
                let () = msg_send![&*settings, setModes: &*ns_modes];

                let applied: bool = msg_send![&*display, applySettings: &*settings];
                if !applied {
                    return Err(MediaError::Capture(
                        "CGVirtualDisplay applySettings returned false".into(),
                    ));
                }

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

            // Wait briefly for WindowServer to activate the new virtual display so
            // CGGetActiveDisplayList / xcap::Monitor::all() sees it immediately.
            let deadline = Instant::now() + DISPLAY_WAIT_TIMEOUT;
            while Instant::now() < deadline {
                let active = unsafe { CGDisplayIsActive(display_id) } != 0;
                if active {
                    break;
                }
                std::thread::sleep(DISPLAY_POLL_INTERVAL);
            }

            tracing::info!(
                "created macOS virtual display '{}' (display_id={display_id}, default={}x{})",
                name,
                modes.first().map(|m| m.0).unwrap_or(1920),
                modes.first().map(|m| m.1).unwrap_or(1080),
            );

            Ok(Self {
                display: Some(display),
                queue,
                _termination_handler: termination_handler,
                display_id,
            })
        }

        pub fn display_id(&self) -> u32 {
            self.display_id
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

#[cfg(not(target_os = "macos"))]
mod platform {
    use crate::MediaError;

    pub fn is_supported() -> bool {
        false
    }

    pub struct PlatformVirtualDisplay;

    impl PlatformVirtualDisplay {
        pub fn create(
            _name: &str,
            _max_width: u32,
            _max_height: u32,
            _modes: &[(u32, u32, f64)],
        ) -> Result<Self, MediaError> {
            Err(MediaError::Capture(
                "built-in headless virtual display is only supported on macOS".into(),
            ))
        }

        pub fn display_id(&self) -> u32 {
            0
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
            assert!(w >= 1280 && w <= 3840 && w % 2 == 0);
            assert!(h >= 720 && h <= 2160 && h % 2 == 0);
            assert!((hz - 60.0).abs() < f64::EPSILON);
        }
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
    fn live_creates_and_tears_down_macos_virtual_display() {
        let guard = VirtualDisplayGuard::create_default().expect("create virtual display");
        assert_ne!(guard.display_id(), 0);
        drop(guard);
    }
}
