use std::borrow::Cow;
use std::io::Cursor;

use arboard::{Clipboard, ImageData};
use entangle_proto::ClipboardPayload;
use image::{DynamicImage, ImageFormat, RgbaImage};
use sha2::{Digest, Sha256};

use crate::InputError;

/// Maximum compressed PNG image size synchronized over clipboard (10 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 10 * 1024 * 1024;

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
    }
    hasher.finalize().into()
}

/// Stateful deduplicating clipboard bridge (prevents A -> B -> A infinite echo loops).
pub struct ClipboardBridge {
    clipboard: Clipboard,
    last_seen_hash: Option<[u8; 32]>,
}

impl ClipboardBridge {
    pub fn new() -> Result<Self, InputError> {
        let clipboard = Clipboard::new().map_err(|e| InputError::Clipboard(e.to_string()))?;
        Ok(Self {
            clipboard,
            last_seen_hash: None,
        })
    }

    /// Poll local OS clipboard. Returns `Some((hash, payload))` only when local content changed
    /// since the last poll or remote apply.
    pub fn poll_local_change(&mut self) -> Option<([u8; 32], ClipboardPayload)> {
        // Prefer text first (fast & most common)
        if let Ok(text) = self.clipboard.get_text()
            && !text.is_empty()
        {
            let payload = ClipboardPayload::Text(text);
            let hash = clipboard_hash(&payload);
            if self.last_seen_hash != Some(hash) {
                self.last_seen_hash = Some(hash);
                return Some((hash, payload));
            }
            return None;
        }

        if let Ok(img) = self.clipboard.get_image()
            && let Ok(png) = encode_rgba_to_png(img.width as u32, img.height as u32, &img.bytes)
            && png.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        {
            let payload = ClipboardPayload::ImagePng(png);
            let hash = clipboard_hash(&payload);
            if self.last_seen_hash != Some(hash) {
                self.last_seen_hash = Some(hash);
                return Some((hash, payload));
            }
        }

        None
    }

    /// Apply a clipboard update received from the remote peer, recording its hash so the next
    /// local poll does not echo it back.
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
            }
        }
        self.last_seen_hash = Some(content_hash);
        Ok(())
    }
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
}
