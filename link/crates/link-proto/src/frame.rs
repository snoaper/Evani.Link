//! Framing: a 4-byte big-endian length, then a postcard body. The length is
//! checked before anything is allocated.

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest control message accepted. Control messages are small; file bytes
/// travel on their own streams, never inside a message.
pub const MAX_FRAME: usize = 64 * 1024;

/// Largest transfer manifest accepted. A manifest has one 32-byte hash per 4 MiB
/// chunk, so a 12 GB transfer needs about 100 KB; it travels on its own stream with
/// this larger limit (BUILD-PLAN M6).
pub const MAX_MANIFEST_FRAME: usize = 16 * 1024 * 1024;

/// Errors from reading or writing one frame.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("message too large ({0} bytes)")]
    TooLarge(usize),
    #[error("the other side closed the stream")]
    Closed,
    #[error("malformed message: {0}")]
    Malformed(#[from] postcard::Error),
    #[error(transparent)]
    Io(std::io::Error),
}

impl From<std::io::Error> for FrameError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            FrameError::Closed
        } else {
            FrameError::Io(e)
        }
    }
}

/// Encode one value as a frame body, refusing anything over `limit`.
pub fn encode<T: Serialize>(value: &T, limit: usize) -> Result<Vec<u8>, FrameError> {
    let body = postcard::to_allocvec(value)?;
    if body.len() > limit {
        return Err(FrameError::TooLarge(body.len()));
    }
    Ok(body)
}

/// Write one frame with the given size limit.
pub async fn write_frame<W, T>(w: &mut W, value: &T, limit: usize) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let body = encode(value, limit)?;
    let len = u32::try_from(body.len()).map_err(|_| FrameError::TooLarge(body.len()))?;
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}

/// Read one frame with the given size limit.
pub async fn read_frame<R, T>(r: &mut R, limit: usize) -> Result<T, FrameError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > limit {
        return Err(FrameError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body)?)
}

/// Decode a frame body (without the length) that was read some other way.
pub fn decode<T: DeserializeOwned>(body: &[u8], limit: usize) -> Result<T, FrameError> {
    if body.len() > limit {
        return Err(FrameError::TooLarge(body.len()));
    }
    Ok(postcard::from_bytes(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn length_is_checked_before_allocating() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&u32::MAX.to_be_bytes());
        let mut r = &buf[..];
        let err = read_frame::<_, u32>(&mut r, MAX_FRAME).await.unwrap_err();
        assert!(matches!(err, FrameError::TooLarge(_)), "{err}");
    }

    #[tokio::test]
    async fn a_closed_stream_says_so() {
        let mut r: &[u8] = &[];
        let err = read_frame::<_, u32>(&mut r, MAX_FRAME).await.unwrap_err();
        assert!(matches!(err, FrameError::Closed), "{err}");
    }

    #[tokio::test]
    async fn writer_refuses_oversized_values() {
        let big = vec![7u8; MAX_FRAME + 10];
        let mut out = Vec::new();
        let err = write_frame(&mut out, &big, MAX_FRAME).await.unwrap_err();
        assert!(matches!(err, FrameError::TooLarge(_)));
        assert!(
            out.is_empty(),
            "nothing is written when the value is too large"
        );
    }
}
