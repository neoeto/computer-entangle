//! Built-in LAN Direct HTTPS/WSS Web Client server.
//!
//! Lets any browser on the same LAN (laptop, tablet, phone) connect directly to this Host at
//! `https://<LAN_IP>:<port>` without deploying Cloudflare Workers or sending traffic over the
//! public internet:
//! - Generates an ECDSA P-256 self-signed TLS cert carrying `localhost`, `127.0.0.1`, and all
//!   local LAN IPv4 addresses so browsers enable Secure Context APIs (`Web Crypto` & `WebCodecs`).
//! - Serves the embedded `web-client/dist` static SPA assets directly from memory.
//! - Exposes `GET /api/lan-info` so the Web Client automatically detects LAN Direct mode.
//! - Upgrades `GET /lan-ws` directly into `crate::web_bridge::serve_web_ws_stream` (same ECDH
//!   P-256 + Ed25519 signature + HKDF-SHA-256 + AES-256-GCM + PBKDF2 PIN auth + WebCodecs video).
//! - Automatically redirects plain HTTP requests from LAN IPs (`http://<LAN_IP>:<port>`) to
//!   `https://<LAN_IP>:<port>` while allowing plain HTTP on `127.0.0.1` loopback for easy testing.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use entangle_identity::build_lan_https_tls_config;
use entangle_media::ScreenCapturer;
use entangle_proto::OsKind;
use entangle_transport::local_lan_ipv4_addrs;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast};
use tokio_rustls::TlsAcceptor;

use crate::host::{HostEvent, SharedHostState};

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

#[derive(Debug, Serialize)]
struct LanInfoResponse {
    mode: &'static str,
    device_id: String,
    device_name: String,
    os: &'static str,
    host_enabled: bool,
}

/// Handle controlling the Host's built-in LAN HTTPS/WSS Web server.
pub(crate) struct LanWebServerHandle {
    local_port: u16,
    running: Arc<AtomicBool>,
    shutdown: Arc<Notify>,
}

impl LanWebServerHandle {
    /// Bind and spawn the LAN Direct HTTPS/WSS server on `0.0.0.0:<preferred_port>`
    /// (falling back to an OS-assigned port if `preferred_port` is already occupied).
    pub(crate) fn start(
        preferred_port: u16,
        state: Arc<SharedHostState>,
        events_tx: broadcast::Sender<HostEvent>,
        capturer: Arc<dyn ScreenCapturer>,
        enable_native_input: bool,
    ) -> io::Result<Self> {
        let std_listener = bind_tcp_with_fallback(preferred_port)?;
        std_listener.set_nonblocking(true)?;
        let local_port = std_listener.local_addr()?.port();
        let listener = TcpListener::from_std(std_listener)?;

        let device_name = state.config.read().device_name.clone();
        let lan_ips = local_lan_ipv4_addrs();
        let tls_cfg = build_lan_https_tls_config(&device_name, &lan_ips)
            .map_err(|e| io::Error::other(e.to_string()))?;
        let tls_acceptor = TlsAcceptor::from(tls_cfg);

        let running = Arc::new(AtomicBool::new(true));
        let shutdown = Arc::new(Notify::new());

        let loop_running = running.clone();
        let loop_shutdown = shutdown.clone();
        tokio::spawn(async move {
            tracing::info!(
                port = local_port,
                "LAN direct Web Client HTTPS/WSS server listening"
            );
            while loop_running.load(Ordering::Relaxed) {
                let accepted = tokio::select! {
                    biased;
                    _ = loop_shutdown.notified() => break,
                    res = listener.accept() => res,
                };
                let Ok((stream, peer_addr)) = accepted else {
                    continue;
                };
                let acceptor = tls_acceptor.clone();
                let st = state.clone();
                let ev = events_tx.clone();
                let cap = capturer.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_tcp_connection(
                        stream,
                        peer_addr,
                        local_port,
                        acceptor,
                        st,
                        ev,
                        cap,
                        enable_native_input,
                    )
                    .await
                    {
                        tracing::debug!(%peer_addr, "lan web connection ended: {e}");
                    }
                });
            }
            tracing::info!(port = local_port, "LAN direct Web Client server stopped");
        });

        Ok(Self {
            local_port,
            running,
            shutdown,
        })
    }

    pub(crate) fn local_port(&self) -> u16 {
        self.local_port
    }

    pub(crate) fn access_urls(&self) -> Vec<String> {
        let mut urls: Vec<String> = local_lan_ipv4_addrs()
            .into_iter()
            .map(|ip| format!("https://{ip}:{}", self.local_port))
            .collect();
        if urls.is_empty() {
            urls.push(format!("https://127.0.0.1:{}", self.local_port));
        }
        urls
    }

    pub(crate) fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
        self.shutdown.notify_waiters();
    }
}

