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
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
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
    Resize(PtySize),
    Shutdown,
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

    let (cols, rows, requested_shell, requested_cwd) = open_msg;
    let pty_size = clamp_pty_size(cols, rows);
    let cwd_path = resolve_cwd(requested_cwd.as_deref());
    let cwd_display = cwd_path.to_string_lossy().into_owned();
    let (shell_program, shell_name, login_flag) = resolve_shell(requested_shell.as_deref());

    let pty_system = native_pty_system();
    let pair = match pty_system.openpty(pty_size) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error(format!("创建系统 PTY 失败: {e}")),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
    };

    let mut cmd = CommandBuilder::new(&shell_program);
    if login_flag {
        cmd.arg("-l");
    }
    cmd.cwd(&cwd_path);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    #[cfg(unix)]
    if std::env::var_os("LANG").is_none_or(|v| v.is_empty()) {
        cmd.env("LANG", "en_US.UTF-8");
    }

    let child = match pair.slave.spawn_command(cmd) {
        Ok(child) => child,
        Err(e) => {
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error(format!("启动终端进程 ({shell_program}) 失败: {e}")),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
    };
    // Drop the slave handle in the parent immediately so master reads observe EOF when the shell exits.
    drop(pair.slave);

    let reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(e) => {
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error(format!("绑定 PTY 输出流失败: {e}")),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
    };

    let writer = match pair.master.take_writer() {
        Ok(w) => w,
        Err(e) => {
            let _ = write_framed(
                &mut send,
                &TerminalHostMessage::Error(format!("绑定 PTY 输入流失败: {e}")),
                MAX_TERMINAL_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            return;
        }
    };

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

    let term_running = Arc::new(AtomicBool::new(true));
    let child_handle = Arc::new(parking_lot::Mutex::new(child));

    // Dedicated blocking writer + resize + shutdown owner (holds `pair.master` & `writer`).
    let (pty_cmd_tx, pty_cmd_rx) = std::sync::mpsc::sync_channel::<PtyControlCmd>(256);
    let ctrl_child = child_handle.clone();
    let master = pair.master;
    let pty_ctrl_thread = tokio::task::spawn_blocking(move || {
        let mut writer = writer;
        let master = master;
        while let Ok(cmd) = pty_cmd_rx.recv() {
            match cmd {
                PtyControlCmd::Input(bytes) => {
                    if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
                PtyControlCmd::Resize(size) => {
                    let _ = master.resize(size);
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
                Ok(Some(status)) => Some(status.exit_code() as i32),
                Ok(None) if !read_running.load(Ordering::Relaxed) => None,
                _ => guard.wait().ok().map(|s| s.exit_code() as i32),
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
                    guard.try_wait().ok().flatten().map(|s| s.exit_code() as i32)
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
                        let _ = pty_cmd_tx.try_send(PtyControlCmd::Resize(clamp_pty_size(cols, rows)));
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

fn clamp_pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.clamp(4, 200),
        cols: cols.clamp(10, 500),
        pixel_width: 0,
        pixel_height: 0,
    }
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
            if command_in_path(candidate) {
                let name = candidate.trim_end_matches(".exe").to_string();
                return (candidate.to_string(), name, false);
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
fn command_in_path(binary: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(binary).is_file())
}
