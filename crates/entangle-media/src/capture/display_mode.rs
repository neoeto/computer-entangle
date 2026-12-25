//! Host OS display resolution switcher with automatic restore-on-drop safety guard.
//!
//! - macOS: CoreGraphics `CGConfigureDisplayWithDisplayMode` scoped to `kCGConfigureForSession`
//! - Windows: Win32 `ChangeDisplaySettingsExW` temporary session switch (no registry mutation)
//! - Always saves the original mode and restores it automatically on disconnect or `Drop`.

use crate::MediaError;

/// Pure-data representation of an available OS display mode used for candidate scoring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayModeCandidate {
    pub index: usize,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub refresh_hz: f64,
}

/// Pick the best display mode candidate for a requested target physical viewport `(target_w, target_h)`.
/// Strongly prefers exact pixel matches, matching aspect ratios, and >= 59 Hz refresh rates.
pub fn select_best_display_mode(
    candidates: &[DisplayModeCandidate],
    target_w: u32,
    target_h: u32,
    prefer_hidpi_scale: f32,
) -> Option<usize> {
    if candidates.is_empty() || target_w < 640 || target_h < 400 {
        return None;
    }

    let target_aspect = target_w as f64 / target_h as f64;
    let target_area = (target_w as f64) * (target_h as f64);
    let want_hidpi = prefer_hidpi_scale >= 1.5;

    let mut best: Option<(usize, f64)> = None;
    for c in candidates {
        if c.pixel_width < 640 || c.pixel_height < 400 {
            continue;
        }
        let aspect = c.pixel_width as f64 / c.pixel_height as f64;
        let aspect_diff = (aspect - target_aspect).abs() / target_aspect;
        let width_err = ((c.pixel_width as f64 - target_w as f64).abs()) / target_w as f64;
        let height_err = ((c.pixel_height as f64 - target_h as f64).abs()) / target_h as f64;
        let area_ratio = ((c.pixel_width as f64 * c.pixel_height as f64) / target_area)
            .max(target_area / (c.pixel_width as f64 * c.pixel_height as f64));

        // Lower score is better
        let mut score = (width_err + height_err) * 3.0 + aspect_diff * 4.5 + (area_ratio - 1.0) * 1.5;

        // Reward exact pixel match heavily
        if c.pixel_width == target_w && c.pixel_height == target_h {
            score -= 5.0;
        }

        // Prefer smooth >= 59 Hz modes over 24/30 Hz modes
        if c.refresh_hz > 0.1 && c.refresh_hz < 55.0 {
            score += 0.8;
        } else if c.refresh_hz >= 59.0 {
            score -= 0.05;
        }

        // Slightly prefer HiDPI modes when controller itself is HiDPI
        let is_hidpi = c.logical_width > 0 && c.pixel_width > c.logical_width;
        if want_hidpi == is_hidpi {
            score -= 0.08;
        }

        if best.is_none_or(|(_, best_score)| score < best_score) {
            best = Some((c.index, score));
        }
    }

    best.map(|(idx, _)| idx)
}

/// Manages temporary host display resolution switches during an active remote session.
/// Dropping this manager automatically restores any modified display back to its original mode.
pub struct DisplayModeManager {
    inner: platform::PlatformDisplayModeManager,
}

impl DisplayModeManager {
    pub fn new() -> Self {
        Self {
            inner: platform::PlatformDisplayModeManager::new(),
        }
    }

    /// Switch `display_id` to the best OS display mode matching `(target_w, target_h)`.
    /// Returns `Ok(true)` if the OS display mode was actually changed.
    pub fn match_viewport(
        &mut self,
        display_id: u32,
        target_w: u32,
        target_h: u32,
        scale_factor: f32,
    ) -> Result<bool, MediaError> {
        self.inner
            .match_viewport(display_id, target_w, target_h, scale_factor)
    }

    /// Restore all modified displays back to their original pre-session display modes.
    pub fn restore_all(&mut self) {
        self.inner.restore_all();
    }
}

