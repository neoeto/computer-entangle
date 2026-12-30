//! Cross-platform Launch-on-Login (auto-start) manager.
//!
//! - macOS: installs/removes `~/Library/LaunchAgents/io.entangle.computer-entangle.plist`
//! - Windows: registers/removes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ComputerEntangle`
//! - Linux: installs/removes `$XDG_CONFIG_HOME/autostart/computer-entangle.desktop`
//! - Starts with `--minimized` so unattended hosts come online quietly in the menu bar / system tray.

use std::path::Path;

/// Check whether auto-start on login is currently enabled for the current user.
pub fn is_auto_start_enabled() -> bool {
    platform::is_enabled()
}

/// Enable or disable auto-start on login for the current user.
pub fn set_auto_start_enabled(enabled: bool) -> Result<(), String> {
    platform::set_enabled(enabled)
}

/// Build the macOS LaunchAgent XML plist content pointing to `exe_path` with `--minimized`.
#[cfg(any(target_os = "macos", test))]
pub fn build_macos_launch_agent_plist(exe_path: &Path) -> String {
    let escaped = xml_escape(&exe_path.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>io.entangle.computer-entangle</string>
    <key>ProgramArguments</key>
    <array>
        <string>{escaped}</string>
        <string>--minimized</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    )
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "macos")]
mod platform {
    use std::fs;
    use std::path::PathBuf;

    use super::build_macos_launch_agent_plist;

    const PLIST_FILENAME: &str = "io.entangle.computer-entangle.plist";

    fn plist_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("LaunchAgents")
                .join(PLIST_FILENAME),
        )
    }

    pub fn is_enabled() -> bool {
        plist_path().is_some_and(|p| p.exists())
    }

    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        let path = plist_path().ok_or_else(|| "无法定位 HOME 目录".to_string())?;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 LaunchAgents 目录失败: {e}"))?;
            }
            let plist = build_macos_launch_agent_plist(&exe);
            fs::write(&path, plist).map_err(|e| format!("写入 LaunchAgent 配置失败: {e}"))?;
        } else if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("移除 LaunchAgent 配置失败: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;

    const HKEY_CURRENT_USER: isize = -2147483647; // 0x80000001
    const KEY_READ: u32 = 0x20019;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;
    const ERROR_SUCCESS: i32 = 0;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: isize,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> i32;
        fn RegDeleteValueW(hkey: isize, lp_value_name: *const u16) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "ComputerEntangle";

    pub fn is_enabled() -> bool {
        let subkey = to_wide(RUN_SUBKEY);
        let value_name = to_wide(VALUE_NAME);
        let mut hkey: isize = 0;
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if rc != ERROR_SUCCESS {
            return false;
        }
        let mut reg_type: u32 = 0;
        let mut data_len: u32 = 0;
        let exists = unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                ptr::null_mut(),
                &mut data_len,
            ) == ERROR_SUCCESS
        };
        unsafe {
            RegCloseKey(hkey);
        }
        let _ = std::ptr::null::<c_void>();
        exists
    }

    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        let subkey = to_wide(RUN_SUBKEY);
        let value_name = to_wide(VALUE_NAME);
        let mut hkey: isize = 0;
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("打开开机自启注册表项失败 (code={rc})"));
        }

        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
            let cmd = format!("\"{}\" --minimized", exe.to_string_lossy());
            let wide_cmd = to_wide(&cmd);
            let byte_len = (wide_cmd.len() * 2) as u32;
            let set_rc = unsafe {
                RegSetValueExW(
                    hkey,
                    value_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide_cmd.as_ptr().cast::<u8>(),
                    byte_len,
                )
            };
            if set_rc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("写入开机自启注册表失败 (code={set_rc})"))
            }
        } else {
            let _ = unsafe { RegDeleteValueW(hkey, value_name.as_ptr()) };
            Ok(())
        };

        unsafe {
            RegCloseKey(hkey);
        }
        res
    }
}

/// Build a freedesktop XDG autostart `.desktop` entry pointing to `exe_path` with `--minimized`.
#[cfg(any(target_os = "linux", test))]
pub fn build_linux_desktop_entry(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
        .replace('%', "%%");
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Version=1.0\n\
Name=Computer Entangle\n\
Comment=Low-latency remote desktop host & controller\n\
Exec=\"{escaped}\" --minimized\n\
Terminal=false\n\
StartupNotify=false\n\
X-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;
    use std::path::PathBuf;

    use super::build_linux_desktop_entry;

    const DESKTOP_FILENAME: &str = "computer-entangle.desktop";

    fn desktop_entry_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })?;
        Some(base.join("autostart").join(DESKTOP_FILENAME))
    }

    pub fn is_enabled() -> bool {
        desktop_entry_path().is_some_and(|p| p.exists())
    }

    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        let path = desktop_entry_path().ok_or_else(|| "无法定位 XDG 配置目录".to_string())?;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 XDG autostart 目录失败: {e}"))?;
            }
            let content = build_linux_desktop_entry(&exe);
            fs::write(&path, content).map_err(|e| format!("写入开机自启 .desktop 失败: {e}"))?;
        } else if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("移除开机自启 .desktop 失败: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    pub fn is_enabled() -> bool {
        false
    }

    pub fn set_enabled(_enabled: bool) -> Result<(), String> {
        Err("当前平台暂不支持开机自启".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_escaped_macos_launch_agent_plist() {
        let path = Path::new("/Applications/Computer Entangle & Co.app/Contents/MacOS/entangle-app");
        let plist = build_macos_launch_agent_plist(path);
        assert!(plist.contains("io.entangle.computer-entangle"));
        assert!(plist.contains("--minimized"));
        assert!(plist.contains("Computer Entangle &amp; Co.app"));
    }

    #[test]
    fn generates_valid_escaped_linux_xdg_autostart_desktop_entry() {
        let path = Path::new("/opt/Computer Entangle/entangle-app");
        let entry = build_linux_desktop_entry(path);
        assert!(entry.contains("[Desktop Entry]"));
        assert!(entry.contains("Exec=\"/opt/Computer Entangle/entangle-app\" --minimized"));
        assert!(entry.contains("X-GNOME-Autostart-enabled=true"));
    }
}
