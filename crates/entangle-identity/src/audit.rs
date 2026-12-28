//! Persistent local security audit log (`audit.jsonl`) for host-side accountability:
//! records authentication failures, PIN auto-rotations, manual approval rejections,
//! remote session start/end (with route, duration, granted permissions & auto-lock status),
//! file transfer details, and security policy changes.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = AuditLogEntry {
            id,
            timestamp_unix_secs,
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
        let entries = self.load_recent(0);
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

        reopened.clear().unwrap();
        assert!(reopened.load_recent(10).is_empty());
    }
}
