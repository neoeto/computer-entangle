//! Windows Media Foundation Transform (MFT) hardware-accelerated H.264 / H.265 encoder & decoder.
//!
//! Automatically discovers vendor GPU MFTs (NVIDIA NVENC/NVDEC, Intel QuickSync, AMD AMF)
//! via `MFTEnumEx`, configures low-latency zero-B-frame encoding via `ICodecAPI`, and
//! handles both synchronous and asynchronous MFTs seamlessly.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use entangle_proto::VideoCodecKind;
use windows::Win32::Foundation::{HMODULE, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVDecVideoAcceleration_H264, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer,
    IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFTransform, METransformHaveOutput, METransformNeedInput,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_LOW_LATENCY, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFNominalRange_16_235,
    MFSTARTUP_NOSOCKET, MFSampleExtension_CleanPoint, MFStartup, MFT_CATEGORY_VIDEO_DECODER,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_CBR,
    eAVEncCommonRateControlMode_LowDelayVBR, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4,
};
use windows::core::{GUID, Interface};

use crate::codec::mft_helpers::{annex_b_contains_keyframe, extract_nv12_planes, pack_u32_pair, unpack_u32_pair};
use crate::codec::{EncodedPacket, VideoDecoder, VideoEncoder};
use crate::{DecodedFrame, FramePixels, MediaError, rgba_to_nv12};

static MF_INIT: Once = Once::new();
static MF_INIT_OK: OnceLock<bool> = OnceLock::new();
static HEVC_ENC_SUPPORTED: OnceLock<bool> = OnceLock::new();
static HEVC_DEC_SUPPORTED: OnceLock<bool> = OnceLock::new();

/// RAII guard raising Windows' multimedia timer resolution to 1 ms while an active
/// Media Foundation encode/decode session is running (avoids 15.625 ms default sleep ticks).
struct HighResTimerGuard(bool);

impl HighResTimerGuard {
    fn acquire() -> Self {
        let ok = unsafe { timeBeginPeriod(1) } == 0;
        Self(ok)
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

fn ensure_mf_initialized() -> Result<(), MediaError> {
    // Ensure COM is initialized on the calling thread (MTA). Ignore RPC_E_CHANGED_MODE if already STA.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    MF_INIT.call_once(|| {
        let ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_ok();
        let _ = MF_INIT_OK.set(ok);
    });

    if *MF_INIT_OK.get().unwrap_or(&false) {
        Ok(())
    } else {
        Err(MediaError::Codec("Windows Media Foundation MFStartup failed".into()))
    }
}

fn codec_subtype(codec: VideoCodecKind) -> Result<GUID, MediaError> {
    match codec {
        VideoCodecKind::H264 => Ok(MFVideoFormat_H264),
        VideoCodecKind::H265 => Ok(MFVideoFormat_HEVC),
        other => Err(MediaError::Codec(format!(
            "Media Foundation does not support codec {other:?}"
        ))),
    }
}

fn variant_u32(val: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { ulVal: val },
            }),
        },
    }
}

fn variant_bool(val: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 {
                    boolVal: if val { VARIANT_TRUE } else { VARIANT_FALSE },
                },
            }),
        },
    }
}

/// Enumerate candidate MFT activators matching `(category, flags, in_type, out_type)`.
fn enum_mft_activates(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: Option<MFT_REGISTER_TYPE_INFO>,
    output: Option<MFT_REGISTER_TYPE_INFO>,
) -> Vec<IMFActivate> {
    let mut raw_ptr: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count: u32 = 0;

    let res = unsafe {
        MFTEnumEx(
            category,
            flags,
            input.as_ref().map(|t| t as *const MFT_REGISTER_TYPE_INFO),
            output.as_ref().map(|t| t as *const MFT_REGISTER_TYPE_INFO),
            &mut raw_ptr,
            &mut count,
        )
    };
    if res.is_err() || raw_ptr.is_null() || count == 0 {
        if !raw_ptr.is_null() {
            unsafe {
                CoTaskMemFree(Some(raw_ptr.cast::<c_void>()));
            }
        }
        return Vec::new();
    }

    let mut out = Vec::with_capacity(count as usize);
    unsafe {
        for i in 0..(count as usize) {
            if let Some(act) = ptr::read(raw_ptr.add(i)) {
                out.push(act);
            }
        }
        CoTaskMemFree(Some(raw_ptr.cast::<c_void>()));
    }
    out
}

/// Probe whether Windows has a hardware HEVC encoder MFT registered.
pub fn has_hevc_encoder_support() -> bool {
    *HEVC_ENC_SUPPORTED.get_or_init(|| {
        if ensure_mf_initialized().is_err() {
            return false;
        }
        let nv12 = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let hevc = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_HEVC,
        };
        let hw_flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        !enum_mft_activates(
            MFT_CATEGORY_VIDEO_ENCODER,
            hw_flags,
            Some(nv12),
            Some(hevc),
        )
        .is_empty()
    })
}

/// Probe whether Windows has a usable hardware-accelerated HEVC decoder MFT (either a vendor
/// hardware MFT or a D3D11VA-aware Store/inbox HEVC MFT). Avoids advertising H.265 when
/// only a slow CPU software HEVC decoder is present.
pub fn has_hevc_decoder_support() -> bool {
    *HEVC_DEC_SUPPORTED.get_or_init(|| {
        match MftVideoDecoder::new(VideoCodecKind::H265) {
            Ok(dec) => dec.is_hardware(),
            Err(_) => false,
        }
    })
}

/// Probe whether Windows has a usable HEVC hardware encoder or decoder MFT registered.
pub fn has_hevc_mft_support() -> bool {
    has_hevc_encoder_support() || has_hevc_decoder_support()
}

