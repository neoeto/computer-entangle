//! Remote technical support primitives:
//! - In-session quick chat / link bubble messages (`SessionChatMessage`)
//! - Auto-fading host screen annotations (`AnnotationStroke`, `AnnotationCommand`)

use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length of a single in-session chat message.
pub const MAX_CHAT_TEXT_BYTES: usize = 2048;

/// Maximum UTF-8 byte length of a sender display name in chat messages.
pub const MAX_CHAT_SENDER_BYTES: usize = 128;

/// Maximum number of vertices allowed in a single freehand annotation stroke.
pub const MAX_ANNOTATION_POINTS: usize = 128;

/// Maximum number of stroke IDs accepted in a single erase command.
pub const MAX_ANNOTATION_ERASE_IDS: usize = 256;

/// Default full-opacity hold duration (ms). `0` means persist indefinitely until erased or cleared.
pub const DEFAULT_ANNOTATION_HOLD_MS: u32 = 0;

/// Default fade-out transition duration (ms) used only when `hold_ms > 0`.
pub const DEFAULT_ANNOTATION_FADE_MS: u32 = 0;

/// Default laser-red annotation RGBA color (`#EF4444`).
pub const DEFAULT_ANNOTATION_COLOR_RGBA: [u8; 4] = [239, 68, 68, 255];

/// Default logical stroke thickness in reference pixels.
pub const DEFAULT_ANNOTATION_STROKE_WIDTH: f32 = 4.5;

/// A quick chat / link message exchanged inside an active remote support session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChatMessage {
    pub id: u64,
    pub sender_name: String,
    pub text: String,
    pub sent_at_unix_ms: u64,
}

impl SessionChatMessage {
    /// Normalize whitespace and enforce payload length caps. Returns `None` if empty.
    pub fn sanitized(mut self) -> Option<Self> {
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.text = truncate_utf8_bytes(trimmed, MAX_CHAT_TEXT_BYTES);
        let sender = self.sender_name.trim();
        self.sender_name = if sender.is_empty() {
            "远端设备".to_string()
        } else {
            truncate_utf8_bytes(sender, MAX_CHAT_SENDER_BYTES)
        };
        Some(self)
    }

    /// Extract clickable `http://` and `https://` URLs embedded in this message.
    pub fn urls(&self) -> Vec<String> {
        extract_http_urls(&self.text)
    }
}

/// Normalized `[0.0, 1.0]` point relative to the target display.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub x: f32,
    pub y: f32,
}

impl NormalizedPoint {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn sanitized(self) -> Option<Self> {
        if !self.x.is_finite() || !self.y.is_finite() {
            return None;
        }
        Some(Self {
            x: self.x.clamp(0.0, 1.0),
            y: self.y.clamp(0.0, 1.0),
        })
    }
}

/// Screen annotation geometric shape drawn in normalized display coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationShape {
    /// Axis-aligned ellipse / circle bounded by `(start, end)`.
    Ellipse {
        start: NormalizedPoint,
        end: NormalizedPoint,
    },
    /// Directional arrow from `start` (tail) to `end` (arrowhead tip).
    Arrow {
        start: NormalizedPoint,
        end: NormalizedPoint,
    },
    /// Smooth freehand polyline (laser pen).
    Freehand { points: Vec<NormalizedPoint> },
}

/// Single screen annotation stroke with auto-fade timing parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotationStroke {
    pub id: u64,
    pub display_id: u32,
    pub shape: AnnotationShape,
    /// RGBA sRGB color (defaults to laser red `[239, 68, 68, 255]`).
    pub color_rgba: [u8; 4],
    /// Stroke thickness in logical reference pixels (`2.0..=16.0`).
    pub stroke_width: f32,
    /// `true` while the controller is actively dragging; `false` once released (starts fade timer).
    pub in_progress: bool,
    /// Full-opacity hold duration in ms after completion (`0` = persistent; otherwise `500..=15_000`).
    pub hold_ms: u32,
    /// Smooth fade-out duration in ms (used only when `hold_ms > 0`: `300..=5_000`).
    pub fade_ms: u32,
}

impl AnnotationStroke {
    /// Validate and clamp coordinates, point count, stroke width, and fade timing.
    pub fn sanitized(mut self) -> Option<Self> {
        if !self.stroke_width.is_finite() {
            self.stroke_width = DEFAULT_ANNOTATION_STROKE_WIDTH;
        }
        self.stroke_width = self.stroke_width.clamp(2.0, 16.0);
        if self.hold_ms == 0 {
            self.fade_ms = self.fade_ms.min(5_000);
        } else {
            self.hold_ms = self.hold_ms.clamp(500, 15_000);
            self.fade_ms = self.fade_ms.clamp(300, 5_000);
        }
        if self.color_rgba[3] == 0 {
            self.color_rgba[3] = 255;
        }

        self.shape = match self.shape {
            AnnotationShape::Ellipse { start, end } => AnnotationShape::Ellipse {
                start: start.sanitized()?,
                end: end.sanitized()?,
            },
            AnnotationShape::Arrow { start, end } => AnnotationShape::Arrow {
                start: start.sanitized()?,
                end: end.sanitized()?,
            },
            AnnotationShape::Freehand { points } => {
                let mut clean = Vec::with_capacity(points.len().min(MAX_ANNOTATION_POINTS));
                for pt in points.into_iter().take(MAX_ANNOTATION_POINTS) {
                    if let Some(p) = pt.sanitized() {
                        clean.push(p);
                    }
                }
                if clean.is_empty() {
                    return None;
                }
                AnnotationShape::Freehand { points: clean }
            }
        };

        Some(self)
    }
}

