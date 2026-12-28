//! Windows Console Session Watcher (`WTS` / `SERVICE_CONTROL_SESSIONCHANGE`),
//! Session-0 -> Console Session `N` Worker Spawner (`CreateProcessAsUserW`), and
//! `winsta0\Winlogon` protected-desktop GDI capture & input support.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use entangle_media::{CapturedFrame, MediaError, NativeScreenCapturer, ScreenCapturer};
use entangle_proto::{ConsoleSessionPhase, DisplayInfo, OsKind, VideoCodecKind};
use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
use tokio::sync::{mpsc, oneshot, watch};
use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;

use crate::system_broker::{
    BoxFuture, ConsoleAttachDenied, ConsoleBackend, ConsoleDesktopBridge, ConsoleDesktopKind,
    ConsoleSnapshot, IpcDesktopBridge, run_console_worker,
};

/// Which Windows desktop a spawned console worker targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsWorkerDesktop {
    Default,
    Winlogon,
}

impl WindowsWorkerDesktop {
    pub const fn as_arg(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Winlogon => "winlogon",
        }
    }

    pub const fn lp_desktop(self) -> &'static str {
        match self {
            Self::Default => "winsta0\\Default",
            Self::Winlogon => "winsta0\\Winlogon",
        }
    }
}

/// Handle used by `windows.rs` SCM callback to push `SERVICE_CONTROL_SESSIONCHANGE` events.
#[derive(Clone)]
pub struct WindowsWtsNotifier {
    tx: mpsc::UnboundedSender<(u32, u32)>,
}

impl WindowsWtsNotifier {
    /// Notify the backend of a `SERVICE_CONTROL_SESSIONCHANGE` event `(event_type, session_id)`.
    pub fn notify_session_change(&self, event_type: u32, session_id: u32) {
        let _ = self.tx.send((event_type, session_id));
    }
}

/// Windows Session-0 console backend spawning isolated workers into active console session `N`.
pub struct WindowsConsoleBackend {
    service_exe: PathBuf,
    snapshot_rx: watch::Receiver<ConsoleSnapshot>,
    _watcher: tokio::task::JoinHandle<()>,
}

impl WindowsConsoleBackend {
    pub fn start(service_exe: PathBuf) -> (Self, WindowsWtsNotifier) {
        let initial = probe_windows_console_snapshot(None);
        let (snapshot_tx, snapshot_rx) = watch::channel(initial);
        let (wts_tx, mut wts_rx) = mpsc::unbounded_channel::<(u32, u32)>();

        let watcher = tokio::spawn(async move {
            let mut poll = tokio::time::interval(Duration::from_secs(1));
            loop {
                let hint = tokio::select! {
                    Some((ev, sid)) = wts_rx.recv() => {
                        tracing::info!(event_type = ev, session_id = sid, "Windows WTS console session event");
                        Some((ev, sid))
                    }
                    _ = poll.tick() => None,
                };
                let next = probe_windows_console_snapshot(hint);
                if *snapshot_tx.borrow() != next {
                    tracing::info!(?next, "Windows physical console snapshot updated");
                    let _ = snapshot_tx.send(next);
                }
            }
        });

        (
            Self {
                service_exe,
                snapshot_rx,
                _watcher: watcher,
            },
            WindowsWtsNotifier { tx: wts_tx },
        )
    }
}

impl ConsoleBackend for WindowsConsoleBackend {
    fn subscribe(&self) -> watch::Receiver<ConsoleSnapshot> {
        self.snapshot_rx.clone()
    }

