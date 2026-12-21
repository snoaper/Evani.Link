//! The screen stream on the link ([`link_proto::StreamKind::Screen`]).
//!
//! One two-way QUIC stream per conversation, opened by the side that asks:
//!
//! | Asker sends | The sharing side answers |
//! |---|---|
//! | [`ScreenRequest::Probe`] | one [`ScreenReply::Status`], then the stream ends |
//! | [`ScreenRequest::Announce`] | nothing (it tells the other side "I started / stopped sharing") |
//! | [`ScreenRequest::Watch`] | [`ScreenReply::Refused`], or [`ScreenReply::Started`] then pictures |
//!
//! While watching, the sharing side sends [`ScreenReply::Frame`] headers, each
//! followed by exactly `len` bytes of encoded picture (an H.264 Annex-B access unit
//! or one JPEG), and ends with [`ScreenReply::Ended`]. The watcher answers each
//! picture with [`WatcherMsg::Ack`]; the sharing side keeps at most
//! [`MAX_IN_FLIGHT`] pictures unanswered, so a slow link or a slow viewer lowers the
//! frame rate instead of building a queue (latency stays at a frame or two).
//!
//! Messages are the link's usual framing (4-byte big-endian length + postcard),
//! [`link_proto::frame`]. New enum variants go last.

use serde::{Deserialize, Serialize};

/// Largest screen message (not counting picture bytes, which follow raw).
pub const MAX_MSG: usize = 64 * 1024;
/// Largest encoded picture accepted (a 4K JPEG at high quality fits easily).
pub const MAX_PICTURE: usize = 24 * 1024 * 1024;
/// Pictures the sharing side may send before the watcher acknowledged them.
pub const MAX_IN_FLIGHT: u32 = 2;

/// How a picture is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Codec {
    /// H.264 (Constrained Baseline), Annex-B access units with start codes. Each key
    /// picture carries its SPS and PPS, so a decoder can start at any key picture.
    H264,
    /// Every picture is one baseline JPEG (no decoder state; the fallback).
    Jpeg,
}

impl Codec {
    /// The name used by the local API (`h264`, `jpeg`).
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Jpeg => "jpeg",
        }
    }

    pub fn from_name(s: &str) -> Option<Codec> {
        match s.trim().to_ascii_lowercase().as_str() {
            "h264" | "avc" => Some(Codec::H264),
            "jpeg" | "jpg" | "mjpeg" => Some(Codec::Jpeg),
            _ => None,
        }
    }
}

/// What a computer says about its screen sharing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareStatus {
    /// "Share this screen" is on.
    pub sharing: bool,
    /// The computer's name as it shows to the others.
    pub name: String,
    /// The shared screen's size in pixels (0 when not sharing or not known yet).
    pub width: u32,
    pub height: u32,
    /// Encodings this computer can send, best first.
    pub codecs: Vec<Codec>,
}

/// What the watcher wants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchRequest {
    /// Encodings the watcher can show, best first.
    pub codecs: Vec<Codec>,
    /// Pictures per second at most (1 to 60).
    pub max_fps: u32,
    /// The largest picture the watcher wants; the screen is scaled down to fit.
    pub max_width: u32,
    pub max_height: u32,
}

impl Default for WatchRequest {
    fn default() -> Self {
        WatchRequest {
            codecs: vec![Codec::H264, Codec::Jpeg],
            max_fps: 30,
            max_width: 1920,
            max_height: 1080,
        }
    }
}

impl WatchRequest {
    /// The same request with every number in its allowed range.
    pub fn clamped(&self) -> WatchRequest {
        WatchRequest {
            codecs: self.codecs.clone(),
            max_fps: self.max_fps.clamp(1, 60),
            max_width: self.max_width.clamp(160, 7680),
            max_height: self.max_height.clamp(120, 4320),
        }
    }
}

/// The first message on a screen stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenRequest {
    /// "Are you sharing your screen?"
    Probe,
    /// "Show me your screen."
    Watch(WatchRequest),
    /// "I just started (or stopped) sharing my screen." No answer.
    Announce(ShareStatus),
    /// Optional computer playback alongside an existing screen watch. Added last.
    Sound,
    /// Exchange two fixed audio choices for a mutually remembered Home pair.
    /// Older peers close the unknown request.
    HomeAudio,
}