/// Control payload for host screen annotations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationCommand {
    /// Insert or update an in-progress/completed stroke by `stroke.id`.
    Upsert(AnnotationStroke),
    /// Clear active strokes on a specific display, or all displays when `None`.
    Clear { display_id: Option<u32> },
    /// Erase specific annotation strokes by their unique stroke IDs.
    Erase { stroke_ids: Vec<u64> },
}

impl AnnotationCommand {
    pub fn sanitized(self) -> Option<Self> {
        match self {
            Self::Upsert(stroke) => stroke.sanitized().map(Self::Upsert),
            Self::Clear { display_id } => Some(Self::Clear { display_id }),
            Self::Erase { stroke_ids } => {
                let mut clean = Vec::with_capacity(stroke_ids.len().min(MAX_ANNOTATION_ERASE_IDS));
                for id in stroke_ids.into_iter().take(MAX_ANNOTATION_ERASE_IDS) {
                    if !clean.contains(&id) {
                        clean.push(id);
                    }
                }
                if clean.is_empty() {
                    None
                } else {
                    Some(Self::Erase { stroke_ids: clean })
                }
            }
        }
    }
}

/// Extract unique `http://` and `https://` URLs from free-form text (supporting CJK prose).
pub fn extract_http_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let bytes = text.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        let rest = &text[idx..];
        let next_https = rest.find("https://");
        let next_http = rest.find("http://");
        let rel_start = match (next_https, next_http) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        let start = idx + rel_start;
        let tail = &text[start..];

        // Scan until whitespace or obvious CJK/delimiters that never belong in raw URLs.
        let mut end_rel = tail.len();
        for (off, ch) in tail.char_indices() {
            if ch.is_whitespace()
                || matches!(
                    ch,
                    '<' | '>' | '"' | '\'' | '`' | '，' | '。' | '；' | '：' | '！' | '？'
                        | '（' | '）' | '【' | '】' | '《' | '》' | '「' | '」' | '『' | '』' | '、'
                )
                || (ch as u32) > 0x2FFF
            {
                end_rel = off;
                break;
            }
        }

        let mut candidate = &tail[..end_rel];
        candidate = trim_trailing_url_punctuation(candidate);

        if is_valid_http_url(candidate) && !urls.iter().any(|u| u == candidate) {
            urls.push(candidate.to_string());
        }

        idx = start + end_rel.max(1);
    }

    urls
}

fn trim_trailing_url_punctuation(mut s: &str) -> &str {
    while let Some(last) = s.chars().next_back() {
        let should_strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let opens = s.chars().filter(|&c| c == '(').count();
                let closes = s.chars().filter(|&c| c == ')').count();
                closes > opens
            }
            ']' => {
                let opens = s.chars().filter(|&c| c == '[').count();
                let closes = s.chars().filter(|&c| c == ']').count();
                closes > opens
            }
            '}' => {
                let opens = s.chars().filter(|&c| c == '{').count();
                let closes = s.chars().filter(|&c| c == '}').count();
                closes > opens
            }
            _ => false,
        };
        if should_strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

