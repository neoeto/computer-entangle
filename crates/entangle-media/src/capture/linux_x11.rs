//! Linux X11 high-performance screen capture backend:
//! - Multi-monitor geometry, DPI scale, and refresh rate via `XRandR`
//! - Low-latency persistent capture stream via `MIT-SHM` (`XShmGetImage`) + `XDamage`
//!   so static desktops consume near-zero CPU and avoid per-frame X11 socket allocations
//! - Graceful fallback to root window / `GetImage` when `XRandR` or `MIT-SHM` is unavailable
//!   (e.g. headless `Xvfb` or restricted container IPC)

use rayon::prelude::*;

/// Convert a strided BGRA / BGRx pixel buffer into tightly packed RGBA8 (`alpha = 255`).
/// Shared by Linux X11 `MIT-SHM` capture and Wayland `PipeWire` capture streams.
pub fn bgra_strided_to_rgba(
    src: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    dst: &mut Vec<u8>,
) {
    let dst_row_bytes = width.saturating_mul(4);
    let total_bytes = dst_row_bytes.saturating_mul(height);
    if dst.len() != total_bytes {
        dst.resize(total_bytes, 255);
    }
    if width == 0 || height == 0 || src_stride < dst_row_bytes {
        return;
    }

    dst.par_chunks_exact_mut(dst_row_bytes)
        .enumerate()
        .for_each(|(row, dst_row)| {
            let src_start = row * src_stride;
            let src_end = src_start + dst_row_bytes;
            if let Some(src_row) = src.get(src_start..src_end) {
                for (s, d) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
            }
        });
}

/// Compute refresh rate (Hz) from XRandR `ModeInfo` timing fields.
pub fn randr_refresh_hz(dot_clock: u32, htotal: u16, vtotal: u16, mode_flags: u32) -> f64 {
    if dot_clock == 0 || htotal == 0 || vtotal == 0 {
        return 60.0;
    }
    // RandR ModeFlag bits: INTERLACE = 0x10, DOUBLE_SCAN = 0x20
    let mut vtotal_eff = vtotal as f64;
    if (mode_flags & 0x20) != 0 {
        vtotal_eff *= 2.0;
    }
    if (mode_flags & 0x10) != 0 {
        vtotal_eff /= 2.0;
    }
    let denom = (htotal as f64) * vtotal_eff;
    if denom <= 0.0 {
        60.0
    } else {
        (dot_clock as f64) / denom
    }
}