/// Why the sharing side said no.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefuseReason {
    /// "Share this screen" is off on that computer.
    NotSharing,
    /// The asking computer is not on the paired list.
    NotPaired,
    /// The two computers are not on the same network (screen sharing is home-network only).
    NotSameNetwork,
    /// Too many computers are watching already.
    Busy,
    /// None of the watcher's encodings can be made here.
    NoCodec,
    /// The screen can't be captured (locked, a secure desktop, no display).
    CaptureFailed,
    /// The link between the two computers is not ready *right now* (reconnecting,
    /// or not yet on a direct path). It comes back by itself: ask again in a
    /// moment. Added last so the numbers of the older reasons stay as they were.
    LinkNotReady,
    /// Camera sharing (0.6.4): Windows' camera privacy settings on the sharing PC don't let
    /// Evani.Link use the camera. Stays no until a person changes that setting there; it is
    /// never worked around. Added last.
    Blocked,
}

impl RefuseReason {
    /// The local API's name.
    pub fn name(self) -> &'static str {
        match self {
            RefuseReason::NotSharing => "not_sharing",
            RefuseReason::NotPaired => "not_paired",
            RefuseReason::NotSameNetwork => "not_same_network",
            RefuseReason::Busy => "busy",
            RefuseReason::NoCodec => "no_codec",
            RefuseReason::CaptureFailed => "capture_failed",
            RefuseReason::LinkNotReady => "link_not_ready",
            RefuseReason::Blocked => "blocked",
        }
    }

    /// Asking again in a moment can work. `NotSharing`, `NotPaired` and `NoCodec`
    /// are answers about the two computers' settings and stay no until a person
    /// changes something; `NotSameNetwork` is final for a first request but a watch
    /// that was running treats it as a blip (see `fast::drive`).
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            RefuseReason::LinkNotReady | RefuseReason::Busy | RefuseReason::CaptureFailed
        )
    }
}

/// Why pictures stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndReason {
    /// "Share this screen" was turned off.
    SharingStopped,
    /// The screen can't be captured any more.
    CaptureFailed,
    /// Evani.Link on that computer is closing.
    Closing,
    /// Something else went wrong; the message says what.
    Error,
    /// Camera sharing (0.6.4): Windows' camera privacy settings on the sharing PC stopped
    /// the camera. Added last.
    Blocked,
}

impl EndReason {
    /// The local API's name.
    pub fn name(self) -> &'static str {
        match self {
            EndReason::SharingStopped => "sharing_stopped",
            EndReason::CaptureFailed => "capture_failed",
            EndReason::Closing => "closing",
            EndReason::Error => "error",
            EndReason::Blocked => "blocked",
        }
    }
}

/// The sharing side's messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenReply {
    /// The answer to [`ScreenRequest::Probe`].
    Status(ShareStatus),
    /// The answer to [`ScreenRequest::Watch`] when the answer is no.
    Refused {
        reason: RefuseReason,
        /// A plain sentence for the person watching.
        message: String,
    },
    /// The answer to [`ScreenRequest::Watch`] when pictures follow.
    Started {
        codec: Codec,
        width: u32,
        height: u32,
        fps: u32,
        /// For H.264, the WebCodecs codec string (`avc1.42E028`); empty for JPEG.
        codec_string: String,
    },
    /// One picture; exactly `len` bytes of it follow this message.
    Frame(FrameHeader),
    /// No more pictures.
    Ended { reason: EndReason, message: String },
}

/// One picture's details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameHeader {
    /// 1, 2, 3 ... in sending order.
    pub seq: u64,
    /// A key picture: a decoder can start here.
    pub key: bool,
    /// Microseconds since the first picture of this stream (WebCodecs timestamp).
    pub pts_us: u64,
    /// When the screen was captured, Unix milliseconds on the sharing computer's clock.
    pub captured_unix_ms: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes of picture that follow.
    pub len: u32,
}

/// The watcher's messages while pictures flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatcherMsg {
    /// The picture with this number arrived and was passed on.
    Ack { seq: u64 },
    /// Please send a key picture next (a decoder restarted).
    KeyPicture,
    /// Stop sending; the watcher is done.
    Stop,
}

// ---- The screen connection (`link_proto::SCREEN_ALPN`, from 0.4.0) ----
//
// The watcher opens its own QUIC connection to the sharing computer and one two-way
// "control" stream on it: [`FastToSharer::Hello`] first, answered by
// [`FastToWatcher::Refused`] or [`FastToWatcher::Started`]. Every picture then
// travels on a one-way stream of its own, opened by the sharing side: a
// [`FastHeader`] in the usual framing, exactly `len` bytes of picture, then the
// stream ends. A picture that is too late is given up (its stream is reset) instead
// of holding the next ones back, and the sharing side follows with a key picture.

