//! Cross-device file clipboard vault, staging, and QUIC stream transfer helpers.
//!
//! When a user presses `Cmd+C` / `Ctrl+C` on files or folders:
//! 1. The sender indexes the copied selection inside [`ClipboardFileVault`] (enforcing count and
//!    total byte caps, skipping symlinks, and assigning a monotonic `offer_id`).
//! 2. The sender sends a compact [`ClipboardPayload::FileOffer`] over the control channel.
//! 3. The receiver pulls each file on demand over dedicated `BiStreamKind::ClipboardFile` QUIC
//!    streams (reusing chunked transfer + BLAKE3 verification) into an isolated staging directory
//!    and registers the materialized root paths on its local OS clipboard.
//! 4. Only paths explicitly registered in the active offer vault can be requested by the peer —
//!    preventing arbitrary filesystem reads via clipboard streams.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use entangle_proto::{
    BiStreamKind, ClipboardFileEntry, ClipboardFileRequest, ClipboardPayload, FileTransferMessage,
    MAX_FILE_FRAME_BYTES, TransferDirection, read_framed, write_framed,
};
use entangle_transport::TransportSession;
use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::FileError;
use crate::transfer::{receive_chunks_into_part, send_file_chunks};

/// Maximum number of files & directories indexed for automatic cross-device clipboard sync.
pub const MAX_CLIPBOARD_FILES: usize = 500;

/// Maximum aggregate file size (256 MiB) automatically synchronized via file clipboard.
/// Larger selections should use the dual-pane File Manager.
pub const MAX_CLIPBOARD_FILE_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Number of recent local clipboard offers kept servable in memory so in-flight pulls finish cleanly.
const MAX_RETAINED_OFFERS: usize = 2;

/// Outcome of indexing a local file selection into [`ClipboardFileVault`].
#[derive(Debug, Clone)]
pub enum IndexClipboardOutcome {
    /// Successfully indexed and ready to advertise over `ControlMessage::ClipboardSync`.
    Ready {
        offer_id: u64,
        content_hash: [u8; 32],
        payload: ClipboardPayload,
    },
    /// Selection exceeded automatic sync limits (caller may surface a friendly notice).
    SkippedLimit { reason: String },
    /// Nothing usable to index (e.g., broken symlinks or removed files).
    Empty,
}

#[derive(Debug, Default)]
struct VaultInner {
    next_offer_id: u64,
    order: VecDeque<u64>,
    offers: HashMap<u64, HashMap<String, PathBuf>>,
}

/// Thread-safe per-session allowlist mapping `(offer_id, rel_path) -> local absolute file path`.
#[derive(Debug, Clone, Default)]
pub struct ClipboardFileVault {
    inner: Arc<RwLock<VaultInner>>,
}

impl ClipboardFileVault {
    pub fn new() -> Self {
        Self::default()
    }

