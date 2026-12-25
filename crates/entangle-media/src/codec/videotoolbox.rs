//! Apple VideoToolbox hardware-accelerated H.264 / H.265 encoder & decoder via direct C FFI.
//!
//! Uses macOS system frameworks (`VideoToolbox`, `CoreMedia`, `CoreVideo`, `CoreFoundation`)
//! directly with zero external C/CMake dependencies.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use entangle_proto::VideoCodecKind;

use crate::codec::{EncodedPacket, VideoDecoder, VideoEncoder};
use crate::{DecodedFrame, MediaError, rgba_to_nv12};

// CoreFoundation / CoreVideo / CoreMedia / VideoToolbox FFI declarations.
type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFNumberRef = *const c_void;
type CFBooleanRef = *const c_void;
type CVPixelBufferRef = *mut c_void;
type CMSampleBufferRef = *const c_void;
type CMBlockBufferRef = *const c_void;
type CMFormatDescriptionRef = *const c_void;
type VTCompressionSessionRef = *mut c_void;
type VTDecompressionSessionRef = *mut c_void;

const K_CV_PIXEL_FORMAT_420_YP_CB_CR_8_BI_PLANAR_VIDEO_RANGE: u32 = 0x34323076; // '420v'
const K_CM_VIDEO_CODEC_TYPE_H264: u32 = 0x61766331; // 'avc1'
const K_CM_VIDEO_CODEC_TYPE_HEVC: u32 = 0x68766331; // 'hvc1'
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
const K_VT_ENCODE_INFO_FRAME_DROPPED: u32 = 1 << 1;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl CMTime {
    const INVALID: Self = Self {
        value: 0,
        timescale: 0,
        flags: 0,
        epoch: 0,
    };

    fn make(value: i64, timescale: i32) -> Self {
        Self {
            value,
            timescale,
            flags: 1, // kCMTimeFlags_Valid
            epoch: 0,
        }
    }
}

