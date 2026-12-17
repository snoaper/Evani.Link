//! # link-transfer: chunked, resumable, checked transfers
//!
//! Evani.Link's own transfer engine (SPEC 6.4 "Gigabyte-scale transfer"; BUILD-PLAN
//! M6 and section 3.2, row "Transfer": built on the spike's disk-thread design,
//! `iroh-blobs` is not used). Job inputs and results (SPEC 5.2, 5.4; BUILD-PLAN M7)
//! and update packages (SPEC 3.4; BUILD-PLAN M9b) all travel through it.
//!
//! It does not depend on `link-core`: it works on an [`iroh::endpoint::Connection`]
//! the caller already has, and the caller's session has already done the pin check
//! and the handshake (SPEC 2.4, 3.1).
//!
//! ## Streams (SPEC 1.5 "Streams on the link")
//!
//! - One two-way stream per transfer, opened by the sender. It starts with the byte
//!   [`StreamKind::TransferControl`] and the 16-byte [`TransferId`], then carries
//!   framed [`Msg`]s ([`link_proto::write_frame`] with [`MAX_MANIFEST_FRAME`]):
//!   `TransferManifest` from the sender; `TransferHave` from the receiver (the
//!   pre-flight answer, or a decline with a plain sentence); later `TransferHave`s
//!   asking for chunks again; and `TransferComplete` from the receiver at the end.
//!   Either side sends `TransferComplete { ok: false }` to cancel or fail.
//! - Four to eight one-way streams per round, opened by the sender. Each starts with
//!   [`StreamKind::TransferChunks`] and the transfer ID, then carries chunks: an
//!   8-byte header (file number and chunk number, both u32 big-endian) and exactly
//!   the chunk's bytes (its length follows from the manifest).
//! - QUIC send priorities come from [`StreamKind::priority`], so the control
//!   stream (and the link's own control stream) never waits behind bulk data.
//!
//! ## Rounds
//!
//! Every `TransferHave` starts a round: the sender sends every chunk whose bit is
//! clear and drops the round before it. The receiver checks each chunk's BLAKE3
//! as it arrives, writes it into a partial file on its disk thread and records it
//! in the journal. When a file has all its chunks, it is read back from disk and
//! its whole-file hash checked; only then is it moved into place in one step. A
//! chunk that fails either check is asked for again in the next round; a file that
//! fails in three rounds fails the transfer with a plain sentence. After any
//! interruption the sender sends the manifest again and the receiver answers with
//! a fresh have-map from its journal and its cache, so only missing chunks travel.
//!
//! ## Wiring (for the agent)
//!
//! One [`TransferHub`] per agent. For each link, feed it the streams the link
//! accepts after reading their first byte ([`TransferHub::incoming_control`],
//! [`TransferHub::incoming_chunks`]), or let [`serve_incoming`] run the accept loop.
//! Send with [`TransferHub::send`]. A [`Gate`] per peer enforces "direct only"
//! (SPEC 6.3): when it refuses, data pauses at a chunk boundary and goes on when
//! it allows again.

mod cache;
pub mod courtesy;
mod disk;
mod error;
mod hub;
mod journal;
mod manifest;
pub mod names;
mod recv;
mod send;

use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

pub use cache::{Cache, CacheUsage, DEFAULT_CAP_BYTES, DEFAULT_MIN_FILE_BYTES};
pub use disk::{format_bytes, format_bytes_up, free_space};
pub use error::{Kind, Reason, TransferError, Words, from_wire, to_wire};
pub use hub::{
    ExpectedTransfers, FolderPolicy, HubConfig, HubEvent, Limits, ReceivePlan, ReceivePolicy,
    Received, TestHooks, TransferHub, TransferTask, serve_incoming,
};
pub use iroh::EndpointId;
pub use link_proto::{
    FileEntry, MAX_MANIFEST_FRAME, Msg, StreamKind, TransferId, TransferManifest, TransferPurpose,
};
pub use manifest::{
    DEFAULT_CHUNK_SIZE, HaveMap, Layout, MAX_CHUNK_SIZE, MAX_FILES, MIN_CHUNK_SIZE, Outgoing,
    check_structure, chunk_count, chunk_len, digest, new_transfer_id,
};
pub use send::SendReport;

