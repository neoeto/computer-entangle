//! Native macOS 12.3+ `ScreenCaptureKit` (`SCStream`) hardware capture stream with per-window
//! exclusion (`SCContentFilter(display:excludingWindows:)` + live `updateContentFilter:` hot reload).
//!
//! Why native `SCStream` instead of `xcap`'s wrapper on macOS 12.3+:
//! - Modern macOS `ScreenCaptureKit` ignores legacy `NSWindowSharingType::None`; only windows
//!   explicitly listed in `SCContentFilter.excludingWindows` are omitted from captured frames.
//! - `xcap` only exposes all-or-nothing process-level exclusion (`excludes_own_windows`), which
//!   would also hide Entangle's main window and remote-support chat window.
//! - Excluding only registered overlay window IDs (e.g. host border glow & screen annotations)
//!   keeps the controller video completely clean AND prevents glow animations from waking up the
//!   compositor and triggering redundant 60fps encoding on an otherwise static desktop.
//!
//! Loaded dynamically via `dlopen` + `AnyClass::get` so the binary stays 100% compatible with
//! macOS 11.0+ (Big Sur) via `-weak_framework ScreenCaptureKit`.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{Encode, Encoding, msg_send, sel};

use crate::MediaError;
use crate::capture::excluded_windows::{
    excluded_capture_windows_generation, excluded_capture_windows_snapshot,
    subscribe_excluded_capture_windows,
};
use crate::capture::{CaptureStream, CapturedFrame, NextFrame};

const RTLD_LAZY: i32 = 0x1;
const RTLD_GLOBAL: i32 = 0x8;
const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;

const K_CV_PIXEL_FORMAT_32_BGRA: u32 = 0x4247_5241; // 'BGRA'
const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
const SC_STREAM_OUTPUT_TYPE_SCREEN: isize = 0;
const SC_FRAME_STATUS_COMPLETE: isize = 0;
const MAX_POOL_BUFFERS: usize = 3;
const FILTER_RETRY_INTERVAL: Duration = Duration::from_millis(45);
const MAX_FILTER_RETRIES: u8 = 5;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING],
    );
}

type CFTypeRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CMSampleBufferRef = *const c_void;
type CVPixelBufferRef = *mut c_void;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_sync_f(
        queue: *mut c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_release(object: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFArrayCreate(
        allocator: *const c_void,
        values: *const *const c_void,
        num_values: isize,
        callbacks: *const c_void,
    ) -> CFArrayRef;
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetSampleAttachmentsArray(
        sbuf: CMSampleBufferRef,
        create_if_necessary: u8,
    ) -> CFArrayRef;
    fn CMSampleBufferGetImageBuffer(sbuf: CMSampleBufferRef) -> CVPixelBufferRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferLockBaseAddress(pixel_buffer: CVPixelBufferRef, lock_flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pixel_buffer: CVPixelBufferRef, unlock_flags: u64) -> i32;
    fn CVPixelBufferGetWidth(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBytesPerRow(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBaseAddress(pixel_buffer: CVPixelBufferRef) -> *mut c_void;
}

struct ScKitClasses {
    shareable_content: &'static AnyClass,
    content_filter: &'static AnyClass,
    stream_config: &'static AnyClass,
    stream: &'static AnyClass,
    frame_info_status_key: *const c_void,
}

// Safety: Objective-C class pointers and framework static string constants live for `'static`.
unsafe impl Send for ScKitClasses {}
unsafe impl Sync for ScKitClasses {}

fn load_sck_classes() -> Option<&'static ScKitClasses> {
    static CLASSES: OnceLock<Option<ScKitClasses>> = OnceLock::new();
    CLASSES
        .get_or_init(|| unsafe {
            let _ = dlopen(
                c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit".as_ptr(),
                RTLD_LAZY | RTLD_GLOBAL,
            );
            let shareable_content = AnyClass::get(c"SCShareableContent")?;
            let content_filter = AnyClass::get(c"SCContentFilter")?;
            let stream_config = AnyClass::get(c"SCStreamConfiguration")?;
            let stream = AnyClass::get(c"SCStream")?;
            let status_sym = dlsym(RTLD_DEFAULT, c"SCStreamFrameInfoStatus".as_ptr());
            let frame_info_status_key = if status_sym.is_null() {
                ptr::null()
            } else {
                *(status_sym as *const *const c_void)
            };
            Some(ScKitClasses {
                shareable_content,
                content_filter,
                stream_config,
                stream,
                frame_info_status_key,
            })
        })
        .as_ref()
}

struct PendingFrame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    processing_time: Duration,
}

struct MailboxState {
    latest: Option<PendingFrame>,
    stopped: bool,
    stop_reason: Option<String>,
}

struct SharedState {
    mailbox: Mutex<MailboxState>,
    ready: Condvar,
    pool: Mutex<Vec<Vec<u8>>>,
    frame_info_status_key: *const c_void,
}

// Safety: `frame_info_status_key` is a process-lifetime constant `CFStringRef`.
unsafe impl Send for SharedState {}
unsafe impl Sync for SharedState {}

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

fn delegate_class() -> Option<&'static AnyClass> {
    static CLS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLS.get_or_init(|| {
        if let Some(existing) = AnyClass::get(c"EntangleSCStreamDelegate") {
            return Some(existing);
        }
        let superclass = AnyClass::get(c"NSObject")?;
        let mut builder = ClassBuilder::new(c"EntangleSCStreamDelegate", superclass)?;
        builder.add_ivar::<*mut c_void>(c"_ctx");
        unsafe {
            builder.add_method(
                sel!(stream:didOutputSampleBuffer:ofType:),
                handle_did_output_sample_buffer
                    as unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, CMSampleBufferRef, isize),
            );
            builder.add_method(
                sel!(stream:didStopWithError:),
                handle_did_stop_with_error
                    as unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
        }
        Some(builder.register())
    })
}