impl Drop for LanWebServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bind_tcp_with_fallback(preferred_port: u16) -> io::Result<std::net::TcpListener> {
    let primary = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), preferred_port);
    match std::net::TcpListener::bind(primary) {
        Ok(l) => Ok(l),
        Err(_) if preferred_port != 0 => {
            std::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        }
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_tcp_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    local_port: u16,
    tls_acceptor: TlsAcceptor,
    state: Arc<SharedHostState>,
    events_tx: broadcast::Sender<HostEvent>,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
) -> io::Result<()> {
    let _ = stream.set_nodelay(true);

    // Peek the first byte to auto-detect TLS ClientHello (0x16) vs plain HTTP
    let mut peek_buf = [0u8; 1];
    let n = tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut peek_buf))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connection peek timed out"))??;
    if n == 0 {
        return Ok(());
    }

    if peek_buf[0] == 0x16 {
        let tls_stream = tokio::time::timeout(Duration::from_secs(10), tls_acceptor.accept(stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))??;
        handle_http_or_ws(
            tls_stream,
            peer_addr,
            local_port,
            true,
            state,
            events_tx,
            capturer,
            enable_native_input,
        )
        .await
    } else {
        handle_http_or_ws(
            stream,
            peer_addr,
            local_port,
            false,
            state,
            events_tx,
            capturer,
            enable_native_input,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_http_or_ws<S>(
    mut stream: S,
    peer_addr: SocketAddr,
    local_port: u16,
    is_tls: bool,
    state: Arc<SharedHostState>,
    events_tx: broadcast::Sender<HostEvent>,
    capturer: Arc<dyn ScreenCapturer>,
    enable_native_input: bool,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let raw_req = read_http_head(&mut stream).await?;
    if raw_req.is_empty() {
        return Ok(());
    }

    let head_str = String::from_utf8_lossy(&raw_req);
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/");

    let mut host_header: Option<String> = None;
    let mut is_ws_upgrade = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("host") {
                host_header = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("upgrade")
                && val.eq_ignore_ascii_case("websocket")
            {
                is_ws_upgrade = true;
            }
        }
    }

    // If a non-loopback LAN client arrives over plain HTTP, automatically redirect to HTTPS so
    // browsers get a Secure Context (required for Web Crypto + WebCodecs).
    if !is_tls && !peer_addr.ip().is_loopback() && path != "/health" {
        let host = host_header.unwrap_or_else(|| format!("127.0.0.1:{local_port}"));
        let location = format!("https://{host}{raw_target}");
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(resp.as_bytes()).await?;
        stream.flush().await?;
        return Ok(());
    }

    // Direct LAN WebSocket upgrade -> reuse `web_bridge::serve_web_ws_stream` (full E2EE!)
    if path == "/lan-ws" && is_ws_upgrade {
        if !state.host_enabled.load(Ordering::Relaxed) {
            write_http_response(
                &mut stream,
                "503 Service Unavailable",
                "application/json; charset=utf-8",
                br#"{"error":"host disabled"}"#,
            )
            .await?;
            return Ok(());
        }

        let prefixed = PrefixedStream::new(raw_req, stream);
        let ws_stream = tokio_tungstenite::accept_async(prefixed)
            .await
            .map_err(|e| io::Error::other(format!("websocket upgrade failed: {e}")))?;

        let peer_tag = format!("LAN-WEB-{}", peer_addr.ip());
        if let Err(e) = crate::web_bridge::serve_web_ws_stream(
            ws_stream,
            peer_tag,
            state,
            events_tx,
            capturer,
            enable_native_input,
        )
        .await
        {
            tracing::warn!(%peer_addr, "lan web session ended with error: {e}");
        }
        return Ok(());
    }

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).await?;
        stream.flush().await?;
        return Ok(());
    }

    if method != "GET" && method != "HEAD" {
        write_http_response(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"Method Not Allowed",
        )
        .await?;
        return Ok(());
    }

    match path {
        "/health" => {
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                br#"{"status":"ok","mode":"lan_direct"}"#,
            )
            .await?;
        }
        "/api/lan-info" => {
            let (device_id, device_name) = {
                let cfg = state.config.read();
                let id = cfg
                    .identity()
                    .map(|id| id.device_id().as_str().to_string())
                    .unwrap_or_default();
                (id, cfg.device_name.clone())
            };
            let info = LanInfoResponse {
                mode: "lan_direct",
                device_id,
                device_name,
                os: OsKind::current().as_str(),
                host_enabled: state.host_enabled.load(Ordering::Relaxed),
            };
            let body = serde_json::to_vec(&info).unwrap_or_else(|_| b"{}".to_vec());
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                &body,
            )
            .await?;
        }
        _ => {
            let lookup = if path == "/" { "/index.html" } else { path };
            if let Some((bytes, mime)) = get_embedded_web_asset(lookup) {
                let body = if method == "HEAD" { &[][..] } else { bytes };
                write_http_response_with_length(&mut stream, "200 OK", mime, bytes.len(), body)
                    .await?;
            } else if !path.contains('.')
                && let Some((bytes, mime)) = get_embedded_web_asset("/index.html")
            {
                // SPA fallback for client-side routes
                let body = if method == "HEAD" { &[][..] } else { bytes };
                write_http_response_with_length(&mut stream, "200 OK", mime, bytes.len(), body)
                    .await?;
            } else {
                write_http_response(
                    &mut stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    b"Not Found",
                )
                .await?;
            }
        }
    }

    Ok(())
}

