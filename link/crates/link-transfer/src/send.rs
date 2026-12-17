//! Sending one transfer (SPEC 6.4 "Sending"; BUILD-PLAN M6).
//!
//! The sender opens the control stream, sends the manifest and waits for the
//! receiver's have-map. Each have-map starts a round: two disk threads read the
//! missing chunks ahead (the spike's `read_ahead` design) and check each against
//! the manifest, so a file that changed since it was hashed is never sent as if it
//! were the old one; four to eight chunk streams take chunks from that queue and
//! send them, asking the gate, the metered check and the speed limit between
//! chunks. A newer have-map replaces the round in flight.

use std::{
    fs::File,
    io::{Seek, SeekFrom},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use iroh::endpoint::{Connection, SendStream, VarInt, WriteError};
use link_proto::{
    MAX_MANIFEST_FRAME, Msg, StreamKind, TransferId, frame::FrameError, read_frame, write_frame,
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    CHUNK_HEADER_LEN, Gate, MAX_STREAMS, PAUSE_POLL, Peer, Phase, Progress, SpeedMeter,
    TransferError,
    error::{Kind, Reason, Words, from_wire, to_wire},
    hub::HubShared,
    manifest::{HaveMap, Layout, Outgoing, check_structure, chunk_len, read_full},
    recv::cancelled_sentence,
    stream_code, stream_header, wait_until_allowed,
};

/// Disk threads reading ahead per round.
const READERS: usize = 2;
/// How often progress is published.
const TICK: Duration = Duration::from_millis(500);

/// What a finished send did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendReport {
    pub transfer: TransferId,
    pub total_bytes: u64,
    /// Chunk bytes sent over the link in this attempt (a chunk sent again counts again).
    pub bytes_sent: u64,
    pub chunks_sent: u64,
    /// Bytes the receiver already held when this attempt started (an earlier
    /// attempt, or its cache).
    pub held_at_start_bytes: u64,
    /// Have-maps answered (1 when nothing had to be sent again).
    pub rounds: u32,
    pub elapsed: Duration,
}

impl SendReport {
    /// Average speed of this attempt.
    pub fn speed_bytes_per_sec(&self) -> u64 {
        let secs = self.elapsed.as_secs_f64();
        if secs <= 0.0 {
            0
        } else {
            (self.bytes_sent as f64 / secs) as u64
        }
    }
}

pub(crate) struct SendCtx {
    pub shared: Arc<HubShared>,
    pub conn: Connection,
    pub peer: Peer,
    pub outgoing: Arc<Outgoing>,
    pub cancel: CancellationToken,
    pub cancel_reason: Arc<Mutex<Option<String>>>,
    pub interrupt: CancellationToken,
    pub progress: watch::Sender<Progress>,
}

/// What the chunk streams of every round share.
struct RoundCtx {
    conn: Connection,
    outgoing: Arc<Outgoing>,
    shared: Arc<HubShared>,
    gate: Arc<dyn Gate>,
    paused: Mutex<Option<String>>,
    sent_bytes: AtomicU64,
    sent_chunks: AtomicU64,
    id: TransferId,
    me: String,
    peer_name: String,
}

struct ReadChunk {
    file: u32,
    chunk: u32,
    data: Bytes,
}

enum End {
    Complete,
    /// The receiver's decline, with its tag if it sent one.
    Declined(String),
    /// The receiver stopped it (cancelled, a file failed three times there, its
    /// disk could not be written, nothing arrived for too long), with its tag.
    StoppedThere(String),
    CancelledHere,
    /// A source file changed or can't be read.
    SourceFailed(Reason, String),
    Protocol(String),
    Interrupted(String),
}

/// The typed error for the receiver's decline. An older receiver sends no tag:
/// its disk sentence is recognised, anything else counts as `unsupported`.
fn declined(text: &str) -> TransferError {
    let (reason, s) = from_wire(text);
    let reason = reason.unwrap_or(if s.contains(" free. It has ") {
        Reason::NoSpace
    } else {
        Reason::Unsupported
    });
    TransferError::Declined(reason, s)
}

/// The typed error for the receiver stopping the transfer, of the reason's own
/// kind (`timed_out` is resumable, `cancelled_by_user` is a cancel). An older
/// receiver sends no tag: that is a failure, as before.
fn stopped_there(text: &str) -> TransferError {
    match from_wire(text) {
        (Some(reason), s) => TransferError::new(reason, s),
        (None, s) => {
            let reason = if s.contains("cancelled") {
                Reason::CancelledByUser
            } else {
                Reason::HashFailed
            };
            TransferError::Failed(reason, s)
        }
    }
}