/// Default number of one-way chunk streams per round (SPEC 6.4 proposes 4 to 8).
pub const DEFAULT_STREAMS: usize = 6;
/// Most chunk streams per round.
pub const MAX_STREAMS: usize = 8;
/// A file that fails its checks in this many rounds fails the transfer (SPEC 6.4).
pub const MAX_FAILURES_PER_FILE: u8 = 3;
/// Default free space kept on the receiver's disk beyond what a transfer needs
/// (BUILD-PLAN M6 robustness 8 asks for at least 512 MiB; this keeps 1 GiB).
pub const DEFAULT_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024;
/// Most items (files) in one transfer (BUILD-PLAN M6, robustness 8), checked by
/// the sender before hashing and by the receiver on arrival.
pub const MAX_ITEMS: usize = 100_000;
/// Most transfers one computer receives at once; one more is declined `busy`.
pub const MAX_INCOMING: usize = 16;

/// How often a paused transfer asks its gate again.
pub(crate) const PAUSE_POLL: Duration = Duration::from_millis(250);
/// Length of a chunk header on a chunk stream.
pub(crate) const CHUNK_HEADER_LEN: usize = 8;
/// How long the first bytes of a stream (kind, transfer ID, manifest) may take.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(60);

/// Stream stop and reset codes of the transfer streams.
pub(crate) mod stream_code {
    /// The transfer ended normally, or this round was replaced by a new one.
    pub const DONE: u32 = 0;
    /// No transfer with this ID is running here.
    pub const UNKNOWN: u32 = 1;
    /// The transfer was cancelled or failed.
    pub const CANCELLED: u32 = 2;
    /// The other side broke the transfer rules.
    pub const PROTOCOL: u32 = 3;
}

/// Decides whether transfer data may move right now (SPEC 6.3 "Direct only").
/// Asked before streams are opened and between chunks, on both ends. `Err` holds a
/// plain sentence shown while the transfer waits, such as "Waiting for a direct
/// path to Laptop B."
pub trait Gate: Send + Sync + 'static {
    fn may_send(&self) -> Result<(), String>;
}

/// A gate that always allows.
#[derive(Debug, Clone, Copy, Default)]
pub struct Open;

impl Gate for Open {
    fn may_send(&self) -> Result<(), String> {
        Ok(())
    }
}

impl<F> Gate for F
where
    F: Fn() -> Result<(), String> + Send + Sync + 'static,
{
    fn may_send(&self) -> Result<(), String> {
        self()
    }
}

/// The other computer of a transfer, as the caller's session knows it.
#[derive(Clone)]
pub struct Peer {
    /// Its device key (the Iroh endpoint ID).
    pub id: EndpointId,
    /// Its name, for sentences ("Laptop B").
    pub name: String,
    /// The path gate of the link to it.
    pub gate: Arc<dyn Gate>,
}

impl Peer {
    /// A peer with a gate that always allows.
    pub fn new(id: EndpointId, name: impl Into<String>) -> Self {
        Peer {
            id,
            name: name.into(),
            gate: Arc::new(Open),
        }
    }

    pub fn with_gate(mut self, gate: Arc<dyn Gate>) -> Self {
        self.gate = gate;
        self
    }
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("id", &self.id.fmt_short().to_string())
            .field("name", &self.name)
            .finish()
    }
}

/// Which way a transfer goes, seen from this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Sending,
    Receiving,
}

/// Where a transfer is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Hashing, checking names and disk space, waiting for the other side's answer.
    Preparing,
    /// Chunks are moving.
    Moving,
    /// Waiting at a chunk boundary; the sentence says why ("direct only", metered).
    Paused(String),
    /// Every chunk is here; whole-file checks and the moves into place.
    Finishing,
    Done,
    Failed(String),
}

