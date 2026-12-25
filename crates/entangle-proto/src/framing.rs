use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::ProtoError;

/// Encode any serde value with a 4-byte big-endian length prefix.
pub fn encode_framed<T: Serialize>(value: &T, max_bytes: usize) -> Result<Vec<u8>, ProtoError> {
    let payload = postcard::to_allocvec(value)?;
    if payload.len() > max_bytes {
        return Err(ProtoError::FrameTooLarge {
            actual: payload.len(),
            limit: max_bytes,
        });
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decode a length-prefixed postcard frame from an async reader.
pub async fn read_framed<R, T>(reader: &mut R, max_bytes: usize) -> Result<T, ProtoError>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtoError::UnexpectedEof);
        }
        Err(e) => return Err(ProtoError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(ProtoError::FrameTooLarge {
            actual: len,
            limit: max_bytes,
        });
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let val = postcard::from_bytes(&buf)?;
    Ok(val)
}

/// Write a length-prefixed postcard frame to an async writer and flush.
pub async fn write_framed<W, T>(
    writer: &mut W,
    value: &T,
    max_bytes: usize,
) -> Result<(), ProtoError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_framed(value, max_bytes)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ControlMessage, MAX_CONTROL_FRAME_BYTES, OsKind, PROTOCOL_VERSION};

    #[tokio::test]
    async fn roundtrip_control_frame() {
        let msg = ControlMessage::AuthHello {
            protocol_version: PROTOCOL_VERSION,
            device_id: "ENT-123-456-789".into(),
            device_name: "Test Mac".into(),
            os: OsKind::MacOs,
            public_key: [7u8; 32],
        };
        let encoded = encode_framed(&msg, MAX_CONTROL_FRAME_BYTES).unwrap();
        let mut cursor = std::io::Cursor::new(encoded);
        let decoded: ControlMessage = read_framed(&mut cursor, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap();
        assert_eq!(msg, decoded);
    }

    #[tokio::test]
    async fn rejects_oversized_frame() {
        let msg = ControlMessage::Ping {
            seq: 1,
            sent_at_us: 42,
        };
        let err = encode_framed(&msg, 2).unwrap_err();
        assert!(matches!(err, ProtoError::FrameTooLarge { .. }));
    }
}