unsafe fn load_delegate_shared(obj: &AnyObject) -> Option<&SharedState> {
    let cls = obj.class();
    let ivar = cls.instance_variable(c"_ctx")?;
    let ptr = unsafe { *ivar.load::<*mut c_void>(obj) };
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &*(ptr as *const SharedState) })
    }
}

unsafe extern "C" fn handle_did_output_sample_buffer(
    this: *mut AnyObject,
    _cmd: Sel,
    _stream: *mut AnyObject,
    sample_buffer: CMSampleBufferRef,
    output_type: isize,
) {
    if output_type != SC_STREAM_OUTPUT_TYPE_SCREEN || sample_buffer.is_null() {
        return;
    }
    let Some(obj) = (unsafe { this.as_ref() }) else {
        return;
    };
    let Some(shared) = (unsafe { load_delegate_shared(obj) }) else {
        return;
    };

    // Ignore non-complete frames (Idle, Blank, Suspended, Stopped) so static screens emit 0 frames.
    if !shared.frame_info_status_key.is_null() {
        let attachments = unsafe { CMSampleBufferGetSampleAttachmentsArray(sample_buffer, 0) };
        if !attachments.is_null() && unsafe { CFArrayGetCount(attachments) } > 0 {
            let dict = unsafe { CFArrayGetValueAtIndex(attachments, 0) } as CFDictionaryRef;
            if !dict.is_null() {
                let val = unsafe { CFDictionaryGetValue(dict, shared.frame_info_status_key) };
                if !val.is_null() {
                    let status: isize = unsafe { msg_send![val as *const AnyObject, integerValue] };
                    if status != SC_FRAME_STATUS_COMPLETE {
                        return;
                    }
                }
            }
        }
    }

    let pixel_buf = unsafe { CMSampleBufferGetImageBuffer(sample_buffer) };
    if pixel_buf.is_null() {
        return;
    }

    let started = Instant::now();
    let Some(frame) = (unsafe { copy_pixel_buffer_bgra_to_rgba(pixel_buf, shared, started) })
    else {
        return;
    };

    let evicted = {
        let mut state = shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped {
            Some(frame)
        } else {
            let prev = state.latest.replace(frame);
            shared.ready.notify_one();
            prev
        }
    };
    if let Some(old) = evicted {
        shared.recycle(old.rgba);
    }
}

