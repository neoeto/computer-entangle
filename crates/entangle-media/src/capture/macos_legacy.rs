//! Legacy macOS (< 12.3, including macOS 11.7.11 Big Sur) hardware-accelerated screen capture
//! stream backed by `CGDisplayStreamCreateWithDispatchQueue` + `IOSurface`.
//!
//! `CGDisplayStream` symbols are resolved dynamically via `dlsym` so builds remain compatible
//! with future macOS SDKs while delivering full 30–60 FPS GPU-backed capture with cursor on
//! macOS 11.x and 12.0–12.2.

use std::ffi::{c_char, c_void};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use block2::RcBlock;

use crate::MediaError;
use crate::capture::{CaptureStream, CapturedFrame, NextFrame};

const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;
const PIXEL_FORMAT_BGRA: i32 = i32::from_be_bytes(*b"BGRA");
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
const K_IOSURFACE_LOCK_READ_ONLY: u32 = 0x0000_0001;
const FRAME_STATUS_COMPLETE: i32 = 0;
const FRAME_STATUS_STOPPED: i32 = 3;
const MAX_POOL_BUFFERS: usize = 3;

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanFalse: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;

    fn CFNumberCreate(
        allocator: *const c_void,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> *const c_void;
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

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetWidth(buffer: *mut c_void) -> usize;
    fn IOSurfaceGetHeight(buffer: *mut c_void) -> usize;
    fn IOSurfaceGetBytesPerRow(buffer: *mut c_void) -> usize;
    fn IOSurfaceGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
}

type CgDisplayStreamCreateFn = unsafe extern "C" fn(
    display: u32,
    output_width: usize,
    output_height: usize,
    pixel_format: i32,
    properties: *const c_void,
    queue: *mut c_void,
    handler: *const c_void,
) -> *mut c_void;
type CgDisplayStreamStartFn = unsafe extern "C" fn(stream: *mut c_void) -> i32;
type CgDisplayStreamStopFn = unsafe extern "C" fn(stream: *mut c_void) -> i32;

struct CgDisplayStreamApi {
    create: CgDisplayStreamCreateFn,
    start: CgDisplayStreamStartFn,
    stop: CgDisplayStreamStopFn,
    key_show_cursor: *const c_void,
    key_min_frame_time: *const c_void,
    key_queue_depth: *const c_void,
}

impl CgDisplayStreamApi {
    fn load() -> Option<Self> {
        unsafe {
            let create_ptr = dlsym(RTLD_DEFAULT, c"CGDisplayStreamCreateWithDispatchQueue".as_ptr());
            let start_ptr = dlsym(RTLD_DEFAULT, c"CGDisplayStreamStart".as_ptr());
            let stop_ptr = dlsym(RTLD_DEFAULT, c"CGDisplayStreamStop".as_ptr());
            let show_cursor_sym = dlsym(RTLD_DEFAULT, c"kCGDisplayStreamShowCursor".as_ptr());
            let min_frame_time_sym =
                dlsym(RTLD_DEFAULT, c"kCGDisplayStreamMinimumFrameTime".as_ptr());
            let queue_depth_sym = dlsym(RTLD_DEFAULT, c"kCGDisplayStreamQueueDepth".as_ptr());

            if create_ptr.is_null()
                || start_ptr.is_null()
                || stop_ptr.is_null()
                || show_cursor_sym.is_null()
                || min_frame_time_sym.is_null()
                || queue_depth_sym.is_null()
            {
                return None;
            }

            let key_show_cursor = *(show_cursor_sym as *const *const c_void);
            let key_min_frame_time = *(min_frame_time_sym as *const *const c_void);
            let key_queue_depth = *(queue_depth_sym as *const *const c_void);
            if key_show_cursor.is_null()
                || key_min_frame_time.is_null()
                || key_queue_depth.is_null()
            {
                return None;
            }

            Some(Self {
                create: std::mem::transmute::<*mut c_void, CgDisplayStreamCreateFn>(create_ptr),
                start: std::mem::transmute::<*mut c_void, CgDisplayStreamStartFn>(start_ptr),
                stop: std::mem::transmute::<*mut c_void, CgDisplayStreamStopFn>(stop_ptr),
                key_show_cursor,
                key_min_frame_time,
                key_queue_depth,
            })
        }
    }
}