    fn attach_desktop(
        &self,
        snapshot: &ConsoleSnapshot,
        controller_os: OsKind,
        allow_uac_desktop: bool,
    ) -> BoxFuture<'_, Result<Box<dyn ConsoleDesktopBridge>, ConsoleAttachDenied>> {
        let snapshot = snapshot.clone();
        let service_exe = self.service_exe.clone();
        Box::pin(async move {
            if snapshot.phase == ConsoleSessionPhase::NoActiveConsole
                || snapshot.phase == ConsoleSessionPhase::Transitioning
            {
                return Err(ConsoleAttachDenied {
                    detail: "正在等待 Windows 物理控制台会话就绪。".into(),
                });
            }
            if snapshot.phase == ConsoleSessionPhase::SecureDesktopUac && !allow_uac_desktop {
                return Err(ConsoleAttachDenied {
                    detail: "Windows 当前处于 UAC 安全桌面，已被管理员策略保护（可使用 policy uac enable 开启远程交互）。".into(),
                });
            }
            let Some(session_id) = snapshot.session_id else {
                return Err(ConsoleAttachDenied {
                    detail: "当前无活跃的 Windows 物理控制台会话。".into(),
                });
            };

            let desktop = match snapshot.phase {
                ConsoleSessionPhase::PreLogin
                | ConsoleSessionPhase::Locked
                | ConsoleSessionPhase::SecureDesktopUac => WindowsWorkerDesktop::Winlogon,
                ConsoleSessionPhase::Unlocked => WindowsWorkerDesktop::Default,
                _ => WindowsWorkerDesktop::Default,
            };

            let pipe_token = hex::encode(entangle_identity::generate_salt());
            let pipe_name = format!(r"\\.\pipe\EntangleSysWorker-{pipe_token}");

            let server = create_system_only_pipe(&pipe_name).map_err(|e| ConsoleAttachDenied {
                detail: format!("创建受保护本地管道失败：{e}"),
            })?;

            let child_guard =
                spawn_worker_in_session(&service_exe, session_id, &pipe_name, desktop).map_err(
                    |e| ConsoleAttachDenied {
                        detail: format!(
                            "无法在控制台会话 {session_id} ({}) 中拉起桌面代理：{e}",
                            desktop.lp_desktop()
                        ),
                    },
                )?;

            tokio::time::timeout(Duration::from_secs(5), server.connect())
                .await
                .map_err(|_| ConsoleAttachDenied {
                    detail: "等待 Windows 控制台桌面代理连接超时。".into(),
                })?
                .map_err(|e| ConsoleAttachDenied {
                    detail: format!("控制台桌面代理管道握手失败：{e}"),
                })?;

            let bridge = IpcDesktopBridge::connect(
                server,
                controller_os,
                VideoCodecKind::H264,
                Some(Box::new(child_guard)),
            )
            .await?;
            Ok(Box::new(bridge) as Box<dyn ConsoleDesktopBridge>)
        })
    }
}

/// Entrypoint for `entangle-service.exe worker --pipe <name> --desktop <default|winlogon>`.
pub async fn run_windows_worker(
    pipe_name: &str,
    desktop: WindowsWorkerDesktop,
) -> Result<(), String> {
    let stream = ClientOptions::new()
        .open(pipe_name)
        .map_err(|e| format!("failed to open daemon pipe {pipe_name}: {e}"))?;

    let (capturer, desktop_kind, switch_rx): (
        Arc<dyn ScreenCapturer>,
        ConsoleDesktopKind,
        Option<oneshot::Receiver<String>>,
    ) = match desktop {
        WindowsWorkerDesktop::Winlogon => {
            attach_current_thread_to_input_desktop();
            (
                Arc::new(WinlogonGdiCapturer),
                ConsoleDesktopKind::WinlogonSecure,
                None,
            )
        }
        WindowsWorkerDesktop::Default => {
            let (tx, rx) = oneshot::channel();
            std::thread::Builder::new()
                .name("entangle-uac-watch".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(250));
                        if let Some(name) = active_input_desktop_name()
                            && !name.eq_ignore_ascii_case("Default")
                        {
                            let _ = tx.send(name);
                            break;
                        }
                    }
                })
                .ok();
            (
                Arc::new(NativeScreenCapturer::new()),
                ConsoleDesktopKind::UserDesktop,
                Some(rx),
            )
        }
    };

    run_console_worker(stream, capturer, true, desktop_kind, false, switch_rx).await
}

// ============================================================================
// Windows WTS Session Probing, SYSTEM-Only Named Pipe, CreateProcessAsUserW,
// and Winlogon GDI Capture
// ============================================================================

const WTS_CONSOLE_DISCONNECT: u32 = 0x2;
const WTS_SESSION_LOGOFF: u32 = 0x6;
const WTS_SESSION_LOCK: u32 = 0x7;
const WTS_SESSION_UNLOCK: u32 = 0x8;
const WTS_USER_NAME: u32 = 5;
const WTS_SESSION_INFO_EX: u32 = 25;
const WTS_SESSIONSTATE_LOCK: i32 = 0;
const WTS_SESSIONSTATE_UNLOCK: i32 = 1;

const TOKEN_ALL_ACCESS: u32 = 0x000F_01FF;
const TOKEN_SESSION_ID: u32 = 12;
const SECURITY_IMPERSONATION: u32 = 2;
const TOKEN_PRIMARY: u32 = 1;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
const SDDL_REVISION_1: u32 = 1;
const UOI_NAME: u32 = 2;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const DESKTOP_WRITEOBJECTS: u32 = 0x0080;
const DESKTOP_SWITCHDESKTOP: u32 = 0x0100;
const GENERIC_ALL: u32 = 0x1000_0000;
const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;
const SRCCOPY: u32 = 0x00CC_0020;
const BI_RGB: u32 = 0;
const DIB_RGB_COLORS: u32 = 0;