unsafe extern "C" fn handle_did_stop_with_error(
    this: *mut AnyObject,
    _cmd: Sel,
    _stream: *mut AnyObject,
    error: *mut AnyObject,
) {
    let Some(obj) = (unsafe { this.as_ref() }) else {
        return;
    };
    let Some(shared) = (unsafe { load_delegate_shared(obj) }) else {
        return;
    };
    let reason = unsafe { describe_ns_error(error) };
    let mut state = shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
    state.stopped = true;
    state.stop_reason = reason;
    shared.ready.notify_all();
}

unsafe fn copy_pixel_buffer_bgra_to_rgba(
    pixel_buf: CVPixelBufferRef,
    shared: &SharedState,
    started: Instant,
) -> Option<PendingFrame> {
    if unsafe { CVPixelBufferLockBaseAddress(pixel_buf, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY) } != 0 {
        return None;
    }

    let result = (|| {
        let width = unsafe { CVPixelBufferGetWidth(pixel_buf) };
        let height = unsafe { CVPixelBufferGetHeight(pixel_buf) };
        let bytes_per_row = unsafe { CVPixelBufferGetBytesPerRow(pixel_buf) };
        let base = unsafe { CVPixelBufferGetBaseAddress(pixel_buf) } as *const u8;
        let row_bytes = width.checked_mul(4)?;
        if width == 0 || height == 0 || base.is_null() || bytes_per_row < row_bytes {
            return None;
        }
        let total = row_bytes.checked_mul(height)?;
        let mut rgba = shared.take_buffer(total);
        // Write directly into spare capacity without a redundant 24–60 MB zero-fill pass.
        let dst = &mut rgba.spare_capacity_mut()[..total];

        for y in 0..height {
            let src_row =
                unsafe { std::slice::from_raw_parts(base.add(y * bytes_per_row), row_bytes) };
            let dst_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];
            bgra_row_to_rgba_uninit(src_row, dst_row);
        }
        // SAFETY: Every byte in `0..total` was initialized row-by-row above.
        unsafe { rgba.set_len(total) };

        Some(PendingFrame {
            width: width as u32,
            height: height as u32,
            rgba,
            processing_time: started.elapsed(),
        })
    })();

    unsafe {
        let _ = CVPixelBufferUnlockBaseAddress(pixel_buf, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
    }
    result
}

#[inline]
fn bgra_row_to_rgba_uninit(src: &[u8], dst: &mut [std::mem::MaybeUninit<u8>]) {
    debug_assert_eq!(src.len(), dst.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{uint8x16x4_t, vld4q_u8, vst4q_u8};
        let len = src.len();
        let mut offset = 0usize;
        while offset + 64 <= len {
            unsafe {
                let bgra = vld4q_u8(src.as_ptr().add(offset));
                let rgba = uint8x16x4_t(bgra.2, bgra.1, bgra.0, bgra.3);
                vst4q_u8(dst.as_mut_ptr().add(offset).cast::<u8>(), rgba);
            }
            offset += 64;
        }
        if offset < len {
            bgra_row_to_rgba_scalar_uninit(&src[offset..], &mut dst[offset..]);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        bgra_row_to_rgba_scalar_uninit(src, dst);
    }
}

#[inline]
fn bgra_row_to_rgba_scalar_uninit(src: &[u8], dst: &mut [std::mem::MaybeUninit<u8>]) {
    let mut offset = 0usize;
    while offset + 4 <= src.len() {
        dst[offset].write(src[offset + 2]);
        dst[offset + 1].write(src[offset + 1]);
        dst[offset + 2].write(src[offset]);
        dst[offset + 3].write(src[offset + 3]);
        offset += 4;
    }
}

unsafe fn describe_ns_error(error: *mut AnyObject) -> Option<String> {
    if error.is_null() {
        return None;
    }
    let code: isize = unsafe { msg_send![error, code] };
    let desc_obj: *mut AnyObject = unsafe { msg_send![error, localizedDescription] };
    let desc = if !desc_obj.is_null() {
        let cstr: *const c_char = unsafe { msg_send![desc_obj, UTF8String] };
        if !cstr.is_null() {
            unsafe { CStr::from_ptr(cstr) }
                .to_string_lossy()
                .into_owned()
        } else {
            format!("NSError({code})")
        }
    } else {
        format!("NSError({code})")
    };
    Some(format!("{desc} (code={code})"))
}

fn classify_sck_error(msg: String) -> MediaError {
    let lower = msg.to_lowercase();
    if lower.contains("permission")
        || lower.contains("declined")
        || lower.contains("not authorized")
        || lower.contains("code=-3801")
    {
        MediaError::PermissionDenied(msg)
    } else {
        MediaError::Capture(msg)
    }
}

struct OwnedObj(*mut AnyObject);

// Safety: Objective-C references handed between setup completion handlers and the owning stream.
unsafe impl Send for OwnedObj {}

impl OwnedObj {
    fn as_ptr(&self) -> *mut AnyObject {
        self.0
    }
}

impl Drop for OwnedObj {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _: () = msg_send![self.0, release];
            }
        }
    }
}