fn unlock_async_if_needed(mft: &IMFTransform) -> bool {
    let Ok(attrs) = (unsafe { mft.GetAttributes() }) else {
        return false;
    };
    let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
    if is_async {
        let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
    }
    is_async
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AsyncMftEvent {
    NeedInput,
    HaveOutput,
    Timeout,
    Error(i32),
}

/// Non-blocking single drain of the next actionable event (`NeedInput` or `HaveOutput`)
/// already queued in an asynchronous Media Foundation Transform. Never sleeps.
fn try_poll_async_event_nowait(event_gen: &IMFMediaEventGenerator) -> Option<AsyncMftEvent> {
    loop {
        match unsafe { event_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(ev) => {
                if let Ok(ev_type) = unsafe { ev.GetType() } {
                    let code = ev_type as i32;
                    if code == METransformHaveOutput.0 {
                        return Some(AsyncMftEvent::HaveOutput);
                    }
                    if code == METransformNeedInput.0 {
                        return Some(AsyncMftEvent::NeedInput);
                    }
                    // Ignore informational events (e.g. METransformMarker) and continue draining.
                    continue;
                }
            }
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return None,
            Err(e) => return Some(AsyncMftEvent::Error(e.code().0)),
        }
    }
}

/// Poll an asynchronous Media Foundation Transform without ever blocking indefinitely or
/// discarding `METransformNeedInput` / `METransformHaveOutput` tokens.
///
/// Uses a short sub-millisecond yield phase (up to 2 ms) so fast GPU encode/decode finishes
/// are caught immediately without paying a kernel sleep tick, then falls back to 1 ms sleeps
/// (backed by `HighResTimerGuard` / `timeBeginPeriod(1)`).
fn poll_async_event(event_gen: &IMFMediaEventGenerator, deadline: Instant) -> AsyncMftEvent {
    let spin_until = (Instant::now() + Duration::from_millis(2)).min(deadline);
    loop {
        if let Some(ev) = try_poll_async_event_nowait(event_gen) {
            return ev;
        }
        let now = Instant::now();
        if now >= deadline {
            return AsyncMftEvent::Timeout;
        }
        if now < spin_until {
            for _ in 0..8 {
                std::hint::spin_loop();
            }
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn pull_mft_output_sample(
    mft: &IMFTransform,
    provides_samples: bool,
    min_output_bytes: u32,
) -> Result<Option<IMFSample>, windows::core::HRESULT> {
    let prealloc_sample = if provides_samples {
        None
    } else {
        let sample = unsafe { MFCreateSample() }.map_err(|e| e.code())?;
        let buf = unsafe { MFCreateMemoryBuffer(min_output_bytes.max(64 * 1024)) }
            .map_err(|e| e.code())?;
        unsafe { sample.AddBuffer(&buf) }.map_err(|e| e.code())?;
        Some(sample)
    };

    let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
        dwStreamID: 0,
        pSample: ManuallyDrop::new(prealloc_sample),
        dwStatus: 0,
        pEvents: ManuallyDrop::new(None),
    }];
    let mut status: u32 = 0;

    let res = unsafe { mft.ProcessOutput(0, &mut out_buf, &mut status) };

    // Always reclaim ManuallyDrop fields so COM reference counts never leak.
    let sample_out = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
    let _events_out = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };

    match res {
        Ok(()) => Ok(sample_out),
        Err(e) => {
            if out_buf[0].dwStatus & (MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32) != 0 {
                Err(MF_E_TRANSFORM_STREAM_CHANGE)
            } else {
                Err(e.code())
            }
        }
    }
}

fn read_sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, MediaError> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }
        .map_err(|e| MediaError::Codec(format!("MFT ConvertToContiguousBuffer failed: {e}")))?;

    let mut ptr_buf: *mut u8 = ptr::null_mut();
    let mut cur_len: u32 = 0;
    unsafe { buffer.Lock(&mut ptr_buf, None, Some(&mut cur_len)) }
        .map_err(|e| MediaError::Codec(format!("MFT buffer Lock failed: {e}")))?;

    let bytes = if ptr_buf.is_null() || cur_len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(ptr_buf, cur_len as usize).to_vec() }
    };

    let _ = unsafe { buffer.Unlock() };
    Ok(bytes)
}

// ============================================================================
// Hardware Video Encoder (Media Foundation MFT)
// ============================================================================

struct MftEncoderSession {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    provides_samples: bool,
    min_output_bytes: u32,
    width: u32,
    height: u32,
    frame_index: u64,
    frames_output: u64,
    consecutive_empty: u32,
    pending_need_input: usize,
    _timer: HighResTimerGuard,
}

impl MftEncoderSession {
    fn open(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u8,
    ) -> Result<Self, MediaError> {
        ensure_mf_initialized()?;
        let subtype = codec_subtype(codec)?;
        let w = (width & !1).max(16);
        let h = (height & !1).max(16);
        let fps_val = fps.clamp(1, 120) as u32;

        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };

        let activates = enum_mft_activates(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(in_info),
            Some(out_info),
        );
        if activates.is_empty() {
            return Err(MediaError::Codec(format!(
                "no Windows hardware MFT encoder available for {codec:?}"
            )));
        }

        let mut last_err = String::from("no hardware MFT accepted NV12 configuration");
        for activate in activates {
            match Self::try_activate(&activate, codec, subtype, w, h, bitrate_kbps, fps_val) {
                Ok(session) => return Ok(session),
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }

        Err(MediaError::Codec(format!(
            "Windows MFT hardware encoder init failed ({codec:?}): {last_err}"
        )))
    }

    fn try_activate(
        activate: &IMFActivate,
        codec: VideoCodecKind,
        subtype: GUID,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
    ) -> Result<Self, MediaError> {
        let mft: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| MediaError::Codec(format!("ActivateObject failed: {e}")))?;