struct PendingFrame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

struct MailboxState {
    latest: Option<PendingFrame>,
    stopped: bool,
}

struct SharedState {
    mailbox: Mutex<MailboxState>,
    ready: Condvar,
    pool: Mutex<Vec<Vec<u8>>>,
}

impl SharedState {
    fn take_buffer(&self, needed: usize) -> Vec<u8> {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let mut buf = pool.pop().unwrap_or_default();
        buf.clear();
        if buf.capacity() < needed {
            buf.reserve(needed - buf.capacity());
        }
        buf
    }

    fn recycle(&self, mut buf: Vec<u8>) {
        buf.clear();
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < MAX_POOL_BUFFERS {
            pool.push(buf);
        }
    }
}

/// Hardware-backed `CGDisplayStream` capture stream for macOS 11.x and 12.0–12.2.
pub(crate) struct CgDisplayStreamCapture {
    display_id: u32,
    stream: *mut c_void,
    queue: *mut c_void,
    stop_fn: CgDisplayStreamStopFn,
    _handler: RcBlock<dyn Fn(i32, u64, *mut c_void, *mut c_void)>,
    shared: Arc<SharedState>,
    received_any: bool,
}

// Safety: `CGDisplayStreamRef` and `dispatch_queue_t` are owned exclusively by this struct
// and only manipulated from `Drop` / GCD's dedicated serial queue.
unsafe impl Send for CgDisplayStreamCapture {}

pub(crate) fn open_cg_display_stream(
    display_id: u32,
    width: u32,
    height: u32,
    max_fps: u8,
) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
    let Some(api) = CgDisplayStreamApi::load() else {
        tracing::warn!("CGDisplayStream symbols unavailable; falling back to single-frame capture");
        return Ok(None);
    };

    let out_w = width.max(2) as usize;
    let out_h = height.max(2) as usize;
    let fps = max_fps.clamp(5, 120) as f64;
    let min_frame_time: f64 = 1.0 / fps;
    let queue_depth: i32 = 3;

    let shared = Arc::new(SharedState {
        mailbox: Mutex::new(MailboxState {
            latest: None,
            stopped: false,
        }),
        ready: Condvar::new(),
        pool: Mutex::new(Vec::with_capacity(MAX_POOL_BUFFERS)),
    });

    let cb_shared = Arc::clone(&shared);
    let handler = RcBlock::new(
        move |status: i32, _display_time: u64, surface: *mut c_void, _update: *mut c_void| {
            if status == FRAME_STATUS_STOPPED {
                let mut state = cb_shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
                state.stopped = true;
                cb_shared.ready.notify_all();
                return;
            }
            if status != FRAME_STATUS_COMPLETE || surface.is_null() {
                return;
            }
            let copied = unsafe { copy_iosurface_bgra_to_rgba(surface, &cb_shared) };
            if let Some(frame) = copied {
                let evicted = {
                    let mut state = cb_shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = state.latest.replace(frame);
                    cb_shared.ready.notify_one();
                    prev
                };
                if let Some(old) = evicted {
                    cb_shared.recycle(old.rgba);
                }
            }
        },
    );

    let queue = unsafe { dispatch_queue_create(c"io.entangle.cgdisplaystream".as_ptr(), std::ptr::null()) };
    if queue.is_null() {
        return Err(MediaError::Capture(
            "failed to create GCD queue for CGDisplayStream".into(),
        ));
    }

    let stream = unsafe {
        let cf_min_time = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_FLOAT64_TYPE,
            (&raw const min_frame_time).cast(),
        );
        let cf_depth = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            (&raw const queue_depth).cast(),
        );
        let keys = [
            api.key_show_cursor,
            api.key_min_frame_time,
            api.key_queue_depth,
        ];
        let values = [kCFBooleanFalse, cf_min_time, cf_depth];
        let props = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast(),
        );

        let stream = (api.create)(
            display_id,
            out_w,
            out_h,
            PIXEL_FORMAT_BGRA,
            props,
            queue,
            RcBlock::as_ptr(&handler).cast(),
        );

        if !props.is_null() {
            CFRelease(props);
        }
        if !cf_min_time.is_null() {
            CFRelease(cf_min_time);
        }
        if !cf_depth.is_null() {
            CFRelease(cf_depth);
        }
        stream
    };

    if stream.is_null() {
        unsafe { dispatch_release(queue) };
        return Err(MediaError::PermissionDenied(
            "CGDisplayStreamCreateWithDispatchQueue returned NULL (check Screen Recording permission)"
                .into(),
        ));
    }

    let start_err = unsafe { (api.start)(stream) };
    if start_err != 0 {
        unsafe {
            CFRelease(stream);
            dispatch_release(queue);
        }
        return Err(MediaError::Capture(format!(
            "CGDisplayStreamStart failed with CGError={start_err}"
        )));
    }

    tracing::info!(
        "started legacy macOS CGDisplayStream capture for display {display_id} ({out_w}x{out_h}, cap {max_fps} fps)"
    );

    Ok(Some(Box::new(CgDisplayStreamCapture {
        display_id,
        stream,
        queue,
        stop_fn: api.stop,
        _handler: handler,
        shared,
        received_any: false,
    })))
}