fn fetch_shareable_content(classes: &ScKitClasses) -> Result<OwnedObj, MediaError> {
    let pair = Arc::new((Mutex::new(None::<Result<OwnedObj, MediaError>>), Condvar::new()));
    let cb_pair = Arc::clone(&pair);

    let block = RcBlock::new(move |content: *mut AnyObject, error: *mut AnyObject| {
        let outcome = if !error.is_null() {
            let msg = unsafe { describe_ns_error(error) }
                .unwrap_or_else(|| "SCShareableContent failed".into());
            Err(classify_sck_error(msg))
        } else if content.is_null() {
            Err(MediaError::Capture("SCShareableContent returned nil".into()))
        } else {
            let retained: *mut AnyObject = unsafe { msg_send![content, retain] };
            Ok(OwnedObj(retained))
        };
        let (lock, cv) = &*cb_pair;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        cv.notify_one();
    });

    unsafe {
        let _: () = msg_send![
            classes.shareable_content,
            getShareableContentExcludingDesktopWindows: false,
            onScreenWindowsOnly: false,
            completionHandler: &*block
        ];
    }

    let (lock, cv) = &*pair;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = Instant::now() + Duration::from_secs(3);
    while guard.is_none() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(MediaError::Capture(
                "timed out waiting for SCShareableContent".into(),
            ));
        }
        let (g, _) = cv
            .wait_timeout(guard, rem)
            .unwrap_or_else(|e| e.into_inner());
        guard = g;
    }
    guard
        .take()
        .unwrap_or_else(|| Err(MediaError::Capture("empty SCShareableContent result".into())))
}

