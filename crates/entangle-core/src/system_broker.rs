//! Authenticated local IPC broker & console desktop worker shared by Windows and macOS
//! system services.
//!
//! Security boundary:
//! - The privileged `SystemService` daemon owns all network sockets, Ed25519 keys, and per-device
//!   approvals.
//! - The console desktop worker has ZERO network sockets and ZERO access to `service.json`.
//! - On lock, logoff, user switch, disconnect, or revocation, the daemon drops the bridge,
//!   immediately terminating capture and releasing all held keys.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use entangle_input::{NativeCursorTracker, NativeInputInjector};
use entangle_media::{
    CaptureStream, NextFrame, ScreenCapturer, VideoEncoder, codec::openh264_codec::OpenH264Encoder,
    compute_viewport_target_dims, create_video_encoder, frame_fingerprint, scale_rgba_cow,
    supported_video_codecs,
};
use entangle_proto::{
    ConsoleSessionPhase, CursorShape, DisplayInfo, InputEvent, MAX_VIDEO_FRAME_BYTES, OsKind,
    QualityPreset, ResolutionAdaptMode, VideoCodecKind, VideoFrameHeader, read_framed,
    write_framed,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};

/// Maximum IPC frame size between daemon and console worker (16 MiB video frame + header overhead).
pub const MAX_BROKER_FRAME_BYTES: usize = MAX_VIDEO_FRAME_BYTES + 8192;

/// Target desktop context for a console worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleDesktopKind {
    /// Standard logged-in interactive user desktop (`winsta0\Default` or macOS `Aqua`).
    UserDesktop,
    /// macOS pre-login `LoginWindow` session.
    LoginWindow,
    /// Windows protected `winsta0\Winlogon` desktop (LogonUI / Lock Screen / UAC).
    WinlogonSecure,
}

/// Live snapshot of the host machine's physical console session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleSnapshot {
    pub session_id: Option<u32>,
    pub phase: ConsoleSessionPhase,
    pub desktop_name: Option<String>,
    pub user_uid: Option<u32>,
}

impl ConsoleSnapshot {
    pub fn no_console() -> Self {
        Self {
            session_id: None,
            phase: ConsoleSessionPhase::NoActiveConsole,
            desktop_name: None,
            user_uid: None,
        }
    }

    /// Whether transitioning from `self` to `other` crosses a security boundary
    /// (lock, logoff, session/user switch, or desktop switch) that MUST tear down the previous
    /// desktop worker immediately.
    pub fn crosses_security_boundary(&self, other: &Self) -> bool {
        self.session_id != other.session_id
            || self.user_uid != other.user_uid
            || self.phase != other.phase
            || self.desktop_name != other.desktop_name
    }
}

/// Explanation returned when a console phase cannot currently attach a desktop worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleAttachDenied {
    pub detail: String,
}

/// Commands sent from the privileged `SystemService` daemon to an attached console worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BrokerToWorker {
    Start {
        controller_os: OsKind,
        preferred_codec: VideoCodecKind,
    },
    SelectDisplay {
        display_id: u32,
        preferred_codec: Option<VideoCodecKind>,
        quality: QualityPreset,
    },
    ViewportUpdate {
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
        adapt_mode: ResolutionAdaptMode,
    },
    VideoConfigUpdate {
        target_bitrate_kbps: u32,
        max_fps: u8,
        scale_percent: u8,
    },
    SetMaxFps {
        max_fps: u8,
    },
    RequestKeyFrame {
        display_id: u32,
    },
    Input(InputEvent),
    Stop,
}

/// Events sent from a console worker back to the privileged `SystemService` daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WorkerToBroker {
    Hello {
        desktop_kind: ConsoleDesktopKind,
        displays: Vec<DisplayInfo>,
        supported_codecs: Vec<VideoCodecKind>,
    },
    DisplayList(Vec<DisplayInfo>),
    VideoFrame {
        header: VideoFrameHeader,
        payload: Vec<u8>,
    },
    CursorUpdate {
        visible: bool,
        shape: CursorShape,
    },
    /// Emitted when the active OS input desktop switches (e.g. Windows UAC -> `Winlogon`).
    DesktopChanged {
        desktop_name: String,
    },
    /// Emitted when OS policy/TCC blocks screen capture on the current desktop.
    CaptureUnavailable {
        reason: String,
    },
}