        let is_async = unlock_async_if_needed(&mft);
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }

        let codec_api = mft.cast::<ICodecAPI>().ok();
        if let Some(api) = &codec_api {
            let low_lat = variant_bool(true);
            let _ = unsafe { api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat) };

            let rc_vbr = variant_u32(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
            if unsafe { api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &rc_vbr) }.is_err() {
                let rc_cbr = variant_u32(eAVEncCommonRateControlMode_CBR.0 as u32);
                let _ = unsafe { api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &rc_cbr) };
            }

            let zero_b = variant_u32(0);
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &zero_b) };

            let bps = variant_u32(bitrate_kbps.saturating_mul(1_000));
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &bps) };
        }

        // 1. Configure output compressed media type first (standard MFT encoder order)
        let out_type: IMFMediaType = unsafe { MFCreateMediaType() }
            .map_err(|e| MediaError::Codec(format!("MFCreateMediaType(out) failed: {e}")))?;
        unsafe {
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &subtype)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            out_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1_000))
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            out_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            if codec == VideoCodecKind::H264 {
                let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32);
            }
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| MediaError::Codec(format!("SetOutputType failed: {e}")))?;
        }

        // 2. Configure NV12 input media type (retry with minimal attributes if a GPU driver
        // rejects explicit stride / BT.709 colorimetry metadata on SetInputType).
        let build_in_type = |with_color_meta: bool| -> Result<IMFMediaType, MediaError> {
            let in_type: IMFMediaType = unsafe { MFCreateMediaType() }
                .map_err(|e| MediaError::Codec(format!("MFCreateMediaType(in) failed: {e}")))?;
            unsafe {
                in_type
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                in_type
                    .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                in_type
                    .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                in_type
                    .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                in_type
                    .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                in_type
                    .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                if with_color_meta {
                    let _ = in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, width);
                    let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
                    let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
                }
            }
            Ok(in_type)
        };

        let in_type_full = build_in_type(true)?;
        if unsafe { mft.SetInputType(0, &in_type_full, 0) }.is_err() {
            let in_type_min = build_in_type(false)?;
            unsafe { mft.SetInputType(0, &in_type_min, 0) }
                .map_err(|e| MediaError::Codec(format!("SetInputType(NV12) failed: {e}")))?;
        }

        let stream_info = unsafe { mft.GetOutputStreamInfo(0) }
            .map_err(|e| MediaError::Codec(format!("GetOutputStreamInfo failed: {e}")))?;
        let provides_samples = (stream_info.dwFlags
            & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                as u32))
            != 0;

        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        let event_gen = if is_async {
            mft.cast::<IMFMediaEventGenerator>().ok()
        } else {
            None
        };

        tracing::info!(
            "initialized Windows MediaFoundation hardware encoder ({codec:?}, {width}x{height} @ {fps}fps, async={is_async})"
        );

        Ok(Self {
            mft,
            event_gen,
            codec_api,
            provides_samples,
            min_output_bytes: stream_info.cbSize.max(width * height),
            width,
            height,
            frame_index: 0,
            frames_output: 0,
            consecutive_empty: 0,
            pending_need_input: 0,
            _timer: HighResTimerGuard::acquire(),
        })
    }

    fn refresh_output_stream_info(&mut self) {
        if let Ok(mt) = unsafe { self.mft.GetOutputAvailableType(0, 0) } {
            let _ = unsafe { self.mft.SetOutputType(0, &mt, 0) };
        }
        if let Ok(info) = unsafe { self.mft.GetOutputStreamInfo(0) } {
            self.provides_samples = (info.dwFlags
                & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                    | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32))
                != 0;
            if info.cbSize > 0 {
                self.min_output_bytes = info.cbSize.max(self.width * self.height);
            }
        }
    }

    fn pull_encoder_output(&mut self) -> Result<Option<IMFSample>, windows::core::HRESULT> {
        match pull_mft_output_sample(&self.mft, self.provides_samples, self.min_output_bytes) {
            Err(hr) if hr == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.refresh_output_stream_info();
                pull_mft_output_sample(&self.mft, self.provides_samples, self.min_output_bytes)
            }
            other => other,
        }
    }

    fn build_nv12_sample(&mut self, y: &[u8], uv: &[u8], fps: u8) -> Result<IMFSample, MediaError> {
        let total_len = (y.len() + uv.len()) as u32;
        let sample = unsafe { MFCreateSample() }
            .map_err(|e| MediaError::Codec(format!("MFCreateSample failed: {e}")))?;
        let buffer = unsafe { MFCreateMemoryBuffer(total_len) }
            .map_err(|e| MediaError::Codec(format!("MFCreateMemoryBuffer failed: {e}")))?;

        let mut dst_ptr: *mut u8 = ptr::null_mut();
        unsafe { buffer.Lock(&mut dst_ptr, None, None) }
            .map_err(|e| MediaError::Codec(format!("MFT input Lock failed: {e}")))?;
        unsafe {
            ptr::copy_nonoverlapping(y.as_ptr(), dst_ptr, y.len());
            ptr::copy_nonoverlapping(uv.as_ptr(), dst_ptr.add(y.len()), uv.len());
            let _ = buffer.Unlock();
            buffer
                .SetCurrentLength(total_len)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
        }

        let frame_dur_hns = 10_000_000i64 / (fps.max(1) as i64);
        let pts_hns = (self.frame_index as i64).saturating_mul(frame_dur_hns);
        self.frame_index = self.frame_index.wrapping_add(1);
        unsafe {
            let _ = sample.SetSampleTime(pts_hns);
            let _ = sample.SetSampleDuration(frame_dur_hns);
        }
        Ok(sample)
    }

    fn submit_and_drain_one(
        &mut self,
        sample: &IMFSample,
        force_keyframe: bool,
    ) -> Result<Option<IMFSample>, MediaError> {
        if force_keyframe
            && let Some(api) = &self.codec_api
        {
            let one = variant_u32(1);
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &one) };
        }

        let mut stashed_output: Option<IMFSample> = None;

        if let Some(ev_gen) = self.event_gen.clone() {
            if self.pending_need_input == 0 {
                let input_deadline = Instant::now() + Duration::from_millis(150);
                loop {
                    match poll_async_event(&ev_gen, input_deadline) {
                        AsyncMftEvent::NeedInput => {
                            self.pending_need_input += 1;
                            break;
                        }
                        AsyncMftEvent::HaveOutput => {
                            if let Ok(Some(s)) = self.pull_encoder_output() {
                                stashed_output = Some(s);
                            }
                        }
                        AsyncMftEvent::Timeout => {
                            return Err(MediaError::Codec(
                                "MFT async encoder timed out waiting for METransformNeedInput"
                                    .into(),
                            ));
                        }
                        AsyncMftEvent::Error(hr) => {
                            return Err(MediaError::Codec(format!(
                                "MFT async encoder GetEvent failed before input: 0x{:08x}",
                                hr as u32
                            )));
                        }
                    }
                }
            }
            if self.pending_need_input > 0 {
                self.pending_need_input -= 1;
            }
        }

        if let Err(e) = unsafe { self.mft.ProcessInput(0, sample, 0) } {
            if e.code() == MF_E_NOTACCEPTING {
                if let Ok(Some(s)) = self.pull_encoder_output() {
                    stashed_output = Some(s);
                }
                unsafe { self.mft.ProcessInput(0, sample, 0) }.map_err(|err| {
                    MediaError::Codec(format!("MFT encoder ProcessInput retry failed: {err}"))
                })?;
            } else {
                return Err(MediaError::Codec(format!(
                    "MFT encoder ProcessInput failed: {e}"
                )));
            }
        }

        // Drain encoded output sample with bounded deadlines so async GPU MFTs (Intel QSV /
        // NVENC / AMF) can neither deadlock nor lose METransformNeedInput tokens.
        let mut out_sample: Option<IMFSample> = stashed_output;
        if let Some(ev_gen) = self.event_gen.clone() {
            if out_sample.is_none() {
                let is_initial = self.frames_output == 0;
                let mut output_deadline =
                    Instant::now() + Duration::from_millis(if is_initial { 160 } else { 80 });
                let post_need_input_grace =
                    Duration::from_millis(if is_initial { 45 } else { 20 });

                while Instant::now() < output_deadline {
                    match poll_async_event(&ev_gen, output_deadline) {
                        AsyncMftEvent::HaveOutput => match self.pull_encoder_output() {
                            Ok(Some(s)) => {
                                out_sample = Some(s);
                                break;
                            }
                            Ok(None) => continue,
                            Err(hr) if hr == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                            Err(hr) => {
                                return Err(MediaError::Codec(format!(
                                    "MFT async encoder ProcessOutput failed: 0x{:08x}",
                                    hr.0 as u32
                                )));
                            }
                        },
                        AsyncMftEvent::NeedInput => {
                            // Intel QuickSync often fires METransformNeedInput immediately upon
                            // queueing a frame and METransformHaveOutput a few ms later. Record
                            // the token and wait a short grace window for the output to arrive.
                            self.pending_need_input += 1;
                            let grace_deadline = Instant::now() + post_need_input_grace;
                            if grace_deadline < output_deadline {
                                output_deadline = grace_deadline;
                            }
                        }
                        AsyncMftEvent::Timeout => break,
                        AsyncMftEvent::Error(hr) => {
                            return Err(MediaError::Codec(format!(
                                "MFT async encoder GetEvent failed after input: 0x{:08x}",
                                hr as u32
                            )));
                        }
                    }
                }
            }
            // Opportunistically collect any already-queued NeedInput token without waiting.
            while let Some(ev) = try_poll_async_event_nowait(&ev_gen) {
                match ev {
                    AsyncMftEvent::NeedInput => self.pending_need_input += 1,
                    AsyncMftEvent::HaveOutput => {
                        if let Ok(Some(s)) = self.pull_encoder_output() {
                            out_sample = Some(s);
                        }
                    }
                    AsyncMftEvent::Timeout | AsyncMftEvent::Error(_) => break,
                }
            }
        } else {
            match self.pull_encoder_output() {
                Ok(Some(s)) => out_sample = Some(s),
                Ok(None) => {}
                Err(hr) if hr == MF_E_TRANSFORM_NEED_MORE_INPUT => {}
                Err(hr) => {
                    return Err(MediaError::Codec(format!(
                        "MFT sync encoder ProcessOutput failed: 0x{:08x}",
                        hr.0 as u32
                    )));
                }
            }
        }

        Ok(out_sample)
    }

    fn set_bitrate_kbps(&self, bitrate_kbps: u32) {
        if let Some(api) = &self.codec_api {
            let bps = variant_u32(bitrate_kbps.saturating_mul(1_000));
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &bps) };
        }
    }

    fn encode_nv12(
        &mut self,
        codec: VideoCodecKind,
        y: &[u8],
        uv: &[u8],
        fps: u8,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, MediaError> {
        let sample = self.build_nv12_sample(y, uv, fps)?;
        let mut out_sample = self.submit_and_drain_one(&sample, force_keyframe)?;

        // Some Intel QuickSync / hardware MFTs buffer 1-2 frames in their internal pipeline
        // before emitting the very first IDR sample. On a static desktop DXGI only pushes one
        // initial frame, so prime up to 2 extra copies immediately to flush out the first frame.
        if out_sample.is_none() && self.frames_output == 0 {
            for _ in 0..2 {
                if self.event_gen.is_some() && self.pending_need_input == 0 {
                    break;
                }
                let prime = self.build_nv12_sample(y, uv, fps)?;
                out_sample = self.submit_and_drain_one(&prime, false)?;
                if out_sample.is_some() {
                    break;
                }
            }
        }

        let Some(sample_out) = out_sample else {
            self.consecutive_empty += 1;
            if self.frames_output == 0 || self.consecutive_empty >= 6 {
                return Err(MediaError::Codec(
                    "Windows MFT hardware encoder produced no output frames".into(),
                ));
            }
            return Ok(EncodedPacket {
                codec,
                is_keyframe: false,
                width: self.width,
                height: self.height,
                data: Vec::new(),
            });
        };

        let data = read_sample_bytes(&sample_out)?;
        if data.is_empty() {
            self.consecutive_empty += 1;
            if self.frames_output == 0 || self.consecutive_empty >= 6 {
                return Err(MediaError::Codec(
                    "Windows MFT hardware encoder emitted empty bitstream".into(),
                ));
            }
            return Ok(EncodedPacket {
                codec,
                is_keyframe: false,
                width: self.width,
                height: self.height,
                data,
            });
        }

        self.frames_output += 1;
        self.consecutive_empty = 0;
        let clean_point =
            unsafe { sample_out.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0;
        let is_keyframe = clean_point || annex_b_contains_keyframe(codec, &data);

        Ok(EncodedPacket {
            codec,
            is_keyframe,
            width: self.width,
            height: self.height,
            data,
        })
    }
}

pub struct MftVideoEncoder {
    codec: VideoCodecKind,
    bitrate_kbps: u32,
    fps: u8,
    session: MftEncoderSession,
}

// SAFETY: COM is initialized with COINIT_MULTITHREADED (MTA), and the encoder is exclusively
// owned by a single encode worker thread at a time.
unsafe impl Send for MftVideoEncoder {}

impl MftVideoEncoder {
    pub fn new(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u8,
    ) -> Result<Self, MediaError> {
        let session = MftEncoderSession::open(codec, width, height, bitrate_kbps, fps)?;
        Ok(Self {
            codec,
            bitrate_kbps,
            fps,
            session,
        })
    }
}

impl VideoEncoder for MftVideoEncoder {
    fn codec_kind(&self) -> VideoCodecKind {
        self.codec
    }

    fn backend_name(&self) -> &'static str {
        match self.codec {
            VideoCodecKind::H265 => "MediaFoundation H.265 (HW)",
            _ => "MediaFoundation H.264 (HW)",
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
        let w = (width & !1).max(16);
        let h = (height & !1).max(16);
        if self.session.width != w || self.session.height != h {
            self.session =
                MftEncoderSession::open(self.codec, w, h, self.bitrate_kbps, self.fps)?;
        }

        let (y, uv) = rgba_to_nv12(rgba, width as usize, height as usize);
        self.session
            .encode_nv12(self.codec, &y, &uv, self.fps, force_keyframe)
    }

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        let threshold = (self.bitrate_kbps / 10).max(500);
        if self.bitrate_kbps.abs_diff(bitrate_kbps) >= threshold {
            self.bitrate_kbps = bitrate_kbps;
            self.session.set_bitrate_kbps(bitrate_kbps);
        }
    }
}

