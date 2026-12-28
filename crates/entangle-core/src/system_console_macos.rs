//! macOS Console Session Watcher & Authenticated Unix Domain Socket Broker.
//!
//! Architecture:
//! - Root `LaunchDaemon` (`entangle-service run`) monitors physical console transitions via
//!   `SystemConfiguration` (`SCDynamicStoreCopyConsoleUser`) + `CoreGraphics`
//!   (`CGSessionCopyCurrentDictionary`) and listens on `/var/run/entangle-service/broker.sock`.
//! - `LaunchAgent` (`Aqua` and `LoginWindow`) connects to the socket, authenticates via
//!   `LOCAL_PEERCRED` + `LOCAL_PEERPID` + `proc_pidpath` (must match the installed service binary),
//!   and stays completely idle until the daemon sends `BrokerToWorker::Start`.
//! - On lock, logoff, or fast user switch, the daemon immediately drops the active bridge so the
//!   previous user's desktop stream and input stop with zero cross-user leakage.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use entangle_media::{NativeScreenCapturer, ScreenCapturer};
use entangle_proto::{ConsoleSessionPhase, OsKind, VideoCodecKind, read_framed, write_framed};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

use crate::system_broker::{
    BoxFuture, ConsoleAttachDenied, ConsoleBackend, ConsoleDesktopBridge, ConsoleDesktopKind,
    ConsoleSnapshot, IpcDesktopBridge, MAX_BROKER_FRAME_BYTES, run_console_worker,
};

pub const MACOS_BROKER_SOCKET_DIR: &str = "/var/run/entangle-service";
pub const MACOS_BROKER_SOCKET_PATH: &str = "/var/run/entangle-service/broker.sock";

/// Which macOS launchd session domain an agent instance runs inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MacAgentSession {
    Aqua,
    LoginWindow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgentRegistration {
    session: MacAgentSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AgentSlotKey {
    session: MacAgentSession,
    uid: u32,
}

/// Authenticated macOS console backend owned by the root `LaunchDaemon`.
pub struct MacOsConsoleBackend {
    snapshot_rx: watch::Receiver<ConsoleSnapshot>,
    agents: Arc<Mutex<HashMap<AgentSlotKey, UnixStream>>>,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl MacOsConsoleBackend {
    pub fn start(expected_binary: PathBuf) -> Self {
        let initial = probe_macos_console_snapshot();
        let (snapshot_tx, snapshot_rx) = watch::channel(initial);
        let agents: Arc<Mutex<HashMap<AgentSlotKey, UnixStream>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let watcher_task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(400));
            loop {
                tick.tick().await;
                let next = probe_macos_console_snapshot();
                if *snapshot_tx.borrow() != next {
                    tracing::info!(?next, "macOS physical console session changed");
                    let _ = snapshot_tx.send(next);
                }
            }
        });

        let broker_agents = agents.clone();
        let broker_task = tokio::spawn(async move {
            run_broker_listener(
                PathBuf::from(MACOS_BROKER_SOCKET_PATH),
                expected_binary,
                broker_agents,
            )
            .await;
        });

        Self {
            snapshot_rx,
            agents,
            _tasks: vec![watcher_task, broker_task],
        }
    }
}

impl ConsoleBackend for MacOsConsoleBackend {
    fn subscribe(&self) -> watch::Receiver<ConsoleSnapshot> {
        self.snapshot_rx.clone()
    }

