//! Evani.Link microphone sharing (0.6.4): let a paired computer on the home network use this
//! computer's microphone inside Evani.App (dictation, calls inside Evani), with no driver.
//!
//! | Module | What it does |
//! |---|---|
//! | [`proto`] | the messages: a look and an announcement on the link (stream kind `Audio`), the sound on a connection of its own (`evani-link-audio/1`) |
//! | [`capture`] | the microphone through cpal (WASAPI on Windows, Core Audio on macOS) or a test tone, as 20 ms chunks of 48 kHz mono |
//! | [`share`] | the lending side: off until "Allow peripherals" says so, the trust gate, one listening PC at a time |
//! | [`listen`] | the listening side: look, announce, listen |
//!
//! Rules: lent only while the agent's "Allow peripherals" is on for the listening computer;
//! only paired computers linked on the home network, checked before anything is read and every
//! second after; the microphone is open only while someone listens; Windows' microphone privacy
//! settings stay in charge (a refusal is said plainly, never worked around); nothing is recorded.
//!
//! Other apps (Teams, Zoom) don't see this microphone: that needs a virtual microphone driver,
//! a separate part (`link-vmic`) that reads the agent's `/v1/mic` stream. A Mac source plugs in
//! at [`capture`] (cpal's Core Audio host); the messages and the API stay the same.

pub mod capture;
pub mod listen;
pub mod playback;
pub mod proto;
pub mod share;

pub use capture::{CaptureError, MicSource, has_microphone};
pub use listen::{ListenError, ListenEvent, Listening, MicProbe, announce, listen, probe};
pub use proto::{
    AudioCodec, AudioStarted, Chunk, FRAME_SAMPLES, ListenRequest, MicStatus, PCM_FRAME_BYTES,
    SAMPLE_RATE,
};
pub use share::{MicAnnounceHook, MicConfig, MicShare};
