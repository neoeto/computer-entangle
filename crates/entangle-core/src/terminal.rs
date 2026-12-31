//! Cross-platform PTY host service and client stream handle over `BiStreamKind::Terminal`.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use entangle_proto::{
    BiStreamKind, MAX_TERMINAL_FRAME_BYTES, TerminalClientMessage, TerminalHostMessage,
    read_framed, write_framed,
};
use entangle_transport::TransportSession;
use quinn::{RecvStream, SendStream};
use tokio::sync::mpsc;

use crate::CoreError;

/// Maximum concurrent remote terminal PTY instances allowed within a single host session.
pub const MAX_CONCURRENT_TERMINALS: usize = 8;

/// Events delivered asynchronously from an open remote PTY stream to the controller UI.
#[derive(Debug, Clone)]
pub enum TerminalEvent {
    Ready { shell_name: String, cwd: String },
    Output(Vec<u8>),
    Exited { exit_code: Option<i32> },
    Error(String),
    Closed,
}

/// Controller-side handle for writing stdin bytes, resizing, or closing a remote PTY stream.
#[derive(Clone)]
pub struct TerminalStreamHandle {
    tx: mpsc::Sender<TerminalClientMessage>,
    alive: Arc<AtomicBool>,
}

impl TerminalStreamHandle {
    pub fn send_input(&self, data: Vec<u8>) {
        if !data.is_empty() && self.alive.load(Ordering::Relaxed) {
            let _ = self.tx.try_send(TerminalClientMessage::Input(data));
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if self.alive.load(Ordering::Relaxed) {
            let _ = self.tx.try_send(TerminalClientMessage::Resize {
                cols: cols.clamp(10, 500),
                rows: rows.clamp(4, 200),
            });
        }
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::Relaxed);
        let _ = self.tx.try_send(TerminalClientMessage::Close);
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }
}

/// Open a new remote PTY over a dedicated `BiStreamKind::Terminal` QUIC bidirectional stream.
pub async fn open_terminal_stream(
    session: &TransportSession,
    cols: u16,
    rows: u16,
    shell: Option<String>,
    cwd: Option<String>,
) -> Result<(TerminalStreamHandle, mpsc::UnboundedReceiver<TerminalEvent>), CoreError> {
    let (mut send, mut recv) = session.open_bi_stream(BiStreamKind::Terminal).await?;

    write_framed(
        &mut send,
        &TerminalClientMessage::Open {
            cols: cols.clamp(10, 500),
            rows: rows.clamp(4, 200),
            shell,
            cwd,
        },
        MAX_TERMINAL_FRAME_BYTES,
    )
    .await?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<TerminalClientMessage>(256);
    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<TerminalEvent>();
    let alive = Arc::new(AtomicBool::new(true));

    let write_alive = alive.clone();
    tokio::spawn(async move {
        while let Some(msg) = cmd_rx.recv().await {
            let is_close = matches!(msg, TerminalClientMessage::Close);
            if write_framed(&mut send, &msg, MAX_TERMINAL_FRAME_BYTES)
                .await
                .is_err()
            {
                break;
            }
            if is_close {
                break;
            }
        }
        write_alive.store(false, Ordering::Relaxed);
        let _ = send.finish();
    });

    let read_alive = alive.clone();
    tokio::spawn(async move {
        loop {
            match read_framed::<_, TerminalHostMessage>(&mut recv, MAX_TERMINAL_FRAME_BYTES).await {
                Ok(TerminalHostMessage::Ready { shell_name, cwd }) => {
                    if ev_tx.send(TerminalEvent::Ready { shell_name, cwd }).is_err() {
                        break;
                    }
                }
                Ok(TerminalHostMessage::Output(bytes)) => {
                    if ev_tx.send(TerminalEvent::Output(bytes)).is_err() {
                        break;
                    }
                }
                Ok(TerminalHostMessage::Exited { exit_code }) => {
                    let _ = ev_tx.send(TerminalEvent::Exited { exit_code });
                    break;
                }
                Ok(TerminalHostMessage::Error(reason)) => {
                    let _ = ev_tx.send(TerminalEvent::Error(reason));
                    break;
                }
                Err(_) => break,
            }
        }
        read_alive.store(false, Ordering::Relaxed);
        let _ = ev_tx.send(TerminalEvent::Closed);
    });

    Ok((
        TerminalStreamHandle {
            tx: cmd_tx,
            alive,
        },
        ev_rx,
    ))
}

struct ActiveTerminalGuard(Arc<AtomicUsize>);