pub(crate) fn link_dropped(peer: &str) -> String {
    format!(
        "The link to {peer} dropped. The transfer carries on from where it stopped when the \
         link is back."
    )
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) async fn run(ctx: SendCtx) -> Result<SendReport, TransferError> {
    let SendCtx {
        shared,
        conn,
        peer,
        outgoing,
        cancel,
        cancel_reason,
        interrupt,
        progress,
    } = ctx;
    let started = Instant::now();
    let id = outgoing.id();
    let me = shared.device_name.clone();
    let cancelled_sentence = || {
        let reason = lock(&cancel_reason).clone().unwrap_or_default();
        cancelled_sentence(&me, &reason)
    };

    let layout = check_structure(&outgoing.manifest).map_err(|e| {
        TransferError::Local(
            Reason::Unsupported,
            format!("The transfer can't be sent: its list of files is damaged: {e}."),
        )
    })?;
    if outgoing.sources.len() != outgoing.manifest.files.len() {
        return Err(TransferError::Local(
            Reason::Unsupported,
            "The transfer can't be sent: its file list and its sources differ in length.".into(),
        ));
    }
    let total_bytes = layout.total_bytes;
    progress.send_modify(|p| {
        p.total_bytes = total_bytes;
        p.files_total = outgoing.manifest.files.len() as u64;
    });

    // "Direct only" and the metered pause apply before any stream is opened.
    loop {
        let refusal = peer
            .gate
            .may_send()
            .err()
            .or_else(|| shared.courtesy.metered_refusal());
        let Some(why) = refusal else { break };
        progress.send_modify(|p| p.phase = Phase::Paused(why));
        tokio::select! {
            _ = cancel.cancelled() => return Err(TransferError::Cancelled(
                Reason::CancelledByUser,
                cancelled_sentence(),
            )),
            _ = interrupt.cancelled() => return Err(TransferError::Interrupted(
                Reason::ConnectionLost,
                format!("{me} paused the transfer. It carries on from where it stopped."),
            )),
            _ = tokio::time::sleep(PAUSE_POLL) => {}
        }
    }
    progress.send_modify(|p| p.phase = Phase::Preparing);

    // The control stream: kind, transfer ID, manifest.
    let (mut send, mut recv) = conn.open_bi().await.map_err(|_| {
        TransferError::Interrupted(Reason::ConnectionLost, link_dropped(&peer.name))
    })?;
    let _ = send.set_priority(StreamKind::TransferControl.priority());
    if send
        .write_all(&stream_header(StreamKind::TransferControl, id))
        .await
        .is_err()
    {
        return Err(TransferError::Interrupted(
            Reason::ConnectionLost,
            link_dropped(&peer.name),
        ));
    }
    match write_frame(
        &mut send,
        &Msg::TransferManifest(outgoing.manifest.clone()),
        MAX_MANIFEST_FRAME,
    )
    .await
    {
        Ok(()) => {}
        Err(FrameError::TooLarge(n)) => {
            let _ = send.reset(VarInt::from_u32(stream_code::CANCELLED));
            return Err(TransferError::Local(
                Reason::TooManyItems,
                format!(
                    "The list of files is too large to send ({n} bytes). Send fewer files at once."
                ),
            ));
        }
        Err(_) => {
            return Err(TransferError::Interrupted(
                Reason::ConnectionLost,
                link_dropped(&peer.name),
            ));
        }
    }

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

    let rctx = Arc::new(RoundCtx {
        conn: conn.clone(),
        outgoing: outgoing.clone(),
        shared: shared.clone(),
        gate: peer.gate.clone(),
        paused: Mutex::new(None),
        sent_bytes: AtomicU64::new(0),
        sent_chunks: AtomicU64::new(0),
        id,
        me: me.clone(),
        peer_name: peer.name.clone(),
    });
    let (round_tx, mut round_rx) = mpsc::unbounded_channel::<(u64, Result<(), TransferError>)>();
    let mut round: Option<(u64, CancellationToken, tokio::task::JoinHandle<()>)> = None;
    let mut generation = 0u64;
    let mut held_at_start: Option<u64> = None;
    let mut held_bytes = 0u64;
    let mut round_base = 0u64;
    let mut rounds = 0u32;
    let mut meter = SpeedMeter::default();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let end = loop {
        tokio::select! {
            _ = cancel.cancelled() => break End::CancelledHere,
            _ = interrupt.cancelled() => break End::Interrupted(format!(
                "{me} paused the transfer. It carries on from where it stopped."
            )),
            c = ctrl.recv() => match c {
                Some(Ok(Msg::TransferHave(h))) => {
                    if h.transfer != id {
                        break End::Protocol(format!(
                            "{} answered about a different transfer.", peer.name
                        ));
                    }
                    if let Some(s) = h.decline {
                        break End::Declined(s);
                    }
                    let Some(have) = HaveMap::from_bytes(h.have, layout.total_chunks) else {
                        break End::Protocol(format!(
                            "{} sent a list of the pieces it holds that doesn't fit the transfer.",
                            peer.name
                        ));
                    };
                    // A newer have-map replaces the round in flight.
                    if let Some((_, stop, join)) = round.take() {
                        stop.cancel();
                        let _ = join.await;
                    }
                    let (missing, missing_bytes) = missing_chunks(&outgoing, &layout, &have);
                    held_bytes = total_bytes.saturating_sub(missing_bytes);
                    held_at_start.get_or_insert(held_bytes);
                    round_base = rctx.sent_bytes.load(Ordering::Relaxed);
                    rounds += 1;
                    if !missing.is_empty() {
                        generation += 1;
                        let stop = CancellationToken::new();
                        let (r, s, tx, g) = (rctx.clone(), stop.clone(), round_tx.clone(), generation);
                        let join = tokio::spawn(async move {
                            let result = run_round(r, missing, s).await;
                            let _ = tx.send((g, result));
                        });
                        round = Some((generation, stop, join));
                    }
                    progress.send_modify(|p| p.phase = Phase::Moving);
                }
                Some(Ok(Msg::TransferComplete { ok: true, .. })) => break End::Complete,
                Some(Ok(Msg::TransferComplete { ok: false, detail, .. })) => {
                    break End::StoppedThere(if detail.is_empty() {
                        format!("{} stopped the transfer.", peer.name)
                    } else {
                        detail
                    });
                }
                Some(Ok(other)) => break End::Protocol(format!(
                    "{} sent {} in the middle of a transfer.", peer.name, other.name()
                )),
                Some(Err(FrameError::TooLarge(_) | FrameError::Malformed(_))) => {
                    break End::Protocol(format!("{} sent a damaged message.", peer.name));
                }
                Some(Err(_)) | None => break End::Interrupted(link_dropped(&peer.name)),
            },
            r = round_rx.recv() => {
                if let Some((g, result)) = r
                    && round.as_ref().is_some_and(|(cur, _, _)| *cur == g)
                {
                    round = None;
                    match result {
                        // Robustness 8: checked again after the last chunk, so a file
                        // that grew or shrank after its chunks were read still stops
                        // the transfer.
                        Ok(()) => {
                            let (o, m) = (outgoing.clone(), me.clone());
                            if let Ok(Some(s)) =
                                tokio::task::spawn_blocking(move || changed_source(&o, &m)).await
                            {
                                break End::SourceFailed(Reason::SourceChanged, s);
                            }
                        }
                        Err(TransferError::Interrupted(_, s)) => break End::Interrupted(s),
                        Err(e) => break End::SourceFailed(e.reason(), e.sentence().to_string()),
                    }
                }
            }
            _ = tick.tick() => {
                let sent = rctx.sent_bytes.load(Ordering::Relaxed);
                let speed = meter.sample(sent);
                let paused = lock(&rctx.paused).clone();
                let running = round.is_some();
                let done = held_bytes
                    .saturating_add(sent.saturating_sub(round_base))
                    .min(total_bytes);
                progress.send_modify(|p| {
                    p.phase = match paused {
                        Some(why) => Phase::Paused(why),
                        None if running => Phase::Moving,
                        None if rounds > 0 => Phase::Finishing,
                        None => Phase::Preparing,
                    };
                    p.done_bytes = done;
                    p.moved_bytes = sent;
                    p.speed_bytes_per_sec = speed;
                });
            }
        }
    };

    if let Some((_, stop, join)) = round.take() {
        stop.cancel();
        let _ = join.await;
    }
    ctrl_task.abort();
    let bytes_sent = rctx.sent_bytes.load(Ordering::Relaxed);
    let chunks_sent = rctx.sent_chunks.load(Ordering::Relaxed);

    let result = match end {
        End::Complete => {
            let _ = send.finish();
            Ok(SendReport {
                transfer: id,
                total_bytes,
                bytes_sent,
                chunks_sent,
                held_at_start_bytes: held_at_start.unwrap_or(0),
                rounds,
                elapsed: started.elapsed(),
            })
        }
        End::Declined(s) => {
            let _ = send.finish();
            Err(declined(&s))
        }
        End::StoppedThere(s) => {
            let _ = send.finish();
            Err(stopped_there(&s))
        }
        End::CancelledHere => {
            let s = cancelled_sentence();
            tell_stopped(&mut send, id, Reason::CancelledByUser, &s).await;
            Err(TransferError::Cancelled(Reason::CancelledByUser, s))
        }
        End::SourceFailed(reason, s) => {
            tell_stopped(&mut send, id, reason, &s).await;
            Err(match reason.kind() {
                Kind::Local => TransferError::Local(reason, s),
                _ => TransferError::Failed(reason, s),
            })
        }
        End::Protocol(s) => {
            tell_stopped(&mut send, id, Reason::Unsupported, &s).await;
            Err(TransferError::Protocol(Reason::Unsupported, s))
        }
        End::Interrupted(s) => {
            let _ = send.reset(VarInt::from_u32(stream_code::DONE));
            Err(TransferError::Interrupted(Reason::ConnectionLost, s))
        }
    };
    let sent = bytes_sent;
    progress.send_modify(|p| {
        match &result {
            Ok(_) => {
                p.phase = Phase::Done;
                p.done_bytes = total_bytes;
                p.files_done = p.files_total;
            }
            Err(e) => p.phase = Phase::Failed(e.sentence().to_string()),
        }
        p.moved_bytes = sent;
        p.speed_bytes_per_sec = 0;
    });
    result
}