type VTCompressionOutputCallback = extern "C" fn(
    output_callback_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: OSStatus,
    info_flags: u32,
    sample_buffer: CMSampleBufferRef,
);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFBooleanFalse: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFDictionaryCreateMutable(
        allocator: CFAllocatorRef,
        capacity: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFMutableDictionaryRef;
    fn CFDictionarySetValue(
        the_dict: CFMutableDictionaryRef,
        key: *const c_void,
        value: *const c_void,
    );
    fn CFArrayGetCount(the_array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFTypeRef, idx: isize) -> *const c_void;
    fn CFDictionaryContainsKey(the_dict: CFDictionaryRef, key: *const c_void) -> u8;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(
        allocator: CFAllocatorRef,
        width: usize,
        height: usize,
        pixel_format_type: u32,
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> i32;
    fn CVPixelBufferLockBaseAddress(pixel_buffer: CVPixelBufferRef, lock_flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pixel_buffer: CVPixelBufferRef, unlock_flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(
        pixel_buffer: CVPixelBufferRef,
        plane_index: usize,
    ) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(
        pixel_buffer: CVPixelBufferRef,
        plane_index: usize,
    ) -> usize;
    fn CVPixelBufferRelease(pixel_buffer: CVPixelBufferRef);
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMSampleAttachmentKey_NotSync: CFStringRef;

    fn CMSampleBufferGetDataBuffer(sbuf: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMSampleBufferGetFormatDescription(sbuf: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetSampleAttachmentsArray(
        sbuf: CMSampleBufferRef,
        create_if_necessary: u8,
    ) -> CFTypeRef;
    fn CMBlockBufferGetDataPointer(
        the_buffer: CMBlockBufferRef,
        offset: usize,
        length_at_offset_out: *mut usize,
        total_length_out: *mut usize,
        data_pointer_out: *mut *mut u8,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        video_desc: CMFormatDescriptionRef,
        parameter_set_index: usize,
        parameter_set_pointer_out: *mut *const u8,
        parameter_set_size_out: *mut usize,
        parameter_set_count_out: *mut usize,
        nal_unit_header_length_out: *mut i32,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        video_desc: CMFormatDescriptionRef,
        parameter_set_index: usize,
        parameter_set_pointer_out: *mut *const u8,
        parameter_set_size_out: *mut usize,
        parameter_set_count_out: *mut usize,
        nal_unit_header_length_out: *mut i32,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;

    fn VTCompressionSessionCreate(
        allocator: CFAllocatorRef,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: CFAllocatorRef,
        output_callback: Option<VTCompressionOutputCallback>,
        output_callback_ref_con: *mut c_void,
        compression_session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTSessionSetProperty(
        session: CFTypeRef,
        property_key: CFStringRef,
        property_value: CFTypeRef,
    ) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVPixelBufferRef,
        presentation_timestamp: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(
        session: VTCompressionSessionRef,
        complete_until_pts: CMTime,
    ) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
}

struct CallbackState {
    codec: VideoCodecKind,
    last_packet: Mutex<Option<(Vec<u8>, bool)>>,
}

extern "C" fn compression_output_cb(
    ref_con: *mut c_void,
    _source_frame_ref_con: *mut c_void,
    status: OSStatus,
    info_flags: u32,
    sample_buffer: CMSampleBufferRef,
) {
    if status != 0 || sample_buffer.is_null() || (info_flags & K_VT_ENCODE_INFO_FRAME_DROPPED) != 0 {
        return;
    }
    let state = unsafe { &*(ref_con as *const CallbackState) };

    let is_keyframe = unsafe {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample_buffer, 0);
        if attachments.is_null() || CFArrayGetCount(attachments) == 0 {
            true
        } else {
            let dict = CFArrayGetValueAtIndex(attachments, 0) as CFDictionaryRef;
            if CFDictionaryContainsKey(dict, kCMSampleAttachmentKey_NotSync) != 0 {
                CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync) != kCFBooleanTrue
            } else {
                true
            }
        }
    };

    let mut annex_b = Vec::new();
    const START_CODE: [u8; 4] = [0, 0, 0, 1];

    unsafe {
        if is_keyframe {
            let fmt = CMSampleBufferGetFormatDescription(sample_buffer);
            if !fmt.is_null() {
                let mut count: usize = 0;
                let mut nal_len: i32 = 4;
                let status_count = match state.codec {
                    VideoCodecKind::H265 => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut count,
                        &mut nal_len,
                    ),
                    _ => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut count,
                        &mut nal_len,
                    ),
                };
                if status_count == 0 {
                    for i in 0..count {
                        let mut ptr_out: *const u8 = ptr::null();
                        let mut size_out: usize = 0;
                        let st = match state.codec {
                            VideoCodecKind::H265 => {
                                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                                    fmt,
                                    i,
                                    &mut ptr_out,
                                    &mut size_out,
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                )
                            }
                            _ => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                                fmt,
                                i,
                                &mut ptr_out,
                                &mut size_out,
                                ptr::null_mut(),
                                ptr::null_mut(),
                            ),
                        };
                        if st == 0 && !ptr_out.is_null() && size_out > 0 {
                            annex_b.extend_from_slice(&START_CODE);
                            annex_b.extend_from_slice(std::slice::from_raw_parts(ptr_out, size_out));
                        }
                    }
                }
            }
        }

        let block = CMSampleBufferGetDataBuffer(sample_buffer);
        if block.is_null() {
            return;
        }
        let mut total_len: usize = 0;
        let mut data_ptr: *mut u8 = ptr::null_mut();
        if CMBlockBufferGetDataPointer(
            block,
            0,
            ptr::null_mut(),
            &mut total_len,
            &mut data_ptr,
        ) != 0
            || data_ptr.is_null()
        {
            return;
        }

        // Convert AVCC/HVCC 4-byte length-prefixed NAL units to Annex-B start codes.
        let raw = std::slice::from_raw_parts(data_ptr, total_len);
        let mut offset = 0usize;
        while offset + 4 <= raw.len() {
            let nal_size = u32::from_be_bytes([
                raw[offset],
                raw[offset + 1],
                raw[offset + 2],
                raw[offset + 3],
            ]) as usize;
            offset += 4;
            if offset + nal_size > raw.len() {
                break;
            }
            annex_b.extend_from_slice(&START_CODE);
            annex_b.extend_from_slice(&raw[offset..offset + nal_size]);
            offset += nal_size;
        }
    }

    if !annex_b.is_empty()
        && let Ok(mut slot) = state.last_packet.lock()
    {
        *slot = Some((annex_b, is_keyframe));
    }
}

