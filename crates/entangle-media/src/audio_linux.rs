//! Linux system audio loopback capture:
//! 1. Primary: PipeWire native audio capture stream (`STREAM_CAPTURE_SINK = true`) at 48 kHz stereo F32LE
//! 2. Fallback: PulseAudio / `pipewire-pulse` monitor source (`@DEFAULT_MONITOR@`) via runtime
//!    `dlopen("libpulse-simple.so.0")` (zero link-time dependency on `libpulse-dev`)

use entangle_proto::{AudioCodecKind, AudioDatagram, AudioDatagramHeader};
use tokio::sync::mpsc;

use crate::MediaError;
use crate::audio::{
    AUDIO_CHANNELS, AUDIO_FRAME_INTERLEAVED, AUDIO_SAMPLE_RATE, AudioEncoder,
};

/// Platform-independent PCM chunker + Opus packetizer shared by PipeWire and PulseAudio capture loops.
pub struct LinuxAudioPacketizer {
    encoder: AudioEncoder,
    accum: Vec<f32>,
    seq: u32,
}

impl LinuxAudioPacketizer {
    pub fn new(bitrate_bps: i32) -> Result<Self, MediaError> {
        Ok(Self {
            encoder: AudioEncoder::new(bitrate_bps)?,
            accum: Vec::with_capacity(AUDIO_FRAME_INTERLEAVED * 2),
            seq: 0,
        })
    }