fn is_valid_http_url(s: &str) -> bool {
    let rest = if let Some(r) = s.strip_prefix("https://") {
        r
    } else if let Some(r) = s.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('.') && !host.ends_with('.')
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ControlMessage, MAX_CONTROL_FRAME_BYTES, encode_framed, read_framed};

    #[test]
    fn extract_http_urls_handles_cjk_punctuation_and_parentheses() {
        let text = "请打开 https://example.com/docs(v2)/setup，或者 http://192.168.1.10:8080/log?a=1&b=2。顺便忽略 ftp://bad.example.com 和 https://";
        let urls = extract_http_urls(text);
        assert_eq!(
            urls,
            vec![
                "https://example.com/docs(v2)/setup",
                "http://192.168.1.10:8080/log?a=1&b=2",
            ]
        );

        let wrapped = "(见 https://en.wikipedia.org/wiki/Rust_(programming_language)).";
        assert_eq!(
            extract_http_urls(wrapped),
            vec!["https://en.wikipedia.org/wiki/Rust_(programming_language)"]
        );
    }

    #[test]
    fn chat_and_annotation_sanitization_enforces_bounds() {
        let blank = SessionChatMessage {
            id: 1,
            sender_name: "Alice".into(),
            text: "   \n\t ".into(),
            sent_at_unix_ms: 100,
        };
        assert!(blank.sanitized().is_none());

        let long_msg = SessionChatMessage {
            id: 2,
            sender_name: "".into(),
            text: "你".repeat(1000),
            sent_at_unix_ms: 200,
        }
        .sanitized()
        .unwrap();
        assert_eq!(long_msg.sender_name, "远端设备");
        assert!(long_msg.text.len() <= MAX_CHAT_TEXT_BYTES);

        let nan_stroke = AnnotationStroke {
            id: 1,
            display_id: 1,
            shape: AnnotationShape::Arrow {
                start: NormalizedPoint::new(f32::NAN, 0.2),
                end: NormalizedPoint::new(0.8, 0.9),
            },
            color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
            stroke_width: 4.0,
            in_progress: false,
            hold_ms: 3500,
            fade_ms: 1500,
        };
        assert!(nan_stroke.sanitized().is_none());

        let huge_freehand = AnnotationStroke {
            id: 2,
            display_id: 1,
            shape: AnnotationShape::Freehand {
                points: (0..300)
                    .map(|i| NormalizedPoint::new(i as f32 / 100.0, -0.5))
                    .collect(),
            },
            color_rgba: [239, 68, 68, 0],
            stroke_width: 99.0,
            in_progress: false,
            hold_ms: 10,
            fade_ms: 99_999,
        }
        .sanitized()
        .unwrap();
        assert_eq!(huge_freehand.stroke_width, 16.0);
        assert_eq!(huge_freehand.hold_ms, 500);
        assert_eq!(huge_freehand.fade_ms, 5_000);
        assert_eq!(huge_freehand.color_rgba[3], 255);
        match huge_freehand.shape {
            AnnotationShape::Freehand { points } => {
                assert_eq!(points.len(), MAX_ANNOTATION_POINTS);
                assert!(points.iter().all(|p| p.x <= 1.0 && p.y == 0.0));
            }
            _ => panic!("expected freehand"),
        }
        let persistent_stroke = AnnotationStroke {
            id: 3,
            display_id: 1,
            shape: AnnotationShape::Ellipse {
                start: NormalizedPoint::new(0.1, 0.2),
                end: NormalizedPoint::new(0.5, 0.6),
            },
            color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
            stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
            in_progress: false,
            hold_ms: 0,
            fade_ms: 0,
        }
        .sanitized()
        .unwrap();
        assert_eq!(persistent_stroke.hold_ms, 0);
        assert_eq!(persistent_stroke.fade_ms, 0);

        assert!(
            AnnotationCommand::Erase { stroke_ids: vec![] }
                .sanitized()
                .is_none()
        );
        assert_eq!(
            AnnotationCommand::Erase {
                stroke_ids: vec![7, 8, 7]
            }
            .sanitized(),
            Some(AnnotationCommand::Erase {
                stroke_ids: vec![7, 8]
            })
        );
    }

    #[tokio::test]
    async fn roundtrip_v4_chat_and_annotation_messages() {
        let msgs = [
            ControlMessage::ChatMessage(SessionChatMessage {
                id: 42,
                sender_name: "Tech Support".into(),
                text: "请点击 https://example.com/help".into(),
                sent_at_unix_ms: 1_735_000_000_000,
            }),
            ControlMessage::ScreenAnnotation(AnnotationCommand::Upsert(AnnotationStroke {
                id: 7,
                display_id: 1,
                shape: AnnotationShape::Ellipse {
                    start: NormalizedPoint::new(0.2, 0.3),
                    end: NormalizedPoint::new(0.6, 0.7),
                },
                color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
                stroke_width: 5.0,
                in_progress: false,
                hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
                fade_ms: DEFAULT_ANNOTATION_FADE_MS,
            })),
            ControlMessage::ScreenAnnotation(AnnotationCommand::Upsert(AnnotationStroke {
                id: 8,
                display_id: 2,
                shape: AnnotationShape::Arrow {
                    start: NormalizedPoint::new(0.1, 0.1),
                    end: NormalizedPoint::new(0.5, 0.5),
                },
                color_rgba: [245, 158, 11, 255],
                stroke_width: 4.5,
                in_progress: true,
                hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
                fade_ms: DEFAULT_ANNOTATION_FADE_MS,
            })),
            ControlMessage::ScreenAnnotation(AnnotationCommand::Erase {
                stroke_ids: vec![7, 8],
            }),
            ControlMessage::ScreenAnnotation(AnnotationCommand::Clear {
                display_id: None,
            }),
        ];

        for msg in msgs {
            let encoded = encode_framed(&msg, MAX_CONTROL_FRAME_BYTES).unwrap();
            let mut cur = std::io::Cursor::new(encoded);
            let decoded: ControlMessage =
                read_framed(&mut cur, MAX_CONTROL_FRAME_BYTES).await.unwrap();
            assert_eq!(msg, decoded);
        }
    }
}
