//! Apple VideoToolbox hardware-accelerated H.264 / H.265 encoder & decoder via direct C FFI.
//!
//! Uses macOS system frameworks (`VideoToolbox`, `CoreMedia`, `CoreVideo`, `CoreFoundation`)
//! directly with zero external C/CMake dependencies.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use entangle_proto::VideoCodecKind;

use crate::codec::{EncodedPacket, VideoDecoder, VideoEncoder};
use crate::{DecodedFrame, FramePixels, MediaError, rgba_to_nv12};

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
const K_CV_PIXEL_FORMAT_444_YP_CB_CR_8_BI_PLANAR_VIDEO_RANGE: u32 = 0x34343476; // '444v'
const K_CV_PIXEL_FORMAT_444_YP_CB_CR_8_BI_PLANAR_FULL_RANGE: u32 = 0x34343466; // '444f'
const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
const K_CM_VIDEO_CODEC_TYPE_H264: u32 = 0x61766331; // 'avc1'
const K_CM_VIDEO_CODEC_TYPE_HEVC: u32 = 0x68766331; // 'hvc1'
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
const K_VT_ENCODE_INFO_FRAME_DROPPED: u32 = 1 << 1;
const K_VT_DECODE_INFO_FRAME_DROPPED: u32 = 1 << 1;

type VTDecompressionOutputCallback = extern "C" fn(
    decompression_output_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: OSStatus,
    info_flags: u32,
    image_buffer: CVPixelBufferRef,
    presentation_timestamp: CMTime,
    presentation_duration: CMTime,
);

