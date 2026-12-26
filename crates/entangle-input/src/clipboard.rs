use std::borrow::Cow;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use arboard::{Clipboard, ImageData};
use entangle_proto::ClipboardPayload;
use image::{DynamicImage, ImageFormat, RgbaImage};
use sha2::{Digest, Sha256};

use crate::InputError;

/// Maximum compressed PNG image size synchronized over clipboard (10 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Local OS clipboard update detected by [`ClipboardBridge::poll_local_update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalClipboardUpdate {
    /// Text or PNG image ready to send directly over the control channel.
    Inline {
        content_hash: [u8; 32],
        payload: ClipboardPayload,
    },
    /// Local OS file/directory paths copied in Finder / File Explorer.
    Files { paths: Vec<PathBuf> },
}

/// Computes canonical SHA-256 hash of a clipboard payload for deduplication & loop prevention.
pub fn clipboard_hash(payload: &ClipboardPayload) -> [u8; 32] {
    let mut hasher = Sha256::new();
    match payload {
        ClipboardPayload::Text(s) => {
            hasher.update([0x01]);
            hasher.update(s.as_bytes());
        }
        ClipboardPayload::ImagePng(bytes) => {
            hasher.update([0x02]);
            hasher.update(bytes);
        }
        ClipboardPayload::FileOffer {
            root_names,
            entries,
            total_bytes,
            ..
        } => {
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
    }
    hasher.finalize().into()
}

fn canonicalize_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect()
}

fn compute_local_file_list_signature(paths: &[PathBuf]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update([0xF1]);
    for path in paths {
        let s = path.to_string_lossy();
        hasher.update((s.len() as u32).to_le_bytes());
        hasher.update(s.as_bytes());
        if let Ok(meta) = fs::metadata(path) {
            hasher.update([u8::from(meta.is_dir())]);
            hasher.update(meta.len().to_le_bytes());
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            hasher.update(mtime.to_le_bytes());
        }
    }
    hasher.finalize().into()
}

/// Stateful deduplicating clipboard bridge (prevents A -> B -> A infinite echo loops)
/// supporting text, PNG images, and cross-platform file lists (`NSPasteboard` / `CF_HDROP`).
pub struct ClipboardBridge {
    clipboard: Clipboard,
    last_seen_hash: Option<[u8; 32]>,
    last_local_file_sig: Option<[u8; 32]>,
    last_applied_file_paths: Option<Vec<PathBuf>>,
    staging_root: Option<PathBuf>,
}

impl ClipboardBridge {
    pub fn new() -> Result<Self, InputError> {
        let clipboard = Clipboard::new().map_err(|e| InputError::Clipboard(e.to_string()))?;
        Ok(Self {
            clipboard,
            last_seen_hash: None,
            last_local_file_sig: None,
            last_applied_file_paths: None,
            staging_root: None,
        })
    }

    /// Optional staging root used to recognize files materialized by remote clipboard offers.
    pub fn with_staging_root(mut self, root: PathBuf) -> Self {
        self.staging_root = Some(fs::canonicalize(&root).unwrap_or(root));
        self
    }

    /// Legacy convenience wrapper returning only inline (text/image) changes.
    pub fn poll_local_change(&mut self) -> Option<([u8; 32], ClipboardPayload)> {
        match self.poll_local_update() {
            Some(LocalClipboardUpdate::Inline {
                content_hash,
                payload,
            }) => Some((content_hash, payload)),
            _ => None,
        }
    }

    /// Poll local OS clipboard. Checks file lists FIRST (because macOS Finder also places
    /// filename text on the pasteboard when copying files), then text, then PNG image.
    pub fn poll_local_update(&mut self) -> Option<LocalClipboardUpdate> {
        // 1. Check OS file list first (Finder / Explorer Cmd+C / Ctrl+C on files)
        if let Ok(raw_paths) = self.clipboard.get().file_list() {
            let existing: Vec<PathBuf> = raw_paths
                .into_iter()
                .filter(|p| p.exists())
                .collect();
            if !existing.is_empty() {
                let canon = canonicalize_paths(&existing);
                // Loop guard: if OS clipboard still holds the exact staged files we just applied
                // from the remote peer, do NOT echo them back.
                if self.last_applied_file_paths.as_ref() == Some(&canon) {
                    return None;
                }
                // Extra guard: if every path sits directly inside our own staging root and we
                // haven't seen a different file selection, avoid bouncing staged files back.
                if let Some(root) = &self.staging_root
                    && canon.iter().all(|p| p.starts_with(root))
                    && self.last_applied_file_paths.is_some()
                {
                    return None;
                }
                let sig = compute_local_file_list_signature(&canon);
                if self.last_local_file_sig == Some(sig) {
                    return None;
                }
                self.last_local_file_sig = Some(sig);
                self.last_applied_file_paths = None;
                return Some(LocalClipboardUpdate::Files { paths: existing });
            }
        }

        // Clipboard no longer holds a file list — reset file tracking state.
        self.last_local_file_sig = None;
        self.last_applied_file_paths = None;

        // 2. Plain text
        if let Ok(text) = self.clipboard.get_text()
            && !text.is_empty()
        {
            let payload = ClipboardPayload::Text(text);
            let hash = clipboard_hash(&payload);
            if self.last_seen_hash != Some(hash) {
                self.last_seen_hash = Some(hash);
                return Some(LocalClipboardUpdate::Inline {
                    content_hash: hash,
                    payload,
                });
            }
            return None;
        }

        // 3. Image (PNG)
        if let Ok(img) = self.clipboard.get_image()
            && let Ok(png) = encode_rgba_to_png(img.width as u32, img.height as u32, &img.bytes)
            && png.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        {
            let payload = ClipboardPayload::ImagePng(png);
            let hash = clipboard_hash(&payload);
            if self.last_seen_hash != Some(hash) {
                self.last_seen_hash = Some(hash);
                return Some(LocalClipboardUpdate::Inline {
                    content_hash: hash,
                    payload,
                });
            }
        }

        None
    }