/// Hardware H.264 / H.265 encoder powered by Apple VideoToolbox.
pub struct VideoToolboxEncoder {
    codec: VideoCodecKind,
    session: NonNull<c_void>,
    state: Box<CallbackState>,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    fps: u8,
    frame_index: i64,
}

unsafe impl Send for VideoToolboxEncoder {}

impl VideoToolboxEncoder {
    pub fn new(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u8,
    ) -> Result<Self, MediaError> {
        let w = (width & !1).max(64);
        let h = (height & !1).max(64);
        let mut state = Box::new(CallbackState {
            codec,
            last_packet: Mutex::new(None),
        });
        let session = Self::create_session(codec, w, h, bitrate_kbps, fps, &mut state)?;
        Ok(Self {
            codec,
            session,
            state,
            width: w,
            height: h,
            bitrate_kbps,
            fps,
            frame_index: 0,
        })
    }

    fn create_session(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u8,
        state: &mut CallbackState,
    ) -> Result<NonNull<c_void>, MediaError> {
        let codec_type = match codec {
            VideoCodecKind::H265 => K_CM_VIDEO_CODEC_TYPE_HEVC,
            VideoCodecKind::H264 => K_CM_VIDEO_CODEC_TYPE_H264,
            VideoCodecKind::RawRgba => {
                return Err(MediaError::Codec("VideoToolbox does not support RawRgba".into()));
            }
        };

        let mut session: VTCompressionSessionRef = ptr::null_mut();
        let status = unsafe {
            VTCompressionSessionCreate(
                kCFAllocatorDefault,
                width as i32,
                height as i32,
                codec_type,
                ptr::null(),
                ptr::null(),
                kCFAllocatorDefault,
                Some(compression_output_cb),
                state as *mut CallbackState as *mut c_void,
                &mut session,
            )
        };
        if status != 0 || session.is_null() {
            return Err(MediaError::Codec(format!(
                "VTCompressionSessionCreate failed with OSStatus {status}"
            )));
        }

        unsafe {
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_RealTime,
                kCFBooleanTrue,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_AllowFrameReordering,
                kCFBooleanFalse,
            );

            let bitrate_bps: i32 = bitrate_kbps.saturating_mul(1000).min(i32::MAX as u32) as i32;
            let cf_br = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                &bitrate_bps as *const i32 as *const c_void,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_AverageBitRate,
                cf_br,
            );
            CFRelease(cf_br);

            let fps_f64 = fps.max(1) as f64;
            let cf_fps = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_FLOAT64_TYPE,
                &fps_f64 as *const f64 as *const c_void,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_ExpectedFrameRate,
                cf_fps,
            );
            CFRelease(cf_fps);

            let key_interval: i32 = (fps.max(1) as i32) * 2;
            let cf_ki = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                &key_interval as *const i32 as *const c_void,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                cf_ki,
            );
            CFRelease(cf_ki);

            let prep = VTCompressionSessionPrepareToEncodeFrames(session);
            if prep != 0 {
                VTCompressionSessionInvalidate(session);
                CFRelease(session as CFTypeRef);
                return Err(MediaError::Codec(format!(
                    "VTCompressionSessionPrepareToEncodeFrames failed: {prep}"
                )));
            }
        }

        NonNull::new(session)
            .ok_or_else(|| MediaError::Codec("null VideoToolbox session".into()))
    }

    fn recreate(&mut self, width: u32, height: u32) -> Result<(), MediaError> {
        unsafe {
            VTCompressionSessionInvalidate(self.session.as_ptr());
            CFRelease(self.session.as_ptr() as CFTypeRef);
        }
        let w = (width & !1).max(64);
        let h = (height & !1).max(64);
        self.session = Self::create_session(
            self.codec,
            w,
            h,
            self.bitrate_kbps,
            self.fps,
            &mut self.state,
        )?;
        self.width = w;
        self.height = h;
        Ok(())
    }
}