/// Tells the receiver the transfer stopped for good, and gives it a moment to
/// arrive before the caller may close the link.
async fn tell_stopped(send: &mut SendStream, id: TransferId, reason: Reason, sentence: &str) {
    let msg = Msg::TransferComplete {
        transfer: id,
        ok: false,
        detail: to_wire(reason, sentence),
    };
    let _ = write_frame(send, &msg, MAX_MANIFEST_FRAME).await;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(3), send.stopped()).await;
}

/// The `source_changed` sentence for the first source file whose size is no longer
/// the manifest's, if any.
fn changed_source(out: &Outgoing, me: &str) -> Option<String> {
    out.manifest
        .files
        .iter()
        .zip(&out.sources)
        .find(|(entry, src)| std::fs::metadata(src).map(|m| m.len()).ok() != Some(entry.size))
        .map(|(entry, _)| {
            Reason::SourceChanged.sentence(&Words {
                sender: me.to_string(),
                file: format!("\"{}\"", entry.path),
                ..Default::default()
            })
        })
}

/// Every chunk whose bit is clear, in manifest order, and their total size.
fn missing_chunks(out: &Outgoing, layout: &Layout, have: &HaveMap) -> (Vec<(u32, u32)>, u64) {
    let cs = out.manifest.chunk_size;
    let mut missing = Vec::new();
    let mut bytes = 0u64;
    for (f, entry) in out.manifest.files.iter().enumerate() {
        for (c, g) in layout.range_of(f).enumerate() {
            if !have.get(g) {
                missing.push((f as u32, c as u32));
                bytes += chunk_len(entry.size, cs, c as u64);
            }
        }
    }
    (missing, bytes)
}

