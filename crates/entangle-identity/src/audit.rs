//! Persistent local security audit log (`audit.jsonl`) for host-side accountability:
//! records authentication failures, PIN auto-rotations, manual approval rejections,
//! remote session start/end (with route, duration, granted permissions & auto-lock status),
//! file transfer details, and security policy changes.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use entangle_proto::{OsKind, SessionPermissions};
use serde::{Deserialize, Serialize};

const MAX_RETAINED_ENTRIES: usize = 2_000;
const COMPACT_THRESHOLD_LINES: usize = 2_400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AuditEventKind {
    AuthFailed {
        source: String,
        route: String,
        reason: String,
        #[serde(default)]
        pin_rotated: bool,
    },
    ApprovalDenied {
        device_id: String,
        device_name: String,
        remote_addr: String,
        reason: String,
    },
    SessionStarted {
        session_id: u64,
        device_id: String,
        device_name: String,
        os: OsKind,
        route: String,
        remote_addr: String,
        session_mode: String,
        permissions: SessionPermissions,
    },
    SessionEnded {
        session_id: u64,
        device_id: String,
        device_name: String,
        route: String,
        duration_secs: u64,
        reason: String,
        #[serde(default)]
        auto_locked: bool,
    },
    FileTransferred {
        session_id: u64,
        device_id: String,
        device_name: String,
        direction: String,
        remote_path: String,
        bytes: u64,
        ok: bool,
    },
    SecurityPolicyChanged {
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLogEntry {
    pub id: u64,
    pub timestamp_unix_secs: u64,
    /// Local wall-clock timestamp with UTC offset (RFC 3339, e.g. `2026-12-29T10:06:19+08:00`).
    /// Optional for backward compatibility with older `audit.jsonl` entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_local: Option<String>,
    pub kind: AuditEventKind,
}

impl AuditLogEntry {
    pub fn category_tag(&self) -> &'static str {
        match &self.kind {
            AuditEventKind::SessionStarted { .. } | AuditEventKind::SessionEnded { .. } => {
                "session"
            }
            AuditEventKind::FileTransferred { .. } => "file",
            AuditEventKind::AuthFailed { .. }
            | AuditEventKind::ApprovalDenied { .. }
            | AuditEventKind::SecurityPolicyChanged { .. } => "security",
        }
    }
}

/// Thread-safe append-only JSONL audit log store persisted alongside `config.json`.
#[derive(Clone, Debug)]
pub struct AuditLogStore {
    path: PathBuf,
    io_lock: Arc<Mutex<()>>,
    next_id: Arc<AtomicU64>,
}

impl AuditLogStore {
    pub fn from_path(path: PathBuf) -> Self {
        let initial_next = Self::scan_max_id(&path).saturating_add(1).max(1);
        Self {
            path,
            io_lock: Arc::new(Mutex::new(())),
            next_id: Arc::new(AtomicU64::new(initial_next)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn scan_max_id(path: &Path) -> u64 {
        let Ok(file) = fs::File::open(path) else {
            return 0;
        };
        let mut max_id = 0u64;
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if let Ok(entry) = serde_json::from_str::<AuditLogEntry>(&line) {
                max_id = max_id.max(entry.id);
            }
        }
        max_id
    }

    /// Append a new security audit event to disk.
    pub fn append(&self, kind: AuditEventKind) -> io::Result<AuditLogEntry> {
        let timestamp_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let timestamp_local = Some(format_unix_rfc3339_local(timestamp_unix_secs));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = AuditLogEntry {
            id,
            timestamp_unix_secs,
            timestamp_local,
            kind,
        };
        let line = serde_json::to_string(&entry)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{line}")?;
        file.flush()?;
        drop(file);

        // Compact if file grew beyond threshold so disk usage stays strictly bounded
        self.compact_if_needed_locked();
        Ok(entry)
    }

    /// Load up to `limit` most recent audit entries (newest first).
    pub fn load_recent(&self, limit: usize) -> Vec<AuditLogEntry> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(file) = fs::File::open(&self.path) else {
            return Vec::new();
        };
        let mut all: Vec<AuditLogEntry> = BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<AuditLogEntry>(&line).ok())
            .collect();
        all.reverse();
        if limit > 0 && all.len() > limit {
            all.truncate(limit);
        }
        all
    }

    /// Export all persisted audit entries as a pretty-printed JSON array to `dest`.
    pub fn export_json(&self, dest: &Path) -> io::Result<usize> {
        let mut entries = self.load_recent(0);
        for entry in &mut entries {
            if entry.timestamp_local.is_none() {
                entry.timestamp_local = Some(format_unix_rfc3339_local(entry.timestamp_unix_secs));
            }
        }
        let count = entries.len();
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&entries)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(dest, json)?;
        Ok(count)
    }

    /// Clear all persisted audit log entries.
    pub fn clear(&self) -> io::Result<()> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn compact_if_needed_locked(&self) {
        let Ok(file) = fs::File::open(&self.path) else {
            return;
        };
        let lines: Vec<String> = BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .filter(|l| !l.trim().is_empty())
            .collect();
        if lines.len() < COMPACT_THRESHOLD_LINES {
            return;
        }
        let start = lines.len().saturating_sub(MAX_RETAINED_ENTRIES);
        let mut content = String::new();
        for l in &lines[start..] {
            content.push_str(l);
            content.push('\n');
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        if fs::write(&tmp, content).is_ok() {
            let _ = fs::rename(&tmp, &self.path);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CivilDateTime {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    offset_secs: i64,
}

impl CivilDateTime {
    fn format_display(&self) -> String {
        let offset = format_utc_offset(self.offset_secs);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {offset}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    fn format_rfc3339(&self) -> String {
        let offset = format_utc_offset(self.offset_secs);
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{offset}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Format a UTC Unix timestamp (seconds) in the user's current local timezone for UI display,
/// e.g. `2026-12-29 10:06:19 +08:00`. Falls back to UTC if local timezone resolution fails.
pub fn format_unix_local(secs: u64) -> String {
    match unix_secs_to_local(secs) {
        Some(dt) => dt.format_display(),
        None => {
            let dt = unix_secs_to_utc(secs);
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
            )
        }
    }
}

/// Format a UTC Unix timestamp (seconds) as an RFC 3339 string in the user's current local timezone,
/// e.g. `2026-12-29T10:06:19+08:00`. Falls back to RFC 3339 UTC (`...Z`) if local resolution fails.
pub fn format_unix_rfc3339_local(secs: u64) -> String {
    match unix_secs_to_local(secs) {
        Some(dt) => dt.format_rfc3339(),
        None => {
            let dt = unix_secs_to_utc(secs);
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
            )
        }
    }
}

fn format_utc_offset(offset_secs: i64) -> String {
    let total_mins = (offset_secs.unsigned_abs() + 30) / 60;
    let sign = if offset_secs < 0 && total_mins > 0 {
        '-'
    } else {
        '+'
    };
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    format!("{sign}{hours:02}:{mins:02}")
}

/// Civil date `(year, month, day)` from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(mo <= 2);
    (year, mo as u32, d as u32)
}

/// Days since 1970-01-01 from civil date `(year, month, day)` (inverse of `civil_from_days`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn unix_secs_to_utc(secs: u64) -> CivilDateTime {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    CivilDateTime {
        year,
        month,
        day,
        hour: (rem / 3600) as u32,
        minute: ((rem % 3600) / 60) as u32,
        second: (rem % 60) as u32,
        offset_secs: 0,
    }
}

#[cfg(unix)]
fn unix_secs_to_local(secs: u64) -> Option<CivilDateTime> {
    static TZ_REFRESH: Mutex<Option<Instant>> = Mutex::new(None);
    const TZ_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

    let t = libc::time_t::try_from(secs).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = {
        let mut last_tzset = TZ_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
        let should_tzset = last_tzset
            .map(|prev| prev.elapsed() >= TZ_REFRESH_INTERVAL)
            .unwrap_or(true);
        unsafe {
            if should_tzset {
                libc::tzset();
                *last_tzset = Some(Instant::now());
            }
            libc::localtime_r(&t, &mut tm)
        }
    };
    if ptr.is_null() {
        return None;
    }

    let year = i64::from(tm.tm_year) + 1900;
    let month = u32::try_from(tm.tm_mon + 1).ok()?;
    let day = u32::try_from(tm.tm_mday).ok()?;
    let hour = u32::try_from(tm.tm_hour).ok()?;
    let minute = u32::try_from(tm.tm_min).ok()?;
    let second = u32::try_from(tm.tm_sec.clamp(0, 59)).ok()?;
    let local_as_unix = days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?;
    let utc_secs = i64::try_from(secs).ok()?;
    let offset_secs = local_as_unix - utc_secs;

    Some(CivilDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        offset_secs,
    })
}

#[cfg(windows)]
fn unix_secs_to_local(secs: u64) -> Option<CivilDateTime> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime,
    };

    // Windows FILETIME counts 100-nanosecond intervals since 1601-01-01T00:00:00Z.
    const UNIX_TO_WINDOWS_EPOCH_SECS: u64 = 11_644_473_600;
    let ticks = secs
        .checked_add(UNIX_TO_WINDOWS_EPOCH_SECS)?
        .checked_mul(10_000_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    if unsafe { FileTimeToSystemTime(&ft, &mut utc_st) } == 0 {
        return None;
    }
    let mut local_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st) } == 0 {
        return None;
    }

    let year = i64::from(local_st.wYear);
    let month = u32::from(local_st.wMonth);
    let day = u32::from(local_st.wDay);
    let hour = u32::from(local_st.wHour);
    let minute = u32::from(local_st.wMinute);
    let second = u32::from(local_st.wSecond.min(59));
    let local_as_unix = days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?;
    let utc_secs = i64::try_from(secs).ok()?;
    let offset_secs = local_as_unix - utc_secs;

    Some(CivilDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        offset_secs,
    })
}

