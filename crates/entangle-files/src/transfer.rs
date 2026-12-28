use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use entangle_proto::{
    BiStreamKind, FileControlRequest, FileControlResponse, FileTransferMessage,
    MAX_FILE_FRAME_BYTES, TransferDirection, read_framed, write_framed,
};
use entangle_transport::TransportSession;
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, SeekFrom};
use tokio::sync::mpsc;

use crate::FileError;
use crate::browser::handle_file_control_request;

/// 256 KiB chunk size balances QUIC flow control and responsiveness.
pub const TRANSFER_CHUNK_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStatus {
    Running,
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub transfer_id: u64,
    pub direction: TransferDirection,
    pub file_name: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub status: TransferStatus,
}

fn part_path(final_path: &Path) -> PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".entangle.part");
    PathBuf::from(os)
}

/// Compute BLAKE3 digest of an entire file on disk asynchronously.
pub async fn hash_file_blake3(path: &Path) -> Result<[u8; 32], FileError> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(*hasher.finalize().as_bytes())
}

/// Host handler for a `BiStreamKind::FileControl` stream.
pub async fn serve_file_control_stream<W, R>(mut send: W, mut recv: R) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    loop {
        let req: FileControlRequest = match read_framed(&mut recv, MAX_FILE_FRAME_BYTES).await {
            Ok(r) => r,
            Err(entangle_proto::ProtoError::UnexpectedEof) => break,
            Err(e) => return Err(FileError::Proto(e)),
        };
        let resp = handle_file_control_request(req);
        write_framed(&mut send, &resp, MAX_FILE_FRAME_BYTES).await?;
    }
    Ok(())
}

/// Controller helper: send a single `FileControlRequest` over a fresh `FileControl` stream.
pub async fn request_file_control(
    session: &TransportSession,
    req: FileControlRequest,
) -> Result<FileControlResponse, FileError> {
    let (mut send, mut recv) = session.open_bi_stream(BiStreamKind::FileControl).await?;
    write_framed(&mut send, &req, MAX_FILE_FRAME_BYTES).await?;
    let resp: FileControlResponse = read_framed(&mut recv, MAX_FILE_FRAME_BYTES).await?;
    Ok(resp)
}

/// Summary of a host-side file transfer stream for security audit logging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTransferAudit {
    pub direction: TransferDirection,
    pub remote_path: String,
    pub bytes: u64,
}

/// Reject a `FileControl` stream when the host did not grant file-transfer permission.
pub async fn reject_file_control_stream<W, R>(
    mut send: W,
    mut recv: R,
    reason: &str,
) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    if read_framed::<_, FileControlRequest>(&mut recv, MAX_FILE_FRAME_BYTES)
        .await
        .is_ok()
    {
        let _ = write_framed(
            &mut send,
            &FileControlResponse::Error(reason.to_string()),
            MAX_FILE_FRAME_BYTES,
        )
        .await;
        let _ = send.shutdown().await;
    }
    Ok(())
}

/// Reject a `FileTransfer` stream when the host did not grant file-transfer permission.
pub async fn reject_file_transfer_stream<W, R>(
    mut send: W,
    mut recv: R,
    reason: &str,
) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    if let Ok(FileTransferMessage::Offer { transfer_id, .. }) =
        read_framed::<_, FileTransferMessage>(&mut recv, MAX_FILE_FRAME_BYTES).await
    {
        let _ = write_framed(
            &mut send,
            &FileTransferMessage::Reject {
                transfer_id,
                reason: reason.to_string(),
            },
            MAX_FILE_FRAME_BYTES,
        )
        .await;
        let _ = send.shutdown().await;
    }
    Ok(())
}

/// Host handler for a single `BiStreamKind::FileTransfer` stream (handles both Upload and Download).
pub async fn serve_file_transfer_stream<W, R>(send: W, recv: R) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let (_, res) = serve_file_transfer_stream_audited(send, recv).await;
    res
}