    fn attach_desktop(
        &self,
        snapshot: &ConsoleSnapshot,
        controller_os: OsKind,
        _allow_uac_desktop: bool,
    ) -> BoxFuture<'_, Result<Box<dyn ConsoleDesktopBridge>, ConsoleAttachDenied>> {
        let snapshot = snapshot.clone();
        let agents = self.agents.clone();
        Box::pin(async move {
            match snapshot.phase {
                ConsoleSessionPhase::NoActiveConsole | ConsoleSessionPhase::Transitioning => {
                    Err(ConsoleAttachDenied {
                        detail: "正在等待 macOS 物理控制台会话就绪。".into(),
                    })
                }
                ConsoleSessionPhase::Locked => Err(ConsoleAttachDenied {
                    detail: "macOS 屏幕已锁定（受系统安全保护）；在本机完成解锁后将自动恢复同一桌面的串流。".into(),
                }),
                ConsoleSessionPhase::PreLogin => {
                    let stream = agents.lock().remove(&AgentSlotKey {
                        session: MacAgentSession::LoginWindow,
                        uid: 0,
                    });
                    let Some(stream) = stream else {
                        return Err(ConsoleAttachDenied {
                            detail: "macOS 当前处于登录界面（FileVault 启动解锁与受保护登录界面由系统处理），完成本机登录后将自动恢复桌面串流。".into(),
                        });
                    };
                    let bridge = IpcDesktopBridge::connect(
                        stream,
                        controller_os,
                        VideoCodecKind::H264,
                        None,
                    )
                    .await?;
                    Ok(Box::new(bridge) as Box<dyn ConsoleDesktopBridge>)
                }
                ConsoleSessionPhase::Unlocked | ConsoleSessionPhase::SecureDesktopUac => {
                    let Some(uid) = snapshot.user_uid else {
                        return Err(ConsoleAttachDenied {
                            detail: "未识别当前活跃的 macOS 控制台用户。".into(),
                        });
                    };
                    // Wait briefly for the Aqua LaunchAgent to register right after login
                    let mut stream_opt = None;
                    for _ in 0..15 {
                        if let Some(s) = agents.lock().remove(&AgentSlotKey {
                            session: MacAgentSession::Aqua,
                            uid,
                        }) {
                            stream_opt = Some(s);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    let Some(stream) = stream_opt else {
                        return Err(ConsoleAttachDenied {
                            detail: "已检测到 macOS 控制台登录，正在等待 Aqua 桌面代理连接（请确认已通过安装脚本加载 LaunchAgent 并授予屏幕录制/辅助功能权限）。".into(),
                        });
                    };
                    let bridge = IpcDesktopBridge::connect(
                        stream,
                        controller_os,
                        VideoCodecKind::H264,
                        None,
                    )
                    .await?;
                    Ok(Box::new(bridge) as Box<dyn ConsoleDesktopBridge>)
                }
            }
        })
    }
}

async fn run_broker_listener(
    socket_path: PathBuf,
    expected_binary: PathBuf,
    agents: Arc<Mutex<HashMap<AgentSlotKey, UnixStream>>>,
) {
    if let Some(parent) = socket_path.parent() {
        let _ = std::fs::create_dir_all(parent);
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755));
    }
    let _ = std::fs::remove_file(&socket_path);

    let listener = match UnixListener::bind(&socket_path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(%e, path = %socket_path.display(), "failed to bind macOS console broker socket");
            return;
        }
    };
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o666));
    let canonical_expected = std::fs::canonicalize(&expected_binary).unwrap_or(expected_binary);

    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Some((peer_uid, peer_pid)) = inspect_unix_peer(&stream) else {
            tracing::warn!("rejected macOS broker connection: peer credentials unavailable");
            continue;
        };
        if !verify_peer_binary_path(peer_pid, &canonical_expected) {
            tracing::warn!(
                peer_uid,
                peer_pid,
                "rejected macOS broker connection from unexpected executable"
            );
            continue;
        }

        let reg: AgentRegistration = match tokio::time::timeout(
            Duration::from_secs(3),
            read_framed(&mut stream, 4096),
        )
        .await
        {
            Ok(Ok(r)) => r,
            _ => continue,
        };
        if reg.session == MacAgentSession::LoginWindow && peer_uid != 0 {
            tracing::warn!(peer_uid, "rejected non-root LoginWindow agent registration");
            continue;
        }

        tracing::info!(
            session = ?reg.session,
            uid = peer_uid,
            pid = peer_pid,
            "macOS console agent registered with daemon broker"
        );
        agents.lock().insert(
            AgentSlotKey {
                session: reg.session,
                uid: peer_uid,
            },
            stream,
        );
    }
}

