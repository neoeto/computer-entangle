use raw_window_handle::RawWindowHandle;

pub fn refresh_rate(window: &dyn iced::window::Window) -> u8 {
    let Some(hz) = window
        .window_handle()
        .ok()
        .and_then(|h| refresh_hz(h.as_raw()))
    else {
        return 60;
    };
    match hz {
        // Windows reports an integer mode for fractional broadcast rates.
        119.. => 120,
        89.. => 90,
        _ => 60,
    }
}

#[cfg(target_os = "macos")]
fn refresh_hz(handle: RawWindowHandle) -> Option<u32> {
    use objc2::{MainThreadMarker, runtime::NSObjectProtocol, sel};
    use objc2_app_kit::NSView;

    let RawWindowHandle::AppKit(handle) = handle else {
        return None;
    };
    let _main_thread = MainThreadMarker::new()?;
    // Iced runs the callback with a live native window on AppKit's main thread.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let screen = view.window()?.screen()?;
    if !screen.respondsToSelector(sel!(maximumFramesPerSecond)) {
        return None;
    }
    u32::try_from(screen.maximumFramesPerSecond()).ok()
}

#[cfg(target_os = "windows")]
fn refresh_hz(handle: RawWindowHandle) -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
    };

    let RawWindowHandle::Win32(handle) = handle else {
        return None;
    };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // These calls use the live HWND and only write to the sized local structs.
    unsafe {
        let monitor = MonitorFromWindow(handle.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null()
            || GetMonitorInfoW(
                monitor,
                (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>(),
            ) == 0
            || EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0
        {
            return None;
        }
    }
    Some(mode.dmDisplayFrequency)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn refresh_hz(_handle: RawWindowHandle) -> Option<u32> {
    None
}
