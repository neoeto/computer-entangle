use serde::{Deserialize, Serialize};

/// Direction of a file transfer relative to the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    /// Controller -> Host
    Upload,
    /// Host -> Controller
    Download,
}

/// File entry returned by remote directory listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix_secs: u64,
    pub readonly: bool,
}

/// File-control requests sent over a `BiStreamKind::FileControl` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileControlRequest {
    ListRoots,
    ListDir { path: String },
    Stat { path: String },
    CreateDir { path: String },
    Delete { path: String, recursive: bool },
    Rename { from: String, to: String },
}

/// File-control responses sent back over `BiStreamKind::FileControl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileControlResponse {
    Roots(Vec<FileEntry>),
    DirEntries {
        path: String,
        entries: Vec<FileEntry>,
    },
    Stat(FileEntry),
    Ok,
    Error(String),
}

/// Messages sent over a dedicated `BiStreamKind::FileTransfer` bidirectional stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileTransferMessage {
    /// Initiator proposes an upload or download.
    Offer {
        transfer_id: u64,
        direction: TransferDirection,
        remote_path: String,
        total_size: u64,
        /// Optional offset if client already has a partial `.entangle.part` file (for downloads).
        requested_offset: u64,
    },
    /// Receiver accepts and specifies exact byte offset to start streaming from.
    Accept {
        transfer_id: u64,
        start_offset: u64,
        total_size: u64,
    },
    Reject {
        transfer_id: u64,
        reason: String,
    },
    Chunk {
        transfer_id: u64,
        offset: u64,
        data: Vec<u8>,
    },
    /// Sent after the last chunk with full-file BLAKE3 digest for integrity verification.
    Finish {
        transfer_id: u64,
        blake3_hash: [u8; 32],
    },
    /// Sent by receiver after verifying hash and atomically renaming `.entangle.part`.
    Verified {
        transfer_id: u64,
        ok: bool,
        reason: Option<String>,
    },
    Cancel {
        transfer_id: u64,
    },
}

/// Request sent at the start of a `BiStreamKind::ClipboardFile` bidirectional stream to pull
/// one file from the peer's active clipboard offer vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFileRequest {
    pub offer_id: u64,
    pub rel_path: String,
}
