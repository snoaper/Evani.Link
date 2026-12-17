//! The microphone's messages.
//!
//! On the link, a stream of kind [`link_proto::StreamKind::Audio`] carries one
//! [`MicRequest`]:
//!
//! | Request | Answer |
//! |---|---|
//! | [`MicRequest::Probe`] | one [`MicReply::Status`] (or [`MicReply::Refused`]), then the stream ends |
//! | [`MicRequest::Announce`] | nothing (it tells the other side "my microphone is now lent / not lent") |
//!
//! The sound itself never travels on the link: the listening computer opens a connection of
//! its own ([`link_proto::AUDIO_ALPN`], home network only) and one two-way stream on it. It
//! sends [`ToSharer::Hello`]; the lending computer answers [`ToListener::Refused`], or
//! [`ToListener::Started`] and then one [`ToListener::Chunk`] every 20 ms until
//! [`ToListener::Ended`] (or the listener sends [`ToSharer::Stop`] or closes the connection).
//!
//! Rule (as everywhere in Evani.Link): new enum variants and fields go last; both computers
//! run the same version (the link checks it), so the numbers postcard gives never move.

use link_screen::{EndReason, RefuseReason};
use serde::{Deserialize, Serialize};

/// Largest message on a microphone stream.
pub const MAX_MSG: usize = 64 * 1024;

/// Samples a second (48 kHz).
pub const SAMPLE_RATE: u32 = 48_000;

/// Samples in one chunk: 20 ms at 48 kHz.
pub const FRAME_SAMPLES: usize = 960;

/// The bytes of one chunk of [`AudioCodec::Pcm16`]: 960 samples, 2 bytes each.
pub const PCM_FRAME_BYTES: usize = FRAME_SAMPLES * 2;

/// How the sound is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioCodec {
    /// Uncompressed: signed 16-bit little-endian samples, one channel, 48 kHz (about
    /// 0.77 Mbit/s; the microphone is lent on the home network only). Opus may follow as a
    /// second variant.
    Pcm16,
}

impl AudioCodec {
    /// The local API's name.
    pub fn name(self) -> &'static str {
        match self {
            AudioCodec::Pcm16 => "pcm_s16le",
        }
    }
}

/// What a computer says about its microphone: whether it lends it to the asking computer now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicStatus {
    /// Lent to the asking computer (its "Allow peripherals" is on and the microphone isn't
    /// stopped there).
    pub sharing: bool,
    /// The computer's name as the others show it.
    pub name: String,
    /// What it can send, best first (empty when not lent).
    pub codecs: Vec<AudioCodec>,
}

/// The first message on a link stream of kind `Audio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicRequest {
    /// "Do you lend me your microphone?"
    Probe,
    /// "I now lend (or no longer lend) you my microphone." No answer.
    Announce(MicStatus),
}

/// The answer on a link stream of kind `Audio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicReply {
    Status(MicStatus),
    Refused {
        reason: RefuseReason,
        message: String,
    },
}

/// What the listener asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenRequest {
    /// What it can play, best first.
    pub codecs: Vec<AudioCodec>,
}

impl Default for ListenRequest {
    fn default() -> Self {
        ListenRequest {
            codecs: vec![AudioCodec::Pcm16],
        }
    }
}

/// The listener's messages on the microphone's connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToSharer {
    /// The first message: "let me listen".
    Hello { req: ListenRequest },
    /// "I stopped listening": the microphone closes at once.
    Stop,
}

/// The sound is coming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStarted {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u8,
    /// Samples in each chunk.
    pub frame_samples: u32,
}

/// One chunk of sound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chunk {
    /// 1, 2, 3 ... in capture order.
    pub seq: u64,
    /// Microseconds since the first chunk.
    pub pts_us: u64,
    /// When it was captured, on the lending computer's clock.
    pub captured_unix_ms: u64,
    /// Chunks were lost or dropped just before this one (the capture fell behind, or the
    /// network did): a player starts its buffer again here.
    pub gap: bool,
    /// [`PCM_FRAME_BYTES`] bytes of [`AudioCodec::Pcm16`].
    pub data: Vec<u8>,
}

/// The lending computer's messages on the microphone's connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToListener {
    Refused {
        reason: RefuseReason,
        message: String,
    },
    Started(AudioStarted),
    Chunk(Chunk),
    Ended {
        reason: EndReason,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::frame::{decode, encode};

    #[test]
    fn messages_round_trip_and_a_chunk_fits() {
        let c = ToListener::Chunk(Chunk {
            seq: 7,
            pts_us: 140_000,
            captured_unix_ms: 1_763_200_000_123,
            gap: true,
            data: vec![0x55; PCM_FRAME_BYTES],
        });
        let bytes = encode(&c, MAX_MSG).unwrap();
        assert!(bytes.len() < MAX_MSG);
        assert_eq!(decode::<ToListener>(&bytes, MAX_MSG).unwrap(), c);
        let h = ToSharer::Hello {
            req: ListenRequest::default(),
        };
        assert_eq!(
            decode::<ToSharer>(&encode(&h, MAX_MSG).unwrap(), MAX_MSG).unwrap(),
            h
        );
        assert_eq!(AudioCodec::Pcm16.name(), "pcm_s16le");
        assert_eq!(PCM_FRAME_BYTES, 1920);
    }
}