/// Events delivered by a live `ConsoleDesktopBridge` into `SystemService::serve_session`.
#[derive(Debug, Clone)]
pub enum ConsoleBridgeEvent {
    DisplayList(Vec<DisplayInfo>),
    VideoFrame {
        header: VideoFrameHeader,
        payload: Vec<u8>,
    },
    CursorUpdate {
        visible: bool,
        shape: CursorShape,
    },
    DesktopChanged {
        desktop_name: String,
    },
    CaptureUnavailable {
        reason: String,
    },
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Active connection from `SystemService` to one console desktop worker.
/// Dropping this handle MUST immediately stop capture and terminate/detach the worker.
pub trait ConsoleDesktopBridge: Send {
    fn displays(&self) -> Vec<DisplayInfo>;
    fn supported_codecs(&self) -> Vec<VideoCodecKind>;
    fn send_command(&self, cmd: BrokerToWorker) -> Result<(), String>;
    fn recv_event(&mut self) -> BoxFuture<'_, Option<ConsoleBridgeEvent>>;
}

/// Platform console session watcher + on-demand desktop worker spawner/broker.
pub trait ConsoleBackend: Send + Sync {
    fn subscribe(&self) -> watch::Receiver<ConsoleSnapshot>;

    fn attach_desktop(
        &self,
        snapshot: &ConsoleSnapshot,
        controller_os: OsKind,
        allow_uac_desktop: bool,
    ) -> BoxFuture<'_, Result<Box<dyn ConsoleDesktopBridge>, ConsoleAttachDenied>>;
}

/// Local IPC implementation of `ConsoleDesktopBridge` over any full-duplex byte stream
/// (Unix Domain Socket on macOS, Named Pipe on Windows, or `tokio::io::duplex` in tests).
pub struct IpcDesktopBridge {
    displays: Vec<DisplayInfo>,
    supported_codecs: Vec<VideoCodecKind>,
    cmd_tx: mpsc::Sender<BrokerToWorker>,
    event_rx: mpsc::Receiver<ConsoleBridgeEvent>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _guard: Option<Box<dyn Send + Sync>>,
}

impl IpcDesktopBridge {
    /// Perform the `Start` -> `Hello` handshake over `stream` and start background pump tasks.
    pub async fn connect<S>(
        mut stream: S,
        controller_os: OsKind,
        preferred_codec: VideoCodecKind,
        guard: Option<Box<dyn Send + Sync>>,
    ) -> Result<Self, ConsoleAttachDenied>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        write_framed(
            &mut stream,
            &BrokerToWorker::Start {
                controller_os,
                preferred_codec,
            },
            MAX_BROKER_FRAME_BYTES,
        )
        .await
        .map_err(|e| ConsoleAttachDenied {
            detail: format!("控制台桌面代理启动失败：{e}"),
        })?;

        let first: WorkerToBroker = tokio::time::timeout(
            Duration::from_secs(5),
            read_framed(&mut stream, MAX_BROKER_FRAME_BYTES),
        )
        .await
        .map_err(|_| ConsoleAttachDenied {
            detail: "等待控制台桌面代理响应超时".into(),
        })?
        .map_err(|e| ConsoleAttachDenied {
            detail: format!("控制台桌面代理通信中断：{e}"),
        })?;

        let (displays, supported_codecs) = match first {
            WorkerToBroker::Hello {
                displays,
                supported_codecs,
                ..
            } => (displays, supported_codecs),
            WorkerToBroker::CaptureUnavailable { reason } => {
                return Err(ConsoleAttachDenied { detail: reason });
            }
            _ => {
                return Err(ConsoleAttachDenied {
                    detail: "控制台桌面代理握手协议异常".into(),
                });
            }
        };

        let (mut reader, mut writer) = tokio::io::split(stream);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BrokerToWorker>(256);
        let (event_tx, event_rx) = mpsc::channel::<ConsoleBridgeEvent>(32);

