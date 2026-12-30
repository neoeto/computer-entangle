//! Core session orchestrator for Computer Entangle (100% GUI-independent).
//!
//! Runs both:
//! - `HostService`: accepts incoming LAN (and future WAN) sessions, enforces PIN/trusted-key auth,
//!   streams hardware/software encoded video & Opus audio, injects input, syncs clipboard, serves files.
//! - `ClientSession`: connects to a remote host, decodes video/audio, forwards input/clipboard,
//!   and manages resumable file transfers.

pub mod auth_guard;
pub mod client;
pub mod host;
pub mod lan_web;
pub mod linux_wayland;
pub mod permissions;
pub mod system_broker;
#[cfg(target_os = "macos")]
pub mod system_console_macos;
#[cfg(windows)]
pub mod system_console_windows;
mod system_sas_client;
pub mod system_service;
pub mod terminal;
pub mod web_bridge;

pub use auth_guard::*;
pub use client::*;
pub use host::*;
pub use permissions::*;
pub use system_sas_client::{SystemSasFeedback, SystemSasStatus};
pub use terminal::{TerminalEvent, TerminalStreamHandle};
pub use web_bridge::*;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("identity error: {0}")]
    Identity(#[from] entangle_identity::IdentityError),
    #[error("transport error: {0}")]
    Transport(#[from] entangle_transport::TransportError),
    #[error("protocol error: {0}")]
    Proto(#[from] entangle_proto::ProtoError),
    #[error("media error: {0}")]
    Media(#[from] entangle_media::MediaError),
    #[error("file error: {0}")]
    Files(#[from] entangle_files::FileError),
    #[error("authentication rejected: {0}")]
    AuthRejected(String),
    #[error("session closed")]
    SessionClosed,
    #[error("当前连接仅提供系统服务状态")]
    DesktopUnavailable,
}
