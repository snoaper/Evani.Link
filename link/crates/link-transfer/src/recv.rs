//! Receiving one transfer (SPEC 6.4 "Pre-flight", "Receiving", "Resume", "Finish";
//! SPEC 8 "Out of disk" and "Chunk fails its hash"; BUILD-PLAN M6).
//!
//! Tasks of one incoming transfer:
//! - the coordinator (this module's [`run`]): pre-flight, rounds, have-maps, the end;
//! - a control reader, so a message is never lost half-read when the coordinator
//!   looks elsewhere;
//! - one reader per chunk stream: reads a chunk, claims it (a chunk already held or
//!   on its way to disk is dropped) and queues it for the disk thread; the gate is
//!   asked between chunks, and a refusal stops reading, which QUIC's flow control
//!   passes back to the sender;
//! - the disk thread (the spike's design): checks each chunk's hash, writes it into
//!   the file's partial file, records it in the journal;
//! - one blocking task per finished file: reads it back, checks every chunk and the
//!   whole-file hash, then moves it into place in one step.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use iroh::endpoint::{ReadExactError, RecvStream, SendStream, VarInt};
use link_proto::{
    FileEntry, MAX_MANIFEST_FRAME, Msg, TransferHave, TransferId, TransferManifest,
    TransferPurpose, frame::FrameError, read_frame, write_frame,
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    CHUNK_HEADER_LEN, Gate, MAX_FAILURES_PER_FILE, Peer, Phase, Progress, START_TIMEOUT,
    SpeedMeter, TransferError,
    cache::Cache,
    disk::{self, format_bytes, format_bytes_up, is_disk_full},
    error::{Reason, Words, from_wire, to_wire},
    hub::{HubShared, Received, TestHooks, TransferHub},
    journal::{Journal, Record},
    manifest::{HaveMap, Layout, check_structure, chunk_len, digest, read_full},
    names, stream_code, wait_until_allowed,
};

/// Chunks queued for the disk thread (32 MiB at 4 MiB chunks).
const DISK_QUEUE: usize = 8;
/// How often progress is published.
const TICK: Duration = Duration::from_millis(500);

pub(crate) struct RecvJob {
    pub shared: Arc<HubShared>,
    pub peer: Peer,
    pub id: TransferId,
    pub send: SendStream,
    pub recv: RecvStream,
    pub chunks: mpsc::Receiver<RecvStream>,
    pub cancel: CancellationToken,
    pub cancel_reason: Arc<Mutex<Option<String>>>,
    pub interrupt: CancellationToken,
    pub progress: watch::Sender<Progress>,
}

/// Chunks held, and chunks on their way to disk.
struct Book {
    held: HaveMap,
    busy: HaveMap,
}