/// Build an `SCContentFilter(display:excludingWindows:)` for `display_id`, returning
/// `(owned_filter, matched_excluded_count)`.
fn build_content_filter(
    classes: &ScKitClasses,
    display_id: u32,
    excluded_ids: &[u32],
) -> Result<(OwnedObj, usize), MediaError> {
    autoreleasepool(|_| {
        let content = fetch_shareable_content(classes)?;

        unsafe {
            let displays: *mut AnyObject = msg_send![content.as_ptr(), displays];
            if displays.is_null() {
                return Err(MediaError::DisplayNotFound(display_id));
            }
            let disp_count: usize = msg_send![displays, count];
            let mut target_display: *mut AnyObject = ptr::null_mut();
            for i in 0..disp_count {
                let d: *mut AnyObject = msg_send![displays, objectAtIndex: i];
                if !d.is_null() {
                    let did: u32 = msg_send![d, displayID];
                    if did == display_id {
                        target_display = d;
                        break;
                    }
                }
            }
            if target_display.is_null() {
                return Err(MediaError::DisplayNotFound(display_id));
            }

            let mut matched_windows: Vec<*const c_void> = Vec::with_capacity(excluded_ids.len());
            if !excluded_ids.is_empty() {
                let windows: *mut AnyObject = msg_send![content.as_ptr(), windows];
                if !windows.is_null() {
                    let win_count: usize = msg_send![windows, count];
                    for i in 0..win_count {
                        let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                        if !w.is_null() {
                            let wid: u32 = msg_send![w, windowID];
                            if excluded_ids.contains(&wid) {
                                matched_windows.push(w.cast::<c_void>().cast_const());
                            }
                        }
                    }
                }
            }

            let excluded_arr = CFArrayCreate(
                ptr::null(),
                if matched_windows.is_empty() {
                    ptr::null()
                } else {
                    matched_windows.as_ptr()
                },
                matched_windows.len() as isize,
                (&raw const kCFTypeArrayCallBacks).cast(),
            );
            if excluded_arr.is_null() {
                return Err(MediaError::Capture(
                    "failed to allocate excluded windows CFArray".into(),
                ));
            }

            let alloc: *mut AnyObject = msg_send![classes.content_filter, alloc];
            let filter: *mut AnyObject = msg_send![
                alloc,
                initWithDisplay: target_display,
                excludingWindows: excluded_arr
            ];
            CFRelease(excluded_arr);

            if filter.is_null() {
                return Err(MediaError::Capture(
                    "SCContentFilter initWithDisplay:excludingWindows: returned nil".into(),
                ));
            }
            Ok((OwnedObj(filter), matched_windows.len()))
        }
    })
}

extern "C" fn drain_queue_noop(_ctx: *mut c_void) {}

/// Hardware-backed macOS 12.3+ `ScreenCaptureKit` stream with live per-window exclusion.
pub(crate) struct ScKitCaptureStream {
    display_id: u32,
    classes: &'static ScKitClasses,
    stream: OwnedObj,
    delegate: OwnedObj,
    delegate_ctx: *mut c_void,
    queue: *mut c_void,
    shared: Arc<SharedState>,
    _excluded_sub: Arc<dyn Fn() + Send + Sync>,
    applied_excluded_gen: u64,
    filter_retry_remaining: u8,
    next_filter_retry_at: Option<Instant>,
    received_any: bool,
    last_processing_time: Duration,
}

// Safety: `SCStream`, delegate, and serial GCD queue are exclusively controlled by this stream
// instance and synchronized cleanly on `Drop`.
unsafe impl Send for ScKitCaptureStream {}