/// The watcher's messages on a screen connection's control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FastToSharer {
    /// "Show me your screen." Always the first message.
    Hello { req: WatchRequest },
    /// For the round trip and the two clocks' difference: answered with
    /// [`FastToWatcher::Pong`]. `t_us` is the watcher's clock (Unix microseconds).
    Ping { id: u32, t_us: u64 },
    /// Pictures were lost: send a key picture next and give up everything on its
    /// way. `lost_since` is the first picture number the watcher did not get.
    KeyPicture { lost_since: u64 },
    /// The watcher is done.
    Stop,
}

/// What the sharing side says pictures will be, on a screen connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastStarted {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// For H.264, the WebCodecs codec string; empty for JPEG.
    pub codec_string: String,
    /// What makes the pictures, in plain words ("NVIDIA GeForce RTX 5080, direct").
    pub encoder: String,
    /// The pictures are made on the graphics card.
    pub hardware: bool,
}

/// The sharing side's messages on a screen connection's control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FastToWatcher {
    Refused {
        reason: RefuseReason,
        message: String,
    },
    Started(FastStarted),
    /// The answer to a ping: its `id` and `t_us` back, and the sharing computer's
    /// clock (Unix microseconds) when it answered.
    Pong {
        id: u32,
        t_us: u64,
        sharer_unix_us: u64,
    },
    Ended {
        reason: EndReason,
        message: String,
    },
}

/// One picture's details on a screen connection. All times are the sharing
/// computer's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastHeader {
    /// 1, 2, 3 ... in sending order; a number that never arrives was given up.
    pub seq: u64,
    pub key: bool,
    /// Microseconds since the first picture of this watch.
    pub pts_us: u64,
    /// When the screen showed this picture (Unix microseconds).
    pub captured_unix_us: u64,
    /// From then until the encoder had it (copy, pointer, scaling, colour).
    pub capture_us: u32,
    /// The encode itself.
    pub encode_us: u32,
    /// When this header was handed to the network (Unix microseconds).
    pub sent_unix_us: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes of picture that follow.
    pub len: u32,
    /// Nothing changed on the screen: the last picture again (steady rhythm).
    pub repeat: bool,
    /// Pictures not made because the network was behind, since the watch began.
    pub skipped: u32,
    /// Pictures given up on their way, since the watch began.
    pub dropped: u32,
}

/// Stream reset code: the sharing side gave this picture up (too late).
pub const RESET_LATE: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_messages_survive_framing() {
        let h = FastHeader {
            seq: 9,
            key: true,
            pts_us: 16_666,
            captured_unix_us: 1_700_000_000_000_000,
            capture_us: 280,
            encode_us: 2020,
            sent_unix_us: 1_700_000_000_003_000,
            width: 1920,
            height: 1080,
            len: 40_000,
            repeat: false,
            skipped: 2,
            dropped: 1,
        };
        let b = link_proto::frame::encode(&h, MAX_MSG).unwrap();
        assert_eq!(postcard::from_bytes::<FastHeader>(&b).unwrap(), h);
        let m = FastToSharer::KeyPicture { lost_since: 41 };
        let b = link_proto::frame::encode(&m, MAX_MSG).unwrap();
        assert_eq!(postcard::from_bytes::<FastToSharer>(&b).unwrap(), m);
    }

    #[test]
    fn codec_names_round_trip() {
        for c in [Codec::H264, Codec::Jpeg] {
            assert_eq!(Codec::from_name(c.name()), Some(c));
        }
        assert_eq!(Codec::from_name("vp9"), None);
    }

    #[test]
    fn watch_request_is_clamped() {
        let r = WatchRequest {
            codecs: vec![Codec::Jpeg],
            max_fps: 500,
            max_width: 1,
            max_height: 100_000,
        }
        .clamped();
        assert_eq!((r.max_fps, r.max_width, r.max_height), (60, 160, 4320));
    }

    #[test]
    fn messages_survive_framing() {
        let m = ScreenReply::Frame(FrameHeader {
            seq: 7,
            key: true,
            pts_us: 33_333,
            captured_unix_ms: 1,
            width: 1280,
            height: 720,
            len: 1000,
        });
        let b = link_proto::frame::encode(&m, MAX_MSG).unwrap();
        assert_eq!(postcard::from_bytes::<ScreenReply>(&b).unwrap(), m);
    }
}