impl Drop for ActiveTerminalGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

enum PtyControlCmd {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Shutdown,
}

trait PtyMasterControl: Send {
    fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()>;
}

trait PtyChildControl: Send {
    fn try_wait(&mut self) -> std::io::Result<Option<i32>>;
    fn wait(&mut self) -> std::io::Result<i32>;
    fn kill(&mut self) -> std::io::Result<()>;
}

struct SpawnedPty {
    master: Box<dyn PtyMasterControl>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn PtyChildControl>,
}

/// Host handler for a single incoming `BiStreamKind::Terminal` QUIC bidirectional stream.
pub async fn serve_terminal_stream(
    mut send: SendStream,
    mut recv: RecvStream,
    session_running: Arc<AtomicBool>,
    allow_terminal: bool,
    active_terminals: Arc<AtomicUsize>,
) {
    if !allow_terminal {
        let _ = write_framed(
            &mut send,
            &TerminalHostMessage::Error("被控端已在设置中禁用远程终端".into()),
            MAX_TERMINAL_FRAME_BYTES,
        )
        .await;
        let _ = send.finish();
        return;
    }

    let prev = active_terminals.fetch_add(1, Ordering::AcqRel);
    let _slot_guard = ActiveTerminalGuard(active_terminals);
    if prev >= MAX_CONCURRENT_TERMINALS {
        let _ = write_framed(
            &mut send,
            &TerminalHostMessage::Error(format!(
                "同时打开的远程终端数量已达上限 ({MAX_CONCURRENT_TERMINALS})"
            )),
            MAX_TERMINAL_FRAME_BYTES,
        )
        .await;
        let _ = send.finish();
        return;
    }

    let open_msg = match tokio::time::timeout(
        Duration::from_secs(10),
        read_framed::<_, TerminalClientMessage>(&mut recv, MAX_TERMINAL_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(TerminalClientMessage::Open {
            cols,
            rows,
            shell,
            cwd,
        })) => (cols, rows, shell, cwd),
        Ok(Ok(_)) => {
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error("无效的终端初始化消息".into()),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
        Ok(Err(_)) | Err(_) => {
            let _ = send.finish();
            return;
        }
    };

    let (raw_cols, raw_rows, requested_shell, requested_cwd) = open_msg;
    let cols = raw_cols.clamp(10, 500);
    let rows = raw_rows.clamp(4, 200);
    let cwd_path = resolve_cwd(requested_cwd.as_deref());
    let cwd_display = cwd_path.to_string_lossy().into_owned();
    let (shell_program, shell_name, login_flag) = resolve_shell(requested_shell.as_deref());

    // Offload blocking OS PTY creation & process spawn from Tokio async worker threads.
    let spawn_shell = shell_program.clone();
    let spawn_cwd = cwd_path.clone();
    let spawned = match tokio::task::spawn_blocking(move || {
        spawn_platform_pty(&spawn_shell, login_flag, &spawn_cwd, cols, rows)
    })
    .await
    {
        Ok(Ok(pty)) => pty,
        Ok(Err(err_msg)) => {
            tracing::warn!(shell = %shell_program, error = %err_msg, "failed to open remote PTY");
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error(err_msg),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
        Err(join_err) => {
            tracing::warn!(error = %join_err, "PTY spawn task panicked or was cancelled");
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error(format!("启动终端任务异常: {join_err}")),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
    };

    tracing::info!(
        shell = %shell_name,
        cwd = %cwd_display,
        cols,
        rows,
        "remote terminal PTY ready"
    );

    if write_framed(
        &mut send,
        &TerminalHostMessage::Ready {
            shell_name,
            cwd: cwd_display,
        },
        MAX_TERMINAL_FRAME_BYTES,
    )
    .await
    .is_err()
    {
        return;
    }

    let SpawnedPty {
        master,
        reader,
        writer,
        child,
    } = spawned;

    let term_running = Arc::new(AtomicBool::new(true));
    let child_handle = Arc::new(parking_lot::Mutex::new(child));

    // Dedicated blocking writer + resize + shutdown owner (holds `master` & `writer`).
    let (pty_cmd_tx, pty_cmd_rx) = std::sync::mpsc::sync_channel::<PtyControlCmd>(256);
    let ctrl_child = child_handle.clone();
    let pty_ctrl_thread = tokio::task::spawn_blocking(move || {
        let mut writer = writer;
        let mut master = master;
        while let Ok(cmd) = pty_cmd_rx.recv() {
            match cmd {
                PtyControlCmd::Input(bytes) => {
                    if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
                PtyControlCmd::Resize { cols, rows } => {
                    let _ = master.resize(cols, rows);
                }
                PtyControlCmd::Shutdown => break,
            }
        }
        let mut child_guard = ctrl_child.lock();
        let _ = child_guard.kill();
        drop(child_guard);
        drop(writer);
        drop(master);
    });

    // Dedicated blocking PTY stdout reader -> async QUIC sender channel.
    let (out_tx, mut out_rx) = mpsc::channel::<TerminalHostMessage>(128);
    let exited_sent = Arc::new(AtomicBool::new(false));
    let read_running = term_running.clone();
    let read_child = child_handle.clone();
    let read_out_tx = out_tx.clone();
    let read_exited_sent = exited_sent.clone();
    let pty_read_thread = tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if read_out_tx
                        .blocking_send(TerminalHostMessage::Output(buf[..n].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let exit_code = {
            let mut guard = read_child.lock();
            match guard.try_wait() {
                Ok(Some(code)) => Some(code),
                Ok(None) if !read_running.load(Ordering::Relaxed) => None,
                _ => guard.wait().ok(),
            }
        };
        if !read_exited_sent.swap(true, Ordering::AcqRel) {
            let _ = read_out_tx.blocking_send(TerminalHostMessage::Exited { exit_code });
        }
        read_running.store(false, Ordering::Relaxed);
    });

    // Async QUIC outbound writer task.
    let out_running = term_running.clone();
    let quic_writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let is_exit = matches!(msg, TerminalHostMessage::Exited { .. });
            if write_framed(&mut send, &msg, MAX_TERMINAL_FRAME_BYTES)
                .await
                .is_err()
            {
                break;
            }
            if is_exit {
                break;
            }
        }
        out_running.store(false, Ordering::Relaxed);
        let _ = send.finish();
    });

    // Async QUIC inbound reader loop (also polls child exit so shells with lingering background
    // helpers holding the slave PTY fd still report `Exited` promptly).
    let mut tick = tokio::time::interval(Duration::from_millis(150));
    loop {
        if !session_running.load(Ordering::Relaxed) || !term_running.load(Ordering::Relaxed) {
            break;
        }
        tokio::select! {
            _ = tick.tick() => {
                let maybe_exit = {
                    let mut guard = child_handle.lock();
                    guard.try_wait().ok().flatten()
                };
                if let Some(code) = maybe_exit {
                    // Brief grace window so any final stdout bytes flush before `Exited`.
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    if !exited_sent.swap(true, Ordering::AcqRel) {
                        let _ = out_tx.send(TerminalHostMessage::Exited { exit_code: Some(code) }).await;
                    }
                    break;
                }
            }
            res = read_framed::<_, TerminalClientMessage>(&mut recv, MAX_TERMINAL_FRAME_BYTES) => {
                match res {
                    Ok(TerminalClientMessage::Input(bytes)) => {
                        if pty_cmd_tx.send(PtyControlCmd::Input(bytes)).is_err() {
                            break;
                        }
                    }
                    Ok(TerminalClientMessage::Resize { cols, rows }) => {
                        let _ = pty_cmd_tx.try_send(PtyControlCmd::Resize {
                            cols: cols.clamp(10, 500),
                            rows: rows.clamp(4, 200),
                        });
                    }
                    Ok(TerminalClientMessage::Close) | Ok(TerminalClientMessage::Open { .. }) | Err(_) => {
                        break;
                    }
                }
            }
        }
    }

    term_running.store(false, Ordering::Relaxed);
    drop(out_tx);
    let _ = pty_cmd_tx.send(PtyControlCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_millis(400), pty_ctrl_thread).await;
    let _ = tokio::time::timeout(Duration::from_millis(400), quic_writer_task).await;
    let _ = tokio::time::timeout(Duration::from_millis(200), pty_read_thread).await;
}

// ============================================================================
// Unix PTY backend (`portable-pty`)
// ============================================================================

#[cfg(unix)]
fn spawn_platform_pty(
    shell_program: &str,
    login_flag: bool,
    cwd_path: &std::path::Path,
    cols: u16,
    rows: u16,
) -> Result<SpawnedPty, String> {
    use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

    struct UnixMaster(Box<dyn MasterPty + Send>);
    impl PtyMasterControl for UnixMaster {
        fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()> {
            self.0
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(std::io::Error::other)
        }
    }

    struct UnixChild(Box<dyn Child + Send + Sync>);
    impl PtyChildControl for UnixChild {
        fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
            Ok(self.0.try_wait()?.map(|s| s.exit_code() as i32))
        }
        fn wait(&mut self) -> std::io::Result<i32> {
            Ok(self.0.wait()?.exit_code() as i32)
        }
        fn kill(&mut self) -> std::io::Result<()> {
            self.0.kill()
        }
    }

    let pty_size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(pty_size)
        .map_err(|e| format!("创建系统 PTY 失败: {e}"))?;

    let mut cmd = CommandBuilder::new(shell_program);
    if login_flag {
        cmd.arg("-l");
    }
    cmd.cwd(cwd_path);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if std::env::var_os("LANG").is_none_or(|v| v.is_empty()) {
        cmd.env("LANG", "en_US.UTF-8");
    }

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("启动终端进程 ({shell_program}) 失败: {e}"))?;
    // Drop the slave handle in the parent immediately so master reads observe EOF when the shell exits.
    drop(pair.slave);

    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("绑定 PTY 输出流失败: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("绑定 PTY 输入流失败: {e}"))?;

    Ok(SpawnedPty {
        master: Box::new(UnixMaster(pair.master)),
        reader,
        writer,
        child: Box::new(UnixChild(child)),
    })
}

