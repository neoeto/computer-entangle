//! Unified Linux Wayland RemoteDesktop backend (`xdg-desktop-portal` + `PipeWire`):
//! - Shares a SINGLE `org.freedesktop.portal.RemoteDesktop` + `ScreenCast` D-Bus session
//!   between screen capture and input injection (mandatory on GNOME / KDE Wayland).
//! - Persists `restore_token` (`persist_mode = 2`) into `AppConfig` so subsequent connections
//!   skip the system consent popup.
//! - Streams desktop frames over PipeWire (`pipewire 0.10`) using the portal's `OpenPipeWireRemote`
//!   file descriptor, and injects pointer/keyboard/scroll/Unicode-IME events via the same session.

use std::sync::Arc;

use entangle_input::{InputInjector, NativeInputInjector};
use entangle_media::{NativeScreenCapturer, ScreenCapturer};
use entangle_proto::{CanonicalKey, DisplayInfo, MouseButton, OsKind};

use crate::host::SharedHostState;

/// Map `CanonicalKey` to standard Linux `input-event-codes.h` evdev keycodes
/// (used by `org.freedesktop.portal.RemoteDesktop.NotifyKeyboardKeycode` and libei/EIS).
pub fn canonical_key_to_linux_evdev(key: CanonicalKey) -> Option<i32> {
    let code = match key {
        CanonicalKey::Escape => 1,
        CanonicalKey::Digit1 => 2,
        CanonicalKey::Digit2 => 3,
        CanonicalKey::Digit3 => 4,
        CanonicalKey::Digit4 => 5,
        CanonicalKey::Digit5 => 6,
        CanonicalKey::Digit6 => 7,
        CanonicalKey::Digit7 => 8,
        CanonicalKey::Digit8 => 9,
        CanonicalKey::Digit9 => 10,
        CanonicalKey::Digit0 => 11,
        CanonicalKey::Minus => 12,
        CanonicalKey::Equal => 13,
        CanonicalKey::Backspace => 14,
        CanonicalKey::Tab => 15,
        CanonicalKey::KeyQ => 16,
        CanonicalKey::KeyW => 17,
        CanonicalKey::KeyE => 18,
        CanonicalKey::KeyR => 19,
        CanonicalKey::KeyT => 20,
        CanonicalKey::KeyY => 21,
        CanonicalKey::KeyU => 22,
        CanonicalKey::KeyI => 23,
        CanonicalKey::KeyO => 24,
        CanonicalKey::KeyP => 25,
        CanonicalKey::BracketLeft => 26,
        CanonicalKey::BracketRight => 27,
        CanonicalKey::Enter => 28,
        CanonicalKey::ControlLeft => 29,
        CanonicalKey::KeyA => 30,
        CanonicalKey::KeyS => 31,
        CanonicalKey::KeyD => 32,
        CanonicalKey::KeyF => 33,
        CanonicalKey::KeyG => 34,
        CanonicalKey::KeyH => 35,
        CanonicalKey::KeyJ => 36,
        CanonicalKey::KeyK => 37,
        CanonicalKey::KeyL => 38,
        CanonicalKey::Semicolon => 39,
        CanonicalKey::Quote => 40,
        CanonicalKey::Backquote => 41,
        CanonicalKey::ShiftLeft => 42,
        CanonicalKey::Backslash => 43,
        CanonicalKey::KeyZ => 44,
        CanonicalKey::KeyX => 45,
        CanonicalKey::KeyC => 46,
        CanonicalKey::KeyV => 47,
        CanonicalKey::KeyB => 48,
        CanonicalKey::KeyN => 49,
        CanonicalKey::KeyM => 50,
        CanonicalKey::Comma => 51,
        CanonicalKey::Period => 52,
        CanonicalKey::Slash => 53,
        CanonicalKey::ShiftRight => 54,
        CanonicalKey::AltLeft => 56,
        CanonicalKey::Space => 57,
        CanonicalKey::CapsLock => 58,
        CanonicalKey::F1 => 59,
        CanonicalKey::F2 => 60,
        CanonicalKey::F3 => 61,
        CanonicalKey::F4 => 62,
        CanonicalKey::F5 => 63,
        CanonicalKey::F6 => 64,
        CanonicalKey::F7 => 65,
        CanonicalKey::F8 => 66,
        CanonicalKey::F9 => 67,
        CanonicalKey::F10 => 68,
        CanonicalKey::F11 => 87,
        CanonicalKey::F12 => 88,
        CanonicalKey::ControlRight => 97,
        CanonicalKey::AltRight => 100,
        CanonicalKey::Home => 102,
        CanonicalKey::ArrowUp => 103,
        CanonicalKey::PageUp => 104,
        CanonicalKey::ArrowLeft => 105,
        CanonicalKey::ArrowRight => 106,
        CanonicalKey::End => 107,
        CanonicalKey::ArrowDown => 108,
        CanonicalKey::PageDown => 109,
        CanonicalKey::Insert => 110,
        CanonicalKey::Delete => 111,
        CanonicalKey::MetaLeft => 125,
        CanonicalKey::MetaRight => 126,
    };
    Some(code)
}

/// Convert a Unicode character into an XKB keysym suitable for `NotifyKeyboardKeysym`.
pub fn char_to_xkb_unicode_keysym(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => 0xff0d, // XK_Return
        '\t' => 0xff09,        // XK_Tab
        '\x08' => 0xff08,      // XK_BackSpace
        c if (0x20..=0x7e).contains(&(c as u32)) => c as i32,
        c => (0x0100_0000 | (c as u32)) as i32,
    }
}