    /// Apply a text or image clipboard update received from the remote peer, recording its hash
    /// so the next local poll does not echo it back.
    pub fn apply_remote(
        &mut self,
        content_hash: [u8; 32],
        payload: &ClipboardPayload,
    ) -> Result<(), InputError> {
        if self.last_seen_hash == Some(content_hash) {
            return Ok(());
        }
        match payload {
            ClipboardPayload::Text(text) => {
                self.clipboard
                    .set_text(text.clone())
                    .map_err(|e| InputError::Clipboard(e.to_string()))?;
                self.last_applied_file_paths = None;
                self.last_local_file_sig = None;
            }
            ClipboardPayload::ImagePng(png) => {
                let (w, h, rgba) = decode_png_to_rgba(png)?;
                self.clipboard
                    .set_image(ImageData {
                        width: w as usize,
                        height: h as usize,
                        bytes: Cow::Owned(rgba),
                    })
                    .map_err(|e| InputError::Clipboard(e.to_string()))?;
                self.last_applied_file_paths = None;
                self.last_local_file_sig = None;
            }
            ClipboardPayload::FileOffer { .. } => {
                // FileOffer is materialized asynchronously and applied via `apply_remote_files`.
                return Ok(());
            }
        }
        self.last_seen_hash = Some(content_hash);
        Ok(())
    }

    /// Write materialized remote clipboard file paths into the local OS file clipboard
    /// (`NSPasteboard` on macOS, `CF_HDROP` on Windows) with loop-prevention state.
    pub fn apply_remote_files(
        &mut self,
        content_hash: [u8; 32],
        staged_root_paths: &[PathBuf],
    ) -> Result<(), InputError> {
        if staged_root_paths.is_empty() {
            return Ok(());
        }
        let existing: Vec<PathBuf> = staged_root_paths
            .iter()
            .filter(|p| p.exists())
            .cloned()
            .collect();
        if existing.is_empty() {
            return Err(InputError::Clipboard(
                "no staged clipboard files exist on disk".into(),
            ));
        }
        self.clipboard
            .set()
            .file_list(&existing)
            .map_err(|e| InputError::Clipboard(e.to_string()))?;
        let canon = canonicalize_paths(&existing);
        self.last_seen_hash = Some(content_hash);
        self.last_applied_file_paths = Some(canon);
        self.last_local_file_sig = None;
        Ok(())
    }

    /// Record a freshly indexed local file offer hash so if the same metadata returns it is deduped.
    pub fn remember_local_hash(&mut self, content_hash: [u8; 32]) {
        self.last_seen_hash = Some(content_hash);
    }

    /// Check whether a remote content hash was already applied.
    pub fn has_seen_hash(&self, content_hash: [u8; 32]) -> bool {
        self.last_seen_hash == Some(content_hash)
    }
}

/// Helper to check whether `path` is cleanly nested inside `root`.
pub fn is_path_within(path: &Path, root: &Path) -> bool {
    let p = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let r = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    p.starts_with(r)
}

pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, InputError> {
    let img = RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| InputError::Image("invalid RGBA buffer dimensions".into()))?;
    let mut cursor = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut cursor, ImageFormat::Png)
        .map_err(|e| InputError::Image(e.to_string()))?;
    Ok(cursor.into_inner())
}

pub fn decode_png_to_rgba(png: &[u8]) -> Result<(u32, u32, Vec<u8>), InputError> {
    let img = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|e| InputError::Image(e.to_string()))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Ok((w, h, img.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use entangle_proto::ClipboardFileEntry;

    #[test]
    fn png_clipboard_roundtrip_and_hash_dedup() {
        let rgba = vec![200u8; 16 * 16 * 4];
        let png = encode_rgba_to_png(16, 16, &rgba).unwrap();
        let (w, h, decoded) = decode_png_to_rgba(&png).unwrap();
        assert_eq!((w, h), (16, 16));
        assert_eq!(decoded, rgba);

        let h1 = clipboard_hash(&ClipboardPayload::Text("hello".into()));
        let h2 = clipboard_hash(&ClipboardPayload::Text("hello".into()));
        let h3 = clipboard_hash(&ClipboardPayload::ImagePng(png));
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn file_offer_hash_is_deterministic_across_offer_ids_and_mtimes() {
        let offer_a = ClipboardPayload::FileOffer {
            offer_id: 1,
            root_names: vec!["report.pdf".into()],
            entries: vec![ClipboardFileEntry {
                rel_path: "report.pdf".into(),
                is_dir: false,
                size: 4096,
                modified_unix_secs: 1000,
            }],
            total_bytes: 4096,
        };
        let offer_b = ClipboardPayload::FileOffer {
            offer_id: 99,
            root_names: vec!["report.pdf".into()],
            entries: vec![ClipboardFileEntry {
                rel_path: "report.pdf".into(),
                is_dir: false,
                size: 4096,
                modified_unix_secs: 2000,
            }],
            total_bytes: 4096,
        };
        let offer_c = ClipboardPayload::FileOffer {
            offer_id: 99,
            root_names: vec!["report.pdf".into()],
            entries: vec![ClipboardFileEntry {
                rel_path: "report.pdf".into(),
                is_dir: false,
                size: 4097,
                modified_unix_secs: 2000,
            }],
            total_bytes: 4097,
        };
        assert_eq!(clipboard_hash(&offer_a), clipboard_hash(&offer_b));
        assert_ne!(clipboard_hash(&offer_a), clipboard_hash(&offer_c));
    }
}