    /// Push interleaved 48 kHz stereo `f32` samples and emit complete 20 ms Opus `AudioDatagram`s.
    pub fn push_stereo_f32(&mut self, samples: &[f32], tx: &mpsc::Sender<AudioDatagram>) -> usize {
        self.accum.extend_from_slice(samples);
        let mut emitted = 0usize;
        while self.accum.len() >= AUDIO_FRAME_INTERLEAVED {
            let frame: Vec<f32> = self.accum.drain(..AUDIO_FRAME_INTERLEAVED).collect();
            if let Ok(payload) = self.encoder.encode_frame(&frame) {
                let pkt = AudioDatagram {
                    header: AudioDatagramHeader {
                        seq: self.seq,
                        timestamp_ms: self.seq.saturating_mul(20),
                        sample_rate: AUDIO_SAMPLE_RATE,
                        channels: AUDIO_CHANNELS as u8,
                        codec: AudioCodecKind::Opus,
                    },
                    payload,
                };
                self.seq = self.seq.wrapping_add(1);
                let _ = tx.try_send(pkt);
                emitted += 1;
            }
        }
        emitted
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    use entangle_proto::AudioDatagram;
    use tokio::sync::mpsc;

    use super::LinuxAudioPacketizer;
    use crate::MediaError;
    use crate::audio::{AUDIO_CHANNELS, AUDIO_FRAME_INTERLEAVED, AUDIO_SAMPLE_RATE};

    pub struct LinuxAudioLoopback {
        stop_flag: Arc<AtomicBool>,
        pw_quit: Option<pipewire::channel::Sender<()>>,
        worker: Option<JoinHandle<()>>,
    }

    impl LinuxAudioLoopback {
        pub fn start(tx: mpsc::Sender<AudioDatagram>) -> Result<Self, MediaError> {
            match Self::start_pipewire(tx.clone()) {
                Ok(cap) => {
                    tracing::info!("started Linux PipeWire system audio loopback capture");
                    Ok(cap)
                }
                Err(pw_err) => {
                    tracing::info!(
                        "PipeWire audio loopback unavailable ({pw_err}); trying PulseAudio monitor fallback"
                    );
                    Self::start_pulseaudio(tx).map_err(|pa_err| {
                        MediaError::Audio(format!(
                            "Linux system audio loopback unavailable (PipeWire: {pw_err}; PulseAudio: {pa_err})"
                        ))
                    })
                }
            }
        }

        fn start_pipewire(tx: mpsc::Sender<AudioDatagram>) -> Result<Self, MediaError> {
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
            let (pw_tx, pw_rx) = pipewire::channel::channel::<()>();
            let stop_flag = Arc::new(AtomicBool::new(false));
            let bg_stop = stop_flag.clone();

            let handle = std::thread::Builder::new()
                .name("entangle-pw-audio".into())
                .spawn(move || {
                    pipewire::init();
                    let mainloop = match pipewire::main_loop::MainLoopRc::new(None) {
                        Ok(ml) => ml,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire MainLoop failed: {e}")));
                            return;
                        }
                    };
                    let context = match pipewire::context::ContextRc::new(&mainloop, None) {
                        Ok(ctx) => ctx,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire Context failed: {e}")));
                            return;
                        }
                    };
                    let core = match context.connect(None) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire daemon connect failed: {e}")));
                            return;
                        }
                    };

                    let props = pipewire::properties::properties! {
                        *pipewire::keys::MEDIA_TYPE => "Audio",
                        *pipewire::keys::MEDIA_CATEGORY => "Capture",
                        *pipewire::keys::MEDIA_ROLE => "Music",
                        *pipewire::keys::STREAM_CAPTURE_SINK => "true",
                    };
                    let stream = match pipewire::stream::StreamBox::new(
                        &core,
                        "entangle-audio-loopback",
                        props,
                    ) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire stream create failed: {e}")));
                            return;
                        }
                    };

                    let packetizer = match LinuxAudioPacketizer::new(96_000) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e.to_string()));
                            return;
                        }
                    };

                    let listener = match stream
                        .add_local_listener_with_user_data(packetizer)
                        .process(move |stream, pkt| {
                            if bg_stop.load(Ordering::Relaxed) {
                                return;
                            }
                            if let Some(mut buf) = stream.dequeue_buffer() {
                                let datas = buf.datas_mut();
                                if let Some(data) = datas.first_mut() {
                                    let chunk = data.chunk();
                                    let offset = chunk.offset() as usize;
                                    let size = chunk.size() as usize;
                                    if let Some(slice) = data.data()
                                        && offset + size <= slice.len()
                                        && size >= 4
                                    {
                                        let bytes = &slice[offset..offset + size];
                                        let mut floats = Vec::with_capacity(bytes.len() / 4);
                                        for &c in bytes.as_chunks::<4>().0 {
                                            floats.push(f32::from_le_bytes(c));
                                        }
                                        pkt.push_stereo_f32(&floats, &tx);
                                    }
                                }
                            }
                        })
                        .register()
                    {
                        Ok(l) => l,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("PipeWire listener register failed: {e}")));
                            return;
                        }
                    };

                    let mut audio_info = libspa::param::audio::AudioInfoRaw::new();
                    audio_info.set_format(libspa::param::audio::AudioFormat::F32LE);
                    audio_info.set_rate(AUDIO_SAMPLE_RATE);
                    audio_info.set_channels(AUDIO_CHANNELS as u32);
                    let mut pos = [0u32; libspa::param::audio::MAX_CHANNELS];
                    pos[0] = libspa::sys::SPA_AUDIO_CHANNEL_FL;
                    pos[1] = libspa::sys::SPA_AUDIO_CHANNEL_FR;
                    audio_info.set_position(pos);

                    let obj = libspa::pod::Object {
                        type_: libspa::sys::SPA_TYPE_OBJECT_Format,
                        id: libspa::sys::SPA_PARAM_EnumFormat,
                        properties: audio_info.into(),
                    };
                    let pod_bytes: Vec<u8> = match libspa::pod::serialize::PodSerializer::serialize(
                        std::io::Cursor::new(Vec::new()),
                        &libspa::pod::Value::Object(obj),
                    ) {
                        Ok((cur, _)) => cur.into_inner(),
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("SPA audio pod serialize failed: {e:?}")));
                            return;
                        }
                    };
                    let mut params = [libspa::pod::Pod::from_bytes(&pod_bytes).unwrap()];

                    if let Err(e) = stream.connect(
                        libspa::utils::Direction::Input,
                        None,
                        pipewire::stream::StreamFlags::AUTOCONNECT
                            | pipewire::stream::StreamFlags::MAP_BUFFERS
                            | pipewire::stream::StreamFlags::RT_PROCESS,
                        &mut params,
                    ) {
                        let _ = ready_tx.send(Err(format!("PipeWire stream connect failed: {e}")));
                        return;
                    }

                    let ml_weak = mainloop.downgrade();
                    let _attached = pw_rx.attach(mainloop.loop_(), move |_| {
                        if let Some(ml) = ml_weak.upgrade() {
                            ml.quit();
                        }
                    });

                    let _ = ready_tx.send(Ok(()));
                    mainloop.run();
                    drop(listener);
                })
                .map_err(|e| MediaError::Audio(format!("spawn PipeWire audio thread failed: {e}")))?;

            match ready_rx.recv() {
                Ok(Ok(())) => Ok(Self {
                    stop_flag,
                    pw_quit: Some(pw_tx),
                    worker: Some(handle),
                }),
                Ok(Err(msg)) => {
                    let _ = handle.join();
                    Err(MediaError::Audio(msg))
                }
                Err(_) => {
                    let _ = handle.join();
                    Err(MediaError::Audio("PipeWire audio thread exited during init".into()))
                }
            }
        }

        fn start_pulseaudio(tx: mpsc::Sender<AudioDatagram>) -> Result<Self, MediaError> {
            #[repr(C)]
            struct PaSampleSpec {
                format: c_int,
                rate: u32,
                channels: u8,
            }
            const PA_STREAM_RECORD: c_int = 2;
            const PA_SAMPLE_FLOAT32LE: c_int = 5;

            type PaSimpleNewFn = unsafe extern "C" fn(
                server: *const c_char,
                name: *const c_char,
                dir: c_int,
                dev: *const c_char,
                stream_name: *const c_char,
                ss: *const PaSampleSpec,
                map: *const c_void,
                attr: *const c_void,
                error: *mut c_int,
            ) -> *mut c_void;
            type PaSimpleReadFn = unsafe extern "C" fn(
                s: *mut c_void,
                data: *mut c_void,
                bytes: usize,
                error: *mut c_int,
            ) -> c_int;
            type PaSimpleFreeFn = unsafe extern "C" fn(s: *mut c_void);

            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
            let stop_flag = Arc::new(AtomicBool::new(false));
            let bg_stop = stop_flag.clone();

            let handle = std::thread::Builder::new()
                .name("entangle-pa-audio".into())
                .spawn(move || {
                    let lib = unsafe { libloading::Library::new("libpulse-simple.so.0") };
                    let lib = match lib {
                        Ok(l) => l,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("libpulse-simple.so.0 not found: {e}")));
                            return;
                        }
                    };
                    let pa_new: PaSimpleNewFn = match unsafe { lib.get(b"pa_simple_new\0") } {
                        Ok(f) => *f,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("pa_simple_new missing: {e}")));
                            return;
                        }
                    };
                    let pa_read: PaSimpleReadFn = match unsafe { lib.get(b"pa_simple_read\0") } {
                        Ok(f) => *f,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("pa_simple_read missing: {e}")));
                            return;
                        }
                    };
                    let pa_free: PaSimpleFreeFn = match unsafe { lib.get(b"pa_simple_free\0") } {
                        Ok(f) => *f,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("pa_simple_free missing: {e}")));
                            return;
                        }
                    };

                    let app_name = CString::new("Computer Entangle").unwrap();
                    let dev_name = CString::new("@DEFAULT_MONITOR@").unwrap();
                    let stream_name = CString::new("System Audio Loopback").unwrap();
                    let spec = PaSampleSpec {
                        format: PA_SAMPLE_FLOAT32LE,
                        rate: AUDIO_SAMPLE_RATE,
                        channels: AUDIO_CHANNELS as u8,
                    };
                    let mut err_code: c_int = 0;
                    let pa = unsafe {
                        pa_new(
                            ptr::null(),
                            app_name.as_ptr(),
                            PA_STREAM_RECORD,
                            dev_name.as_ptr(),
                            stream_name.as_ptr(),
                            &spec,
                            ptr::null(),
                            ptr::null(),
                            &mut err_code,
                        )
                    };
                    if pa.is_null() {
                        let _ = ready_tx.send(Err(format!(
                            "pa_simple_new(@DEFAULT_MONITOR@) failed (err={err_code})"
                        )));
                        return;
                    }

                    let mut packetizer = match LinuxAudioPacketizer::new(96_000) {
                        Ok(p) => p,
                        Err(e) => {
                            unsafe { pa_free(pa) };
                            let _ = ready_tx.send(Err(e.to_string()));
                            return;
                        }
                    };

                    let _ = ready_tx.send(Ok(()));
                    tracing::info!("started Linux PulseAudio @DEFAULT_MONITOR@ audio loopback");

                    let mut pcm = vec![0.0f32; AUDIO_FRAME_INTERLEAVED];
                    let byte_len = pcm.len() * std::mem::size_of::<f32>();
                    while !bg_stop.load(Ordering::Acquire) {
                        let mut read_err: c_int = 0;
                        let rc = unsafe {
                            pa_read(pa, pcm.as_mut_ptr().cast::<c_void>(), byte_len, &mut read_err)
                        };
                        if rc < 0 {
                            tracing::warn!("PulseAudio monitor read error: {read_err}");
                            break;
                        }
                        packetizer.push_stereo_f32(&pcm, &tx);
                    }
                    unsafe { pa_free(pa) };
                })
                .map_err(|e| MediaError::Audio(format!("spawn PulseAudio thread failed: {e}")))?;

            match ready_rx.recv() {
                Ok(Ok(())) => Ok(Self {
                    stop_flag,
                    pw_quit: None,
                    worker: Some(handle),
                }),
                Ok(Err(msg)) => {
                    let _ = handle.join();
                    Err(MediaError::Audio(msg))
                }
                Err(_) => {
                    let _ = handle.join();
                    Err(MediaError::Audio("PulseAudio thread exited during init".into()))
                }
            }
        }
    }

    impl Drop for LinuxAudioLoopback {
        fn drop(&mut self) {
            self.stop_flag.store(true, Ordering::Release);
            if let Some(quit) = self.pw_quit.take() {
                let _ = quit.send(());
            }
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::LinuxAudioLoopback;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_audio_packetizer_chunks_arbitrary_buffer_sizes_into_opus_datagrams() {
        let mut pkt = LinuxAudioPacketizer::new(96_000).unwrap();
        let (tx, mut rx) = mpsc::channel(8);

        // Push half a frame, then another half + full frame -> should emit exactly 2 datagrams.
        let half = vec![0.1f32; AUDIO_FRAME_INTERLEAVED / 2];
        assert_eq!(pkt.push_stereo_f32(&half, &tx), 0);
        let rest = vec![0.1f32; AUDIO_FRAME_INTERLEAVED + AUDIO_FRAME_INTERLEAVED / 2];
        assert_eq!(pkt.push_stereo_f32(&rest, &tx), 2);

        let d0 = rx.try_recv().unwrap();
        let d1 = rx.try_recv().unwrap();
        assert_eq!(d0.header.seq, 0);
        assert_eq!(d1.header.seq, 1);
        assert_eq!(d1.header.timestamp_ms, 20);
        assert!(!d0.payload.is_empty());
    }
}