        let writer_task = tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                let is_stop = matches!(cmd, BrokerToWorker::Stop);
                if write_framed(&mut writer, &cmd, MAX_BROKER_FRAME_BYTES)
                    .await
                    .is_err()
                {
                    break;
                }
                if is_stop {
                    break;
                }
            }
        });

        let reader_task = tokio::spawn(async move {
            while let Ok(msg) = read_framed::<_, WorkerToBroker>(&mut reader, MAX_BROKER_FRAME_BYTES).await {
                let event = match msg {
                    WorkerToBroker::DisplayList(d) => ConsoleBridgeEvent::DisplayList(d),
                    WorkerToBroker::VideoFrame { header, payload } => {
                        ConsoleBridgeEvent::VideoFrame { header, payload }
                    }
                    WorkerToBroker::CursorUpdate { visible, shape } => {
                        ConsoleBridgeEvent::CursorUpdate { visible, shape }
                    }
                    WorkerToBroker::DesktopChanged { desktop_name } => {
                        ConsoleBridgeEvent::DesktopChanged { desktop_name }
                    }
                    WorkerToBroker::CaptureUnavailable { reason } => {
                        ConsoleBridgeEvent::CaptureUnavailable { reason }
                    }
                    WorkerToBroker::Hello { .. } => continue,
                };
                if event_tx.send(event).await.is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            displays,
            supported_codecs,
            cmd_tx,
            event_rx,
            tasks: vec![writer_task, reader_task],
            _guard: guard,
        })
    }
}

impl ConsoleDesktopBridge for IpcDesktopBridge {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.clone()
    }

    fn supported_codecs(&self) -> Vec<VideoCodecKind> {
        self.supported_codecs.clone()
    }

    fn send_command(&self, cmd: BrokerToWorker) -> Result<(), String> {
        self.cmd_tx
            .try_send(cmd)
            .map_err(|_| "控制台桌面代理通道已关闭或繁忙".to_string())
    }

    fn recv_event(&mut self) -> BoxFuture<'_, Option<ConsoleBridgeEvent>> {
        Box::pin(self.event_rx.recv())
    }
}

