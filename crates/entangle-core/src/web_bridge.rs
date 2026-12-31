//! End-to-end encrypted Web Client bridge (`entangle-web-v1`).
//!
//! Allows any modern browser (`WebCodecs` + `Web Crypto API` + `Canvas 2D`) to control an online
//! Entangle host through the existing Cloudflare Workers `RelayRoomDO` without installing any
//! desktop client, while preserving strict end-to-end encryption:
//!
//! - Ephemeral ECDH P-256 key exchange (browser `crypto.subtle` <-> Rust `ring::agreement`)
//! - Host identity binding via Ed25519 signature over the handshake transcript
//! - RFC 5869 HKDF-SHA-256 deriving directional AES-256-GCM keys, nonce prefixes, and `auth_exporter`
//! - Channel-bound PIN/password proof: `HMAC-SHA-256(PBKDF2-HMAC-SHA256(secret, salt, 100_000), auth_exporter)`
//! - Binary chunked H.264/H.265 video framing (<= 480 KiB per chunk, well below Cloudflare's 1 MiB WS cap)

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use entangle_identity::{AuditEventKind, DeviceId, generate_salt};
use entangle_input::{
    ClipboardBridge, NativeCursorTracker, NativeInputInjector, lock_host_screen,
};
use entangle_media::{
    CaptureStream, EncodedPacket, NativeScreenCapturer, NextFrame, ScreenCapturer, VideoEncoder,
    VirtualDisplayGuard, codec::openh264_codec::OpenH264Encoder, compute_viewport_target_dims,
    create_video_encoder, frame_fingerprint, scale_rgba_cow, supported_video_codecs,
};
use entangle_proto::{
    AnnotationCommand, AnnotationShape, AnnotationStroke, CanonicalKey, ClipboardPayload,
    CursorShape, DEFAULT_ANNOTATION_FADE_MS, DEFAULT_ANNOTATION_HOLD_MS,
    DEFAULT_ANNOTATION_STROKE_WIDTH, DisplayInfo, GesturePhase, InputEvent, KeyMapMode,
    MouseButton, NavigationGesture, NormalizedPoint, OsKind, QualityPreset, ScrollUnit,
    SessionPermissions, SpecialCombo, VideoCodecKind,
};
use entangle_transport::IncomingWebSession;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use parking_lot::RwLock;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::hmac;
use ring::pbkdf2;
use ring::rand::SystemRandom;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use url::Url;

use crate::CoreError;
use crate::host::{
    ActiveControllerInfo, ActiveSessionHandle, ApprovalDecision, HostEvent, PendingApprovalInfo,
    SharedHostState, emit_controlled_displays, handle_pin_failure, record_audit_event,
};

pub const WEB_PROTOCOL_VERSION: u16 = 1;
pub const WEB_PBKDF2_ITERATIONS: u32 = 100_000;
pub const FRAME_CLIENT_HELLO: u8 = 0x01;
pub const FRAME_SERVER_HELLO: u8 = 0x02;
pub const FRAME_ENCRYPTED: u8 = 0x10;

pub const INNER_CONTROL: u8 = 0x01;
pub const INNER_VIDEO_CHUNK: u8 = 0x02;

/// Maximum raw Annex-B bytes per encrypted WebSocket video chunk (480 KiB).
pub const MAX_WEB_VIDEO_CHUNK_BYTES: usize = 480 * 1024;
const VIDEO_CHUNK_HEADER_LEN: usize = 26;

#[derive(Debug, Clone, Copy)]
struct HkdfLen(usize);

impl KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// Directional AES-256-GCM session keys derived from ECDH P-256 + HKDF-SHA-256.
pub struct WebSessionCrypto {
    tx_key: LessSafeKey,
    rx_key: LessSafeKey,
    tx_iv_prefix: [u8; 4],
    rx_iv_prefix: [u8; 4],
    tx_seq: u64,
    rx_min_seq: u64,
    pub auth_exporter: [u8; 32],
}

impl WebSessionCrypto {
    /// Derive session keys from `shared_secret`, `salt`, and `transcript`.
    /// When `is_host` is `true`, `tx` uses `h2c` and `rx` uses `c2h` (and vice versa for client).
    pub fn derive(
        shared_secret: &[u8],
        salt: &[u8; 32],
        transcript: &[u8; 32],
        is_host: bool,
    ) -> Result<Self, CoreError> {
        let prk = Salt::new(HKDF_SHA256, salt).extract(shared_secret);
        let info_slice = [&transcript[..]];
        let okm = prk
            .expand(&info_slice, HkdfLen(104))
            .map_err(|_| CoreError::AuthRejected("HKDF expand failed".into()))?;
        let mut material = [0u8; 104];
        okm.fill(&mut material)
            .map_err(|_| CoreError::AuthRejected("HKDF fill failed".into()))?;

        let c2h_key = &material[0..32];
        let h2c_key = &material[32..64];
        let mut c2h_iv = [0u8; 4];
        c2h_iv.copy_from_slice(&material[64..68]);
        let mut h2c_iv = [0u8; 4];
        h2c_iv.copy_from_slice(&material[68..72]);
        let mut auth_exporter = [0u8; 32];
        auth_exporter.copy_from_slice(&material[72..104]);

        let (tx_raw, rx_raw, tx_iv_prefix, rx_iv_prefix) = if is_host {
            (h2c_key, c2h_key, h2c_iv, c2h_iv)
        } else {
            (c2h_key, h2c_key, c2h_iv, h2c_iv)
        };

        let tx_key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, tx_raw)
                .map_err(|_| CoreError::AuthRejected("invalid tx key".into()))?,
        );
        let rx_key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, rx_raw)
                .map_err(|_| CoreError::AuthRejected("invalid rx key".into()))?,
        );

        Ok(Self {
            tx_key,
            rx_key,
            tx_iv_prefix,
            rx_iv_prefix,
            tx_seq: 1,
            rx_min_seq: 1,
            auth_exporter,
        })
    }

    /// Encrypt `plaintext` into a wire frame `[0x10][seq: u64_be][ciphertext || tag_16]`.
    pub fn seal_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CoreError> {
        let seq = self.tx_seq;
        self.tx_seq = self
            .tx_seq
            .checked_add(1)
            .ok_or_else(|| CoreError::AuthRejected("sequence counter exhausted".into()))?;

        let mut header = [0u8; 9];
        header[0] = FRAME_ENCRYPTED;
        header[1..9].copy_from_slice(&seq.to_be_bytes());

        let nonce = make_gcm_nonce(&self.tx_iv_prefix, seq);
        let mut in_out = Vec::with_capacity(9 + plaintext.len() + AES_256_GCM.tag_len());
        in_out.extend_from_slice(&header);
        in_out.extend_from_slice(plaintext);

        let tag = self
            .tx_key
            .seal_in_place_separate_tag(nonce, Aad::from(&header), &mut in_out[9..])
            .map_err(|_| CoreError::AuthRejected("AES-GCM seal failed".into()))?;
        in_out.extend_from_slice(tag.as_ref());
        Ok(in_out)
    }

    /// Decrypt an incoming `[0x10][seq: u64_be][ciphertext || tag_16]` frame with strict replay protection.
    pub fn open_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, CoreError> {
        if frame.len() < 9 + AES_256_GCM.tag_len() || frame[0] != FRAME_ENCRYPTED {
            return Err(CoreError::AuthRejected("invalid encrypted frame".into()));
        }
        let mut seq_bytes = [0u8; 8];
        seq_bytes.copy_from_slice(&frame[1..9]);
        let seq = u64::from_be_bytes(seq_bytes);
        if seq < self.rx_min_seq {
            return Err(CoreError::AuthRejected("replayed sequence number".into()));
        }

        let header = &frame[0..9];
        let nonce = make_gcm_nonce(&self.rx_iv_prefix, seq);
        let mut buf = frame[9..].to_vec();
        let plain = self
            .rx_key
            .open_in_place(nonce, Aad::from(header), &mut buf)
            .map_err(|_| CoreError::AuthRejected("AES-GCM authentication failed".into()))?;
        let plain_len = plain.len();
        buf.truncate(plain_len);
        self.rx_min_seq = seq.saturating_add(1);
        Ok(buf)
    }
}

fn make_gcm_nonce(prefix: &[u8; 4], seq: u64) -> Nonce {
    let mut raw = [0u8; 12];
    raw[0..4].copy_from_slice(prefix);
    raw[4..12].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(raw)
}

/// Compute the handshake transcript hash signed by the Host's Ed25519 identity key.
pub fn compute_web_transcript(
    client_ecdh_pub: &[u8],
    host_ecdh_pub: &[u8],
    client_nonce: &[u8; 32],
    salt: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"entangle-web-v1");
    hasher.update(client_ecdh_pub);
    hasher.update(host_ecdh_pub);
    hasher.update(client_nonce);
    hasher.update(salt);
    hasher.finalize().into()
}

/// Derive a channel-bound Web Client PIN/password proof matching browser `crypto.subtle`:
/// `HMAC-SHA-256(PBKDF2-HMAC-SHA256(secret, salt, 100_000), auth_exporter)`.
pub fn compute_web_pin_proof(
    secret: &str,
    salt: &[u8; 32],
    auth_exporter: &[u8; 32],
) -> [u8; 32] {
    let mut derived = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(WEB_PBKDF2_ITERATIONS).expect("non-zero iterations"),
        salt,
        secret.as_bytes(),
        &mut derived,
    );
    let mac_key = hmac::Key::new(hmac::HMAC_SHA256, &derived);
    let tag = hmac::sign(&mac_key, auth_exporter);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

