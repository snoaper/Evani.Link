//! Evani.Link messages on the link.
//!
//! - [`wire`]: protocol 1, the spike's messages byte for byte. Only the `diag`
//!   commands use it, and the product refuses it (BUILD-PLAN M1, M2 check 5).
//! - [`msg`]: protocol 2, every message of `docs/SPEC.md` Appendix A except the
//!   deferred NAS ones, with all their fields. Types only: the behaviour lives in
//!   `link-core`, `link-transfer`, `link-jobs` and `link-update`.
//! - [`frame`]: the 4-byte length + postcard framing shared by both.
//!
//! Rule (BUILD-PLAN 3.4): a change to this crate is its own small `proto: ...`
//! commit, merged before the code that uses it. New enum variants go last, so the
//! numbers postcard gives the existing ones never change.

pub mod app;
pub mod assist;
pub mod frame;
pub mod msg;
pub mod wire;

pub use frame::{MAX_FRAME, MAX_MANIFEST_FRAME, read_frame, write_frame};
pub use msg::*;

/// Protocol 1: the spike's names, kept so `evani-link diag` can still talk to it.
pub mod v1 {
    /// QUIC application protocol name of the spike's link.
    pub const ALPN: &[u8] = b"evani-link/1";
    /// QUIC application protocol name of the spike's pairing.
    pub const PAIR_ALPN: &[u8] = b"evani-link-pair/1";
    /// Version of the spike's messages.
    pub const PROTOCOL_VERSION: u32 = 1;
}

/// QUIC application protocol name of the product link (BUILD-PLAN 3.2: `Hello`
/// grew, so the name moved on from the spike's `evani-link/1`).
pub const ALPN: &[u8] = b"evani-link/2";

/// QUIC application protocol name used only while pairing.
pub const PAIR_ALPN: &[u8] = b"evani-link-pair/2";

/// QUIC application protocol name of a screen connection (`link-screen`, from 0.4.0):
/// its own connection between two paired computers that carries only one screen's
/// pictures, so a late picture never waits behind the link's other streams. Answered
/// only for pinned keys, like the product link.
pub const SCREEN_ALPN: &[u8] = b"evani-link-screen/1";

/// QUIC application protocol name of a camera connection (`link-screen` with a camera
/// source, from 0.6.4): its own connection between two paired computers on the home
/// network that carries only one camera's pictures, opened by the PC whose call app uses
/// the camera. Answered only for pinned keys, and only on the home network.
pub const CAMERA_ALPN: &[u8] = b"evani-link-camera/1";

/// QUIC application protocol name of a microphone connection (0.6.4): its own connection
/// between two paired computers on the home network that carries only one microphone's
/// sound, opened by the PC where someone listens (inside Evani.App), closed when they stop.
/// Answered only for pinned keys, and only on the home network.
pub const AUDIO_ALPN: &[u8] = b"evani-link-audio/1";

/// Version of the messages on the link. Sent in `Hello` and `PairVersion`.
pub const PROTOCOL_VERSION: u32 = 2;

/// The first byte on every stream a protocol 2 link opens, so the side that
/// accepts it knows where to hand it (SPEC 1.5, "Streams on the link").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StreamKind {
    /// The one long-lived, two-way control stream (highest priority).
    Control = 0,
    /// One two-way stream per job: progress, log lines, heartbeat, cancel.
    Job = 1,
    /// One two-way stream per transfer: manifest, have-map, completion.
    TransferControl = 2,
    /// One-way streams carrying chunk ranges of a transfer.
    TransferChunks = 3,
    /// A signed update package.
    Update = 4,
    /// Screen sharing (`link-screen`): a look at whether the other computer shares its
    /// screen, a request to watch it and the pictures that follow, or a note that
    /// sharing was turned on or off.
    Screen = 5,
    /// Shared keyboard and mouse, and "Paste from" (`link-input`): a control session
    /// (keys, buttons, enter and leave; pointer moves travel as datagrams), an
    /// announcement of what was copied, or a request for the copied content.
    Input = 6,
    /// App messages between two Evani.Apps (0.6.0, [`app`]): one two-way stream per
    /// delivery round, opened by the sending computer, carrying [`app::AppFrame`]s.
    App = 7,
    /// Camera sharing (0.6.4): a look at whether the other computer lets this one use its
    /// camera, or a note that it was switched on or off (the screen stream's `Probe` and
    /// `Announce` messages). The camera's pictures never travel on the link itself: they
    /// have a connection of their own ([`CAMERA_ALPN`]).
    Camera = 8,
    /// Microphone sharing (0.6.4): a look at whether the other computer lets this one use its
    /// microphone, or a note that it was switched on or off. The sound never travels on the
    /// link itself: it has a connection of its own ([`AUDIO_ALPN`]).
    Audio = 9,
}