/// Map `MouseButton` to standard Linux evdev button code (`BTN_LEFT`..`BTN_EXTRA`).
pub fn mouse_button_to_linux_evdev(button: MouseButton) -> i32 {
    match button {
        MouseButton::Left => 0x110,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
        MouseButton::Back => 0x113,
        MouseButton::Forward => 0x114,
    }
}

/// Map normalized `[0.0, 1.0]` pointer coordinates into Portal stream-space coordinates.
pub fn map_wayland_stream_coords(display: &DisplayInfo, nx: f32, ny: f32) -> (f64, f64) {
    let cx = nx.clamp(0.0, 1.0) as f64;
    let cy = ny.clamp(0.0, 1.0) as f64;
    (cx * (display.width.max(1) as f64), cy * (display.height.max(1) as f64))
}

/// Select the default host `ScreenCapturer` for the current platform and display server.
pub(crate) fn default_host_capturer(state: Arc<SharedHostState>) -> Arc<dyn ScreenCapturer> {
    #[cfg(target_os = "linux")]
    {
        if entangle_media::capture::linux_x11::is_wayland_session() {
            return imp::create_shared_wayland_capturer(state);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = state;
    Arc::new(NativeScreenCapturer::new())
}

/// Create the best available host `InputInjector` for an incoming remote session.
pub(crate) fn create_host_input_injector(controller_os: OsKind) -> Option<Box<dyn InputInjector>> {
    #[cfg(target_os = "linux")]
    {
        if entangle_media::capture::linux_x11::is_wayland_session()
            && let Some(wl) = imp::create_wayland_input_injector(controller_os)
        {
            return Some(wl);
        }
    }
    NativeInputInjector::new(controller_os)
        .ok()
        .map(|inj| Box::new(inj) as Box<dyn InputInjector>)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::os::fd::OwnedFd;
    use std::sync::{Arc, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use entangle_input::{
        GestureInjectorState, InputError, InputInjector, translate_key,
    };
    use entangle_media::capture::linux_x11::bgra_strided_to_rgba;
    use entangle_media::{CaptureStream, CapturedFrame, MediaError, NextFrame, ScreenCapturer};
    use entangle_proto::{
        CanonicalKey, DisplayInfo, GesturePhase, InputEvent, MouseButton, NavigationGesture,
        OsKind, ScrollUnit, SpecialCombo,
    };
    use futures_util::StreamExt;
    use parking_lot::Mutex;
    use tokio::sync::mpsc;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::{
        canonical_key_to_linux_evdev, char_to_xkb_unicode_keysym, map_wayland_stream_coords,
        mouse_button_to_linux_evdev,
    };
    use crate::host::SharedHostState;

    const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const IFACE_REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
    const IFACE_SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
    const IFACE_REQUEST: &str = "org.freedesktop.portal.Request";

    #[derive(Debug, Clone)]
    struct PortalStreamMeta {
        node_id: u32,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
    }

    struct ActivePortalSession {
        conn: zbus::Connection,
        session_path: OwnedObjectPath,
        streams: Vec<PortalStreamMeta>,
    }

    enum PortalInputCmd {
        PointerMotionAbs { stream: u32, x: f64, y: f64 },
        PointerButton { button: i32, pressed: bool },
        PointerAxis { dx: f64, dy: f64 },
        PointerAxisDiscrete { axis: u32, steps: i32 },
        KeyboardKeycode { keycode: i32, pressed: bool },
        KeyboardKeysym { keysym: i32, pressed: bool },
    }

    struct SharedWaylandManager {
        host_state: Mutex<Option<Arc<SharedHostState>>>,
        session: Mutex<Option<Arc<ActivePortalSession>>>,
        input_tx: Mutex<Option<mpsc::UnboundedSender<PortalInputCmd>>>,
        rt_handle: tokio::runtime::Handle,
    }

    static SHARED_WAYLAND: OnceLock<Arc<SharedWaylandManager>> = OnceLock::new();

    fn shared_manager() -> Arc<SharedWaylandManager> {
        SHARED_WAYLAND
            .get_or_init(|| {
                Arc::new(SharedWaylandManager {
                    host_state: Mutex::new(None),
                    session: Mutex::new(None),
                    input_tx: Mutex::new(None),
                    rt_handle: tokio::runtime::Handle::current(),
                })
            })
            .clone()
    }

    pub fn create_shared_wayland_capturer(state: Arc<SharedHostState>) -> Arc<dyn ScreenCapturer> {
        let mgr = shared_manager();
        *mgr.host_state.lock() = Some(state);
        Arc::new(WaylandPortalCapturer { mgr })
    }

    pub fn create_wayland_input_injector(controller_os: OsKind) -> Option<Box<dyn InputInjector>> {
        let mgr = shared_manager();
        Some(Box::new(WaylandPortalInputInjector {
            mgr,
            controller_os,
            pressed_evdev_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            gestures: GestureInjectorState::default(),
        }))
    }

    impl SharedWaylandManager {
        fn ensure_session(&self) -> Result<Arc<ActivePortalSession>, MediaError> {
            if let Some(existing) = self.session.lock().clone() {
                return Ok(existing);
            }
            let saved_token = self
                .host_state
                .lock()
                .as_ref()
                .and_then(|st| st.config.read().wayland_restore_token.clone());

            let (active, new_token) = tokio::task::block_in_place(|| {
                self.rt_handle
                    .block_on(open_portal_session(saved_token.as_deref()))
            })
            .map_err(MediaError::Capture)?;

            if let Some(tok) = new_token
                && let Some(st) = self.host_state.lock().as_ref()
            {
                let mut cfg = st.config.write();
                if cfg.wayland_restore_token.as_deref() != Some(tok.as_str()) {
                    cfg.wayland_restore_token = Some(tok);
                    let _ = st.store.save(&cfg);
                }
            }

            let active = Arc::new(active);
            let (tx, rx) = mpsc::unbounded_channel();
            let dispatch_sess = active.clone();
            self.rt_handle.spawn(run_portal_input_dispatcher(dispatch_sess, rx));

            *self.input_tx.lock() = Some(tx);
            *self.session.lock() = Some(active.clone());
            Ok(active)
        }

        fn open_pipewire_fd(&self, session: &ActivePortalSession) -> Result<OwnedFd, MediaError> {
            tokio::task::block_in_place(|| {
                self.rt_handle.block_on(async {
                    let empty: HashMap<&str, Value<'_>> = HashMap::new();
                    let reply = session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_SCREENCAST),
                            "OpenPipeWireRemote",
                            &(&session.session_path, empty),
                        )
                        .await
                        .map_err(|e| format!("ScreenCast.OpenPipeWireRemote failed: {e}"))?;
                    let fd: zbus::zvariant::OwnedFd = reply
                        .body()
                        .deserialize()
                        .map_err(|e| format!("invalid PipeWire FD reply: {e}"))?;
                    Ok::<OwnedFd, String>(fd.into())
                })
            })
            .map_err(MediaError::Capture)
        }
    }

    async fn call_portal_request(
        conn: &zbus::Connection,
        iface: &str,
        method: &str,
        handle_token: &str,
        body: impl serde::Serialize + zbus::zvariant::DynamicType,
    ) -> Result<HashMap<String, OwnedValue>, String> {
        let sender = conn
            .unique_name()
            .ok_or_else(|| "D-Bus unique name unavailable".to_string())?
            .trim_start_matches(':')
            .replace('.', "_");
        let expected_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{handle_token}");
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(IFACE_REQUEST)
            .map_err(|e| e.to_string())?
            .member("Response")
            .map_err(|e| e.to_string())?
            .path(expected_path.as_str())
            .map_err(|e| e.to_string())?
            .build();

        let mut stream = zbus::MessageStream::for_match_rule(rule, conn, Some(4))
            .await
            .map_err(|e| format!("portal Response match rule failed: {e}"))?;

        conn.call_method(Some(PORTAL_DEST), PORTAL_PATH, Some(iface), method, &body)
            .await
            .map_err(|e| format!("portal {iface}.{method} failed: {e}"))?;

        let msg = tokio::time::timeout(Duration::from_secs(60), stream.next())
            .await
            .map_err(|_| format!("portal {iface}.{method} timed out waiting for user consent"))?
            .ok_or_else(|| format!("portal {iface}.{method} response stream closed"))?
            .map_err(|e| format!("portal {iface}.{method} signal error: {e}"))?;

        let (code, results): (u32, HashMap<String, OwnedValue>) = msg
            .body()
            .deserialize()
            .map_err(|e| format!("portal {iface}.{method} decode failed: {e}"))?;
        if code != 0 {
            return Err(format!(
                "Wayland 桌面授权被取消或拒绝 ({iface}.{method}, code={code})"
            ));
        }
        Ok(results)
    }

    async fn open_portal_session(
        restore_token: Option<&str>,
    ) -> Result<(ActivePortalSession, Option<String>), String> {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| format!("无法连接会话 D-Bus: {e}"))?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(1);

        // 1. CreateSession
        let t1 = format!("entangle_create_{nonce}");
        let st1 = format!("entangle_sess_{nonce}");
        let mut opts1: HashMap<&str, Value<'_>> = HashMap::new();
        opts1.insert("handle_token", Value::from(t1.as_str()));
        opts1.insert("session_handle_token", Value::from(st1.as_str()));
        let res1 = call_portal_request(&conn, IFACE_REMOTE_DESKTOP, "CreateSession", &t1, (opts1,))
            .await?;
        let session_str: String = res1
            .get("session_handle")
            .and_then(|v| String::try_from(v.clone()).ok())
            .ok_or_else(|| "portal CreateSession did not return session_handle".to_string())?;
        let session_path = OwnedObjectPath::try_from(session_str)
            .map_err(|e| format!("invalid portal session path: {e}"))?;

        // 2. SelectDevices (Keyboard=1 | Pointer=2, persist_mode=2 Application)
        let t2 = format!("entangle_dev_{nonce}");
        let mut opts2: HashMap<&str, Value<'_>> = HashMap::new();
        opts2.insert("handle_token", Value::from(t2.as_str()));
        opts2.insert("types", Value::from(3u32));
        opts2.insert("persist_mode", Value::from(2u32));
        if let Some(tok) = restore_token
            && !tok.trim().is_empty()
        {
            opts2.insert("restore_token", Value::from(tok));
        }
        call_portal_request(
            &conn,
            IFACE_REMOTE_DESKTOP,
            "SelectDevices",
            &t2,
            (&session_path, opts2),
        )
        .await?;

        // 3. SelectSources (Monitor=1, multiple=true, cursor_mode=2 Embedded/Metadata)
        let t3 = format!("entangle_src_{nonce}");
        let mut opts3: HashMap<&str, Value<'_>> = HashMap::new();
        opts3.insert("handle_token", Value::from(t3.as_str()));
        opts3.insert("types", Value::from(1u32));
        opts3.insert("multiple", Value::from(true));
        opts3.insert("cursor_mode", Value::from(2u32));
        call_portal_request(
            &conn,
            IFACE_SCREENCAST,
            "SelectSources",
            &t3,
            (&session_path, opts3),
        )
        .await?;

        // 4. Start
        let t4 = format!("entangle_start_{nonce}");
        let mut opts4: HashMap<&str, Value<'_>> = HashMap::new();
        opts4.insert("handle_token", Value::from(t4.as_str()));
        let res4 = call_portal_request(
            &conn,
            IFACE_REMOTE_DESKTOP,
            "Start",
            &t4,
            (&session_path, "", opts4),
        )
        .await?;

        let new_token = res4
            .get("restore_token")
            .and_then(|v| String::try_from(v.clone()).ok())
            .filter(|s| !s.is_empty());

        let mut streams = Vec::new();
        if let Some(streams_val) = res4.get("streams")
            && let Ok(parsed) =
                Vec::<(u32, HashMap<String, OwnedValue>)>::try_from(streams_val.clone())
        {
            for (node_id, props) in parsed {
                let (origin_x, origin_y) = props
                    .get("position")
                    .and_then(|v| <(i32, i32)>::try_from(v.clone()).ok())
                    .unwrap_or((0, 0));
                let (width, height) = props
                    .get("size")
                    .and_then(|v| <(i32, i32)>::try_from(v.clone()).ok())
                    .map(|(w, h)| (w.max(1) as u32, h.max(1) as u32))
                    .unwrap_or((1920, 1080));
                streams.push(PortalStreamMeta {
                    node_id,
                    origin_x,
                    origin_y,
                    width,
                    height,
                });
            }
        }

        if streams.is_empty() {
            return Err("Wayland Portal 未返回任何可用显示器流".into());
        }

        tracing::info!(
            stream_count = streams.len(),
            restored = restore_token.is_some(),
            has_new_token = new_token.is_some(),
            "established unified Wayland RemoteDesktop + ScreenCast portal session"
        );
        Ok((
            ActivePortalSession {
                conn,
                session_path,
                streams,
            },
            new_token,
        ))
    }

    async fn run_portal_input_dispatcher(
        session: Arc<ActivePortalSession>,
        mut rx: mpsc::UnboundedReceiver<PortalInputCmd>,
    ) {
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        while let Some(cmd) = rx.recv().await {
            let res = match cmd {
                PortalInputCmd::PointerMotionAbs { stream, x, y } => {
                    session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_REMOTE_DESKTOP),
                            "NotifyPointerMotionAbsolute",
                            &(&session.session_path, &empty, stream, x, y),
                        )
                        .await
                }
                PortalInputCmd::PointerButton { button, pressed } => {
                    let state: u32 = u32::from(pressed);
                    session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_REMOTE_DESKTOP),
                            "NotifyPointerButton",
                            &(&session.session_path, &empty, button, state),
                        )
                        .await
                }
                PortalInputCmd::PointerAxis { dx, dy } => {
                    session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_REMOTE_DESKTOP),
                            "NotifyPointerAxis",
                            &(&session.session_path, &empty, dx, dy),
                        )
                        .await
                }
                PortalInputCmd::PointerAxisDiscrete { axis, steps } => {
                    session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_REMOTE_DESKTOP),
                            "NotifyPointerAxisDiscrete",
                            &(&session.session_path, &empty, axis, steps),
                        )
                        .await
                }
                PortalInputCmd::KeyboardKeycode { keycode, pressed } => {
                    let state: u32 = u32::from(pressed);
                    session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_REMOTE_DESKTOP),
                            "NotifyKeyboardKeycode",
                            &(&session.session_path, &empty, keycode, state),
                        )
                        .await
                }
                PortalInputCmd::KeyboardKeysym { keysym, pressed } => {
                    let state: u32 = u32::from(pressed);
                    session
                        .conn
                        .call_method(
                            Some(PORTAL_DEST),
                            PORTAL_PATH,
                            Some(IFACE_REMOTE_DESKTOP),
                            "NotifyKeyboardKeysym",
                            &(&session.session_path, &empty, keysym, state),
                        )
                        .await
                }
            };
            if let Err(e) = res {
                tracing::debug!("Wayland portal input dispatch error: {e}");
            }
        }
    }

    struct WaylandPortalCapturer {
        mgr: Arc<SharedWaylandManager>,
    }

    impl ScreenCapturer for WaylandPortalCapturer {
        fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError> {
            let sess = self.mgr.ensure_session()?;
            Ok(sess
                .streams
                .iter()
                .enumerate()
                .map(|(idx, s)| DisplayInfo {
                    id: s.node_id,
                    name: format!("Wayland Display {}", idx + 1),
                    is_primary: idx == 0,
                    origin_x: s.origin_x,
                    origin_y: s.origin_y,
                    width: s.width,
                    height: s.height,
                    scale_factor: 1.0,
                })
                .collect())
        }

        fn capture_frame(&self, display_id: u32, pts_us: u64) -> Result<CapturedFrame, MediaError> {
            let Some(mut stream) = self.open_stream(display_id, 30)? else {
                return Err(MediaError::DisplayNotFound(display_id));
            };
            match stream.next_frame(Duration::from_secs(2), pts_us)? {
                NextFrame::Frame(f) => Ok(f),
                NextFrame::Timeout => {
                    Err(MediaError::Capture("Wayland PipeWire single-frame timeout".into()))
                }
            }
        }

        fn open_stream(
            &self,
            display_id: u32,
            max_fps: u8,
        ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
            let sess = self.mgr.ensure_session()?;
            let meta = sess
                .streams
                .iter()
                .find(|s| s.node_id == display_id)
                .or_else(|| sess.streams.first())
                .ok_or(MediaError::DisplayNotFound(display_id))?
                .clone();
            let pw_fd = self.mgr.open_pipewire_fd(&sess)?;
            let stream = PipeWireVideoStream::start(meta.node_id, pw_fd, meta.width, meta.height, max_fps)?;
            Ok(Some(Box::new(stream)))
        }
    }

    struct RawVideoPacket {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    }

    struct PipeWireVideoStream {
        display_id: u32,
        rx: std::sync::mpsc::Receiver<RawVideoPacket>,
        pool: Arc<Mutex<Vec<Vec<u8>>>>,
        pw_quit: Option<pipewire::channel::Sender<()>>,
        worker: Option<JoinHandle<()>>,
    }

    impl PipeWireVideoStream {
        fn start(
            node_id: u32,
            pw_fd: OwnedFd,
            init_w: u32,
            init_h: u32,
            max_fps: u8,
        ) -> Result<Self, MediaError> {
            let (tx, rx) = std::sync::mpsc::sync_channel::<RawVideoPacket>(2);
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
            let (pw_tx, pw_rx) = pipewire::channel::channel::<()>();
            let pool: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::with_capacity(4)));
            let cb_pool = pool.clone();

            let worker = std::thread::Builder::new()
                .name(format!("entangle-pw-vid-{node_id}"))
                .spawn(move || {
                    pipewire::init();
                    let mainloop = match pipewire::main_loop::MainLoopRc::new(None) {
                        Ok(ml) => ml,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire video MainLoop failed: {e}")));
                            return;
                        }
                    };
                    let context = match pipewire::context::ContextRc::new(&mainloop, None) {
                        Ok(ctx) => ctx,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire video Context failed: {e}")));
                            return;
                        }
                    };
                    let core = match context.connect_fd(pw_fd, None) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire connect_fd failed: {e}")));
                            return;
                        }
                    };

                    let props = pipewire::properties::properties! {
                        *pipewire::keys::MEDIA_TYPE => "Video",
                        *pipewire::keys::MEDIA_CATEGORY => "Capture",
                        *pipewire::keys::MEDIA_ROLE => "Screen",
                    };
                    let stream = match pipewire::stream::StreamBox::new(
                        &core,
                        "entangle-screen-capture",
                        props,
                    ) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire video Stream failed: {e}")));
                            return;
                        }
                    };

                    struct StreamUserData {
                        width: u32,
                        height: u32,
                        format: libspa::param::video::VideoFormat,
                        pool: Arc<Mutex<Vec<Vec<u8>>>>,
                        tx: std::sync::mpsc::SyncSender<RawVideoPacket>,
                    }

                    let user_data = StreamUserData {
                        width: init_w,
                        height: init_h,
                        format: libspa::param::video::VideoFormat::BGRx,
                        pool: cb_pool,
                        tx,
                    };

                    let listener = match stream
                        .add_local_listener_with_user_data(user_data)
                        .param_changed(|_, ud, id, param| {
                            if id != libspa::param::ParamType::Format.as_raw() {
                                return;
                            }
                            let Some(pod) = param else {
                                return;
                            };
                            let mut info = libspa::param::video::VideoInfoRaw::new();
                            if info.parse(pod).is_ok() {
                                let size = info.size();
                                if size.width > 0 && size.height > 0 {
                                    ud.width = size.width;
                                    ud.height = size.height;
                                }
                                ud.format = info.format();
                            }
                        })
                        .process(|stream, ud| {
                            let Some(mut buf) = stream.dequeue_buffer() else {
                                return;
                            };
                            let datas = buf.datas_mut();
                            let Some(data) = datas.first_mut() else {
                                return;
                            };
                            let chunk = data.chunk();
                            let stride = (chunk.stride() as usize).max(ud.width as usize * 4);
                            let offset = chunk.offset() as usize;
                            let size = chunk.size() as usize;
                            let Some(raw) = data.data() else {
                                return;
                            };
                            if offset + size > raw.len() || ud.width == 0 || ud.height == 0 {
                                return;
                            }
                            let src = &raw[offset..offset + size];
                            let w = ud.width as usize;
                            let h = ud.height as usize;
                            let needed = w * h * 4;
                            let mut dst = ud
                                .pool
                                .lock()
                                .pop()
                                .unwrap_or_else(|| vec![255u8; needed]);

                            match ud.format {
                                libspa::param::video::VideoFormat::RGBA
                                | libspa::param::video::VideoFormat::RGBx => {
                                    if dst.len() != needed {
                                        dst.resize(needed, 255);
                                    }
                                    let row_bytes = w * 4;
                                    for row in 0..h {
                                        let s0 = row * stride;
                                        let d0 = row * row_bytes;
                                        if let Some(sr) = src.get(s0..s0 + row_bytes) {
                                            dst[d0..d0 + row_bytes].copy_from_slice(sr);
                                            for px in dst[d0..d0 + row_bytes].as_chunks_mut::<4>().0 {
                                                px[3] = 255;
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    bgra_strided_to_rgba(src, stride, w, h, &mut dst);
                                }
                            }

                            if let Err(std::sync::mpsc::TrySendError::Full(dropped)) =
                                ud.tx.try_send(RawVideoPacket {
                                    width: ud.width,
                                    height: ud.height,
                                    rgba: dst,
                                })
                            {
                                let mut p = ud.pool.lock();
                                if p.len() < 4 {
                                    p.push(dropped.rgba);
                                }
                            }
                        })
                        .register()
                    {
                        Ok(l) => l,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire video listener failed: {e}")));
                            return;
                        }
                    };

                    let fps = max_fps.clamp(5, 120) as u32;
                    let obj = libspa::pod::object!(
                        libspa::utils::SpaTypes::ObjectParamFormat,
                        libspa::param::ParamType::EnumFormat,
                        libspa::pod::property!(
                            libspa::param::format::FormatProperties::MediaType,
                            Id,
                            libspa::param::format::MediaType::Video
                        ),
                        libspa::pod::property!(
                            libspa::param::format::FormatProperties::MediaSubtype,
                            Id,
                            libspa::param::format::MediaSubtype::Raw
                        ),
                        libspa::pod::property!(
                            libspa::param::format::FormatProperties::VideoFormat,
                            Choice,
                            Enum,
                            Id,
                            libspa::param::video::VideoFormat::BGRx,
                            libspa::param::video::VideoFormat::BGRA,
                            libspa::param::video::VideoFormat::RGBx,
                            libspa::param::video::VideoFormat::RGBA
                        ),
                        libspa::pod::property!(
                            libspa::param::format::FormatProperties::VideoSize,
                            Choice,
                            Range,
                            Rectangle,
                            libspa::utils::Rectangle { width: init_w, height: init_h },
                            libspa::utils::Rectangle { width: 1, height: 1 },
                            libspa::utils::Rectangle { width: 8192, height: 8192 }
                        ),
                        libspa::pod::property!(
                            libspa::param::format::FormatProperties::VideoFramerate,
                            Choice,
                            Range,
                            Fraction,
                            libspa::utils::Fraction { num: fps, denom: 1 },
                            libspa::utils::Fraction { num: 0, denom: 1 },
                            libspa::utils::Fraction { num: 120, denom: 1 }
                        ),
                    );
                    let pod_bytes: Vec<u8> = match libspa::pod::serialize::PodSerializer::serialize(
                        std::io::Cursor::new(Vec::new()),
                        &libspa::pod::Value::Object(obj),
                    ) {
                        Ok((cur, _)) => cur.into_inner(),
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire video pod failed: {e:?}")));
                            return;
                        }
                    };
                    let mut params = [libspa::pod::Pod::from_bytes(&pod_bytes).unwrap()];

                    if let Err(e) = stream.connect(
                        libspa::utils::Direction::Input,
                        Some(node_id),
                        pipewire::stream::StreamFlags::AUTOCONNECT
                            | pipewire::stream::StreamFlags::MAP_BUFFERS,
                        &mut params,
                    ) {
                        let _ = ready_tx.send(Err(format!("PipeWire video connect failed: {e}")));
                        return;
                    }

                    let ml_weak = mainloop.downgrade();
                    let _attached = pw_rx.attach(mainloop.loop_(), move |_| {
                        if let Some(ml) = ml_weak.upgrade() {
                            ml.quit();
                        }
                    });

                    let _ = ready_tx.send(Ok(()));
                    mainloop.run();
                    drop(listener);
                })
                .map_err(|e| MediaError::Capture(format!("spawn PipeWire video thread failed: {e}")))?;

            match ready_rx.recv() {
                Ok(Ok(())) => Ok(Self {
                    display_id: node_id,
                    rx,
                    pool,
                    pw_quit: Some(pw_tx),
                    worker: Some(worker),
                }),
                Ok(Err(msg)) => {
                    let _ = worker.join();
                    Err(MediaError::Capture(msg))
                }
                Err(_) => {
                    let _ = worker.join();
                    Err(MediaError::Capture("PipeWire video thread exited during init".into()))
                }
            }
        }
    }

    impl CaptureStream for PipeWireVideoStream {
        fn next_frame(&mut self, timeout: Duration, pts_us: u64) -> Result<NextFrame, MediaError> {
            match self.rx.recv_timeout(timeout) {
                Ok(mut pkt) => {
                    while let Ok(newer) = self.rx.try_recv() {
                        self.recycle_buffer(pkt.rgba);
                        pkt = newer;
                    }
                    Ok(NextFrame::Frame(CapturedFrame {
                        display_id: self.display_id,
                        width: pkt.width,
                        height: pkt.height,
                        pts_us,
                        rgba: pkt.rgba,
                    }))
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(NextFrame::Timeout),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    Err(MediaError::Capture("Wayland PipeWire video stream disconnected".into()))
                }
            }
        }

        fn recycle_buffer(&self, buf: Vec<u8>) {
            let mut p = self.pool.lock();
            if p.len() < 4 {
                p.push(buf);
            }
        }

        fn display_id(&self) -> u32 {
            self.display_id
        }
    }

    impl Drop for PipeWireVideoStream {
        fn drop(&mut self) {
            if let Some(quit) = self.pw_quit.take() {
                let _ = quit.send(());
            }
            if let Some(w) = self.worker.take() {
                let _ = w.join();
            }
        }
    }

    struct WaylandPortalInputInjector {
        mgr: Arc<SharedWaylandManager>,
        controller_os: OsKind,
        pressed_evdev_keys: HashSet<i32>,
        pressed_buttons: HashSet<i32>,
        gestures: GestureInjectorState,
    }

    impl WaylandPortalInputInjector {
        fn send_cmd(&self, cmd: PortalInputCmd) -> Result<(), InputError> {
            if self.mgr.input_tx.lock().is_none() {
                let _ = self.mgr.ensure_session();
            }
            if let Some(tx) = self.mgr.input_tx.lock().as_ref() {
                let _ = tx.send(cmd);
                Ok(())
            } else {
                Err(InputError::Inject(
                    "Wayland RemoteDesktop portal session not active".into(),
                ))
            }
        }

        fn physical_ctrl_held(&self) -> bool {
            self.pressed_evdev_keys.contains(&29) || self.pressed_evdev_keys.contains(&97)
        }

        fn send_key_tap_seq(&mut self, codes: &[i32]) -> Result<(), InputError> {
            for &c in codes {
                self.send_cmd(PortalInputCmd::KeyboardKeycode {
                    keycode: c,
                    pressed: true,
                })?;
            }
            for &c in codes.iter().rev() {
                self.send_cmd(PortalInputCmd::KeyboardKeycode {
                    keycode: c,
                    pressed: false,
                })?;
            }
            Ok(())
        }
    }

    impl InputInjector for WaylandPortalInputInjector {
        fn inject(&mut self, event: &InputEvent, displays: &[DisplayInfo]) -> Result<(), InputError> {
            let find_disp = |id: u32| {
                displays
                    .iter()
                    .find(|d| d.id == id)
                    .or_else(|| displays.first())
            };

            match event {
                InputEvent::MouseMove { display_id, nx, ny } => {
                    if let Some(d) = find_disp(*display_id) {
                        let (x, y) = map_wayland_stream_coords(d, *nx, *ny);
                        self.send_cmd(PortalInputCmd::PointerMotionAbs {
                            stream: d.id,
                            x,
                            y,
                        })?;
                    }
                }
                InputEvent::MouseButton {
                    display_id,
                    nx,
                    ny,
                    button,
                    pressed,
                } => {
                    if let Some(d) = find_disp(*display_id) {
                        let (x, y) = map_wayland_stream_coords(d, *nx, *ny);
                        let _ = self.send_cmd(PortalInputCmd::PointerMotionAbs {
                            stream: d.id,
                            x,
                            y,
                        });
                    }
                    let ev_btn = mouse_button_to_linux_evdev(*button);
                    if *pressed {
                        self.pressed_buttons.insert(ev_btn);
                    } else {
                        self.pressed_buttons.remove(&ev_btn);
                    }
                    self.send_cmd(PortalInputCmd::PointerButton {
                        button: ev_btn,
                        pressed: *pressed,
                    })?;
                }
                InputEvent::MouseWheel { dx, dy } => {
                    let v_steps = (*dy / 3.0).round() as i32;
                    let h_steps = (*dx / 3.0).round() as i32;
                    if v_steps != 0 {
                        // Portal discrete axis: 0 = Vertical (negative = up / natural scroll convention)
                        self.send_cmd(PortalInputCmd::PointerAxisDiscrete {
                            axis: 0,
                            steps: -v_steps,
                        })?;
                    }
                    if h_steps != 0 {
                        self.send_cmd(PortalInputCmd::PointerAxisDiscrete {
                            axis: 1,
                            steps: -h_steps,
                        })?;
                    }
                }
                InputEvent::SmoothScroll {
                    display_id,
                    nx,
                    ny,
                    dx,
                    dy,
                    unit,
                    ..
                } => {
                    if let Some(d) = find_disp(*display_id) {
                        let (x, y) = map_wayland_stream_coords(d, *nx, *ny);
                        let _ = self.send_cmd(PortalInputCmd::PointerMotionAbs {
                            stream: d.id,
                            x,
                            y,
                        });
                    }
                    match unit {
                        ScrollUnit::Pixel => {
                            self.send_cmd(PortalInputCmd::PointerAxis {
                                dx: -(*dx as f64),
                                dy: -(*dy as f64),
                            })?;
                        }
                        ScrollUnit::Line => {
                            let (sx, sy) = self.gestures.line_scroll.add_and_take(
                                *dx,
                                *dy,
                                false,
                                false,
                                Instant::now(),
                            );
                            if sy != 0 {
                                self.send_cmd(PortalInputCmd::PointerAxisDiscrete {
                                    axis: 0,
                                    steps: -sy,
                                })?;
                            }
                            if sx != 0 {
                                self.send_cmd(PortalInputCmd::PointerAxisDiscrete {
                                    axis: 1,
                                    steps: -sx,
                                })?;
                            }
                        }
                    }
                }
                InputEvent::PinchGesture { delta, phase, .. } => {
                    let actions = self.gestures.pinch_synth.process(
                        *delta,
                        *phase,
                        self.physical_ctrl_held(),
                        Instant::now(),
                    );
                    if actions.press_ctrl {
                        let _ = self.send_cmd(PortalInputCmd::KeyboardKeycode {
                            keycode: 29,
                            pressed: true,
                        });
                    }
                    if actions.wheel_delta != 0 {
                        let (_, steps) = self.gestures.line_scroll.add_and_take(
                            0.0,
                            actions.wheel_delta as f32 / 120.0,
                            false,
                            false,
                            Instant::now(),
                        );
                        if steps != 0 {
                            let _ = self.send_cmd(PortalInputCmd::PointerAxisDiscrete {
                                axis: 0,
                                steps: -steps,
                            });
                        }
                    }
                    if actions.release_ctrl {
                        let _ = self.send_cmd(PortalInputCmd::KeyboardKeycode {
                            keycode: 29,
                            pressed: false,
                        });
                    }
                }
                InputEvent::SmartMagnify { .. } => {
                    // Ctrl+0
                    self.send_key_tap_seq(&[29, 11])?;
                }
                InputEvent::NavigateGesture { direction, .. } => {
                    let btn = match direction {
                        NavigationGesture::Back => 0x113,
                        NavigationGesture::Forward => 0x114,
                    };
                    self.send_cmd(PortalInputCmd::PointerButton {
                        button: btn,
                        pressed: true,
                    })?;
                    self.send_cmd(PortalInputCmd::PointerButton {
                        button: btn,
                        pressed: false,
                    })?;
                }
                InputEvent::Key { key, pressed, mode } => {
                    let mapped = translate_key(*key, self.controller_os, OsKind::Linux, *mode);
                    if let Some(ev_code) = canonical_key_to_linux_evdev(mapped) {
                        if *pressed {
                            self.pressed_evdev_keys.insert(ev_code);
                        } else {
                            self.pressed_evdev_keys.remove(&ev_code);
                        }
                        self.send_cmd(PortalInputCmd::KeyboardKeycode {
                            keycode: ev_code,
                            pressed: *pressed,
                        })?;
                    }
                }
                InputEvent::TextInput { text } => {
                    let normalized = text.replace("\r\n", "\n");
                    for ch in normalized.chars() {
                        let keysym = char_to_xkb_unicode_keysym(ch);
                        self.send_cmd(PortalInputCmd::KeyboardKeysym {
                            keysym,
                            pressed: true,
                        })?;
                        self.send_cmd(PortalInputCmd::KeyboardKeysym {
                            keysym,
                            pressed: false,
                        })?;
                    }
                }
                InputEvent::SpecialCombo(combo) => match combo {
                    SpecialCombo::CtrlAltDelete => self.send_key_tap_seq(&[29, 56, 111])?,
                    SpecialCombo::LockScreen => self.send_key_tap_seq(&[125, 38])?,
                    SpecialCombo::SpotlightOrStart => self.send_key_tap_seq(&[125])?,
                    SpecialCombo::TaskSwitch => self.send_key_tap_seq(&[56, 15])?,
                },
                InputEvent::ReleaseAll => self.release_all(),
            }
            Ok(())
        }

        fn release_all(&mut self) {
            if self.gestures.pinch_synth.force_release(self.physical_ctrl_held()) {
                let _ = self.send_cmd(PortalInputCmd::KeyboardKeycode {
                    keycode: 29,
                    pressed: false,
                });
            }
            for code in self.pressed_evdev_keys.drain() {
                let _ = self.send_cmd(PortalInputCmd::KeyboardKeycode {
                    keycode: code,
                    pressed: false,
                });
            }
            for btn in self.pressed_buttons.drain() {
                let _ = self.send_cmd(PortalInputCmd::PointerButton {
                    button: btn,
                    pressed: false,
                });
            }
        }
    }

    impl Drop for WaylandPortalInputInjector {
        fn drop(&mut self) {
            self.release_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_and_unicode_keysym_mappings_match_linux_standards() {
        assert_eq!(canonical_key_to_linux_evdev(CanonicalKey::Escape), Some(1));
        assert_eq!(canonical_key_to_linux_evdev(CanonicalKey::Enter), Some(28));
        assert_eq!(canonical_key_to_linux_evdev(CanonicalKey::ControlLeft), Some(29));
        assert_eq!(canonical_key_to_linux_evdev(CanonicalKey::MetaLeft), Some(125));
        assert_eq!(mouse_button_to_linux_evdev(MouseButton::Left), 0x110);
        assert_eq!(mouse_button_to_linux_evdev(MouseButton::Right), 0x111);

        assert_eq!(char_to_xkb_unicode_keysym('A'), 0x41);
        assert_eq!(char_to_xkb_unicode_keysym('\n'), 0xff0d);
        assert_eq!(char_to_xkb_unicode_keysym('你'), 0x0100_4f60);
    }

    #[test]
    fn wayland_stream_coords_clamp_and_scale_to_stream_dimensions() {
        let disp = DisplayInfo {
            id: 42,
            name: "Wayland Display 1".into(),
            is_primary: true,
            origin_x: 1920,
            origin_y: 0,
            width: 2560,
            height: 1440,
            scale_factor: 2.0,
        };
        assert_eq!(map_wayland_stream_coords(&disp, 0.5, 0.5), (1280.0, 720.0));
        assert_eq!(map_wayland_stream_coords(&disp, -0.5, 1.5), (0.0, 1440.0));
    }
}