pub fn verify_web_pin_proof(
    expected_secret: &str,
    salt: &[u8; 32],
    auth_exporter: &[u8; 32],
    provided_proof: &[u8; 32],
) -> bool {
    let expected = compute_web_pin_proof(expected_secret, salt, auth_exporter);
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(provided_proof.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[derive(Debug, Serialize, Deserialize)]
struct WebClientHello {
    protocol: u16,
    client_ecdh_pub: String,
    client_nonce: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    os: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct WebServerHello {
    host_device_id: String,
    host_name: String,
    host_os: String,
    host_ed25519_pub: String,
    host_ecdh_pub: String,
    salt: String,
    signature: String,
    require_manual_approval: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebClientControl {
    AuthProof {
        pin_proof: String,
    },
    SelectDisplay {
        display_id: u32,
        #[serde(default)]
        codec: Option<String>,
        #[serde(default)]
        quality: Option<String>,
        #[serde(default)]
        max_fps: Option<u8>,
    },
    SetMaxFps {
        #[serde(default)]
        max_fps: Option<u8>,
    },
    ViewportUpdate {
        physical_width: u32,
        physical_height: u32,
        #[serde(default = "default_scale_factor")]
        scale_factor: f32,
    },
    RequestKeyframe,
    MouseMove {
        display_id: u32,
        nx: f32,
        ny: f32,
    },
    MouseButton {
        display_id: u32,
        nx: f32,
        ny: f32,
        button: String,
        pressed: bool,
    },
    MouseWheel {
        dx: f32,
        dy: f32,
    },
    SmoothScroll {
        display_id: u32,
        nx: f32,
        ny: f32,
        dx: f32,
        dy: f32,
        #[serde(default)]
        unit: Option<String>,
        #[serde(default)]
        phase: Option<String>,
        #[serde(default)]
        momentum_phase: Option<String>,
    },
    PinchGesture {
        display_id: u32,
        nx: f32,
        ny: f32,
        delta: f32,
        #[serde(default)]
        phase: Option<String>,
    },
    SmartMagnify {
        display_id: u32,
        nx: f32,
        ny: f32,
    },
    NavigateGesture {
        display_id: u32,
        nx: f32,
        ny: f32,
        direction: String,
    },
    Key {
        code: String,
        pressed: bool,
        #[serde(default)]
        mode: Option<String>,
    },
    TextInput {
        text: String,
    },
    SpecialCombo {
        combo: String,
    },
    ReleaseAll,
    ClipboardText {
        text: String,
    },
    AnnotationUpsert {
        id: u64,
        display_id: u32,
        shape: WebAnnotationShape,
        color_rgba: [u8; 4],
        #[serde(default = "default_annotation_stroke_width")]
        stroke_width: f32,
        #[serde(default)]
        in_progress: bool,
        #[serde(default = "default_annotation_hold_ms")]
        hold_ms: u32,
        #[serde(default = "default_annotation_fade_ms")]
        fade_ms: u32,
    },
    AnnotationErase {
        stroke_ids: Vec<u64>,
    },
    AnnotationClear {
        #[serde(default)]
        display_id: Option<u32>,
    },
    Ping {
        seq: u64,
        sent_at_ms: u64,
    },
    Disconnect {
        #[serde(default)]
        reason: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WebAnnotationShape {
    Ellipse {
        start: NormalizedPoint,
        end: NormalizedPoint,
    },
    Arrow {
        start: NormalizedPoint,
        end: NormalizedPoint,
    },
    Freehand {
        points: Vec<NormalizedPoint>,
    },
}

impl From<WebAnnotationShape> for AnnotationShape {
    fn from(value: WebAnnotationShape) -> Self {
        match value {
            WebAnnotationShape::Ellipse { start, end } => AnnotationShape::Ellipse { start, end },
            WebAnnotationShape::Arrow { start, end } => AnnotationShape::Arrow { start, end },
            WebAnnotationShape::Freehand { points } => AnnotationShape::Freehand { points },
        }
    }
}

fn default_scale_factor() -> f32 {
    1.0
}

fn default_annotation_stroke_width() -> f32 {
    DEFAULT_ANNOTATION_STROKE_WIDTH
}

fn default_annotation_hold_ms() -> u32 {
    DEFAULT_ANNOTATION_HOLD_MS
}

fn default_annotation_fade_ms() -> u32 {
    DEFAULT_ANNOTATION_FADE_MS
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebHostControl {
    AuthResult {
        accepted: bool,
        reason: Option<String>,
        host_name: String,
        host_os: String,
        displays: Vec<DisplayInfo>,
        supported_codecs: Vec<String>,
    },
    DisplayList {
        displays: Vec<DisplayInfo>,
    },
    CursorUpdate {
        visible: bool,
        shape: String,
    },
    ClipboardText {
        text: String,
    },
    Pong {
        seq: u64,
        sent_at_ms: u64,
    },
    Disconnect {
        reason: String,
    },
}

/// Split an Annex-B encoded video frame into one or more inner `[0x02][26B hdr][chunk]` payloads
/// sized to stay well below Cloudflare Durable Objects' 1 MiB WebSocket frame limit.
#[allow(clippy::too_many_arguments)]
pub fn encode_web_video_chunks(
    display_id: u32,
    codec: VideoCodecKind,
    is_keyframe: bool,
    frame_id: u32,
    pts_us: u64,
    width: u32,
    height: u32,
    data: &[u8],
) -> Vec<Vec<u8>> {
    let codec_byte = match codec {
        VideoCodecKind::H264 => 1u8,
        VideoCodecKind::H265 => 2u8,
        _ => 1u8,
    };
    let flags = u8::from(is_keyframe);
    let total_chunks = data.len().max(1).div_ceil(MAX_WEB_VIDEO_CHUNK_BYTES);
    let mut out = Vec::with_capacity(total_chunks);
    for (idx, chunk) in data.chunks(MAX_WEB_VIDEO_CHUNK_BYTES).enumerate() {
        let mut buf = Vec::with_capacity(1 + VIDEO_CHUNK_HEADER_LEN + chunk.len());
        buf.push(INNER_VIDEO_CHUNK);
        buf.extend_from_slice(&display_id.to_be_bytes());
        buf.push(codec_byte);
        buf.push(flags);
        buf.extend_from_slice(&frame_id.to_be_bytes());
        buf.extend_from_slice(&pts_us.to_be_bytes());
        buf.extend_from_slice(&(width.min(u16::MAX as u32) as u16).to_be_bytes());
        buf.extend_from_slice(&(height.min(u16::MAX as u32) as u16).to_be_bytes());
        buf.extend_from_slice(&(idx as u16).to_be_bytes());
        buf.extend_from_slice(&(total_chunks as u16).to_be_bytes());
        buf.extend_from_slice(chunk);
        out.push(buf);
    }
    out
}

/// Entry point invoked by `HostServiceHandle` whenever Cloudflare signaling delivers a `"web"` offer.
pub(crate) async fn handle_incoming_web_session(
    incoming: IncomingWebSession,
    state: Arc<SharedHostState>,
    events_tx: broadcast::Sender<HostEvent>,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
) -> Result<(), CoreError> {
    let mut full_url = Url::parse(&incoming.relay_url)
        .map_err(|e| CoreError::AuthRejected(format!("invalid web relay_url: {e}")))?;
    full_url
        .query_pairs_mut()
        .append_pair("role", "host")
        .append_pair("token", &incoming.relay_token);

    let (ws_stream, _) = tokio_tungstenite::connect_async(full_url.as_str())
        .await
        .map_err(|e| CoreError::AuthRejected(format!("web relay connect failed: {e}")))?;

    serve_web_ws_stream(
        ws_stream,
        incoming.from_device_id,
        state,
        events_tx,
        capturer,
        enable_native_input,
    )
    .await
}

/// Serve a Web Client session over any WebSocket stream (used in production and in unit tests).
pub(crate) async fn serve_web_ws_stream<S>(
    ws_stream: S,
    from_device_id: String,
    state: Arc<SharedHostState>,
    events_tx: broadcast::Sender<HostEvent>,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
) -> Result<(), CoreError>
where
    S: Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error>
        + Unpin
        + Send
        + 'static,
{
    let (mut ws_sink, mut ws_read) = ws_stream.split();

    // 1. Wait for ClientHello (with 15s timeout)
    let client_hello_bytes = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(item) = ws_read.next().await {
            match item {
                Ok(WsMessage::Binary(b)) if !b.is_empty() && b[0] == FRAME_CLIENT_HELLO => {
                    return Ok(b);
                }
                Ok(WsMessage::Text(t)) if t == "ping" => {
                    let _ = ws_sink.send(WsMessage::Text("pong".into())).await;
                }
                Ok(WsMessage::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        Err(CoreError::SessionClosed)
    })
    .await
    .map_err(|_| CoreError::AuthRejected("web handshake timed out".into()))??;

    let hello: WebClientHello = serde_json::from_slice(&client_hello_bytes[1..])
        .map_err(|e| CoreError::AuthRejected(format!("malformed ClientHello: {e}")))?;
    if hello.protocol != WEB_PROTOCOL_VERSION {
        return Err(CoreError::AuthRejected(format!(
            "unsupported web protocol v{}",
            hello.protocol
        )));
    }
    let client_ecdh_pub = B64
        .decode(&hello.client_ecdh_pub)
        .map_err(|_| CoreError::AuthRejected("invalid client_ecdh_pub base64".into()))?;
    let client_nonce_vec = B64
        .decode(&hello.client_nonce)
        .map_err(|_| CoreError::AuthRejected("invalid client_nonce base64".into()))?;
    let client_nonce: [u8; 32] = client_nonce_vec
        .try_into()
        .map_err(|_| CoreError::AuthRejected("client_nonce must be 32 bytes".into()))?;

    let controller_os = OsKind::from_str_lossy(&hello.os);
    let controller_name = if hello.device_name.trim().is_empty() {
        "Web 主控端".to_string()
    } else {
        hello.device_name.trim().to_string()
    };

    // 2. Generate ephemeral P-256 keypair, derive E2EE session keys, sign transcript with Ed25519
    let (host_identity, host_name, require_manual, clipboard_enabled) = {
        let cfg = state.config.read();
        (
            cfg.identity()?,
            cfg.device_name.clone(),
            cfg.require_manual_approval,
            cfg.clipboard_sync_enabled,
        )
    };

    let rng = SystemRandom::new();
    let host_ephem = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
        .map_err(|_| CoreError::AuthRejected("ECDH keygen failed".into()))?;
    let host_ecdh_pub = host_ephem
        .compute_public_key()
        .map_err(|_| CoreError::AuthRejected("ECDH pubkey failed".into()))?;
    let host_ecdh_pub_bytes = host_ecdh_pub.as_ref().to_vec();
    let salt = generate_salt();
    let transcript =
        compute_web_transcript(&client_ecdh_pub, &host_ecdh_pub_bytes, &client_nonce, &salt);
    let signature = host_identity.sign(&transcript);

    let shared_secret = agreement::agree_ephemeral(
        host_ephem,
        &UnparsedPublicKey::new(&ECDH_P256, &client_ecdh_pub),
        |secret| secret.to_vec(),
    )
    .map_err(|_| CoreError::AuthRejected("ECDH key agreement failed".into()))?;

    let mut crypto = WebSessionCrypto::derive(&shared_secret, &salt, &transcript, true)?;

    // Send ServerHello
    let server_hello = WebServerHello {
        host_device_id: host_identity.device_id().as_str().to_string(),
        host_name: host_name.clone(),
        host_os: OsKind::current().as_str().to_string(),
        host_ed25519_pub: B64.encode(host_identity.public_key_bytes()),
        host_ecdh_pub: B64.encode(&host_ecdh_pub_bytes),
        salt: B64.encode(salt),
        signature: B64.encode(signature),
        require_manual_approval: require_manual,
    };
    let mut sh_frame = vec![FRAME_SERVER_HELLO];
    sh_frame.extend_from_slice(
        &serde_json::to_vec(&server_hello)
            .map_err(|e| CoreError::AuthRejected(format!("serialize ServerHello: {e}")))?,
    );
    ws_sink
        .send(WsMessage::Binary(Bytes::from(sh_frame)))
        .await
        .map_err(|_| CoreError::SessionClosed)?;

    // 3. Receive encrypted AuthProof and verify PIN / fixed password
    let auth_plain = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(item) = ws_read.next().await {
            match item {
                Ok(WsMessage::Binary(b)) if !b.is_empty() && b[0] == FRAME_ENCRYPTED => {
                    return crypto.open_frame(&b);
                }
                Ok(WsMessage::Text(t)) if t == "ping" => {
                    let _ = ws_sink.send(WsMessage::Text("pong".into())).await;
                }
                Ok(WsMessage::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        Err(CoreError::SessionClosed)
    })
    .await
    .map_err(|_| CoreError::AuthRejected("web auth proof timed out".into()))??;

    if auth_plain.first().copied() != Some(INNER_CONTROL) {
        return Err(CoreError::AuthRejected("expected control AuthProof".into()));
    }
    let WebClientControl::AuthProof { pin_proof } = serde_json::from_slice(&auth_plain[1..])
        .map_err(|e| CoreError::AuthRejected(format!("invalid AuthProof JSON: {e}")))?
    else {
        return Err(CoreError::AuthRejected("expected AuthProof message".into()));
    };

    let proof_bytes: [u8; 32] = B64
        .decode(&pin_proof)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| CoreError::AuthRejected("invalid pin_proof length".into()))?;

    let web_source_key = format!("web:{from_device_id}");
    if let Err(wait) = state.auth_limiter.check_allowed(&web_source_key) {
        let secs = wait.as_secs().max(1);
        let reason = format!("认证尝试过于频繁，请 {secs} 秒后再试");
        record_audit_event(
            &state,
            &events_tx,
            AuditEventKind::AuthFailed {
                source: web_source_key,
                route: "Web".into(),
                reason: reason.clone(),
                pin_rotated: false,
            },
        );
        send_encrypted_control(
            &mut ws_sink,
            &mut crypto,
            &WebHostControl::AuthResult {
                accepted: false,
                reason: Some(reason),
                host_name,
                host_os: OsKind::current().as_str().into(),
                displays: vec![],
                supported_codecs: vec![],
            },
        )
        .await?;
        return Ok(());
    }

    let pin = state.current_pin.read().clone();
    let fixed_pw = state.config.read().fixed_password.clone();
    let pin_ok = verify_web_pin_proof(&pin, &salt, &crypto.auth_exporter, &proof_bytes);
    let fixed_ok = fixed_pw
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|p| verify_web_pin_proof(p, &salt, &crypto.auth_exporter, &proof_bytes))
        .unwrap_or(false);

    if !pin_ok && !fixed_ok {
        let reason = handle_pin_failure(
            &state,
            &events_tx,
            &web_source_key,
            "Web",
            "连接码或访问密码不正确",
        );
        send_encrypted_control(
            &mut ws_sink,
            &mut crypto,
            &WebHostControl::AuthResult {
                accepted: false,
                reason: Some(reason),
                host_name,
                host_os: OsKind::current().as_str().into(),
                displays: vec![],
                supported_codecs: vec![],
            },
        )
        .await?;
        return Ok(());
    }
    state.auth_limiter.record_success(&web_source_key);

    // Optional manual consent dialog on Host (supports granular permissions)
    let web_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 443);
    let mut granted_base_perms = SessionPermissions::full();
    if require_manual {
        let req_id = state.next_id.fetch_add(1, Ordering::Relaxed) as u64;
        let (tx, rx) = oneshot::channel();
        state.pending_approvals.write().insert(req_id, tx);
        let _ = events_tx.send(HostEvent::ApprovalRequested(PendingApprovalInfo {
            request_id: req_id,
            device_id: DeviceId(from_device_id.clone()),
            device_name: format!("{controller_name} (Web)"),
            os: controller_os,
            remote_addr: web_addr,
        }));
        let decision = tokio::time::timeout(Duration::from_secs(30), rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(ApprovalDecision {
                allowed: false,
                permissions: SessionPermissions::view_only(),
            });
        state.pending_approvals.write().remove(&req_id);
        if !decision.allowed {
            record_audit_event(
                &state,
                &events_tx,
                AuditEventKind::ApprovalDenied {
                    device_id: from_device_id.clone(),
                    device_name: format!("{controller_name} (Web)"),
                    remote_addr: web_addr.to_string(),
                    reason: "被控端拒绝了 Web 连接请求或等待超时".into(),
                },
            );
            send_encrypted_control(
                &mut ws_sink,
                &mut crypto,
                &WebHostControl::AuthResult {
                    accepted: false,
                    reason: Some("被控端拒绝了 Web 连接请求或等待超时".into()),
                    host_name,
                    host_os: OsKind::current().as_str().into(),
                    displays: vec![],
                    supported_codecs: vec![],
                },
            )
            .await?;
            return Ok(());
        }
        granted_base_perms = decision.permissions;
    }

    let effective_perms = SessionPermissions {
        allow_input: granted_base_perms.allow_input,
        allow_file_transfer: granted_base_perms.allow_file_transfer,
        allow_clipboard: granted_base_perms.allow_clipboard && clipboard_enabled,
        allow_audio: granted_base_perms.allow_audio,
        allow_terminal: granted_base_perms.allow_terminal,
    };

    // 4. Enumerate displays (creating headless virtual display on macOS if none connected)
    let mut initial_virtual_display: Option<VirtualDisplayGuard> = None;
    let mut displays = capturer.list_displays().unwrap_or_default();
    if displays.is_empty()
        && let Ok(Some(guard)) = capturer.create_virtual_display()
    {
        let v_id = guard.display_id();
        initial_virtual_display = Some(guard);
        displays = capturer.list_displays().unwrap_or_default();
        if displays.is_empty() {
            displays = vec![DisplayInfo {
                id: v_id,
                name: "Entangle Virtual Display".into(),
                is_primary: true,
                origin_x: 0,
                origin_y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
            }];
        }
    }
    if displays.is_empty() {
        displays = vec![DisplayInfo {
            id: 1,
            name: "Primary Display".into(),
            is_primary: true,
            origin_x: 0,
            origin_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        }];
    }
    let virtual_display_slot = Arc::new(parking_lot::Mutex::new(initial_virtual_display));

    let web_codecs: Vec<String> = supported_video_codecs()
        .into_iter()
        .filter_map(|c| match c {
            VideoCodecKind::H264 => Some("h264".to_string()),
            VideoCodecKind::H265 => Some("h265".to_string()),
            _ => None,
        })
        .collect();

    send_encrypted_control(
        &mut ws_sink,
        &mut crypto,
        &WebHostControl::AuthResult {
            accepted: true,
            reason: None,
            host_name,
            host_os: OsKind::current().as_str().into(),
            displays: displays.clone(),
            supported_codecs: web_codecs,
        },
    )
    .await?;

    // Register active session with HostService so UI/Tray reflects the Web connection
    let running = Arc::new(AtomicBool::new(true));
    let shutdown_notify = Arc::new(tokio::sync::Notify::new());
    let kick_reason: Arc<parking_lot::Mutex<Option<String>>> = Arc::new(parking_lot::Mutex::new(None));
    let session_id = state.next_id.fetch_add(1, Ordering::Relaxed) as u64;
    let session_started_at = Instant::now();
    let web_display_name = format!("{controller_name} (Web)");
    let audit_device_id = from_device_id.clone();
    let ctrl_info = ActiveControllerInfo {
        session_id,
        device_id: DeviceId(from_device_id),
        device_name: web_display_name.clone(),
        os: controller_os,
        remote_addr: web_addr,
        session_mode: entangle_proto::SessionMode::Desktop,
        permissions: effective_perms,
    };
    if let Some((prev, prev_sess)) = state.active_session.write().replace((
        ctrl_info.clone(),
        ActiveSessionHandle::Web {
            running: running.clone(),
            shutdown_notify: shutdown_notify.clone(),
            kick_reason: kick_reason.clone(),
        },
    )) {
        prev_sess.close("replaced by web session");
        let _ = events_tx.send(HostEvent::ControllerDisconnected {
            session_id: prev.session_id,
            reason: "新设备接入".into(),
        });
    }
    let _ = events_tx.send(HostEvent::ControllerConnected(ctrl_info));
    record_audit_event(
        &state,
        &events_tx,
        AuditEventKind::SessionStarted {
            session_id,
            device_id: audit_device_id.clone(),
            device_name: web_display_name.clone(),
            os: controller_os,
            route: "Web".into(),
            remote_addr: web_addr.to_string(),
            session_mode: "Desktop".into(),
            permissions: effective_perms,
        },
    );

    // Split `crypto` into lock-free TX task (ws_sink + tx_key) and RX loop (ws_read + rx_key)
    let (tx_key, rx_key, tx_iv, rx_iv, tx_seq, rx_min_seq) = (
        crypto.tx_key,
        crypto.rx_key,
        crypto.tx_iv_prefix,
        crypto.rx_iv_prefix,
        crypto.tx_seq,
        crypto.rx_min_seq,
    );
    let mut tx_crypto = WebTxCipher {
        key: tx_key,
        iv_prefix: tx_iv,
        seq: tx_seq,
    };
    let mut rx_crypto = WebRxCipher {
        key: rx_key,
        iv_prefix: rx_iv,
        min_seq: rx_min_seq,
    };

    // Outbound channels: high-priority control + droppable video (prevents video backpressure blocking pong/cursor)
    let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (vid_out_tx, mut vid_out_rx) = mpsc::channel::<Vec<Vec<u8>>>(2);

    let ws_write_running = running.clone();
    let ws_write_notify = shutdown_notify.clone();
    let ws_write_kick = kick_reason.clone();
    let writer_task = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(20),
            Duration::from_secs(20),
        );
        while ws_write_running.load(Ordering::Relaxed) {
            tokio::select! {
                biased;
                _ = ws_write_notify.notified() => break,
                Some(plain) = ctrl_out_rx.recv() => {
                    if let Ok(enc) = tx_crypto.seal(&plain)
                        && ws_sink.send(WsMessage::Binary(Bytes::from(enc))).await.is_err()
                    {
                        break;
                    }
                }
                Some(chunks) = vid_out_rx.recv() => {
                    let mut failed = false;
                    for chunk in chunks {
                        match tx_crypto.seal(&chunk) {
                            Ok(enc) => {
                                if ws_sink.send(WsMessage::Binary(Bytes::from(enc))).await.is_err() {
                                    failed = true;
                                    break;
                                }
                            }
                            Err(_) => {
                                failed = true;
                                break;
                            }
                        }
                    }
                    if failed {
                        break;
                    }
                }
                _ = ping_tick.tick() => {
                    if ws_sink.send(WsMessage::Text("ping".into())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let final_kick = ws_write_kick.lock().clone();
        if let Some(reason) = final_kick
            && let Ok(plain) = encode_control_plain(&WebHostControl::Disconnect { reason })
            && let Ok(enc) = tx_crypto.seal(&plain)
        {
            let _ = ws_sink.send(WsMessage::Binary(Bytes::from(enc))).await;
        }
        ws_write_running.store(false, Ordering::Relaxed);
        let _ = ws_sink.close().await;
    });

    // Shared streaming controls (default H.264 for universal browser WebCodecs hardware decoding)
    let displays_shared = Arc::new(RwLock::new(displays.clone()));
    let active_display_id = Arc::new(AtomicU32::new(
        displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| displays.first())
            .map(|d| d.id)
            .unwrap_or(1),
    ));
    emit_controlled_displays(
        &events_tx,
        session_id,
        active_display_id.load(Ordering::Relaxed),
        &[],
        virtual_display_slot.lock().as_ref().map(|g| g.display_id()),
        &displays,
    );
    let target_bitrate_kbps = Arc::new(AtomicU32::new(8_000));
    let preset_fps = Arc::new(AtomicU8::new(60));
    // 0 = auto (follow quality preset); otherwise explicit user FPS cap in 5..=60.
    let user_fps_cap = Arc::new(AtomicU8::new(0));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    let preferred_codec = Arc::new(RwLock::new(VideoCodecKind::H264));
    let viewport_dims = Arc::new(RwLock::new((1920u32, 1080u32)));

    // Dedicated blocking capture + encode thread
    let v_running = running.clone();
    let v_capturer = capturer.clone();
    let v_displays = displays_shared.clone();
    let v_display = active_display_id.clone();
    let v_bitrate = target_bitrate_kbps.clone();
    let v_preset_fps = preset_fps.clone();
    let v_user_fps_cap = user_fps_cap.clone();
    let v_kf = force_keyframe.clone();
    let v_codec = preferred_codec.clone();
    let v_vp = viewport_dims.clone();
    let v_tx = vid_out_tx.clone();
    let video_task = tokio::task::spawn_blocking(move || {
        let mut capture_stream: Option<Box<dyn CaptureStream>> = None;
        let mut streaming_supported = true;
        let mut capture_disp_id: u32 = 0;
        let mut capture_fps: u8 = 0;
        let mut capture_target_dims: Option<(u32, u32)> = None;
        let mut encoder: Option<Box<dyn VideoEncoder>> = None;
        let mut enc_dims = (0u32, 0u32);
        let mut enc_codec = VideoCodecKind::H264;
        let mut enc_fps: u8 = 0;
        let mut force_sw_h264 = false;
        let mut consecutive_empty = 0u32;
        let mut frame_id: u32 = 0;
        let mut last_fp: Option<u64> = None;
        let mut last_sent_at = Instant::now();
        let started = Instant::now();

        while v_running.load(Ordering::Relaxed) {
            let disp_id = v_display.load(Ordering::Relaxed);
            let nominal_fps = v_preset_fps.load(Ordering::Relaxed).clamp(10, 60);
            let user_cap = v_user_fps_cap.load(Ordering::Relaxed);
            let fps_cap = if user_cap > 0 {
                nominal_fps.min(user_cap.clamp(5, 60))
            } else {
                nominal_fps
            };
            let raw_bitrate = v_bitrate.load(Ordering::Relaxed).clamp(1_000, 20_000);
            let bitrate = crate::host::scale_bitrate_for_fps(raw_bitrate, nominal_fps, fps_cap);
            let desired_codec = if force_sw_h264 {
                VideoCodecKind::H264
            } else {
                *v_codec.read()
            };
            let (vp_w, vp_h) = *v_vp.read();
            let clamped_vp_w = vp_w.clamp(640, 2560);
            let clamped_vp_h = vp_h.clamp(360, 1440);
            let desired_target_dims = {
                let d_list = v_displays.read();
                d_list
                    .iter()
                    .find(|d| d.id == disp_id)
                    .or_else(|| d_list.first())
                    .map(|d| {
                        compute_viewport_target_dims(
                            d.width,
                            d.height,
                            clamped_vp_w,
                            clamped_vp_h,
                            100,
                        )
                    })
            };

            if streaming_supported
                && (capture_stream.is_none()
                    || capture_disp_id != disp_id
                    || capture_fps != fps_cap
                    || capture_target_dims != desired_target_dims)
            {
                capture_stream = None;
                match v_capturer.open_stream_with_target_size(
                    disp_id,
                    fps_cap,
                    desired_target_dims,
                ) {
                    Ok(Some(s)) => {
                        capture_stream = Some(s);
                        capture_disp_id = disp_id;
                        capture_fps = fps_cap;
                        capture_target_dims = desired_target_dims;
                        v_kf.store(true, Ordering::Relaxed);
                    }
                    Ok(None) => {
                        streaming_supported = false;
                    }
                    Err(e) => {
                        tracing::warn!("web video capture open failed: {e}");
                        std::thread::sleep(Duration::from_millis(250));
                        continue;
                    }
                }
            }

            let pts_us = started.elapsed().as_micros() as u64;
            let raw = if let Some(stream) = capture_stream.as_mut() {
                match stream.next_frame(Duration::from_millis(80), pts_us) {
                    Ok(NextFrame::Frame(f)) => f,
                    Ok(NextFrame::Timeout) => continue,
                    Err(_) => {
                        capture_stream = None;
                        std::thread::sleep(Duration::from_millis(120));
                        continue;
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis((1000 / u64::from(fps_cap)).max(16)));
                match v_capturer.capture_frame(disp_id, pts_us) {
                    Ok(f) => f,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(120));
                        continue;
                    }
                }
            };

            let is_streaming = capture_stream.is_some();
            let kf_req = v_kf.swap(false, Ordering::Relaxed) || frame_id == 0;
            if is_streaming
                && fps_cap < 60
                && !kf_req
                && last_sent_at.elapsed() < Duration::from_micros(900_000 / u64::from(fps_cap))
            {
                if let Some(s) = capture_stream.as_ref() {
                    s.recycle_buffer(raw.rgba);
                }
                continue;
            }

            let (tw, th) = compute_viewport_target_dims(
                raw.width,
                raw.height,
                clamped_vp_w,
                clamped_vp_h,
                100,
            );
            let (out_w, out_h, scaled) =
                scale_rgba_cow(&raw.rgba, raw.width, raw.height, tw, th);

            // In hardware streaming mode (SCStream / DXGI), every delivered frame is an OS
            // compositor update; only fingerprint in polling fallback mode.
            if !is_streaming {
                let fp = frame_fingerprint(&scaled, out_w, out_h);
                if !kf_req && last_fp == Some(fp) && last_sent_at.elapsed() < Duration::from_secs(2)
                {
                    continue;
                }
                last_fp = Some(fp);
            }

            if encoder.is_none()
                || enc_dims != (out_w, out_h)
                || enc_codec != desired_codec
                || enc_fps != fps_cap
            {
                encoder = None;
                let created: Result<Box<dyn VideoEncoder>, _> = if force_sw_h264 {
                    OpenH264Encoder::new(bitrate, fps_cap)
                        .map(|e| Box::new(e) as Box<dyn VideoEncoder>)
                } else {
                    create_video_encoder(desired_codec, out_w, out_h, bitrate, fps_cap).or_else(
                        |_| {
                            force_sw_h264 = true;
                            OpenH264Encoder::new(bitrate, fps_cap)
                                .map(|e| Box::new(e) as Box<dyn VideoEncoder>)
                        },
                    )
                };
                match created {
                    Ok(enc) => {
                        encoder = Some(enc);
                        enc_dims = (out_w, out_h);
                        enc_codec = if force_sw_h264 {
                            VideoCodecKind::H264
                        } else {
                            desired_codec
                        };
                        enc_fps = fps_cap;
                        consecutive_empty = 0;
                    }
                    Err(e) => {
                        tracing::warn!("web video encoder init failed: {e}");
                        drop(scaled);
                        if let Some(s) = capture_stream.as_ref() {
                            s.recycle_buffer(raw.rgba);
                        }
                        std::thread::sleep(Duration::from_millis(200));
                        continue;
                    }
                }
            }

            let Some(enc) = encoder.as_mut() else {
                drop(scaled);
                if let Some(s) = capture_stream.as_ref() {
                    s.recycle_buffer(raw.rgba);
                }
                continue;
            };
            enc.set_bitrate_kbps(bitrate);

            let pkt: Option<EncodedPacket> = match enc.encode_rgba(&scaled, out_w, out_h, kf_req) {
                Ok(p) if !p.data.is_empty() => {
                    consecutive_empty = 0;
                    Some(p)
                }
                Ok(_) => {
                    consecutive_empty += 1;
                    if !force_sw_h264 && consecutive_empty >= 10 {
                        force_sw_h264 = true;
                        encoder = None;
                    }
                    None
                }
                Err(_) => {
                    if !force_sw_h264 {
                        force_sw_h264 = true;
                    }
                    encoder = None;
                    None
                }
            };

            // Recycle raw capture buffer back to the stream pool immediately after encoding.
            drop(scaled);
            if let Some(s) = capture_stream.as_ref() {
                s.recycle_buffer(raw.rgba);
            }

            if let Some(pkt) = pkt {
                frame_id = frame_id.wrapping_add(1);
                let chunks = encode_web_video_chunks(
                    disp_id,
                    pkt.codec,
                    pkt.is_keyframe,
                    frame_id,
                    pts_us,
                    pkt.width,
                    pkt.height,
                    &pkt.data,
                );
                if v_tx.try_send(chunks).is_ok() {
                    last_sent_at = Instant::now();
                } else if pkt.is_keyframe {
                    // Never lose a keyframe silently — request another on next tick
                    v_kf.store(true, Ordering::Relaxed);
                }
            }
        }
    });

    // Optional text clipboard sync bridge on Host
    let clipboard = Arc::new(parking_lot::Mutex::new(
        if effective_perms.allow_clipboard && enable_native_input {
            ClipboardBridge::new().ok()
        } else {
            None
        },
    ));
    let cb_running = running.clone();
    let cb_bridge = clipboard.clone();
    let cb_out_tx = ctrl_out_tx.clone();
    let clipboard_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        while cb_running.load(Ordering::Relaxed) {
            tick.tick().await;
            let changed = {
                let mut guard = cb_bridge.lock();
                guard.as_mut().and_then(|b| b.poll_local_change())
            };
            if let Some((_, ClipboardPayload::Text(text))) = changed
                && let Ok(plain) = encode_control_plain(&WebHostControl::ClipboardText { text })
            {
                let _ = cb_out_tx.try_send(plain);
            }
        }
    });

    // Remote cursor shape sync task (~20Hz)
    let cur_running = running.clone();
    let cur_tx = ctrl_out_tx.clone();
    let cursor_task = tokio::spawn(async move {
        if !enable_native_input {
            return;
        }
        let mut tracker = NativeCursorTracker::new();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        while cur_running.load(Ordering::Relaxed) {
            tick.tick().await;
            if let Some((visible, shape)) = tracker.poll()
                && let Ok(plain) = encode_control_plain(&WebHostControl::CursorUpdate {
                    visible,
                    shape: cursor_shape_str(shape).to_string(),
                })
            {
                let _ = cur_tx.try_send(plain);
            }
        }
    });

    // Native input injector (strictly gated by `effective_perms.allow_input`)
    let mut injector = if enable_native_input && effective_perms.allow_input {
        NativeInputInjector::new(controller_os).ok()
    } else {
        None
    };

    // Main encrypted inbound loop
    let mut disconnect_reason = "Web 会话结束".to_string();
    while running.load(Ordering::Relaxed) {
        let item = tokio::select! {
            biased;
            _ = shutdown_notify.notified() => break,
            next = ws_read.next() => match next {
                Some(it) => it,
                None => break,
            }
        };
        let frame = match item {
            Ok(WsMessage::Binary(b)) => b,
            Ok(WsMessage::Text(_)) => continue,
            Ok(WsMessage::Close(_)) | Err(_) => break,
            _ => continue,
        };
        let Ok(plain) = rx_crypto.open(&frame) else {
            disconnect_reason = "加密校验失败".into();
            break;
        };
        if plain.first().copied() != Some(INNER_CONTROL) {
            continue;
        }
        let Ok(msg) = serde_json::from_slice::<WebClientControl>(&plain[1..]) else {
            continue;
        };
        match msg {
            WebClientControl::SelectDisplay {
                display_id,
                codec,
                quality,
                max_fps: req_max_fps,
            } => {
                active_display_id.store(display_id, Ordering::Relaxed);
                let current_displays = displays_shared.read().clone();
                let vdisp_id = virtual_display_slot.lock().as_ref().map(|g| g.display_id());
                emit_controlled_displays(
                    &events_tx,
                    session_id,
                    display_id,
                    &[],
                    vdisp_id,
                    &current_displays,
                );
                if let Some(c) = codec.as_deref() {
                    let kind = match c {
                        "h265" | "hevc" => VideoCodecKind::H265,
                        _ => VideoCodecKind::H264,
                    };
                    *preferred_codec.write() = kind;
                }
                if let Some(q) = quality.as_deref() {
                    let (br, fps) = match q {
                        "ultra" => (14_000, 60),
                        "balanced" => (6_000, 30),
                        "low_latency" => (3_500, 45),
                        _ => (8_000, 60), // auto
                    };
                    target_bitrate_kbps.store(br, Ordering::Relaxed);
                    preset_fps.store(fps, Ordering::Relaxed);
                }
                if let Some(cap) = req_max_fps {
                    user_fps_cap.store(cap.clamp(5, 60), Ordering::Relaxed);
                }
                force_keyframe.store(true, Ordering::Relaxed);
            }
            WebClientControl::SetMaxFps { max_fps } => {
                user_fps_cap.store(
                    max_fps.map_or(0, |cap| cap.clamp(5, 60)),
                    Ordering::Relaxed,
                );
                force_keyframe.store(true, Ordering::Relaxed);
            }
            WebClientControl::ViewportUpdate {
                physical_width,
                physical_height,
                ..
            } => {
                if physical_width >= 320 && physical_height >= 240 {
                    *viewport_dims.write() = (physical_width, physical_height);
                    force_keyframe.store(true, Ordering::Relaxed);
                }
            }
            WebClientControl::RequestKeyframe => {
                force_keyframe.store(true, Ordering::Relaxed);
            }
            WebClientControl::MouseMove { display_id, nx, ny } => {
                if let Some(inj) = injector.as_mut() {
                    let d = displays_shared.read();
                    let _ = inj.inject(&InputEvent::MouseMove { display_id, nx, ny }, &d);
                }
            }
            WebClientControl::MouseButton {
                display_id,
                nx,
                ny,
                button,
                pressed,
            } => {
                if let Some(inj) = injector.as_mut()
                    && let Some(btn) = parse_mouse_button(&button)
                {
                    let d = displays_shared.read();
                    let _ = inj.inject(
                        &InputEvent::MouseButton {
                            display_id,
                            nx,
                            ny,
                            button: btn,
                            pressed,
                        },
                        &d,
                    );
                }
            }
            WebClientControl::MouseWheel { dx, dy } => {
                if let Some(inj) = injector.as_mut() {
                    let d = displays_shared.read();
                    let _ = inj.inject(&InputEvent::MouseWheel { dx, dy }, &d);
                }
            }
            WebClientControl::SmoothScroll {
                display_id,
                nx,
                ny,
                dx,
                dy,
                unit,
                phase,
                momentum_phase,
            } => {
                if let Some(inj) = injector.as_mut() {
                    let d = displays_shared.read();
                    let _ = inj.inject(
                        &InputEvent::SmoothScroll {
                            display_id,
                            nx,
                            ny,
                            dx,
                            dy,
                            unit: parse_scroll_unit(unit.as_deref()),
                            phase: parse_gesture_phase(phase.as_deref()),
                            momentum_phase: parse_gesture_phase(momentum_phase.as_deref()),
                        },
                        &d,
                    );
                }
            }
            WebClientControl::PinchGesture {
                display_id,
                nx,
                ny,
                delta,
                phase,
            } => {
                if let Some(inj) = injector.as_mut() {
                    let d = displays_shared.read();
                    let _ = inj.inject(
                        &InputEvent::PinchGesture {
                            display_id,
                            nx,
                            ny,
                            delta,
                            phase: parse_gesture_phase(phase.as_deref()),
                        },
                        &d,
                    );
                }
            }
            WebClientControl::SmartMagnify {
                display_id,
                nx,
                ny,
            } => {
                if let Some(inj) = injector.as_mut() {
                    let d = displays_shared.read();
                    let _ = inj.inject(
                        &InputEvent::SmartMagnify {
                            display_id,
                            nx,
                            ny,
                        },
                        &d,
                    );
                }
            }
            WebClientControl::NavigateGesture {
                display_id,
                nx,
                ny,
                direction,
            } => {
                if let Some(inj) = injector.as_mut()
                    && let Some(dir) = parse_navigation_gesture(&direction)
                {
                    let d = displays_shared.read();
                    let _ = inj.inject(
                        &InputEvent::NavigateGesture {
                            display_id,
                            nx,
                            ny,
                            direction: dir,
                        },
                        &d,
                    );
                }
            }
            WebClientControl::Key {
                code,
                pressed,
                mode,
            } => {
                if let Some(inj) = injector.as_mut()
                    && let Some(key) = parse_w3c_code(&code)
                {
                    let key_mode = match mode.as_deref() {
                        Some("raw") => KeyMapMode::Raw,
                        _ => KeyMapMode::SmartCrossOs,
                    };
                    let d = displays_shared.read();
                    let _ = inj.inject(
                        &InputEvent::Key {
                            key,
                            pressed,
                            mode: key_mode,
                        },
                        &d,
                    );
                }
            }
            WebClientControl::TextInput { text } => {
                if let Some(inj) = injector.as_mut() {
                    let d = displays_shared.read();
                    let _ = inj.inject(&InputEvent::TextInput { text }, &d);
                }
            }
            WebClientControl::SpecialCombo { combo } => {
                if let Some(inj) = injector.as_mut()
                    && let Some(c) = parse_special_combo(&combo)
                {
                    let d = displays_shared.read();
                    let _ = inj.inject(&InputEvent::SpecialCombo(c), &d);
                }
            }
            WebClientControl::ReleaseAll => {
                if let Some(inj) = injector.as_mut() {
                    inj.release_all();
                }
            }
            WebClientControl::ClipboardText { text } => {
                let mut guard = clipboard.lock();
                if let Some(b) = guard.as_mut() {
                    let payload = ClipboardPayload::Text(text);
                    let hash = entangle_input::clipboard_hash(&payload);
                    let _ = b.apply_remote(hash, &payload);
                }
            }
            WebClientControl::AnnotationUpsert {
                id,
                display_id,
                shape,
                color_rgba,
                stroke_width,
                in_progress,
                hold_ms,
                fade_ms,
            } => {
                if state.config.read().allow_screen_annotation {
                    let cmd = AnnotationCommand::Upsert(AnnotationStroke {
                        id,
                        display_id,
                        shape: shape.into(),
                        color_rgba,
                        stroke_width,
                        in_progress,
                        hold_ms,
                        fade_ms,
                    });
                    if let Some(clean) = cmd.sanitized() {
                        let current_displays = displays_shared.read().clone();
                        let _ = events_tx.send(HostEvent::ScreenAnnotationReceived {
                            session_id,
                            command: clean,
                            displays: current_displays,
                        });
                    }
                }
            }
            WebClientControl::AnnotationErase { stroke_ids } => {
                if state.config.read().allow_screen_annotation
                    && let Some(clean) = (AnnotationCommand::Erase { stroke_ids }).sanitized()
                {
                    let current_displays = displays_shared.read().clone();
                    let _ = events_tx.send(HostEvent::ScreenAnnotationReceived {
                        session_id,
                        command: clean,
                        displays: current_displays,
                    });
                }
            }
            WebClientControl::AnnotationClear { display_id } => {
                if state.config.read().allow_screen_annotation {
                    let current_displays = displays_shared.read().clone();
                    let _ = events_tx.send(HostEvent::ScreenAnnotationReceived {
                        session_id,
                        command: AnnotationCommand::Clear { display_id },
                        displays: current_displays,
                    });
                }
            }
            WebClientControl::Ping { seq, sent_at_ms } => {
                if let Ok(plain) = encode_control_plain(&WebHostControl::Pong { seq, sent_at_ms }) {
                    let _ = ctrl_out_tx.try_send(plain);
                }
            }
            WebClientControl::Disconnect { reason } => {
                if !reason.is_empty() {
                    disconnect_reason = reason;
                }
                break;
            }
            WebClientControl::AuthProof { .. } => {}
        }
    }

    // Cleanup
    if let Some(reason) = kick_reason.lock().clone() {
        disconnect_reason = reason;
    }
    running.store(false, Ordering::Relaxed);
    shutdown_notify.notify_waiters();
    if let Some(inj) = injector.as_mut() {
        inj.release_all();
    }
    let _ = tokio::time::timeout(Duration::from_millis(400), video_task).await;
    virtual_display_slot.lock().take();
    clipboard_task.abort();
    cursor_task.abort();
    let _ = tokio::time::timeout(Duration::from_millis(150), writer_task).await;

    let was_active = {
        let mut active = state.active_session.write();
        if active
            .as_ref()
            .is_some_and(|(info, _)| info.session_id == session_id)
        {
            *active = None;
            true
        } else {
            false
        }
    };
    let should_auto_lock =
        was_active && enable_native_input && state.config.read().auto_lock_on_disconnect;
    record_audit_event(
        &state,
        &events_tx,
        AuditEventKind::SessionEnded {
            session_id,
            device_id: audit_device_id,
            device_name: web_display_name,
            route: "Web".into(),
            duration_secs: session_started_at.elapsed().as_secs(),
            reason: disconnect_reason.clone(),
            auto_locked: should_auto_lock,
        },
    );
    let _ = events_tx.send(HostEvent::ControllerDisconnected {
        session_id,
        reason: disconnect_reason,
    });
    if should_auto_lock {
        tokio::task::spawn_blocking(|| {
            if let Err(e) = lock_host_screen() {
                tracing::warn!("auto-lock screen after Web disconnect failed: {e}");
            }
        });
    }
    let _ = NativeScreenCapturer::new; // keep import clean on non-test builds
    let _ = QualityPreset::Auto;

    Ok(())
}

struct WebTxCipher {
    key: LessSafeKey,
    iv_prefix: [u8; 4],
    seq: u64,
}

impl WebTxCipher {
    fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CoreError> {
        let seq = self.seq;
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| CoreError::AuthRejected("sequence overflow".into()))?;
        let mut header = [0u8; 9];
        header[0] = FRAME_ENCRYPTED;
        header[1..9].copy_from_slice(&seq.to_be_bytes());
        let nonce = make_gcm_nonce(&self.iv_prefix, seq);
        let mut out = Vec::with_capacity(9 + plaintext.len() + AES_256_GCM.tag_len());
        out.extend_from_slice(&header);
        out.extend_from_slice(plaintext);
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce, Aad::from(&header), &mut out[9..])
            .map_err(|_| CoreError::AuthRejected("seal failed".into()))?;
        out.extend_from_slice(tag.as_ref());
        Ok(out)
    }
}

struct WebRxCipher {
    key: LessSafeKey,
    iv_prefix: [u8; 4],
    min_seq: u64,
}

impl WebRxCipher {
    fn open(&mut self, frame: &[u8]) -> Result<Vec<u8>, CoreError> {
        if frame.len() < 9 + AES_256_GCM.tag_len() || frame[0] != FRAME_ENCRYPTED {
            return Err(CoreError::AuthRejected("invalid encrypted frame".into()));
        }
        let mut seq_bytes = [0u8; 8];
        seq_bytes.copy_from_slice(&frame[1..9]);
        let seq = u64::from_be_bytes(seq_bytes);
        if seq < self.min_seq {
            return Err(CoreError::AuthRejected("replayed frame".into()));
        }
        let header = &frame[0..9];
        let nonce = make_gcm_nonce(&self.iv_prefix, seq);
        let mut buf = frame[9..].to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(header), &mut buf)
            .map_err(|_| CoreError::AuthRejected("decrypt failed".into()))?;
        let n = plain.len();
        buf.truncate(n);
        self.min_seq = seq.saturating_add(1);
        Ok(buf)
    }
}

fn encode_control_plain(msg: &WebHostControl) -> Result<Vec<u8>, CoreError> {
    let mut out = vec![INNER_CONTROL];
    let json = serde_json::to_vec(msg)
        .map_err(|e| CoreError::AuthRejected(format!("json encode: {e}")))?;
    out.extend_from_slice(&json);
    Ok(out)
}

async fn send_encrypted_control<S>(
    ws_sink: &mut S,
    crypto: &mut WebSessionCrypto,
    msg: &WebHostControl,
) -> Result<(), CoreError>
where
    S: Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let plain = encode_control_plain(msg)?;
    let frame = crypto.seal_frame(&plain)?;
    ws_sink
        .send(WsMessage::Binary(Bytes::from(frame)))
        .await
        .map_err(|_| CoreError::SessionClosed)
}

