//! Native host OS screen locking (used by `auto_lock_on_disconnect` in Phase 4.5).
//!
//! Uses direct OS screen-lock APIs rather than simulated hotkeys so locking works reliably
//! regardless of active IME state, modifier keys, or window focus.

/// Immediately lock the local workstation / desktop session.
pub fn lock_host_screen() -> Result<(), String> {
    platform::lock_screen()
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{CStr, c_char, c_int, c_void};

    const RTLD_LAZY: c_int = 1;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    pub fn lock_screen() -> Result<(), String> {
        let lib_path: &CStr =
            c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
        let sym_name: &CStr = c"SACLockScreenImmediate";

        unsafe {
            let handle = dlopen(lib_path.as_ptr(), RTLD_LAZY);
            if !handle.is_null() {
                let sym = dlsym(handle, sym_name.as_ptr());
                if !sym.is_null() {
                    let func: extern "C" fn() = std::mem::transmute(sym);
                    func();
                    let _ = dlclose(handle);
                    return Ok(());
                }
                let _ = dlclose(handle);
            }
        }

        // Graceful fallback if private framework symbol is unavailable
        let status = std::process::Command::new("/usr/bin/pmset")
            .arg("displaysleepnow")
            .status()
            .map_err(|e| format!("macOS lock screen fallback failed: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("pmset displaysleepnow exited with {status}"))
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn LockWorkStation() -> i32;
    }

    pub fn lock_screen() -> Result<(), String> {
        let ok = unsafe { LockWorkStation() };
        if ok != 0 {
            Ok(())
        } else {
            Err(format!(
                "LockWorkStation failed: {}",
                std::io::Error::last_os_error()
            ))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    pub fn lock_screen() -> Result<(), String> {
        let status = std::process::Command::new("loginctl")
            .arg("lock-session")
            .status()
            .map_err(|e| format!("loginctl lock-session failed: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("loginctl lock-session exited with {status}"))
        }
    }
}