pub(crate) fn open_sck_stream(
    display_id: u32,
    width: u32,
    height: u32,
    max_fps: u8,
) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
    let Some(classes) = load_sck_classes() else {
        tracing::warn!("ScreenCaptureKit classes unavailable; falling back to xcap");
        return Ok(None);
    };
    let Some(del_cls) = delegate_class() else {
        tracing::warn!("failed to register EntangleSCStreamDelegate; falling back to xcap");
        return Ok(None);
    };

    let (initial_gen, excluded_ids) = excluded_capture_windows_snapshot();
    let (filter, matched_count) = build_content_filter(classes, display_id, &excluded_ids)?;

    let out_w = (width.max(2)) as usize;
    let out_h = (height.max(2)) as usize;
    let fps = max_fps.clamp(5, 120);

    let shared = Arc::new(SharedState {
        mailbox: Mutex::new(MailboxState {
            latest: None,
            stopped: false,
            stop_reason: None,
        }),
        ready: Condvar::new(),
        pool: Mutex::new(Vec::with_capacity(MAX_POOL_BUFFERS)),
        frame_info_status_key: classes.frame_info_status_key,
    });

    let delegate_ctx = Arc::into_raw(Arc::clone(&shared)) as *mut c_void;
    let delegate = unsafe {
        let obj: *mut AnyObject = msg_send![del_cls, new];
        if obj.is_null() {
            let _ = Arc::from_raw(delegate_ctx as *const SharedState);
            return Err(MediaError::Capture(
                "failed to allocate EntangleSCStreamDelegate".into(),
            ));
        }
        if let Some(ivar) = del_cls.instance_variable(c"_ctx") {
            *ivar.load_ptr::<*mut c_void>(&*obj) = delegate_ctx;
        }
        OwnedObj(obj)
    };

    let cfg = unsafe {
        let obj: *mut AnyObject = msg_send![classes.stream_config, new];
        if obj.is_null() {
            let _ = Arc::from_raw(delegate_ctx as *const SharedState);
            return Err(MediaError::Capture(
                "failed to allocate SCStreamConfiguration".into(),
            ));
        }
        let _: () = msg_send![obj, setWidth: out_w];
        let _: () = msg_send![obj, setHeight: out_h];
        let _: () = msg_send![obj, setScalesToFit: true];
        let _: () = msg_send![obj, setPixelFormat: K_CV_PIXEL_FORMAT_32_BGRA];
        let _: () = msg_send![obj, setShowsCursor: false];
        let _: () = msg_send![obj, setQueueDepth: 3isize];
        let interval = CMTime {
            value: 1,
            timescale: i32::from(fps),
            flags: 1,
            epoch: 0,
        };
        let _: () = msg_send![obj, setMinimumFrameInterval: interval];
        OwnedObj(obj)
    };

    let stream = unsafe {
        let alloc: *mut AnyObject = msg_send![classes.stream, alloc];
        let obj: *mut AnyObject = msg_send![
            alloc,
            initWithFilter: filter.as_ptr(),
            configuration: cfg.as_ptr(),
            delegate: delegate.as_ptr()
        ];
        if obj.is_null() {
            let _ = Arc::from_raw(delegate_ctx as *const SharedState);
            return Err(MediaError::Capture(
                "SCStream initWithFilter:configuration:delegate: returned nil".into(),
            ));
        }
        OwnedObj(obj)
    };

    let queue = unsafe { dispatch_queue_create(c"io.entangle.sckstream".as_ptr(), ptr::null()) };
    if queue.is_null() {
        let _ = unsafe { Arc::from_raw(delegate_ctx as *const SharedState) };
        return Err(MediaError::Capture(
            "failed to create GCD queue for SCStream".into(),
        ));
    }

    let add_res: Result<(), MediaError> = autoreleasepool(|_| unsafe {
        let mut ns_err: *mut AnyObject = ptr::null_mut();
        let ok: bool = msg_send![
            stream.as_ptr(),
            addStreamOutput: delegate.as_ptr(),
            type: SC_STREAM_OUTPUT_TYPE_SCREEN,
            sampleHandlerQueue: queue,
            error: &mut ns_err
        ];
        if ok {
            Ok(())
        } else {
            let msg = describe_ns_error(ns_err)
                .unwrap_or_else(|| "SCStream addStreamOutput failed".into());
            Err(classify_sck_error(msg))
        }
    });
    if let Err(e) = add_res {
        unsafe { dispatch_release(queue) };
        let _ = unsafe { Arc::from_raw(delegate_ctx as *const SharedState) };
        return Err(e);
    }

    let start_pair = Arc::new((Mutex::new(None::<Result<(), MediaError>>), Condvar::new()));
    let cb_pair = Arc::clone(&start_pair);
    let start_block = RcBlock::new(move |error: *mut AnyObject| {
        let outcome = if !error.is_null() {
            let msg = unsafe { describe_ns_error(error) }
                .unwrap_or_else(|| "SCStream startCapture failed".into());
            Err(classify_sck_error(msg))
        } else {
            Ok(())
        };
        let (lock, cv) = &*cb_pair;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        cv.notify_one();
    });

    unsafe {
        let _: () = msg_send![
            stream.as_ptr(),
            startCaptureWithCompletionHandler: &*start_block
        ];
    }

    let start_outcome = {
        let (lock, cv) = &*start_pair;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(3);
        while guard.is_none() {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = cv
                .wait_timeout(guard, rem)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        guard
            .take()
            .unwrap_or_else(|| Err(MediaError::Capture("timed out starting SCStream".into())))
    };

    if let Err(e) = start_outcome {
        unsafe {
            let mut ignore_err: *mut AnyObject = ptr::null_mut();
            let _: bool = msg_send![
                stream.as_ptr(),
                removeStreamOutput: delegate.as_ptr(),
                type: SC_STREAM_OUTPUT_TYPE_SCREEN,
                error: &mut ignore_err
            ];
            dispatch_sync_f(queue, ptr::null_mut(), drain_queue_noop);
            dispatch_release(queue);
            let _ = Arc::from_raw(delegate_ctx as *const SharedState);
        }
        return Err(e);
    }

    let wake_shared = Arc::clone(&shared);
    let excluded_sub = subscribe_excluded_capture_windows(move || {
        wake_shared.ready.notify_all();
    });

    let incomplete = matched_count < excluded_ids.len();
    tracing::info!(
        "started native macOS ScreenCaptureKit stream for display {display_id} ({out_w}x{out_h}, cap {fps} fps, excluded {matched_count}/{} windows)",
        excluded_ids.len()
    );

    Ok(Some(Box::new(ScKitCaptureStream {
        display_id,
        classes,
        stream,
        delegate,
        delegate_ctx,
        queue,
        shared,
        _excluded_sub: excluded_sub,
        applied_excluded_gen: initial_gen,
        filter_retry_remaining: if incomplete { MAX_FILTER_RETRIES } else { 0 },
        next_filter_retry_at: incomplete.then(|| Instant::now() + FILTER_RETRY_INTERVAL),
        received_any: false,
        last_processing_time: Duration::ZERO,
    })))
}

