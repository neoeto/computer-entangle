//! Cross-platform system tray / macOS menu bar icon & dynamic context menu.
//! - macOS & Windows: native `tray-icon`
//! - Linux: pure-Rust freedesktop StatusNotifierItem (`org.kde.StatusNotifierItem` +
//!   `com.canonical.dbusmenu`) over session D-Bus (`zbus`), with zero GTK3 dependency.

/// Actions emitted when the user interacts with the system tray icon or its context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowMainWindow,
    ToggleHostEnabled,
    CopyDeviceId,
    CopyPin,
    RotatePin,
    KickActiveController,
    QuitApp,
}

fn host_toggle_label(enabled: bool) -> &'static str {
    if enabled {
        "✓ 允许本机被远程控制（点击暂停）"
    } else {
        "○ 已暂停接收远控（点击开启）"
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod platform {
    use std::sync::Arc;

    use tokio::sync::mpsc;
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::{TrayAction, host_toggle_label};

    /// Live tray handle owned on the main UI thread (dropped on full app exit).
    pub struct AppTray {
        _tray_icon: TrayIcon,
        item_host_toggle: MenuItem,
        item_device_id: MenuItem,
        item_copy_pin: MenuItem,
        item_active_ctrl: MenuItem,
    }

    impl AppTray {
        /// Initialize the native menu bar / system tray icon. Must be called on the main UI thread
        /// once the windowing event loop is running (required by macOS `NSStatusBar`).
        pub fn init(
            icon_png: &[u8],
            device_id: &str,
            pin: &str,
            host_enabled: bool,
            tx: mpsc::UnboundedSender<TrayAction>,
        ) -> Result<Self, String> {
            let icon = build_tray_icon(icon_png)?;

            let item_show = MenuItem::new("显示主窗口", true, None);
            let item_host_toggle = MenuItem::new(host_toggle_label(host_enabled), true, None);
            let item_device_id = MenuItem::new(format!("复制设备码 ({device_id})"), true, None);
            let item_copy_pin = MenuItem::new(format!("复制连接码 ({pin})"), true, None);
            let item_rotate_pin = MenuItem::new("刷新 6 位连接码", true, None);
            let item_active_ctrl = MenuItem::new("当前无远程控制连接", false, None);
            let item_quit = MenuItem::new("完全退出 Computer Entangle", true, None);

            let menu = Menu::new();
            menu.append(&item_show).map_err(|e| e.to_string())?;
            menu.append(&PredefinedMenuItem::separator())
                .map_err(|e| e.to_string())?;
            menu.append(&item_host_toggle).map_err(|e| e.to_string())?;
            menu.append(&item_device_id).map_err(|e| e.to_string())?;
            menu.append(&item_copy_pin).map_err(|e| e.to_string())?;
            menu.append(&item_rotate_pin).map_err(|e| e.to_string())?;
            menu.append(&PredefinedMenuItem::separator())
                .map_err(|e| e.to_string())?;
            menu.append(&item_active_ctrl).map_err(|e| e.to_string())?;
            menu.append(&PredefinedMenuItem::separator())
                .map_err(|e| e.to_string())?;
            menu.append(&item_quit).map_err(|e| e.to_string())?;

            let id_show: MenuId = item_show.id().clone();
            let id_host: MenuId = item_host_toggle.id().clone();
            let id_dev: MenuId = item_device_id.id().clone();
            let id_pin: MenuId = item_copy_pin.id().clone();
            let id_rot: MenuId = item_rotate_pin.id().clone();
            let id_kick: MenuId = item_active_ctrl.id().clone();
            let id_quit: MenuId = item_quit.id().clone();

            let menu_tx = tx.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
                let action = if ev.id == id_show {
                    Some(TrayAction::ShowMainWindow)
                } else if ev.id == id_host {
                    Some(TrayAction::ToggleHostEnabled)
                } else if ev.id == id_dev {
                    Some(TrayAction::CopyDeviceId)
                } else if ev.id == id_pin {
                    Some(TrayAction::CopyPin)
                } else if ev.id == id_rot {
                    Some(TrayAction::RotatePin)
                } else if ev.id == id_kick {
                    Some(TrayAction::KickActiveController)
                } else if ev.id == id_quit {
                    Some(TrayAction::QuitApp)
                } else {
                    None
                };
                if let Some(a) = action {
                    let _ = menu_tx.send(a);
                }
            })));

            // On Windows, left-click or double-click on the tray icon restores the main window immediately.
            TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
                let should_open = match ev {
                    TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => true,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } => cfg!(target_os = "windows"),
                    _ => false,
                };
                if should_open {
                    let _ = tx.send(TrayAction::ShowMainWindow);
                }
            }));

            let tray_icon = TrayIconBuilder::new()
                .with_tooltip("Computer Entangle — 远程桌面")
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(cfg!(target_os = "macos"))
                .with_icon(icon)
                .build()
                .map_err(|e| format!("创建系统托盘图标失败: {e}"))?;

            Ok(Self {
                _tray_icon: tray_icon,
                item_host_toggle,
                item_device_id,
                item_copy_pin,
                item_active_ctrl,
            })
        }

        /// Synchronize dynamic tray menu labels with current host status, PIN, and active controller.
        pub fn sync_state(
            &self,
            host_enabled: bool,
            device_id: &str,
            pin: &str,
            active_controller_name: Option<&str>,
        ) {
            self.item_host_toggle
                .set_text(host_toggle_label(host_enabled));
            self.item_device_id
                .set_text(format!("复制设备码 ({device_id})"));
            self.item_copy_pin.set_text(format!("复制连接码 ({pin})"));
            if let Some(ctrl_name) = active_controller_name {
                self.item_active_ctrl
                    .set_text(format!("断开当前主控 ({ctrl_name})"));
                self.item_active_ctrl.set_enabled(true);
            } else {
                self.item_active_ctrl.set_text("当前无远程控制连接");
                self.item_active_ctrl.set_enabled(false);
            }
        }
    }

    fn build_tray_icon(png_bytes: &[u8]) -> Result<Icon, String> {
        let img = image::load_from_memory(png_bytes)
            .map_err(|e| format!("解码托盘图标失败: {e}"))?;
        let resized = img.resize_exact(32, 32, image::imageops::FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        Icon::from_rgba(rgba.into_raw(), 32, 32).map_err(|e| format!("构造托盘图标失败: {e}"))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use parking_lot::RwLock;
    use tokio::sync::{Notify, mpsc};
    use zbus::object_server::SignalEmitter;
    use zbus::zvariant::{ObjectPath, OwnedValue, Value};

    use super::{TrayAction, host_toggle_label};

    const ITEM_SHOW: i32 = 1;
    const ITEM_SEP_1: i32 = 2;
    const ITEM_HOST_TOGGLE: i32 = 3;
    const ITEM_DEVICE_ID: i32 = 4;
    const ITEM_COPY_PIN: i32 = 5;
    const ITEM_ROTATE_PIN: i32 = 6;
    const ITEM_SEP_2: i32 = 7;
    const ITEM_ACTIVE_CTRL: i32 = 8;
    const ITEM_SEP_3: i32 = 9;
    const ITEM_QUIT: i32 = 10;

    #[derive(Clone)]
    struct LinuxTrayState {
        host_enabled: bool,
        device_id: String,
        pin: String,
        active_controller: Option<String>,
    }

    struct StatusNotifierItemIface {
        icon_argb: Vec<u8>,
        tx: mpsc::UnboundedSender<TrayAction>,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItemIface {
        #[zbus(property)]
        fn category(&self) -> &'static str {
            "ApplicationStatus"
        }

        #[zbus(property)]
        fn id(&self) -> &'static str {
            "computer-entangle"
        }

        #[zbus(property)]
        fn title(&self) -> &'static str {
            "Computer Entangle"
        }

        #[zbus(property)]
        fn status(&self) -> &'static str {
            "Active"
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> ObjectPath<'static> {
            ObjectPath::from_static_str_unchecked("/MenuBar")
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            if self.icon_argb.is_empty() {
                Vec::new()
            } else {
                vec![(32, 32, self.icon_argb.clone())]
            }
        }

        #[zbus(property)]
        fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
            (
                String::new(),
                Vec::new(),
                "Computer Entangle".to_string(),
                "远程桌面 — 点击显示主窗口".to_string(),
            )
        }

        fn activate(&self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayAction::ShowMainWindow);
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayAction::ShowMainWindow);
        }

        fn context_menu(&self, _x: i32, _y: i32) {}

        fn scroll(&self, _delta: i32, _orientation: &str) {}
    }

    struct DbusMenuIface {
        state: Arc<RwLock<LinuxTrayState>>,
        revision: Arc<AtomicU32>,
        tx: mpsc::UnboundedSender<TrayAction>,
    }

    impl DbusMenuIface {
        fn build_layout(&self) -> (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>) {
            let st = self.state.read().clone();
            let active_label = match &st.active_controller {
                Some(name) => format!("断开当前主控 ({name})"),
                None => "当前无远程控制连接".to_string(),
            };
            let active_enabled = st.active_controller.is_some();

            let children = vec![
                menu_item_value(ITEM_SHOW, "显示主窗口", true),
                separator_item_value(ITEM_SEP_1),
                menu_item_value(ITEM_HOST_TOGGLE, host_toggle_label(st.host_enabled), true),
                menu_item_value(ITEM_DEVICE_ID, &format!("复制设备码 ({})", st.device_id), true),
                menu_item_value(ITEM_COPY_PIN, &format!("复制连接码 ({})", st.pin), true),
                menu_item_value(ITEM_ROTATE_PIN, "刷新 6 位连接码", true),
                separator_item_value(ITEM_SEP_2),
                menu_item_value(ITEM_ACTIVE_CTRL, &active_label, active_enabled),
                separator_item_value(ITEM_SEP_3),
                menu_item_value(ITEM_QUIT, "完全退出 Computer Entangle", true),
            ];
            let mut root_props = HashMap::new();
            root_props.insert(
                "children-display".to_string(),
                OwnedValue::try_from(Value::from("submenu")).expect("valid string value"),
            );
            (0, root_props, children)
        }
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl DbusMenuIface {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> &'static str {
            "ltr"
        }

        #[zbus(property)]
        fn status(&self) -> &'static str {
            "normal"
        }

        fn get_layout(
            &self,
            _parent_id: i32,
            _recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) {
            let rev = self.revision.load(Ordering::Acquire);
            (rev, self.build_layout())
        }

        fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
            if event_id != "clicked" {
                return;
            }
            let action = match id {
                ITEM_SHOW => Some(TrayAction::ShowMainWindow),
                ITEM_HOST_TOGGLE => Some(TrayAction::ToggleHostEnabled),
                ITEM_DEVICE_ID => Some(TrayAction::CopyDeviceId),
                ITEM_COPY_PIN => Some(TrayAction::CopyPin),
                ITEM_ROTATE_PIN => Some(TrayAction::RotatePin),
                ITEM_ACTIVE_CTRL => Some(TrayAction::KickActiveController),
                ITEM_QUIT => Some(TrayAction::QuitApp),
                _ => None,
            };
            if let Some(a) = action {
                let _ = self.tx.send(a);
            }
        }

        fn about_to_show(&self, _id: i32) -> bool {
            false
        }

        #[zbus(signal)]
        async fn layout_updated(
            emitter: &SignalEmitter<'_>,
            revision: u32,
            parent: i32,
        ) -> zbus::Result<()>;
    }

    fn menu_item_value(id: i32, label: &str, enabled: bool) -> OwnedValue {
        let mut props: HashMap<String, OwnedValue> = HashMap::new();
        props.insert(
            "label".to_string(),
            OwnedValue::try_from(Value::from(label)).expect("label value"),
        );
        props.insert(
            "enabled".to_string(),
            OwnedValue::try_from(Value::from(enabled)).expect("enabled value"),
        );
        props.insert(
            "visible".to_string(),
            OwnedValue::try_from(Value::from(true)).expect("visible value"),
        );
        let item: (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>) = (id, props, Vec::new());
        OwnedValue::from(zbus::zvariant::Structure::from(item))
    }

    fn separator_item_value(id: i32) -> OwnedValue {
        let mut props: HashMap<String, OwnedValue> = HashMap::new();
        props.insert(
            "type".to_string(),
            OwnedValue::try_from(Value::from("separator")).expect("type value"),
        );
        let item: (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>) = (id, props, Vec::new());
        OwnedValue::from(zbus::zvariant::Structure::from(item))
    }

    fn png_to_argb32_network_order(png_bytes: &[u8]) -> Vec<u8> {
        let Ok(img) = image::load_from_memory(png_bytes) else {
            return Vec::new();
        };
        let resized = img.resize_exact(32, 32, image::imageops::FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        let mut out = Vec::with_capacity(32 * 32 * 4);
        for px in rgba.pixels() {
            // StatusNotifierItem IconPixmap uses ARGB32 in network byte order (A, R, G, B).
            out.push(px[3]);
            out.push(px[0]);
            out.push(px[1]);
            out.push(px[2]);
        }
        out
    }

    pub struct AppTray {
        state: Arc<RwLock<LinuxTrayState>>,
        revision: Arc<AtomicU32>,
        update_notify: Arc<Notify>,
        shutdown_notify: Arc<Notify>,
    }

    impl AppTray {
        pub fn init(
            icon_png: &[u8],
            device_id: &str,
            pin: &str,
            host_enabled: bool,
            tx: mpsc::UnboundedSender<TrayAction>,
        ) -> Result<Self, String> {
            let state = Arc::new(RwLock::new(LinuxTrayState {
                host_enabled,
                device_id: device_id.to_string(),
                pin: pin.to_string(),
                active_controller: None,
            }));
            let revision = Arc::new(AtomicU32::new(1));
            let update_notify = Arc::new(Notify::new());
            let shutdown_notify = Arc::new(Notify::new());

            let icon_argb = png_to_argb32_network_order(icon_png);
            let bg_state = state.clone();
            let bg_rev = revision.clone();
            let bg_update = update_notify.clone();
            let bg_shutdown = shutdown_notify.clone();

            tokio::spawn(async move {
                let bus_name = format!(
                    "org.kde.StatusNotifierItem-{}-1",
                    std::process::id()
                );
                let conn = match zbus::Connection::session().await {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::info!("Linux StatusNotifierItem session D-Bus unavailable: {e}");
                        return;
                    }
                };
                if conn.request_name(bus_name.as_str()).await.is_err() {
                    return;
                }
                let sni = StatusNotifierItemIface {
                    icon_argb,
                    tx: tx.clone(),
                };
                let menu = DbusMenuIface {
                    state: bg_state,
                    revision: bg_rev.clone(),
                    tx,
                };
                if conn
                    .object_server()
                    .at("/StatusNotifierItem", sni)
                    .await
                    .is_err()
                    || conn.object_server().at("/MenuBar", menu).await.is_err()
                {
                    return;
                }
                let _ = conn
                    .call_method(
                        Some("org.kde.StatusNotifierWatcher"),
                        "/StatusNotifierWatcher",
                        Some("org.kde.StatusNotifierWatcher"),
                        "RegisterStatusNotifierItem",
                        &(bus_name.as_str(),),
                    )
                    .await;

                loop {
                    tokio::select! {
                        _ = bg_shutdown.notified() => break,
                        _ = bg_update.notified() => {
                            let rev = bg_rev.load(Ordering::Acquire);
                            if let Ok(iface) = conn
                                .object_server()
                                .interface::<_, DbusMenuIface>("/MenuBar")
                                .await
                            {
                                let _ = DbusMenuIface::layout_updated(
                                    iface.signal_emitter(),
                                    rev,
                                    0,
                                )
                                .await;
                            }
                        }
                    }
                }
            });

            Ok(Self {
                state,
                revision,
                update_notify,
                shutdown_notify,
            })
        }

        pub fn sync_state(
            &self,
            host_enabled: bool,
            device_id: &str,
            pin: &str,
            active_controller_name: Option<&str>,
        ) {
            {
                let mut guard = self.state.write();
                guard.host_enabled = host_enabled;
                guard.device_id = device_id.to_string();
                guard.pin = pin.to_string();
                guard.active_controller = active_controller_name.map(str::to_string);
            }
            self.revision.fetch_add(1, Ordering::AcqRel);
            self.update_notify.notify_one();
        }
    }

    impl Drop for AppTray {
        fn drop(&mut self) {
            self.shutdown_notify.notify_waiters();
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use tokio::sync::mpsc;

    use super::TrayAction;

    pub struct AppTray;

    impl AppTray {
        pub fn init(
            _icon_png: &[u8],
            _device_id: &str,
            _pin: &str,
            _host_enabled: bool,
            _tx: mpsc::UnboundedSender<TrayAction>,
        ) -> Result<Self, String> {
            Err("当前平台暂不支持系统托盘".into())
        }

        pub fn sync_state(
            &self,
            _host_enabled: bool,
            _device_id: &str,
            _pin: &str,
            _active_controller_name: Option<&str>,
        ) {
        }
    }
}

pub use platform::AppTray;