    /// Index a list of local files/directories copied to the OS clipboard.
    pub fn index_local_paths(&self, paths: &[PathBuf]) -> IndexClipboardOutcome {
        let mut root_names = Vec::new();
        let mut used_roots = HashSet::new();
        let mut entries = Vec::new();
        let mut file_map = HashMap::new();
        let mut total_bytes: u64 = 0;

        for raw in paths {
            let Ok(meta) = fs::symlink_metadata(raw) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let base_name = raw
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty() && n != "." && n != "..")
                .unwrap_or_else(|| "item".into());
            let root_name = disambiguate_root_name(&base_name, &mut used_roots);
            root_names.push(root_name.clone());

            if meta.is_file() {
                let size = meta.len();
                if entries.len() >= MAX_CLIPBOARD_FILES {
                    return IndexClipboardOutcome::SkippedLimit {
                        reason: format!(
                            "剪贴板文件数超过自动同步上限（{} 个），请使用文件传输窗口",
                            MAX_CLIPBOARD_FILES
                        ),
                    };
                }
                if total_bytes.saturating_add(size) > MAX_CLIPBOARD_FILE_TOTAL_BYTES {
                    return IndexClipboardOutcome::SkippedLimit {
                        reason: format!(
                            "剪贴板文件总大小超过 {} MB 上限，请使用文件传输窗口",
                            MAX_CLIPBOARD_FILE_TOTAL_BYTES / (1024 * 1024)
                        ),
                    };
                }
                total_bytes += size;
                entries.push(ClipboardFileEntry {
                    rel_path: root_name.clone(),
                    is_dir: false,
                    size,
                    modified_unix_secs: modified_secs(&meta),
                });
                file_map.insert(root_name, raw.clone());
            } else if meta.is_dir() {
                entries.push(ClipboardFileEntry {
                    rel_path: root_name.clone(),
                    is_dir: true,
                    size: 0,
                    modified_unix_secs: modified_secs(&meta),
                });
                let mut stack = vec![(raw.clone(), root_name)];
                while let Some((cur_abs, cur_rel)) = stack.pop() {
                    let Ok(rd) = fs::read_dir(&cur_abs) else {
                        continue;
                    };
                    let mut children: Vec<_> = rd.filter_map(|e| e.ok()).collect();
                    children.sort_by_key(|e| e.file_name());
                    for child in children {
                        let child_path = child.path();
                        let Ok(cmeta) = fs::symlink_metadata(&child_path) else {
                            continue;
                        };
                        if cmeta.file_type().is_symlink() {
                            continue;
                        }
                        if entries.len() >= MAX_CLIPBOARD_FILES {
                            return IndexClipboardOutcome::SkippedLimit {
                                reason: format!(
                                    "剪贴板文件数超过自动同步上限（{} 个），请使用文件传输窗口",
                                    MAX_CLIPBOARD_FILES
                                ),
                            };
                        }
                        let cname = child.file_name().to_string_lossy().into_owned();
                        if cname.is_empty() || cname == "." || cname == ".." {
                            continue;
                        }
                        let rel = format!("{cur_rel}/{cname}");
                        if cmeta.is_dir() {
                            entries.push(ClipboardFileEntry {
                                rel_path: rel.clone(),
                                is_dir: true,
                                size: 0,
                                modified_unix_secs: modified_secs(&cmeta),
                            });
                            stack.push((child_path, rel));
                        } else if cmeta.is_file() {
                            let size = cmeta.len();
                            if total_bytes.saturating_add(size) > MAX_CLIPBOARD_FILE_TOTAL_BYTES {
                                return IndexClipboardOutcome::SkippedLimit {
                                    reason: format!(
                                        "剪贴板文件总大小超过 {} MB 上限，请使用文件传输窗口",
                                        MAX_CLIPBOARD_FILE_TOTAL_BYTES / (1024 * 1024)
                                    ),
                                };
                            }
                            total_bytes += size;
                            entries.push(ClipboardFileEntry {
                                rel_path: rel.clone(),
                                is_dir: false,
                                size,
                                modified_unix_secs: modified_secs(&cmeta),
                            });
                            file_map.insert(rel, child_path);
                        }
                    }
                }
            }
        }

        if root_names.is_empty() || entries.is_empty() {
            return IndexClipboardOutcome::Empty;
        }

        let mut inner = self.inner.write();
        inner.next_offer_id += 1;
        let offer_id = inner.next_offer_id;
        inner.offers.insert(offer_id, file_map);
        inner.order.push_back(offer_id);
        while inner.order.len() > MAX_RETAINED_OFFERS {
            if let Some(evicted) = inner.order.pop_front() {
                inner.offers.remove(&evicted);
            }
        }
        drop(inner);

        let payload = ClipboardPayload::FileOffer {
            offer_id,
            root_names,
            entries,
            total_bytes,
        };
        let content_hash = hash_file_offer(&payload);
        IndexClipboardOutcome::Ready {
            offer_id,
            content_hash,
            payload,
        }
    }

    /// Resolve an authorized local path for `(offer_id, rel_path)` after sanitizing `rel_path`.
    pub fn resolve(&self, offer_id: u64, rel_path: &str) -> Option<PathBuf> {
        let clean = sanitize_relative_path(rel_path)?;
        let key = clean.to_string_lossy().replace('\\', "/");
        let inner = self.inner.read();
        inner.offers.get(&offer_id)?.get(&key).cloned()
    }
}