impl Default for DisplayModeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DisplayModeManager {
    fn drop(&mut self) {
        self.restore_all();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr;

    use crate::MediaError;
    use crate::capture::display_mode::{DisplayModeCandidate, select_best_display_mode};

    type CGDirectDisplayID = u32;
    type CGDisplayModeRef = *mut c_void;
    type CGDisplayConfigRef = *mut c_void;
    type CGError = i32;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFTypeRef = *const c_void;

    const K_CG_CONFIGURE_FOR_SESSION: u32 = 1;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCopyDisplayMode(display: CGDirectDisplayID) -> CGDisplayModeRef;
        fn CGDisplayCopyAllDisplayModes(
            display: CGDirectDisplayID,
            options: CFDictionaryRef,
        ) -> CFArrayRef;
        fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetHeight(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
        fn CGDisplayModeGetRefreshRate(mode: CGDisplayModeRef) -> f64;
        fn CGDisplayModeRelease(mode: CGDisplayModeRef);
        fn CGBeginDisplayConfiguration(config: *mut CGDisplayConfigRef) -> CGError;
        fn CGConfigureDisplayWithDisplayMode(
            config: CGDisplayConfigRef,
            display: CGDirectDisplayID,
            mode: CGDisplayModeRef,
            options: CFDictionaryRef,
        ) -> CGError;
        fn CGCompleteDisplayConfiguration(
            config: CGDisplayConfigRef,
            option: u32,
        ) -> CGError;
        fn CGCancelDisplayConfiguration(config: CGDisplayConfigRef) -> CGError;
    }

    struct SavedMode {
        original: CGDisplayModeRef,
        last_applied_px: (u32, u32),
    }

    // CGDisplayModeRef is an immutable CoreFoundation handle safely managed behind our &mut API.
    unsafe impl Send for SavedMode {}

    pub struct PlatformDisplayModeManager {
        saved: HashMap<u32, SavedMode>,
    }

    impl PlatformDisplayModeManager {
        pub fn new() -> Self {
            Self {
                saved: HashMap::new(),
            }
        }

        pub fn match_viewport(
            &mut self,
            display_id: u32,
            target_w: u32,
            target_h: u32,
            scale_factor: f32,
        ) -> Result<bool, MediaError> {
            unsafe {
                let current_mode = CGDisplayCopyDisplayMode(display_id);
                if current_mode.is_null() {
                    return Ok(false);
                }
                let cur_pw = CGDisplayModeGetPixelWidth(current_mode) as u32;
                let cur_ph = CGDisplayModeGetPixelHeight(current_mode) as u32;

                // Already matching target closely -> skip unnecessary display flicker
                if cur_pw.abs_diff(target_w) <= 32 && cur_ph.abs_diff(target_h) <= 32 {
                    CGDisplayModeRelease(current_mode);
                    return Ok(false);
                }

                let modes_arr = CGDisplayCopyAllDisplayModes(display_id, ptr::null());
                if modes_arr.is_null() {
                    CGDisplayModeRelease(current_mode);
                    return Ok(false);
                }

                let count = CFArrayGetCount(modes_arr).max(0) as usize;
                let mut candidates = Vec::with_capacity(count);
                for i in 0..count {
                    let m = CFArrayGetValueAtIndex(modes_arr, i as isize) as CGDisplayModeRef;
                    if m.is_null() {
                        continue;
                    }
                    candidates.push(DisplayModeCandidate {
                        index: i,
                        pixel_width: CGDisplayModeGetPixelWidth(m) as u32,
                        pixel_height: CGDisplayModeGetPixelHeight(m) as u32,
                        logical_width: CGDisplayModeGetWidth(m) as u32,
                        logical_height: CGDisplayModeGetHeight(m) as u32,
                        refresh_hz: CGDisplayModeGetRefreshRate(m),
                    });
                }

                let Some(best_idx) =
                    select_best_display_mode(&candidates, target_w, target_h, scale_factor)
                else {
                    CFRelease(modes_arr);
                    CGDisplayModeRelease(current_mode);
                    return Ok(false);
                };

                let chosen_ref =
                    CFArrayGetValueAtIndex(modes_arr, best_idx as isize) as CGDisplayModeRef;
                let chosen_pw = CGDisplayModeGetPixelWidth(chosen_ref) as u32;
                let chosen_ph = CGDisplayModeGetPixelHeight(chosen_ref) as u32;

                if chosen_pw == cur_pw && chosen_ph == cur_ph {
                    CFRelease(modes_arr);
                    CGDisplayModeRelease(current_mode);
                    return Ok(false);
                }
                if let Some(prev) = self.saved.get(&display_id)
                    && prev.last_applied_px == (chosen_pw, chosen_ph)
                {
                    CFRelease(modes_arr);
                    CGDisplayModeRelease(current_mode);
                    return Ok(false);
                }

                // Preserve the very first original mode before switching
                let saved_entry = self.saved.entry(display_id).or_insert(SavedMode {
                    original: current_mode,
                    last_applied_px: (cur_pw, cur_ph),
                });
                let retained_original_now = ptr::eq(saved_entry.original, current_mode);

                let applied = apply_mode(display_id, chosen_ref);
                CFRelease(modes_arr);
                if !retained_original_now {
                    CGDisplayModeRelease(current_mode);
                }

                if applied {
                    if let Some(entry) = self.saved.get_mut(&display_id) {
                        entry.last_applied_px = (chosen_pw, chosen_ph);
                    }
                    tracing::info!(
                        "switched macOS display {display_id} mode to {chosen_pw}x{chosen_ph} (target {target_w}x{target_h})"
                    );
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }

        pub fn restore_all(&mut self) {
            for (display_id, saved) in self.saved.drain() {
                unsafe {
                    let _ = apply_mode(display_id, saved.original);
                    CGDisplayModeRelease(saved.original);
                }
                tracing::info!("restored macOS display {display_id} original resolution");
            }
        }
    }

    unsafe fn apply_mode(display_id: CGDirectDisplayID, mode: CGDisplayModeRef) -> bool {
        let mut config: CGDisplayConfigRef = ptr::null_mut();
        if unsafe { CGBeginDisplayConfiguration(&mut config) } != 0 || config.is_null() {
            return false;
        }
        if unsafe { CGConfigureDisplayWithDisplayMode(config, display_id, mode, ptr::null()) } != 0
        {
            unsafe { CGCancelDisplayConfiguration(config) };
            return false;
        }
        unsafe { CGCompleteDisplayConfiguration(config, K_CG_CONFIGURE_FOR_SESSION) == 0 }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::collections::HashMap;
    use std::ptr;

    use crate::MediaError;
    use crate::capture::display_mode::{DisplayModeCandidate, select_best_display_mode};

    const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;
    const DM_PELSWIDTH: u32 = 0x0008_0000;
    const DM_PELSHEIGHT: u32 = 0x0010_0000;
    const DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;
    const DISP_CHANGE_SUCCESSFUL: i32 = 0;
    const CDS_FULLSCREEN: u32 = 0x0000_0004;

    #[repr(C)]
    #[derive(Clone)]
    struct DevModeW {
        dm_device_name: [u16; 32],
        dm_spec_version: u16,
        dm_driver_version: u16,
        dm_size: u16,
        dm_driver_extra: u16,
        dm_fields: u32,
        dm_position_x: i32,
        dm_position_y: i32,
        dm_display_orientation: u32,
        dm_display_fixed_output: u32,
        dm_color: i16,
        dm_duplex: i16,
        dm_y_resolution: i16,
        dm_tt_option: i16,
        dm_collate: i16,
        dm_form_name: [u16; 32],
        dm_log_pixels: u16,
        dm_bits_per_pel: u32,
        dm_pels_width: u32,
        dm_pels_height: u32,
        dm_display_flags: u32,
        dm_display_frequency: u32,
        dm_icm_method: u32,
        dm_icm_intent: u32,
        dm_media_type: u32,
        dm_dither_type: u32,
        dm_reserved1: u32,
        dm_reserved2: u32,
        dm_panning_width: u32,
        dm_panning_height: u32,
    }

    impl Default for DevModeW {
        fn default() -> Self {
            let mut dm: Self = unsafe { std::mem::zeroed() };
            dm.dm_size = std::mem::size_of::<Self>() as u16;
            dm
        }
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplaySettingsW(
            device_name: *const u16,
            mode_num: u32,
            dev_mode: *mut DevModeW,
        ) -> i32;
        fn ChangeDisplaySettingsExW(
            device_name: *const u16,
            dev_mode: *const DevModeW,
            hwnd: *mut std::ffi::c_void,
            flags: u32,
            lparam: *mut std::ffi::c_void,
        ) -> i32;
    }

    pub struct PlatformDisplayModeManager {
        saved: HashMap<u32, (DevModeW, (u32, u32))>,
    }

    impl PlatformDisplayModeManager {
        pub fn new() -> Self {
            Self {
                saved: HashMap::new(),
            }
        }

        pub fn match_viewport(
            &mut self,
            display_id: u32,
            target_w: u32,
            target_h: u32,
            scale_factor: f32,
        ) -> Result<bool, MediaError> {
            unsafe {
                let mut current = DevModeW::default();
                if EnumDisplaySettingsW(ptr::null(), ENUM_CURRENT_SETTINGS, &mut current) == 0 {
                    return Ok(false);
                }
                if current.dm_pels_width.abs_diff(target_w) <= 32
                    && current.dm_pels_height.abs_diff(target_h) <= 32
                {
                    return Ok(false);
                }

                let mut modes: Vec<DevModeW> = Vec::new();
                let mut candidates = Vec::new();
                let mut idx = 0u32;
                loop {
                    let mut dm = DevModeW::default();
                    if EnumDisplaySettingsW(ptr::null(), idx, &mut dm) == 0 {
                        break;
                    }
                    if dm.dm_bits_per_pel >= 24 {
                        candidates.push(DisplayModeCandidate {
                            index: modes.len(),
                            pixel_width: dm.dm_pels_width,
                            pixel_height: dm.dm_pels_height,
                            logical_width: dm.dm_pels_width,
                            logical_height: dm.dm_pels_height,
                            refresh_hz: dm.dm_display_frequency as f64,
                        });
                        modes.push(dm);
                    }
                    idx += 1;
                }

                let Some(best_idx) =
                    select_best_display_mode(&candidates, target_w, target_h, scale_factor)
                else {
                    return Ok(false);
                };

                let mut chosen = modes[best_idx].clone();
                if chosen.dm_pels_width == current.dm_pels_width
                    && chosen.dm_pels_height == current.dm_pels_height
                {
                    return Ok(false);
                }
                chosen.dm_fields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;

                self.saved
                    .entry(display_id)
                    .or_insert_with(|| (current.clone(), (current.dm_pels_width, current.dm_pels_height)));

                let res = ChangeDisplaySettingsExW(
                    ptr::null(),
                    &chosen,
                    ptr::null_mut(),
                    CDS_FULLSCREEN,
                    ptr::null_mut(),
                );
                if res == DISP_CHANGE_SUCCESSFUL {
                    if let Some(entry) = self.saved.get_mut(&display_id) {
                        entry.1 = (chosen.dm_pels_width, chosen.dm_pels_height);
                    }
                    tracing::info!(
                        "switched Windows display {display_id} mode to {}x{} (target {target_w}x{target_h})",
                        chosen.dm_pels_width,
                        chosen.dm_pels_height
                    );
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }

        pub fn restore_all(&mut self) {
            for (display_id, (orig, _)) in self.saved.drain() {
                unsafe {
                    let _ = ChangeDisplaySettingsExW(
                        ptr::null(),
                        &orig,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                    );
                }
                tracing::info!("restored Windows display {display_id} original resolution");
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use crate::MediaError;

    pub struct PlatformDisplayModeManager;

    impl PlatformDisplayModeManager {
        pub fn new() -> Self {
            Self
        }

        pub fn match_viewport(
            &mut self,
            _display_id: u32,
            _target_w: u32,
            _target_h: u32,
            _scale_factor: f32,
        ) -> Result<bool, MediaError> {
            Ok(false)
        }

        pub fn restore_all(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_exact_resolution_and_60hz_over_30hz() {
        let modes = vec![
            DisplayModeCandidate {
                index: 0,
                pixel_width: 3840,
                pixel_height: 2160,
                logical_width: 1920,
                logical_height: 1080,
                refresh_hz: 60.0,
            },
            DisplayModeCandidate {
                index: 1,
                pixel_width: 1920,
                pixel_height: 1080,
                logical_width: 1920,
                logical_height: 1080,
                refresh_hz: 30.0,
            },
            DisplayModeCandidate {
                index: 2,
                pixel_width: 1920,
                pixel_height: 1080,
                logical_width: 1920,
                logical_height: 1080,
                refresh_hz: 60.0,
            },
            DisplayModeCandidate {
                index: 3,
                pixel_width: 2560,
                pixel_height: 1440,
                logical_width: 2560,
                logical_height: 1440,
                refresh_hz: 60.0,
            },
        ];

        assert_eq!(select_best_display_mode(&modes, 1920, 1080, 1.0), Some(2));
        assert_eq!(select_best_display_mode(&modes, 2560, 1440, 1.0), Some(3));
        assert_eq!(select_best_display_mode(&modes, 3840, 2160, 2.0), Some(0));
    }
}