fn cursor_shape_str(shape: CursorShape) -> &'static str {
    match shape {
        CursorShape::Arrow => "default",
        CursorShape::IBeam => "text",
        CursorShape::Pointer => "pointer",
        CursorShape::Crosshair => "crosshair",
        CursorShape::ResizeEw => "ew-resize",
        CursorShape::ResizeNs => "ns-resize",
        CursorShape::ResizeNwSe => "nwse-resize",
        CursorShape::ResizeNeSw => "nesw-resize",
        CursorShape::Grab => "grab",
        CursorShape::Grabbing => "grabbing",
        CursorShape::Hidden => "none",
    }
}

fn parse_mouse_button(s: &str) -> Option<MouseButton> {
    match s {
        "left" => Some(MouseButton::Left),
        "right" => Some(MouseButton::Right),
        "middle" => Some(MouseButton::Middle),
        "back" => Some(MouseButton::Back),
        "forward" => Some(MouseButton::Forward),
        _ => None,
    }
}

fn parse_scroll_unit(s: Option<&str>) -> ScrollUnit {
    match s {
        Some("line") => ScrollUnit::Line,
        _ => ScrollUnit::Pixel,
    }
}

fn parse_gesture_phase(s: Option<&str>) -> GesturePhase {
    match s {
        Some("may_begin") => GesturePhase::MayBegin,
        Some("began") => GesturePhase::Began,
        Some("changed") => GesturePhase::Changed,
        Some("ended") => GesturePhase::Ended,
        Some("cancelled") => GesturePhase::Cancelled,
        _ => GesturePhase::None,
    }
}