/// Detect whether the current Linux environment is primarily a Wayland desktop session.
pub fn is_wayland_session() -> bool {
    std::env::var("XDG_SESSION_TYPE")
        .map(|v| v.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Detect whether an X11 `$DISPLAY` is configured in the environment.
pub fn has_x11_display_env() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use entangle_proto::DisplayInfo;
    use parking_lot::Mutex;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::damage::{self, ConnectionExt as _};
    use x11rb::protocol::randr::{self, ConnectionExt as _};
    use x11rb::protocol::shm::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat};
    use x11rb::rust_connection::RustConnection;

    use super::{bgra_strided_to_rgba, randr_refresh_hz};
    use crate::MediaError;
    use crate::capture::{CaptureStream, CapturedFrame, NextFrame};

    #[derive(Debug, Clone)]
    struct X11DisplayRect {
        id: u32,
        name: String,
        is_primary: bool,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_factor: f32,
        refresh_hz: f32,
    }

    fn detect_x11_scale_factor() -> f32 {
        if let Ok(raw) = std::env::var("GDK_SCALE")
            && let Ok(v) = raw.trim().parse::<f32>()
            && v.is_finite()
            && (0.5..=4.0).contains(&v)
        {
            return v;
        }
        if let Ok(raw) = std::env::var("QT_SCALE_FACTOR")
            && let Ok(v) = raw.trim().parse::<f32>()
            && v.is_finite()
            && (0.5..=4.0).contains(&v)
        {
            return v;
        }
        1.0
    }

    fn query_x11_displays(
        conn: &RustConnection,
        screen_num: usize,
    ) -> Result<Vec<X11DisplayRect>, MediaError> {
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let scale_factor = detect_x11_scale_factor();

        if let Some(resources) = conn
            .randr_get_screen_resources_current(root)
            .ok()
            .and_then(|c| c.reply().ok())
        {
            let primary_output = conn
                .randr_get_output_primary(root)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.output)
                .unwrap_or(0);

            let mut displays = Vec::new();
            for &output in &resources.outputs {
                let Some(out_info) = conn
                    .randr_get_output_info(output, resources.config_timestamp)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if out_info.crtc == 0 || out_info.connection == randr::Connection::DISCONNECTED {
                    continue;
                }
                let Some(crtc_info) = conn
                    .randr_get_crtc_info(out_info.crtc, resources.config_timestamp)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if crtc_info.width == 0 || crtc_info.height == 0 {
                    continue;
                }
                let refresh_hz = resources
                    .modes
                    .iter()
                    .find(|m| m.id == crtc_info.mode)
                    .map(|m| {
                        randr_refresh_hz(
                            m.dot_clock,
                            m.htotal,
                            m.vtotal,
                            u32::from(m.mode_flags),
                        ) as f32
                    })
                    .unwrap_or(60.0);

                let name = String::from_utf8_lossy(&out_info.name).trim().to_string();
                displays.push(X11DisplayRect {
                    id: output,
                    name: if name.is_empty() {
                        format!("Display {}", displays.len() + 1)
                    } else {
                        name
                    },
                    is_primary: output == primary_output,
                    x: i32::from(crtc_info.x),
                    y: i32::from(crtc_info.y),
                    width: u32::from(crtc_info.width),
                    height: u32::from(crtc_info.height),
                    scale_factor,
                    refresh_hz,
                });
            }

            if !displays.is_empty() {
                if !displays.iter().any(|d| d.is_primary) {
                    displays[0].is_primary = true;
                }
                return Ok(displays);
            }
        }

        // Fallback for bare X servers (e.g. Xvfb without RandR outputs)
        let width = u32::from(screen.width_in_pixels);
        let height = u32::from(screen.height_in_pixels);
        if width == 0 || height == 0 {
            return Ok(Vec::new());
        }
        Ok(vec![X11DisplayRect {
            id: 1,
            name: "X11 Root".into(),
            is_primary: true,
            x: 0,
            y: 0,
            width,
            height,
            scale_factor,
            refresh_hz: 60.0,
        }])
    }

    pub fn list_x11_displays() -> Result<Vec<DisplayInfo>, MediaError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| MediaError::Capture(format!("X11 connect failed: {e}")))?;
        let rects = query_x11_displays(&conn, screen_num)?;
        Ok(rects
            .into_iter()
            .map(|r| DisplayInfo {
                id: r.id,
                name: r.name,
                is_primary: r.is_primary,
                origin_x: r.x,
                origin_y: r.y,
                width: r.width,
                height: r.height,
                scale_factor: r.scale_factor,
            })
            .collect())
    }

    pub fn display_refresh_rate_x11(display_id: u32) -> Option<f32> {
        let (conn, screen_num) = RustConnection::connect(None).ok()?;
        let rects = query_x11_displays(&conn, screen_num).ok()?;
        rects
            .into_iter()
            .find(|r| r.id == display_id)
            .map(|r| r.refresh_hz)
    }

    pub fn capture_x11_single_frame(
        display_id: u32,
        pts_us: u64,
    ) -> Result<CapturedFrame, MediaError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| MediaError::Capture(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        let rects = query_x11_displays(&conn, screen_num)?;
        let target = rects
            .into_iter()
            .find(|r| r.id == display_id)
            .ok_or(MediaError::DisplayNotFound(display_id))?;

        let reply = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                root,
                target.x as i16,
                target.y as i16,
                target.width as u16,
                target.height as u16,
                !0u32,
            )
            .map_err(|e| MediaError::Capture(format!("X11 GetImage failed: {e}")))?
            .reply()
            .map_err(|e| MediaError::Capture(format!("X11 GetImage reply failed: {e}")))?;

        let w = target.width as usize;
        let h = target.height as usize;
        let mut rgba = Vec::with_capacity(w * h * 4);
        bgra_strided_to_rgba(&reply.data, w * 4, w, h, &mut rgba);
        Ok(CapturedFrame {
            display_id,
            width: target.width,
            height: target.height,
            pts_us,
            rgba,
        })
    }

    struct ShmSegment {
        seg: shm::Seg,
        shmid: i32,
        addr: *mut u8,
        len: usize,
    }

    // SAFETY: `ShmSegment` owns the mapped SysV shared memory pointer exclusively for this stream.
    unsafe impl Send for ShmSegment {}

    impl ShmSegment {
        fn create(conn: &RustConnection, byte_len: usize) -> Option<Self> {
            let _ = conn.shm_query_version().ok()?.reply().ok()?;
            let shmid = unsafe {
                libc::shmget(
                    libc::IPC_PRIVATE,
                    byte_len,
                    libc::IPC_CREAT | 0o600,
                )
            };
            if shmid < 0 {
                return None;
            }
            let addr = unsafe { libc::shmat(shmid, ptr::null(), 0) };
            // Mark for deletion immediately so even on abrupt process crash no SHM segment leaks.
            unsafe {
                libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
            }
            if addr.is_null() || addr == (-1isize as *mut c_void) {
                return None;
            }
            let Ok(seg) = conn.generate_id() else {
                unsafe {
                    libc::shmdt(addr);
                }
                return None;
            };
            if conn
                .shm_attach(seg, shmid as u32, false)
                .ok()
                .and_then(|c| c.check().ok())
                .is_none()
            {
                unsafe {
                    libc::shmdt(addr);
                }
                return None;
            }
            Some(Self {
                seg,
                shmid,
                addr: addr.cast::<u8>(),
                len: byte_len,
            })
        }

        fn as_slice(&self) -> &[u8] {
            unsafe { std::slice::from_raw_parts(self.addr, self.len) }
        }
    }

    pub struct X11CaptureStream {
        conn: RustConnection,
        root: xproto::Window,
        display_id: u32,
        origin_x: i16,
        origin_y: i16,
        width: u32,
        height: u32,
        min_frame_interval: Duration,
        last_frame_at: Option<Instant>,
        received_any: bool,
        shm: Option<ShmSegment>,
        damage: Option<damage::Damage>,
        pool: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl X11CaptureStream {
        fn take_buffer(&self, bytes: usize) -> Vec<u8> {
            let mut pool = self.pool.lock();
            if let Some(mut buf) = pool.pop() {
                if buf.len() != bytes {
                    buf.resize(bytes, 255);
                }
                buf
            } else {
                vec![255u8; bytes]
            }
        }

        fn grab_rgba(&self) -> Result<Vec<u8>, MediaError> {
            let w = self.width as usize;
            let h = self.height as usize;
            let bytes = w * h * 4;
            let mut dst = self.take_buffer(bytes);

            if let Some(shm) = &self.shm {
                self.conn
                    .shm_get_image(
                        self.root,
                        self.origin_x,
                        self.origin_y,
                        self.width as u16,
                        self.height as u16,
                        !0u32,
                        ImageFormat::Z_PIXMAP.into(),
                        shm.seg,
                        0,
                    )
                    .map_err(|e| MediaError::Capture(format!("XShmGetImage failed: {e}")))?
                    .reply()
                    .map_err(|e| MediaError::Capture(format!("XShmGetImage reply failed: {e}")))?;
                bgra_strided_to_rgba(shm.as_slice(), w * 4, w, h, &mut dst);
            } else {
                let reply = self
                    .conn
                    .get_image(
                        ImageFormat::Z_PIXMAP,
                        self.root,
                        self.origin_x,
                        self.origin_y,
                        self.width as u16,
                        self.height as u16,
                        !0u32,
                    )
                    .map_err(|e| MediaError::Capture(format!("X11 GetImage failed: {e}")))?
                    .reply()
                    .map_err(|e| MediaError::Capture(format!("X11 GetImage reply failed: {e}")))?;
                bgra_strided_to_rgba(&reply.data, w * 4, w, h, &mut dst);
            }
            Ok(dst)
        }

        fn drain_damage_events(&self) -> bool {
            let mut saw_damage = false;
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                if matches!(ev, Event::DamageNotify(_)) {
                    saw_damage = true;
                }
            }
            if saw_damage && let Some(dmg) = self.damage {
                let _ = self.conn.damage_subtract(dmg, x11rb::NONE, x11rb::NONE);
                let _ = self.conn.flush();
            }
            saw_damage
        }
    }

    impl CaptureStream for X11CaptureStream {
        fn next_frame(&mut self, timeout: Duration, pts_us: u64) -> Result<NextFrame, MediaError> {
            let deadline = Instant::now() + timeout;

            // Respect max FPS pacing
            if let Some(prev) = self.last_frame_at {
                let elapsed = prev.elapsed();
                if elapsed < self.min_frame_interval {
                    let wait = (self.min_frame_interval - elapsed).min(timeout);
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                }
            }

            if self.received_any && self.damage.is_some() {
                // Wait for XDamage notification up to `timeout` so static desktops stay idle.
                loop {
                    if self.drain_damage_events() {
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Ok(NextFrame::Timeout);
                    }
                    let step = (deadline - now).min(Duration::from_millis(4));
                    std::thread::sleep(step);
                }
            }

            let rgba = self.grab_rgba()?;
            self.received_any = true;
            self.last_frame_at = Some(Instant::now());
            Ok(NextFrame::Frame(CapturedFrame {
                display_id: self.display_id,
                width: self.width,
                height: self.height,
                pts_us,
                rgba,
            }))
        }

        fn recycle_buffer(&self, buf: Vec<u8>) {
            let mut pool = self.pool.lock();
            if pool.len() < 4 {
                pool.push(buf);
            }
        }

        fn display_id(&self) -> u32 {
            self.display_id
        }
    }

    impl Drop for X11CaptureStream {
        fn drop(&mut self) {
            if let Some(dmg) = self.damage.take() {
                let _ = self.conn.damage_destroy(dmg);
            }
            if let Some(shm) = self.shm.take() {
                let _ = self.conn.shm_detach(shm.seg);
                let _ = self.conn.flush();
                unsafe {
                    libc::shmdt(shm.addr.cast::<c_void>());
                }
                let _ = shm.shmid;
            }
        }
    }

    pub fn open_x11_stream(
        display_id: u32,
        max_fps: u8,
    ) -> Result<Option<Box<dyn CaptureStream>>, MediaError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| MediaError::Capture(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        let rects = query_x11_displays(&conn, screen_num)?;
        let target = rects
            .into_iter()
            .find(|r| r.id == display_id)
            .ok_or(MediaError::DisplayNotFound(display_id))?;

        let byte_len = (target.width as usize)
            .saturating_mul(target.height as usize)
            .saturating_mul(4);
        let shm = ShmSegment::create(&conn, byte_len);

        let damage = conn
            .damage_query_version(1, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|_| {
                let id = conn.generate_id().ok()?;
                conn.damage_create(id, root, damage::ReportLevel::RAW_RECTANGLES)
                    .ok()?
                    .check()
                    .ok()?;
                Some(id)
            });

        let fps = max_fps.clamp(5, 120) as u64;
        tracing::info!(
            display_id,
            width = target.width,
            height = target.height,
            shm = shm.is_some(),
            damage = damage.is_some(),
            fps,
            "started Linux X11 capture stream"
        );

        Ok(Some(Box::new(X11CaptureStream {
            conn,
            root,
            display_id,
            origin_x: target.x as i16,
            origin_y: target.y as i16,
            width: target.width,
            height: target.height,
            min_frame_interval: Duration::from_micros(1_000_000 / fps),
            last_frame_at: None,
            received_any: false,
            shm,
            damage,
            pool: Arc::new(Mutex::new(Vec::with_capacity(4))),
        })))
    }
}

