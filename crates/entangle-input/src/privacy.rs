//! Host-side Privacy Mode Guard:
//! - Blanks the host's physical monitor(s) while keeping remote screen capture crystal-clear:
//!   - macOS: hardware gamma LUT zeroing (`CGSetDisplayTransferByFormula` + `CGDisplayRestoreColorSyncSettings`)
//!   - Windows: topmost black virtual-desktop curtain marked `WDA_EXCLUDEFROMCAPTURE`
//! - Optionally blocks local physical mouse/keyboard input while passing injected remote events.
//! - Triple-safety unlock: automatically restores on disconnect, `Drop`, or 3 rapid physical `Esc` presses.

use std::time::{Duration, Instant};

/// Detects 3 rapid physical `Escape` key presses within 1.5 seconds as an emergency local unlock.
#[derive(Debug, Default)]
pub struct TripleEscDetector {
    presses: [Option<Instant>; 3],
    idx: usize,
}

impl TripleEscDetector {
    pub fn record_esc_at(&mut self, now: Instant) -> bool {
        self.presses[self.idx % 3] = Some(now);
        self.idx = self.idx.wrapping_add(1);
        if self.idx < 3 {
            return false;
        }
        let oldest = self.presses[self.idx % 3];
        oldest.is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(1500))
    }

    pub fn record_esc(&mut self) -> bool {
        self.record_esc_at(Instant::now())
    }
}

/// Manages host screen-blanking and local input blocking for the lifetime of an active session.
/// Guaranteed to restore display & input state on `Drop`.
pub struct PrivacyModeGuard {
    blank_active: bool,
    input_blocked: bool,
    inner: platform::PlatformPrivacyGuard,
}

impl PrivacyModeGuard {
    pub fn new() -> Self {
        Self {
            blank_active: false,
            input_blocked: false,
            inner: platform::PlatformPrivacyGuard::new(),
        }
    }

    pub fn apply(&mut self, blank_screen: bool, block_local_input: bool) -> Result<(), String> {
        if self.blank_active == blank_screen && self.input_blocked == block_local_input {
            return Ok(());
        }
        self.inner.apply(blank_screen, block_local_input)?;
        self.blank_active = blank_screen;
        self.input_blocked = block_local_input;
        Ok(())
    }

    pub fn restore(&mut self) {
        if self.blank_active || self.input_blocked {
            self.inner.restore();
            self.blank_active = false;
            self.input_blocked = false;
        }
    }

    pub fn state(&self) -> (bool, bool) {
        (self.blank_active, self.input_blocked)
    }
}

