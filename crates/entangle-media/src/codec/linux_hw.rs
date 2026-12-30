//! Linux hardware video encoding (NVENC & VA-API) with zero build-time C-header dependencies:
//! - Runtime `dlopen` capability probing of `libnvidia-encode.so.1` and `libva.so.2` + `libva-drm.so.2`
//! - Low-latency zero-B-frame CBR Annex-B encoding via detected NVENC / VA-API backend
//! - Pure-Rust Annex-B H.264 / H.265 Access Unit framer with SPS/PPS/VPS caching for WebCodecs & QUIC
//! - Smooth automatic fallback to `OpenH264Encoder` whenever GPU hardware encoding is unavailable

use entangle_proto::VideoCodecKind;

/// Selected Linux hardware acceleration backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxHwBackend {
    Nvenc,
    Vaapi,
}

/// Probed hardware encoding capabilities on the current Linux host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxHwCapabilities {
    pub nvenc_h264: bool,
    pub nvenc_h265: bool,
    pub vaapi_h264: bool,
    pub vaapi_h265: bool,
    pub render_node: Option<String>,
    pub ffmpeg_available: bool,
}

impl LinuxHwCapabilities {
    /// Choose the best hardware backend and codec for a requested preference.
    pub fn select(&self, preferred: VideoCodecKind) -> Option<(LinuxHwBackend, VideoCodecKind)> {
        if !self.ffmpeg_available {
            return None;
        }
        match preferred {
            VideoCodecKind::H265 => {
                if self.nvenc_h265 {
                    Some((LinuxHwBackend::Nvenc, VideoCodecKind::H265))
                } else if self.vaapi_h265 && self.render_node.is_some() {
                    Some((LinuxHwBackend::Vaapi, VideoCodecKind::H265))
                } else if self.nvenc_h264 {
                    Some((LinuxHwBackend::Nvenc, VideoCodecKind::H264))
                } else if self.vaapi_h264 && self.render_node.is_some() {
                    Some((LinuxHwBackend::Vaapi, VideoCodecKind::H264))
                } else {
                    None
                }
            }
            VideoCodecKind::H264 => {
                if self.nvenc_h264 {
                    Some((LinuxHwBackend::Nvenc, VideoCodecKind::H264))
                } else if self.vaapi_h264 && self.render_node.is_some() {
                    Some((LinuxHwBackend::Vaapi, VideoCodecKind::H264))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn has_hevc(&self) -> bool {
        self.ffmpeg_available
            && (self.nvenc_h265 || (self.vaapi_h265 && self.render_node.is_some()))
    }
}

/// Build zero-latency Annex-B hardware encoding arguments for NVENC or VA-API.
pub fn build_hw_ffmpeg_args(
    backend: LinuxHwBackend,
    codec: VideoCodecKind,
    render_node: Option<&str>,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    fps: u8,
) -> Vec<String> {
    let fps_clamped = fps.clamp(5, 120);
    let gop = (fps_clamped as u32).saturating_mul(2).max(30);
    let br = bitrate_kbps.clamp(300, 60_000);
    let max_br = (br as f32 * 1.35).round() as u32;
    let buf_size = (br / 2).max(400);
    let size_arg = format!("{width}x{height}");
    let out_fmt = match codec {
        VideoCodecKind::H265 => "hevc",
        _ => "h264",
    };

    let mut args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-fflags".into(),
        "nobuffer".into(),
        "-flags".into(),
        "low_delay".into(),
    ];

    if backend == LinuxHwBackend::Vaapi {
        args.push("-vaapi_device".into());
        args.push(render_node.unwrap_or("/dev/dri/renderD128").into());
    }

    args.extend([
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "nv12".into(),
        "-s:v".into(),
        size_arg,
        "-r".into(),
        fps_clamped.to_string(),
        "-i".into(),
        "pipe:0".into(),
        "-an".into(),
        "-sn".into(),
        "-dn".into(),
    ]);

    match (backend, codec) {
        (LinuxHwBackend::Nvenc, VideoCodecKind::H265) => {
            args.extend([
                "-c:v".into(),
                "hevc_nvenc".into(),
                "-preset".into(),
                "p1".into(),
                "-tune".into(),
                "ull".into(),
                "-rc".into(),
                "cbr".into(),
                "-zerolatency".into(),
                "1".into(),
                "-bf".into(),
                "0".into(),
                "-g".into(),
                gop.to_string(),
                "-b:v".into(),
                format!("{br}k"),
                "-maxrate".into(),
                format!("{max_br}k"),
                "-bufsize".into(),
                format!("{buf_size}k"),
            ]);
        }
        (LinuxHwBackend::Nvenc, _) => {
            args.extend([
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                "p1".into(),
                "-tune".into(),
                "ull".into(),
                "-rc".into(),
                "cbr".into(),
                "-zerolatency".into(),
                "1".into(),
                "-bf".into(),
                "0".into(),
                "-g".into(),
                gop.to_string(),
                "-b:v".into(),
                format!("{br}k"),
                "-maxrate".into(),
                format!("{max_br}k"),
                "-bufsize".into(),
                format!("{buf_size}k"),
            ]);
        }
        (LinuxHwBackend::Vaapi, VideoCodecKind::H265) => {
            args.extend([
                "-vf".into(),
                "format=nv12,hwupload".into(),
                "-c:v".into(),
                "hevc_vaapi".into(),
                "-rc_mode".into(),
                "CBR".into(),
                "-bf".into(),
                "0".into(),
                "-g".into(),
                gop.to_string(),
                "-b:v".into(),
                format!("{br}k"),
                "-maxrate".into(),
                format!("{max_br}k"),
                "-bufsize".into(),
                format!("{buf_size}k"),
            ]);
        }
        (LinuxHwBackend::Vaapi, _) => {
            args.extend([
                "-vf".into(),
                "format=nv12,hwupload".into(),
                "-c:v".into(),
                "h264_vaapi".into(),
                "-rc_mode".into(),
                "CBR".into(),
                "-bf".into(),
                "0".into(),
                "-g".into(),
                gop.to_string(),
                "-b:v".into(),
                format!("{br}k"),
                "-maxrate".into(),
                format!("{max_br}k"),
                "-bufsize".into(),
                format!("{buf_size}k"),
            ]);
        }
    }

    args.extend([
        "-flush_packets".into(),
        "1".into(),
        "-f".into(),
        out_fmt.into(),
        "pipe:1".into(),
    ]);
    args
}

/// Complete Annex-B access unit extracted from a streaming H.264 / H.265 bitstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnexBAccessUnit {
    pub data: Vec<u8>,
    pub is_keyframe: bool,
}

/// Streaming Annex-B H.264 / H.265 Access Unit framer.
/// Splits concatenated NAL units into per-picture packets and ensures every IDR keyframe
/// starts with its parameter sets (`SPS`/`PPS` for H.264, `VPS`/`SPS`/`PPS` for H.265).
pub struct AnnexBAccessUnitFramer {
    codec: VideoCodecKind,
    buf: Vec<u8>,
    pending_au: Vec<u8>,
    pending_has_vcl: bool,
    pending_is_keyframe: bool,
    cached_param_sets: Vec<u8>,
}

impl AnnexBAccessUnitFramer {
    pub fn new(codec: VideoCodecKind) -> Self {
        Self {
            codec,
            buf: Vec::with_capacity(64 * 1024),
            pending_au: Vec::with_capacity(64 * 1024),
            pending_has_vcl: false,
            pending_is_keyframe: false,
            cached_param_sets: Vec::new(),
        }
    }

    /// Feed newly read bitstream bytes and collect any completed access units.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<AnnexBAccessUnit> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        self.drain_nalus(&mut out);
        out
    }

    /// Flush the final pending access unit (e.g. on EOF or encoder restart).
    pub fn flush(&mut self) -> Vec<AnnexBAccessUnit> {
        let mut out = Vec::new();
        self.drain_nalus(&mut out);
        if !self.buf.is_empty() {
            let tail = std::mem::take(&mut self.buf);
            self.process_nalu(&tail, &mut out);
        }
        if self.pending_has_vcl {
            out.push(self.take_pending_au());
        }
        out
    }

    fn drain_nalus(&mut self, out: &mut Vec<AnnexBAccessUnit>) {
        let starts = find_start_codes(&self.buf);
        if starts.len() < 2 {
            return;
        }
        for pair in starts.windows(2) {
            let nalu = self.buf[pair[0]..pair[1]].to_vec();
            self.process_nalu(&nalu, out);
        }
        let last_start = *starts.last().unwrap();
        self.buf.drain(..last_start);
    }

    fn process_nalu(&mut self, nalu: &[u8], out: &mut Vec<AnnexBAccessUnit>) {
        let Some(header_pos) = start_code_len(nalu) else {
            return;
        };
        if header_pos >= nalu.len() {
            return;
        }
        let (is_param_set, is_vcl, is_idr, is_au_boundary) =
            classify_nalu(self.codec, &nalu[header_pos..]);

        if is_param_set {
            // Parameter sets start a new access unit if a previous picture was already open.
            if self.pending_has_vcl {
                out.push(self.take_pending_au());
            }
            // Refresh cached parameter set bundle when SPS/VPS arrives.
            if self.is_vps_or_sps(&nalu[header_pos..]) {
                self.cached_param_sets.clear();
            }
            self.cached_param_sets.extend_from_slice(nalu);
            self.pending_au.extend_from_slice(nalu);
            return;
        }

        if is_au_boundary && self.pending_has_vcl {
            out.push(self.take_pending_au());
        }

        if is_vcl {
            self.pending_has_vcl = true;
            if is_idr {
                self.pending_is_keyframe = true;
            }
        }
        self.pending_au.extend_from_slice(nalu);
    }

    fn is_vps_or_sps(&self, payload: &[u8]) -> bool {
        match self.codec {
            VideoCodecKind::H265 => {
                let nal_type = (payload[0] >> 1) & 0x3F;
                nal_type == 32 // VPS
            }
            _ => {
                let nal_type = payload[0] & 0x1F;
                nal_type == 7 // SPS
            }
        }
    }

    fn take_pending_au(&mut self) -> AnnexBAccessUnit {
        let mut data = std::mem::take(&mut self.pending_au);
        let is_keyframe = self.pending_is_keyframe;
        self.pending_has_vcl = false;
        self.pending_is_keyframe = false;

        if is_keyframe
            && !self.cached_param_sets.is_empty()
            && !starts_with_param_set(self.codec, &data)
        {
            let mut prefixed = Vec::with_capacity(self.cached_param_sets.len() + data.len());
            prefixed.extend_from_slice(&self.cached_param_sets);
            prefixed.extend_from_slice(&data);
            data = prefixed;
        }

        AnnexBAccessUnit { data, is_keyframe }
    }
}

fn start_code_len(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(&[0, 0, 0, 1]) {
        Some(4)
    } else if bytes.starts_with(&[0, 0, 1]) {
        Some(3)
    } else {
        None
    }
}

fn find_start_codes(buf: &[u8]) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut i = 0;
    while i + 3 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if i + 3 < buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                positions.push(i);
                i += 4;
                continue;
            } else if buf[i + 2] == 1 {
                positions.push(i);
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    positions
}