/// Serve a single incoming `BiStreamKind::ClipboardFile` request strictly from `vault`.
pub async fn serve_clipboard_file_stream<W, R>(
    mut send: W,
    mut recv: R,
    vault: ClipboardFileVault,
) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let req: ClipboardFileRequest = read_framed(&mut recv, MAX_FILE_FRAME_BYTES).await?;
    let Some(local_path) = vault.resolve(req.offer_id, &req.rel_path) else {
        let _ = write_framed(
            &mut send,
            &FileTransferMessage::Reject {
                transfer_id: req.offer_id,
                reason: "clipboard file offer expired or path not authorized".into(),
            },
            MAX_FILE_FRAME_BYTES,
        )
        .await;
        return Ok(());
    };

    let meta = match tokio::fs::metadata(&local_path).await {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            let _ = write_framed(
                &mut send,
                &FileTransferMessage::Reject {
                    transfer_id: req.offer_id,
                    reason: "clipboard entry is not a regular file".into(),
                },
                MAX_FILE_FRAME_BYTES,
            )
            .await;
            return Ok(());
        }
        Err(e) => {
            let _ = write_framed(
                &mut send,
                &FileTransferMessage::Reject {
                    transfer_id: req.offer_id,
                    reason: e.to_string(),
                },
                MAX_FILE_FRAME_BYTES,
            )
            .await;
            return Ok(());
        }
    };

    let file_size = meta.len();
    write_framed(
        &mut send,
        &FileTransferMessage::Accept {
            transfer_id: req.offer_id,
            start_offset: 0,
            total_size: file_size,
        },
        MAX_FILE_FRAME_BYTES,
    )
    .await?;

    send_file_chunks(
        &mut send,
        &mut recv,
        req.offer_id,
        &local_path,
        0,
        file_size,
        TransferDirection::Download,
        None,
        None,
    )
    .await
}

/// Pull a single file over an already-opened `BiStreamKind::ClipboardFile` stream pair into `dest_path`.
pub async fn pull_clipboard_file_over_stream<W, R>(
    mut send: W,
    mut recv: R,
    offer_id: u64,
    rel_path: String,
    dest_path: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    if let Some(parent) = dest_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    write_framed(
        &mut send,
        &ClipboardFileRequest { offer_id, rel_path },
        MAX_FILE_FRAME_BYTES,
    )
    .await?;

    let resp: FileTransferMessage = read_framed(&mut recv, MAX_FILE_FRAME_BYTES).await?;
    let (start_offset, total_size) = match resp {
        FileTransferMessage::Accept {
            start_offset,
            total_size,
            ..
        } => (start_offset, total_size),
        FileTransferMessage::Reject { reason, .. } => return Err(FileError::Rejected(reason)),
        _ => {
            return Err(FileError::Rejected(
                "unexpected clipboard file handshake response".into(),
            ));
        }
    };

    let mut part = dest_path.as_os_str().to_os_string();
    part.push(".entangle.part");
    let partial_path = PathBuf::from(part);

    receive_chunks_into_part(
        &mut send,
        &mut recv,
        offer_id,
        dest_path,
        &partial_path,
        start_offset,
        total_size,
        Some(cancel),
        None,
    )
    .await
}

