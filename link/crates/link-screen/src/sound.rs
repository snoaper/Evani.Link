//! Optional stereo sound alongside an active screen view. Open one small
//! bidirectional stream on the existing authenticated link. No new ALPN or
//! connection is needed. Old senders simply close the unknown request.
use crate::proto::{MAX_MSG, ScreenRequest};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use link_proto::{
    StreamKind,
    frame::{read_frame, write_frame},
};
use serde::{Deserialize, Serialize};

pub const CHANNELS: u16 = 2;
pub const RATE: u32 = 48_000;
pub const FRAMES: usize = 960;
pub const PCM_BYTES: usize = FRAMES * CHANNELS as usize * 2;
const LIMIT: usize = PCM_BYTES + 64;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Sound {
    /// Screen owner has not included computer sound. No capture is open.
    Off,
    /// 20 ms blocks of 48 kHz, stereo, interleaved signed 16-bit little endian.
    Started,
    Block {
        seq: u64,
        captured_unix_ms: u64,
        gap: bool,
        pcm: Vec<u8>,
    },
    /// The OS couldn't open or continue the output capture.
    Unavailable,
    /// The picture session or grant ended.
    Ended,
    /// Maintains liveness on audio endpoints that sleep during silence.
    Idle,
}

pub async fn open(conn: &Connection) -> anyhow::Result<(SendStream, RecvStream)> {
    let (mut send, recv) = conn.open_bi().await?;
    let _ = send.set_priority(StreamKind::Screen.priority());
    send.write_all(&[StreamKind::Screen as u8]).await?;
    write_frame(&mut send, &ScreenRequest::Sound, MAX_MSG).await?;
    Ok((send, recv))
}

pub async fn send(stream: &mut SendStream, msg: &Sound) -> anyhow::Result<()> {
    write_frame(stream, msg, LIMIT).await?;
    Ok(())
}

pub async fn read(stream: &mut RecvStream) -> anyhow::Result<Sound> {
    let msg: Sound = read_frame(stream, LIMIT).await?;
    if let Sound::Block { pcm, .. } = &msg {
        anyhow::ensure!(pcm.len() == PCM_BYTES, "invalid screen audio block");
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_stereo_record_and_stable_request_numbers() {
        use link_proto::frame::encode;
        assert_eq!(encode(&ScreenRequest::Probe, MAX_MSG).unwrap(), [0]);
        assert_eq!(encode(&ScreenRequest::Sound, MAX_MSG).unwrap(), [3]);
        let frame = |n| Sound::Block {
            seq: u64::MAX,
            captured_unix_ms: u64::MAX,
            gap: true,
            pcm: vec![255; n],
        };
        assert!(encode(&frame(PCM_BYTES), LIMIT).is_ok());
        assert!(encode(&frame(PCM_BYTES * 2), LIMIT).is_err());
    }
}