fn parse_navigation_gesture(s: &str) -> Option<NavigationGesture> {
    match s {
        "back" => Some(NavigationGesture::Back),
        "forward" => Some(NavigationGesture::Forward),
        _ => None,
    }
}

fn parse_special_combo(s: &str) -> Option<SpecialCombo> {
    match s {
        "ctrl_alt_del" => Some(SpecialCombo::CtrlAltDelete),
        "lock_screen" => Some(SpecialCombo::LockScreen),
        "spotlight_or_start" => Some(SpecialCombo::SpotlightOrStart),
        "task_switch" => Some(SpecialCombo::TaskSwitch),
        _ => None,
    }
}

/// Map standard W3C `KeyboardEvent.code` strings directly to `CanonicalKey`.
pub fn parse_w3c_code(code: &str) -> Option<CanonicalKey> {
    use CanonicalKey::*;
    Some(match code {
        "KeyA" => KeyA,
        "KeyB" => KeyB,
        "KeyC" => KeyC,
        "KeyD" => KeyD,
        "KeyE" => KeyE,
        "KeyF" => KeyF,
        "KeyG" => KeyG,
        "KeyH" => KeyH,
        "KeyI" => KeyI,
        "KeyJ" => KeyJ,
        "KeyK" => KeyK,
        "KeyL" => KeyL,
        "KeyM" => KeyM,
        "KeyN" => KeyN,
        "KeyO" => KeyO,
        "KeyP" => KeyP,
        "KeyQ" => KeyQ,
        "KeyR" => KeyR,
        "KeyS" => KeyS,
        "KeyT" => KeyT,
        "KeyU" => KeyU,
        "KeyV" => KeyV,
        "KeyW" => KeyW,
        "KeyX" => KeyX,
        "KeyY" => KeyY,
        "KeyZ" => KeyZ,
        "Digit0" => Digit0,
        "Digit1" => Digit1,
        "Digit2" => Digit2,
        "Digit3" => Digit3,
        "Digit4" => Digit4,
        "Digit5" => Digit5,
        "Digit6" => Digit6,
        "Digit7" => Digit7,
        "Digit8" => Digit8,
        "Digit9" => Digit9,
        "F1" => F1,
        "F2" => F2,
        "F3" => F3,
        "F4" => F4,
        "F5" => F5,
        "F6" => F6,
        "F7" => F7,
        "F8" => F8,
        "F9" => F9,
        "F10" => F10,
        "F11" => F11,
        "F12" => F12,
        "Escape" => Escape,
        "Tab" => Tab,
        "CapsLock" => CapsLock,
        "Space" => Space,
        "Enter" | "NumpadEnter" => Enter,
        "Backspace" => Backspace,
        "Delete" => Delete,
        "Insert" => Insert,
        "Home" => Home,
        "End" => End,
        "PageUp" => PageUp,
        "PageDown" => PageDown,
        "ArrowUp" => ArrowUp,
        "ArrowDown" => ArrowDown,
        "ArrowLeft" => ArrowLeft,
        "ArrowRight" => ArrowRight,
        "Minus" => Minus,
        "Equal" => Equal,
        "BracketLeft" => BracketLeft,
        "BracketRight" => BracketRight,
        "Backslash" => Backslash,
        "Semicolon" => Semicolon,
        "Quote" => Quote,
        "Backquote" => Backquote,
        "Comma" => Comma,
        "Period" => Period,
        "Slash" => Slash,
        "ShiftLeft" => ShiftLeft,
        "ShiftRight" => ShiftRight,
        "ControlLeft" => ControlLeft,
        "ControlRight" => ControlRight,
        "AltLeft" => AltLeft,
        "AltRight" => AltRight,
        "MetaLeft" | "OSLeft" => MetaLeft,
        "MetaRight" | "OSRight" => MetaRight,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use entangle_identity::{ConfigStore, DeviceIdentity};
    use entangle_media::MockScreenCapturer;
    use tokio::net::TcpListener;

    #[test]
    fn web_e2ee_crypto_and_pbkdf2_pin_roundtrip_and_replay_protection() {
        let rng = SystemRandom::new();
        let client_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let client_pub = client_priv.compute_public_key().unwrap().as_ref().to_vec();
        let host_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let host_pub = host_priv.compute_public_key().unwrap().as_ref().to_vec();

        let client_nonce = [0x12u8; 32];
        let salt = [0x34u8; 32];
        let transcript = compute_web_transcript(&client_pub, &host_pub, &client_nonce, &salt);

        let c_shared = agreement::agree_ephemeral(
            client_priv,
            &UnparsedPublicKey::new(&ECDH_P256, &host_pub),
            |s| s.to_vec(),
        )
        .unwrap();
        let h_shared = agreement::agree_ephemeral(
            host_priv,
            &UnparsedPublicKey::new(&ECDH_P256, &client_pub),
            |s| s.to_vec(),
        )
        .unwrap();
        assert_eq!(c_shared, h_shared);

        let mut client_crypto =
            WebSessionCrypto::derive(&c_shared, &salt, &transcript, false).unwrap();
        let mut host_crypto =
            WebSessionCrypto::derive(&h_shared, &salt, &transcript, true).unwrap();
        assert_eq!(client_crypto.auth_exporter, host_crypto.auth_exporter);

        // Channel-bound PBKDF2 PIN proof
        let proof = compute_web_pin_proof("482910", &salt, &client_crypto.auth_exporter);
        assert!(verify_web_pin_proof(
            "482910",
            &salt,
            &host_crypto.auth_exporter,
            &proof
        ));
        assert!(!verify_web_pin_proof(
            "000000",
            &salt,
            &host_crypto.auth_exporter,
            &proof
        ));

        // Bidirectional AES-256-GCM framing & strict replay protection
        let f1 = client_crypto.seal_frame(b"hello host").unwrap();
        assert_eq!(host_crypto.open_frame(&f1).unwrap(), b"hello host");
        assert!(host_crypto.open_frame(&f1).is_err(), "replayed frame must be rejected");

        let f2 = host_crypto.seal_frame(b"hello web").unwrap();
        assert_eq!(client_crypto.open_frame(&f2).unwrap(), b"hello web");
    }

    #[test]
    fn video_chunk_encoder_splits_large_keyframes_under_limit() {
        let big = vec![0xABu8; MAX_WEB_VIDEO_CHUNK_BYTES * 2 + 123];
        let chunks =
            encode_web_video_chunks(7, VideoCodecKind::H264, true, 42, 9999, 1920, 1080, &big);
        assert_eq!(chunks.len(), 3);
        let mut reassembled = Vec::new();
        for (i, ch) in chunks.iter().enumerate() {
            assert_eq!(ch[0], INNER_VIDEO_CHUNK);
            let idx = u16::from_be_bytes([ch[23], ch[24]]) as usize;
            let cnt = u16::from_be_bytes([ch[25], ch[26]]) as usize;
            assert_eq!(idx, i);
            assert_eq!(cnt, 3);
            reassembled.extend_from_slice(&ch[1 + VIDEO_CHUNK_HEADER_LEN..]);
        }
        assert_eq!(reassembled, big);
    }

    #[tokio::test]
    async fn end_to_end_web_bridge_handshake_auth_video_and_ping() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        cfg.require_manual_approval = false;
        cfg.clipboard_sync_enabled = false;
        let host_ident = cfg.identity().unwrap();

        let audit_log = store.audit_log_store();
        let state = Arc::new(SharedHostState {
            config: RwLock::new(cfg),
            store,
            current_pin: RwLock::new("654321".into()),
            host_enabled: AtomicBool::new(true),
            active_session: RwLock::new(None),
            pending_approvals: RwLock::new(std::collections::HashMap::new()),
            auth_limiter: crate::auth_guard::AuthRateLimiter::new(),
            audit_log,
            next_id: AtomicU32::new(1),
            next_chat_id: std::sync::atomic::AtomicU64::new(1),
        });
        let (events_tx, mut events_rx) = broadcast::channel(32);
        let capturer: Arc<dyn ScreenCapturer> = Arc::new(MockScreenCapturer::new(320, 240));
        let state_for_check = state.clone();

        // Spin up local TCP WebSocket pair representing the Cloudflare RelayRoomDO tunnel
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let host_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            serve_web_ws_stream(ws, "ENT-900-000-001".into(), state, events_tx, capturer, false)
                .await
                .unwrap();
        });

        let (mut client_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
            .await
            .unwrap();

        // 1. Send ClientHello
        let rng = SystemRandom::new();
        let c_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let c_pub = c_priv.compute_public_key().unwrap().as_ref().to_vec();
        let c_nonce = [0x5Au8; 32];
        let mut ch = vec![FRAME_CLIENT_HELLO];
        ch.extend_from_slice(
            &serde_json::to_vec(&WebClientHello {
                protocol: WEB_PROTOCOL_VERSION,
                client_ecdh_pub: B64.encode(&c_pub),
                client_nonce: B64.encode(c_nonce),
                device_name: "Test Browser".into(),
                os: "macos".into(),
            })
            .unwrap(),
        );
        client_ws.send(WsMessage::Binary(Bytes::from(ch))).await.unwrap();

        // 2. Receive ServerHello & verify host Ed25519 signature
        let sh_bytes = match client_ws.next().await.unwrap().unwrap() {
            WsMessage::Binary(b) => b,
            other => panic!("expected binary ServerHello, got {other:?}"),
        };
        assert_eq!(sh_bytes[0], FRAME_SERVER_HELLO);
        let sh: WebServerHello = serde_json::from_slice(&sh_bytes[1..]).unwrap();
        assert_eq!(sh.host_device_id, host_ident.device_id().as_str());

        let h_ecdh_pub = B64.decode(&sh.host_ecdh_pub).unwrap();
        let salt: [u8; 32] = B64.decode(&sh.salt).unwrap().try_into().unwrap();
        let h_ed_pub: [u8; 32] = B64.decode(&sh.host_ed25519_pub).unwrap().try_into().unwrap();
        let sig = B64.decode(&sh.signature).unwrap();
        let transcript = compute_web_transcript(&c_pub, &h_ecdh_pub, &c_nonce, &salt);
        DeviceIdentity::verify(&h_ed_pub, &transcript, &sig).unwrap();

        let shared = agreement::agree_ephemeral(
            c_priv,
            &UnparsedPublicKey::new(&ECDH_P256, &h_ecdh_pub),
            |s| s.to_vec(),
        )
        .unwrap();
        let mut c_crypto = WebSessionCrypto::derive(&shared, &salt, &transcript, false).unwrap();

        // 3. Send encrypted AuthProof
        let proof = compute_web_pin_proof("654321", &salt, &c_crypto.auth_exporter);
        let mut proof_plain = vec![INNER_CONTROL];
        proof_plain.extend_from_slice(
            &serde_json::to_vec(&WebClientControl::AuthProof {
                pin_proof: B64.encode(proof),
            })
            .unwrap(),
        );
        let enc_proof = c_crypto.seal_frame(&proof_plain).unwrap();
        client_ws
            .send(WsMessage::Binary(Bytes::from(enc_proof)))
            .await
            .unwrap();

        // 4. Expect encrypted AuthResult(accepted=true) + at least one H.264 video chunk + Pong
        let mut got_auth = false;
        let mut got_video = false;
        let mut got_pong = false;

        let ping_plain = {
            let mut p = vec![INNER_CONTROL];
            p.extend_from_slice(
                &serde_json::to_vec(&WebClientControl::Ping {
                    seq: 7,
                    sent_at_ms: 12345,
                })
                .unwrap(),
            );
            p
        };

        tokio::time::timeout(Duration::from_secs(6), async {
            while !(got_auth && got_video && got_pong) {
                let b = match client_ws.next().await {
                    Some(Ok(WsMessage::Binary(b))) => b,
                    Some(Ok(WsMessage::Text(_))) => continue,
                    _ => break,
                };
                let plain = c_crypto.open_frame(&b).unwrap();
                match plain[0] {
                    INNER_CONTROL => {
                        let msg: WebHostControl = serde_json::from_slice(&plain[1..]).unwrap();
                        match msg {
                            WebHostControl::AuthResult {
                                accepted, displays, ..
                            } => {
                                assert!(accepted);
                                assert_eq!(displays.len(), 2);
                                got_auth = true;
                                let enc_ping = c_crypto.seal_frame(&ping_plain).unwrap();
                                client_ws
                                    .send(WsMessage::Binary(Bytes::from(enc_ping)))
                                    .await
                                    .unwrap();
                            }
                            WebHostControl::Pong { seq, sent_at_ms } => {
                                assert_eq!(seq, 7);
                                assert_eq!(sent_at_ms, 12345);
                                got_pong = true;
                            }
                            _ => {}
                        }
                    }
                    INNER_VIDEO_CHUNK => {
                        got_video = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("web session must complete auth, ping, and receive H.264 video");

        assert!(got_auth && got_video && got_pong);

        // 5. Verify encrypted Web screen annotation upsert + clear forward HostEvent::ScreenAnnotationReceived
        let mut annot_plain = vec![INNER_CONTROL];
        annot_plain.extend_from_slice(
            br#"{"type":"annotation_upsert","id":99,"display_id":1,"shape":{"kind":"ellipse","start":{"x":0.2,"y":0.3},"end":{"x":0.7,"y":0.8}},"color_rgba":[239,68,68,255],"in_progress":false}"#,
        );
        let enc_annot = c_crypto.seal_frame(&annot_plain).unwrap();
        client_ws
            .send(WsMessage::Binary(Bytes::from(enc_annot)))
            .await
            .unwrap();

        let got_upsert = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(HostEvent::ScreenAnnotationReceived { command, displays, .. }) =
                    events_rx.recv().await
                {
                    assert_eq!(displays.len(), 2);
                    break command;
                }
            }
        })
        .await
        .expect("host should receive web screen annotation upsert");
        assert!(matches!(
            got_upsert,
            AnnotationCommand::Upsert(ref s)
                if s.id == 99 && s.display_id == 1 && !s.in_progress && s.hold_ms == 0
        ));

        let mut erase_plain = vec![INNER_CONTROL];
        erase_plain.extend_from_slice(br#"{"type":"annotation_erase","stroke_ids":[99]}"#);
        let enc_erase = c_crypto.seal_frame(&erase_plain).unwrap();
        client_ws
            .send(WsMessage::Binary(Bytes::from(enc_erase)))
            .await
            .unwrap();

        let got_erase = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(HostEvent::ScreenAnnotationReceived { command, .. }) =
                    events_rx.recv().await
                {
                    break command;
                }
            }
        })
        .await
        .expect("host should receive web screen annotation erase");
        assert_eq!(
            got_erase,
            AnnotationCommand::Erase {
                stroke_ids: vec![99]
            }
        );

        let mut clear_plain = vec![INNER_CONTROL];
        clear_plain.extend_from_slice(br#"{"type":"annotation_clear","display_id":null}"#);
        let enc_clear = c_crypto.seal_frame(&clear_plain).unwrap();
        client_ws
            .send(WsMessage::Binary(Bytes::from(enc_clear)))
            .await
            .unwrap();

        let got_clear = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(HostEvent::ScreenAnnotationReceived { command, .. }) =
                    events_rx.recv().await
                {
                    break command;
                }
            }
        })
        .await
        .expect("host should receive web screen annotation clear");
        assert_eq!(got_clear, AnnotationCommand::Clear { display_id: None });

        // 6. Disabling allow_screen_annotation blocks forwarding on Host
        state_for_check.config.write().allow_screen_annotation = false;
        let enc_blocked = c_crypto.seal_frame(&annot_plain).unwrap();
        client_ws
            .send(WsMessage::Binary(Bytes::from(enc_blocked)))
            .await
            .unwrap();
        let blocked_res = tokio::time::timeout(Duration::from_millis(180), async {
            loop {
                if let Ok(HostEvent::ScreenAnnotationReceived { .. }) = events_rx.recv().await {
                    return true;
                }
            }
        })
        .await;
        assert!(blocked_res.is_err(), "disabled allow_screen_annotation must block forwarding");

        // Clean disconnect
        let mut disc = vec![INNER_CONTROL];
        disc.extend_from_slice(
            &serde_json::to_vec(&WebClientControl::Disconnect {
                reason: "done".into(),
            })
            .unwrap(),
        );
        let enc_disc = c_crypto.seal_frame(&disc).unwrap();
        let _ = client_ws.send(WsMessage::Binary(Bytes::from(enc_disc))).await;
        let _ = client_ws.close(None).await;
        drop(client_ws);
        tokio::time::timeout(Duration::from_secs(5), host_task)
            .await
            .expect("host_task should exit promptly after Disconnect")
            .unwrap();
    }

    #[test]
    fn web_client_control_parses_gesture_and_smooth_scroll_messages() {
        let smooth: WebClientControl = serde_json::from_str(
            r#"{"type":"smooth_scroll","display_id":1,"nx":0.4,"ny":0.6,"dx":2.5,"dy":-18.0,"unit":"pixel","phase":"changed"}"#,
        )
        .unwrap();
        assert!(matches!(
            smooth,
            WebClientControl::SmoothScroll {
                display_id: 1,
                unit: Some(ref u),
                phase: Some(ref p),
                ..
            } if u == "pixel" && p == "changed"
        ));
        assert_eq!(parse_scroll_unit(Some("line")), ScrollUnit::Line);
        assert_eq!(parse_scroll_unit(None), ScrollUnit::Pixel);
        assert_eq!(parse_gesture_phase(Some("ended")), GesturePhase::Ended);

        let pinch: WebClientControl = serde_json::from_str(
            r#"{"type":"pinch_gesture","display_id":1,"nx":0.5,"ny":0.5,"delta":0.12,"phase":"changed"}"#,
        )
        .unwrap();
        assert!(matches!(pinch, WebClientControl::PinchGesture { .. }));

        let nav: WebClientControl = serde_json::from_str(
            r#"{"type":"navigate_gesture","display_id":1,"nx":0.5,"ny":0.5,"direction":"forward"}"#,
        )
        .unwrap();
        assert!(matches!(
            nav,
            WebClientControl::NavigateGesture { ref direction, .. }
                if parse_navigation_gesture(direction) == Some(NavigationGesture::Forward)
        ));

        let set_fps: WebClientControl =
            serde_json::from_str(r#"{"type":"set_max_fps","max_fps":15}"#).unwrap();
        assert!(matches!(
            set_fps,
            WebClientControl::SetMaxFps { max_fps: Some(15) }
        ));
        let auto_fps: WebClientControl =
            serde_json::from_str(r#"{"type":"set_max_fps","max_fps":null}"#).unwrap();
        assert!(matches!(
            auto_fps,
            WebClientControl::SetMaxFps { max_fps: None }
        ));

        let annot_arrow: WebClientControl = serde_json::from_str(
            r#"{"type":"annotation_upsert","id":5,"display_id":2,"shape":{"kind":"arrow","start":{"x":0.1,"y":0.2},"end":{"x":0.8,"y":0.9}},"color_rgba":[56,189,248,255],"in_progress":true}"#,
        )
        .unwrap();
        assert!(matches!(
            annot_arrow,
            WebClientControl::AnnotationUpsert {
                id: 5,
                display_id: 2,
                shape: WebAnnotationShape::Arrow { .. },
                in_progress: true,
                hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
                fade_ms: DEFAULT_ANNOTATION_FADE_MS,
                ..
            }
        ));

        let annot_freehand: WebClientControl = serde_json::from_str(
            r#"{"type":"annotation_upsert","id":6,"display_id":1,"shape":{"kind":"freehand","points":[{"x":0.1,"y":0.1},{"x":0.2,"y":0.2}]},"color_rgba":[34,197,94,255]}"#,
        )
        .unwrap();
        assert!(matches!(
            annot_freehand,
            WebClientControl::AnnotationUpsert {
                id: 6,
                shape: WebAnnotationShape::Freehand { ref points },
                in_progress: false,
                ..
            } if points.len() == 2
        ));

        let annot_erase: WebClientControl =
            serde_json::from_str(r#"{"type":"annotation_erase","stroke_ids":[5,6]}"#).unwrap();
        assert!(matches!(
            annot_erase,
            WebClientControl::AnnotationErase { ref stroke_ids } if stroke_ids == &[5, 6]
        ));

        let annot_clear_all: WebClientControl =
            serde_json::from_str(r#"{"type":"annotation_clear"}"#).unwrap();
        assert!(matches!(
            annot_clear_all,
            WebClientControl::AnnotationClear { display_id: None }
        ));
    }
}