/// Entrypoint for `entangle-service agent --session aqua|loginwindow` launched by `launchd`.
/// Stays completely idle (0% CPU/GPU) until the root daemon starts a remote support session.
pub async fn run_macos_agent(session: MacAgentSession, stop: impl std::future::Future<Output = ()>) {
    tokio::pin!(stop);
    let capturer: Arc<dyn ScreenCapturer> = Arc::new(NativeScreenCapturer::new());
    let desktop_kind = match session {
        MacAgentSession::Aqua => ConsoleDesktopKind::UserDesktop,
        MacAgentSession::LoginWindow => ConsoleDesktopKind::LoginWindow,
    };

    loop {
        let connect_fut = UnixStream::connect(MACOS_BROKER_SOCKET_PATH);
        let stream = tokio::select! {
            () = &mut stop => break,
            res = connect_fut => match res {
                Ok(s) => s,
                Err(_) => {
                    tokio::select! {
                        () = &mut stop => break,
                        () = tokio::time::sleep(Duration::from_secs(1)) => continue,
                    }
                }
            }
        };

        let mut stream = stream;
        if write_framed(&mut stream, &AgentRegistration { session }, MAX_BROKER_FRAME_BYTES)
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        }

        let worker = run_console_worker(
            stream,
            capturer.clone(),
            true,
            desktop_kind,
            session == MacAgentSession::LoginWindow,
            None,
        );
        tokio::select! {
            () = &mut stop => break,
            res = worker => {
                if let Err(e) = res {
                    tracing::debug!(%e, ?session, "macOS console agent cycle ended");
                }
            }
        }
        // Small backoff before re-registering for the next session
        tokio::select! {
            () = &mut stop => break,
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
}

// ============================================================================
// macOS CoreFoundation / SystemConfiguration / CoreGraphics Console Probing
// ============================================================================

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFAllocatorRef = *const c_void;
type SCDynamicStoreRef = *const c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const SOL_LOCAL: c_int = 0;
const LOCAL_PEERPID: c_int = 0x002;
const LOCAL_PEERCRED: c_int = 0x001;
const PROC_PIDPATHINFO_MAXSIZE: u32 = 4096;

#[repr(C)]
struct Xucred {
    cr_version: u32,
    cr_uid: u32,
    cr_ngroups: i16,
    cr_groups: [u32; 16],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFBooleanGetValue(boolean: CFBooleanRef) -> bool;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFBooleanGetTypeID() -> usize;
}

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCopyConsoleUser(
        store: SCDynamicStoreRef,
        uid: *mut u32,
        gid: *mut u32,
    ) -> CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

unsafe extern "C" {
    fn getsockopt(
        socket: c_int,
        level: c_int,
        option_name: c_int,
        option_value: *mut c_void,
        option_len: *mut u32,
    ) -> c_int;
    fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
}

pub fn probe_macos_console_snapshot() -> ConsoleSnapshot {
    let mut uid: u32 = 0;
    let mut gid: u32 = 0;
    let user_name = unsafe {
        let cf_user = SCDynamicStoreCopyConsoleUser(ptr::null(), &mut uid, &mut gid);
        if cf_user.is_null() {
            None
        } else {
            let mut buf = [0i8; 256];
            let ok = CFStringGetCString(
                cf_user,
                buf.as_mut_ptr(),
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            );
            CFRelease(cf_user);
            if ok {
                CStr::from_ptr(buf.as_ptr()).to_str().ok().map(str::to_owned)
            } else {
                None
            }
        }
    };

    let (screen_locked, on_console, login_done) = probe_cg_session_flags();

    match user_name.as_deref() {
        None | Some("") | Some("loginwindow") => ConsoleSnapshot {
            session_id: Some(0),
            phase: ConsoleSessionPhase::PreLogin,
            desktop_name: Some("LoginWindow".into()),
            user_uid: None,
        },
        Some(_) => {
            if !on_console {
                ConsoleSnapshot {
                    session_id: Some(uid),
                    phase: ConsoleSessionPhase::NoActiveConsole,
                    desktop_name: None,
                    user_uid: Some(uid),
                }
            } else if screen_locked || !login_done {
                ConsoleSnapshot {
                    session_id: Some(uid),
                    phase: ConsoleSessionPhase::Locked,
                    desktop_name: Some("ScreenLock".into()),
                    user_uid: Some(uid),
                }
            } else {
                ConsoleSnapshot {
                    session_id: Some(uid),
                    phase: ConsoleSessionPhase::Unlocked,
                    desktop_name: Some("Aqua".into()),
                    user_uid: Some(uid),
                }
            }
        }
    }
}

fn probe_cg_session_flags() -> (bool, bool, bool) {
    unsafe {
        let dict = CGSessionCopyCurrentDictionary();
        if dict.is_null() {
            // Root LaunchDaemon may not have a CGSession dict before Aqua login; assume on-console
            return (false, true, true);
        }
        let locked = dict_bool(dict, "CGSSessionScreenIsLocked").unwrap_or(false);
        let on_console = dict_bool(dict, "kCGSessionOnConsoleKey").unwrap_or(true);
        let login_done = dict_bool(dict, "kCGSessionLoginDoneKey").unwrap_or(true);
        CFRelease(dict);
        (locked, on_console, login_done)
    }
}

unsafe fn dict_bool(dict: CFDictionaryRef, key: &str) -> Option<bool> {
    let c_key = CString::new(key).ok()?;
    let cf_key = unsafe { CFStringCreateWithCString(ptr::null(), c_key.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    if cf_key.is_null() {
        return None;
    }
    let val = unsafe { CFDictionaryGetValue(dict, cf_key) };
    unsafe { CFRelease(cf_key) };
    if val.is_null() {
        return None;
    }
    let is_bool = unsafe { CFGetTypeID(val) == CFBooleanGetTypeID() };
    is_bool.then(|| unsafe { CFBooleanGetValue(val) })
}

fn inspect_unix_peer(stream: &UnixStream) -> Option<(u32, i32)> {
    let fd = stream.as_raw_fd();
    let mut cred = Xucred {
        cr_version: 0,
        cr_uid: 0,
        cr_ngroups: 0,
        cr_groups: [0; 16],
    };
    let mut cred_len = size_of::<Xucred>() as u32;
    let rc1 = unsafe {
        getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERCRED,
            (&mut cred as *mut Xucred).cast(),
            &mut cred_len,
        )
    };
    let mut pid: c_int = 0;
    let mut pid_len = size_of::<c_int>() as u32;
    let rc2 = unsafe {
        getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut pid as *mut c_int).cast(),
            &mut pid_len,
        )
    };
    if rc1 == 0 && rc2 == 0 && pid > 0 {
        Some((cred.cr_uid, pid))
    } else {
        None
    }
}

fn verify_peer_binary_path(pid: i32, expected_canonical: &Path) -> bool {
    let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), PROC_PIDPATHINFO_MAXSIZE) };
    if len <= 0 {
        return false;
    }
    let Ok(path_str) = std::str::from_utf8(&buf[..len as usize]) else {
        return false;
    };
    let actual = std::fs::canonicalize(path_str).unwrap_or_else(|_| PathBuf::from(path_str));
    actual == expected_canonical
}