#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: i32,
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: *mut c_void,
    h_std_output: *mut c_void,
    h_std_error: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    h_process: *mut c_void,
    h_thread: *mut c_void,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[repr(C)]
struct WtsInfoExW {
    level: u32,
    data: WtsInfoExLevel1W,
}

#[repr(C)]
struct WtsInfoExLevel1W {
    session_id: u32,
    session_state: u32,
    session_flags: i32,
    win_station_name: [u16; 33],
    user_name: [u16; 21],
    domain_name: [u16; 18],
    logon_time: i64,
    connect_time: i64,
    disconnect_time: i64,
    last_input_time: i64,
    current_time: i64,
    incoming_bytes: u32,
    outgoing_bytes: u32,
    incoming_frames: u32,
    outgoing_frames: u32,
    incoming_compressed_bytes: u32,
    outgoing_compressed_bytes: u32,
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

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSQuerySessionInformationW(
        h_server: *mut c_void,
        session_id: u32,
        wts_info_class: u32,
        pp_buffer: *mut *mut c_void,
        p_bytes_returned: *mut u32,
    ) -> i32;
    fn WTSFreeMemory(p_memory: *mut c_void);
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(
        process_handle: *mut c_void,
        desired_access: u32,
        token_handle: *mut *mut c_void,
    ) -> i32;
    fn DuplicateTokenEx(
        h_existing_token: *mut c_void,
        dw_desired_access: u32,
        lp_token_attributes: *const c_void,
        impersonation_level: u32,
        token_type: u32,
        ph_new_token: *mut *mut c_void,
    ) -> i32;
    fn SetTokenInformation(
        token_handle: *mut c_void,
        token_information_class: u32,
        token_information: *const c_void,
        token_information_length: u32,
    ) -> i32;
    fn CreateProcessAsUserW(
        h_token: *mut c_void,
        lp_application_name: *const u16,
        lp_command_line: *mut u16,
        lp_process_attributes: *const c_void,
        lp_thread_attributes: *const c_void,
        b_inherit_handles: i32,
        dw_creation_flags: u32,
        lp_environment: *const c_void,
        lp_current_directory: *const u16,
        lp_startup_info: *const StartupInfoW,
        lp_process_information: *mut ProcessInformation,
    ) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn TerminateProcess(h_process: *mut c_void, u_exit_code: u32) -> i32;
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenInputDesktop(dw_flags: u32, f_inherit: i32, dw_desired_access: u32) -> *mut c_void;
    fn SetThreadDesktop(h_desktop: *mut c_void) -> i32;
    fn CloseDesktop(h_desktop: *mut c_void) -> i32;
    fn GetUserObjectInformationW(
        h_obj: *mut c_void,
        n_index: u32,
        pv_info: *mut c_void,
        n_length: u32,
        lpn_length_needed: *mut u32,
    ) -> i32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn GetDC(hwnd: *mut c_void) -> *mut c_void;
    fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateCompatibleBitmap(hdc: *mut c_void, cx: i32, cy: i32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
    fn DeleteObject(ho: *mut c_void) -> i32;
    fn BitBlt(
        hdc: *mut c_void,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdc_src: *mut c_void,
        x1: i32,
        y1: i32,
        rop: u32,
    ) -> i32;
    fn GetDIBits(
        hdc: *mut c_void,
        hbm: *mut c_void,
        start: u32,
        c_lines: u32,
        lpv_bits: *mut c_void,
        lpbmi: *mut BitmapInfo,
        usage: u32,
    ) -> i32;
}

fn probe_windows_console_snapshot(hint: Option<(u32, u32)>) -> ConsoleSnapshot {
    let sid = unsafe { WTSGetActiveConsoleSessionId() };
    if sid == u32::MAX {
        return ConsoleSnapshot::no_console();
    }

    if let Some((ev, ev_sid)) = hint
        && ev_sid == sid
    {
        match ev {
            WTS_CONSOLE_DISCONNECT => return ConsoleSnapshot::no_console(),
            WTS_SESSION_LOGOFF => {
                return ConsoleSnapshot {
                    session_id: Some(sid),
                    phase: ConsoleSessionPhase::PreLogin,
                    desktop_name: Some("Winlogon".into()),
                    user_uid: None,
                };
            }
            WTS_SESSION_LOCK => {
                return ConsoleSnapshot {
                    session_id: Some(sid),
                    phase: ConsoleSessionPhase::Locked,
                    desktop_name: Some("Winlogon".into()),
                    user_uid: Some(sid),
                };
            }
            WTS_SESSION_UNLOCK => {
                return ConsoleSnapshot {
                    session_id: Some(sid),
                    phase: ConsoleSessionPhase::Unlocked,
                    desktop_name: Some("Default".into()),
                    user_uid: Some(sid),
                };
            }
            _ => {}
        }
    }

    let user = query_wts_username(sid);
    if user.as_deref().is_none_or(str::is_empty) {
        return ConsoleSnapshot {
            session_id: Some(sid),
            phase: ConsoleSessionPhase::PreLogin,
            desktop_name: Some("Winlogon".into()),
            user_uid: None,
        };
    }

    let locked = query_wts_is_locked(sid).unwrap_or(false);
    if locked {
        ConsoleSnapshot {
            session_id: Some(sid),
            phase: ConsoleSessionPhase::Locked,
            desktop_name: Some("Winlogon".into()),
            user_uid: Some(sid),
        }
    } else {
        ConsoleSnapshot {
            session_id: Some(sid),
            phase: ConsoleSessionPhase::Unlocked,
            desktop_name: Some("Default".into()),
            user_uid: Some(sid),
        }
    }
}

fn query_wts_username(session_id: u32) -> Option<String> {
    let mut ptr_buf: *mut c_void = ptr::null_mut();
    let mut bytes: u32 = 0;
    let ok = unsafe {
        WTSQuerySessionInformationW(
            ptr::null_mut(),
            session_id,
            WTS_USER_NAME,
            &mut ptr_buf,
            &mut bytes,
        )
    };
    if ok == 0 || ptr_buf.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr_buf.cast::<u16>(), (bytes / 2) as usize) };
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let name = String::from_utf16_lossy(&slice[..end]);
    unsafe { WTSFreeMemory(ptr_buf) };
    Some(name)
}