/// Materialize an entire remote [`ClipboardPayload::FileOffer`] into `staging_root/<offer_id>/`
/// by pulling each file over dedicated `BiStreamKind::ClipboardFile` QUIC streams.
///
/// Returns the materialized top-level paths matching `root_names` ready to be placed on the OS clipboard.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_clipboard_file_offer(
    session: &TransportSession,
    staging_root: &Path,
    offer_id: u64,
    root_names: &[String],
    entries: &[ClipboardFileEntry],
    total_bytes: u64,
    cancel: Arc<AtomicBool>,
) -> Result<Vec<PathBuf>, FileError> {
    if entries.len() > MAX_CLIPBOARD_FILES {
        return Err(FileError::Rejected(format!(
            "clipboard offer exceeds max file count ({})",
            MAX_CLIPBOARD_FILES
        )));
    }
    if total_bytes > MAX_CLIPBOARD_FILE_TOTAL_BYTES {
        return Err(FileError::Rejected(format!(
            "clipboard offer exceeds max size ({} MiB)",
            MAX_CLIPBOARD_FILE_TOTAL_BYTES / (1024 * 1024)
        )));
    }

    let offer_dir = staging_root.join(format!("offer-{offer_id}"));
    if offer_dir.exists() {
        let _ = tokio::fs::remove_dir_all(&offer_dir).await;
    }
    tokio::fs::create_dir_all(&offer_dir).await?;

    // 1. Create all directories first (preserves empty directories too).
    for entry in entries.iter().filter(|e| e.is_dir) {
        if cancel.load(Ordering::Relaxed) {
            let _ = tokio::fs::remove_dir_all(&offer_dir).await;
            return Err(FileError::Cancelled);
        }
        let Some(clean) = sanitize_relative_path(&entry.rel_path) else {
            return Err(FileError::Rejected(format!(
                "invalid relative directory path: {}",
                entry.rel_path
            )));
        };
        tokio::fs::create_dir_all(offer_dir.join(clean)).await?;
    }

    // 2. Pull each regular file over its own `ClipboardFile` QUIC stream with BLAKE3 verification.
    for entry in entries.iter().filter(|e| !e.is_dir) {
        if cancel.load(Ordering::Relaxed) {
            let _ = tokio::fs::remove_dir_all(&offer_dir).await;
            return Err(FileError::Cancelled);
        }
        let Some(clean) = sanitize_relative_path(&entry.rel_path) else {
            return Err(FileError::Rejected(format!(
                "invalid relative file path: {}",
                entry.rel_path
            )));
        };
        let dest = offer_dir.join(clean);
        let (send, recv) = session.open_bi_stream(BiStreamKind::ClipboardFile).await?;
        if let Err(e) = pull_clipboard_file_over_stream(
            send,
            recv,
            offer_id,
            entry.rel_path.clone(),
            &dest,
            cancel.clone(),
        )
        .await
        {
            let _ = tokio::fs::remove_dir_all(&offer_dir).await;
            return Err(e);
        }
    }

    // 3. Collect materialized top-level paths in original order.
    let mut staged_roots = Vec::with_capacity(root_names.len());
    for root in root_names {
        let Some(clean) = sanitize_relative_path(root) else {
            continue;
        };
        let p = offer_dir.join(clean);
        if p.exists() {
            staged_roots.push(p);
        }
    }

    // 4. Prune older offer directories under this session's staging root so temp space stays bounded.
    prune_other_offer_dirs(staging_root, &offer_dir).await;

    Ok(staged_roots)
}

/// Create a fresh session-scoped staging root under the OS temp directory and opportunistically
/// clean up abandoned session staging directories older than 24 hours.
pub fn create_session_clipboard_staging_dir() -> PathBuf {
    let base = std::env::temp_dir().join("entangle-clipboard");
    prune_stale_session_dirs(&base, Duration::from_secs(24 * 3600));
    let session_dir = base.join(format!("session-{}", uuid::Uuid::new_v4()));
    let _ = fs::create_dir_all(&session_dir);
    session_dir
}

/// Format a human-readable summary of a clipboard file selection (e.g. `"3 个文件 · 12.4 MB"`).
pub fn format_clipboard_offer_summary(root_names: &[String], file_count: usize, total_bytes: u64) -> String {
    let count_label = if root_names.len() == 1 && file_count <= 1 {
        format!("「{}」", root_names[0])
    } else if root_names.len() == 1 {
        format!("「{}」（{} 个文件）", root_names[0], file_count)
    } else {
        format!("{} 项（{} 个文件）", root_names.len(), file_count)
    };
    format!("{count_label} · {}", format_bytes_short(total_bytes))
}

fn format_bytes_short(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Reject absolute paths, Windows drive prefixes, null bytes, and `..` traversal components.
pub fn sanitize_relative_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let mut out = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                if seg.is_empty() {
                    return None;
                }
                out.push(seg);
            }
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn disambiguate_root_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let p = Path::new(base);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(base);
    let ext = p.extension().and_then(|e| e.to_str());
    for idx in 2..=9999 {
        let candidate = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    base.to_string()
}