// ============================================================================
// Hardware Video Decoder (Media Foundation MFT + D3D11VA)
// ============================================================================

/// Reusable D3D11 device + DXGI device manager enabling DXVA/D3D11VA hardware decoding
/// inside `Microsoft H264 Video Decoder MFT`, Store HEVC MFT, and vendor GPU MFTs,
/// plus a single reusable staging texture for fast GPU -> CPU NV12 readback.
struct D3D11DecoderContext {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
}

impl D3D11DecoderContext {
    fn new() -> Option<Self> {
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device_opt: Option<ID3D11Device> = None;
        let mut context_opt: Option<ID3D11DeviceContext> = None;

        let created = unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE(ptr::null_mut()),
                flags,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device_opt),
                None,
                Some(&mut context_opt),
            )
        };
        if created.is_err() {
            let fl11 = [D3D_FEATURE_LEVEL_11_0];
            unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE(ptr::null_mut()),
                    flags,
                    Some(&fl11),
                    D3D11_SDK_VERSION,
                    Some(&mut device_opt),
                    None,
                    Some(&mut context_opt),
                )
            }
            .ok()?;
        }

        let device = device_opt?;
        let context = context_opt.or_else(|| unsafe { device.GetImmediateContext().ok() })?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let mut reset_token: u32 = 0;
        let mut manager_opt: Option<IMFDXGIDeviceManager> = None;
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager_opt) }.ok()?;
        let manager = manager_opt?;
        unsafe { manager.ResetDevice(&device, reset_token) }.ok()?;

        Some(Self {
            device,
            context,
            manager,
            staging: None,
        })
    }

    /// Copy one NV12 slice out of a D3D11-backed `IMFSample` (`IMFDXGIBuffer`) into a reusable
    /// CPU-readable staging texture and return tightly packed `(y, uv)` planes.
    fn read_nv12_from_sample(
        &mut self,
        sample: &IMFSample,
        out_w: u32,
        out_h: u32,
    ) -> Option<(u32, u32, Vec<u8>, Vec<u8>)> {
        let buffer = unsafe { sample.GetBufferByIndex(0) }.ok()?;
        let dxgi_buf = buffer.cast::<IMFDXGIBuffer>().ok()?;

        let mut raw_tex: *mut c_void = ptr::null_mut();
        unsafe { dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut raw_tex) }.ok()?;
        if raw_tex.is_null() {
            return None;
        }
        let tex = unsafe { ID3D11Texture2D::from_raw(raw_tex) };
        let subresource = unsafe { dxgi_buf.GetSubresourceIndex() }.unwrap_or(0);

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_NV12 || desc.Width < 16 || desc.Height < 16 {
            return None;
        }
        let copy_w = (out_w.min(desc.Width) & !1).max(16);
        let copy_h = (out_h.min(desc.Height) & !1).max(16);

        let need_new_staging = match self.staging.as_ref() {
            Some((sw, sh, _)) => *sw != desc.Width || *sh != desc.Height,
            None => true,
        };
        if need_new_staging {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging_opt: Option<ID3D11Texture2D> = None;
            unsafe {
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
            }
            .ok()?;
            self.staging = Some((desc.Width, desc.Height, staging_opt?));
        }

        let (_, _, staging_tex) = self.staging.as_ref()?;
        let dst_res: &ID3D11Resource = staging_tex;
        let src_res: &ID3D11Resource = &tex;
        unsafe {
            self.context
                .CopySubresourceRegion(dst_res, 0, 0, 0, 0, src_res, subresource, None);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .ok()?;

        let pitch = mapped.RowPitch as usize;
        let plane_h = desc.Height as usize;
        let extracted = if !mapped.pData.is_null() && pitch >= copy_w as usize {
            let total_bytes = pitch.saturating_mul(plane_h + (copy_h as usize) / 2);
            let slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_bytes) };
            extract_nv12_planes(slice, copy_w as usize, copy_h as usize, pitch, plane_h)
        } else {
            None
        };
        unsafe { self.context.Unmap(dst_res, 0) };
        extracted.map(|(y, uv)| (copy_w, copy_h, y, uv))
    }
}