fn query_wts_is_locked(session_id: u32) -> Option<bool> {
    let mut ptr_buf: *mut c_void = ptr::null_mut();
    let mut bytes: u32 = 0;
    let ok = unsafe {
        WTSQuerySessionInformationW(
            ptr::null_mut(),
            session_id,
            WTS_SESSION_INFO_EX,
            &mut ptr_buf,
            &mut bytes,
        )
    };
    if ok == 0 || ptr_buf.is_null() || (bytes as usize) < size_of::<WtsInfoExW>() {
        if !ptr_buf.is_null() {
            unsafe { WTSFreeMemory(ptr_buf) };
        }
        return None;
    }
    let info = unsafe { &*(ptr_buf.cast::<WtsInfoExW>()) };
    let flags = info.data.session_flags;
    unsafe { WTSFreeMemory(ptr_buf) };
    match flags {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

fn create_system_only_pipe(
    pipe_name: &str,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let sddl: Vec<u16> = "D:(A;;GA;;;SY)\0".encode_utf16().collect();
    let mut sd: *mut c_void = ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let mut sa = SecurityAttributes {
        n_length: size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd,
        b_inherit_handle: 0,
    };
    let result = unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(pipe_name, (&mut sa as *mut SecurityAttributes).cast())
    };
    unsafe {
        LocalFree(sd);
    }
    result
}

struct ProcessGuard(*mut c_void);

unsafe impl Send for ProcessGuard {}
unsafe impl Sync for ProcessGuard {}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = TerminateProcess(self.0, 0);
                let _ = CloseHandle(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

fn spawn_worker_in_session(
    service_exe: &PathBuf,
    session_id: u32,
    pipe_name: &str,
    desktop: WindowsWorkerDesktop,
) -> Result<ProcessGuard, String> {
    let mut own_token: *mut c_void = ptr::null_mut();
    let mut dup_token: *mut c_void = ptr::null_mut();
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own_token) == 0 {
            return Err(format!("OpenProcessToken failed: {}", std::io::Error::last_os_error()));
        }
        if DuplicateTokenEx(
            own_token,
            TOKEN_ALL_ACCESS,
            ptr::null(),
            SECURITY_IMPERSONATION,
            TOKEN_PRIMARY,
            &mut dup_token,
        ) == 0
        {
            let err = std::io::Error::last_os_error();
            CloseHandle(own_token);
            return Err(format!("DuplicateTokenEx failed: {err}"));
        }
        CloseHandle(own_token);

        if SetTokenInformation(
            dup_token,
            TOKEN_SESSION_ID,
            (&session_id as *const u32).cast(),
            size_of::<u32>() as u32,
        ) == 0
        {
            let err = std::io::Error::last_os_error();
            CloseHandle(dup_token);
            return Err(format!(
                "SetTokenInformation(TokenSessionId={session_id}) failed: {err} (requires LocalSystem)"
            ));
        }

        let mut desktop_w: Vec<u16> = desktop.lp_desktop().encode_utf16().chain([0]).collect();
        let cmd_str = format!(
            "\"{}\" worker --pipe \"{}\" --desktop {}",
            service_exe.display(),
            pipe_name,
            desktop.as_arg()
        );
        let mut cmd_w: Vec<u16> = cmd_str.encode_utf16().chain([0]).collect();
        let app_w: Vec<u16> = service_exe
            .to_string_lossy()
            .encode_utf16()
            .chain([0])
            .collect();

        let si = StartupInfoW {
            cb: size_of::<StartupInfoW>() as u32,
            lp_reserved: ptr::null_mut(),
            lp_desktop: desktop_w.as_mut_ptr(),
            lp_title: ptr::null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: 0,
            w_show_window: 0,
            cb_reserved2: 0,
            lp_reserved2: ptr::null_mut(),
            h_std_input: ptr::null_mut(),
            h_std_output: ptr::null_mut(),
            h_std_error: ptr::null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: ptr::null_mut(),
            h_thread: ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };

        let ok = CreateProcessAsUserW(
            dup_token,
            app_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            ptr::null(),
            ptr::null(),
            &si,
            &mut pi,
        );
        CloseHandle(dup_token);
        if ok == 0 {
            return Err(format!("CreateProcessAsUserW failed: {}", std::io::Error::last_os_error()));
        }
        if !pi.h_thread.is_null() {
            CloseHandle(pi.h_thread);
        }
        Ok(ProcessGuard(pi.h_process))
    }
}