impl StreamKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0 => StreamKind::Control,
            1 => StreamKind::Job,
            2 => StreamKind::TransferControl,
            3 => StreamKind::TransferChunks,
            4 => StreamKind::Update,
            5 => StreamKind::Screen,
            6 => StreamKind::Input,
            7 => StreamKind::App,
            8 => StreamKind::Camera,
            9 => StreamKind::Audio,
            _ => return None,
        })
    }

    /// QUIC send priority: higher numbers go first. Control never waits behind bulk data.
    pub fn priority(&self) -> i32 {
        match self {
            StreamKind::Control => 100,
            // Keys and clicks must never wait behind pictures or files.
            StreamKind::Input => 90,
            StreamKind::Job => 50,
            // Small, ordered app messages go before file data.
            StreamKind::App => 45,
            StreamKind::TransferControl => 40,
            // Live pictures go before bulk file data, so a transfer never stalls them.
            StreamKind::Screen | StreamKind::Camera | StreamKind::Audio => 30,
            StreamKind::TransferChunks | StreamKind::Update => 0,
        }
    }
}

/// QUIC close codes. Protocol 1 used 0 to 6 with the same meanings.
pub mod close_code {
    /// Normal end.
    pub const DONE: u32 = 0;
    /// Anything else went wrong.
    pub const ERROR: u32 = 1;
    /// App versions differ (SPEC 3.2, `version_mismatch`).
    pub const VERSION_MISMATCH: u32 = 2;
    /// "Direct only" is on and no direct path could be made, or a relay was selected.
    pub const NO_DIRECT_PATH: u32 = 3;
    /// A file arrived but its checksum did not match.
    pub const CHECKSUM_MISMATCH: u32 = 4;
    /// The other computer's key is not on the paired list (SPEC 2.4, check 2).
    pub const NOT_PAIRED: u32 = 5;
    /// Pairing failed: the codes did not match, or the code ran out.
    pub const PAIRING_FAILED: u32 = 6;
    /// The link protocol differs (protocol 1 against protocol 2).
    pub const PROTOCOL_MISMATCH: u32 = 7;
    /// The other side closed a duplicate connection (both dialled at once).
    pub const DUPLICATE: u32 = 8;
    /// The other side said goodbye (sleeping, updating, quitting).
    pub const GOODBYE: u32 = 9;
    /// The account proof failed (SPEC 3.1 step 5).
    pub const ACCOUNT: u32 = 10;
    /// The other computer removed this pairing (SPEC 2.5).
    pub const UNPAIRED: u32 = 11;
    /// A message broke the rules of the current link state.
    pub const PROTOCOL_VIOLATION: u32 = 12;
    /// The handshake did not finish within its 30 s limit (plan 1.1 robustness 1).
    pub const HANDSHAKE_TIMEOUT: u32 = 13;
    /// The other side uses this computer's own device key (plan 1.1 robustness 9).
    pub const SAME_IDENTITY: u32 = 14;
    /// "Same network only" (0.6.1): the path is not on the closing computer's home
    /// network (a relay, the internet, or another subnet).
    pub const NOT_ON_THIS_NETWORK: u32 = 15;
}

#[cfg(test)]
mod stream_kind_tests {
    use super::*;

    /// Every kind reads back from its own byte, the numbers never move (postcard and the
    /// first byte of every stream depend on them), and an unknown byte is refused.
    #[test]
    fn stream_kinds_keep_their_numbers() {
        let all = [
            (StreamKind::Control, 0),
            (StreamKind::Job, 1),
            (StreamKind::TransferControl, 2),
            (StreamKind::TransferChunks, 3),
            (StreamKind::Update, 4),
            (StreamKind::Screen, 5),
            (StreamKind::Input, 6),
            (StreamKind::App, 7),
            (StreamKind::Camera, 8),
            (StreamKind::Audio, 9),
        ];
        for (k, n) in all {
            assert_eq!(k as u8, n);
            assert_eq!(StreamKind::from_byte(n), Some(k));
        }
        assert_eq!(StreamKind::from_byte(10), None);
        assert_eq!(StreamKind::Camera.priority(), StreamKind::Screen.priority());
        assert_eq!(StreamKind::Audio.priority(), StreamKind::Screen.priority());
        assert_ne!(CAMERA_ALPN, SCREEN_ALPN);
        let alpns = [
            ALPN,
            PAIR_ALPN,
            SCREEN_ALPN,
            CAMERA_ALPN,
            AUDIO_ALPN,
            v1::ALPN,
            v1::PAIR_ALPN,
        ];
        for (i, a) in alpns.iter().enumerate() {
            for b in &alpns[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
