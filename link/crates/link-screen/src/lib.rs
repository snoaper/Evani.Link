//! Evani.Link screen sharing: watch another paired computer's screen over the link.
//!
//! Everything travels on the existing Evani.Link connection between two paired
//! computers (Iroh QUIC, direct path, home network); there is no other network
//! service, server or runtime.
//!
//! | Module | What it does |
//! |---|---|
//! | [`proto`] | the screen stream's messages ([`link_proto::StreamKind::Screen`]) |
//! | [`capture`] | the screen (DXGI or GDI on Windows, ScreenCaptureKit on macOS) or a test pattern |
//! | [`decode`] | camera pictures back to pictures with Windows' own decoders (Media Foundation H.264, on the graphics card where it can; WIC for JPEG), for the PC that uses the other PC's camera |
//! | [`encode`] | H.264 on the graphics card only (NVIDIA directly, or any card through Media Foundation; Windows) and JPEG pictures (everywhere; picture mode) |
//! | [`quality`] | the sharing computer's choice: Best quality, Balanced or Low delay |
//! | [`make`] | one picture maker for every transport: all on the graphics card (NVIDIA, called directly), else in memory |
//! | [`share`] | "Share this screen" (off by default), the trust gate, the picture loop, pictures on a stream of the link (computers before 0.4.0) |
//! | [`fast`] | pictures on a screen connection of their own: one stream a picture, late pictures given up, reconnecting by itself, a summary once a second |
//! | [`watch`] | asking, announcing and watching from the other side (on the link) |
//! | [`wifi`] | while the real screen is watched, the Wi-Fi adapter stops looking for other networks (Windows' media streaming mode) |
//!
//! Rules: sharing is off until the owner turns it on, on each computer; only a
//! computer the agent's [`share::Gate`] accepts (paired, trusted, same network) gets
//! an answer, and it is checked before anything else is read; no audio, no remote
//! control, nothing is recorded.

pub mod capture;
#[cfg(windows)]
pub mod decode;
pub mod encode;
pub mod fast;
pub mod make;
pub mod proto;
pub mod quality;
pub mod share;
pub mod sound;
pub mod watch;
pub mod wifi;

pub use capture::Source;
pub use fast::{
    Dialer, FastEvent, FastWatching, GIVE_UP_AFTER, LINK_WAIT, LinkStats, PathCheck, PathFault,
    StallReason, watch_fast,
};
pub use proto::{
    Codec, EndReason, FastHeader, FastStarted, FrameHeader, RefuseReason, ShareStatus, WatchRequest,
};
pub use quality::Quality;
pub use share::{
    AnnounceHook, Gate, LendHook, RemoteViewHook, ScreenShare, ShareConfig, ShareKind,
};
pub use watch::{
    ProbeAnswer, Started, WatchError, WatchEvent, Watching, announce, announce_on, probe, probe_on,
    watch,
};