fn modified_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hash_file_offer(payload: &ClipboardPayload) -> [u8; 32] {
    let mut hasher = Sha256::new();
    if let ClipboardPayload::FileOffer {
        root_names,
        entries,
        total_bytes,
        ..
    } = payload
    {
        hasher.update([0x03]);
        hasher.update(total_bytes.to_le_bytes());
        for name in root_names {
            hasher.update((name.len() as u32).to_le_bytes());
            hasher.update(name.as_bytes());
        }
        for entry in entries {
            hasher.update((entry.rel_path.len() as u32).to_le_bytes());
            hasher.update(entry.rel_path.as_bytes());
            hasher.update([u8::from(entry.is_dir)]);
            hasher.update(entry.size.to_le_bytes());
        }
    }
    hasher.finalize().into()
}

async fn prune_other_offer_dirs(staging_root: &Path, keep: &Path) {
    let Ok(mut rd) = tokio::fs::read_dir(staging_root).await else {
        return;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        if path != keep && path.is_dir() {
            let _ = tokio::fs::remove_dir_all(path).await;
        }
    }
}

fn prune_stale_session_dirs(base: &Path, max_age: Duration) {
    let Ok(rd) = fs::read_dir(base) else {
        return;
    };
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() > max_age {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_relative_path_blocks_traversal_and_absolute_paths() {
        assert_eq!(
            sanitize_relative_path("docs/report.pdf"),
            Some(PathBuf::from("docs").join("report.pdf"))
        );
        assert!(sanitize_relative_path("../secret.txt").is_none());
        assert!(sanitize_relative_path("a/../../b").is_none());
        assert!(sanitize_relative_path("/etc/passwd").is_none());
        assert!(sanitize_relative_path("\\Windows\\System32").is_none());
        assert!(sanitize_relative_path("").is_none());
        assert!(sanitize_relative_path("bad\0name").is_none());
    }

    #[tokio::test]
    async fn vault_index_and_duplex_stream_transfer_roundtrip() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();

        let single_file = src_dir.path().join("notes.txt");
        let payload_bytes = b"cross-platform clipboard file payload!".repeat(1024);
        fs::write(&single_file, &payload_bytes).unwrap();

        let nested_dir = src_dir.path().join("project");
        fs::create_dir_all(nested_dir.join("empty")).unwrap();
        fs::write(nested_dir.join("readme.md"), b"# Hello Entangle").unwrap();

        let vault = ClipboardFileVault::new();
        let outcome = vault.index_local_paths(&[single_file, nested_dir]);
        let (offer_id, root_names, entries) = match outcome {
            IndexClipboardOutcome::Ready {
                offer_id,
                payload:
                    ClipboardPayload::FileOffer {
                        root_names,
                        entries,
                        total_bytes,
                        ..
                    },
                ..
            } => {
                assert_eq!(total_bytes, payload_bytes.len() as u64 + 16);
                (offer_id, root_names, entries)
            }
            other => panic!("unexpected outcome: {other:?}"),
        };

        assert_eq!(root_names, vec!["notes.txt", "project"]);
        assert!(vault.resolve(offer_id, "notes.txt").is_some());
        assert!(vault.resolve(offer_id, "project/readme.md").is_some());
        assert!(vault.resolve(offer_id, "../escape").is_none());
        assert!(vault.resolve(offer_id + 1, "notes.txt").is_none());

        // Pull `notes.txt` over an in-memory duplex stream and verify BLAKE3 + exact content
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (c_read, c_write) = tokio::io::split(client_io);
        let (s_read, s_write) = tokio::io::split(server_io);

        let v_clone = vault.clone();
        let server_task = tokio::spawn(async move {
            serve_clipboard_file_stream(s_write, s_read, v_clone)
                .await
                .unwrap();
        });

        let dest_notes = dst_dir.path().join("notes.txt");
        pull_clipboard_file_over_stream(
            c_write,
            c_read,
            offer_id,
            "notes.txt".into(),
            &dest_notes,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();

        server_task.await.unwrap();
        assert_eq!(fs::read(&dest_notes).unwrap(), payload_bytes);
        assert!(entries.iter().any(|e| e.is_dir && e.rel_path == "project/empty"));
    }
}