async fn read_http_head<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Some(pos) = find_header_end(&buf) {
            buf.truncate(pos);
            return Ok(buf);
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header exceeds 16 KiB limit",
            ));
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP header read timed out",
            ));
        }
        let n = tokio::time::timeout(remaining, stream.read(&mut chunk))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "HTTP header read timed out"))??;
        if n == 0 {
            return Ok(Vec::new());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|idx| idx + 4)
}

async fn write_http_response<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    write_http_response_with_length(stream, status, content_type, body.len(), body).await
}

async fn write_http_response_with_length<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: &str,
    content_type: &str,
    content_length: usize,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {content_length}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}

/// Async stream wrapper that replays an already-read HTTP request header prefix before reading
/// from the underlying TCP/TLS stream (allows zero-copy handoff to `tokio_tungstenite`).
struct PrefixedStream<S> {
    prefix: Vec<u8>,
    offset: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.offset += to_copy;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_bridge::{
        FRAME_CLIENT_HELLO, FRAME_SERVER_HELLO, INNER_CONTROL, INNER_VIDEO_CHUNK,
        WEB_PROTOCOL_VERSION, WebSessionCrypto, compute_web_pin_proof, compute_web_transcript,
    };
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use bytes::Bytes;
    use entangle_identity::{ConfigStore, DeviceIdentity};
    use entangle_media::MockScreenCapturer;
    use futures_util::{SinkExt, StreamExt};
    use parking_lot::RwLock;
    use ring::agreement::{self, ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey};
    use ring::rand::SystemRandom;
    use std::sync::atomic::AtomicU32;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    #[tokio::test]
    async fn lan_web_server_serves_info_assets_and_direct_e2ee_ws_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        cfg.device_name = "LAN Test Host".into();
        cfg.require_manual_approval = false;
        cfg.clipboard_sync_enabled = false;
        let host_ident = cfg.identity().unwrap();

        let audit_log = store.audit_log_store();
        let state = Arc::new(SharedHostState {
            config: RwLock::new(cfg),
            store,
            current_pin: RwLock::new("246810".into()),
            host_enabled: AtomicBool::new(true),
            active_session: RwLock::new(None),
            pending_approvals: RwLock::new(std::collections::HashMap::new()),
            auth_limiter: crate::auth_guard::AuthRateLimiter::new(),
            audit_log,
            next_id: AtomicU32::new(1),
            next_chat_id: std::sync::atomic::AtomicU64::new(1),
        });
        let (events_tx, _) = broadcast::channel(16);
        let capturer: Arc<dyn ScreenCapturer> = Arc::new(MockScreenCapturer::new(320, 240));

        let srv = LanWebServerHandle::start(0, state, events_tx, capturer, false).unwrap();
        let port = srv.local_port();