unsafe fn copy_iosurface_bgra_to_rgba(
    surface: *mut c_void,
    shared: &SharedState,
) -> Option<PendingFrame> {
    if unsafe { IOSurfaceLock(surface, K_IOSURFACE_LOCK_READ_ONLY, std::ptr::null_mut()) } != 0 {
        return None;
    }

    let result = (|| {
        let width = unsafe { IOSurfaceGetWidth(surface) };
        let height = unsafe { IOSurfaceGetHeight(surface) };
        let bytes_per_row = unsafe { IOSurfaceGetBytesPerRow(surface) };
        let base = unsafe { IOSurfaceGetBaseAddress(surface) } as *const u8;
        let row_bytes = width.checked_mul(4)?;
        if width == 0 || height == 0 || base.is_null() || bytes_per_row < row_bytes {
            return None;
        }
        let total = row_bytes.checked_mul(height)?;
        let mut rgba = shared.take_buffer(total);
        rgba.resize(total, 0);

        for y in 0..height {
            let src_row = unsafe { std::slice::from_raw_parts(base.add(y * bytes_per_row), row_bytes) };
            let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
            for (src_px, dst_px) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
                dst_px[3] = src_px[3];
            }
        }

        Some(PendingFrame {
            width: width as u32,
            height: height as u32,
            rgba,
        })
    })();

    unsafe {
        let _ = IOSurfaceUnlock(surface, K_IOSURFACE_LOCK_READ_ONLY, std::ptr::null_mut());
    }
    result
}

impl CaptureStream for CgDisplayStreamCapture {
    fn next_frame(&mut self, timeout: Duration, pts_us: u64) -> Result<NextFrame, MediaError> {
        let effective_timeout = if self.received_any {
            timeout
        } else {
            timeout.min(Duration::from_millis(120))
        };

        let mut state = self
            .shared
            .mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state.latest.is_none() && !state.stopped {
            let (guard, _) = self
                .shared
                .ready
                .wait_timeout(state, effective_timeout)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }

        if let Some(frame) = state.latest.take() {
            self.received_any = true;
            return Ok(NextFrame::Frame(CapturedFrame {
                display_id: self.display_id,
                width: frame.width,
                height: frame.height,
                pts_us,
                rgba: frame.rgba,
            }));
        }

        if state.stopped {
            return Err(MediaError::Capture(
                "CGDisplayStream stopped (e.g. display mode changed)".into(),
            ));
        }

        drop(state);
        if !self.received_any
            && let Ok(initial) = super::native::capture_single_monitor(self.display_id, pts_us)
        {
            self.received_any = true;
            return Ok(NextFrame::Frame(initial));
        }
        Ok(NextFrame::Timeout)
    }

    fn recycle_buffer(&self, buf: Vec<u8>) {
        self.shared.recycle(buf);
    }

    fn display_id(&self) -> u32 {
        self.display_id
    }
}

impl Drop for CgDisplayStreamCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.stop_fn)(self.stream);
        }
        // Apple requires waiting for the `Stopped` callback before releasing the stream.
        let state = self
            .shared
            .mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !state.stopped {
            let _ = self
                .shared
                .ready
                .wait_timeout(state, Duration::from_millis(500));
        }
        unsafe {
            CFRelease(self.stream);
            dispatch_release(self.queue);
        }
    }
}
