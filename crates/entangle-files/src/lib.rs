//! Dual-pane remote file browser and resumable chunked file transfer over QUIC streams.

pub mod browser;
pub mod clipboard;
pub mod transfer;

pub use browser::*;
pub use clipboard::*;
pub use transfer::*;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Proto(#[from] entangle_proto::ProtoError),
    #[error("transport error: {0}")]
    Transport(#[from] entangle_transport::TransportError),
    #[error("remote rejected transfer: {0}")]
    Rejected(String),
    #[error("integrity verification failed (BLAKE3 mismatch)")]
    ChecksumMismatch,
    #[error("transfer cancelled")]
    Cancelled,
}