fn starts_with_param_set(codec: VideoCodecKind, data: &[u8]) -> bool {
    let Some(off) = start_code_len(data) else {
        return false;
    };
    if off >= data.len() {
        return false;
    }
    classify_nalu(codec, &data[off..]).0
}

/// Returns `(is_param_set, is_vcl, is_idr, is_new_au_boundary)`.
fn classify_nalu(codec: VideoCodecKind, payload: &[u8]) -> (bool, bool, bool, bool) {
    match codec {
        VideoCodecKind::H265 => {
            let nal_type = (payload[0] >> 1) & 0x3F;
            let is_param = matches!(nal_type, 32..=34); // VPS / SPS / PPS
            let is_vcl = nal_type <= 31;
            let is_idr = matches!(nal_type, 19..=21); // IDR_W_RADL / IDR_N_LP / CRA_NUT
            let is_first_slice = is_vcl && payload.len() >= 3 && (payload[2] & 0x80) != 0;
            let is_boundary = nal_type == 35 || is_first_slice; // AUD or first slice segment
            (is_param, is_vcl, is_idr, is_boundary)
        }
        _ => {
            let nal_type = payload[0] & 0x1F;
            let is_param = matches!(nal_type, 7 | 8); // SPS / PPS
            let is_vcl = matches!(nal_type, 1..=5);
            let is_idr = nal_type == 5;
            // For single-slice low-latency H.264, first_mb_in_slice == 0 has MSB=1 (Exp-Golomb `0` = `1`).
            let is_first_slice = is_vcl && payload.len() >= 2 && (payload[1] & 0x80) != 0;
            let is_boundary = nal_type == 9 || is_first_slice; // AUD or first slice
            (is_param, is_vcl, is_idr, is_boundary)
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{CString, c_int, c_void};
    use std::fs::OpenOptions;
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Receiver};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use entangle_proto::VideoCodecKind;

    use super::{
        AnnexBAccessUnit, AnnexBAccessUnitFramer, LinuxHwBackend, LinuxHwCapabilities,
        build_hw_ffmpeg_args,
    };
    use crate::MediaError;
    use crate::codec::{EncodedPacket, VideoEncoder};
    use crate::pixel::rgba_to_nv12;

    const VA_STATUS_SUCCESS: c_int = 0;
    const VA_PROFILE_H264_MAIN: c_int = 6;
    const VA_PROFILE_H264_HIGH: c_int = 7;
    const VA_PROFILE_HEVC_MAIN: c_int = 17;
    const VA_ENTRYPOINT_ENC_SLICE: c_int = 6;
    const VA_ENTRYPOINT_ENC_SLICE_LP: c_int = 8;

    fn probe_nvenc_runtime() -> bool {
        let Ok(lib) = (unsafe { libloading::Library::new("libnvidia-encode.so.1") }) else {
            return false;
        };
        type MaxVerFn = unsafe extern "C" fn(*mut u32) -> u32;
        let Ok(sym) = (unsafe { lib.get::<MaxVerFn>(b"NvEncodeAPIGetMaxSupportedVersion\0") })
        else {
            return false;
        };
        let mut ver: u32 = 0;
        let status = unsafe { sym(&mut ver) };
        status == 0 && ver > 0
    }

    fn probe_vaapi_runtime() -> (Option<String>, bool, bool) {
        let Ok(libva) = (unsafe { libloading::Library::new("libva.so.2") }) else {
            return (None, false, false);
        };
        let Ok(libva_drm) = (unsafe { libloading::Library::new("libva-drm.so.2") }) else {
            return (None, false, false);
        };

        type VaGetDisplayDrmFn = unsafe extern "C" fn(c_int) -> *mut c_void;
        type VaInitializeFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
        type VaTerminateFn = unsafe extern "C" fn(*mut c_void) -> c_int;
        type VaQueryEntrypointsFn =
            unsafe extern "C" fn(*mut c_void, c_int, *mut c_int, *mut c_int) -> c_int;

        let (Ok(va_get_drm), Ok(va_init), Ok(va_term), Ok(va_query)) = (unsafe {
            (
                libva_drm.get::<VaGetDisplayDrmFn>(b"vaGetDisplayDRM\0"),
                libva.get::<VaInitializeFn>(b"vaInitialize\0"),
                libva.get::<VaTerminateFn>(b"vaTerminate\0"),
                libva.get::<VaQueryEntrypointsFn>(b"vaQueryConfigEntrypoints\0"),
            )
        }) else {
            return (None, false, false);
        };

        for idx in 128..=135 {
            let path = format!("/dev/dri/renderD{idx}");
            let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
                continue;
            };
            let display = unsafe { va_get_drm(file.as_raw_fd()) };
            if display.is_null() {
                continue;
            }
            let mut major = 0;
            let mut minor = 0;
            if unsafe { va_init(display, &mut major, &mut minor) } != VA_STATUS_SUCCESS {
                continue;
            }

            let check_profile = |profile: c_int| -> bool {
                let mut eps = [0 as c_int; 32];
                let mut num: c_int = 0;
                let rc = unsafe { va_query(display, profile, eps.as_mut_ptr(), &mut num) };
                if rc != VA_STATUS_SUCCESS || num <= 0 {
                    return false;
                }
                eps[..(num as usize).min(eps.len())]
                    .iter()
                    .any(|&e| e == VA_ENTRYPOINT_ENC_SLICE || e == VA_ENTRYPOINT_ENC_SLICE_LP)
            };

            let h264 = check_profile(VA_PROFILE_H264_MAIN) || check_profile(VA_PROFILE_H264_HIGH);
            let h265 = check_profile(VA_PROFILE_HEVC_MAIN);
            unsafe {
                let _ = va_term(display);
            }
            if h264 || h265 {
                let _ = CString::new(path.as_str());
                return (Some(path), h264, h265);
            }
        }
        (None, false, false)
    }

    fn probe_ffmpeg_encoders() -> (bool, bool, bool, bool, bool) {
        let Ok(out) = Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return (false, false, false, false, false);
        };
        if !out.status.success() {
            return (false, false, false, false, false);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        (
            true,
            text.contains("h264_nvenc"),
            text.contains("hevc_nvenc"),
            text.contains("h264_vaapi"),
            text.contains("hevc_vaapi"),
        )
    }

    /// Probe GPU runtime libraries (`libnvidia-encode.so.1`, `libva.so.2`) and encoder availability once.
    pub fn probe_linux_hw_capabilities() -> &'static LinuxHwCapabilities {
        static CAPS: OnceLock<LinuxHwCapabilities> = OnceLock::new();
        CAPS.get_or_init(|| {
            let (ffmpeg_ok, ff_nv264, ff_nv265, ff_va264, ff_va265) = probe_ffmpeg_encoders();
            if !ffmpeg_ok {
                return LinuxHwCapabilities::default();
            }
            let has_nv = probe_nvenc_runtime();
            let (render_node, va_264, va_265) = probe_vaapi_runtime();

            let caps = LinuxHwCapabilities {
                nvenc_h264: has_nv && ff_nv264,
                nvenc_h265: has_nv && ff_nv265,
                vaapi_h264: va_264 && ff_va264,
                vaapi_h265: va_265 && ff_va265,
                render_node,
                ffmpeg_available: ffmpeg_ok,
            };
            tracing::info!(?caps, "probed Linux hardware video encoder capabilities");
            caps
        })
    }

    pub fn has_linux_hevc_hw_encoder() -> bool {
        probe_linux_hw_capabilities().has_hevc()
    }

    struct HwPipeProcess {
        child: Child,
        stdin: ChildStdin,
        au_rx: Receiver<AnnexBAccessUnit>,
        reader_thread: Option<JoinHandle<()>>,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
    }

    impl Drop for HwPipeProcess {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            if let Some(t) = self.reader_thread.take() {
                let _ = t.join();
            }
        }
    }

    pub struct LinuxHwVideoEncoder {
        backend: LinuxHwBackend,
        codec: VideoCodecKind,
        render_node: Option<String>,
        bitrate_kbps: u32,
        fps: u8,
        nv12_buf: Vec<u8>,
        pipe: Option<HwPipeProcess>,
    }

    impl LinuxHwVideoEncoder {
        pub fn new(
            preferred: VideoCodecKind,
            width: u32,
            height: u32,
            bitrate_kbps: u32,
            fps: u8,
        ) -> Result<Self, MediaError> {
            let caps = probe_linux_hw_capabilities();
            let Some((backend, codec)) = caps.select(preferred) else {
                return Err(MediaError::Codec(
                    "no Linux VA-API/NVENC hardware video encoder available".into(),
                ));
            };

            let mut enc = Self {
                backend,
                codec,
                render_node: caps.render_node.clone(),
                bitrate_kbps: bitrate_kbps.clamp(300, 60_000),
                fps: fps.clamp(5, 120),
                nv12_buf: Vec::new(),
                pipe: None,
            };
            enc.spawn_process(width.max(16) & !1, height.max(16) & !1)?;
            Ok(enc)
        }

        fn spawn_process(&mut self, width: u32, height: u32) -> Result<(), MediaError> {
            self.pipe = None;
            let args = build_hw_ffmpeg_args(
                self.backend,
                self.codec,
                self.render_node.as_deref(),
                width,
                height,
                self.bitrate_kbps,
                self.fps,
            );
            let mut child = Command::new("ffmpeg")
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| MediaError::Codec(format!("spawn Linux HW encoder failed: {e}")))?;

            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| MediaError::Codec("HW encoder stdin unavailable".into()))?;
            let mut stdout = child
                .stdout
                .take()
                .ok_or_else(|| MediaError::Codec("HW encoder stdout unavailable".into()))?;

            let (au_tx, au_rx) = mpsc::sync_channel::<AnnexBAccessUnit>(8);
            let codec = self.codec;
            let reader_thread = std::thread::Builder::new()
                .name("entangle-linux-hwenc-rx".into())
                .spawn(move || {
                    let mut framer = AnnexBAccessUnitFramer::new(codec);
                    let mut chunk = [0u8; 32 * 1024];
                    loop {
                        match stdout.read(&mut chunk) {
                            Ok(0) => {
                                for au in framer.flush() {
                                    let _ = au_tx.send(au);
                                }
                                break;
                            }
                            Ok(n) => {
                                for au in framer.push_bytes(&chunk[..n]) {
                                    if au_tx.send(au).is_err() {
                                        return;
                                    }
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                })
                .map_err(|e| MediaError::Codec(format!("spawn HW encoder reader failed: {e}")))?;

            self.pipe = Some(HwPipeProcess {
                child,
                stdin,
                au_rx,
                reader_thread: Some(reader_thread),
                width,
                height,
                bitrate_kbps: self.bitrate_kbps,
            });
            Ok(())
        }
    }

    impl VideoEncoder for LinuxHwVideoEncoder {
        fn codec_kind(&self) -> VideoCodecKind {
            self.codec
        }

        fn backend_name(&self) -> &'static str {
            match (self.backend, self.codec) {
                (LinuxHwBackend::Nvenc, VideoCodecKind::H265) => "NVENC H265 HW",
                (LinuxHwBackend::Nvenc, _) => "NVENC H264 HW",
                (LinuxHwBackend::Vaapi, VideoCodecKind::H265) => "VA-API H265 HW",
                (LinuxHwBackend::Vaapi, _) => "VA-API H264 HW",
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
            let even_w = width.max(16) & !1;
            let even_h = height.max(16) & !1;
            let bitrate_changed_significantly = self.pipe.as_ref().is_some_and(|p| {
                let diff = p.bitrate_kbps.abs_diff(self.bitrate_kbps);
                diff * 4 >= p.bitrate_kbps.max(1)
            });

            if self.pipe.is_none()
                || force_keyframe
                || bitrate_changed_significantly
                || self
                    .pipe
                    .as_ref()
                    .is_some_and(|p| p.width != even_w || p.height != even_h)
            {
                self.spawn_process(even_w, even_h)?;
            }

            let nv12_len = (even_w as usize) * (even_h as usize) * 3 / 2;
            if self.nv12_buf.len() != nv12_len {
                self.nv12_buf.resize(nv12_len, 0);
            }
            let (y_plane, uv_plane) =
                self.nv12_buf.split_at_mut((even_w as usize) * (even_h as usize));
            rgba_to_nv12(rgba, width as usize, height as usize, y_plane, uv_plane);

            let pipe = self
                .pipe
                .as_mut()
                .ok_or_else(|| MediaError::Codec("Linux HW encoder process unavailable".into()))?;
            pipe.stdin
                .write_all(&self.nv12_buf)
                .map_err(|e| MediaError::Codec(format!("HW encoder write failed: {e}")))?;
            pipe.stdin
                .flush()
                .map_err(|e| MediaError::Codec(format!("HW encoder flush failed: {e}")))?;

            let au = pipe
                .au_rx
                .recv_timeout(Duration::from_millis(250))
                .map_err(|e| MediaError::Codec(format!("HW encoder output timeout: {e}")))?;

            Ok(EncodedPacket {
                codec: self.codec,
                is_keyframe: au.is_keyframe,
                width: even_w,
                height: even_h,
                data: au.data,
            })
        }

        fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
            self.bitrate_kbps = bitrate_kbps.clamp(300, 60_000);
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::{LinuxHwVideoEncoder, has_linux_hevc_hw_encoder, probe_linux_hw_capabilities};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_nvenc_over_vaapi_and_falls_back_gracefully() {
        let caps = LinuxHwCapabilities {
            nvenc_h264: true,
            nvenc_h265: false,
            vaapi_h264: true,
            vaapi_h265: true,
            render_node: Some("/dev/dri/renderD128".into()),
            ffmpeg_available: true,
        };
        assert_eq!(
            caps.select(VideoCodecKind::H265),
            Some((LinuxHwBackend::Vaapi, VideoCodecKind::H265))
        );
        assert_eq!(
            caps.select(VideoCodecKind::H264),
            Some((LinuxHwBackend::Nvenc, VideoCodecKind::H264))
        );
        assert!(caps.has_hevc());

        let no_ff = LinuxHwCapabilities {
            ffmpeg_available: false,
            ..caps
        };
        assert_eq!(no_ff.select(VideoCodecKind::H264), None);
        assert!(!no_ff.has_hevc());
    }

    #[test]
    fn builds_low_latency_vaapi_and_nvenc_args() {
        let nv = build_hw_ffmpeg_args(
            LinuxHwBackend::Nvenc,
            VideoCodecKind::H264,
            None,
            1920,
            1080,
            8000,
            60,
        );
        assert!(nv.contains(&"h264_nvenc".to_string()));
        assert!(nv.contains(&"-zerolatency".to_string()));
        assert!(nv.contains(&"0".to_string()));

        let va = build_hw_ffmpeg_args(
            LinuxHwBackend::Vaapi,
            VideoCodecKind::H265,
            Some("/dev/dri/renderD129"),
            2560,
            1440,
            12000,
            60,
        );
        assert!(va.contains(&"/dev/dri/renderD129".to_string()));
        assert!(va.contains(&"hevc_vaapi".to_string()));
        assert!(va.contains(&"hevc".to_string()));
    }

    #[test]
    fn annexb_framer_splits_h264_idr_and_p_frames_with_cached_sps_pps() {
        let mut framer = AnnexBAccessUnitFramer::new(VideoCodecKind::H264);
        // Frame 1: SPS (type 7) + PPS (type 8) + IDR (type 5, first_mb=0 -> 0x88)
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]);
        // Frame 2: P-slice (type 1, first_mb=0 -> 0x9A)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9A, 0x24, 0x6C]);
        // Frame 3: bare IDR without SPS/PPS -> framer should auto-prepend cached SPS+PPS
        stream.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x99, 0xAA]);

        let mut units = framer.push_bytes(&stream);
        units.extend(framer.flush());
        assert_eq!(units.len(), 3);
        assert!(units[0].is_keyframe);
        assert!(!units[1].is_keyframe);
        assert!(units[2].is_keyframe);
        // Frame 3 should now start with cached SPS (0x67)
        assert_eq!(&units[2].data[..5], &[0, 0, 0, 1, 0x67]);
    }

    #[test]
    fn annexb_framer_splits_h265_vps_sps_pps_idr_and_trail() {
        let mut framer = AnnexBAccessUnitFramer::new(VideoCodecKind::H265);
        let mut stream = Vec::new();
        // VPS (32 << 1 = 0x40), SPS (33 << 1 = 0x42), PPS (34 << 1 = 0x44)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x40, 0x01, 0x0C]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0x01]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xC0]);
        // IDR_W_RADL (19 << 1 = 0x26), first_slice_segment_in_pic_flag=1 (0x80)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01, 0xAF, 0x11]);
        // TRAIL_R (1 << 1 = 0x02), first_slice_segment_in_pic_flag=1 (0x80)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x02, 0x01, 0xD0, 0x22]);

        let mut units = framer.push_bytes(&stream);
        units.extend(framer.flush());
        assert_eq!(units.len(), 2);
        assert!(units[0].is_keyframe);
        assert!(!units[1].is_keyframe);
    }
}