impl Drop for VideoToolboxEncoder {
    fn drop(&mut self) {
        unsafe {
            VTCompressionSessionInvalidate(self.session.as_ptr());
            CFRelease(self.session.as_ptr() as CFTypeRef);
        }
    }
}

impl VideoEncoder for VideoToolboxEncoder {
    fn codec_kind(&self) -> VideoCodecKind {
        self.codec
    }

    fn backend_name(&self) -> &'static str {
        match self.codec {
            VideoCodecKind::H265 => "VideoToolbox H.265 (HW)",
            _ => "VideoToolbox H.264 (HW)",
        }
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, MediaError> {
        let w = (width & !1).max(64);
        let h = (height & !1).max(64);
        if w != self.width || h != self.height {
            self.recreate(w, h)?;
        }

        let (y, uv) = rgba_to_nv12(rgba, width as usize, height as usize);

        let mut pixel_buffer: CVPixelBufferRef = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreate(
                kCFAllocatorDefault,
                w as usize,
                h as usize,
                K_CV_PIXEL_FORMAT_420_YP_CB_CR_8_BI_PLANAR_VIDEO_RANGE,
                ptr::null(),
                &mut pixel_buffer,
            )
        };
        if status != 0 || pixel_buffer.is_null() {
            return Err(MediaError::Codec(format!(
                "CVPixelBufferCreate failed: {status}"
            )));
        }

        unsafe {
            CVPixelBufferLockBaseAddress(pixel_buffer, 0);
            let y_base = CVPixelBufferGetBaseAddressOfPlane(pixel_buffer, 0);
            let y_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel_buffer, 0);
            for row in 0..(h as usize) {
                ptr::copy_nonoverlapping(
                    y.as_ptr().add(row * w as usize),
                    y_base.add(row * y_stride),
                    w as usize,
                );
            }

            let uv_base = CVPixelBufferGetBaseAddressOfPlane(pixel_buffer, 1);
            let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel_buffer, 1);
            for row in 0..((h as usize) / 2) {
                ptr::copy_nonoverlapping(
                    uv.as_ptr().add(row * w as usize),
                    uv_base.add(row * uv_stride),
                    w as usize,
                );
            }
            CVPixelBufferUnlockBaseAddress(pixel_buffer, 0);
        }

        if let Ok(mut slot) = self.state.last_packet.lock() {
            *slot = None;
        }

        let pts = CMTime::make(self.frame_index, self.fps.max(1) as i32);
        self.frame_index += 1;

        let frame_props = if force_keyframe {
            unsafe {
                let dict = CFDictionaryCreateMutable(
                    kCFAllocatorDefault,
                    1,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                );
                CFDictionarySetValue(
                    dict,
                    kVTEncodeFrameOptionKey_ForceKeyFrame,
                    kCFBooleanTrue,
                );
                dict as CFDictionaryRef
            }
        } else {
            ptr::null()
        };

        let encode_status = unsafe {
            let mut flags = 0u32;
            let st = VTCompressionSessionEncodeFrame(
                self.session.as_ptr(),
                pixel_buffer,
                pts,
                CMTime::INVALID,
                frame_props,
                ptr::null_mut(),
                &mut flags,
            );
            if !frame_props.is_null() {
                CFRelease(frame_props as CFTypeRef);
            }
            CVPixelBufferRelease(pixel_buffer);
            if st == 0 {
                VTCompressionSessionCompleteFrames(self.session.as_ptr(), pts);
            }
            st
        };

        if encode_status != 0 {
            return Err(MediaError::Codec(format!(
                "VTCompressionSessionEncodeFrame failed: {encode_status}"
            )));
        }

        let (data, is_keyframe) = self
            .state
            .last_packet
            .lock()
            .ok()
            .and_then(|mut s| s.take())
            .ok_or_else(|| MediaError::Codec("VideoToolbox produced no output frame".into()))?;

        Ok(EncodedPacket {
            codec: self.codec,
            is_keyframe,
            width: w,
            height: h,
            data,
        })
    }

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        self.bitrate_kbps = bitrate_kbps;
        unsafe {
            let bitrate_bps: i32 = bitrate_kbps.saturating_mul(1000).min(i32::MAX as u32) as i32;
            let cf_br = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                &bitrate_bps as *const i32 as *const c_void,
            );
            VTSessionSetProperty(
                self.session.as_ptr() as CFTypeRef,
                kVTCompressionPropertyKey_AverageBitRate,
                cf_br,
            );
            CFRelease(cf_br);
        }
    }
}