/// Progress of one transfer, published on a watch channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub transfer: TransferId,
    pub direction: Direction,
    pub phase: Phase,
    pub total_bytes: u64,
    /// Receiver: bytes held and checked. Sender: bytes the receiver already held
    /// plus bytes sent in this round.
    pub done_bytes: u64,
    /// Bytes that crossed the link in this attempt (a chunk sent again counts again).
    pub moved_bytes: u64,
    /// Over the last three seconds.
    pub speed_bytes_per_sec: u64,
    pub files_total: u64,
    pub files_done: u64,
}

impl Progress {
    pub(crate) fn new(transfer: TransferId, direction: Direction) -> Self {
        Progress {
            transfer,
            direction,
            phase: Phase::Preparing,
            total_bytes: 0,
            done_bytes: 0,
            moved_bytes: 0,
            speed_bytes_per_sec: 0,
            files_total: 0,
            files_done: 0,
        }
    }

    /// Share done, from 0.0 to 1.0.
    pub fn fraction(&self) -> f64 {
        if self.total_bytes == 0 {
            return if self.phase == Phase::Done { 1.0 } else { 0.0 };
        }
        (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
    }
}

/// Speed over the last few seconds.
#[derive(Debug, Default)]
pub(crate) struct SpeedMeter {
    samples: VecDeque<(Instant, u64)>,
}

impl SpeedMeter {
    const WINDOW: Duration = Duration::from_secs(3);

    pub fn sample(&mut self, bytes: u64) -> u64 {
        let now = Instant::now();
        self.samples.push_back((now, bytes));
        while let Some(&(t, _)) = self.samples.front() {
            if now.duration_since(t) > Self::WINDOW && self.samples.len() > 2 {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        match (self.samples.front(), self.samples.back()) {
            (Some(&(t0, b0)), Some(&(t1, b1))) if t1 > t0 => {
                let secs = t1.duration_since(t0).as_secs_f64();
                (b1.saturating_sub(b0) as f64 / secs) as u64
            }
            _ => 0,
        }
    }
}

/// The 17 bytes that start a transfer stream: its kind and the transfer ID.
pub(crate) fn stream_header(kind: StreamKind, id: TransferId) -> [u8; 17] {
    let mut b = [0u8; 17];
    b[0] = kind as u8;
    b[1..].copy_from_slice(&id.0);
    b
}

/// Waits until the gate and the metered check allow data to move. Publishes the
/// pause sentence while waiting. Returns false if `stop` fired first.
pub(crate) async fn wait_until_allowed(
    gate: &dyn Gate,
    courtesy: &courtesy::Courtesy,
    paused: &std::sync::Mutex<Option<String>>,
    stop: &tokio_util::sync::CancellationToken,
) -> bool {
    loop {
        if stop.is_cancelled() {
            return false;
        }
        let refusal = gate.may_send().err().or_else(|| courtesy.metered_refusal());
        match refusal {
            None => {
                *paused.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return true;
            }
            Some(why) => {
                *paused.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
                tokio::select! {
                    _ = stop.cancelled() => return false,
                    _ = tokio::time::sleep(PAUSE_POLL) => {}
                }
            }
        }
    }
}

/// Test files go under the project's `.evani/tmp/link-transfer` (BUILD-PLAN
/// section 1 rule 6), or `$EVANI_LINK_TEST_DIR` if set.
#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> std::path::PathBuf {
    let base = std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.evani/tmp/link-transfer")
        });
    let dir = base.join("unit").join(name);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closures_are_gates() {
        let g = || Err::<(), _>("Waiting for a direct path to Laptop B.".to_string());
        assert!(g.may_send().is_err());
        assert!(Open.may_send().is_ok());
    }

    #[test]
    fn progress_fraction() {
        let mut p = Progress::new(TransferId([0; 16]), Direction::Receiving);
        assert_eq!(p.fraction(), 0.0);
        p.total_bytes = 200;
        p.done_bytes = 50;
        assert_eq!(p.fraction(), 0.25);
        p.done_bytes = 500;
        assert_eq!(p.fraction(), 1.0);
    }

    #[test]
    fn stream_header_layout() {
        let h = stream_header(StreamKind::TransferChunks, TransferId([9; 16]));
        assert_eq!(h[0], 3);
        assert_eq!(&h[1..], &[9; 16]);
    }
}
