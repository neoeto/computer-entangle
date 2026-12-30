//! Cross-platform host OS cursor shape & visibility tracker for real-time remote cursor sync.
//!
//! - macOS: `CGCursorIsVisible()` + `NSCursor::currentSystemCursor()` image signature matching
//! - Windows: Win32 `GetCursorInfo()` + standard `LoadCursorW(IDC_*)` handle comparison
//! - Emits updates only when `(visible, shape)` actually changes (zero idle overhead).

use entangle_proto::CursorShape;

/// Tracks the host OS cursor visibility and shape and reports state transitions.
pub struct NativeCursorTracker {
    inner: platform::PlatformCursorTracker,
    last: Option<(bool, CursorShape)>,
}

impl NativeCursorTracker {
    pub fn new() -> Self {
        Self {
            inner: platform::PlatformCursorTracker::new(),
            last: None,
        }
    }

    /// Sample the current OS cursor and return `Some((visible, shape))` only when it changed
    /// since the previous call (or on the very first poll).
    pub fn poll(&mut self) -> Option<(bool, CursorShape)> {
        let current = self.inner.sample();
        if self.last == Some(current) {
            None
        } else {
            self.last = Some(current);
            Some(current)
        }
    }
}

impl Default for NativeCursorTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use entangle_proto::CursorShape;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::{ClassType, msg_send};
    use objc2_app_kit::NSCursor;
    use sha2::{Digest, Sha256};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGCursorIsVisible() -> bool;
    }

    fn cursor_signature(cursor: &NSCursor) -> Option<[u8; 32]> {
        let image = cursor.image();
        let tiff = image.TIFFRepresentation()?;
        let bytes = unsafe { tiff.as_bytes_unchecked() };
        let hs = cursor.hotSpot();
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hasher.update(hs.x.to_bits().to_le_bytes());
        hasher.update(hs.y.to_bits().to_le_bytes());
        Some(hasher.finalize().into())
    }

    /// Safely query a class method on `NSCursor` without panicking when `NSApplication` /
    /// WindowServer is not attached (e.g. headless CI or background daemon tests).
    fn safe_system_cursor(selector: &str) -> Option<Retained<NSCursor>> {
        let cls = NSCursor::class();
        unsafe {
            match selector {
                "arrowCursor" => msg_send![cls, arrowCursor],
                "IBeamCursor" => msg_send![cls, IBeamCursor],
                "IBeamCursorForVerticalLayout" => msg_send![cls, IBeamCursorForVerticalLayout],
                "pointingHandCursor" => msg_send![cls, pointingHandCursor],
                "crosshairCursor" => msg_send![cls, crosshairCursor],
                "resizeLeftRightCursor" => msg_send![cls, resizeLeftRightCursor],
                "resizeUpDownCursor" => msg_send![cls, resizeUpDownCursor],
                "openHandCursor" => msg_send![cls, openHandCursor],
                "closedHandCursor" => msg_send![cls, closedHandCursor],
                "currentSystemCursor" => msg_send![cls, currentSystemCursor],
                _ => None,
            }
        }
    }

    pub struct PlatformCursorTracker {
        known: Vec<([u8; 32], CursorShape)>,
        initialized: bool,
    }

    impl PlatformCursorTracker {
        pub fn new() -> Self {
            Self {
                known: Vec::new(),
                initialized: false,
            }
        }

        fn ensure_known(&mut self) {
            if self.initialized {
                return;
            }
            self.initialized = true;
            autoreleasepool(|_| {
                let candidates = [
                    ("arrowCursor", CursorShape::Arrow),
                    ("IBeamCursor", CursorShape::IBeam),
                    ("IBeamCursorForVerticalLayout", CursorShape::IBeam),
                    ("pointingHandCursor", CursorShape::Pointer),
                    ("crosshairCursor", CursorShape::Crosshair),
                    ("resizeLeftRightCursor", CursorShape::ResizeEw),
                    ("resizeUpDownCursor", CursorShape::ResizeNs),
                    ("openHandCursor", CursorShape::Grab),
                    ("closedHandCursor", CursorShape::Grabbing),
                ];
                for (sel, shape) in candidates {
                    if let Some(cursor) = safe_system_cursor(sel)
                        && let Some(sig) = cursor_signature(&cursor)
                    {
                        self.known.push((sig, shape));
                    }
                }
            });
        }

        pub fn sample(&mut self) -> (bool, CursorShape) {
            let visible = unsafe { CGCursorIsVisible() };
            if !visible {
                return (false, CursorShape::Hidden);
            }
            self.ensure_known();
            let shape = autoreleasepool(|_| {
                let Some(current) = safe_system_cursor("currentSystemCursor") else {
                    return CursorShape::Arrow;
                };
                let Some(sig) = cursor_signature(&current) else {
                    return CursorShape::Arrow;
                };
                self.known
                    .iter()
                    .find(|(known_sig, _)| *known_sig == sig)
                    .map(|(_, shape)| *shape)
                    .unwrap_or(CursorShape::Arrow)
            });
            (true, shape)
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;

    use entangle_proto::CursorShape;

    const CURSOR_SHOWING: u32 = 0x0000_0001;

    // Standard Win32 system cursor resource IDs (MAKEINTRESOURCEW)
    const IDC_ARROW: usize = 32512;
    const IDC_IBEAM: usize = 32513;
    const IDC_CROSS: usize = 32515;
    const IDC_SIZENWSE: usize = 32642;
    const IDC_SIZENESW: usize = 32643;
    const IDC_SIZEWE: usize = 32644;
    const IDC_SIZENS: usize = 32645;
    const IDC_SIZEALL: usize = 32646;
    const IDC_HAND: usize = 32649;

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct CursorInfo {
        cb_size: u32,
        flags: u32,
        h_cursor: *mut c_void,
        pt_screen_pos: Point,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorInfo(pci: *mut CursorInfo) -> i32;
        fn LoadCursorW(hinstance: *mut c_void, lp_cursor_name: *const u16) -> *mut c_void;
    }

    pub struct PlatformCursorTracker {
        known: Vec<(*mut c_void, CursorShape)>,
    }

    // SAFETY: Standard shared Win32 HCURSOR handles from LoadCursorW(NULL, IDC_*) are process-global
    // immutable handles valid across all threads.
    unsafe impl Send for PlatformCursorTracker {}

    impl PlatformCursorTracker {
        pub fn new() -> Self {
            let specs = [
                (IDC_ARROW, CursorShape::Arrow),
                (IDC_IBEAM, CursorShape::IBeam),
                (IDC_HAND, CursorShape::Pointer),
                (IDC_CROSS, CursorShape::Crosshair),
                (IDC_SIZEWE, CursorShape::ResizeEw),
                (IDC_SIZENS, CursorShape::ResizeNs),
                (IDC_SIZENWSE, CursorShape::ResizeNwSe),
                (IDC_SIZENESW, CursorShape::ResizeNeSw),
                (IDC_SIZEALL, CursorShape::Grab),
            ];
            let mut known = Vec::with_capacity(specs.len());
            for (id, shape) in specs {
                let handle = unsafe { LoadCursorW(ptr::null_mut(), id as *const u16) };
                if !handle.is_null() {
                    known.push((handle, shape));
                }
            }
            Self { known }
        }

        pub fn sample(&mut self) -> (bool, CursorShape) {
            let mut info = CursorInfo {
                cb_size: std::mem::size_of::<CursorInfo>() as u32,
                flags: 0,
                h_cursor: ptr::null_mut(),
                pt_screen_pos: Point::default(),
            };
            let ok = unsafe { GetCursorInfo(&mut info) };
            if ok == 0 {
                return (true, CursorShape::Arrow);
            }
            if (info.flags & CURSOR_SHOWING) == 0 {
                return (false, CursorShape::Hidden);
            }
            let shape = self
                .known
                .iter()
                .find(|(h, _)| *h == info.h_cursor)
                .map(|(_, s)| *s)
                .unwrap_or(CursorShape::Arrow);
            (true, shape)
        }
    }
}

/// Map standard freedesktop / XCursor / CSS cursor names to `CursorShape`.
pub fn map_xcursor_name(name: &str) -> CursorShape {
    match name.trim().to_ascii_lowercase().as_str() {
        "none" | "blank" | "empty" => CursorShape::Hidden,
        "xterm" | "text" | "ibeam" | "vertical-text" => CursorShape::IBeam,
        "hand" | "hand1" | "hand2" | "pointer" | "pointing_hand" | "link" => CursorShape::Pointer,
        "crosshair" | "cross" | "tcross" | "plus" | "cell" => CursorShape::Crosshair,
        "sb_h_double_arrow" | "ew-resize" | "col-resize" | "size_hor" | "h_double_arrow"
        | "left_side" | "right_side" | "e-resize" | "w-resize" => CursorShape::ResizeEw,
        "sb_v_double_arrow" | "ns-resize" | "row-resize" | "size_ver" | "v_double_arrow"
        | "top_side" | "bottom_side" | "n-resize" | "s-resize" => CursorShape::ResizeNs,
        "nwse-resize" | "size_fdiag" | "bd_double_arrow" | "top_left_corner"
        | "bottom_right_corner" | "nw-resize" | "se-resize" => CursorShape::ResizeNwSe,
        "nesw-resize" | "size_bdiag" | "fd_double_arrow" | "top_right_corner"
        | "bottom_left_corner" | "ne-resize" | "sw-resize" => CursorShape::ResizeNeSw,
        "grab" | "openhand" | "fleur" | "move" | "all-scroll" | "size_all" => CursorShape::Grab,
        "grabbing" | "closedhand" | "dnd-move" => CursorShape::Grabbing,
        _ => CursorShape::Arrow,
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use entangle_proto::CursorShape;
    use x11rb::protocol::xfixes::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    use super::map_xcursor_name;

    pub struct PlatformCursorTracker {
        conn: Option<RustConnection>,
        xfixes_ready: bool,
    }

    impl PlatformCursorTracker {
        pub fn new() -> Self {
            let Ok((conn, _)) = RustConnection::connect(None) else {
                return Self {
                    conn: None,
                    xfixes_ready: false,
                };
            };
            let xfixes_ready = conn
                .xfixes_query_version(4, 0)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some();
            Self {
                conn: Some(conn),
                xfixes_ready,
            }
        }

        pub fn sample(&mut self) -> (bool, CursorShape) {
            if !self.xfixes_ready {
                return (true, CursorShape::Arrow);
            }
            let Some(conn) = &self.conn else {
                return (true, CursorShape::Arrow);
            };
            let Some(reply) = conn
                .xfixes_get_cursor_image_and_name()
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                return (true, CursorShape::Arrow);
            };
            if reply.width == 0 || reply.height == 0 {
                return (false, CursorShape::Hidden);
            }
            // Check whether all cursor pixels are completely transparent (hidden cursor).
            if !reply.cursor_image.is_empty()
                && reply.cursor_image.iter().all(|&px| (px >> 24) == 0)
            {
                return (false, CursorShape::Hidden);
            }
            let name = String::from_utf8_lossy(&reply.name);
            let shape = map_xcursor_name(&name);
            let visible = shape != CursorShape::Hidden;
            (visible, shape)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use entangle_proto::CursorShape;

    pub struct PlatformCursorTracker;

    impl PlatformCursorTracker {
        pub fn new() -> Self {
            Self
        }

        pub fn sample(&mut self) -> (bool, CursorShape) {
            (true, CursorShape::Arrow)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_emits_initial_state_then_suppresses_duplicates() {
        let mut tracker = NativeCursorTracker::new();
        let first = tracker.poll();
        assert!(first.is_some(), "first poll should always report initial cursor");
        // Calling immediately again without moving cursor should yield None (deduplicated)
        let second = tracker.poll();
        assert!(
            second.is_none() || second != first,
            "consecutive poll must only emit on state change"
        );
    }

    #[test]
    fn xcursor_names_map_to_canonical_cursor_shapes() {
        assert_eq!(map_xcursor_name("left_ptr"), CursorShape::Arrow);
        assert_eq!(map_xcursor_name("xterm"), CursorShape::IBeam);
        assert_eq!(map_xcursor_name("hand2"), CursorShape::Pointer);
        assert_eq!(map_xcursor_name("sb_h_double_arrow"), CursorShape::ResizeEw);
        assert_eq!(map_xcursor_name("sb_v_double_arrow"), CursorShape::ResizeNs);
        assert_eq!(map_xcursor_name("nwse-resize"), CursorShape::ResizeNwSe);
        assert_eq!(map_xcursor_name("nesw-resize"), CursorShape::ResizeNeSw);
        assert_eq!(map_xcursor_name("grabbing"), CursorShape::Grabbing);
        assert_eq!(map_xcursor_name("none"), CursorShape::Hidden);
    }
}