/// Placeholder for macOS VideoToolbox H.265 hardware decoder (H.264 uses OpenH264 by default
/// for universal cross-platform compatibility).
pub struct VideoToolboxDecoder {
    codec: VideoCodecKind,
    _session: Option<VTDecompressionSessionRef>,
}

unsafe impl Send for VideoToolboxDecoder {}

impl VideoToolboxDecoder {
    pub fn new(codec: VideoCodecKind) -> Result<Self, MediaError> {
        Err(MediaError::Codec(format!(
            "VideoToolbox decoder for {codec:?} not yet enabled; falling back to H.264"
        )))
    }
}

impl VideoDecoder for VideoToolboxDecoder {
    fn codec_kind(&self) -> VideoCodecKind {
        self.codec
    }

    fn backend_name(&self) -> &'static str {
        "VideoToolbox (HW)"
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn decode(
        &mut self,
        _display_id: u32,
        _frame_id: u64,
        _width: u32,
        _height: u32,
        _data: &[u8],
    ) -> Result<Option<DecodedFrame>, MediaError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FramePixels;
    use crate::capture::{MockScreenCapturer, ScreenCapturer};
    use crate::codec::openh264_codec::OpenH264Decoder;

    #[test]
    fn videotoolbox_hw_h264_encodes_and_decodes_cleanly() {
        let capturer = MockScreenCapturer::new(320, 240);
        let frame = capturer.capture_frame(1, 0).unwrap();

        let mut enc = match VideoToolboxEncoder::new(VideoCodecKind::H264, 320, 240, 2_000, 30) {
            Ok(e) => e,
            // Headless CI VMs or restricted sandboxes without VideoToolbox XPC return -12908;
            // production code falls back automatically to OpenH264.
            Err(MediaError::Codec(msg)) if msg.contains("-12908") => return,
            Err(e) => panic!("unexpected VideoToolbox error: {e}"),
        };
        let pkt = enc
            .encode_rgba(&frame.rgba, frame.width, frame.height, true)
            .unwrap();
        assert!(pkt.is_keyframe);
        assert!(pkt.data.starts_with(&[0, 0, 0, 1]));

        // Verify Annex-B bitstream from Apple Silicon HW encoder decodes cleanly via OpenH264!
        let mut dec = OpenH264Decoder::new().unwrap();
        let decoded = dec
            .decode(1, 1, pkt.width, pkt.height, &pkt.data)
            .unwrap()
            .expect("VideoToolbox H.264 Annex-B keyframe must decode via OpenH264");
        assert_eq!(decoded.width, 320);
        assert_eq!(decoded.height, 240);
        assert!(matches!(decoded.pixels, FramePixels::Nv12 { .. }));
    }
}