fn attach_current_thread_to_input_desktop() {
    unsafe {
        let hdesk = OpenInputDesktop(
            0,
            0,
            DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS | DESKTOP_SWITCHDESKTOP | GENERIC_ALL,
        );
        if !hdesk.is_null() {
            let _ = SetThreadDesktop(hdesk);
            let _ = CloseDesktop(hdesk);
        }
    }
}

fn active_input_desktop_name() -> Option<String> {
    unsafe {
        let hdesk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if hdesk.is_null() {
            return None;
        }
        let mut buf = [0u16; 128];
        let mut needed: u32 = 0;
        let ok = GetUserObjectInformationW(
            hdesk,
            UOI_NAME,
            buf.as_mut_ptr().cast(),
            (buf.len() * 2) as u32,
            &mut needed,
        );
        let _ = CloseDesktop(hdesk);
        if ok == 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

/// GDI `BitBlt` capturer for Windows `winsta0\Winlogon` (LogonUI / Lock Screen / UAC),
/// where DXGI Desktop Duplication is unavailable.
struct WinlogonGdiCapturer;

impl ScreenCapturer for WinlogonGdiCapturer {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError> {
        let (x, y, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(640) as u32,
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(480) as u32,
            )
        };
        Ok(vec![DisplayInfo {
            id: 1,
            name: "Windows Console (Winlogon)".into(),
            is_primary: true,
            origin_x: x,
            origin_y: y,
            width: w,
            height: h,
            scale_factor: 1.0,
        }])
    }

    fn capture_frame(&self, display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError> {
        attach_current_thread_to_input_desktop();
        let (x, y, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(640),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(480),
            )
        };
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        unsafe {
            let screen_dc = GetDC(ptr::null_mut());
            if screen_dc.is_null() {
                return Err(MediaError::Capture("GetDC(NULL) failed on Winlogon desktop".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, w, h);
            let old = SelectObject(mem_dc, bmp);
            let blt_ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY);
            let mut bmi = BitmapInfo {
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
            let bits_ok = if blt_ok != 0 {
                GetDIBits(
                    mem_dc,
                    bmp,
                    0,
                    h as u32,
                    rgba.as_mut_ptr().cast(),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };
            SelectObject(mem_dc, old);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            if bits_ok == 0 {
                return Err(MediaError::Capture("Winlogon GDI BitBlt/GetDIBits failed".into()));
            }
        }
        // Convert BGRA -> RGBA in place
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        Ok(CapturedFrame {
            display_id,
            width: w as u32,
            height: h as u32,
            pts_us,
            rgba,
        })
    }
}