impl ScKitCaptureStream {
    fn maybe_refresh_filter(&mut self) {
        let current_gen = excluded_capture_windows_generation();
        let gen_changed = current_gen != self.applied_excluded_gen;
        let retry_due = self.filter_retry_remaining > 0
            && self
                .next_filter_retry_at
                .is_some_and(|at| Instant::now() >= at);
        if !gen_changed && !retry_due {
            return;
        }

        let (snap_gen, excluded_ids) = excluded_capture_windows_snapshot();
        match build_content_filter(self.classes, self.display_id, &excluded_ids) {
            Ok((new_filter, matched)) => {
                let done_pair = Arc::new((Mutex::new(false), Condvar::new()));
                let cb_pair = Arc::clone(&done_pair);
                let block = RcBlock::new(move |error: *mut AnyObject| {
                    if !error.is_null() {
                        if let Some(msg) = unsafe { describe_ns_error(error) } {
                            tracing::debug!("SCStream updateContentFilter warning: {msg}");
                        }
                    }
                    let (lock, cv) = &*cb_pair;
                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cv.notify_one();
                });

                unsafe {
                    let _: () = msg_send![
                        self.stream.as_ptr(),
                        updateContentFilter: new_filter.as_ptr(),
                        completionHandler: &*block
                    ];
                }

                let (lock, cv) = &*done_pair;
                let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
                let deadline = Instant::now() + Duration::from_millis(500);
                while !*done {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let (g, _) = cv
                        .wait_timeout(done, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    done = g;
                }

                self.applied_excluded_gen = snap_gen;
                if matched < excluded_ids.len() {
                    if gen_changed {
                        self.filter_retry_remaining = MAX_FILTER_RETRIES;
                    } else {
                        self.filter_retry_remaining = self.filter_retry_remaining.saturating_sub(1);
                    }
                    self.next_filter_retry_at = if self.filter_retry_remaining > 0 {
                        Some(Instant::now() + FILTER_RETRY_INTERVAL)
                    } else {
                        None
                    };
                } else {
                    self.filter_retry_remaining = 0;
                    self.next_filter_retry_at = None;
                }
                tracing::debug!(
                    "updated SCContentFilter for display {}: excluded {matched}/{} windows",
                    self.display_id,
                    excluded_ids.len()
                );
            }
            Err(e) => {
                tracing::debug!("SCContentFilter refresh skipped for display {}: {e}", self.display_id);
                self.applied_excluded_gen = snap_gen;
                self.filter_retry_remaining = 0;
                self.next_filter_retry_at = None;
            }
        }
    }
}

impl CaptureStream for ScKitCaptureStream {
    fn next_frame(&mut self, timeout: Duration, pts_us: u64) -> Result<NextFrame, MediaError> {
        self.maybe_refresh_filter();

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
            drop(state);
            self.maybe_refresh_filter();
            self.received_any = true;
            self.last_processing_time = frame.processing_time;
            return Ok(NextFrame::Frame(CapturedFrame {
                display_id: self.display_id,
                width: frame.width,
                height: frame.height,
                pts_us,
                rgba: frame.rgba,
            }));
        }

