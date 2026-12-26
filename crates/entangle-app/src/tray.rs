//! Cross-platform system tray / macOS menu bar icon & dynamic context menu.

use std::sync::Arc;

use tokio::sync::mpsc;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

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

fn host_toggle_label(enabled: bool) -> &'static str {
    if enabled {
        "✓ 允许本机被远程控制（点击暂停）"
    } else {
        "○ 已暂停接收远控（点击开启）"
    }
}

fn build_tray_icon(png_bytes: &[u8]) -> Result<Icon, String> {
    let img = image::load_from_memory(png_bytes)
        .map_err(|e| format!("解码托盘图标失败: {e}"))?;
    let resized = img.resize_exact(32, 32, image::imageops::FilterType::Lanczos3);
    let rgba = resized.to_rgba8();
    Icon::from_rgba(rgba.into_raw(), 32, 32).map_err(|e| format!("构造托盘图标失败: {e}"))
}
