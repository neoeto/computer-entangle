//! Runtime macOS version detection for safe feature gating on macOS 11.7.11+ (Big Sur).
//!
//! Newer macOS frameworks/APIs (`ScreenCaptureKit` 12.3+, `CVBufferCopyAttachment` 12.0+,
//! CoreAudio Process Tap 14.2+) are weak-linked at link time so the binary launches cleanly
//! on macOS 11.7.11+. Every call site guards execution through these runtime checks.

use std::ffi::c_void;
use std::sync::OnceLock;

unsafe extern "C" {
    fn sysctlbyname(
        name: *const std::ffi::c_char,
        oldp: *mut c_void,
        oldlenp: *mut usize,
        newp: *const c_void,
        newlen: usize,
    ) -> i32;
}

/// Returns the running macOS product version as `(major, minor, patch)`, e.g. `(11, 7, 11)`.
pub(crate) fn macos_product_version() -> (u32, u32, u32) {
    static VERSION: OnceLock<(u32, u32, u32)> = OnceLock::new();
    *VERSION.get_or_init(|| {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        let name = c"kern.osproductversion";
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null(),
                0,
            )
        };
        if rc == 0 && len > 0 {
            let end = buf[..len.min(buf.len())]
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(len.min(buf.len()));
            if let Ok(s) = std::str::from_utf8(&buf[..end])
                && let Some(parsed) = parse_version_str(s)
            {
                return parsed;
            }
        }
        // Conservative fallback if sysctl fails: treat as macOS 11.0 so newer APIs are not called.
        (11, 0, 0)
    })
}

/// `ScreenCaptureKit` (`SCStream`) and `CVBufferCopyAttachment` are available on macOS 12.3+.
pub(crate) fn supports_screencapturekit() -> bool {
    macos_product_version() >= (12, 3, 0)
}

/// CoreAudio `AudioHardwareCreateProcessTap` loopback capture requires macOS 14.2+.
pub(crate) fn supports_coreaudio_process_tap() -> bool {
    macos_product_version() >= (14, 2, 0)
}

fn parse_version_str(raw: &str) -> Option<(u32, u32, u32)> {
    let mut parts = raw.trim().split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_version_strings() {
        assert_eq!(parse_version_str("11.7.11"), Some((11, 7, 11)));
        assert_eq!(parse_version_str("12.3"), Some((12, 3, 0)));
        assert_eq!(parse_version_str("15.5\n"), Some((15, 5, 0)));
        assert_eq!(parse_version_str(""), None);
    }

    #[test]
    fn live_macos_version_is_plausible() {
        let (major, _, _) = macos_product_version();
        assert!(major >= 11);
    }
}
