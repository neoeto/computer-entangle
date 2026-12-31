//! Native Host-side click-through transparent auto-fading screen annotation overlay.
//!
//! - **macOS**: Borderless transparent `NSWindow` per active display on the AppKit main thread
//!   (`ignoresMouseEvents = true`, `level = 1000`, `NSWindowSharingNone`, `orderFrontRegardless`),
//!   composited directly onto `CALayer.contents` via `CGImage`.
//! - **Windows**: Dedicated Win32 layered-window thread (`WS_EX_LAYERED | WS_EX_TRANSPARENT |
//!   WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`, `WDA_EXCLUDEFROMCAPTURE`) presenting
//!   premultiplied BGRA DIBs via `UpdateLayeredWindow`.

use std::time::Instant;

use entangle_proto::DisplayInfo;

use super::AnnotationStore;

/// Cross-platform handle managing host screen annotation overlays.
pub struct HostAnnotationOverlay {
    inner: platform::PlatformOverlay,
}

impl HostAnnotationOverlay {
    pub fn new() -> Self {
        Self {
            inner: platform::PlatformOverlay::new(),
        }
    }

    /// Render the current active strokes onto each target display's native overlay.
    /// Automatically hides overlays whose strokes have finished fading out.
    pub fn sync(&mut self, store: &AnnotationStore, displays: &[DisplayInfo], now: Instant) {
        self.inner.sync(store, displays, now);
    }

    /// Immediately clear and hide all host annotation overlays.
    pub fn clear_all(&mut self) {
        self.inner.clear_all();
    }
}

impl Default for HostAnnotationOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HostAnnotationOverlay {
    fn drop(&mut self) {
        self.clear_all();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr;
    use std::time::Instant;

    use entangle_media::{
        notify_excluded_capture_windows_changed, register_excluded_capture_window,
        unregister_excluded_capture_window,
    };
    use entangle_proto::DisplayInfo;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit::{
        NSBackingStoreType, NSColor, NSScreen, NSWindow, NSWindowCollectionBehavior,
        NSWindowSharingType, NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use crate::annotation::AnnotationStore;
    use crate::annotation::raster::{PixelOrder, rasterize_strokes};

    type CFDataRef = *const c_void;
    type CGColorSpaceRef = *mut c_void;
    type CGDataProviderRef = *mut c_void;
    type CGImageRef = *mut c_void;

    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CG_RENDERING_INTENT_DEFAULT: u32 = 0;
    const OVERLAY_WINDOW_LEVEL: isize = 1000;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
        fn CGColorSpaceRelease(space: CGColorSpaceRef);
        fn CGDataProviderCreateWithCFData(data: CFDataRef) -> CGDataProviderRef;
        fn CGDataProviderRelease(provider: CGDataProviderRef);
        fn CGImageCreate(
            width: usize,
            height: usize,
            bits_per_component: usize,
            bits_per_pixel: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
            provider: CGDataProviderRef,
            decode: *const f64,
            should_interpolate: bool,
            intent: u32,
        ) -> CGImageRef;
        fn CGImageRelease(image: CGImageRef);
    }

    struct DisplayOverlayWindow {
        window: Retained<NSWindow>,
        excluded_window_id: Option<u32>,
        frame: NSRect,
        visible: bool,
        buf: Vec<u8>,
        bmp_w: u32,
        bmp_h: u32,
    }

    impl DisplayOverlayWindow {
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

    pub struct PlatformOverlay {
        windows: HashMap<u32, DisplayOverlayWindow>,
    }

    impl PlatformOverlay {
        pub fn new() -> Self {
            Self {
                windows: HashMap::new(),
            }
        }

        pub fn sync(&mut self, store: &AnnotationStore, displays: &[DisplayInfo], now: Instant) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };

            let active_ids = store.active_display_ids(now);

            // Hide windows for displays that no longer have active strokes
            for (&disp_id, entry) in self.windows.iter_mut() {
                if !active_ids.contains(&disp_id) && entry.visible {
                    entry.window.orderOut(None);
                    entry.visible = false;
                    entry.unregister_capture_exclusion();
                }
            }

            if active_ids.is_empty() {
                return;
            }

            let primary_h = primary_screen_height(mtm);

            for disp_id in active_ids {
                let strokes = store.active_for_display(disp_id, now);
                if strokes.is_empty() {
                    continue;
                }
                let Some(display) = displays
                    .iter()
                    .find(|d| d.id == disp_id)
                    .or_else(|| displays.first())
                else {
                    continue;
                };

                let scale = if display.scale_factor > 0.1 {
                    f64::from(display.scale_factor)
                } else {
                    1.0
                };
                let logical_w = (f64::from(display.width) / scale).round().max(1.0);
                let logical_h = (f64::from(display.height) / scale).round().max(1.0);
                // Convert CoreGraphics top-left display origin to AppKit bottom-left origin
                let appkit_x = f64::from(display.origin_x);
                let appkit_y = primary_h - f64::from(display.origin_y) - logical_h;
                let target_rect = NSRect::new(
                    NSPoint::new(appkit_x, appkit_y),
                    NSSize::new(logical_w, logical_h),
                );

                // Cap rasterization to 1x logical pixels (max 1920px wide) for <0.2ms 30fps fades
                let aspect = logical_h / logical_w.max(1.0);
                let bmp_w = (logical_w.round() as u32).clamp(64, 1920);
                let bmp_h = ((f64::from(bmp_w) * aspect).round() as u32).clamp(64, 1200);

                let entry = self.windows.entry(disp_id).or_insert_with(|| {
                    create_overlay_window(mtm, target_rect, bmp_w, bmp_h)
                });

                if !rects_close(entry.frame, target_rect) {
                    entry.window.setFrame_display(target_rect, false);
                    entry.frame = target_rect;
                }
                entry.bmp_w = bmp_w;
                entry.bmp_h = bmp_h;

                rasterize_strokes(
                    &strokes,
                    entry.bmp_w,
                    entry.bmp_h,
                    PixelOrder::PremulRgba,
                    &mut entry.buf,
                );
                upload_rgba_to_window(&entry.window, entry.bmp_w, entry.bmp_h, &entry.buf);

                if !entry.visible {
                    entry.register_capture_exclusion(false);
                    entry.window.orderFrontRegardless();
                    entry.visible = true;
                    entry.register_capture_exclusion(true);
                }
            }
        }

        pub fn clear_all(&mut self) {
            for (_, mut entry) in self.windows.drain() {
                entry.unregister_capture_exclusion();
                entry.window.orderOut(None);
                entry.window.close();
            }
        }
    }

    fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
        let screens = NSScreen::screens(mtm);
        screens
            .firstObject()
            .map(|s| s.frame().size.height)
            .unwrap_or(1080.0)
    }

    fn rects_close(a: NSRect, b: NSRect) -> bool {
        (a.origin.x - b.origin.x).abs() < 1.0
            && (a.origin.y - b.origin.y).abs() < 1.0
            && (a.size.width - b.size.width).abs() < 1.0
            && (a.size.height - b.size.height).abs() < 1.0
    }

    fn create_overlay_window(
        mtm: MainThreadMarker,
        rect: NSRect,
        bmp_w: u32,
        bmp_h: u32,
    ) -> DisplayOverlayWindow {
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
        window.setLevel(OVERLAY_WINDOW_LEVEL);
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

        let mut entry = DisplayOverlayWindow {
            window,
            excluded_window_id: None,
            frame: rect,
            visible: false,
            buf: Vec::new(),
            bmp_w,
            bmp_h,
        };
        entry.register_capture_exclusion(false);
        entry
    }

    fn upload_rgba_to_window(window: &NSWindow, width: u32, height: u32, rgba: &[u8]) {
        let Some(view) = window.contentView() else {
            return;
        };
        let expected = (width as usize) * (height as usize) * 4;
        if rgba.len() < expected || width == 0 || height == 0 {
            return;
        }
        unsafe {
            let cf_data = CFDataCreate(ptr::null(), rgba.as_ptr(), expected as isize);
            if cf_data.is_null() {
                return;
            }
            let provider = CGDataProviderCreateWithCFData(cf_data);
            CFRelease(cf_data);
            if provider.is_null() {
                return;
            }
            let space = CGColorSpaceCreateDeviceRGB();
            if space.is_null() {
                CGDataProviderRelease(provider);
                return;
            }
            let image = CGImageCreate(
                width as usize,
                height as usize,
                8,
                32,
                (width as usize) * 4,
                space,
                K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
                provider,
                ptr::null(),
                true,
                K_CG_RENDERING_INTENT_DEFAULT,
            );
            CGColorSpaceRelease(space);
            CGDataProviderRelease(provider);
            if image.is_null() {
                return;
            }

            let layer: *mut AnyObject = msg_send![&*view, layer];
            if !layer.is_null() {
                if let Some(catx) = AnyClass::get(c"CATransaction") {
                    let _: () = msg_send![catx, begin];
                    let _: () = msg_send![catx, setDisableActions: true];
                    let _: () = msg_send![layer, setContents: image];
                    let _: () = msg_send![catx, commit];
                } else {
                    let _: () = msg_send![layer, setContents: image];
                }
            }
            CGImageRelease(image);
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Instant;

    use entangle_proto::{AnnotationStroke, DisplayInfo};

    use crate::annotation::AnnotationStore;
    use crate::annotation::raster::{PixelOrder, rasterize_strokes};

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
    const WM_APP_UPDATE: u32 = 0x8000 + 1;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const AC_SRC_OVER: u8 = 0x00;
    const AC_SRC_ALPHA: u8 = 0x01;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_SHOWWINDOW: u32 = 0x0040;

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

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
    }

    struct PendingDisplayFrame {
        display: DisplayInfo,
        strokes: Vec<(AnnotationStroke, f32)>,
    }

    struct SharedOverlayState {
        frames: Vec<PendingDisplayFrame>,
    }

    struct WinDisplaySurface {
        hwnd: *mut c_void,
        mem_dc: *mut c_void,
        dib: *mut c_void,
        old_obj: *mut c_void,
        dib_bits: *mut u8,
        width: i32,
        height: i32,
        origin_x: i32,
        origin_y: i32,
        visible: bool,
        scratch: Vec<u8>,
    }

    impl WinDisplaySurface {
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
    }

    pub struct PlatformOverlay {
        shared: Arc<Mutex<SharedOverlayState>>,
        thread_id: Arc<AtomicU32>,
        worker: Option<JoinHandle<()>>,
    }

    impl PlatformOverlay {
        pub fn new() -> Self {
            Self {
                shared: Arc::new(Mutex::new(SharedOverlayState { frames: Vec::new() })),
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
                .name("entangle-win-annotation".into())
                .spawn(move || run_win_overlay_loop(shared, tid_slot));
            match handle {
                Ok(h) => {
                    self.worker = Some(h);
                    // Brief wait for thread ID registration so first PostThreadMessageW lands
                    for _ in 0..40 {
                        if self.thread_id.load(Ordering::Acquire) != 0 {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
                Err(e) => {
                    tracing::warn!("failed to start Windows annotation overlay thread: {e}");
                }
            }
        }

        pub fn sync(&mut self, store: &AnnotationStore, displays: &[DisplayInfo], now: Instant) {
            let active_ids = store.active_display_ids(now);
            if active_ids.is_empty() && self.worker.is_none() {
                return;
            }
            if !active_ids.is_empty() {
                self.ensure_worker();
            }

            let mut frames = Vec::with_capacity(active_ids.len());
            for disp_id in active_ids {
                let strokes: Vec<(AnnotationStroke, f32)> = store
                    .active_for_display(disp_id, now)
                    .into_iter()
                    .map(|(s, a)| (s.clone(), a))
                    .collect();
                if strokes.is_empty() {
                    continue;
                }
                if let Some(d) = displays
                    .iter()
                    .find(|d| d.id == disp_id)
                    .or_else(|| displays.first())
                {
                    frames.push(PendingDisplayFrame {
                        display: d.clone(),
                        strokes,
                    });
                }
            }

            if let Ok(mut guard) = self.shared.lock() {
                guard.frames = frames;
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
                guard.frames.clear();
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

    fn run_win_overlay_loop(shared: Arc<Mutex<SharedOverlayState>>, tid_slot: Arc<AtomicU32>) {
        let tid = unsafe { GetCurrentThreadId() };
        let class_name: Vec<u16> = "EntangleAnnotationOverlay\0".encode_utf16().collect();
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: overlay_wnd_proc,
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

        let mut surfaces: HashMap<u32, WinDisplaySurface> = HashMap::new();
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
                let pending = shared
                    .lock()
                    .map(|g| {
                        g.frames
                            .iter()
                            .map(|f| PendingDisplayFrame {
                                display: f.display.clone(),
                                strokes: f.strokes.clone(),
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                present_windows_frames(&mut surfaces, &pending, hinst, class_name.as_ptr());
                continue;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        for (_, surf) in surfaces.drain() {
            unsafe { surf.destroy() };
        }
        tid_slot.store(0, Ordering::Release);
    }

    fn present_windows_frames(
        surfaces: &mut HashMap<u32, WinDisplaySurface>,
        pending: &[PendingDisplayFrame],
        hinst: *mut c_void,
        class_name: *const u16,
    ) {
        let active_ids: Vec<u32> = pending.iter().map(|f| f.display.id).collect();
        for (&disp_id, surf) in surfaces.iter_mut() {
            if !active_ids.contains(&disp_id) && surf.visible {
                unsafe {
                    let _ = ShowWindow(surf.hwnd, SW_HIDE);
                }
                surf.visible = false;
            }
        }

        for frame in pending {
            let d = &frame.display;
            let w = (d.width as i32).max(1);
            let h = (d.height as i32).max(1);
            let need_recreate = surfaces
                .get(&d.id)
                .is_none_or(|s| s.width != w || s.height != h);

            if need_recreate {
                if let Some(old) = surfaces.remove(&d.id) {
                    unsafe { old.destroy() };
                }
                if let Some(created) =
                    unsafe { create_win_surface(hinst, class_name, d.origin_x, d.origin_y, w, h) }
                {
                    surfaces.insert(d.id, created);
                }
            }

            let Some(surf) = surfaces.get_mut(&d.id) else {
                continue;
            };
            surf.origin_x = d.origin_x;
            surf.origin_y = d.origin_y;

            let refs: Vec<(&AnnotationStroke, f32)> =
                frame.strokes.iter().map(|(s, a)| (s, *a)).collect();
            rasterize_strokes(
                &refs,
                w as u32,
                h as u32,
                PixelOrder::PremulBgra,
                &mut surf.scratch,
            );
            let byte_len = (w as usize) * (h as usize) * 4;
            if surf.scratch.len() >= byte_len && !surf.dib_bits.is_null() {
                unsafe {
                    ptr::copy_nonoverlapping(surf.scratch.as_ptr(), surf.dib_bits, byte_len);
                    let pt_dst = PointI {
                        x: surf.origin_x,
                        y: surf.origin_y,
                    };
                    let size = SizeI {
                        cx: surf.width,
                        cy: surf.height,
                    };
                    let pt_src = PointI { x: 0, y: 0 };
                    let blend = BlendFunction {
                        blend_op: AC_SRC_OVER,
                        blend_flags: 0,
                        source_constant_alpha: 255,
                        alpha_format: AC_SRC_ALPHA,
                    };
                    let _ = UpdateLayeredWindow(
                        surf.hwnd,
                        ptr::null_mut(),
                        &pt_dst,
                        &size,
                        surf.mem_dc,
                        &pt_src,
                        0,
                        &blend,
                        ULW_ALPHA,
                    );
                    if !surf.visible {
                        let _ = SetWindowPos(
                            surf.hwnd,
                            HWND_TOPMOST,
                            surf.origin_x,
                            surf.origin_y,
                            surf.width,
                            surf.height,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        let _ = ShowWindow(surf.hwnd, SW_SHOWNOACTIVATE);
                        surf.visible = true;
                    }
                }
            }
        }
    }

    unsafe fn create_win_surface(
        hinst: *mut c_void,
        class_name: *const u16,
        origin_x: i32,
        origin_y: i32,
        width: i32,
        height: i32,
    ) -> Option<WinDisplaySurface> {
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
                origin_x,
                origin_y,
                width,
                height,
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
                bi_width: width,
                bi_height: -height, // top-down DIB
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

        Some(WinDisplaySurface {
            hwnd,
            mem_dc,
            dib,
            old_obj,
            dib_bits: bits.cast::<u8>(),
            width,
            height,
            origin_x,
            origin_y,
            visible: false,
            scratch: Vec::new(),
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use std::time::Instant;

    use entangle_media::{
        notify_excluded_capture_windows_changed, register_excluded_capture_window,
        unregister_excluded_capture_window,
    };
    use entangle_proto::DisplayInfo;

    use crate::annotation::AnnotationStore;

    pub struct PlatformOverlay;

    impl PlatformOverlay {
        pub fn new() -> Self {
            Self
        }

        pub fn sync(&mut self, _store: &AnnotationStore, _displays: &[DisplayInfo], _now: Instant) {}

        pub fn clear_all(&mut self) {}
    }
}
