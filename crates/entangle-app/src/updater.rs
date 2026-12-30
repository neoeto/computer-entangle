//! Lightweight zero-extra-HTTP-client GitHub Releases auto-update checker.
//!
//! Uses `tokio-rustls` + `webpki-roots` over TLS 1.3 to query the latest release tag from
//! GitHub Releases API, compares semantic versions against `CARGO_PKG_VERSION`, and opens the
//! release download page in the user's default browser when requested.

use std::sync::Arc;
use std::time::Duration;

use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

pub const DEFAULT_GITHUB_REPO: &str = "neoeto/computer-entangle";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseUpdateInfo {
    pub latest_tag: String,
    pub html_url: String,
    pub notes_summary: String,
    pub asset_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Compare two semver strings (with or without leading `v`, e.g. `"0.1.0"` vs `"v0.2.1"`).
/// Returns `true` strictly when `latest` is newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let parse = |s: &str| -> Option<(u32, u32, u32)> {
        let clean = s
            .trim()
            .trim_start_matches(['v', 'V'])
            .split(['-', '+'])
            .next()?;
        let mut parts = clean.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
        let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
        Some((major, minor, patch))
    };
    match (parse(current), parse(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Query GitHub Releases API for the latest version; returns `Ok(Some(info))` if a newer version
/// is available, `Ok(None)` if already up to date, or `Err` on network/API error.
pub async fn check_for_github_update(repo: &str) -> Result<Option<ReleaseUpdateInfo>, String> {
    let path = format!("/repos/{repo}/releases/latest");
    let body = https_get_json("api.github.com", &path).await?;
    let release: GithubRelease =
        serde_json::from_str(&body).map_err(|e| format!("解析版本信息失败: {e}"))?;

    if !is_newer_version(CURRENT_VERSION, &release.tag_name) {
        return Ok(None);
    }

    let asset_url = select_platform_asset(&release.assets);
    let notes_summary = release
        .body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join(" · ");

    Ok(Some(ReleaseUpdateInfo {
        latest_tag: release.tag_name,
        html_url: release.html_url,
        notes_summary,
        asset_url,
    }))
}

/// Open a release URL in the user's default system web browser.
pub fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

fn select_platform_asset(assets: &[GithubAsset]) -> Option<String> {
    let preferred_tokens: &[&str] = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        &["arm64", ".dmg"]
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        &["x86_64", ".dmg"]
    } else if cfg!(target_os = "windows") {
        &["windows", ".zip"]
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        &["linux", "x86_64"]
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        &["linux", "aarch64"]
    } else {
        &[]
    };

    if preferred_tokens.is_empty() {
        return None;
    }
    assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            preferred_tokens.iter().all(|tok| lower.contains(tok))
        })
        .map(|a| a.browser_download_url.clone())
}

async fn https_get_json(host: &str, path: &str) -> Result<String, String> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("初始化 TLS 失败: {e}"))?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(tls_cfg));

    let tcp = tokio::time::timeout(Duration::from_secs(8), TcpStream::connect((host, 443)))
        .await
        .map_err(|_| "连接更新服务器超时".to_string())?
        .map_err(|e| format!("连接更新服务器失败: {e}"))?;

    let server_name = ServerName::try_from(host.to_string())
        .map_err(|_| "无效的更新服务器主机名".to_string())?;
    let mut tls = tokio::time::timeout(Duration::from_secs(8), connector.connect(server_name, tcp))
        .await
        .map_err(|_| "TLS 握手超时".to_string())?
        .map_err(|e| format!("TLS 握手失败: {e}"))?;

    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Computer-Entangle/{CURRENT_VERSION}\r\nAccept: application/vnd.github+json\r\nConnection: close\r\n\r\n"
    );
    tls.write_all(request.as_bytes())
        .await
        .map_err(|e| format!("发送更新请求失败: {e}"))?;

    let mut raw = Vec::with_capacity(8192);
    let _ = tokio::time::timeout(Duration::from_secs(10), tls.read_to_end(&mut raw))
        .await
        .map_err(|_| "读取更新响应超时".to_string())?;

    parse_http_body(&raw)
}

fn parse_http_body(raw: &[u8]) -> Result<String, String> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "无效的 HTTP 响应".to_string())?;
    let headers = std::str::from_utf8(&raw[..header_end]).unwrap_or("");
    let status_line = headers.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("更新接口返回非 200 状态: {status_line}"));
    }

    let body_bytes = &raw[header_end + 4..];
    let is_chunked = headers
        .lines()
        .any(|l| l.to_ascii_lowercase().contains("transfer-encoding: chunked"));

    let decoded = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    String::from_utf8(decoded).map_err(|e| format!("响应不是有效 UTF-8: {e}"))
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") {
        let len_str = std::str::from_utf8(&data[..crlf])
            .map_err(|_| "chunk 长度无效".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(len_str, 16)
            .map_err(|_| "chunk 十六进制解析失败".to_string())?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("chunk 数据不完整".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("0.1.0", "v0.1.7"));
        assert!(is_newer_version("0.1.7", "v0.2.0"));
        assert!(is_newer_version("0.9.9", "v1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.1", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "invalid"));
    }

    #[test]
    fn decodes_chunked_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n";
        let body = parse_http_body(raw).expect("valid chunked json");
        assert_eq!(body, "{\"a\":1}");
    }
}