/// One round: disk threads read the chunks ahead, chunk streams send them.
async fn run_round(
    ctx: Arc<RoundCtx>,
    chunks: Vec<(u32, u32)>,
    stop: CancellationToken,
) -> Result<(), TransferError> {
    let streams = ctx
        .shared
        .streams
        .load(Ordering::Relaxed)
        .clamp(1, MAX_STREAMS)
        .min(chunks.len().max(1));
    let chunks = Arc::new(chunks);
    let (tx, rx) = mpsc::channel::<Result<ReadChunk, TransferError>>(streams + 2);
    let next = Arc::new(AtomicUsize::new(0));
    let quit = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..READERS.min(chunks.len()) {
        let (o, c, n, t, q, me) = (
            ctx.outgoing.clone(),
            chunks.clone(),
            next.clone(),
            tx.clone(),
            quit.clone(),
            ctx.me.clone(),
        );
        readers.push(tokio::task::spawn_blocking(move || {
            read_ahead(&o, &c, &n, &t, &q, &me)
        }));
    }
    drop(tx);
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..streams {
        set.spawn(stream_task(ctx.clone(), rx.clone(), stop.clone()));
    }
    let mut result = Ok(());
    while let Some(r) = set.join_next().await {
        let failed = match r {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(e) if e.is_panic() => Some(TransferError::Local(
                Reason::ReadFailed,
                format!("{} stopped sending unexpectedly.", ctx.me),
            )),
            Err(_) => None,
        };
        if let Some(e) = failed {
            if result.is_ok() {
                result = Err(e);
            }
            stop.cancel();
        }
    }
    quit.store(true, Ordering::Relaxed);
    drop(rx);
    for r in readers {
        let _ = r.await;
    }
    result
}

