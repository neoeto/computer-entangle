//! OS permission inspection and system settings helpers (macOS Screen Recording & Accessibility).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionStatus {
    pub screen_recording: bool,
    pub accessibility: bool,
}

impl PermissionStatus {
    pub fn all_granted(&self) -> bool {
        self.screen_recording && self.accessibility
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: *const c_void;
        #[cfg(test)]
        static kCFBooleanFalse: *const c_void;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;

        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        static kAXTrustedCheckOptionPrompt: *const c_void;
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }

    pub fn preflight_screen_recording() -> bool {
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    pub fn request_screen_recording() -> bool {
        unsafe { CGRequestScreenCaptureAccess() }
    }

    pub fn is_accessibility_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    /// Ask macOS TCC to register the current executable in Accessibility and show the system prompt.
    pub fn request_accessibility(prompt: bool) -> bool {
        unsafe {
            let prompt_val = if prompt {
                kCFBooleanTrue
            } else {
                #[cfg(test)]
                {
                    kCFBooleanFalse
                }
                #[cfg(not(test))]
                {
                    return AXIsProcessTrusted();
                }
            };
            let keys = [kAXTrustedCheckOptionPrompt];
            let values = [prompt_val];
            let options = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            );
            if options.is_null() {
                return AXIsProcessTrusted();
            }
            let trusted = AXIsProcessTrustedWithOptions(options);
            CFRelease(options);
            trusted
        }
    }
}

#[cfg(target_os = "macos")]
pub fn check_permissions() -> PermissionStatus {
    PermissionStatus {
        screen_recording: macos::preflight_screen_recording(),
        accessibility: macos::is_accessibility_trusted(),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn check_permissions() -> PermissionStatus {
    PermissionStatus {
        screen_recording: true,
        accessibility: true,
    }
}

/// Request macOS screen capture permission prompt or open the relevant Privacy pane.
pub fn open_screen_recording_settings() {
    #[cfg(target_os = "macos")]
    {
        let _ = macos::request_screen_recording();
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .spawn();
    }
}

/// Request macOS Accessibility permission (registering the current binary with TCC) and open the Privacy pane.
pub fn open_accessibility_settings() {
    #[cfg(target_os = "macos")]
    {
        let _ = macos::request_accessibility(true);
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn accessibility_options_ffi_matches_preflight() {
        let direct = macos::is_accessibility_trusted();
        let with_opts = macos::request_accessibility(false);
        assert_eq!(direct, with_opts);
    }
}