impl Drop for IpcDesktopBridge {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(BrokerToWorker::Stop);
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

/// Run one console desktop worker session over `stream` until `BrokerToWorker::Stop` or EOF.
///
/// Guarantees that capture streams stop and all injected keys/buttons are released before exit.
pub async fn run_console_worker<S>(
    mut stream: S,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
    desktop_kind: ConsoleDesktopKind,
    probe_capture_before_hello: bool,
    desktop_switch_rx: Option<tokio::sync::oneshot::Receiver<String>>,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let start_cmd: BrokerToWorker = read_framed(&mut stream, MAX_BROKER_FRAME_BYTES)
        .await
        .map_err(|e| format!("failed to read Start command: {e}"))?;
    let BrokerToWorker::Start {
        controller_os,
        preferred_codec,
    } = start_cmd
    else {
        return Err("expected BrokerToWorker::Start".into());
    };

    let displays = capturer.list_displays().unwrap_or_default();
    if displays.is_empty() {
        let _ = write_framed(
            &mut stream,
            &WorkerToBroker::CaptureUnavailable {
                reason: "当前控制台会话未检测到可用显示器或屏幕录制权限未就绪".into(),
            },
            MAX_BROKER_FRAME_BYTES,
        )
        .await;
        return Ok(());
    }

    if probe_capture_before_hello {
        let probe_id = displays
            .iter()
            .find(|d| d.is_primary)
            .unwrap_or(&displays[0])
            .id;
        let probe_cap = capturer.clone();
        let probe = tokio::task::spawn_blocking(move || probe_cap.capture_frame(probe_id, 0))
            .await
            .map_err(|e| format!("capture probe join failed: {e}"))?;
        if let Err(err) = probe {
            let _ = write_framed(
                &mut stream,
                &WorkerToBroker::CaptureUnavailable {
                    reason: format!("受保护登录界面暂不允许屏幕采集（{err}），本机登录后将自动恢复桌面串流"),
                },
                MAX_BROKER_FRAME_BYTES,
            )
            .await;
            return Ok(());
        }
    }

    let codecs = supported_video_codecs();
    write_framed(
        &mut stream,
        &WorkerToBroker::Hello {
            desktop_kind,
            displays: displays.clone(),
            supported_codecs: codecs,
        },
        MAX_BROKER_FRAME_BYTES,
    )
    .await
    .map_err(|e| format!("failed to send WorkerToBroker::Hello: {e}"))?;

    let (mut reader, mut writer) = tokio::io::split(stream);
    let (out_tx, mut out_rx) = mpsc::channel::<WorkerToBroker>(16);

    struct RunningGuard(Arc<AtomicBool>);
    impl Drop for RunningGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Relaxed);
        }
    }

    let running = Arc::new(AtomicBool::new(true));
    let _running_guard = RunningGuard(running.clone());
    let displays_shared = Arc::new(RwLock::new(displays.clone()));
    let active_display_id = Arc::new(AtomicU32::new(
        displays
            .iter()
            .find(|d| d.is_primary)
            .unwrap_or(&displays[0])
            .id,
    ));
    let target_bitrate_kbps = Arc::new(AtomicU32::new(10_000));
    let max_fps = Arc::new(AtomicU8::new(60));
    let viewer_fps_cap = Arc::new(AtomicU8::new(60));
    let scale_percent = Arc::new(AtomicU8::new(100));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    let preferred_codec_slot = Arc::new(RwLock::new(preferred_codec));
    let viewport_slot = Arc::new(RwLock::new((0u32, 0u32, ResolutionAdaptMode::ViewportScale)));

    let writer_running = running.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if write_framed(&mut writer, &msg, MAX_BROKER_FRAME_BYTES)
                .await
                .is_err()
            {
                break;
            }
        }
        writer_running.store(false, Ordering::Relaxed);
    });

    // Optional external desktop-switch watcher (e.g. Windows UAC switching to Winlogon)
    let switch_task = desktop_switch_rx.map(|rx| {
        let s_run = running.clone();
        let s_out = out_tx.clone();
        tokio::spawn(async move {
            if let Ok(desktop_name) = rx.await {
                let _ = s_out
                    .send(WorkerToBroker::DesktopChanged { desktop_name })
                    .await;
                s_run.store(false, Ordering::Relaxed);
            }
        })
    });

    // Capture + Encode blocking thread
    let v_run = running.clone();
    let v_cap = capturer.clone();
    let v_disp = active_display_id.clone();
    let v_bitrate = target_bitrate_kbps.clone();
    let v_fps = max_fps.clone();
    let v_viewer_cap = viewer_fps_cap.clone();
    let v_scale = scale_percent.clone();
    let v_kf = force_keyframe.clone();
    let v_codec = preferred_codec_slot.clone();
    let v_vp = viewport_slot.clone();
    let v_out = out_tx.clone();
    let video_task = tokio::task::spawn_blocking(move || {
        struct BrokerEncoder {
            codec: VideoCodecKind,
            width: u32,
            height: u32,
            fps: u8,
            inner: Box<dyn VideoEncoder>,
        }
        let started = Instant::now();
        let mut frame_id: u64 = 1;
        let mut encoder: Option<BrokerEncoder> = None;
        let mut stream_opt: Option<(u32, u8, Box<dyn CaptureStream>)> = None;
        let mut last_fp: Option<u64> = None;
        let mut last_send = Instant::now() - Duration::from_secs(1);

        while v_run.load(Ordering::Relaxed) {
            let loop_start = Instant::now();
            let base_fps = v_fps.load(Ordering::Relaxed).clamp(5, 60);
            let cap_fps = v_viewer_cap.load(Ordering::Relaxed).clamp(5, 60);
            let fps = base_fps.min(cap_fps);
            let frame_interval = Duration::from_micros(1_000_000 / u64::from(fps));
            let disp_id = v_disp.load(Ordering::Relaxed);
            let pts_us = started.elapsed().as_micros() as u64;

            let need_reopen = stream_opt
                .as_ref()
                .is_none_or(|(id, sfps, _)| *id != disp_id || *sfps != fps);
            if need_reopen {
                stream_opt = None;
                if let Ok(Some(s)) = v_cap.open_stream(disp_id, fps) {
                    stream_opt = Some((disp_id, fps, s));
                }
                last_fp = None;
                v_kf.store(true, Ordering::Relaxed);
            }

            let is_polling = stream_opt.is_none();
            let captured = if let Some((_, _, ref mut stream)) = stream_opt {
                match stream.next_frame(frame_interval, pts_us) {
                    Ok(NextFrame::Frame(f)) => Some(f),
                    Ok(NextFrame::Timeout) => None,
                    Err(_) => {
                        stream_opt = None;
                        v_cap.capture_frame(disp_id, pts_us).ok()
                    }
                }
            } else {
                v_cap.capture_frame(disp_id, pts_us).ok()
            };

            let Some(raw) = captured else {
                if is_polling {
                    std::thread::sleep(frame_interval.min(Duration::from_millis(40)));
                }
                continue;
            };

            let want_kf = v_kf.swap(false, Ordering::Relaxed);
            if !is_polling
                && fps < 60
                && !want_kf
                && last_send.elapsed() < Duration::from_micros(900_000 / u64::from(fps))
            {
                continue;
            }
            let fp = frame_fingerprint(&raw.rgba, raw.width, raw.height);
            if !want_kf && last_fp == Some(fp) && last_send.elapsed() < Duration::from_millis(600) {
                continue;
            }
            last_fp = Some(fp);

            let (vp_w, vp_h, adapt_mode) = *v_vp.read();
            let scale_pct = v_scale.load(Ordering::Relaxed);
            let (target_w, target_h) = match adapt_mode {
                ResolutionAdaptMode::Native => {
                    compute_viewport_target_dims(raw.width, raw.height, 0, 0, scale_pct)
                }
                ResolutionAdaptMode::ViewportScale | ResolutionAdaptMode::MatchDisplay => {
                    compute_viewport_target_dims(raw.width, raw.height, vp_w, vp_h, scale_pct)
                }
            };

            let (sw, sh, scaled) =
                scale_rgba_cow(&raw.rgba, raw.width, raw.height, target_w, target_h);
            let desired_codec = *v_codec.read();
            let raw_br = v_bitrate.load(Ordering::Relaxed);
            let br = crate::host::scale_bitrate_for_fps(raw_br, base_fps, fps);

            let need_enc = encoder.as_ref().is_none_or(|e| {
                e.codec != desired_codec || e.width != sw || e.height != sh || e.fps != fps
            });
            if need_enc {
                encoder = None;
                let created = create_video_encoder(desired_codec, sw, sh, br, fps).or_else(|_| {
                    OpenH264Encoder::new(br, fps).map(|e| Box::new(e) as Box<dyn VideoEncoder>)
                });
                if let Ok(enc) = created {
                    encoder = Some(BrokerEncoder {
                        codec: enc.codec_kind(),
                        width: sw,
                        height: sh,
                        fps,
                        inner: enc,
                    });
                }
            }

            let Some(enc_slot) = encoder.as_mut() else {
                continue;
            };
            let enc = &mut enc_slot.inner;
            enc.set_bitrate_kbps(br);
            let Ok(pkt) = enc.encode_rgba(scaled.as_ref(), sw, sh, want_kf) else {
                encoder = None;
                v_kf.store(true, Ordering::Relaxed);
                continue;
            };
            if pkt.data.is_empty() {
                continue;
            }

            let hdr = VideoFrameHeader {
                display_id: disp_id,
                frame_id,
                pts_us,
                codec: pkt.codec,
                width: pkt.width,
                height: pkt.height,
                is_keyframe: pkt.is_keyframe,
                payload_len: pkt.data.len() as u32,
            };
            frame_id = frame_id.wrapping_add(1);
            last_send = Instant::now();
            if v_out
                .try_send(WorkerToBroker::VideoFrame {
                    header: hdr,
                    payload: pkt.data,
                })
                .is_err()
                && pkt.is_keyframe
            {
                v_kf.store(true, Ordering::Relaxed);
            }

            if is_polling {
                let elapsed = loop_start.elapsed();
                if elapsed < frame_interval {
                    std::thread::sleep(frame_interval - elapsed);
                }
            }
        }
    });

    // Cursor shape watcher (~20Hz)
    let c_run = running.clone();
    let c_out = out_tx.clone();
    let cursor_task = tokio::spawn(async move {
        if !enable_native_input {
            return;
        }
        let mut tracker = NativeCursorTracker::new();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        while c_run.load(Ordering::Relaxed) {
            tick.tick().await;
            if let Some((visible, shape)) = tracker.poll() {
                let _ = c_out.try_send(WorkerToBroker::CursorUpdate { visible, shape });
            }
        }
    });

    let mut injector = if enable_native_input {
        NativeInputInjector::new(controller_os).ok()
    } else {
        None
    };

    // Inbound commands from daemon
    while running.load(Ordering::Relaxed) {
        let Ok(cmd) = read_framed::<_, BrokerToWorker>(&mut reader, MAX_BROKER_FRAME_BYTES).await
        else {
            break;
        };
        match cmd {
            BrokerToWorker::SelectDisplay {
                display_id,
                preferred_codec,
                quality,
            } => {
                active_display_id.store(display_id, Ordering::Relaxed);
                if let Some(c) = preferred_codec {
                    *preferred_codec_slot.write() = c;
                }
                let (br, fps) = match quality {
                    QualityPreset::Ultra => (16_000, 60),
                    QualityPreset::Balanced => (8_000, 60),
                    QualityPreset::LowLatency => (4_000, 45),
                    QualityPreset::Auto => (10_000, 60),
                };
                target_bitrate_kbps.store(br, Ordering::Relaxed);
                max_fps.store(fps, Ordering::Relaxed);
                force_keyframe.store(true, Ordering::Relaxed);
            }
            BrokerToWorker::ViewportUpdate {
                physical_width,
                physical_height,
                adapt_mode,
                ..
            } => {
                *viewport_slot.write() = (physical_width, physical_height, adapt_mode);
                force_keyframe.store(true, Ordering::Relaxed);
            }
            BrokerToWorker::VideoConfigUpdate {
                target_bitrate_kbps: br,
                max_fps: fps,
                scale_percent: sc,
            } => {
                target_bitrate_kbps.store(br.clamp(500, 50_000), Ordering::Relaxed);
                max_fps.store(fps.clamp(5, 60), Ordering::Relaxed);
                scale_percent.store(sc.clamp(25, 100), Ordering::Relaxed);
            }
            BrokerToWorker::SetMaxFps { max_fps: cap } => {
                viewer_fps_cap.store(cap.clamp(5, 60), Ordering::Relaxed);
            }
            BrokerToWorker::RequestKeyFrame { .. } => {
                force_keyframe.store(true, Ordering::Relaxed);
            }
            BrokerToWorker::Input(ev) => {
                if let Some(inj) = injector.as_mut() {
                    let current_displays = displays_shared.read().clone();
                    let _ = inj.inject(&ev, &current_displays);
                }
            }
            BrokerToWorker::Stop => break,
            BrokerToWorker::Start { .. } => {}
        }
    }

    running.store(false, Ordering::Relaxed);
    if let Some(inj) = injector.as_mut() {
        inj.release_all();
    }
    if let Some(t) = switch_task {
        t.abort();
    }
    cursor_task.abort();
    let _ = tokio::time::timeout(Duration::from_millis(400), video_task).await;
    drop(out_tx);
    writer_task.abort();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use entangle_media::MockScreenCapturer;

    #[tokio::test]
    async fn ipc_desktop_bridge_streams_frames_and_stops_cleanly() {
        let (daemon_end, worker_end) = tokio::io::duplex(2 * 1024 * 1024);
        let capturer: Arc<dyn ScreenCapturer> = Arc::new(MockScreenCapturer::new(320, 180));

        let worker_task = tokio::spawn(run_console_worker(
            worker_end,
            capturer,
            false,
            ConsoleDesktopKind::UserDesktop,
            false,
            None,
        ));

        let mut bridge = IpcDesktopBridge::connect(
            daemon_end,
            OsKind::MacOs,
            VideoCodecKind::H264,
            None,
        )
        .await
        .expect("bridge handshake should succeed");

        assert_eq!(bridge.displays().len(), 2);
        assert!(!bridge.supported_codecs().is_empty());

        let got_frame = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = bridge.recv_event().await {
                if let ConsoleBridgeEvent::VideoFrame { header, payload } = ev {
                    assert_eq!(header.width, 320);
                    assert_eq!(header.height, 180);
                    assert!(!payload.is_empty());
                    return true;
                }
            }
            false
        })
        .await
        .expect("expected video frame from worker");
        assert!(got_frame);

        // Dropping the bridge sends Stop and terminates the worker promptly
        drop(bridge);
        tokio::time::timeout(Duration::from_secs(2), worker_task)
            .await
            .expect("worker should exit promptly")
            .unwrap()
            .unwrap();
    }
}