/// Host handler for a `BiStreamKind::FileTransfer` stream returning transfer metadata for audit logs.
pub async fn serve_file_transfer_stream_audited<W, R>(
    mut send: W,
    mut recv: R,
) -> (Option<FileTransferAudit>, Result<(), FileError>)
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let offer: FileTransferMessage = match read_framed(&mut recv, MAX_FILE_FRAME_BYTES).await {
        Ok(m) => m,
        Err(e) => return (None, Err(e.into())),
    };
    let FileTransferMessage::Offer {
        transfer_id,
        direction,
        remote_path,
        total_size,
        requested_offset,
    } = offer
    else {
        return (None, Err(FileError::Rejected("expected Offer message".into())));
    };

    let target = PathBuf::from(&remote_path);
    match direction {
        TransferDirection::Upload => {
            // Host is RECEIVING a file uploaded by the controller -> support `.entangle.part` resume!
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent).await;
            }
            let partial = part_path(&target);
            let existing_len = fs::metadata(&partial)
                .await
                .map(|m| m.len())
                .unwrap_or(0)
                .min(total_size);

            if let Err(e) = write_framed(
                &mut send,
                &FileTransferMessage::Accept {
                    transfer_id,
                    start_offset: existing_len,
                    total_size,
                },
                MAX_FILE_FRAME_BYTES,
            )
            .await
            {
                return (
                    Some(FileTransferAudit {
                        direction,
                        remote_path,
                        bytes: total_size,
                    }),
                    Err(e.into()),
                );
            }

            let res = receive_chunks_into_part(
                &mut send,
                &mut recv,
                transfer_id,
                &target,
                &partial,
                existing_len,
                total_size,
                None,
                None,
            )
            .await;
            (
                Some(FileTransferAudit {
                    direction,
                    remote_path,
                    bytes: total_size,
                }),
                res,
            )
        }
        TransferDirection::Download => {
            // Host is SENDING a local file to the controller.
            let meta = match fs::metadata(&target).await {
                Ok(m) if m.is_file() => m,
                Ok(_) => {
                    let _ = write_framed(
                        &mut send,
                        &FileTransferMessage::Reject {
                            transfer_id,
                            reason: "path is not a regular file".into(),
                        },
                        MAX_FILE_FRAME_BYTES,
                    )
                    .await;
                    return (
                        Some(FileTransferAudit {
                            direction,
                            remote_path,
                            bytes: 0,
                        }),
                        Err(FileError::Rejected("path is not a regular file".into())),
                    );
                }
                Err(e) => {
                    let _ = write_framed(
                        &mut send,
                        &FileTransferMessage::Reject {
                            transfer_id,
                            reason: e.to_string(),
                        },
                        MAX_FILE_FRAME_BYTES,
                    )
                    .await;
                    return (
                        Some(FileTransferAudit {
                            direction,
                            remote_path,
                            bytes: 0,
                        }),
                        Err(FileError::Io(e)),
                    );
                }
            };

            let file_size = meta.len();
            let start_offset = requested_offset.min(file_size);
            if let Err(e) = write_framed(
                &mut send,
                &FileTransferMessage::Accept {
                    transfer_id,
                    start_offset,
                    total_size: file_size,
                },
                MAX_FILE_FRAME_BYTES,
            )
            .await
            {
                return (
                    Some(FileTransferAudit {
                        direction,
                        remote_path,
                        bytes: file_size,
                    }),
                    Err(e.into()),
                );
            }

            let res = send_file_chunks(
                &mut send,
                &mut recv,
                transfer_id,
                &target,
                start_offset,
                file_size,
                TransferDirection::Download,
                None,
                None,
            )
            .await;
            (
                Some(FileTransferAudit {
                    direction,
                    remote_path,
                    bytes: file_size,
                }),
                res,
            )
        }
    }
}

/// Controller: upload a local file to `remote_path` on the host (resumable via host `.entangle.part`).
pub async fn client_upload_file(
    session: &TransportSession,
    transfer_id: u64,
    local_path: &Path,
    remote_path: String,
    cancel: Arc<AtomicBool>,
    progress_tx: Option<mpsc::Sender<TransferProgress>>,
) -> Result<(), FileError> {
    let total_size = fs::metadata(local_path).await?.len();
    let (mut send, mut recv) = session.open_bi_stream(BiStreamKind::FileTransfer).await?;

    write_framed(
        &mut send,
        &FileTransferMessage::Offer {
            transfer_id,
            direction: TransferDirection::Upload,
            remote_path,
            total_size,
            requested_offset: 0,
        },
        MAX_FILE_FRAME_BYTES,
    )
    .await?;

    let resp: FileTransferMessage = read_framed(&mut recv, MAX_FILE_FRAME_BYTES).await?;
    let start_offset = match resp {
        FileTransferMessage::Accept { start_offset, .. } => start_offset,
        FileTransferMessage::Reject { reason, .. } => return Err(FileError::Rejected(reason)),
        _ => return Err(FileError::Rejected("unexpected handshake response".into())),
    };

    send_file_chunks(
        &mut send,
        &mut recv,
        transfer_id,
        local_path,
        start_offset,
        total_size,
        TransferDirection::Upload,
        Some(cancel),
        progress_tx,
    )
    .await
}