#[cfg(not(any(unix, windows)))]
fn unix_secs_to_local(_secs: u64) -> Option<CivilDateTime> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_log_appends_reloads_newest_first_exports_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuditLogStore::from_path(dir.path().join("audit.jsonl"));

        store
            .append(AuditEventKind::AuthFailed {
                source: "192.168.1.9".into(),
                route: "LAN".into(),
                reason: "连接码不正确".into(),
                pin_rotated: false,
            })
            .unwrap();
        store
            .append(AuditEventKind::SessionStarted {
                session_id: 7,
                device_id: "ENT-111-222-333".into(),
                device_name: "Alice Mac".into(),
                os: OsKind::MacOs,
                route: "LAN 直连".into(),
                remote_addr: "192.168.1.9:51000".into(),
                session_mode: "Desktop".into(),
                permissions: SessionPermissions::view_only(),
            })
            .unwrap();
        store
            .append(AuditEventKind::FileTransferred {
                session_id: 7,
                device_id: "ENT-111-222-333".into(),
                device_name: "Alice Mac".into(),
                direction: "Upload".into(),
                remote_path: "/tmp/report.pdf".into(),
                bytes: 4096,
                ok: true,
            })
            .unwrap();

        let recent = store.load_recent(10);
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].category_tag(), "file");
        assert_eq!(recent[1].category_tag(), "session");
        assert_eq!(recent[2].category_tag(), "security");

        // Reopen store and ensure monotonic IDs continue cleanly
        let reopened = AuditLogStore::from_path(dir.path().join("audit.jsonl"));
        let fourth = reopened
            .append(AuditEventKind::SecurityPolicyChanged {
                detail: "updated perms".into(),
            })
            .unwrap();
        assert!(fourth.id > recent[0].id);

        let export_path = dir.path().join("exported.json");
        let count = reopened.export_json(&export_path).unwrap();
        assert_eq!(count, 4);
        let parsed: Vec<AuditLogEntry> =
            serde_json::from_str(&fs::read_to_string(&export_path).unwrap()).unwrap();
        assert_eq!(parsed.len(), 4);
        for entry in &parsed {
            let local = entry.timestamp_local.as_deref().unwrap();
            assert!(
                local.contains('T') && (local.ends_with('Z') || local.len() == 25),
                "unexpected RFC 3339 local timestamp: {local}"
            );
        }

        reopened.clear().unwrap();
        assert!(reopened.load_recent(10).is_empty());
    }

    #[test]
    fn legacy_audit_entries_without_timestamp_local_deserialize_and_backfill_on_export() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let legacy_line = r#"{"id":1,"timestamp_unix_secs":1700000000,"kind":{"event":"security_policy_changed","detail":"legacy"}}"#;
        fs::write(&path, format!("{legacy_line}\n")).unwrap();

        let store = AuditLogStore::from_path(path);
        let loaded = store.load_recent(10);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].timestamp_unix_secs, 1_700_000_000);
        assert_eq!(loaded[0].timestamp_local, None);

        let export_path = dir.path().join("exported.json");
        store.export_json(&export_path).unwrap();
        let exported: Vec<AuditLogEntry> =
            serde_json::from_str(&fs::read_to_string(&export_path).unwrap()).unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(
            exported[0].timestamp_local.as_deref(),
            Some(format_unix_rfc3339_local(1_700_000_000).as_str())
        );
    }

    #[test]
    fn civil_date_roundtrip_and_offset_formatting() {
        for &(days, expected) in &[
            (0_i64, (1970, 1, 1)),
            (10_957, (2000, 1, 1)),
            (11_016, (2000, 2, 29)),
            (19_782, (2024, 2, 29)),
            (20_816, (2026, 12, 29)),
        ] {
            let civil = civil_from_days(days);
            assert_eq!(civil, expected);
            assert_eq!(days_from_civil(civil.0, civil.1, civil.2), days);
        }

        assert_eq!(format_utc_offset(0), "+00:00");
        assert_eq!(format_utc_offset(8 * 3600), "+08:00");
        assert_eq!(format_utc_offset(-5 * 3600), "-05:00");
        assert_eq!(format_utc_offset(5 * 3600 + 30 * 60), "+05:30");
        assert_eq!(format_utc_offset(-3 * 3600 - 30 * 60), "-03:30");

        let dt = CivilDateTime {
            year: 2026,
            month: 12,
            day: 29,
            hour: 10,
            minute: 6,
            second: 19,
            offset_secs: 8 * 3600,
        };
        assert_eq!(dt.format_display(), "2026-12-29 10:06:19 +08:00");
        assert_eq!(dt.format_rfc3339(), "2026-12-29T10:06:19+08:00");
    }

    #[test]
    fn format_unix_local_roundtrips_back_to_same_utc_instant() {
        let secs = 1_700_000_000_u64;
        let local = unix_secs_to_local(secs).expect("local time conversion should succeed");
        let reconstructed_utc = days_from_civil(local.year, local.month, local.day) * 86_400
            + i64::from(local.hour) * 3600
            + i64::from(local.minute) * 60
            + i64::from(local.second)
            - local.offset_secs;
        assert_eq!(reconstructed_utc, secs as i64);

        let display = format_unix_local(secs);
        assert_eq!(display.len(), 26, "expected YYYY-MM-DD HH:MM:SS ±HH:MM, got {display}");
    }
}