pub struct MftVideoDecoder {
    codec: VideoCodecKind,
    is_hardware: bool,
    // Keep `mft` / `event_gen` declared before `d3d11` so the MFT releases GPU resources
    // before the D3D11 device & DXGI device manager are dropped.
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    d3d11: Option<D3D11DecoderContext>,
    provides_samples: bool,
    min_output_bytes: u32,
    out_width: u32,
    out_height: u32,
    out_stride: u32,
    pending_need_input: usize,
    frame_index: u64,
    _timer: HighResTimerGuard,
}

// SAFETY: COM is initialized with COINIT_MULTITHREADED (MTA), D3D11 multithread protection is
// enabled on the device, and the decoder is exclusively owned by one decode worker thread.
unsafe impl Send for MftVideoDecoder {}

impl MftVideoDecoder {
    pub fn new(codec: VideoCodecKind) -> Result<Self, MediaError> {
        ensure_mf_initialized()?;
        let subtype = codec_subtype(codec)?;

        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };

        let mut last_err = String::from("no matching Media Foundation decoder MFT found");

        // 1. Try dedicated hardware MFT decoders first (vendor GPU MFTs if registered).
        let hw_activates = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(in_info),
            Some(out_info),
        );
        for act in hw_activates {
            match Self::try_activate(&act, codec, subtype, true) {
                Ok(dec) => return Ok(dec),
                Err(e) => last_err = e.to_string(),
            }
        }

        // 2. Try inbox / Store sync & local MFT decoders (e.g. Microsoft H264 Video Decoder MFT
        // and Microsoft HEVC Video Decoder MFT). On Windows 10/11 these are registered as
        // SYNCMFT/LOCALMFT rather than HARDWARE, and run full DXVA/D3D11VA hardware decoding
        // once bound to an IMFDXGIDeviceManager via MFT_MESSAGE_SET_D3D_MANAGER.
        let general_activates = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(in_info),
            Some(out_info),
        );
        let mut sw_fallback: Option<Self> = None;
        for act in general_activates {
            match Self::try_activate(&act, codec, subtype, false) {
                Ok(dec) if dec.is_hardware => return Ok(dec),
                Ok(dec) => {
                    if sw_fallback.is_none() {
                        sw_fallback = Some(dec);
                    }
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Some(dec) = sw_fallback {
            return Ok(dec);
        }

        Err(MediaError::Codec(format!(
            "no Windows Media Foundation decoder available for {codec:?}: {last_err}"
        )))
    }

    fn try_activate(
        activate: &IMFActivate,
        codec: VideoCodecKind,
        subtype: GUID,
        enumerated_as_hardware: bool,
    ) -> Result<Self, MediaError> {
        let mft: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| MediaError::Codec(format!("decoder ActivateObject failed: {e}")))?;

        let is_async = unlock_async_if_needed(&mft);
        let mut d3d11_aware = false;
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
            d3d11_aware = unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0) != 0;
        }

        // Bind a D3D11 DXGI device manager BEFORE setting input/output media types so
        // D3D11-aware decoders (Microsoft H264/HEVC MFT & vendor MFTs) enable GPU DXVA.
        let mut d3d11: Option<D3D11DecoderContext> = None;
        let mut effective_hw = enumerated_as_hardware;
        if d3d11_aware
            && let Some(ctx) = D3D11DecoderContext::new()
        {
            let mgr_ptr = ctx.manager.as_raw() as usize;
            if unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_ptr) }.is_ok() {
                d3d11 = Some(ctx);
                effective_hw = true;
            }
        }

        if let Ok(api) = mft.cast::<ICodecAPI>() {
            let low_lat = variant_bool(true);
            let _ = unsafe { api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat) };
            if codec == VideoCodecKind::H264 && d3d11.is_some() {
                let enable_dxva = variant_bool(true);
                let _ = unsafe { api.SetValue(&CODECAPI_AVDecVideoAcceleration_H264, &enable_dxva) };
            }
        }

        // Set compressed input media type
        let build_in_type = |with_initial_size: bool| -> Result<IMFMediaType, MediaError> {
            let in_type = unsafe { MFCreateMediaType() }
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            unsafe {
                in_type
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                in_type
                    .SetGUID(&MF_MT_SUBTYPE, &subtype)
                    .map_err(|e| MediaError::Codec(e.to_string()))?;
                let _ = in_type
                    .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                if with_initial_size {
                    let _ = in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(1920, 1080));
                }
            }
            Ok(in_type)
        };

        let in_type = build_in_type(false)?;
        unsafe { mft.SetInputType(0, &in_type, 0) }
            .map_err(|e| MediaError::Codec(format!("decoder SetInputType failed: {e}")))?;

        let mut dec = Self {
            codec,
            is_hardware: effective_hw,
            mft,
            event_gen: None,
            d3d11,
            provides_samples: false,
            min_output_bytes: 1920 * 1080 * 3 / 2,
            out_width: 0,
            out_height: 0,
            out_stride: 0,
            pending_need_input: 0,
            frame_index: 0,
            _timer: HighResTimerGuard::acquire(),
        };

        // Some GPU MFTs require an initial placeholder frame size on SetInputType before
        // enumerating NV12 output types (they update geometry via MF_E_TRANSFORM_STREAM_CHANGE
        // once the first SPS/PPS arrives).
        if dec.negotiate_nv12_output().is_err() {
            let sized_in = build_in_type(true)?;
            unsafe { dec.mft.SetInputType(0, &sized_in, 0) }
                .map_err(|e| MediaError::Codec(format!("decoder SetInputType(sized) failed: {e}")))?;
            dec.negotiate_nv12_output()?;
        }

        unsafe {
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        if is_async {
            dec.event_gen = dec.mft.cast::<IMFMediaEventGenerator>().ok();
        }

        tracing::info!(
            "initialized Windows MediaFoundation decoder ({codec:?}, hw={effective_hw}, d3d11={}, async={is_async})",
            dec.d3d11.is_some()
        );
        Ok(dec)
    }

    fn negotiate_nv12_output(&mut self) -> Result<(), MediaError> {
        let mut idx = 0u32;
        let mut chosen: Option<IMFMediaType> = None;
        loop {
            let Ok(mt) = (unsafe { self.mft.GetOutputAvailableType(0, idx) }) else {
                break;
            };
            if let Ok(sub) = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }
                && sub == MFVideoFormat_NV12
            {
                chosen = Some(mt);
                break;
            }
            idx += 1;
        }

        let mt = chosen.ok_or_else(|| {
            MediaError::Codec("Windows MFT decoder does not expose NV12 output".into())
        })?;
        unsafe { self.mft.SetOutputType(0, &mt, 0) }
            .map_err(|e| MediaError::Codec(format!("decoder SetOutputType(NV12) failed: {e}")))?;

        self.refresh_output_geometry();
        Ok(())
    }

    fn refresh_output_geometry(&mut self) {
        if let Ok(mt) = unsafe { self.mft.GetOutputCurrentType(0) } {
            if let Ok(packed) = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) } {
                let (w, h) = unpack_u32_pair(packed);
                if w > 0 && h > 0 {
                    self.out_width = w;
                    self.out_height = h;
                }
            }
            if let Ok(stride_u32) = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) } {
                let stride_i32 = stride_u32 as i32;
                self.out_stride = stride_i32.unsigned_abs();
            }
        }
        if let Ok(info) = unsafe { self.mft.GetOutputStreamInfo(0) } {
            self.provides_samples = (info.dwFlags
                & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                    | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32))
                != 0;
            if info.cbSize > 0 {
                self.min_output_bytes = info.cbSize;
            }
        }
    }

    fn sample_to_decoded_frame(
        &mut self,
        sample: &IMFSample,
        display_id: u32,
        frame_id: u64,
        fallback_w: u32,
        fallback_h: u32,
    ) -> Result<Option<DecodedFrame>, MediaError> {
        let w = if fallback_w >= 16 {
            fallback_w & !1
        } else {
            self.out_width & !1
        };
        let h = if fallback_h >= 16 {
            fallback_h & !1
        } else {
            self.out_height & !1
        };
        if w < 16 || h < 16 {
            return Ok(None);
        }

        // Fast path for D3D11VA hardware-decoded textures (IMFDXGIBuffer -> reusable staging texture).
        if let Some(d3d11) = self.d3d11.as_mut()
            && let Some((cw, ch, y, uv)) = d3d11.read_nv12_from_sample(sample, w, h)
        {
            return Ok(Some(DecodedFrame {
                display_id,
                frame_id,
                width: cw,
                height: ch,
                pixels: FramePixels::Nv12 { y, uv },
            }));
        }

        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| MediaError::Codec(format!("decoder ConvertToContiguousBuffer failed: {e}")))?;

        let plane_h = self.out_height.max(h) as usize;
        let default_stride = self.out_stride.max(w) as usize;

        // Prefer IMF2DBuffer::Lock2D when available because GPU decoders often report exact pitch there.
        if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
            let mut scanline0: *mut u8 = ptr::null_mut();
            let mut pitch: i32 = 0;
            if unsafe { buf2d.Lock2D(&mut scanline0, &mut pitch) }.is_ok() {
                let abs_pitch = pitch.unsigned_abs() as usize;
                let total_bytes = abs_pitch.saturating_mul(plane_h + (h as usize) / 2);
                let extracted = if !scanline0.is_null() && pitch > 0 {
                    let slice = unsafe { std::slice::from_raw_parts(scanline0, total_bytes) };
                    extract_nv12_planes(slice, w as usize, h as usize, abs_pitch, plane_h)
                } else {
                    None
                };
                let _ = unsafe { buf2d.Unlock2D() };
                if let Some((y, uv)) = extracted {
                    return Ok(Some(DecodedFrame {
                        display_id,
                        frame_id,
                        width: w,
                        height: h,
                        pixels: FramePixels::Nv12 { y, uv },
                    }));
                }
            }
        }

        let mut ptr_buf: *mut u8 = ptr::null_mut();
        let mut cur_len: u32 = 0;
        unsafe { buffer.Lock(&mut ptr_buf, None, Some(&mut cur_len)) }
            .map_err(|e| MediaError::Codec(format!("decoder buffer Lock failed: {e}")))?;
        let extracted = if !ptr_buf.is_null() && cur_len > 0 {
            let slice = unsafe { std::slice::from_raw_parts(ptr_buf, cur_len as usize) };
            extract_nv12_planes(slice, w as usize, h as usize, default_stride, plane_h)
        } else {
            None
        };
        let _ = unsafe { buffer.Unlock() };

        Ok(extracted.map(|(y, uv)| DecodedFrame {
            display_id,
            frame_id,
            width: w,
            height: h,
            pixels: FramePixels::Nv12 { y, uv },
        }))
    }
}