/// Controller: download `remote_path` from host into `local_path` (resumable via local `.entangle.part`).
pub async fn client_download_file(
    session: &TransportSession,
    transfer_id: u64,
    remote_path: String,
    local_path: &Path,
    cancel: Arc<AtomicBool>,
    progress_tx: Option<mpsc::Sender<TransferProgress>>,
) -> Result<(), FileError> {
    if let Some(parent) = local_path.parent() {
        let _ = fs::create_dir_all(parent).await;
    }
    let partial = part_path(local_path);
    let existing_len = fs::metadata(&partial).await.map(|m| m.len()).unwrap_or(0);

    let (mut send, mut recv) = session.open_bi_stream(BiStreamKind::FileTransfer).await?;
    write_framed(
        &mut send,
        &FileTransferMessage::Offer {
            transfer_id,
            direction: TransferDirection::Download,
            remote_path,
            total_size: 0,
            requested_offset: existing_len,
        },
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
        _ => return Err(FileError::Rejected("unexpected handshake response".into())),
    };

    receive_chunks_into_part(
        &mut send,
        &mut recv,
        transfer_id,
        local_path,
        &partial,
        start_offset,
        total_size,
        Some(cancel),
        progress_tx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_file_chunks<W, R>(
    send: &mut W,
    recv: &mut R,
    transfer_id: u64,
    local_path: &Path,
    start_offset: u64,
    total_size: u64,
    direction: TransferDirection,
    cancel: Option<Arc<AtomicBool>>,
    progress_tx: Option<mpsc::Sender<TransferProgress>>,
) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let file_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());

    let mut file = tokio::fs::File::open(local_path).await?;
    file.seek(SeekFrom::Start(start_offset)).await?;

    let started = Instant::now();
    let mut offset = start_offset;
    let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];

    loop {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            let _ = write_framed(
                send,
                &FileTransferMessage::Cancel { transfer_id },
                MAX_FILE_FRAME_BYTES,
            )
            .await;
            emit_progress(
                &progress_tx,
                transfer_id,
                direction,
                &file_name,
                offset,
                total_size,
                0,
                TransferStatus::Cancelled,
            );
            return Err(FileError::Cancelled);
        }

        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        write_framed(
            send,
            &FileTransferMessage::Chunk {
                transfer_id,
                offset,
                data: buf[..n].to_vec(),
            },
            MAX_FILE_FRAME_BYTES,
        )
        .await?;

        offset += n as u64;
        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let speed = ((offset - start_offset) as f64 / elapsed) as u64;
        emit_progress(
            &progress_tx,
            transfer_id,
            direction,
            &file_name,
            offset,
            total_size,
            speed,
            TransferStatus::Running,
        );
    }

    let blake3_hash = hash_file_blake3(local_path).await?;
    write_framed(
        send,
        &FileTransferMessage::Finish {
            transfer_id,
            blake3_hash,
        },
        MAX_FILE_FRAME_BYTES,
    )
    .await?;

    let ack: FileTransferMessage = read_framed(recv, MAX_FILE_FRAME_BYTES).await?;
    match ack {
        FileTransferMessage::Verified { ok: true, .. } => {
            emit_progress(
                &progress_tx,
                transfer_id,
                direction,
                &file_name,
                total_size,
                total_size,
                0,
                TransferStatus::Completed,
            );
            Ok(())
        }
        FileTransferMessage::Verified { ok: false, reason, .. } => {
            let msg = reason.unwrap_or_else(|| "integrity check failed".into());
            emit_progress(
                &progress_tx,
                transfer_id,
                direction,
                &file_name,
                offset,
                total_size,
                0,
                TransferStatus::Failed(msg),
            );
            Err(FileError::ChecksumMismatch)
        }
        _ => Err(FileError::Rejected("unexpected verification reply".into())),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn receive_chunks_into_part<W, R>(
    send: &mut W,
    recv: &mut R,
    transfer_id: u64,
    final_path: &Path,
    partial_path: &Path,
    start_offset: u64,
    total_size: u64,
    cancel: Option<Arc<AtomicBool>>,
    progress_tx: Option<mpsc::Sender<TransferProgress>>,
) -> Result<(), FileError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let file_name = final_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(partial_path)
        .await?;
    file.set_len(start_offset).await?;
    file.seek(SeekFrom::Start(start_offset)).await?;

    let started = Instant::now();
    let mut bytes_done = start_offset;

    loop {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            file.flush().await?;
            let _ = write_framed(
                send,
                &FileTransferMessage::Cancel { transfer_id },
                MAX_FILE_FRAME_BYTES,
            )
            .await;
            emit_progress(
                &progress_tx,
                transfer_id,
                TransferDirection::Download,
                &file_name,
                bytes_done,
                total_size,
                0,
                TransferStatus::Cancelled,
            );
            return Err(FileError::Cancelled);
        }

        let msg: FileTransferMessage = read_framed(recv, MAX_FILE_FRAME_BYTES).await?;
        match msg {
            FileTransferMessage::Chunk { offset, data, .. } => {
                if offset != bytes_done {
                    file.seek(SeekFrom::Start(offset)).await?;
                    bytes_done = offset;
                }
                file.write_all(&data).await?;
                bytes_done += data.len() as u64;
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let speed = ((bytes_done - start_offset) as f64 / elapsed) as u64;
                emit_progress(
                    &progress_tx,
                    transfer_id,
                    TransferDirection::Download,
                    &file_name,
                    bytes_done,
                    total_size,
                    speed,
                    TransferStatus::Running,
                );
            }
            FileTransferMessage::Finish { blake3_hash, .. } => {
                file.flush().await?;
                drop(file);

                let actual_hash = hash_file_blake3(partial_path).await?;
                if actual_hash == blake3_hash {
                    fs::rename(partial_path, final_path).await?;
                    write_framed(
                        send,
                        &FileTransferMessage::Verified {
                            transfer_id,
                            ok: true,
                            reason: None,
                        },
                        MAX_FILE_FRAME_BYTES,
                    )
                    .await?;
                    emit_progress(
                        &progress_tx,
                        transfer_id,
                        TransferDirection::Download,
                        &file_name,
                        total_size,
                        total_size,
                        0,
                        TransferStatus::Completed,
                    );
                    return Ok(());
                } else {
                    write_framed(
                        send,
                        &FileTransferMessage::Verified {
                            transfer_id,
                            ok: false,
                            reason: Some("BLAKE3 checksum mismatch".into()),
                        },
                        MAX_FILE_FRAME_BYTES,
                    )
                    .await?;
                    emit_progress(
                        &progress_tx,
                        transfer_id,
                        TransferDirection::Download,
                        &file_name,
                        bytes_done,
                        total_size,
                        0,
                        TransferStatus::Failed("BLAKE3 checksum mismatch".into()),
                    );
                    return Err(FileError::ChecksumMismatch);
                }
            }
            FileTransferMessage::Cancel { .. } => {
                file.flush().await?;
                return Err(FileError::Cancelled);
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_progress(
    tx: &Option<mpsc::Sender<TransferProgress>>,
    transfer_id: u64,
    direction: TransferDirection,
    file_name: &str,
    bytes_done: u64,
    total_bytes: u64,
    speed_bytes_per_sec: u64,
    status: TransferStatus,
) {
    if let Some(tx) = tx {
        let _ = tx.try_send(TransferProgress {
            transfer_id,
            direction,
            file_name: file_name.to_string(),
            bytes_done,
            total_bytes,
            speed_bytes_per_sec,
            status,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resumable_transfer_verifies_blake3_over_duplex_stream() {
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("source.bin");
        let dst_path = dir.path().join("dest.bin");

        // Create a 700 KiB deterministic file (spans multiple 256 KiB chunks)
        let data: Vec<u8> = (0..(700 * 1024)).map(|i| (i % 251) as u8).collect();
        tokio::fs::write(&src_path, &data).await.unwrap();

        // Pre-seed first 300 KiB into `.entangle.part` to test resume from offset!
        let partial = part_path(&dst_path);
        tokio::fs::write(&partial, &data[..300 * 1024])
            .await
            .unwrap();

        let (client_io, host_io) = tokio::io::duplex(64 * 1024);
        let (c_read, c_write) = tokio::io::split(client_io);
        let (h_read, h_write) = tokio::io::split(host_io);

        let host_task = tokio::spawn(async move {
            serve_file_transfer_stream(h_write, h_read).await.unwrap();
        });

        // Drive client upload side manually against duplex
        let mut c_write = c_write;
        let mut c_read = c_read;
        write_framed(
            &mut c_write,
            &FileTransferMessage::Offer {
                transfer_id: 1,
                direction: TransferDirection::Upload,
                remote_path: dst_path.to_string_lossy().into_owned(),
                total_size: data.len() as u64,
                requested_offset: 0,
            },
            MAX_FILE_FRAME_BYTES,
        )
        .await
        .unwrap();

        let resp: FileTransferMessage = read_framed(&mut c_read, MAX_FILE_FRAME_BYTES)
            .await
            .unwrap();
        let start_offset = match resp {
            FileTransferMessage::Accept { start_offset, .. } => start_offset,
            other => panic!("unexpected response: {other:?}"),
        };
        assert_eq!(start_offset, 300 * 1024, "host must resume from existing .part size");

        send_file_chunks(
            &mut c_write,
            &mut c_read,
            1,
            &src_path,
            start_offset,
            data.len() as u64,
            TransferDirection::Upload,
            None,
            None,
        )
        .await
        .unwrap();

        host_task.await.unwrap();

        assert!(!partial.exists(), ".entangle.part should be renamed on completion");
        let received = tokio::fs::read(&dst_path).await.unwrap();
        assert_eq!(received, data);
    }
}