impl Default for PrivacyModeGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PrivacyModeGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
    use std::thread::JoinHandle;

    use super::TripleEscDetector;

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
    const K_CG_EVENT_KEY_DOWN: u32 = 10;
    const K_CG_EVENT_KEYBOARD_KEYCODE: u32 = 9;
    const K_CG_EVENT_SOURCE_UNIX_PROCESS_ID: u32 = 41;
    const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    const MAC_KEYCODE_ESCAPE: i64 = 53;

    type CGEventRef = *mut c_void;
    type CGEventTapProxy = *mut c_void;
    type CFMachPortRef = *mut c_void;
    type CFRunLoopSourceRef = *mut c_void;
    type CFRunLoopRef = *mut c_void;
    type CFStringRef = *const c_void;

    type CGEventTapCallBack = unsafe extern "C" fn(
        proxy: CGEventTapProxy,
        event_type: u32,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetOnlineDisplayList(
            max_displays: u32,
            online_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGSetDisplayTransferByFormula(
            display: u32,
            red_min: f32,
            red_max: f32,
            red_gamma: f32,
            green_min: f32,
            green_max: f32,
            green_gamma: f32,
            blue_min: f32,
            blue_max: f32,
            blue_gamma: f32,
        ) -> i32;
        fn CGDisplayRestoreColorSyncSettings();
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: CGEventTapCallBack,
            user_info: *mut c_void,
        ) -> CFMachPortRef;
        fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopCommonModes: CFStringRef;
        fn CFMachPortCreateRunLoopSource(
            allocator: *const c_void,
            port: CFMachPortRef,
            order: isize,
        ) -> CFRunLoopSourceRef;
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRun();
        fn CFRunLoopStop(rl: CFRunLoopRef);
        fn CFRelease(cf: *const c_void);
    }

    struct TapContext {
        own_pid: i64,
        tap_port: AtomicPtr<c_void>,
        run_loop: AtomicPtr<c_void>,
        stop_flag: AtomicBool,
        esc: std::sync::Mutex<TripleEscDetector>,
    }

    unsafe extern "C" fn event_tap_cb(
        _proxy: CGEventTapProxy,
        event_type: u32,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef {
        if user_info.is_null() {
            return event;
        }
        let ctx = unsafe { &*(user_info as *const TapContext) };

        if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT {
            let port = ctx.tap_port.load(Ordering::Acquire);
            if !port.is_null() && !ctx.stop_flag.load(Ordering::Relaxed) {
                unsafe { CGEventTapEnable(port, true) };
            }
            return event;
        }

        if ctx.stop_flag.load(Ordering::Relaxed) {
            return event;
        }

        // Allow events injected by our own process (remote controller input via enigo)
        let src_pid = unsafe { CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_UNIX_PROCESS_ID) };
        if src_pid == ctx.own_pid {
            return event;
        }

        // Emergency local unlock: 3 rapid physical Escape presses immediately restore display & input
        if event_type == K_CG_EVENT_KEY_DOWN {
            let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_EVENT_KEYBOARD_KEYCODE) };
            if keycode == MAC_KEYCODE_ESCAPE
                && let Ok(mut det) = ctx.esc.lock()
                && det.record_esc()
            {
                ctx.stop_flag.store(true, Ordering::Release);
                unsafe { CGDisplayRestoreColorSyncSettings() };
                let rl = ctx.run_loop.load(Ordering::Acquire);
                if !rl.is_null() {
                    unsafe { CFRunLoopStop(rl) };
                }
                return event;
            }
        }

        // Block physical local HID event
        ptr::null_mut()
    }

    pub struct PlatformPrivacyGuard {
        gamma_blanked: bool,
        tap_ctx: Option<Arc<TapContext>>,
        tap_thread: Option<JoinHandle<()>>,
    }

    impl PlatformPrivacyGuard {
        pub fn new() -> Self {
            Self {
                gamma_blanked: false,
                tap_ctx: None,
                tap_thread: None,
            }
        }

        pub fn apply(&mut self, blank_screen: bool, block_local_input: bool) -> Result<(), String> {
            if blank_screen && !self.gamma_blanked {
                self.blank_all_displays();
                self.gamma_blanked = true;
            } else if !blank_screen && self.gamma_blanked {
                unsafe { CGDisplayRestoreColorSyncSettings() };
                self.gamma_blanked = false;
            }

            if block_local_input && self.tap_thread.is_none() {
                self.start_input_block()?;
            } else if !block_local_input && self.tap_thread.is_some() {
                self.stop_input_block();
            }
            Ok(())
        }

        pub fn restore(&mut self) {
            self.stop_input_block();
            if self.gamma_blanked {
                unsafe { CGDisplayRestoreColorSyncSettings() };
                self.gamma_blanked = false;
            }
        }

        fn blank_all_displays(&self) {
            let mut displays = [0u32; 16];
            let mut count: u32 = 0;
            let err = unsafe {
                CGGetOnlineDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut count)
            };
            if err == 0 {
                for &id in &displays[..(count as usize).min(displays.len())] {
                    unsafe {
                        let _ = CGSetDisplayTransferByFormula(
                            id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0,
                        );
                    }
                }
            }
        }

        fn start_input_block(&mut self) -> Result<(), String> {
            let ctx = Arc::new(TapContext {
                own_pid: std::process::id() as i64,
                tap_port: AtomicPtr::new(ptr::null_mut()),
                run_loop: AtomicPtr::new(ptr::null_mut()),
                stop_flag: AtomicBool::new(false),
                esc: std::sync::Mutex::new(TripleEscDetector::default()),
            });

            let thread_ctx = ctx.clone();
            let handle = std::thread::Builder::new()
                .name("entangle-privacy-tap".into())
                .spawn(move || {
                    // Mouse move/down/up/drag/scroll + key down/up/flagsChanged
                    let mask: u64 = (1u64 << 1)
                        | (1u64 << 2)
                        | (1u64 << 3)
                        | (1u64 << 4)
                        | (1u64 << 5)
                        | (1u64 << 6)
                        | (1u64 << 7)
                        | (1u64 << 10)
                        | (1u64 << 11)
                        | (1u64 << 12)
                        | (1u64 << 22)
                        | (1u64 << 25)
                        | (1u64 << 26)
                        | (1u64 << 27);
                    let raw_ctx = Arc::as_ptr(&thread_ctx) as *mut c_void;
                    let port = unsafe {
                        CGEventTapCreate(
                            K_CG_HID_EVENT_TAP,
                            K_CG_HEAD_INSERT_EVENT_TAP,
                            K_CG_EVENT_TAP_OPTION_DEFAULT,
                            mask,
                            event_tap_cb,
                            raw_ctx,
                        )
                    };
                    if port.is_null() {
                        tracing::warn!("macOS privacy input block unavailable (check Accessibility permission)");
                        return;
                    }
                    thread_ctx.tap_port.store(port, Ordering::Release);
                    let source = unsafe { CFMachPortCreateRunLoopSource(ptr::null(), port, 0) };
                    if source.is_null() {
                        unsafe { CFRelease(port) };
                        return;
                    }
                    let rl = unsafe { CFRunLoopGetCurrent() };
                    thread_ctx.run_loop.store(rl, Ordering::Release);
                    unsafe {
                        CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                        CGEventTapEnable(port, true);
                        if !thread_ctx.stop_flag.load(Ordering::Acquire) {
                            CFRunLoopRun();
                        }
                        CGEventTapEnable(port, false);
                        CFRelease(source);
                        CFRelease(port);
                    }
                })
                .map_err(|e| format!("failed to start privacy input tap thread: {e}"))?;

            self.tap_ctx = Some(ctx);
            self.tap_thread = Some(handle);
            Ok(())
        }

        fn stop_input_block(&mut self) {
            if let Some(ctx) = self.tap_ctx.take() {
                ctx.stop_flag.store(true, Ordering::Release);
                let rl = ctx.run_loop.load(Ordering::Acquire);
                if !rl.is_null() {
                    unsafe { CFRunLoopStop(rl) };
                }
            }
            if let Some(handle) = self.tap_thread.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    use super::TripleEscDetector;

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;
    const BLACK_BRUSH: i32 = 4;
    const WM_QUIT: u32 = 0x0012;
    const WM_KEYDOWN: usize = 0x0100;
    const WH_KEYBOARD_LL: i32 = 13;
    const WH_MOUSE_LL: i32 = 14;
    const LLKHF_INJECTED: u32 = 0x0000_0010;
    const LLMHF_INJECTED: u32 = 0x0000_0001;
    const VK_ESCAPE: u32 = 0x1B;

    static PRIVACY_UNLOCK_REQUESTED: AtomicBool = AtomicBool::new(false);
    static PRIVACY_THREAD_ID: AtomicU32 = AtomicU32::new(0);
    static ESC_DETECTOR: Mutex<Option<TripleEscDetector>> = Mutex::new(None);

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
    struct KbdLlHookStruct {
        vk_code: u32,
        scan_code: u32,
        flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    struct MsLlHookStruct {
        pt_x: i32,
        pt_y: i32,
        mouse_data: u32,
        flags: u32,
        time: u32,
        dw_extra_info: usize,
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
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn SetWindowDisplayAffinity(hwnd: *mut c_void, dw_affinity: u32) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn GetMessageW(lp_msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
        fn PostThreadMessageW(id_thread: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn SetWindowsHookExW(
            id_hook: i32,
            lpfn: unsafe extern "system" fn(i32, usize, isize) -> isize,
            hmod: *mut c_void,
            dw_thread_id: u32,
        ) -> *mut c_void;
        fn UnhookWindowsHookEx(hhk: *mut c_void) -> i32;
        fn CallNextHookEx(hhk: *mut c_void, n_code: i32, w_param: usize, l_param: isize) -> isize;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetStockObject(i: i32) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    unsafe extern "system" fn curtain_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
    }

    unsafe extern "system" fn kb_hook_proc(code: i32, w_param: usize, l_param: isize) -> isize {
        if code >= 0 && l_param != 0 && !PRIVACY_UNLOCK_REQUESTED.load(Ordering::Relaxed) {
            let kb = unsafe { &*(l_param as *const KbdLlHookStruct) };
            // Allow remote injected keys
            if (kb.flags & LLKHF_INJECTED) != 0 {
                return unsafe { CallNextHookEx(ptr::null_mut(), code, w_param, l_param) };
            }
            // 3 rapid physical Escape presses unlock privacy mode immediately
            if w_param == WM_KEYDOWN && kb.vk_code == VK_ESCAPE {
                if let Ok(mut guard) = ESC_DETECTOR.lock() {
                    let det = guard.get_or_insert_with(TripleEscDetector::default);
                    if det.record_esc() {
                        PRIVACY_UNLOCK_REQUESTED.store(true, Ordering::Release);
                        let tid = PRIVACY_THREAD_ID.load(Ordering::Acquire);
                        if tid != 0 {
                            unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
                        }
                        return unsafe { CallNextHookEx(ptr::null_mut(), code, w_param, l_param) };
                    }
                }
            }
            return 1;
        }
        unsafe { CallNextHookEx(ptr::null_mut(), code, w_param, l_param) }
    }

    unsafe extern "system" fn mouse_hook_proc(code: i32, w_param: usize, l_param: isize) -> isize {
        if code >= 0 && l_param != 0 && !PRIVACY_UNLOCK_REQUESTED.load(Ordering::Relaxed) {
            let ms = unsafe { &*(l_param as *const MsLlHookStruct) };
            if (ms.flags & LLMHF_INJECTED) != 0 {
                return unsafe { CallNextHookEx(ptr::null_mut(), code, w_param, l_param) };
            }
            return 1;
        }
        unsafe { CallNextHookEx(ptr::null_mut(), code, w_param, l_param) }
    }

    pub struct PlatformPrivacyGuard {
        worker: Option<JoinHandle<()>>,
    }

    impl PlatformPrivacyGuard {
        pub fn new() -> Self {
            Self { worker: None }
        }

        pub fn apply(&mut self, blank_screen: bool, block_local_input: bool) -> Result<(), String> {
            self.restore();
            if !blank_screen && !block_local_input {
                return Ok(());
            }

            PRIVACY_UNLOCK_REQUESTED.store(false, Ordering::Release);
            if let Ok(mut guard) = ESC_DETECTOR.lock() {
                *guard = Some(TripleEscDetector::default());
            }

            let handle = std::thread::Builder::new()
                .name("entangle-win-privacy".into())
                .spawn(move || {
                    let tid = unsafe { GetCurrentThreadId() };
                    PRIVACY_THREAD_ID.store(tid, Ordering::Release);

                    let mut hwnd: *mut c_void = ptr::null_mut();
                    if blank_screen {
                        let class_name: Vec<u16> = "EntanglePrivacyCurtain\0".encode_utf16().collect();
                        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
                        let wc = WndClassW {
                            style: 0,
                            lpfn_wnd_proc: curtain_wnd_proc,
                            cb_cls_extra: 0,
                            cb_wnd_extra: 0,
                            h_instance: hinst,
                            h_icon: ptr::null_mut(),
                            h_cursor: ptr::null_mut(),
                            hbr_background: unsafe { GetStockObject(BLACK_BRUSH) },
                            lpsz_menu_name: ptr::null(),
                            lpsz_class_name: class_name.as_ptr(),
                        };
                        unsafe {
                            let _ = RegisterClassW(&wc);
                            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
                            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
                            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1920);
                            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1080);
                            hwnd = CreateWindowExW(
                                WS_EX_TOPMOST
                                    | WS_EX_TRANSPARENT
                                    | WS_EX_TOOLWINDOW
                                    | WS_EX_NOACTIVATE,
                                class_name.as_ptr(),
                                class_name.as_ptr(),
                                WS_POPUP | WS_VISIBLE,
                                x,
                                y,
                                w,
                                h,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                hinst,
                                ptr::null_mut(),
                            );
                            if !hwnd.is_null() {
                                // Critical: exclude black curtain from DXGI/WGC capture so controller still sees desktop!
                                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                            }
                        }
                    }

                    let mut kb_hook = ptr::null_mut();
                    let mut ms_hook = ptr::null_mut();
                    if block_local_input {
                        unsafe {
                            let hinst = GetModuleHandleW(ptr::null());
                            kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, kb_hook_proc, hinst, 0);
                            ms_hook = SetWindowsHookExW(WH_MOUSE_LL, mouse_hook_proc, hinst, 0);
                        }
                    }

                    let mut msg = Msg {
                        hwnd: ptr::null_mut(),
                        message: 0,
                        w_param: 0,
                        l_param: 0,
                        time: 0,
                        pt_x: 0,
                        pt_y: 0,
                    };
                    while !PRIVACY_UNLOCK_REQUESTED.load(Ordering::Acquire) {
                        let rc = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
                        if rc <= 0 {
                            break;
                        }
                        unsafe {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }

                    unsafe {
                        if !kb_hook.is_null() {
                            let _ = UnhookWindowsHookEx(kb_hook);
                        }
                        if !ms_hook.is_null() {
                            let _ = UnhookWindowsHookEx(ms_hook);
                        }
                        if !hwnd.is_null() {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    PRIVACY_THREAD_ID.store(0, Ordering::Release);
                })
                .map_err(|e| format!("start Windows privacy thread failed: {e}"))?;

            self.worker = Some(handle);
            Ok(())
        }

        pub fn restore(&mut self) {
            PRIVACY_UNLOCK_REQUESTED.store(true, Ordering::Release);
            let tid = PRIVACY_THREAD_ID.load(Ordering::Acquire);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, 0, 0);
                }
            }
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use x11rb::connection::Connection;
    use x11rb::protocol::randr::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    use super::TripleEscDetector;

    struct SavedCrtcGamma {
        crtc: randr::Crtc,
        red: Vec<u16>,
        green: Vec<u16>,
        blue: Vec<u16>,
    }

    pub struct PlatformPrivacyGuard {
        saved_gammas: Vec<SavedCrtcGamma>,
        stop_watcher: Option<Arc<AtomicBool>>,
        watcher_thread: Option<JoinHandle<()>>,
    }

    impl PlatformPrivacyGuard {
        pub fn new() -> Self {
            Self {
                saved_gammas: Vec::new(),
                stop_watcher: None,
                watcher_thread: None,
            }
        }

        fn is_wayland_session() -> bool {
            std::env::var("XDG_SESSION_TYPE")
                .map(|v| v.eq_ignore_ascii_case("wayland"))
                .unwrap_or(false)
                || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        }

        pub fn apply(&mut self, blank_screen: bool, block_local_input: bool) -> Result<(), String> {
            if !blank_screen && !block_local_input {
                self.restore();
                return Ok(());
            }

            if Self::is_wayland_session() {
                return Err(
                    "Wayland 桌面受协议安全模型限制，暂不支持第三方进程黑屏防窥或拦截本地键鼠"
                        .into(),
                );
            }

            if block_local_input {
                tracing::info!(
                    "Linux X11 privacy mode enables XRandR screen blanking; local physical input blocking is not enforced without elevated evdev grab"
                );
            }

            if blank_screen && self.saved_gammas.is_empty() {
                self.blank_x11_displays()?;
                self.start_triple_esc_watcher();
            } else if !blank_screen && !self.saved_gammas.is_empty() {
                self.restore();
            }
            Ok(())
        }

        pub fn restore(&mut self) {
            if let Some(flag) = self.stop_watcher.take() {
                flag.store(true, Ordering::Release);
            }
            if let Some(handle) = self.watcher_thread.take() {
                let _ = handle.join();
            }
            if !self.saved_gammas.is_empty() {
                if let Ok((conn, _)) = RustConnection::connect(None) {
                    for g in self.saved_gammas.drain(..) {
                        let _ = conn.randr_set_crtc_gamma(g.crtc, &g.red, &g.green, &g.blue);
                    }
                    let _ = conn.flush();
                } else {
                    self.saved_gammas.clear();
                }
            }
        }

        fn blank_x11_displays(&mut self) -> Result<(), String> {
            let (conn, screen_num) = RustConnection::connect(None)
                .map_err(|e| format!("无法连接 X11 服务器以启用隐私防窥: {e}"))?;
            let root = conn.setup().roots[screen_num].root;
            let resources = conn
                .randr_get_screen_resources_current(root)
                .map_err(|e| format!("XRandR 查询失败: {e}"))?
                .reply()
                .map_err(|e| format!("XRandR 响应失败: {e}"))?;

            let mut saved = Vec::new();
            for &crtc in &resources.crtcs {
                let Some(info) = conn
                    .randr_get_crtc_info(crtc, resources.config_timestamp)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if info.width == 0 || info.height == 0 || info.outputs.is_empty() {
                    continue;
                }
                let Some(size_reply) = conn
                    .randr_get_crtc_gamma_size(crtc)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if size_reply.size == 0 {
                    continue;
                }
                let Some(gamma) = conn
                    .randr_get_crtc_gamma(crtc)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                let zeros = vec![0u16; gamma.red.len()];
                if conn
                    .randr_set_crtc_gamma(crtc, &zeros, &zeros, &zeros)
                    .is_ok()
                {
                    saved.push(SavedCrtcGamma {
                        crtc,
                        red: gamma.red,
                        green: gamma.green,
                        blue: gamma.blue,
                    });
                }
            }
            let _ = conn.flush();
            if saved.is_empty() {
                return Err("当前 X11 显示输出不支持 XRandR Gamma 防窥黑屏".into());
            }
            self.saved_gammas = saved;
            Ok(())
        }

        fn start_triple_esc_watcher(&mut self) {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let snapshot: Vec<(randr::Crtc, Vec<u16>, Vec<u16>, Vec<u16>)> = self
                .saved_gammas
                .iter()
                .map(|g| (g.crtc, g.red.clone(), g.green.clone(), g.blue.clone()))
                .collect();

            let handle = std::thread::Builder::new()
                .name("entangle-x11-privacy-esc".into())
                .spawn(move || {
                    let Ok((conn, _)) = RustConnection::connect(None) else {
                        return;
                    };
                    // Standard X11 keycode for Escape is 9 (evdev 1 + 8).
                    const ESC_KEYCODE: usize = 9;
                    let mut was_down = false;
                    let mut det = TripleEscDetector::default();

                    while !stop_bg.load(Ordering::Acquire) {
                        if let Some(reply) = conn
                            .query_keymap()
                            .ok()
                            .and_then(|c| c.reply().ok())
                        {
                            let is_down = (reply.keys[ESC_KEYCODE / 8] & (1 << (ESC_KEYCODE % 8))) != 0;
                            if is_down && !was_down && det.record_esc() {
                                for (crtc, r, g, b) in &snapshot {
                                    let _ = conn.randr_set_crtc_gamma(*crtc, r, g, b);
                                }
                                let _ = conn.flush();
                                stop_bg.store(true, Ordering::Release);
                                break;
                            }
                            was_down = is_down;
                        }
                        std::thread::sleep(Duration::from_millis(30));
                    }
                })
                .ok();

            self.stop_watcher = Some(stop);
            self.watcher_thread = handle;
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    pub struct PlatformPrivacyGuard;

    impl PlatformPrivacyGuard {
        pub fn new() -> Self {
            Self
        }

        pub fn apply(&mut self, _blank_screen: bool, _block_local_input: bool) -> Result<(), String> {
            Ok(())
        }

        pub fn restore(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triple_esc_detector_triggers_only_within_window() {
        let mut det = TripleEscDetector::default();
        let t0 = Instant::now();
        assert!(!det.record_esc_at(t0));
        assert!(!det.record_esc_at(t0 + Duration::from_millis(200)));
        assert!(det.record_esc_at(t0 + Duration::from_millis(600)));

        let mut slow = TripleEscDetector::default();
        assert!(!slow.record_esc_at(t0));
        assert!(!slow.record_esc_at(t0 + Duration::from_millis(900)));
        assert!(!slow.record_esc_at(t0 + Duration::from_millis(1900)));
    }
}