/// A disk thread of one round: reads the chunks numbered by `next` from the
/// source files and checks each against the manifest.
fn read_ahead(
    out: &Outgoing,
    chunks: &[(u32, u32)],
    next: &AtomicUsize,
    tx: &mpsc::Sender<Result<ReadChunk, TransferError>>,
    quit: &AtomicBool,
    me: &str,
) {
    let cs = out.manifest.chunk_size;
    let mut open: Option<(u32, File)> = None;
    loop {
        if quit.load(Ordering::Relaxed) {
            return;
        }
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(&(file, chunk)) = chunks.get(i) else {
            return;
        };
        let (Some(entry), Some(src)) = (
            out.manifest.files.get(file as usize),
            out.sources.get(file as usize),
        ) else {
            return;
        };
        let changed = || {
            TransferError::Failed(
                Reason::SourceChanged,
                Reason::SourceChanged.sentence(&Words {
                    sender: me.to_string(),
                    file: format!("\"{}\"", entry.path),
                    ..Default::default()
                }),
            )
        };
        let unreadable = |src: &Path, e: std::io::Error| {
            TransferError::Failed(
                Reason::ReadFailed,
                Reason::ReadFailed.sentence(&Words {
                    sender: me.to_string(),
                    file: format!("\"{}\"", src.display()),
                    detail: e.to_string().trim_end_matches('.').to_string(),
                    ..Default::default()
                }),
            )
        };
        let item = (|| -> Result<ReadChunk, TransferError> {
            if open.as_ref().map(|(f, _)| *f) != Some(file) {
                open = None;
                let f = File::open(src).map_err(|e| unreadable(src, e))?;
                open = Some((file, f));
            }
            let Some((_, f)) = open.as_mut() else {
                return Err(changed());
            };
            // Robustness 8: a file made longer or shorter since the manifest stops
            // the transfer (an append would otherwise go unnoticed: every chunk
            // the manifest lists still matches).
            if f.metadata().map(|m| m.len()).ok() != Some(entry.size) {
                return Err(changed());
            }
            let len = chunk_len(entry.size, cs, u64::from(chunk)) as usize;
            let mut buf = vec![0u8; len];
            f.seek(SeekFrom::Start(u64::from(chunk) * u64::from(cs)))
                .map_err(|e| unreadable(src, e))?;
            let n = read_full(f, &mut buf).map_err(|e| unreadable(src, e))?;
            let want = entry.chunks.get(chunk as usize).ok_or_else(changed)?;
            if n < len || blake3::hash(&buf).as_bytes() != want {
                return Err(changed());
            }
            Ok(ReadChunk {
                file,
                chunk,
                data: Bytes::from(buf),
            })
        })();
        let failed = item.is_err();
        if tx.blocking_send(item).is_err() || failed {
            return;
        }
    }
}