impl Book {
    /// True if the chunk is neither held nor already on its way: the caller takes it.
    fn claim(&mut self, g: u64) -> bool {
        if self.held.get(g) || self.busy.get(g) {
            false
        } else {
            self.busy.set(g);
            true
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum DiskJob {
    Chunk { file: u32, chunk: u32, data: Bytes },
    Verify(u32),
}

enum Verify {
    Done,
    Bad(Vec<u32>),
    Mismatch,
    DiskFull,
    Error(String),
}

enum Event {
    ChunkOk { file: u32, chunk: u32 },
    ChunkBad { file: u32, chunk: u32 },
    Verified { file: u32, outcome: Verify },
    DiskFull,
    Local(String),
    Protocol(String),
}

/// How a transfer ends, and so what is said and kept.
enum End {
    Complete,
    /// For good: the partial files go.
    Failed(Reason, String),
    Protocol(String),
    /// This computer could not write (`write_failed`).
    Local(String),
    /// Out of disk mid-transfer (or below the spare-space reserve): what arrived
    /// is kept for later.
    DiskFull,
    /// Cancelled here on purpose.
    CancelledHere,
    /// The sender cancelled or failed (its sentence, with its tag if it sent one).
    CancelledThere(String),
    /// The link dropped, the hub stopped, or nothing arrived for too long: kept
    /// for resuming.
    Interrupted(Reason, String),
}

/// Free space where `path` is, as a test hook may pretend (a synthetic quota,
/// BUILD-PLAN M6 check 14), else as the system says.
pub(crate) fn free_space_seen(hooks: Option<&Arc<dyn TestHooks>>, path: &Path) -> Option<u64> {
    if let Some(h) = hooks
        && let Some(v) = h.free_space(path)
    {
        return v;
    }
    disk::free_space(path)
}

/// "Laptop B could not save "a.bin" (Access is denied.)…" (`write_failed`).
fn write_failed(me: &str, path: &str, e: impl std::fmt::Display) -> String {
    Reason::WriteFailed.sentence(&Words {
        receiver: me.to_string(),
        file: format!("{path:?}"),
        detail: e.to_string().trim_end_matches('.').to_string(),
        ..Default::default()
    })
}

/// Where a file of the transfer goes.
pub(crate) fn dest_path(dest: &Path, rel: &str) -> PathBuf {
    let mut p = dest.to_path_buf();
    for name in rel.split('/') {
        p.push(name);
    }
    p
}

struct DiskCtx {
    manifest: Arc<TransferManifest>,
    staging: PathBuf,
    dest: PathBuf,
    me: String,
    journal: Arc<Mutex<Journal>>,
    events: mpsc::UnboundedSender<Event>,
    hooks: Option<Arc<dyn TestHooks>>,
    cache: Option<Arc<Cache>>,
    rt: tokio::runtime::Handle,
    /// Free space kept on the staging disk beyond every chunk written
    /// (robustness 8: the spare-space reserve).
    headroom: u64,
}

impl DiskCtx {
    fn part(&self, file: u32) -> PathBuf {
        part_path(&self.staging, file)
    }
}

fn part_path(staging: &Path, file: u32) -> PathBuf {
    staging.join(format!("f{file}.part"))
}

/// What an earlier attempt left behind.
struct Resume {
    fresh: bool,
    held: HaveMap,
    done: Vec<bool>,
}

/// Reads the journal of an earlier attempt and checks it against the disk: a
/// finished file must still be in place with its size, and a partial file must be
/// long enough for every chunk the journal claims (SPEC 6.4 "Resume").
fn load_resume(
    m: &TransferManifest,
    layout: &Layout,
    staging: &Path,
    dest: &Path,
    digest: &[u8; 32],
) -> Resume {
    let files = m.files.len();
    let mut held = HaveMap::new(layout.total_chunks);
    let mut done = vec![false; files];
    let Some(records) = Journal::read_existing(staging, digest) else {
        return Resume {
            fresh: true,
            held,
            done,
        };
    };
    let valid = |file: u32, chunk: u32| {
        (file as usize) < files && u64::from(chunk) < layout.chunks_of(file as usize)
    };
    for r in records {
        match r {
            Record::ChunkOk { file, chunk } if valid(file, chunk) => {
                held.set(layout.global(file as usize, u64::from(chunk)));
            }
            Record::ChunkBad { file, chunk } if valid(file, chunk) => {
                held.clear(layout.global(file as usize, u64::from(chunk)));
            }
            Record::FileDone { file } if (file as usize) < files => done[file as usize] = true,
            _ => {}
        }
    }
    let cs = m.chunk_size;
    for (f, entry) in m.files.iter().enumerate() {
        let range = layout.range_of(f);
        if done[f] {
            let in_place = std::fs::metadata(dest_path(dest, &entry.path))
                .map(|md| md.is_file() && md.len() == entry.size)
                .unwrap_or(false);
            for g in range {
                if in_place {
                    held.set(g);
                } else {
                    held.clear(g);
                }
            }
            done[f] = in_place;
            continue;
        }
        let part_len = std::fs::metadata(part_path(staging, f as u32))
            .map(|md| md.len())
            .unwrap_or(0);
        for (c, g) in range.enumerate() {
            let end = c as u64 * u64::from(cs) + chunk_len(entry.size, cs, c as u64);
            if held.get(g) && end > part_len {
                held.clear(g);
            }
        }
    }
    Resume {
        fresh: false,
        held,
        done,
    }
}

/// Copies a cached file into a partial file, checking every chunk on the way.
/// Returns the chunks that are now held and whether any did not match.
fn copy_from_cache(
    blob: &Path,
    part: &Path,
    entry: &FileEntry,
    cs: u32,
    already: &[bool],
) -> io::Result<(Vec<u32>, bool)> {
    let mut src = File::open(blob)?;
    let mut dst = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(part)?;
    let mut buf = vec![0u8; entry.size.min(u64::from(cs)) as usize];
    let mut good = Vec::new();
    let mut mismatch = false;
    for (c, want) in entry.chunks.iter().enumerate() {
        let len = chunk_len(entry.size, cs, c as u64) as usize;
        let n = read_full(&mut src, &mut buf[..len])?;
        if n < len {
            mismatch = true;
            break;
        }
        if already.get(c).copied().unwrap_or(false) {
            continue;
        }
        if blake3::hash(&buf[..len]).as_bytes() != want {
            mismatch = true;
            continue;
        }
        dst.seek(SeekFrom::Start(c as u64 * u64::from(cs)))?;
        dst.write_all(&buf[..len])?;
        good.push(c as u32);
    }
    Ok((good, mismatch))
}

/// The disk thread: checks and writes chunks; starts the whole-file checks.
fn disk_loop(mut rx: mpsc::Receiver<DiskJob>, ctx: Arc<DiskCtx>) {
    let cs = u64::from(ctx.manifest.chunk_size);
    let mut handles: HashMap<u32, File> = HashMap::new();
    while let Some(job) = rx.blocking_recv() {
        match job {
            DiskJob::Chunk { file, chunk, data } => {
                let Some(entry) = ctx.manifest.files.get(file as usize) else {
                    continue;
                };
                let Some(want) = entry.chunks.get(chunk as usize) else {
                    continue;
                };
                if blake3::hash(&data).as_bytes() != want {
                    let _ = ctx.events.send(Event::ChunkBad { file, chunk });
                    continue;
                }
                let offset = u64::from(chunk) * cs;
                // Robustness 8: the spare-space reserve. A chunk that would take the
                // disk below it is not written; the transfer stops at this chunk
                // boundary with `no_space` and keeps its journal for later.
                // What the write adds to the disk: the partial file grows to the
                // chunk's end (a chunk that arrives ahead of earlier ones grows it
                // past the gap too); a chunk written again inside it adds nothing.
                let current_len = handles
                    .get(&file)
                    .and_then(|f| f.metadata().ok())
                    .or_else(|| std::fs::metadata(ctx.part(file)).ok())
                    .map_or(0, |m| m.len());
                let growth = (offset + data.len() as u64).saturating_sub(current_len);
                if growth > 0
                    && let Some(free) = free_space_seen(ctx.hooks.as_ref(), &ctx.staging)
                    && free < ctx.headroom.saturating_add(growth)
                {
                    let _ = ctx.events.send(Event::DiskFull);
                    continue;
                }
                if handles.len() >= 32 && !handles.contains_key(&file) {
                    handles.clear();
                }
                let written = (|| -> io::Result<()> {
                    let f = match handles.entry(file) {
                        std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                        std::collections::hash_map::Entry::Vacant(v) => v.insert(
                            OpenOptions::new()
                                .create(true)
                                .write(true)
                                .truncate(false)
                                .open(ctx.part(file))?,
                        ),
                    };
                    f.seek(SeekFrom::Start(offset))?;
                    f.write_all(&data)
                })();
                match written {
                    Ok(()) => {}
                    Err(e) if is_disk_full(&e) => {
                        handles.remove(&file);
                        let _ = ctx.events.send(Event::DiskFull);
                        continue;
                    }
                    Err(e) => {
                        handles.remove(&file);
                        let _ =
                            ctx.events
                                .send(Event::Local(write_failed(&ctx.me, &entry.path, e)));
                        continue;
                    }
                }
                {
                    // Flushed to the OS at once, so a killed process keeps it.
                    let mut j = lock(&ctx.journal);
                    let _ = j.append(Record::ChunkOk { file, chunk });
                    let _ = j.flush();
                }
                if let Some(h) = &ctx.hooks {
                    h.after_chunk_written(
                        &entry.path,
                        chunk,
                        &ctx.part(file),
                        offset,
                        data.len() as u64,
                    );
                }
                let _ = ctx.events.send(Event::ChunkOk { file, chunk });
            }
            DiskJob::Verify(file) => {
                handles.remove(&file);
                let _ = lock(&ctx.journal).flush();
                let ctx2 = ctx.clone();
                ctx.rt.spawn_blocking(move || {
                    let outcome =
                        std::panic::catch_unwind(AssertUnwindSafe(|| verify_file(&ctx2, file)))
                            .unwrap_or_else(|_| {
                                Verify::Error(format!(
                                    "{} stopped unexpectedly while checking a file.",
                                    ctx2.me
                                ))
                            });
                    let _ = ctx2.events.send(Event::Verified { file, outcome });
                });
            }
        }
    }
    let _ = lock(&ctx.journal).sync();
}

/// Reads a finished partial file back from disk, checks every chunk and the
/// whole-file hash, then moves it into place in one step (SPEC 6.4 "Finish").
fn verify_file(ctx: &DiskCtx, file: u32) -> Verify {
    let Some(entry) = ctx.manifest.files.get(file as usize) else {
        return Verify::Error("A file number was out of range.".into());
    };
    let cs = ctx.manifest.chunk_size;
    let part = ctx.part(file);
    let result = (|| -> io::Result<Verify> {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)?;
        if f.metadata()?.len() > entry.size {
            f.set_len(entry.size)?;
        }
        let mut buf = vec![0u8; entry.size.min(u64::from(cs)) as usize];
        let mut whole = blake3::Hasher::new();
        let mut bad = Vec::new();
        for (c, want) in entry.chunks.iter().enumerate() {
            let len = chunk_len(entry.size, cs, c as u64) as usize;
            let n = read_full(&mut f, &mut buf[..len])?;
            if n < len {
                bad.extend(c as u32..entry.chunks.len() as u32);
                break;
            }
            whole.update(&buf[..len]);
            if blake3::hash(&buf[..len]).as_bytes() != want {
                bad.push(c as u32);
            }
        }
        if !bad.is_empty() {
            let mut j = lock(&ctx.journal);
            for &chunk in &bad {
                j.append(Record::ChunkBad { file, chunk })?;
            }
            j.flush()?;
            return Ok(Verify::Bad(bad));
        }
        if whole.finalize().as_bytes() != &entry.blake3 {
            return Ok(Verify::Mismatch);
        }
        // The file's bytes are on disk before its "done" record is even written, so
        // the record never outlives the data after a power cut; the journal itself
        // needs no sync here (one disk sync per file, not two).
        f.sync_all()?;
        drop(f);
        disk::apply_mode(&part, entry.mode)?;
        let dest = dest_path(&ctx.dest, &entry.path);
        disk::move_into_place(&part, &dest)?;
        {
            let mut j = lock(&ctx.journal);
            j.append(Record::FileDone { file })?;
            j.flush()?;
        }
        if let Some(cache) = &ctx.cache
            && let Err(e) = cache.insert_from(&entry.blake3, entry.size, &dest)
        {
            tracing::warn!("could not keep {} in the cache: {e}", entry.path);
        }
        Ok(Verify::Done)
    })();
    match result {
        Ok(v) => v,
        Err(e) if is_disk_full(&e) => Verify::DiskFull,
        Err(e) => Verify::Error(write_failed(&ctx.me, &entry.path, e)),
    }
}

/// What a chunk-stream reader shares with the coordinator.
struct ReaderCtx {
    manifest: Arc<TransferManifest>,
    layout: Layout,
    book: Arc<Mutex<Book>>,
    disk: mpsc::Sender<DiskJob>,
    events: mpsc::UnboundedSender<Event>,
    moved: AtomicU64,
    gate: Arc<dyn Gate>,
    shared: Arc<HubShared>,
    paused: Mutex<Option<String>>,
    stop: CancellationToken,
    peer_name: String,
}

/// Reads chunks from one chunk stream until it ends.
async fn read_chunks(mut recv: RecvStream, ctx: Arc<ReaderCtx>) {
    let cs = ctx.manifest.chunk_size;
    loop {
        // "Direct only" and the metered pause, between chunks (SPEC 6.3, 6.4).
        if !wait_until_allowed(
            ctx.gate.as_ref(),
            &ctx.shared.courtesy,
            &ctx.paused,
            &ctx.stop,
        )
        .await
        {
            break;
        }
        let mut hdr = [0u8; CHUNK_HEADER_LEN];
        let read = tokio::select! {
            _ = ctx.stop.cancelled() => break,
            r = recv.read_exact(&mut hdr) => r,
        };
        match read {
            Ok(()) => {}
            Err(ReadExactError::FinishedEarly(0)) => break,
            Err(ReadExactError::FinishedEarly(_)) => {
                let _ = ctx.events.send(Event::Protocol(format!(
                    "{} sent a damaged chunk header.",
                    ctx.peer_name
                )));
                break;
            }
            // Reset (a round replaced by a newer one) or the link lost: not an
            // error here; the control stream tells the real story.
            Err(ReadExactError::ReadError(_)) => break,
        }
        let file = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let chunk = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let Some(entry) = ctx.manifest.files.get(file as usize) else {
            let _ = ctx.events.send(Event::Protocol(format!(
                "{} sent a chunk of a file that isn't in the transfer.",
                ctx.peer_name
            )));
            break;
        };
        if u64::from(chunk) >= ctx.layout.chunks_of(file as usize) {
            let _ = ctx.events.send(Event::Protocol(format!(
                "{} sent a chunk that isn't in the file \"{}\".",
                ctx.peer_name, entry.path
            )));
            break;
        }
        let len = chunk_len(entry.size, cs, u64::from(chunk)) as usize;
        let mut buf = vec![0u8; len];
        let read = tokio::select! {
            _ = ctx.stop.cancelled() => break,
            r = recv.read_exact(&mut buf) => r,
        };
        if read.is_err() {
            // Cut off mid-chunk: dropped; it is asked for again if needed.
            break;
        }
        ctx.shared.courtesy.speed.take(len as u64).await;
        ctx.moved.fetch_add(len as u64, Ordering::Relaxed);
        let g = ctx.layout.global(file as usize, u64::from(chunk));
        let claimed = lock(&ctx.book).claim(g);
        if claimed
            && ctx
                .disk
                .send(DiskJob::Chunk {
                    file,
                    chunk,
                    data: Bytes::from(buf),
                })
                .await
                .is_err()
        {
            break;
        }
    }
    let _ = recv.stop(VarInt::from_u32(stream_code::DONE));
}

/// The coordinator's view of the transfer.
struct State {
    layout: Layout,
    sizes: Vec<u64>,
    paths: Vec<String>,
    chunk_size: u32,
    book: Arc<Mutex<Book>>,
    done: Vec<bool>,
    verifying: Vec<bool>,
    verifying_count: usize,
    due: Vec<u32>,
    failures: Vec<u8>,
    failed_this_round: Vec<bool>,
    held_per_file: Vec<u64>,
    held_bytes: u64,
    requested: HaveMap,
    round_pending: u64,
    rounds: u32,
    files_done: u64,
    last_activity: Instant,
}

enum Next {
    Wait,
    Complete,
    NewRound,
}

impl State {
    fn new(m: &TransferManifest, layout: Layout, book: Arc<Mutex<Book>>, done: Vec<bool>) -> State {
        let files = m.files.len();
        let mut held_per_file = vec![0u64; files];
        let mut held_bytes = 0u64;
        let mut requested = HaveMap::new(layout.total_chunks);
        let mut round_pending = 0;
        {
            let b = lock(&book);
            for (f, entry) in m.files.iter().enumerate() {
                for (c, g) in layout.range_of(f).enumerate() {
                    if b.held.get(g) {
                        held_per_file[f] += 1;
                        held_bytes += chunk_len(entry.size, m.chunk_size, c as u64);
                    } else if !done[f] {
                        requested.set(g);
                        round_pending += 1;
                    }
                }
            }
        }
        let files_done = done.iter().filter(|d| **d).count() as u64;
        let mut st = State {
            layout,
            sizes: m.files.iter().map(|f| f.size).collect(),
            paths: m.files.iter().map(|f| f.path.clone()).collect(),
            chunk_size: m.chunk_size,
            book,
            done,
            verifying: vec![false; files],
            verifying_count: 0,
            due: Vec::new(),
            failures: vec![0; files],
            failed_this_round: vec![false; files],
            held_per_file,
            held_bytes,
            requested,
            round_pending,
            rounds: 1,
            files_done,
            last_activity: Instant::now(),
        };
        for f in 0..files {
            st.check_due(f);
        }
        st
    }

    fn len_of(&self, f: usize, c: u64) -> u64 {
        chunk_len(self.sizes[f], self.chunk_size, c)
    }

    /// Queues a file for its whole-file check once every chunk is held.
    fn check_due(&mut self, f: usize) {
        if !self.done[f] && !self.verifying[f] && self.held_per_file[f] == self.layout.chunks_of(f)
        {
            self.verifying[f] = true;
            self.verifying_count += 1;
            self.due.push(f as u32);
        }
    }

    fn resolve(&mut self, g: u64) {
        if self.requested.get(g) {
            self.requested.clear(g);
            self.round_pending -= 1;
        }
    }

    /// Counts a failure of file `f`, once per round (SPEC 6.4: "A file that fails
    /// three times fails the transfer").
    fn note_failure(&mut self, f: usize, me: &str, peer: &str) -> Option<End> {
        if self.failed_this_round[f] {
            return None;
        }
        self.failed_this_round[f] = true;
        self.failures[f] = self.failures[f].saturating_add(1);
        if self.failures[f] >= MAX_FAILURES_PER_FILE {
            return Some(End::Failed(
                Reason::HashFailed,
                Reason::HashFailed.sentence(&Words {
                    receiver: me.to_string(),
                    sender: peer.to_string(),
                    file: format!("\"{}\"", self.paths[f]),
                    ..Default::default()
                }),
            ));
        }
        None
    }

    fn on_event(&mut self, ev: Event, me: &str, peer: &str) -> Option<End> {
        self.last_activity = Instant::now();
        match ev {
            Event::ChunkOk { file, chunk } => {
                let f = file as usize;
                let g = self.layout.global(f, u64::from(chunk));
                let newly = {
                    let mut b = lock(&self.book);
                    b.busy.clear(g);
                    let newly = !b.held.get(g);
                    b.held.set(g);
                    newly
                };
                if newly {
                    self.held_per_file[f] += 1;
                    self.held_bytes += self.len_of(f, u64::from(chunk));
                }
                self.resolve(g);
                self.check_due(f);
                None
            }
            Event::ChunkBad { file, chunk } => {
                let f = file as usize;
                let g = self.layout.global(f, u64::from(chunk));
                lock(&self.book).busy.clear(g);
                self.resolve(g);
                self.note_failure(f, me, peer)
            }
            Event::Verified { file, outcome } => {
                let f = file as usize;
                if self.verifying[f] {
                    self.verifying[f] = false;
                    self.verifying_count -= 1;
                }
                match outcome {
                    Verify::Done => {
                        if !self.done[f] {
                            self.done[f] = true;
                            self.files_done += 1;
                        }
                        None
                    }
                    Verify::Bad(chunks) => {
                        {
                            let mut b = lock(&self.book);
                            for c in &chunks {
                                let g = self.layout.global(f, u64::from(*c));
                                if b.held.get(g) {
                                    b.held.clear(g);
                                    self.held_per_file[f] -= 1;
                                    self.held_bytes -=
                                        chunk_len(self.sizes[f], self.chunk_size, u64::from(*c));
                                }
                            }
                        }
                        self.note_failure(f, me, peer)
                    }
                    Verify::Mismatch => Some(End::Failed(
                        Reason::HashFailed,
                        format!(
                            "The file \"{}\" from {peer} does not match its own checksum, so the \
                         transfer stopped.",
                            self.paths[f]
                        ),
                    )),
                    Verify::DiskFull => Some(End::DiskFull),
                    Verify::Error(s) => Some(End::Local(s)),
                }
            }
            Event::DiskFull => Some(End::DiskFull),
            Event::Local(s) => Some(End::Local(s)),
            Event::Protocol(s) => Some(End::Protocol(s)),
        }
    }

    /// What happens next: wait, finish, or start a new round asking for every chunk
    /// not yet held.
    fn next(&mut self) -> Next {
        if self.round_pending > 0 || self.verifying_count > 0 {
            return Next::Wait;
        }
        if self.done.iter().all(|d| *d) {
            return Next::Complete;
        }
        self.failed_this_round.fill(false);
        self.recompute_requested();
        if self.round_pending == 0 {
            // Everything is held, so what is left is a whole-file check.
            for f in 0..self.done.len() {
                self.check_due(f);
            }
            return Next::Wait;
        }
        self.rounds += 1;
        Next::NewRound
    }

    fn recompute_requested(&mut self) {
        self.requested = HaveMap::new(self.layout.total_chunks);
        self.round_pending = 0;
        let b = lock(&self.book);
        for f in 0..self.done.len() {
            if self.done[f] {
                continue;
            }
            for g in self.layout.range_of(f) {
                if !b.held.get(g) {
                    self.requested.set(g);
                    self.round_pending += 1;
                }
            }
        }
    }

    fn have_msg(&self, id: TransferId) -> Msg {
        Msg::TransferHave(TransferHave {
            transfer: id,
            have: lock(&self.book).held.as_bytes().to_vec(),
            decline: None,
        })
    }

    /// Bytes still to arrive for files not yet in place.
    fn missing_bytes(&self) -> u64 {
        (0..self.done.len())
            .filter(|f| !self.done[*f])
            .map(|f| {
                let held: u64 = {
                    let b = lock(&self.book);
                    self.layout
                        .range_of(f)
                        .enumerate()
                        .filter(|(_, g)| b.held.get(*g))
                        .map(|(c, _)| self.len_of(f, c as u64))
                        .sum()
                };
                self.sizes[f].saturating_sub(held)
            })
            .sum()
    }
}

fn link_dropped(peer: &str) -> String {
    format!(
        "The link to {peer} dropped. The transfer carries on from where it stopped when the \
         link is back."
    )
}

fn frame_error(e: FrameError, peer: &str) -> TransferError {
    match e {
        FrameError::TooLarge(n) => TransferError::Protocol(
            Reason::Unsupported,
            format!("The list of files from {peer} is too large ({n} bytes)."),
        ),
        FrameError::Malformed(_) => TransferError::Protocol(
            Reason::Unsupported,
            format!("The list of files from {peer} is damaged."),
        ),
        FrameError::Closed | FrameError::Io(_) => {
            TransferError::Interrupted(Reason::ConnectionLost, link_dropped(peer))
        }
    }
}

/// How much the disk still has to give for files not yet in place: each file's
/// size less what its partial file already takes (a resumed transfer's chunks, and
/// the gaps a chunk that came ahead of earlier ones left, are already on disk).
fn disk_growth(manifest: &TransferManifest, staging: &Path, done: &[bool]) -> u64 {
    manifest
        .files
        .iter()
        .enumerate()
        .filter(|(f, _)| !done.get(*f).copied().unwrap_or(false))
        .map(|(f, e)| {
            let have = std::fs::metadata(part_path(staging, f as u32)).map_or(0, |m| m.len());
            e.size.saturating_sub(have)
        })
        .sum()
}

/// Says no before any chunk moves (SPEC 6.4 "Pre-flight"), with the typed reason
/// tagged onto the sentence for the sender.
pub(crate) async fn decline(
    send: &mut SendStream,
    id: TransferId,
    reason: Reason,
    sentence: String,
) -> TransferError {
    let msg = Msg::TransferHave(TransferHave {
        transfer: id,
        have: Vec::new(),
        decline: Some(to_wire(reason, &sentence)),
    });
    let _ = write_frame(send, &msg, MAX_MANIFEST_FRAME).await;
    let _ = send.finish();
    TransferError::Declined(reason, sentence)
}

/// "Laptop B needs 14 GB free. It has 6 GB." from the sentence table.
fn no_space_sentence(me: &str, need: u64, has: u64) -> String {
    Reason::NoSpace.sentence(&Words {
        receiver: me.to_string(),
        need: format_bytes_up(need),
        has: format_bytes(has),
        ..Default::default()
    })
}

/// "Laptop B needs 14 GB free. It has 6 GB." for `need` more bytes, or `None` if
/// there is room.
fn space_problem(
    me: &str,
    need: u64,
    headroom: u64,
    free: Option<u64>,
    allowed: Option<u64>,
) -> Option<String> {
    let by_disk = free.map(|f| f.saturating_sub(headroom));
    let available = match (by_disk, allowed) {
        (Some(d), Some(a)) => d.min(a),
        (Some(d), None) => d,
        (None, Some(a)) => a,
        (None, None) => return None,
    };
    if need <= available {
        return None;
    }
    let cap_limits = match (allowed, by_disk) {
        (Some(a), Some(d)) => a <= d,
        (Some(_), None) => true,
        _ => false,
    };
    let (shown_need, shown_has) = if cap_limits {
        (need, allowed.unwrap_or(0))
    } else {
        (need.saturating_add(headroom), free.unwrap_or(0))
    };
    Some(no_space_sentence(me, shown_need, shown_has))
}

pub(crate) async fn run(job: RecvJob) -> Result<Received, TransferError> {
    let RecvJob {
        shared,
        peer,
        id,
        mut send,
        mut recv,
        mut chunks,
        cancel,
        cancel_reason,
        interrupt,
        progress,
    } = job;
    let started = Instant::now();
    let me = shared.device_name.clone();

    // 1. The manifest.
    let manifest = match tokio::time::timeout(
        START_TIMEOUT,
        read_frame::<_, Msg>(&mut recv, MAX_MANIFEST_FRAME),
    )
    .await
    {
        Ok(Ok(Msg::TransferManifest(m))) if m.transfer == id => Arc::new(m),
        Ok(Ok(other)) => {
            let _ = send.reset(VarInt::from_u32(stream_code::PROTOCOL));
            return Err(TransferError::Protocol(
                Reason::Unsupported,
                format!(
                    "{} sent {} where the list of files belongs.",
                    peer.name,
                    other.name()
                ),
            ));
        }
        Ok(Err(e)) => return Err(frame_error(e, &peer.name)),
        Err(_) => {
            let _ = send.reset(VarInt::from_u32(stream_code::PROTOCOL));
            return Err(TransferError::Interrupted(
                Reason::TimedOut,
                format!(
                    "{} started a transfer but did not send its list of files.",
                    peer.name
                ),
            ));
        }
    };

    // 2. Arrival checks: shape, the caller's policy, names (SPEC 6.4, 9.3).
    let layout = match check_structure(&manifest) {
        Ok(l) => l,
        Err(why) => {
            let s = format!("The list of files from {} is damaged: {why}.", peer.name);
            return Err(decline(&mut send, id, Reason::Unsupported, s).await);
        }
    };
    // Robustness 8: at most so many items in one transfer, checked before anything
    // else of the transfer is looked at (the sender checks the same before hashing).
    if manifest.files.len() > shared.limits.max_items {
        let s = too_many_items_sentence(&me, manifest.files.len(), shared.limits.max_items);
        return Err(decline(&mut send, id, Reason::TooManyItems, s).await);
    }
    // A policy may be told about a transfer a moment after the sender started it
    // (the job engine sends "accepted" and then registers where the files go), so
    // a refusal is retried for the policy's grace period before it is final.
    let grace_until = tokio::time::Instant::now() + shared.policy.grace();
    let plan = loop {
        match shared.policy.plan(&peer, &manifest) {
            Ok(p) => break p,
            Err(_) if tokio::time::Instant::now() < grace_until => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(s) => {
                // A policy may tag its own reason (`busy` from a job engine).
                let (reason, s) = from_wire(&s);
                let reason = reason.unwrap_or(Reason::Unsupported);
                return Err(decline(&mut send, id, reason, s).await);
            }
        }
    };
    let dest_units = names::path_units(&plan.dest.to_string_lossy());
    if let Err(e) =
        names::check_manifest_names(&manifest.files, &shared.name_rules, &me, dest_units)
    {
        return Err(decline(&mut send, id, e.reason(), e.sentence()).await);
    }

    // 3. What an earlier attempt left (SPEC 6.4 "Resume").
    let staging = shared.staging_for(&peer.id, &id);
    let dig = digest(&manifest);
    let resume = {
        let (m, l, s, d) = (
            manifest.clone(),
            layout.clone(),
            staging.clone(),
            plan.dest.clone(),
        );
        match tokio::task::spawn_blocking(move || load_resume(&m, &l, &s, &d, &dig)).await {
            Ok(r) => r,
            Err(e) => {
                let s = format!("{me} could not read its earlier progress: {e}.");
                return Err(decline(&mut send, id, Reason::WriteFailed, s).await);
            }
        }
    };
    let Resume { fresh, held, done } = resume;
    let book = Arc::new(Mutex::new(Book {
        busy: HaveMap::new(layout.total_chunks),
        held,
    }));
    let mut st = State::new(&manifest, layout.clone(), book.clone(), done.clone());
    let resumed_bytes = st.held_bytes;

    // 4. Pre-flight disk check with headroom (SPEC 6.4; SPEC 8 "Out of disk").
    let need = if fresh {
        st.missing_bytes()
    } else {
        disk_growth(&manifest, &staging, &done)
    };
    let free = [shared.staging_dir.as_path(), plan.dest.as_path()]
        .into_iter()
        .filter_map(|p| free_space_seen(shared.test_hooks.as_ref(), p))
        .min();
    if let Some(sentence) =
        space_problem(&me, need, shared.headroom_bytes, free, plan.allowed_bytes)
    {
        return Err(decline(&mut send, id, Reason::NoSpace, sentence).await);
    }

    // 5. The staging folder and the journal.
    let journal = {
        let s = staging.clone();
        let opened = tokio::task::spawn_blocking(move || {
            if fresh {
                let _ = std::fs::remove_dir_all(&s);
            }
            std::fs::create_dir_all(&s)?;
            Journal::open(&s, &dig, fresh)
        })
        .await;
        match opened {
            Ok(Ok(j)) => Arc::new(Mutex::new(j)),
            Ok(Err(e)) => {
                let s = format!("{me} can't write to its transfer folder: {e}.");
                return Err(decline(&mut send, id, Reason::WriteFailed, s).await);
            }
            Err(e) => {
                let s = format!("{me} can't write to its transfer folder: {e}.");
                return Err(decline(&mut send, id, Reason::WriteFailed, s).await);
            }
        }
    };

    // 6. The cache: files held there need not travel (SPEC 6.4 "Cache").
    let mut cached_bytes = 0u64;
    // App files (0.6.0) never touch the shared cache: they are kept only where the
    // receiving agent puts them, so removing them (or unpairing) leaves no copy.
    let cache_for_this = if matches!(manifest.purpose, TransferPurpose::AppFile { .. }) {
        None
    } else {
        shared.cache.clone()
    };
    if let Some(cache) = cache_for_this.clone() {
        let (m, l, s, j, b, d) = (
            manifest.clone(),
            layout.clone(),
            staging.clone(),
            journal.clone(),
            book.clone(),
            done.clone(),
        );
        let filled = tokio::task::spawn_blocking(move || {
            let mut got: Vec<(usize, u32)> = Vec::new();
            for (f, entry) in m.files.iter().enumerate() {
                if d[f] || entry.size == 0 {
                    continue;
                }
                let already: Vec<bool> = {
                    let b = lock(&b);
                    l.range_of(f).map(|g| b.held.get(g)).collect()
                };
                if already.iter().all(|h| *h) {
                    continue;
                }
                let Some(blob) = cache.lookup(&entry.blake3, entry.size) else {
                    continue;
                };
                match copy_from_cache(
                    &blob,
                    &part_path(&s, f as u32),
                    entry,
                    m.chunk_size,
                    &already,
                ) {
                    Ok((good, mismatch)) => {
                        let mut jj = lock(&j);
                        for c in good {
                            let _ = jj.append(Record::ChunkOk {
                                file: f as u32,
                                chunk: c,
                            });
                            got.push((f, c));
                        }
                        let _ = jj.flush();
                        if mismatch {
                            cache.remove(&entry.blake3);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("could not use the cached copy of {}: {e}", entry.path)
                    }
                }
            }
            got
        })
        .await
        .unwrap_or_default();
        for (f, c) in filled {
            let g = layout.global(f, u64::from(c));
            let newly = {
                let mut b = lock(&book);
                let newly = !b.held.get(g);
                b.held.set(g);
                newly
            };
            if newly {
                let len = chunk_len(manifest.files[f].size, manifest.chunk_size, u64::from(c));
                cached_bytes += len;
            }
        }
        if cached_bytes > 0 {
            st = State::new(&manifest, layout.clone(), book.clone(), done.clone());
        }
    }

    // 7. The pre-flight answer: the have-map.
    if write_frame(&mut send, &st.have_msg(id), MAX_MANIFEST_FRAME)
        .await
        .is_err()
    {
        return Err(TransferError::Interrupted(
            Reason::ConnectionLost,
            link_dropped(&peer.name),
        ));
    }
    let total_bytes = layout.total_bytes;
    let files_total = manifest.files.len() as u64;
    progress.send_modify(|p| {
        p.total_bytes = total_bytes;
        p.files_total = files_total;
        p.done_bytes = st.held_bytes;
        p.files_done = st.files_done;
        p.phase = Phase::Moving;
    });
    TransferHub::notify_started(
        &shared,
        peer.id,
        id,
        manifest.purpose.clone(),
        progress.subscribe(),
    );

    // 8. The tasks.
    let (events_tx, mut events) = mpsc::unbounded_channel::<Event>();
    let (disk_tx, disk_rx) = mpsc::channel::<DiskJob>(DISK_QUEUE);
    let disk_ctx = Arc::new(DiskCtx {
        manifest: manifest.clone(),
        staging: staging.clone(),
        dest: plan.dest.clone(),
        me: me.clone(),
        journal: journal.clone(),
        events: events_tx.clone(),
        hooks: shared.test_hooks.clone(),
        cache: cache_for_this,
        rt: tokio::runtime::Handle::current(),
        headroom: shared.headroom_bytes,
    });
    let mut disk_join = tokio::task::spawn_blocking({
        let ctx = disk_ctx.clone();
        move || disk_loop(disk_rx, ctx)
    });
    let mut disk_alive = true;
    drop(disk_ctx);
    let (ctrl_tx, mut ctrl) = mpsc::channel::<Result<Msg, FrameError>>(4);
    let ctrl_task = tokio::spawn(async move {
        loop {
            let r = read_frame::<_, Msg>(&mut recv, MAX_MANIFEST_FRAME).await;
            let end = r.is_err();
            if ctrl_tx.send(r).await.is_err() || end {
                break;
            }
        }
    });
    let reader_ctx = Arc::new(ReaderCtx {
        manifest: manifest.clone(),
        layout: layout.clone(),
        book: book.clone(),
        disk: disk_tx.clone(),
        events: events_tx.clone(),
        moved: AtomicU64::new(0),
        gate: peer.gate.clone(),
        shared: shared.clone(),
        paused: Mutex::new(None),
        stop: CancellationToken::new(),
        peer_name: peer.name.clone(),
    });
    let mut readers = tokio::task::JoinSet::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut meter = SpeedMeter::default();
    let mut last_moved = 0u64;
    let mut chunks_open = true;
    // Times the missing chunks were asked for again with nothing arriving since.
    let mut stalls = 0u32;

    // 9. Rounds until the end.
    let end: End = 'main: loop {
        match st.next() {
            Next::Wait => {}
            Next::Complete => break End::Complete,
            Next::NewRound => {
                if write_frame(&mut send, &st.have_msg(id), MAX_MANIFEST_FRAME)
                    .await
                    .is_err()
                {
                    break End::Interrupted(Reason::ConnectionLost, link_dropped(&peer.name));
                }
                st.last_activity = Instant::now();
            }
        }
        while let Some(f) = st.due.pop() {
            if disk_tx.send(DiskJob::Verify(f)).await.is_err() {
                break 'main End::Local(format!("{me} stopped writing files unexpectedly."));
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break End::CancelledHere,
            _ = interrupt.cancelled() => break End::Interrupted(Reason::ConnectionLost, format!(
                "{me} paused the transfer. It carries on from where it stopped."
            )),
            ev = events.recv() => {
                let Some(ev) = ev else {
                    break End::Local(format!("{me} stopped writing files unexpectedly."));
                };
                if let Some(end) = st.on_event(ev, &me, &peer.name) {
                    break end;
                }
            }
            c = ctrl.recv() => match c {
                Some(Ok(Msg::TransferComplete { ok: false, detail, .. })) => {
                    break End::CancelledThere(if detail.is_empty() {
                        format!("{} stopped the transfer.", peer.name)
                    } else {
                        detail
                    })
                }
                Some(Ok(other)) => break End::Protocol(format!(
                    "{} sent {} in the middle of a transfer.",
                    peer.name,
                    other.name()
                )),
                Some(Err(_)) | None => {
                    break End::Interrupted(Reason::ConnectionLost, link_dropped(&peer.name))
                }
            },
            s = chunks.recv(), if chunks_open => match s {
                Some(s) => {
                    readers.spawn(read_chunks(s, reader_ctx.clone()));
                }
                None => chunks_open = false,
            },
            Some(_) = readers.join_next(), if !readers.is_empty() => {}
            _ = &mut disk_join, if disk_alive => {
                disk_alive = false;
                break End::Local(format!("{me} stopped writing files unexpectedly."));
            }
            _ = tick.tick() => {
                let moved = reader_ctx.moved.load(Ordering::Relaxed);
                if moved != last_moved {
                    last_moved = moved;
                    st.last_activity = Instant::now();
                    stalls = 0;
                }
                let paused = lock(&reader_ctx.paused).clone();
                publish(&progress, &st, moved, meter.sample(moved), paused.clone());
                // Nothing arriving for a while although this side lets data in:
                // ask for the missing chunks again (the sender starts a new round).
                if st.round_pending > 0
                    && paused.is_none()
                    && st.last_activity.elapsed() > shared.limits.stall_timeout
                {
                    // Robustness 8: after so many asks with nothing arriving, the
                    // transfer stops with `timed_out` and keeps its journal.
                    if stalls >= shared.limits.stall_retries {
                        let waited = shared.limits.stall_timeout * (stalls + 1);
                        break End::Interrupted(
                            Reason::TimedOut,
                            Reason::TimedOut.sentence(&Words {
                                receiver: me.clone(),
                                sender: peer.name.clone(),
                                limit: plain_duration(waited),
                                ..Default::default()
                            }),
                        );
                    }
                    stalls += 1;
                    st.recompute_requested();
                    if write_frame(&mut send, &st.have_msg(id), MAX_MANIFEST_FRAME).await.is_err() {
                        break End::Interrupted(Reason::ConnectionLost, link_dropped(&peer.name));
                    }
                    st.last_activity = Instant::now();
                }
            }
        }
    };

    // 10. Stop the readers, let the disk thread write what it holds, and wait for
    // whole-file checks in progress, so the journal is complete.
    reader_ctx.stop.cancel();
    readers.abort_all();
    while readers.join_next().await.is_some() {}
    let moved = reader_ctx.moved.load(Ordering::Relaxed);
    drop(reader_ctx);
    drop(disk_tx);
    if disk_alive {
        let _ = disk_join.await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    while st.verifying_count > st.due.len() {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(Event::Verified { file, outcome })) => {
                let _ = st.on_event(Event::Verified { file, outcome }, &me, &peer.name);
            }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    ctrl_task.abort();
    let _ = lock(&journal).sync();
    let remove_staging = |staging: &Path| {
        let _ = std::fs::remove_dir_all(staging);
    };

    let result = match end {
        End::Complete => {
            let msg = Msg::TransferComplete {
                transfer: id,
                ok: true,
                detail: String::new(),
            };
            if write_frame(&mut send, &msg, MAX_MANIFEST_FRAME)
                .await
                .is_err()
            {
                // Every file is in place; a sender that missed this hears it on
                // its next try, from the journal that is kept.
                tracing::info!("the sender left before hearing the transfer completed");
            }
            let _ = send.finish();
            // Only the small journal stays, so a sender that missed the last
            // message and asks again is answered at once. Pruned with age.
            for f in 0..manifest.files.len() {
                let _ = std::fs::remove_file(part_path(&staging, f as u32));
            }
            Ok(Received {
                peer: peer.id,
                transfer: id,
                purpose: manifest.purpose.clone(),
                dest: plan.dest.clone(),
                files: manifest
                    .files
                    .iter()
                    .map(|f| dest_path(&plan.dest, &f.path))
                    .collect(),
                total_bytes,
                moved_bytes: moved,
                cached_bytes,
                resumed_bytes,
                rounds: st.rounds,
                elapsed: started.elapsed(),
            })
        }
        End::Failed(reason, s) => {
            tell_failed(&mut send, id, reason, &s).await;
            remove_staging(&staging);
            Err(TransferError::Failed(reason, s))
        }
        End::Protocol(s) => {
            tell_failed(&mut send, id, Reason::Unsupported, &s).await;
            remove_staging(&staging);
            Err(TransferError::Protocol(Reason::Unsupported, s))
        }
        End::Local(s) => {
            tell_failed(&mut send, id, Reason::WriteFailed, &s).await;
            remove_staging(&staging);
            Err(TransferError::Local(Reason::WriteFailed, s))
        }
        End::DiskFull => {
            let need = disk_growth(&manifest, &staging, &st.done);
            let free = free_space_seen(shared.test_hooks.as_ref(), &staging).unwrap_or(0);
            let s = no_space_sentence(&me, need.saturating_add(shared.headroom_bytes), free);
            let msg = Msg::TransferHave(TransferHave {
                transfer: id,
                have: Vec::new(),
                decline: Some(to_wire(Reason::NoSpace, &s)),
            });
            let _ = write_frame(&mut send, &msg, MAX_MANIFEST_FRAME).await;
            let _ = send.finish();
            Err(TransferError::Declined(Reason::NoSpace, s))
        }
        End::CancelledHere => {
            let reason = lock(&cancel_reason).clone().unwrap_or_default();
            let s = cancelled_sentence(&me, &reason);
            let msg = Msg::TransferComplete {
                transfer: id,
                ok: false,
                detail: to_wire(Reason::CancelledByUser, &s),
            };
            let _ = write_frame(&mut send, &msg, MAX_MANIFEST_FRAME).await;
            let _ = send.finish();
            remove_staging(&staging);
            Err(TransferError::Cancelled(Reason::CancelledByUser, s))
        }
        End::CancelledThere(text) => {
            let _ = send.finish();
            remove_staging(&staging);
            // The sender says why: a file changed or can't be read there (no
            // half-written file is kept here), or someone cancelled.
            let (reason, s) = from_wire(&text);
            Err(match reason {
                Some(r @ (Reason::SourceChanged | Reason::ReadFailed)) => {
                    TransferError::Failed(r, s)
                }
                Some(Reason::Unsupported) => TransferError::Protocol(Reason::Unsupported, s),
                _ => TransferError::Cancelled(Reason::CancelledByUser, s),
            })
        }
        End::Interrupted(Reason::TimedOut, s) => {
            // Told to the sender, so both sides say the same; the journal stays.
            tell_failed(&mut send, id, Reason::TimedOut, &s).await;
            Err(TransferError::Interrupted(Reason::TimedOut, s))
        }
        End::Interrupted(reason, s) => {
            let _ = send.reset(VarInt::from_u32(stream_code::DONE));
            Err(TransferError::Interrupted(reason, s))
        }
    };
    let final_phase = match &result {
        Ok(_) => Phase::Done,
        Err(e) => Phase::Failed(e.sentence().to_string()),
    };
    progress.send_modify(|p| {
        p.phase = final_phase;
        p.done_bytes = st.held_bytes;
        p.moved_bytes = moved;
        p.files_done = st.files_done;
        p.speed_bytes_per_sec = 0;
    });
    result
}

/// Tells the sender the transfer stopped, with the reason and the sentence.
async fn tell_failed(send: &mut SendStream, id: TransferId, reason: Reason, sentence: &str) {
    let msg = Msg::TransferComplete {
        transfer: id,
        ok: false,
        detail: to_wire(reason, sentence),
    };
    let _ = write_frame(send, &msg, MAX_MANIFEST_FRAME).await;
    let _ = send.finish();
}

/// "Laptop B cancelled the transfer: the job was cancelled." from the table.
pub(crate) fn cancelled_sentence(me: &str, reason: &str) -> String {
    let reason = reason.trim().trim_end_matches('.');
    Reason::CancelledByUser.sentence(&Words {
        who: me.to_string(),
        detail: if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        },
        ..Default::default()
    })
}

/// "100,000" with thousands marks.
pub(crate) fn with_commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The `too_many_items` sentence.
pub(crate) fn too_many_items_sentence(me: &str, count: usize, limit: usize) -> String {
    Reason::TooManyItems.sentence(&Words {
        receiver: me.to_string(),
        count: with_commas(count),
        limit: with_commas(limit),
        ..Default::default()
    })
}

/// "4 minutes", "3 seconds".
fn plain_duration(d: Duration) -> String {
    let secs = d.as_secs().max(1);
    if secs.is_multiple_of(60) {
        let m = secs / 60;
        format!("{m} minute{}", if m == 1 { "" } else { "s" })
    } else {
        format!("{secs} second{}", if secs == 1 { "" } else { "s" })
    }
}

fn publish(
    progress: &watch::Sender<Progress>,
    st: &State,
    moved: u64,
    speed: u64,
    paused: Option<String>,
) {
    let phase = match paused {
        Some(p) => Phase::Paused(p),
        None if st.round_pending == 0 && st.verifying_count > 0 => Phase::Finishing,
        None => Phase::Moving,
    };
    progress.send_modify(|p| {
        p.phase = phase;
        p.done_bytes = st.held_bytes;
        p.moved_bytes = moved;
        p.speed_bytes_per_sec = speed;
        p.files_done = st.files_done;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_sentence_reads_plainly() {
        let k: u64 = if cfg!(target_os = "macos") {
            1000
        } else {
            1024
        };
        let gb = k * k * k;
        // Limited by the free disk: the headroom is part of what is needed.
        let s = space_problem("Laptop B", 13 * gb, gb, Some(6 * gb), None).unwrap();
        assert_eq!(s, "Laptop B needs 14 GB free. It has 6 GB.");
        // Limited by the amount the owner allows.
        let s = space_problem("Laptop B", 14 * gb, gb, Some(100 * gb), Some(6 * gb)).unwrap();
        assert_eq!(s, "Laptop B needs 14 GB free. It has 6 GB.");
        // Room enough.
        assert!(space_problem("B", gb, gb, Some(100 * gb), Some(2 * gb)).is_none());
        // The system can't tell and nothing is capped: no decline.
        assert!(space_problem("B", u64::MAX, gb, None, None).is_none());
    }

    #[test]
    fn dest_paths_use_the_systems_separator() {
        let p = dest_path(Path::new("base"), "a/b/c.txt");
        assert_eq!(p, Path::new("base").join("a").join("b").join("c.txt"));
    }
}