// ============================================================================
// Windows Native ConPTY backend (`CreatePseudoConsole` with `dwFlags = 0`)
//
// Avoids `portable-pty 0.9`'s hardcoded `PSEUDOCONSOLE_INHERIT_CURSOR` (which
// blocks ConPTY & `ResizePseudoConsole` waiting for a DSR `\x1b[6n` reply)
// and `PSEUDOCONSOLE_WIN32_INPUT_MODE` (which diverges from VT100 input).
// ============================================================================

#[cfg(windows)]
fn spawn_platform_pty(
    shell_program: &str,
    _login_flag: bool,
    cwd_path: &std::path::Path,
    cols: u16,
    rows: u16,
) -> Result<SpawnedPty, String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, S_OK, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Console::{
        COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
        TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    struct OwnedWinHandle(HANDLE);
    unsafe impl Send for OwnedWinHandle {}

    impl OwnedWinHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }

        fn into_raw(mut self) -> HANDLE {
            let h = self.0;
            self.0 = ptr::null_mut();
            h
        }
    }

    impl Drop for OwnedWinHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    struct WinPseudoConsole(HPCON);
    unsafe impl Send for WinPseudoConsole {}

    impl Drop for WinPseudoConsole {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    ClosePseudoConsole(self.0);
                }
                self.0 = 0;
            }
        }
    }

    impl PtyMasterControl for WinPseudoConsole {
        fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()> {
            let hr = unsafe {
                ResizePseudoConsole(
                    self.0,
                    COORD {
                        X: cols as i16,
                        Y: rows as i16,
                    },
                )
            };
            if hr == S_OK {
                Ok(())
            } else {
                Err(std::io::Error::other(format!(
                    "ResizePseudoConsole failed: HRESULT 0x{:08X}",
                    hr as u32
                )))
            }
        }
    }

    struct WinChildProcess(OwnedWinHandle);

    impl PtyChildControl for WinChildProcess {
        fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(self.0.raw(), &mut exit_code) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if exit_code == STILL_ACTIVE as u32 {
                Ok(None)
            } else {
                Ok(Some(exit_code as i32))
            }
        }

        fn wait(&mut self) -> std::io::Result<i32> {
            if let Some(code) = self.try_wait()? {
                return Ok(code);
            }
            unsafe {
                WaitForSingleObject(self.0.raw(), INFINITE);
            }
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(self.0.raw(), &mut exit_code) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(exit_code as i32)
        }

        fn kill(&mut self) -> std::io::Result<()> {
            let ok = unsafe { TerminateProcess(self.0.raw(), 1) };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                // Process may have already exited naturally.
                if matches!(self.try_wait(), Ok(Some(_))) {
                    return Ok(());
                }
                return Err(err);
            }
            Ok(())
        }
    }

    struct AttrListGuard {
        _storage: Vec<usize>,
        ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
    }

    impl AttrListGuard {
        fn new_with_conpty(hpcon: HPCON) -> Result<Self, String> {
            let mut bytes_required: usize = 0;
            unsafe {
                InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes_required);
            }
            if bytes_required == 0 {
                return Err(format!(
                    "InitializeProcThreadAttributeList 失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let word_len = bytes_required.div_ceil(std::mem::size_of::<usize>());
            let mut storage = vec![0usize; word_len];
            let attr_ptr = storage.as_mut_ptr().cast::<c_void>();
            let init_ok = unsafe {
                InitializeProcThreadAttributeList(attr_ptr, 1, 0, &mut bytes_required)
            };
            if init_ok == 0 {
                return Err(format!(
                    "InitializeProcThreadAttributeList 失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let guard = Self {
                _storage: storage,
                ptr: attr_ptr,
            };
            let update_ok = unsafe {
                UpdateProcThreadAttribute(
                    guard.ptr,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    hpcon as *const c_void,
                    std::mem::size_of::<HPCON>(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            if update_ok == 0 {
                return Err(format!(
                    "UpdateProcThreadAttribute(PSEUDOCONSOLE) 失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(guard)
        }
    }

    impl Drop for AttrListGuard {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.ptr);
            }
        }
    }

    // 1. Create non-inheritable anonymous pipes for ConPTY stdin & stdout.
    let (mut pty_in_read_raw, mut pty_in_write_raw): (HANDLE, HANDLE) =
        (ptr::null_mut(), ptr::null_mut());
    if unsafe { CreatePipe(&mut pty_in_read_raw, &mut pty_in_write_raw, ptr::null(), 0) } == 0 {
        return Err(format!(
            "创建 ConPTY 输入管道失败: {}",
            std::io::Error::last_os_error()
        ));
    }
    let pty_in_read = OwnedWinHandle(pty_in_read_raw);
    let pty_in_write = OwnedWinHandle(pty_in_write_raw);

    let (mut pty_out_read_raw, mut pty_out_write_raw): (HANDLE, HANDLE) =
        (ptr::null_mut(), ptr::null_mut());
    if unsafe { CreatePipe(&mut pty_out_read_raw, &mut pty_out_write_raw, ptr::null(), 0) } == 0 {
        return Err(format!(
            "创建 ConPTY 输出管道失败: {}",
            std::io::Error::last_os_error()
        ));
    }
    let pty_out_read = OwnedWinHandle(pty_out_read_raw);
    let pty_out_write = OwnedWinHandle(pty_out_write_raw);

    // 2. Create Pseudo Console with dwFlags = 0 (clean VT100 mode, no blocking DSR cursor-inherit).
    let mut hpcon: HPCON = 0;
    let hr = unsafe {
        CreatePseudoConsole(
            COORD {
                X: cols as i16,
                Y: rows as i16,
            },
            pty_in_read.raw(),
            pty_out_write.raw(),
            0,
            &mut hpcon,
        )
    };
    if hr != S_OK || hpcon == 0 {
        return Err(format!(
            "创建 Windows ConPTY 失败 (HRESULT 0x{:08X}，需 Windows 10 1809 及以上版本)",
            hr as u32
        ));
    }
    let conpty = WinPseudoConsole(hpcon);

    // Close our copies of the ConPTY-side pipe endpoints immediately so `pty_out_read`
    // cleanly observes EOF when the pseudo console closes.
    drop(pty_in_read);
    drop(pty_out_write);

    // 3. Spawn the requested shell attached to ConPTY via STARTUPINFOEXW.
    let attr_list = AttrListGuard::new_with_conpty(conpty.0)?;
    let mut si: STARTUPINFOEXW = STARTUPINFOEXW::default();
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
    si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
    si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
    si.lpAttributeList = attr_list.ptr;

    let mut cmdline = build_windows_command_line(shell_program);
    let env_block = build_windows_env_block(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
    );
    let cwd_wide: Option<Vec<u16>> = cwd_path.is_dir().then(|| {
        cwd_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    });

    let mut pi: PROCESS_INFORMATION = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessW(
            ptr::null(),
            cmdline.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr().cast::<c_void>(),
            cwd_wide.as_ref().map_or(ptr::null(), Vec::as_ptr),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if created == 0 {
        return Err(format!(
            "启动终端进程 ({shell_program}) 失败: {}",
            std::io::Error::last_os_error()
        ));
    }

    let _main_thread = OwnedWinHandle(pi.hThread);
    let proc_handle = OwnedWinHandle(pi.hProcess);

    let reader = unsafe { std::fs::File::from_raw_handle(pty_out_read.into_raw()) };
    let writer = unsafe { std::fs::File::from_raw_handle(pty_in_write.into_raw()) };

    Ok(SpawnedPty {
        master: Box::new(conpty),
        reader: Box::new(reader),
        writer: Box::new(writer),
        child: Box::new(WinChildProcess(proc_handle)),
    })
}

/// Format a Windows command line (UTF-16 NUL-terminated) with standard `ArgvQuote` quoting.
#[cfg_attr(not(windows), allow(dead_code))]
fn build_windows_command_line(program: &str) -> Vec<u16> {
    let mut out = String::new();
    let needs_quotes = program.is_empty()
        || program
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"'));
    if !needs_quotes {
        out.push_str(program);
    } else {
        out.push('"');
        let mut backslashes = 0usize;
        for ch in program.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..(backslashes * 2 + 1) {
                        out.push('\\');
                    }
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
    }
    out.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Build a case-insensitively sorted UTF-16 double-NUL-terminated environment block
/// for `CreateProcessW(..., CREATE_UNICODE_ENVIRONMENT, ...)`.
#[cfg_attr(not(windows), allow(dead_code))]
fn build_windows_env_block<I>(base_vars: I) -> Vec<u16>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut entries: std::collections::BTreeMap<String, (String, String)> =
        std::collections::BTreeMap::new();
    for (k, v) in base_vars {
        if k.is_empty() || k.contains('\0') || v.contains('\0') {
            continue;
        }
        entries.insert(k.to_ascii_uppercase(), (k, v));
    }
    entries.insert("TERM".into(), ("TERM".into(), "xterm-256color".into()));
    entries.insert("COLORTERM".into(), ("COLORTERM".into(), "truecolor".into()));

    let mut block = Vec::with_capacity(2048);
    for (k, v) in entries.into_values() {
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn resolve_cwd(requested: Option<&str>) -> PathBuf {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(raw);
        if candidate.is_dir() {
            return candidate;
        }
    }
    entangle_files::default_home_dir()
}

fn resolve_shell(requested: Option<&str>) -> (String, String, bool) {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let name = shell_basename(raw);
        return (raw.to_string(), name, false);
    }

    #[cfg(unix)]
    {
        if let Ok(env_shell) = std::env::var("SHELL")
            && !env_shell.trim().is_empty()
            && std::path::Path::new(&env_shell).exists()
        {
            let name = shell_basename(&env_shell);
            let login = matches!(name.as_str(), "zsh" | "bash" | "fish");
            return (env_shell, name, login);
        }
        for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
            if std::path::Path::new(candidate).exists() {
                let name = shell_basename(candidate);
                let login = matches!(name.as_str(), "zsh" | "bash");
                return (candidate.to_string(), name, login);
            }
        }
        ("/bin/sh".to_string(), "sh".to_string(), false)
    }

    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe"] {
            if let Some(full) = find_in_path(candidate) {
                let name = candidate.trim_end_matches(".exe").to_string();
                return (full, name, false);
            }
        }
        if let Ok(comspec) = std::env::var("COMSPEC")
            && !comspec.trim().is_empty()
        {
            let name = shell_basename(&comspec);
            return (comspec, name, false);
        }
        ("cmd.exe".to_string(), "cmd".to_string(), false)
    }
}

fn shell_basename(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.trim_end_matches(".exe").to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "shell".to_string())
}

#[cfg(windows)]
fn find_in_path(binary: &str) -> Option<String> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(binary))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_command_line_quoting_handles_spaces_and_plain_paths() {
        let plain = String::from_utf16(&build_windows_command_line("powershell.exe")).unwrap();
        assert_eq!(plain, "powershell.exe\0");

        let spaced = String::from_utf16(&build_windows_command_line(
            r"C:\Program Files\PowerShell\7\pwsh.exe",
        ))
        .unwrap();
        assert_eq!(spaced, "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\"\0");
    }

    #[test]
    fn windows_env_block_sorts_case_insensitively_and_overrides_term() {
        let block = build_windows_env_block(vec![
            ("Path".into(), r"C:\Windows\System32".into()),
            ("term".into(), "dumb".into()),
            ("APPDATA".into(), r"C:\Users\dev\AppData\Roaming".into()),
        ]);
        // Must end with double NUL terminator
        assert!(block.ends_with(&[0, 0]));
        let decoded = String::from_utf16(&block[..block.len() - 2]).unwrap();
        let vars: Vec<&str> = decoded.split('\0').collect();
        assert_eq!(
            vars,
            vec![
                r"APPDATA=C:\Users\dev\AppData\Roaming",
                "COLORTERM=truecolor",
                r"Path=C:\Windows\System32",
                "TERM=xterm-256color",
            ]
        );
    }
}