        if state.stopped {
            let reason = state
                .stop_reason
                .clone()
                .unwrap_or_else(|| "SCStream stopped".into());
            return Err(MediaError::Capture(reason));
        }

        drop(state);
        self.maybe_refresh_filter();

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

    fn frame_processing_time(&self) -> Duration {
        self.last_processing_time
    }

    fn display_id(&self) -> u32 {
        self.display_id
    }
}

impl Drop for ScKitCaptureStream {
    fn drop(&mut self) {
        {
            let mut state = self
                .shared
                .mailbox
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.stopped = true;
            self.shared.ready.notify_all();
        }

        let done_pair = Arc::new((Mutex::new(false), Condvar::new()));
        let cb_pair = Arc::clone(&done_pair);
        let stop_block = RcBlock::new(move |_error: *mut AnyObject| {
            let (lock, cv) = &*cb_pair;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_one();
        });

        unsafe {
            let _: () = msg_send![
                self.stream.as_ptr(),
                stopCaptureWithCompletionHandler: &*stop_block
            ];
        }

        let (lock, cv) = &*done_pair;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_millis(600);
        while !*done {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = cv
                .wait_timeout(done, rem)
                .unwrap_or_else(|e| e.into_inner());
            done = g;
        }

        unsafe {
            let mut ignore_err: *mut AnyObject = ptr::null_mut();
            let _: bool = msg_send![
                self.stream.as_ptr(),
                removeStreamOutput: self.delegate.as_ptr(),
                type: SC_STREAM_OUTPUT_TYPE_SCREEN,
                error: &mut ignore_err
            ];
            // Drain any in-flight sample callback on our serial GCD queue before freeing `_ctx`.
            dispatch_sync_f(self.queue, ptr::null_mut(), drain_queue_noop);
            if let Some(obj) = self.delegate.as_ptr().as_ref()
                && let Some(ivar) = obj.class().instance_variable(c"_ctx")
            {
                *ivar.load_ptr::<*mut c_void>(obj) = ptr::null_mut();
            }
            dispatch_release(self.queue);
            if !self.delegate_ctx.is_null() {
                let _ = Arc::from_raw(self.delegate_ctx as *const SharedState);
                self.delegate_ctx = ptr::null_mut();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_rgba_conversion_handles_simd_and_tail_pixels() {
        // 19 pixels = 76 bytes (16 pixels via NEON + 3 pixels via scalar tail)
        let mut src = Vec::with_capacity(19 * 4);
        for i in 0..19u8 {
            src.extend_from_slice(&[i * 3, i * 5 + 1, i * 7 + 2, 200 + i]);
        }
        let mut dst = Vec::<u8>::with_capacity(src.len());
        bgra_row_to_rgba_uninit(&src, &mut dst.spare_capacity_mut()[..src.len()]);
        unsafe { dst.set_len(src.len()) };

        for i in 0..19usize {
            let s = &src[i * 4..(i + 1) * 4];
            let d = &dst[i * 4..(i + 1) * 4];
            assert_eq!(d, &[s[2], s[1], s[0], s[3]]);
        }
    }

    #[test]
    fn sck_runtime_classes_and_delegate_resolve_on_modern_macos() {
        assert!(delegate_class().is_some(), "EntangleSCStreamDelegate should register");
        if crate::macos_compat::supports_screencapturekit() {
            let classes = load_sck_classes().expect("ScreenCaptureKit classes should load on macOS 12.3+");
            assert!(
                !classes.frame_info_status_key.is_null(),
                "SCStreamFrameInfoStatus symbol should resolve"
            );
        }
    }
}