#[cfg(target_os = "linux")]
pub use imp::{
    capture_x11_single_frame, display_refresh_rate_x11, list_x11_displays, open_x11_stream,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_strided_to_rgba_converts_and_forces_opaque_alpha() {
        // 2x2 image with 12-byte stride (4 bytes padding per row)
        let src = vec![
            10, 20, 30, 0, 40, 50, 60, 128, 99, 99, 99, 99, // row 0
            70, 80, 90, 0, 100, 110, 120, 255, 88, 88, 88, 88, // row 1
        ];
        let mut dst = Vec::new();
        bgra_strided_to_rgba(&src, 12, 2, 2, &mut dst);
        assert_eq!(
            dst,
            vec![
                30, 20, 10, 255, 60, 50, 40, 255, // row 0 RGBA
                90, 80, 70, 255, 120, 110, 100, 255, // row 1 RGBA
            ]
        );
    }

    #[test]
    fn randr_refresh_hz_matches_standard_1080p60_and_interlace_flags() {
        // Standard CEA 1920x1080@60Hz: dot_clock=148_500_000, htotal=2200, vtotal=1125
        let hz = randr_refresh_hz(148_500_000, 2200, 1125, 0);
        assert!((hz - 60.0).abs() < 0.05, "expected ~60Hz, got {hz}");

        let interlaced = randr_refresh_hz(74_250_000, 2200, 1125, 0x10);
        assert!(
            (interlaced - 60.0).abs() < 0.05,
            "expected ~60Hz interlaced, got {interlaced}"
        );
    }
}