impl VideoDecoder for MftVideoDecoder {
    fn codec_kind(&self) -> VideoCodecKind {
        self.codec
    }

    fn backend_name(&self) -> &'static str {
        match (self.codec, self.is_hardware) {
            (VideoCodecKind::H265, true) => "MediaFoundation H.265 (HW)",
            (VideoCodecKind::H265, false) => "MediaFoundation H.265 (SW)",
            (_, true) => "MediaFoundation H.264 (HW)",
            (_, false) => "MediaFoundation H.264 (SW)",
        }
    }

    fn is_hardware(&self) -> bool {
        self.is_hardware
    }

    fn decode(
        &mut self,
        display_id: u32,
        frame_id: u64,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, MediaError> {
        if data.is_empty() {
            return Ok(None);
        }

        let sample = unsafe { MFCreateSample() }
            .map_err(|e| MediaError::Codec(format!("decoder MFCreateSample failed: {e}")))?;
        let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
            .map_err(|e| MediaError::Codec(format!("decoder MFCreateMemoryBuffer failed: {e}")))?;

        let mut dst: *mut u8 = ptr::null_mut();
        unsafe { buffer.Lock(&mut dst, None, None) }
            .map_err(|e| MediaError::Codec(format!("decoder input Lock failed: {e}")))?;
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
            let _ = buffer.Unlock();
            buffer
                .SetCurrentLength(data.len() as u32)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
        }

        let pts_hns = (self.frame_index as i64).saturating_mul(166_667);
        self.frame_index = self.frame_index.wrapping_add(1);
        unsafe {
            let _ = sample.SetSampleTime(pts_hns);
            let _ = sample.SetSampleDuration(166_667);
        }

        let mut latest_sample: Option<IMFSample> = None;

        if let Some(ev_gen) = self.event_gen.clone() {
            if self.pending_need_input == 0 {
                let input_deadline = Instant::now() + Duration::from_millis(120);
                loop {
                    match poll_async_event(&ev_gen, input_deadline) {
                        AsyncMftEvent::NeedInput => {
                            self.pending_need_input += 1;
                            break;
                        }
                        AsyncMftEvent::HaveOutput => {
                            match pull_mft_output_sample(
                                &self.mft,
                                self.provides_samples,
                                self.min_output_bytes,
                            ) {
                                Ok(Some(s)) => latest_sample = Some(s),
                                Err(hr) if hr == MF_E_TRANSFORM_STREAM_CHANGE => {
                                    let _ = self.negotiate_nv12_output();
                                }
                                _ => {}
                            }
                        }
                        AsyncMftEvent::Timeout => {
                            return Err(MediaError::Codec(
                                "MFT async decoder timed out waiting for METransformNeedInput"
                                    .into(),
                            ));
                        }
                        AsyncMftEvent::Error(hr) => {
                            return Err(MediaError::Codec(format!(
                                "MFT async decoder GetEvent failed: 0x{:08x}",
                                hr as u32
                            )));
                        }
                    }
                }
            }
            if self.pending_need_input > 0 {
                self.pending_need_input -= 1;
            }
        }

        // Submit compressed frame; if decoder is full (MF_E_NOTACCEPTING), drain once and retry
        if let Err(e) = unsafe { self.mft.ProcessInput(0, &sample, 0) } {
            if e.code() == MF_E_NOTACCEPTING {
                match pull_mft_output_sample(
                    &self.mft,
                    self.provides_samples,
                    self.min_output_bytes,
                ) {
                    Ok(Some(s)) => latest_sample = Some(s),
                    Err(hr) if hr == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let _ = self.negotiate_nv12_output();
                        if let Ok(Some(s)) = pull_mft_output_sample(
                            &self.mft,
                            self.provides_samples,
                            self.min_output_bytes,
                        ) {
                            latest_sample = Some(s);
                        }
                    }
                    _ => {}
                }
                unsafe { self.mft.ProcessInput(0, &sample, 0) }
                    .map_err(|err| MediaError::Codec(format!("decoder ProcessInput retry failed: {err}")))?;
            } else {
                return Err(MediaError::Codec(format!(
                    "decoder ProcessInput failed: {e}"
                )));
            }
        }

        // Pull decoded NV12 sample (handling dynamic stream format change on first SPS/PPS).
        // Never sleep after an output sample has already been obtained: only drain already-queued
        // events with zero wait so high-refresh streams (60–120 fps) aren't throttled by timer ticks.
        if let Some(ev_gen) = self.event_gen.clone() {
            if latest_sample.is_none() {
                let mut output_deadline = Instant::now() + Duration::from_millis(80);
                for _ in 0..8 {
                    if Instant::now() >= output_deadline {
                        break;
                    }
                    match poll_async_event(&ev_gen, output_deadline) {
                        AsyncMftEvent::HaveOutput => {
                            match pull_mft_output_sample(
                                &self.mft,
                                self.provides_samples,
                                self.min_output_bytes,
                            ) {
                                Ok(Some(s)) => {
                                    latest_sample = Some(s);
                                    break;
                                }
                                Ok(None) => break,
                                Err(hr) if hr == MF_E_TRANSFORM_STREAM_CHANGE => {
                                    self.negotiate_nv12_output()?;
                                    continue;
                                }
                                Err(hr) if hr == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                                Err(hr) => {
                                    return Err(MediaError::Codec(format!(
                                        "MFT decoder ProcessOutput failed: 0x{:08x}",
                                        hr.0 as u32
                                    )));
                                }
                            }
                        }
                        AsyncMftEvent::NeedInput => {
                            self.pending_need_input += 1;
                            let grace = Instant::now() + Duration::from_millis(12);
                            if grace < output_deadline {
                                output_deadline = grace;
                            }
                        }
                        AsyncMftEvent::Timeout => break,
                        AsyncMftEvent::Error(hr) => {
                            return Err(MediaError::Codec(format!(
                                "MFT async decoder GetEvent failed after input: 0x{:08x}",
                                hr as u32
                            )));
                        }
                    }
                }
            }

            // Zero-wait opportunistic drain: capture any fresher frame or NeedInput token
            // already sitting in the MFT queue without incurring any sleep latency.
            for _ in 0..8 {
                match try_poll_async_event_nowait(&ev_gen) {
                    Some(AsyncMftEvent::HaveOutput) => {
                        match pull_mft_output_sample(
                            &self.mft,
                            self.provides_samples,
                            self.min_output_bytes,
                        ) {
                            Ok(Some(s)) => latest_sample = Some(s),
                            Err(hr) if hr == MF_E_TRANSFORM_STREAM_CHANGE => {
                                self.negotiate_nv12_output()?;
                            }
                            _ => break,
                        }
                    }
                    Some(AsyncMftEvent::NeedInput) => {
                        self.pending_need_input += 1;
                    }
                    None | Some(AsyncMftEvent::Timeout | AsyncMftEvent::Error(_)) => break,
                }
            }
        } else {
            for _ in 0..4 {
                match pull_mft_output_sample(
                    &self.mft,
                    self.provides_samples,
                    self.min_output_bytes,
                ) {
                    Ok(Some(s)) => {
                        latest_sample = Some(s);
                        break;
                    }
                    Ok(None) => break,
                    Err(hr) if hr == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.negotiate_nv12_output()?;
                        continue;
                    }
                    Err(hr) if hr == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(hr) => {
                        return Err(MediaError::Codec(format!(
                            "MFT decoder ProcessOutput failed: 0x{:08x}",
                            hr.0 as u32
                        )));
                    }
                }
            }
        }

        let Some(out_s) = latest_sample else {
            return Ok(None);
        };
        self.sample_to_decoded_frame(&out_s, display_id, frame_id, width, height)
    }
}