/// One chunk stream: takes chunks from the round's queue and sends them.
async fn stream_task(
    ctx: Arc<RoundCtx>,
    rx: Arc<tokio::sync::Mutex<mpsc::Receiver<Result<ReadChunk, TransferError>>>>,
    stop: CancellationToken,
) -> Result<(), TransferError> {
    let mut stream: Option<SendStream> = None;
    let result = loop {
        // "Direct only" and the metered pause, between chunks (SPEC 6.3, 6.4).
        if !wait_until_allowed(ctx.gate.as_ref(), &ctx.shared.courtesy, &ctx.paused, &stop).await {
            break Ok(());
        }
        let item = {
            let mut queue = tokio::select! {
                _ = stop.cancelled() => break Ok(()),
                q = rx.lock() => q,
            };
            tokio::select! {
                _ = stop.cancelled() => break Ok(()),
                i = queue.recv() => i,
            }
        };
        let chunk = match item {
            None => break Ok(()),
            Some(Err(e)) => break Err(e),
            Some(Ok(c)) => c,
        };
        let len = chunk.data.len() as u64;
        if let Some(h) = &ctx.shared.test_hooks
            && let Some(path) = ctx.outgoing.manifest.files.get(chunk.file as usize)
            && let Some(wait) = h.delay_before_sending(&path.path, chunk.chunk)
        {
            tokio::select! {
                _ = stop.cancelled() => break Ok(()),
                _ = tokio::time::sleep(wait) => {}
            }
        }
        tokio::select! {
            _ = stop.cancelled() => break Ok(()),
            _ = ctx.shared.courtesy.speed.take(len) => {}
        }
        if stream.is_none() {
            let opened = tokio::select! {
                _ = stop.cancelled() => break Ok(()),
                o = ctx.conn.open_uni() => o,
            };
            let Ok(mut s) = opened else {
                break Err(TransferError::Interrupted(
                    Reason::ConnectionLost,
                    link_dropped(&ctx.peer_name),
                ));
            };
            let _ = s.set_priority(StreamKind::TransferChunks.priority());
            if s.write_all(&stream_header(StreamKind::TransferChunks, ctx.id))
                .await
                .is_err()
            {
                break Err(TransferError::Interrupted(
                    Reason::ConnectionLost,
                    link_dropped(&ctx.peer_name),
                ));
            }
            stream = Some(s);
        }
        let Some(s) = stream.as_mut() else {
            break Ok(());
        };
        let mut hdr = [0u8; CHUNK_HEADER_LEN];
        hdr[..4].copy_from_slice(&chunk.file.to_be_bytes());
        hdr[4..].copy_from_slice(&chunk.chunk.to_be_bytes());
        let data = chunk.data;
        let written = tokio::select! {
            _ = stop.cancelled() => break Ok(()),
            w = async {
                s.write_all(&hdr).await?;
                s.write_chunk(data).await
            } => w,
        };
        match written {
            Ok(()) => {
                ctx.sent_bytes.fetch_add(len, Ordering::Relaxed);
                ctx.sent_chunks.fetch_add(1, Ordering::Relaxed);
            }
            Err(WriteError::ConnectionLost(_)) => {
                break Err(TransferError::Interrupted(
                    Reason::ConnectionLost,
                    link_dropped(&ctx.peer_name),
                ));
            }
            // The receiver stopped this stream (a new round, or it is ending):
            // the control stream says what happens next.
            Err(_) => break Ok(()),
        }
    };
    if let Some(mut s) = stream {
        if stop.is_cancelled() {
            let _ = s.reset(VarInt::from_u32(stream_code::DONE));
        } else {
            let _ = s.finish();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::{FileEntry, TransferManifest, TransferPurpose};

    #[test]
    fn missing_chunks_follow_the_have_map() {
        let cs = crate::MIN_CHUNK_SIZE;
        let out = Outgoing {
            manifest: TransferManifest {
                transfer: TransferId([0; 16]),
                purpose: TransferPurpose::Diagnostic,
                chunk_size: cs,
                files: vec![
                    FileEntry {
                        path: "a".into(),
                        size: u64::from(cs) * 2,
                        mode: 0o644,
                        blake3: [0; 32],
                        chunks: vec![[0; 32]; 2],
                    },
                    FileEntry {
                        path: "b".into(),
                        size: 10,
                        mode: 0o644,
                        blake3: [0; 32],
                        chunks: vec![[0; 32]; 1],
                    },
                ],
            },
            sources: vec!["a".into(), "b".into()],
        };
        let layout = check_structure(&out.manifest).unwrap();
        let mut have = HaveMap::new(3);
        have.set(1);
        let (missing, bytes) = missing_chunks(&out, &layout, &have);
        assert_eq!(missing, vec![(0, 0), (1, 0)]);
        assert_eq!(bytes, u64::from(cs) + 10);
    }

    #[test]
    fn report_speed() {
        let r = SendReport {
            transfer: TransferId([0; 16]),
            total_bytes: 100,
            bytes_sent: 100,
            chunks_sent: 1,
            held_at_start_bytes: 0,
            rounds: 1,
            elapsed: Duration::from_secs(2),
        };
        assert_eq!(r.speed_bytes_per_sec(), 50);
    }
}