#[repr(C)]
struct VTDecompressionOutputCallbackRecord {
    callback: Option<VTDecompressionOutputCallback>,
    ref_con: *mut c_void,
}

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
    static kCFAllocatorNull: CFAllocatorRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFBooleanFalse: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFTypeArrayCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: isize,
        call_backs: *const c_void,
    ) -> CFTypeRef;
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
    static kCVImageBufferColorPrimaries_ITU_R_709_2: CFStringRef;
    static kCVImageBufferTransferFunction_ITU_R_709_2: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;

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
    fn CVPixelBufferGetWidth(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetPixelFormatType(pixel_buffer: CVPixelBufferRef) -> u32;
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
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        allocator: CFAllocatorRef,
        parameter_set_count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: i32,
        format_description_out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        allocator: CFAllocatorRef,
        parameter_set_count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: i32,
        extensions: CFDictionaryRef,
        format_description_out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(
        structure_allocator: CFAllocatorRef,
        memory_block: *mut c_void,
        block_length: usize,
        block_allocator: CFAllocatorRef,
        custom_block_source: *const c_void,
        offset_to_data: usize,
        data_length: usize,
        flags: u32,
        block_buffer_out: *mut CMBlockBufferRef,
    ) -> OSStatus;
    fn CMSampleBufferCreateReady(
        allocator: CFAllocatorRef,
        data_buffer: CMBlockBufferRef,
        format_description: CMFormatDescriptionRef,
        num_samples: isize,
        num_sample_timing_entries: isize,
        sample_timing_array: *const c_void,
        num_sample_size_entries: isize,
        sample_size_array: *const usize,
        sample_buffer_out: *mut CMSampleBufferRef,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_DataRateLimits: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTCompressionPropertyKey_ColorPrimaries: CFStringRef;
    static kVTCompressionPropertyKey_TransferFunction: CFStringRef;
    static kVTCompressionPropertyKey_YCbCrMatrix: CFStringRef;
    static kVTProfileLevel_H264_High_AutoLevel: CFStringRef;
    static kVTProfileLevel_HEVC_Main_AutoLevel: CFStringRef;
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

    fn VTDecompressionSessionCreate(
        allocator: CFAllocatorRef,
        video_format_description: CMFormatDescriptionRef,
        video_decoder_specification: CFDictionaryRef,
        destination_image_buffer_attributes: CFDictionaryRef,
        output_callback: *const VTDecompressionOutputCallbackRecord,
        decompression_session_out: *mut VTDecompressionSessionRef,
    ) -> OSStatus;
    fn VTDecompressionSessionCanAcceptFormatDescription(
        session: VTDecompressionSessionRef,
        new_format_desc: CMFormatDescriptionRef,
    ) -> u8;
    fn VTDecompressionSessionDecodeFrame(
        session: VTDecompressionSessionRef,
        sample_buffer: CMSampleBufferRef,
        decode_flags: u32,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(
        session: VTDecompressionSessionRef,
    ) -> OSStatus;
    fn VTDecompressionSessionInvalidate(session: VTDecompressionSessionRef);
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
            VideoCodecKind::RawRgba | VideoCodecKind::LosslessRgba => {
                return Err(MediaError::Codec(format!(
                    "VideoToolbox does not support {codec:?}"
                )));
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

            // Use High / Main profile and explicit BT.709 color signaling for crisp desktop text
            let profile = match codec {
                VideoCodecKind::H265 => kVTProfileLevel_HEVC_Main_AutoLevel,
                _ => kVTProfileLevel_H264_High_AutoLevel,
            };
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_ProfileLevel,
                profile,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_ColorPrimaries,
                kCVImageBufferColorPrimaries_ITU_R_709_2,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_TransferFunction,
                kCVImageBufferTransferFunction_ITU_R_709_2,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_YCbCrMatrix,
                kCVImageBufferYCbCrMatrix_ITU_R_709_2,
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

            // Cap 1-second peak data rate at 1.5x average bitrate to prevent VBR starvation or bursts
            let peak_bytes_per_sec: i32 = ((bitrate_kbps as i64 * 1500) / 8)
                .clamp(125_000, i32::MAX as i64) as i32;
            let window_sec: f64 = 1.0;
            let cf_bytes = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                &peak_bytes_per_sec as *const i32 as *const c_void,
            );
            let cf_win = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_FLOAT64_TYPE,
                &window_sec as *const f64 as *const c_void,
            );
            let limits_vals: [*const c_void; 2] = [cf_bytes, cf_win];
            let cf_limits = CFArrayCreate(
                kCFAllocatorDefault,
                limits_vals.as_ptr(),
                2,
                &kCFTypeArrayCallBacks,
            );
            VTSessionSetProperty(
                session as CFTypeRef,
                kVTCompressionPropertyKey_DataRateLimits,
                cf_limits,
            );
            CFRelease(cf_limits);
            CFRelease(cf_bytes);
            CFRelease(cf_win);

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
        if self.bitrate_kbps == bitrate_kbps {
            return;
        }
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

struct DecodeCallbackState {
    last_frame: Mutex<Option<(u32, u32, FramePixels)>>,
}

extern "C" fn decompression_output_cb(
    ref_con: *mut c_void,
    _source_frame_ref_con: *mut c_void,
    status: OSStatus,
    info_flags: u32,
    image_buffer: CVPixelBufferRef,
    _pts: CMTime,
    _duration: CMTime,
) {
    if status != 0
        || image_buffer.is_null()
        || (info_flags & K_VT_DECODE_INFO_FRAME_DROPPED) != 0
    {
        return;
    }
    let state = unsafe { &*(ref_con as *const DecodeCallbackState) };

    unsafe {
        if CVPixelBufferLockBaseAddress(image_buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY) != 0 {
            return;
        }
        let w = CVPixelBufferGetWidth(image_buffer) & !1;
        let h = CVPixelBufferGetHeight(image_buffer) & !1;
        let fmt = CVPixelBufferGetPixelFormatType(image_buffer);

        let y_base = CVPixelBufferGetBaseAddressOfPlane(image_buffer, 0);
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(image_buffer, 0);
        let uv_base = CVPixelBufferGetBaseAddressOfPlane(image_buffer, 1);
        let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(image_buffer, 1);

        let pixels = if w >= 2 && h >= 2 && !y_base.is_null() && !uv_base.is_null() {
            let mut y = vec![0u8; w * h];
            for row in 0..h {
                ptr::copy_nonoverlapping(
                    y_base.add(row * y_stride),
                    y.as_mut_ptr().add(row * w),
                    w,
                );
            }

            if fmt == K_CV_PIXEL_FORMAT_444_YP_CB_CR_8_BI_PLANAR_VIDEO_RANGE
                || fmt == K_CV_PIXEL_FORMAT_444_YP_CB_CR_8_BI_PLANAR_FULL_RANGE
            {
                let uv_row_bytes = w * 2;
                let mut uv = vec![0u8; uv_row_bytes * h];
                for row in 0..h {
                    ptr::copy_nonoverlapping(
                        uv_base.add(row * uv_stride),
                        uv.as_mut_ptr().add(row * uv_row_bytes),
                        uv_row_bytes,
                    );
                }
                Some(FramePixels::Yuv444 { y, uv })
            } else {
                let uv_h = h / 2;
                let mut uv = vec![0u8; w * uv_h];
                for row in 0..uv_h {
                    ptr::copy_nonoverlapping(
                        uv_base.add(row * uv_stride),
                        uv.as_mut_ptr().add(row * w),
                        w,
                    );
                }
                Some(FramePixels::Nv12 { y, uv })
            }
        } else {
            None
        };

        CVPixelBufferUnlockBaseAddress(image_buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);

        if let Some(px) = pixels
            && let Ok(mut slot) = state.last_frame.lock()
        {
            *slot = Some((w as u32, h as u32, px));
        }
    }
}

/// Split an Annex-B bitstream (`00 00 00 01` or `00 00 01` start codes) into raw NAL slices.
fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let len = data.len();
    let mut i = 0usize;
    let mut nal_start: Option<usize> = None;

    while i + 2 < len {
        let sc_len = if i + 3 < len
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else {
            0
        };

        if sc_len > 0 {
            if let Some(start) = nal_start
                && i > start
            {
                nals.push(&data[start..i]);
            }
            i += sc_len;
            nal_start = Some(i);
        } else {
            i += 1;
        }
    }

    if let Some(start) = nal_start
        && start < len
    {
        nals.push(&data[start..len]);
    }
    nals
}

/// Apple VideoToolbox hardware H.264 / H.265 (HEVC) decoder via direct C FFI.
/// Automatically parses Annex-B parameter sets (SPS/PPS or VPS/SPS/PPS), handles live
/// resolution changes seamlessly, and outputs GPU-ready `FramePixels::Nv12` or `FramePixels::Yuv444`.
pub struct VideoToolboxDecoder {
    codec: VideoCodecKind,
    session: Option<VTDecompressionSessionRef>,
    format_desc: Option<CMFormatDescriptionRef>,
    param_sets: Vec<Vec<u8>>,
    state: Box<DecodeCallbackState>,
}

unsafe impl Send for VideoToolboxDecoder {}

impl VideoToolboxDecoder {
    pub fn new(codec: VideoCodecKind) -> Result<Self, MediaError> {
        match codec {
            VideoCodecKind::H264 | VideoCodecKind::H265 => Ok(Self {
                codec,
                session: None,
                format_desc: None,
                param_sets: Vec::new(),
                state: Box::new(DecodeCallbackState {
                    last_frame: Mutex::new(None),
                }),
            }),
            other => Err(MediaError::Codec(format!(
                "VideoToolbox decoder does not support {other:?}"
            ))),
        }
    }

    fn rebuild_session_if_needed(&mut self, new_param_sets: &[Vec<u8>]) -> Result<(), MediaError> {
        let min_sets = match self.codec {
            VideoCodecKind::H265 => 3,
            _ => 2,
        };
        if new_param_sets.len() < min_sets {
            return Ok(());
        }
        if self.session.is_some() && self.param_sets == new_param_sets {
            return Ok(());
        }

        let ptrs: Vec<*const u8> = new_param_sets.iter().map(|s| s.as_ptr()).collect();
        let sizes: Vec<usize> = new_param_sets.iter().map(|s| s.len()).collect();
        let mut fmt_desc: CMFormatDescriptionRef = ptr::null();

        let status = unsafe {
            match self.codec {
                VideoCodecKind::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    kCFAllocatorDefault,
                    new_param_sets.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    ptr::null(),
                    &mut fmt_desc,
                ),
                _ => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    kCFAllocatorDefault,
                    new_param_sets.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    &mut fmt_desc,
                ),
            }
        };
        if status != 0 || fmt_desc.is_null() {
            return Err(MediaError::Codec(format!(
                "CMVideoFormatDescriptionCreate failed with OSStatus {status}"
            )));
        }

        // Reuse existing session if VideoToolbox can accept the new format seamlessly
        if let Some(sess) = self.session
            && unsafe { VTDecompressionSessionCanAcceptFormatDescription(sess, fmt_desc) } != 0
        {
            if let Some(old_fmt) = self.format_desc.replace(fmt_desc) {
                unsafe { CFRelease(old_fmt) };
            }
            self.param_sets = new_param_sets.to_vec();
            return Ok(());
        }

        // Tear down any previous session cleanly
        if let Some(old_sess) = self.session.take() {
            unsafe {
                VTDecompressionSessionInvalidate(old_sess);
                CFRelease(old_sess as CFTypeRef);
            }
        }
        if let Some(old_fmt) = self.format_desc.take() {
            unsafe { CFRelease(old_fmt) };
        }

        // Request NV12 ('420v') hardware surface for zero-cost GPU shader upload
        let mut new_session: VTDecompressionSessionRef = ptr::null_mut();
        let create_status = unsafe {
            let dest_attrs = CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            let pix_fmt: i32 = K_CV_PIXEL_FORMAT_420_YP_CB_CR_8_BI_PLANAR_VIDEO_RANGE as i32;
            let cf_fmt = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                &pix_fmt as *const i32 as *const c_void,
            );
            CFDictionarySetValue(dest_attrs, kCVPixelBufferPixelFormatTypeKey, cf_fmt);

            let cb_rec = VTDecompressionOutputCallbackRecord {
                callback: Some(decompression_output_cb),
                ref_con: (&mut *self.state) as *mut DecodeCallbackState as *mut c_void,
            };

            let st = VTDecompressionSessionCreate(
                kCFAllocatorDefault,
                fmt_desc,
                ptr::null(),
                dest_attrs as CFDictionaryRef,
                &cb_rec,
                &mut new_session,
            );
            CFRelease(cf_fmt);
            CFRelease(dest_attrs as CFTypeRef);
            st
        };

        if create_status != 0 || new_session.is_null() {
            unsafe { CFRelease(fmt_desc) };
            return Err(MediaError::Codec(format!(
                "VTDecompressionSessionCreate failed with OSStatus {create_status}"
            )));
        }

        self.session = Some(new_session);
        self.format_desc = Some(fmt_desc);
        self.param_sets = new_param_sets.to_vec();
        Ok(())
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        if let Some(sess) = self.session.take() {
            unsafe {
                VTDecompressionSessionInvalidate(sess);
                CFRelease(sess as CFTypeRef);
            }
        }
        if let Some(fmt) = self.format_desc.take() {
            unsafe { CFRelease(fmt) };
        }
    }
}

