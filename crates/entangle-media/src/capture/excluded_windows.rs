//! Process-wide registry of native OS window IDs (e.g. macOS `CGWindowID` / `NSWindow.windowNumber`)
//! that should be excluded from host screen capture streams.
//!
//! On Windows, `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` handles capture exclusion
//! directly inside DWM. On macOS 12.3+ (`ScreenCaptureKit`), `NSWindowSharingType::None` is not
//! honored by `SCStream`, so the host capture stream uses this registry to build and dynamically
//! hot-update `SCContentFilter(display:excludingWindows:)`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

struct RegistryState {
    window_ids: BTreeSet<u32>,
    listeners: Vec<Weak<dyn Fn() + Send + Sync>>,
}

static EXCLUDED_GENERATION: AtomicU64 = AtomicU64::new(0);

fn registry() -> &'static Mutex<RegistryState> {
    static REG: OnceLock<Mutex<RegistryState>> = OnceLock::new();
    REG.get_or_init(|| {
        Mutex::new(RegistryState {
            window_ids: BTreeSet::new(),
            listeners: Vec::new(),
        })
    })
}

fn collect_alive_listeners(
    listeners: &mut Vec<Weak<dyn Fn() + Send + Sync>>,
) -> Vec<Arc<dyn Fn() + Send + Sync>> {
    let mut alive = Vec::with_capacity(listeners.len());
    listeners.retain(|w| {
        if let Some(cb) = w.upgrade() {
            alive.push(cb);
            true
        } else {
            false
        }
    });
    alive
}

/// Register a native window ID to exclude from host screen capture streams.
pub fn register_excluded_capture_window(window_id: u32) {
    if window_id == 0 {
        return;
    }
    let callbacks = {
        let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
        let inserted = state.window_ids.insert(window_id);
        if inserted {
            EXCLUDED_GENERATION.fetch_add(1, Ordering::AcqRel);
            collect_alive_listeners(&mut state.listeners)
        } else {
            Vec::new()
        }
    };
    for cb in callbacks {
        cb();
    }
}

/// Unregister a previously excluded native window ID.
pub fn unregister_excluded_capture_window(window_id: u32) {
    if window_id == 0 {
        return;
    }
    let callbacks = {
        let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
        let removed = state.window_ids.remove(&window_id);
        if removed {
            EXCLUDED_GENERATION.fetch_add(1, Ordering::AcqRel);
            collect_alive_listeners(&mut state.listeners)
        } else {
            Vec::new()
        }
    };
    for cb in callbacks {
        cb();
    }
}

/// Bump the exclusion generation and notify active streams (e.g. right after an excluded
/// window becomes onscreen so `SCShareableContent` can observe it immediately).
pub fn notify_excluded_capture_windows_changed() {
    let callbacks = {
        let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
        EXCLUDED_GENERATION.fetch_add(1, Ordering::AcqRel);
        collect_alive_listeners(&mut state.listeners)
    };
    for cb in callbacks {
        cb();
    }
}

/// Current monotonic generation of the excluded window set.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn excluded_capture_windows_generation() -> u64 {
    EXCLUDED_GENERATION.load(Ordering::Acquire)
}

/// Snapshot `(generation, sorted_window_ids)` of currently excluded capture windows.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn excluded_capture_windows_snapshot() -> (u64, Vec<u32>) {
    let state = registry().lock().unwrap_or_else(|e| e.into_inner());
    let generation = EXCLUDED_GENERATION.load(Ordering::Acquire);
    (generation, state.window_ids.iter().copied().collect())
}

/// Subscribe a weak wake callback invoked whenever the excluded window set changes.
/// Callers hold the returned `Arc` for as long as the stream is alive.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn subscribe_excluded_capture_windows<F>(callback: F) -> Arc<dyn Fn() + Send + Sync>
where
    F: Fn() + Send + Sync + 'static,
{
    let arc: Arc<dyn Fn() + Send + Sync> = Arc::new(callback);
    let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
    state.listeners.retain(|w| w.strong_count() > 0);
    state.listeners.push(Arc::downgrade(&arc));
    arc
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn register_unregister_updates_snapshot_and_notifies_listeners() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let _guard = subscribe_excluded_capture_windows(move || {
            hits_cb.fetch_add(1, Ordering::Relaxed);
        });

        let test_id = 0x7FFF_1234;
        let gen0 = excluded_capture_windows_generation();
        register_excluded_capture_window(test_id);
        let (gen1, ids1) = excluded_capture_windows_snapshot();
        assert!(gen1 > gen0);
        assert!(ids1.contains(&test_id));
        assert!(hits.load(Ordering::Relaxed) >= 1);

        // Idempotent re-register should not spuriously bump generation
        register_excluded_capture_window(test_id);
        let gen_dup = excluded_capture_windows_generation();
        assert_eq!(gen_dup, gen1);

        unregister_excluded_capture_window(test_id);
        let (gen2, ids2) = excluded_capture_windows_snapshot();
        assert!(gen2 > gen1);
        assert!(!ids2.contains(&test_id));
    }
}