        // 1. Query `/api/lan-info` over loopback HTTP
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(b"GET /api/lan-info HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut resp_bytes = Vec::new();
        tcp.read_to_end(&mut resp_bytes).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        assert!(resp_str.starts_with("HTTP/1.1 200 OK"));
        assert!(resp_str.contains("\"mode\":\"lan_direct\""));
        assert!(resp_str.contains(host_ident.device_id().as_str()));

        // 2. Fetch embedded index.html at `/`
        let mut tcp_html = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp_html
            .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut html_bytes = Vec::new();
        tcp_html.read_to_end(&mut html_bytes).await.unwrap();
        let html_str = String::from_utf8_lossy(&html_bytes);
        assert!(html_str.starts_with("HTTP/1.1 200 OK"));
        assert!(html_str.contains("<!doctype html>") || html_str.contains("<html"));

        // 3. Connect directly to `/lan-ws` and complete full E2EE handshake + receive H.264 video
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/lan-ws"))
            .await
            .unwrap();

        let rng = SystemRandom::new();
        let c_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let c_pub = c_priv.compute_public_key().unwrap().as_ref().to_vec();
        let c_nonce = [0x77u8; 32];
        let mut hello = vec![FRAME_CLIENT_HELLO];
        hello.extend_from_slice(
            serde_json::json!({
                "protocol": WEB_PROTOCOL_VERSION,
                "client_ecdh_pub": B64.encode(&c_pub),
                "client_nonce": B64.encode(c_nonce),
                "device_name": "LAN Browser",
                "os": "macos"
            })
            .to_string()
            .as_bytes(),
        );
        ws.send(WsMessage::Binary(Bytes::from(hello))).await.unwrap();

        let sh_raw = match ws.next().await.unwrap().unwrap() {
            WsMessage::Binary(b) => b,
            other => panic!("expected ServerHello, got {other:?}"),
        };
        assert_eq!(sh_raw[0], FRAME_SERVER_HELLO);
        let sh: serde_json::Value = serde_json::from_slice(&sh_raw[1..]).unwrap();
        assert_eq!(sh["host_device_id"].as_str(), Some(host_ident.device_id().as_str()));

        let h_ecdh_pub = B64.decode(sh["host_ecdh_pub"].as_str().unwrap()).unwrap();
        let salt: [u8; 32] = B64
            .decode(sh["salt"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let h_ed_pub: [u8; 32] = B64
            .decode(sh["host_ed25519_pub"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let sig = B64.decode(sh["signature"].as_str().unwrap()).unwrap();
        let transcript = compute_web_transcript(&c_pub, &h_ecdh_pub, &c_nonce, &salt);
        DeviceIdentity::verify(&h_ed_pub, &transcript, &sig).unwrap();

        let shared = agreement::agree_ephemeral(
            c_priv,
            &UnparsedPublicKey::new(&ECDH_P256, &h_ecdh_pub),
            |s| s.to_vec(),
        )
        .unwrap();
        let mut cipher = WebSessionCrypto::derive(&shared, &salt, &transcript, false).unwrap();

        let proof = compute_web_pin_proof("246810", &salt, &cipher.auth_exporter);
        let mut proof_plain = vec![INNER_CONTROL];
        proof_plain.extend_from_slice(
            serde_json::json!({
                "type": "auth_proof",
                "pin_proof": B64.encode(proof),
            })
            .to_string()
            .as_bytes(),
        );
        let enc_proof = cipher.seal_frame(&proof_plain).unwrap();
        ws.send(WsMessage::Binary(Bytes::from(enc_proof)))
            .await
            .unwrap();

        let mut got_auth = false;
        let mut got_video = false;
        tokio::time::timeout(Duration::from_secs(6), async {
            while !(got_auth && got_video) {
                let b = match ws.next().await {
                    Some(Ok(WsMessage::Binary(b))) => b,
                    Some(Ok(WsMessage::Text(_))) => continue,
                    _ => break,
                };
                let plain = cipher.open_frame(&b).unwrap();
                if plain[0] == INNER_CONTROL {
                    let msg: serde_json::Value = serde_json::from_slice(&plain[1..]).unwrap();
                    if msg["type"] == "auth_result" && msg["accepted"] == true {
                        got_auth = true;
                    }
                } else if plain[0] == INNER_VIDEO_CHUNK {
                    got_video = true;
                }
            }
        })
        .await
        .expect("direct LAN WebSocket must authenticate and stream video");

        assert!(got_auth && got_video);
        let mut disc = vec![INNER_CONTROL];
        disc.extend_from_slice(
            serde_json::json!({ "type": "disconnect", "reason": "test done" })
                .to_string()
                .as_bytes(),
        );
        let enc_disc = cipher.seal_frame(&disc).unwrap();
        let _ = ws.send(WsMessage::Binary(Bytes::from(enc_disc))).await;
        drop(ws);
        tokio::time::sleep(Duration::from_millis(120)).await;
        srv.stop();
    }
}