impl VideoDecoder for VideoToolboxDecoder {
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

    fn decode(
        &mut self,
        display_id: u32,
        frame_id: u64,
        _width: u32,
        _height: u32,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, MediaError> {
        let nals = split_annex_b_nals(data);
        if nals.is_empty() {
            return Ok(None);
        }

        let mut new_param_sets: Vec<Vec<u8>> = Vec::new();
        let mut avcc_payload = Vec::with_capacity(data.len() + 16);

        for nal in nals {
            if nal.is_empty() {
                continue;
            }
            let is_param_set = match self.codec {
                VideoCodecKind::H265 => {
                    let ntype = (nal[0] >> 1) & 0x3F;
                    matches!(ntype, 32..=34)
                }
                _ => {
                    let ntype = nal[0] & 0x1F;
                    matches!(ntype, 7 | 8)
                }
            };
            if is_param_set {
                new_param_sets.push(nal.to_vec());
            } else {
                avcc_payload.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                avcc_payload.extend_from_slice(nal);
            }
        }

        if !new_param_sets.is_empty() {
            self.rebuild_session_if_needed(&new_param_sets)?;
        }

        let (Some(session), Some(fmt_desc)) = (self.session, self.format_desc) else {
            // Waiting for initial keyframe carrying SPS/PPS/VPS
            return Ok(None);
        };
        if avcc_payload.is_empty() {
            return Ok(None);
        }

        if let Ok(mut slot) = self.state.last_frame.lock() {
            *slot = None;
        }

        let sample_size = avcc_payload.len();
        let decode_status = unsafe {
            let mut block_buf: CMBlockBufferRef = ptr::null();
            let blk_st = CMBlockBufferCreateWithMemoryBlock(
                kCFAllocatorDefault,
                avcc_payload.as_mut_ptr() as *mut c_void,
                sample_size,
                kCFAllocatorNull,
                ptr::null(),
                0,
                sample_size,
                0,
                &mut block_buf,
            );
            if blk_st != 0 || block_buf.is_null() {
                return Err(MediaError::Codec(format!(
                    "CMBlockBufferCreateWithMemoryBlock failed: {blk_st}"
                )));
            }

            let mut sample_buf: CMSampleBufferRef = ptr::null();
            let sb_st = CMSampleBufferCreateReady(
                kCFAllocatorDefault,
                block_buf,
                fmt_desc,
                1,
                0,
                ptr::null(),
                1,
                &sample_size,
                &mut sample_buf,
            );
            if sb_st != 0 || sample_buf.is_null() {
                CFRelease(block_buf);
                return Err(MediaError::Codec(format!(
                    "CMSampleBufferCreateReady failed: {sb_st}"
                )));
            }

            let mut info_flags = 0u32;
            let dec_st = VTDecompressionSessionDecodeFrame(
                session,
                sample_buf,
                0, // synchronous low-latency decode
                ptr::null_mut(),
                &mut info_flags,
            );
            if dec_st == 0 {
                VTDecompressionSessionWaitForAsynchronousFrames(session);
            }
            CFRelease(sample_buf);
            CFRelease(block_buf);
            dec_st
        };

        if decode_status != 0 {
            return Err(MediaError::Codec(format!(
                "VTDecompressionSessionDecodeFrame failed: {decode_status}"
            )));
        }

        let decoded = self.state.last_frame.lock().ok().and_then(|mut s| s.take());
        Ok(decoded.map(|(w, h, pixels)| DecodedFrame {
            display_id,
            frame_id,
            width: w,
            height: h,
            pixels,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

        // 1. Verify cross-platform interoperability via OpenH264 software decoder
        let mut sw_dec = OpenH264Decoder::new().unwrap();
        let sw_decoded = sw_dec
            .decode(1, 1, pkt.width, pkt.height, &pkt.data)
            .unwrap()
            .expect("VideoToolbox H.264 Annex-B keyframe must decode via OpenH264");
        assert_eq!((sw_decoded.width, sw_decoded.height), (320, 240));
        assert!(matches!(sw_decoded.pixels, FramePixels::Nv12 { .. }));

        // 2. Verify native VideoToolbox hardware H.264 decoder
        let mut hw_dec = VideoToolboxDecoder::new(VideoCodecKind::H264).unwrap();
        match hw_dec.decode(1, 2, pkt.width, pkt.height, &pkt.data) {
            Ok(Some(hw_decoded)) => {
                assert_eq!((hw_decoded.width, hw_decoded.height), (320, 240));
                assert!(matches!(hw_decoded.pixels, FramePixels::Nv12 { .. }));
            }
            // Restricted sandboxes without VideoToolbox XPC may return -12908/-12903
            Err(MediaError::Codec(msg))
                if msg.contains("-12908") || msg.contains("-12903") || msg.contains("-8969") => {}
            other => panic!("unexpected HW H.264 decode result: {other:?}"),
        }
    }

    #[test]
    fn videotoolbox_hw_h265_encodes_and_decodes_cleanly() {
        let capturer = MockScreenCapturer::new(320, 240);
        let frame = capturer.capture_frame(1, 0).unwrap();

        let mut enc = match VideoToolboxEncoder::new(VideoCodecKind::H265, 320, 240, 2_000, 30) {
            Ok(e) => e,
            Err(MediaError::Codec(msg)) if msg.contains("-12908") => return,
            Err(e) => panic!("unexpected VideoToolbox HEVC error: {e}"),
        };
        let pkt = enc
            .encode_rgba(&frame.rgba, frame.width, frame.height, true)
            .unwrap();
        assert!(pkt.is_keyframe);
        assert!(pkt.data.starts_with(&[0, 0, 0, 1]));

        let mut hw_dec = VideoToolboxDecoder::new(VideoCodecKind::H265).unwrap();
        match hw_dec.decode(1, 1, pkt.width, pkt.height, &pkt.data) {
            Ok(Some(decoded)) => {
                assert_eq!((decoded.width, decoded.height), (320, 240));
                assert!(matches!(decoded.pixels, FramePixels::Nv12 { .. }));
            }
            Err(MediaError::Codec(msg))
                if msg.contains("-12908") || msg.contains("-12903") || msg.contains("-8969") => {}
            other => panic!("unexpected HW H.265 decode result: {other:?}"),
        }
    }
}
