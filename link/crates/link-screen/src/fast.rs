//! A screen's pictures on a connection of their own ([`link_proto::SCREEN_ALPN`]).
//!
//! The link's own stream carries pictures one behind the other: one late picture
//! holds every later one back. Here each picture travels on its own one-way stream
//! of a QUIC connection that carries nothing else (still encrypted and still only
//! between two paired computers: the node closes any key that is not pinned before
//! this code sees the connection, and the [`crate::share::Gate`] runs before
//! anything is read).
//!
//! | Side | What it does |
//! |---|---|
//! | sharing ([`ScreenShare::handle_fast`]) | a picture each turn while fewer than about 120 ms of pictures are unacknowledged; none while the network is behind (nothing is made, so nothing is damaged); when the oldest is later than its deadline every picture on its way is given up (its stream is reset) and the next one is a key picture, alone, until it is acknowledged |
//! | watching ([`watch_fast`]) | pictures handed on in order from a key picture; a gap older than two pictures is given up and a key picture asked for ("lost since picture N"); the clocks' difference from ping round trips; a summary once a second ([`LinkStats`]); when nothing arrives for 1.2 s, a new connection every 400 ms until one works, and pictures start again with a key picture |

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{Connection, SendStream, VarInt},
};
use link_proto::frame::{read_frame, write_frame};
use tokio::sync::{mpsc, watch};

use crate::{
    capture::unix_us,
    encode,
    proto::*,
    share::{AbortOnDrop, Flow, Out, ScreenShare, ShareKind, StopOnDrop, Turn},
    watch::WatchError,
};

/// The control stream goes before every picture.
const CONTROL_PRIORITY: i32 = 1_000;
/// Nothing arrived for this long: the connection is given up and made again.
pub const STALL_AFTER: Duration = Duration::from_millis(1200);
/// How often a new connection is tried, and how long one try may take.
pub const REDIAL_EVERY: Duration = Duration::from_millis(400);
pub const REDIAL_LIMIT: Duration = Duration::from_millis(800);
/// After this long without a connection the watch ends (the viewer starts again).
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(30);
/// A request that comes while the link between the two computers is not ready (it
/// is reconnecting, or not on a direct path yet) waits this long for it before it
/// is answered `LinkNotReady`. Shorter than the watcher's own answer limit (6 s on
/// a new try), so the watcher hears a real answer instead of a time-out. Link
/// blips are short: the link dials again at once and then every second, and a
/// hand-shake takes a second or two.
pub const LINK_WAIT: Duration = Duration::from_secs(5);
/// A watch that ends this many times in a row within [`SHORT_RUN`] of starting is
/// not a blip but a fault: it stops instead of starting again for ever.
const MAX_SHORT_RUNS: u32 = 5;
const SHORT_RUN: Duration = Duration::from_secs(3);
/// Pictures that may wait for the viewer; when it is full the viewer is behind,
/// pictures are dropped here and a key picture is asked for.
const EVENT_QUEUE: usize = 16;

/// Older pictures go first, so each one completes as early as it can.
fn picture_priority(seq: u64) -> i32 {
    -(seq.min(i32::MAX as u64) as i32)
}

static BASE: LazyLock<Instant> = LazyLock::new(Instant::now);

fn mono_ms() -> u64 {
    BASE.elapsed().as_millis() as u64
}

// ---------------------------------------------------------------------------
// The sharing side
// ---------------------------------------------------------------------------

/// Why a screen connection's own path is not good enough.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFault {
    /// No direct path yet (none chosen, or through a relay): it may settle, or
    /// come back after a change of network. Retryable.
    NotDirect(String),
    /// Direct, but to an address that is not on this network or computer: a real
    /// mismatch.
    WrongNetwork(String),
}

impl PathFault {
    /// The plain sentence.
    pub fn message(&self) -> &str {
        match self {
            PathFault::NotDirect(m) | PathFault::WrongNetwork(m) => m,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            PathFault::NotDirect(_) => "not_direct",
            PathFault::WrongNetwork(_) => "wrong_network",
        }
    }
}

/// The agent's check of a screen connection's own path: `Ok` when it is direct and
/// on this network (or this computer); else why not.
pub type PathCheck = Arc<dyn Fn(&Connection) -> Result<(), PathFault> + Send + Sync>;

/// How many pictures may be unacknowledged: about 120 ms of them.
fn window(fps: u32) -> usize {
    (fps / 8).max(3) as usize
}

/// Flow control of a screen connection: see the module's table.
pub(crate) struct FastFlow {
    m: Mutex<FlowState>,
    cv: Condvar,
    /// Goes up each time the pictures on their way are given up.
    generation: watch::Sender<u64>,
}

struct FlowState {
    stop: bool,
    key: bool,
    fps: u32,
    next_ticket: u64,
    /// Places given and not acknowledged yet: (ticket, since when).
    out: VecDeque<(u64, Instant)>,
    /// After a give-up: one key picture at a time until one is acknowledged.
    probing: bool,
    stalled_since: Option<Instant>,
    not_before: Option<Instant>,
    dropped: u32,
    // Quality steps, from how long acknowledgements take.
    step: usize,
    win_start: Instant,
    ack_sum: Duration,
    acks: u32,
    trouble: u32,
    calm_since: Instant,
    last_change: Instant,
}

impl FlowState {
    /// Once a second: a step down when the network was behind (a skipped turn, a
    /// give-up, or acknowledgements slower than two pictures), a step back up after
    /// five calm seconds.
    fn adapt(&mut self, now: Instant, interval: Duration) -> usize {
        if now - self.win_start < Duration::from_secs(1) {
            return self.step;
        }
        let avg = if self.acks > 0 {
            self.ack_sum / self.acks
        } else {
            Duration::ZERO
        };
        let slow = self.trouble > 0 || avg > interval * 2;
        let calm = self.trouble == 0 && avg < interval;
        self.win_start = now;
        self.ack_sum = Duration::ZERO;
        self.acks = 0;
        self.trouble = 0;
        if slow {
            self.calm_since = now;
            if self.step + 1 < encode::STEPS && now - self.last_change >= Duration::from_secs(2) {
                self.step += 1;
                self.last_change = now;
            }
        } else if !calm {
            self.calm_since = now;
        } else if self.step > 0
            && now - self.calm_since >= Duration::from_secs(5)
            && now - self.last_change >= Duration::from_secs(5)
        {
            self.step -= 1;
            self.last_change = now;
            self.calm_since = now;
        }
        self.step
    }
}

impl FastFlow {
    pub(crate) fn new(fps: u32) -> FastFlow {
        let now = Instant::now();
        FastFlow {
            m: Mutex::new(FlowState {
                stop: false,
                key: true,
                fps: fps.max(1),
                next_ticket: 0,
                out: VecDeque::new(),
                probing: false,
                stalled_since: None,
                not_before: None,
                dropped: 0,
                step: 0,
                win_start: now,
                ack_sum: Duration::ZERO,
                acks: 0,
                trouble: 0,
                calm_since: now,
                last_change: now,
            }),
            cv: Condvar::new(),
            generation: watch::Sender::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FlowState> {
        self.m.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_fps(&self, fps: u32) {
        self.lock().fps = fps.max(1);
    }

    /// Everything on its way is given up; the next picture is a key picture.
    fn give_up(&self, s: &mut FlowState) {
        s.dropped = s.dropped.saturating_add(s.out.len() as u32);
        s.out.clear();
        s.key = true;
        s.trouble += 1;
        self.generation.send_modify(|g| *g += 1);
    }

    /// The picture with this place is about to be sent: the give-up count it
    /// belongs to, or `None` when it was given up already.
    fn begin(&self, ticket: u64) -> Option<u64> {
        let s = self.lock();
        s.out
            .iter()
            .any(|(t, _)| *t == ticket)
            .then(|| *self.generation.borrow())
    }

    /// Every byte of this picture was acknowledged, `took` after it was handed over.
    fn acked(&self, ticket: u64, took: Duration) {
        let mut s = self.lock();
        if let Some(i) = s.out.iter().position(|(t, _)| *t == ticket) {
            s.out.remove(i);
            s.ack_sum += took;
            s.acks += 1;
            if s.probing {
                s.probing = false;
                s.stalled_since = None;
                s.not_before = None;
            }
            self.cv.notify_all();
        }
    }

    /// This picture did not get there (the watcher stopped its stream, or the
    /// connection failed under it).
    fn failed(&self, ticket: u64) {
        let mut s = self.lock();
        if let Some(i) = s.out.iter().position(|(t, _)| *t == ticket) {
            s.out.remove(i);
            s.dropped = s.dropped.saturating_add(1);
            s.key = true;
            s.trouble += 1;
            self.cv.notify_all();
        }
    }

    /// The watcher says pictures were lost.
    fn lost(&self) {
        let mut s = self.lock();
        self.give_up(&mut s);
        self.cv.notify_all();
    }

    fn dropped(&self) -> u32 {
        self.lock().dropped
    }
}

impl Flow for FastFlow {
    fn turn(&self, interval: Duration) -> Turn {
        let start = Instant::now();
        let deadline = (interval * 6).max(Duration::from_millis(250));
        let mut s = self.lock();
        loop {
            if s.stop {
                return Turn::Stop;
            }
            let now = Instant::now();
            if s.out
                .front()
                .is_some_and(|(_, since)| now.duration_since(*since) > deadline)
            {
                // The oldest picture is too late: newest wins.
                self.give_up(&mut s);
                s.probing = true;
                let since = *s.stalled_since.get_or_insert(now);
                // After a second of this, one try a second is enough.
                if now.duration_since(since) > Duration::from_secs(1) {
                    s.not_before = Some(now + Duration::from_secs(1));
                }
            }
            let room = if s.probing { 1 } else { window(s.fps) };
            let held = s.not_before.is_some_and(|t| now < t);
            if s.out.len() < room && !held {
                s.next_ticket += 1;
                let ticket = s.next_ticket;
                s.out.push_back((ticket, now));
                let key = std::mem::take(&mut s.key);
                let step = s.adapt(now, interval);
                return Turn::Go { ticket, key, step };
            }
            let waited = now - start;
            if waited >= interval {
                s.trouble += 1;
                return Turn::Skip;
            }
            let nap = (interval - waited).min(Duration::from_millis(20));
            s = self
                .cv
                .wait_timeout(s, nap)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    fn unused(&self, ticket: u64) {
        let mut s = self.lock();
        if let Some(i) = s.out.iter().position(|(t, _)| *t == ticket) {
            s.out.remove(i);
            self.cv.notify_all();
        }
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.cv.notify_all();
    }

    fn stopped(&self) -> bool {
        self.lock().stop
    }
}

static WATCH_IDS: AtomicU64 = AtomicU64::new(1);

/// Takes a computer's watch out of the "newest watch" map when it ends.
struct Forget(ScreenShare, EndpointId, u64);

impl Drop for Forget {
    fn drop(&mut self) {
        let mut map = self
            .0
            .inner()
            .fast
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if map.get(&self.1).is_some_and(|(id, _)| *id == self.2) {
            map.remove(&self.1);
        }
    }
}

async fn refuse(
    send: &mut SendStream,
    reason: RefuseReason,
    message: String,
) -> anyhow::Result<()> {
    write_frame(send, &FastToWatcher::Refused { reason, message }, MAX_MSG).await?;
    let _ = send.finish();
    // Let the answer leave before the connection is closed.
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
    Ok(())
}

impl ScreenShare {
    /// Answers a screen connection another computer opened. The caller (the node)
    /// has already closed every key that is not pinned; the [`crate::share::Gate`]
    /// is asked here before anything is read. `path` checks this connection's own
    /// path (direct, on this network). Returns at once; the work runs in a task and
    /// closes the connection when it ends.
    pub fn handle_fast(&self, peer: EndpointId, conn: Connection, path: Option<PathCheck>) {
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.serve_fast(peer, &conn, path).await {
                tracing::debug!("screen connection from {}: {e:#}", peer.fmt_short());
            }
            conn.close(VarInt::from_u32(0), b"done");
        });
    }

    /// The trust gate, asked again every 100 ms for up to the configured link wait
    /// while it says `LinkNotReady`; every other answer stands at once.
    pub(crate) async fn wait_for_gate(
        &self,
        peer: &EndpointId,
    ) -> Result<(), (RefuseReason, String)> {
        let began = Instant::now();
        let wait = self.inner().cfg.link_wait;
        loop {
            match (self.inner().gate)(peer) {
                Err((RefuseReason::LinkNotReady, _)) if began.elapsed() < wait => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err((RefuseReason::LinkNotReady, message)) => {
                    tracing::info!(
                        "screen: link to {} not ready after {} ms (link_not_ready)",
                        peer.fmt_short(),
                        began.elapsed().as_millis()
                    );
                    return Err((RefuseReason::LinkNotReady, message));
                }
                Ok(()) => {
                    if began.elapsed() > Duration::from_millis(50) {
                        tracing::info!(
                            "screen: link to {} was ready again after {} ms",
                            peer.fmt_short(),
                            began.elapsed().as_millis()
                        );
                    }
                    return Ok(());
                }
                other => return other,
            }
        }
    }

    async fn serve_fast(
        &self,
        peer: EndpointId,
        conn: &Connection,
        path: Option<PathCheck>,
    ) -> anyhow::Result<()> {
        // The gate comes first: an untrusted computer learns nothing more, and
        // nothing it sent is read.
        let (mut send, mut recv) =
            tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await??;
        let _ = send.set_priority(CONTROL_PRIORITY);
        // A link that is only reconnecting is waited for (a few seconds), not refused.
        let kind = self.inner().cfg.kind;
        let what = kind.log_name();
        if let Err((reason, message)) = self.wait_for_gate(&peer).await {
            tracing::info!(
                "{what}: refused {} ({reason:?}): {message}",
                peer.fmt_short()
            );
            return refuse(&mut send, reason, message).await;
        }
        let hello: FastToSharer =
            tokio::time::timeout(Duration::from_secs(10), read_frame(&mut recv, MAX_MSG)).await??;
        let FastToSharer::Hello { req } = hello else {
            anyhow::bail!("the first message wasn't Hello");
        };
        let req = req.clamped();
        let name = self.inner().cfg.name.clone();
        if let Some(check) = &path {
            // A new connection may need a moment to settle on its direct path.
            // A wrong network is refused after 2 s; "no direct path yet" is waited
            // for as long as the link is (and then answered `LinkNotReady`, which
            // the watcher asks again after).
            let asked = Instant::now();
            let wait = self.inner().cfg.link_wait;
            loop {
                match check(conn) {
                    Ok(()) => break,
                    Err(PathFault::WrongNetwork(why))
                        if asked.elapsed() > wait.min(Duration::from_secs(2)) =>
                    {
                        tracing::info!("{what}: refused {} (not_same_network)", peer.fmt_short());
                        return refuse(&mut send, RefuseReason::NotSameNetwork, why).await;
                    }
                    Err(PathFault::NotDirect(why)) if asked.elapsed() > wait => {
                        tracing::info!(
                            "{what}: refused {} (link_not_ready: no direct path)",
                            peer.fmt_short()
                        );
                        return refuse(&mut send, RefuseReason::LinkNotReady, why).await;
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }
        // A computer showing this one in its full-screen view (0.5.0 over the
        // internet, 0.5.3 at home too) sees it while sharing is off.
        let by_control = !self.sharing() && self.remote_view_allowed(&peer);
        if !self.sharing() && !by_control {
            return refuse(&mut send, RefuseReason::NotSharing, kind.not_sharing(&name)).await;
        }
        // Lent to this computer (0.6.4, "Allow peripherals")?
        if !by_control && let Err(message) = self.lend_to(&peer) {
            tracing::info!("{what}: not lent to {} (not_sharing)", peer.fmt_short());
            return refuse(&mut send, RefuseReason::NotSharing, message).await;
        }
        let Some(codec) = encode::choose(&req.codecs) else {
            return refuse(&mut send, RefuseReason::NoCodec, kind.no_codec(&name)).await;
        };
        // A new watch from the same computer ends its old one (it connected again).
        let (replaced_tx, mut replaced) = watch::channel(crate::share::WATCH_RUNNING);
        let id = WATCH_IDS.fetch_add(1, Ordering::Relaxed);
        let old = self
            .inner()
            .fast
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(peer, (id, replaced_tx));
        let _forget = Forget(self.clone(), peer, id);
        let had_old = old.is_some();
        if let Some((_, old)) = old {
            let _ = old.send(crate::share::WATCH_REPLACED);
        }
        let mut guard = self.add_watcher(peer);
        // The old watch gives its place back within a moment.
        for _ in 0..40 {
            if guard.is_some() || !had_old {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            guard = self.add_watcher(peer);
        }
        let Some(_guard) = guard else {
            return refuse(&mut send, RefuseReason::Busy, kind.full(&name)).await;
        };
        // Asked again now it is on the list: a switch turned off while it was being let in
        // looked before it was there to be stopped (0.6.4).
        if !by_control {
            let now = if self.sharing() {
                self.lend_to(&peer)
            } else {
                Err(kind.not_sharing(&name))
            };
            if let Err(message) = now {
                tracing::info!(
                    "{what}: no longer lent to {} (not_sharing)",
                    peer.fmt_short()
                );
                return refuse(&mut send, RefuseReason::NotSharing, message).await;
            }
        }

        let flow = Arc::new(FastFlow::new(req.max_fps));
        let (mut pic_rx, ready_rx) = self.start_pictures(codec, req.clone(), flow.clone(), 4)?;
        let _stop_on_exit = StopOnDrop(flow.clone());
        let info = match ready_rx.await {
            Ok(Ok(i)) => i,
            Ok(Err(why)) => {
                let reason = kind.refusal_for(&why);
                return refuse(&mut send, reason, kind.cannot_start(&name, &why)).await;
            }
            Err(_) => anyhow::bail!("the picture thread stopped"),
        };
        flow.set_fps(info.fps);
        tracing::info!(
            "{what}: {} is watching on a connection of its own ({} {}x{} at {}, {})",
            peer.fmt_short(),
            codec.name(),
            info.width,
            info.height,
            info.fps,
            info.encoder
        );
        let started = FastToWatcher::Started(FastStarted {
            codec: info.codec,
            width: info.width,
            height: info.height,
            fps: info.fps,
            codec_string: info.codec_string.clone(),
            encoder: info.encoder.clone(),
            hardware: info.hardware,
        });
        write_frame(&mut send, &started, MAX_MSG).await?;

        // The watcher's messages, read on their own task (reads aren't safe to
        // cancel half way).
        let (msg_tx, mut msg_rx) = mpsc::channel::<FastToSharer>(32);
        let reader = tokio::spawn(async move {
            let mut recv = recv;
            while let Ok(m) = read_frame::<_, FastToSharer>(&mut recv, MAX_MSG).await {
                if msg_tx.send(m).await.is_err() {
                    break;
                }
            }
        });
        let _abort_reader = AbortOnDrop(reader);

        let mut sharing = self.subscribe();
        let mut closing = self.inner().closing.subscribe();
        let mut quality = self.inner().quality.subscribe();
        quality.mark_unchanged();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let end: Option<(EndReason, String)> = loop {
            tokio::select! {
                out = pic_rx.recv() => match out {
                    Some(Out::Picture(p, data)) => {
                        let Some(generation) = flow.begin(p.ticket) else { continue };
                        let header = FastHeader {
                            seq: p.seq,
                            key: p.key,
                            pts_us: p.pts_us,
                            captured_unix_us: p.captured_unix_us,
                            capture_us: p.capture_us,
                            encode_us: p.encode_us,
                            sent_unix_us: 0,
                            width: p.width,
                            height: p.height,
                            len: data.len() as u32,
                            repeat: p.repeat,
                            skipped: p.skipped,
                            dropped: flow.dropped(),
                        };
                        tokio::spawn(send_picture(conn.clone(), header, data, p.ticket, flow.clone(), generation));
                    }
                    Some(Out::Failed(why)) => break Some((kind.end_for(&why), kind.stopped_working(&name, &why))),
                    Some(Out::Restart(why)) => break Some((EndReason::Error, format!("{name}: {why}; the picture comes back in a moment."))),
                    None => break Some((EndReason::Error, format!("{name} stopped sending pictures."))),
                },
                m = msg_rx.recv() => match m {
                    Some(FastToSharer::Ping { id, t_us }) => {
                        let pong = FastToWatcher::Pong { id, t_us, sharer_unix_us: unix_us() };
                        write_frame(&mut send, &pong, MAX_MSG).await?;
                    }
                    Some(FastToSharer::KeyPicture { lost_since }) => {
                        tracing::debug!("screen: {} lost pictures since {lost_since}", peer.fmt_short());
                        flow.lost();
                    }
                    Some(FastToSharer::Hello { .. }) => {}
                    Some(FastToSharer::Stop) | None => {
                        tracing::info!("{what}: {} stopped watching", peer.fmt_short());
                        break None;
                    }
                },
                _ = async {
                    if by_control {
                        // Ends when this computer no longer lets it in (the view closed).
                        loop {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            if !self.remote_view_allowed(&peer) { break }
                        }
                    } else {
                        let _ = sharing.wait_for(|on| !on).await;
                    }
                } => break Some((EndReason::SharingStopped, kind.stopped_sharing(&name))),
                _ = async { let _ = closing.wait_for(|c| *c).await; } => break Some((EndReason::Closing, format!("Evani.Link on {name} is closing."))),
                // A new quality: this watch ends and the viewer opens a new one at once
                // (the size and rate are settled when a watch starts).
                Ok(()) = quality.changed() => break Some((EndReason::Error, format!("{name} changed its picture quality; the picture comes back in a moment."))),
                r = async {
                    replaced
                        .wait_for(|r| *r != crate::share::WATCH_RUNNING)
                        .await
                        .map(|r| *r)
                        .unwrap_or(crate::share::WATCH_REPLACED)
                } => {
                    if r == crate::share::WATCH_REVOKED {
                        let message = self
                            .lend_to(&peer)
                            .err()
                            .unwrap_or_else(|| kind.stopped_sharing(&name));
                        break Some((EndReason::SharingStopped, message));
                    }
                    break None;
                }
                _ = conn.closed() => break None,
                _ = tick.tick() => {
                    if let Some(check) = &path
                        && let Err(fault) = check(conn)
                    {
                        // The path changed (to a relay, say): these pictures stop and
                        // the watcher connects again by itself.
                        tracing::info!("{what}: path to {} changed ({})", peer.fmt_short(), fault.kind());
                        let why = fault.message().trim_end_matches('.');
                        break Some((EndReason::Error, format!("The connection's path changed ({why}); connecting again.")));
                    }
                    // A camera is asked about again every second: a link that dropped,
                    // left the home network or was unpaired ends its pictures at once
                    // (the watcher's new tries are refused until the link is back, and
                    // for good once it is unpaired).
                    if kind == ShareKind::Camera
                        && let Err((reason, message)) = (self.inner().gate)(&peer)
                    {
                        tracing::info!("camera: pictures to {} stop ({reason:?})", peer.fmt_short());
                        break Some((EndReason::Error, message));
                    }
                    // No longer lent to it (0.6.4): ends within a second even without a revoke.
                    if !by_control && let Err(message) = self.lend_to(&peer) {
                        tracing::info!("{what}: no longer lent to {}", peer.fmt_short());
                        break Some((EndReason::SharingStopped, message));
                    }
                }
            }
        };
        flow.stop();
        if let Some((reason, message)) = end {
            tracing::info!("{what}: pictures to {} ended: {message}", peer.fmt_short());
            let _ = write_frame(
                &mut send,
                &FastToWatcher::Ended { reason, message },
                MAX_MSG,
            )
            .await;
            let _ = send.finish();
            // Let the last bytes leave before the connection is closed.
            let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
        }
        Ok(())
    }
}

/// A picture's header as it goes on its stream: a frame like every other message
/// (a 4-byte length, then the body), so the watcher reads it with `read_frame`.
fn picture_head(header: &FastHeader) -> Option<Vec<u8>> {
    let body = link_proto::frame::encode(header, MAX_MSG).ok()?;
    let mut head = Vec::with_capacity(4 + body.len());
    head.extend_from_slice(&(body.len() as u32).to_be_bytes());
    head.extend_from_slice(&body);
    Some(head)
}

/// One picture on its own stream: header, bytes, end; then waits until every byte
/// is acknowledged, or resets the stream when the picture is given up.
async fn send_picture(
    conn: Connection,
    mut header: FastHeader,
    data: Vec<u8>,
    ticket: u64,
    flow: Arc<FastFlow>,
    generation: u64,
) {
    let mut given = flow.generation.subscribe();
    let late = async move {
        loop {
            if *given.borrow_and_update() != generation {
                return;
            }
            if given.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::pin!(late);
    let began = Instant::now();
    let mut s = tokio::select! {
        r = conn.open_uni() => match r {
            Ok(s) => s,
            Err(_) => return flow.failed(ticket),
        },
        _ = &mut late => return,
    };
    let _ = s.set_priority(picture_priority(header.seq));
    header.sent_unix_us = unix_us();
    let Some(head) = picture_head(&header) else {
        return flow.failed(ticket);
    };
    let wrote = {
        let write = async {
            s.write_all(&head).await?;
            s.write_all(&data).await?;
            anyhow::Ok(())
        };
        tokio::select! {
            r = write => Some(r.is_ok()),
            _ = &mut late => None,
        }
    };
    match wrote {
        None => {
            let _ = s.reset(VarInt::from_u32(RESET_LATE));
            return;
        }
        Some(false) => return flow.failed(ticket),
        Some(true) => {}
    }
    let _ = s.finish();
    let acked = tokio::select! {
        r = s.stopped() => Some(matches!(r, Ok(None))),
        _ = &mut late => None,
    };
    match acked {
        None => {
            let _ = s.reset(VarInt::from_u32(RESET_LATE));
        }
        Some(true) => flow.acked(ticket, began.elapsed()),
        Some(false) => flow.failed(ticket),
    }
}

// ---------------------------------------------------------------------------
// The watching side
// ---------------------------------------------------------------------------

/// Makes a new screen connection to the sharing computer (the agent gives one that
/// dials the paired computer's direct address; tests give their own).
pub type Dialer =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = anyhow::Result<Connection>> + Send>> + Send + Sync>;

/// Once a second while pictures come: how the link is doing. Times are
/// milliseconds; the two computers' clock difference is taken out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkStats {
    /// Pictures handed on in this second, and their bytes.
    pub delivered: u32,
    pub bytes: u64,
    /// Pictures this second should have had: delivered + lost + skipped.
    pub expected: u32,
    /// Given up on the way (by either side) or dropped here because the viewer was behind.
    pub lost: u32,
    /// Arrived after they were given up.
    pub late: u32,
    /// Not made by the sharing computer because the network was behind.
    pub skipped: u32,
    /// The same picture again (a still screen).
    pub repeated: u32,
    pub keys: u32,
    /// From the screen showing a picture to its hand-over here: median, 95th
    /// percentile, worst. `None` until the clocks' difference is known.
    pub latency_ms: Option<[f32; 3]>,
    /// Averages per stage: copying and scaling, encoding, waiting to be sent, the
    /// network, and putting pictures in order here.
    pub capture_ms: f32,
    pub encode_ms: f32,
    pub send_ms: f32,
    pub network_ms: f32,
    pub receive_ms: f32,
    /// The best recent round trip, and the sharing computer's clock minus this one's.
    pub rtt_ms: f32,
    pub clock_offset_ms: f64,
    /// Since the watch began: pictures handed on, pictures there should have been,
    /// and how often the connection was made again.
    pub total_delivered: u64,
    pub total_expected: u64,
    pub reconnects: u32,
}

impl LinkStats {
    /// The share of pictures that did not get through since the watch began (0 to 1).
    pub fn dropped_share(&self) -> f64 {
        if self.total_expected == 0 {
            return 0.0;
        }
        1.0 - (self.total_delivered as f64 / self.total_expected as f64).min(1.0)
    }
}

/// What [`FastWatching::next`] gives.
#[derive(Debug, Clone, PartialEq)]
pub enum FastEvent {
    Picture(FastHeader, Vec<u8>),
    Stats(LinkStats),
    /// Pictures stopped coming: connecting again (repeats about once a second
    /// until they are back).
    Stalled {
        /// Why, and how long it has lasted (the watch gives up after
        /// [`GIVE_UP_AFTER`]).
        reason: StallReason,
        waited_ms: u64,
    },
    /// Pictures are back on a new connection; they start with a key picture.
    /// `changed`: their size, rate or encoding differs from before.
    Resumed {
        started: FastStarted,
        changed: bool,
    },
    /// No more pictures.
    Ended {
        reason: EndReason,
        message: String,
    },
}

enum Cmd {
    RequestKey,
    Stop,
}

/// Pictures from another computer's screen on a connection of their own. The
/// connection is made again by itself when pictures stop; this object stays.
pub struct FastWatching {
    pub started: FastStarted,
    events: mpsc::Receiver<FastEvent>,
    cmd: mpsc::Sender<Cmd>,
    _task: AbortOnDrop,
}

/// Asks to watch a screen on a connection of its own. `Err(Failed)` also when the
/// other computer doesn't know screen connections (before 0.4.0): use
/// [`crate::watch::watch`] then.
pub async fn watch_fast(dial: Dialer, req: &WatchRequest) -> Result<FastWatching, WatchError> {
    let sess = open_session(&dial, req, Duration::from_secs(8), Duration::from_secs(15)).await?;
    let started = sess.started.clone();
    let (ev_tx, events) = mpsc::channel(EVENT_QUEUE);
    let (cmd, cmd_rx) = mpsc::channel(8);
    let task = tokio::spawn(drive(dial, req.clone(), sess, ev_tx, cmd_rx));
    Ok(FastWatching {
        started,
        events,
        cmd,
        _task: AbortOnDrop(task),
    })
}

impl FastWatching {
    /// The next picture or note. `None` after the end.
    pub async fn next(&mut self) -> Option<FastEvent> {
        self.events.recv().await
    }

    /// Asks for a key picture next (a decoder restarted).
    pub fn request_key(&self) {
        let _ = self.cmd.try_send(Cmd::RequestKey);
    }

    /// Stops watching (the other side stops capturing at once).
    pub async fn stop(mut self) {
        let _ = self.cmd.send(Cmd::Stop).await;
        let drain = async { while self.events.recv().await.is_some() {} };
        let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
    }
}

struct Session {
    conn: Connection,
    send: SendStream,
    recv: Option<iroh::endpoint::RecvStream>,
    started: FastStarted,
}

async fn open_session(
    dial: &Dialer,
    req: &WatchRequest,
    dial_limit: Duration,
    answer_limit: Duration,
) -> Result<Session, WatchError> {
    let conn = match tokio::time::timeout(dial_limit, dial()).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return Err(WatchError::Failed(format!("{e:#}"))),
        Err(_) => return Err(WatchError::Failed("no answer in time".into())),
    };
    let fail = |e: &dyn std::fmt::Display| WatchError::Failed(e.to_string());
    let hello = async {
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| fail(&e))?;
        let _ = send.set_priority(CONTROL_PRIORITY);
        let first = FastToSharer::Hello { req: req.clone() };
        write_frame(&mut send, &first, MAX_MSG)
            .await
            .map_err(|e| fail(&e))?;
        let reply: FastToWatcher = read_frame(&mut recv, MAX_MSG).await.map_err(|e| fail(&e))?;
        match reply {
            FastToWatcher::Started(started) => Ok((send, recv, started)),
            FastToWatcher::Refused { reason, message } => {
                Err(WatchError::Refused { reason, message })
            }
            other => Err(WatchError::Failed(format!("unexpected answer {other:?}"))),
        }
    };
    let answer = tokio::time::timeout(answer_limit, hello)
        .await
        .unwrap_or_else(|_| Err(WatchError::Failed("no answer in time".into())));
    match answer {
        Ok((send, recv, started)) => Ok(Session {
            conn,
            send,
            recv: Some(recv),
            started,
        }),
        Err(e) => {
            conn.close(VarInt::from_u32(0), b"no watch");
            Err(e)
        }
    }
}

/// How a session ended.
enum End {
    /// The viewer is done.
    Stopped,
    /// The sharing side said why pictures end.
    Ended { reason: EndReason, message: String },
    /// Nothing arrives any more: make the connection again.
    Lost(String),
}

/// What is kept across connections of one watch.
#[derive(Default)]
struct Kept {
    clock: Clock,
    delivered: u64,
    expected: u64,
    reconnects: u32,
}

/// Why pictures stopped for a moment and the watch is being made again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallReason {
    /// Nothing arrived, or the connection closed (a network blip).
    PicturesStopped,
    /// The link between the two computers is not ready (reconnecting, no direct
    /// path yet, or on another network for the moment).
    LinkNotReady,
    /// The sharing computer ended these pictures to start them again (its encoder
    /// restarted, its picture quality changed, the connection's path changed).
    SenderRestarted,
    /// The sharing computer can't make pictures just now (a locked screen, the old
    /// watch not yet let go).
    SenderBusy,
}

impl StallReason {
    /// The local API's name.
    pub fn name(self) -> &'static str {
        match self {
            StallReason::PicturesStopped => "pictures_stopped",
            StallReason::LinkNotReady => "link_not_ready",
            StallReason::SenderRestarted => "sender_restarted",
            StallReason::SenderBusy => "sender_busy",
        }
    }
}

/// What a refusal during the new tries means. `None`: final (a person must change
/// something). Everything else is a blip: `NotSameNetwork` too, because a watch
/// that was running proved the two computers share a network; the sharing side
/// only says it while its own view of the link catches up.
fn redial_stall(reason: RefuseReason) -> Option<StallReason> {
    match reason {
        RefuseReason::NotSharing
        | RefuseReason::NotPaired
        | RefuseReason::NoCodec
        | RefuseReason::Blocked => None,
        RefuseReason::LinkNotReady | RefuseReason::NotSameNetwork => {
            Some(StallReason::LinkNotReady)
        }
        RefuseReason::Busy | RefuseReason::CaptureFailed => Some(StallReason::SenderBusy),
    }
}

async fn drive(
    dial: Dialer,
    req: WatchRequest,
    mut sess: Session,
    events: mpsc::Sender<FastEvent>,
    mut cmds: mpsc::Receiver<Cmd>,
) {
    let mut kept = Kept::default();
    // Sessions the sharing side ended by itself, one after the other, each soon
    // after it began (see `MAX_SHORT_RUNS`).
    let mut short_runs = 0u32;
    loop {
        let session_began = Instant::now();
        let mut lost_why = String::new();
        let end = run_session(&mut sess, &events, &mut cmds, &mut kept).await;
        let mut reason = match end {
            End::Stopped => {
                let _ = write_frame(&mut sess.send, &FastToSharer::Stop, MAX_MSG).await;
                let _ = sess.send.finish();
                let _ = tokio::time::timeout(Duration::from_millis(500), sess.send.stopped()).await;
                sess.conn.close(VarInt::from_u32(0), b"done");
                return;
            }
            // The sharing side ended these pictures on purpose, but only for good
            // when sharing stops or Evani.Link there closes. Its other reasons (an
            // encoder restart, a new picture quality, a path change, a screen that
            // can't be captured for a moment) are blips: connect again.
            End::Ended {
                reason: EndReason::Error | EndReason::CaptureFailed,
                message,
            } => {
                short_runs = if session_began.elapsed() < SHORT_RUN {
                    short_runs + 1
                } else {
                    1
                };
                if short_runs > MAX_SHORT_RUNS {
                    sess.conn.close(VarInt::from_u32(0), b"ended");
                    let message = format!("{message} It keeps stopping, so Evani.Link gave up.");
                    let reason = EndReason::Error;
                    let _ = events.send(FastEvent::Ended { reason, message }).await;
                    return;
                }
                StallReason::SenderRestarted
            }
            End::Ended { reason, message } => {
                sess.conn.close(VarInt::from_u32(0), b"ended");
                let _ = events.send(FastEvent::Ended { reason, message }).await;
                return;
            }
            End::Lost(why) => {
                lost_why = why;
                if session_began.elapsed() >= SHORT_RUN {
                    short_runs = 0;
                }
                StallReason::PicturesStopped
            }
        };
        tracing::info!(
            "screen: the pictures stopped (reason={}, transport={lost_why:?}, reconnects so far={}); connecting again",
            reason.name(),
            kept.reconnects
        );
        sess.conn.close(VarInt::from_u32(0), b"stalled");
        let since = Instant::now();
        let stalled = |reason: StallReason| FastEvent::Stalled {
            reason,
            waited_ms: since.elapsed().as_millis() as u64,
        };
        if events.send(stalled(reason)).await.is_err() {
            return;
        }
        let mut said = Instant::now();
        let mut attempts = 0u32;
        loop {
            let attempt = Instant::now();
            attempts += 1;
            let tried = tokio::select! {
                r = open_session(&dial, &req, REDIAL_LIMIT, Duration::from_secs(6)) => r,
                c = cmds.recv() => match c {
                    Some(Cmd::RequestKey) => continue,
                    Some(Cmd::Stop) | None => return,
                },
                _ = events.closed() => return,
            };
            let failed = match tried {
                Ok(new) => {
                    let changed = new.started != sess.started;
                    // The pictures this pause should have had count as not delivered.
                    kept.expected +=
                        (since.elapsed().as_secs_f64() * sess.started.fps as f64) as u64;
                    kept.reconnects += 1;
                    tracing::info!(
                        "screen: connected again after {} ms and {attempts} tries (reason={}, reconnects={})",
                        since.elapsed().as_millis(),
                        reason.name(),
                        kept.reconnects
                    );
                    let started = new.started.clone();
                    sess = new;
                    if events
                        .send(FastEvent::Resumed { started, changed })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    break;
                }
                Err(WatchError::Refused {
                    reason: refused,
                    message,
                }) => match redial_stall(refused) {
                    None => {
                        tracing::info!(
                            "screen: the watch ended: refused ({}) after {} ms",
                            refused.name(),
                            since.elapsed().as_millis()
                        );
                        let end = match refused {
                            RefuseReason::NotSharing => EndReason::SharingStopped,
                            RefuseReason::Blocked => EndReason::Blocked,
                            _ => EndReason::Error,
                        };
                        let _ = events
                            .send(FastEvent::Ended {
                                reason: end,
                                message,
                            })
                            .await;
                        return;
                    }
                    Some(r) => {
                        reason = r;
                        message
                    }
                },
                Err(WatchError::Failed(e)) => e,
            };
            if since.elapsed() > GIVE_UP_AFTER {
                tracing::info!(
                    "screen: gave up after {} ms and {attempts} tries (reason={}, reconnects={})",
                    since.elapsed().as_millis(),
                    reason.name(),
                    kept.reconnects
                );
                let message =
                    format!("The pictures stopped and the connection didn't come back ({failed}).");
                let _ = events
                    .send(FastEvent::Ended {
                        reason: EndReason::Error,
                        message,
                    })
                    .await;
                return;
            }
            if said.elapsed() >= Duration::from_secs(1) {
                said = Instant::now();
                let _ = events.try_send(stalled(reason));
            }
            let spent = attempt.elapsed();
            if spent < REDIAL_EVERY {
                tokio::time::sleep(REDIAL_EVERY - spent).await;
            }
        }
    }
}

/// A picture that arrived whole.
struct Arrived {
    header: FastHeader,
    data: Vec<u8>,
    at_unix_us: u64,
}

/// Accepts the picture streams; each is read on its own task (2 s at most).
async fn accept_pictures(conn: Connection, tx: mpsc::Sender<Arrived>, alive: Arc<AtomicU64>) {
    while let Ok(mut recv) = conn.accept_uni().await {
        let (tx, alive) = (tx.clone(), alive.clone());
        tokio::spawn(async move {
            let read = async {
                let h: FastHeader = match read_frame(&mut recv, MAX_MSG).await {
                    Ok(h) => h,
                    Err(e) => {
                        // A stream given up before its header left is expected; a
                        // header that can't be read is not.
                        if !matches!(
                            e,
                            link_proto::frame::FrameError::Closed
                                | link_proto::frame::FrameError::Io(_)
                        ) {
                            tracing::warn!("screen: a picture's header couldn't be read: {e}");
                        }
                        return None;
                    }
                };
                alive.store(mono_ms(), Ordering::Relaxed);
                if h.len as usize > MAX_PICTURE {
                    return None;
                }
                let mut data = vec![0u8; h.len as usize];
                recv.read_exact(&mut data).await.ok()?;
                Some((h, data))
            };
            match tokio::time::timeout(Duration::from_secs(2), read).await {
                Ok(Some((header, data))) => {
                    alive.store(mono_ms(), Ordering::Relaxed);
                    let at_unix_us = unix_us();
                    let _ = tx
                        .send(Arrived {
                            header,
                            data,
                            at_unix_us,
                        })
                        .await;
                    // The stream's end is read too, so it closes as received in
                    // full: dropped before its end it would say "stopped" to the
                    // sharing side, which then counts the picture as not received
                    // and makes the next one a key picture.
                    let mut end = [0u8; 1];
                    let _ = tokio::time::timeout(Duration::from_secs(2), recv.read(&mut end)).await;
                }
                // Given up by the sharing side (its stream was reset), or the
                // connection ended.
                Ok(None) => {}
                Err(_) => {
                    let _ = recv.stop(VarInt::from_u32(RESET_LATE));
                }
            }
        });
    }
}

/// Puts pictures back in order; gives up on a gap.
pub(crate) struct Reorder {
    /// The next picture number to hand on.
    next: u64,
    /// Nothing can be shown until a key picture comes.
    need_key: bool,
    held: BTreeMap<u64, Arrived>,
    /// The picture number that is missing, and since when pictures wait behind it.
    gap: Option<(u64, Instant)>,
    lost: u64,
    late: u64,
}

impl Reorder {
    fn new() -> Reorder {
        Reorder {
            next: 1,
            need_key: true,
            held: BTreeMap::new(),
            gap: None,
            lost: 0,
            late: 0,
        }
    }

    fn push(&mut self, a: Arrived, now: Instant, out: &mut Vec<Arrived>) {
        let seq = a.header.seq;
        if seq < self.next {
            self.late += 1;
            return;
        }
        if a.header.key {
            // A key picture stands on its own: what hasn't come before it is given up.
            self.lost += seq - self.next;
            self.held.retain(|s, _| *s > seq);
            self.next = seq + 1;
            self.need_key = false;
            out.push(a);
        } else if self.need_key {
            // Can't be shown without the key picture before it.
            return;
        } else {
            self.held.insert(seq, a);
        }
        while let Some(p) = self.held.remove(&self.next) {
            self.next += 1;
            out.push(p);
        }
        self.gap = match (self.held.is_empty(), self.gap) {
            (true, _) => None,
            (false, Some((missing, since))) if missing == self.next => Some((missing, since)),
            (false, _) => Some((self.next, now)),
        };
    }

    /// A gap older than `limit`: the pictures waiting behind it are given up.
    /// Gives the first picture number that did not come.
    fn overdue(&mut self, now: Instant, limit: Duration) -> Option<u64> {
        let (missing, since) = self.gap?;
        if now.duration_since(since) < limit {
            return None;
        }
        self.held.clear();
        self.gap = None;
        self.need_key = true;
        Some(missing)
    }

    /// The viewer dropped the picture `seq`: nothing after it can be shown until
    /// a key picture.
    fn dropped_here(&mut self, seq: u64) {
        self.held.clear();
        self.gap = None;
        self.need_key = true;
        self.next = self.next.max(seq + 1);
        self.lost += 1;
    }
}

/// The two computers' clock difference, from ping round trips.
#[derive(Default)]
struct Clock {
    /// (round trip, the sharing computer's clock minus this one's), microseconds.
    samples: VecDeque<(u64, i64)>,
    offset_us: i64,
    rtt_us: u64,
    known: bool,
}

impl Clock {
    fn pong(&mut self, t_us: u64, sharer_unix_us: u64, now_us: u64) {
        let rtt = now_us.saturating_sub(t_us);
        let offset = sharer_unix_us as i64 - (t_us + rtt / 2) as i64;
        self.samples.push_back((rtt, offset));
        while self.samples.len() > 30 {
            self.samples.pop_front();
        }
        // The quickest round trip had the least waiting in it: its difference is the best.
        if let Some((rtt, offset)) = self.samples.iter().min_by_key(|(r, _)| *r) {
            self.rtt_us = *rtt;
            self.offset_us = *offset;
            self.known = true;
        }
    }
}

/// One second's sums.
#[derive(Default)]
struct Second {
    delivered: u32,
    bytes: u64,
    keys: u32,
    repeated: u32,
    latency_us: Vec<i64>,
    timed: u32,
    capture_us: u64,
    encode_us: u64,
    send_us: u64,
    network_us: u64,
    receive_us: u64,
}

fn ms(sum_us: u64, n: u32) -> f32 {
    if n == 0 {
        0.0
    } else {
        (sum_us as f64 / n as f64 / 1000.0) as f32
    }
}

async fn run_session(
    sess: &mut Session,
    events: &mpsc::Sender<FastEvent>,
    cmds: &mut mpsc::Receiver<Cmd>,
    kept: &mut Kept,
) -> End {
    let lost = |why: &str| End::Lost(why.to_string());
    let Some(recv) = sess.recv.take() else {
        return lost("no control stream");
    };
    let interval = Duration::from_secs_f64(1.0 / sess.started.fps.max(1) as f64);
    let gap_limit = (interval * 2).max(Duration::from_millis(40));

    let (ctl_tx, mut ctl_rx) = mpsc::channel::<FastToWatcher>(32);
    let _ctl_task = AbortOnDrop(tokio::spawn(async move {
        let mut recv = recv;
        while let Ok(m) = read_frame::<_, FastToWatcher>(&mut recv, MAX_MSG).await {
            if ctl_tx.send(m).await.is_err() {
                break;
            }
        }
    }));
    let (pic_tx, mut pic_rx) = mpsc::channel::<Arrived>(64);
    let alive = Arc::new(AtomicU64::new(mono_ms()));
    let _acc_task = AbortOnDrop(tokio::spawn(accept_pictures(
        sess.conn.clone(),
        pic_tx,
        alive.clone(),
    )));

    let mut order = Reorder::new();
    let mut sec = Second::default();
    let (mut seen_lost, mut seen_late, mut seen_skipped) = (0u64, 0u64, 0u32);
    let mut skipped_now = 0u32;
    let mut got_any = false;
    let mut ping_id = 0u32;
    // A key picture to ask for: the first picture number that is missing.
    let mut ask: Option<u64> = None;
    let mut asked_at = Instant::now() - Duration::from_secs(1);
    let mut ping = tokio::time::interval(Duration::from_millis(500));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let second = Duration::from_secs(1);
    let mut stat = tokio::time::interval_at(tokio::time::Instant::now() + second, second);
    stat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            a = pic_rx.recv() => {
                let Some(a) = a else { return lost("the connection closed") };
                got_any = true;
                let mut ready = Vec::new();
                order.push(a, Instant::now(), &mut ready);
                for p in ready {
                    let h = p.header;
                    let now_us = unix_us();
                    sec.delivered += 1;
                    sec.bytes += p.data.len() as u64;
                    sec.keys += h.key as u32;
                    sec.repeated += h.repeat as u32;
                    skipped_now = h.skipped;
                    if kept.clock.known {
                        // The sharing computer's times on this computer's clock.
                        let off = kept.clock.offset_us;
                        let captured = h.captured_unix_us as i64 - off;
                        let sent = h.sent_unix_us as i64 - off;
                        sec.latency_us.push(now_us as i64 - captured);
                        sec.timed += 1;
                        sec.capture_us += h.capture_us as u64;
                        sec.encode_us += h.encode_us as u64;
                        let made = h.captured_unix_us + h.capture_us as u64 + h.encode_us as u64;
                        sec.send_us += h.sent_unix_us.saturating_sub(made);
                        sec.network_us += (p.at_unix_us as i64 - sent).max(0) as u64;
                        sec.receive_us += now_us.saturating_sub(p.at_unix_us);
                    }
                    match events.try_send(FastEvent::Picture(h, p.data)) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            // The viewer is behind: newest wins here too.
                            sec.delivered -= 1;
                            order.dropped_here(h.seq);
                            ask = Some(h.seq);
                            break;
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => return End::Stopped,
                    }
                }
            }
            m = ctl_rx.recv() => match m {
                Some(FastToWatcher::Pong { t_us, sharer_unix_us, .. }) => {
                    kept.clock.pong(t_us, sharer_unix_us, unix_us());
                    alive.store(mono_ms(), Ordering::Relaxed);
                }
                Some(FastToWatcher::Ended { reason, message }) => return End::Ended { reason, message },
                Some(_) => {}
                None => return lost("the connection closed"),
            },
            _ = ping.tick() => {
                ping_id = ping_id.wrapping_add(1);
                let m = FastToSharer::Ping { id: ping_id, t_us: unix_us() };
                if write_frame(&mut sess.send, &m, MAX_MSG).await.is_err() {
                    return lost("the connection closed");
                }
            }
            c = cmds.recv() => match c {
                Some(Cmd::RequestKey) => ask = Some(order.next),
                Some(Cmd::Stop) | None => return End::Stopped,
            },
            _ = tick.tick() => {
                let now = Instant::now();
                if let Some(missing) = order.overdue(now, gap_limit) {
                    ask = Some(missing);
                } else if order.need_key && got_any && ask.is_none()
                    && now.duration_since(asked_at) > Duration::from_millis(500)
                {
                    // Still no key picture: ask again.
                    ask = Some(order.next);
                }
                let quiet = mono_ms().saturating_sub(alive.load(Ordering::Relaxed));
                if quiet > STALL_AFTER.as_millis() as u64 {
                    return End::Lost(format!("nothing arrived for {quiet} ms"));
                }
            }
            _ = stat.tick() => {
                let lost_now = (order.lost - seen_lost) as u32;
                let late_now = (order.late - seen_late) as u32;
                let skipped = skipped_now.saturating_sub(seen_skipped);
                seen_lost = order.lost;
                seen_late = order.late;
                seen_skipped = skipped_now;
                let s = std::mem::take(&mut sec);
                let expected = s.delivered + lost_now + skipped;
                kept.delivered += s.delivered as u64;
                kept.expected += expected as u64;
                let mut l = s.latency_us;
                l.sort_unstable();
                let at = |f: f64| l[((l.len() as f64 * f) as usize).min(l.len() - 1)] as f32 / 1000.0;
                let stats = LinkStats {
                    delivered: s.delivered,
                    bytes: s.bytes,
                    expected,
                    lost: lost_now,
                    late: late_now,
                    skipped,
                    repeated: s.repeated,
                    keys: s.keys,
                    latency_ms: (!l.is_empty()).then(|| [at(0.5), at(0.95), at(1.0)]),
                    capture_ms: ms(s.capture_us, s.timed),
                    encode_ms: ms(s.encode_us, s.timed),
                    send_ms: ms(s.send_us, s.timed),
                    network_ms: ms(s.network_us, s.timed),
                    receive_ms: ms(s.receive_us, s.timed),
                    rtt_ms: kept.clock.rtt_us as f32 / 1000.0,
                    clock_offset_ms: kept.clock.offset_us as f64 / 1000.0,
                    total_delivered: kept.delivered,
                    total_expected: kept.expected,
                    reconnects: kept.reconnects,
                };
                let _ = events.try_send(FastEvent::Stats(stats));
            }
            e = sess.conn.closed() => return End::Lost(e.to_string()),
            _ = events.closed() => return End::Stopped,
        }
        if let Some(lost_since) = ask
            && asked_at.elapsed() > Duration::from_millis(200)
        {
            ask = None;
            asked_at = Instant::now();
            let m = FastToSharer::KeyPicture { lost_since };
            if write_frame(&mut sess.send, &m, MAX_MSG).await.is_err() {
                return lost("the connection closed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pic(seq: u64, key: bool) -> Arrived {
        Arrived {
            header: FastHeader {
                seq,
                key,
                pts_us: 0,
                captured_unix_us: 0,
                capture_us: 0,
                encode_us: 0,
                sent_unix_us: 0,
                width: 16,
                height: 16,
                len: 0,
                repeat: false,
                skipped: 0,
                dropped: 0,
            },
            data: Vec::new(),
            at_unix_us: 0,
        }
    }

    fn seqs(v: &[Arrived]) -> Vec<u64> {
        v.iter().map(|a| a.header.seq).collect()
    }

    /// A picture's header goes out as a frame, so `read_frame` on the watching
    /// side gets it back and the picture's bytes follow it.
    #[tokio::test]
    async fn a_picture_header_is_read_back_and_its_bytes_follow() {
        let h = pic(7, true).header;
        let mut bytes = picture_head(&h).unwrap();
        bytes.extend_from_slice(b"picture bytes");
        let mut r = &bytes[..];
        let back: FastHeader = read_frame(&mut r, MAX_MSG).await.unwrap();
        assert_eq!(back, h);
        assert_eq!(r, b"picture bytes");
    }

    #[test]
    fn pictures_come_out_in_order_from_a_key_picture() {
        let mut r = Reorder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        // Nothing before the first key picture.
        r.push(pic(2, false), now, &mut out);
        assert!(out.is_empty());
        r.push(pic(1, true), now, &mut out);
        assert_eq!(seqs(&out), [1]);
        // 2 was dropped while waiting for the key; 4 and 3 arrive swapped.
        out.clear();
        r.push(pic(3, false), now, &mut out);
        assert!(out.is_empty(), "3 waits for 2");
        assert!(r.gap.is_some());
        r.push(pic(2, false), now, &mut out);
        assert_eq!(seqs(&out), [2, 3]);
        assert!(r.gap.is_none());
        assert_eq!((r.lost, r.late), (0, 0));
    }

    #[test]
    fn a_gap_is_given_up_and_a_key_picture_jumps_ahead() {
        let mut r = Reorder::new();
        let t0 = Instant::now();
        let mut out = Vec::new();
        r.push(pic(1, true), t0, &mut out);
        r.push(pic(3, false), t0, &mut out);
        r.push(pic(4, false), t0, &mut out);
        assert_eq!(seqs(&out), [1]);
        let limit = Duration::from_millis(40);
        assert_eq!(r.overdue(t0 + Duration::from_millis(10), limit), None);
        assert_eq!(r.overdue(t0 + Duration::from_millis(50), limit), Some(2));
        assert!(r.need_key);
        // What comes without a key picture is not shown.
        out.clear();
        r.push(pic(5, false), t0, &mut out);
        assert!(out.is_empty());
        // The late picture 2 is too late; the key picture 7 starts again.
        r.push(pic(7, true), t0, &mut out);
        assert_eq!(seqs(&out), [7]);
        assert_eq!(r.lost, 5, "2 to 6 never got through");
        r.push(pic(2, false), t0, &mut out);
        assert_eq!(r.late, 1);
        out.clear();
        r.push(pic(8, false), t0, &mut out);
        assert_eq!(seqs(&out), [8]);
    }

    #[test]
    fn a_key_picture_overtakes_pictures_still_waiting() {
        let mut r = Reorder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        r.push(pic(1, true), now, &mut out);
        r.push(pic(3, false), now, &mut out);
        r.push(pic(6, false), now, &mut out);
        out.clear();
        r.push(pic(5, true), now, &mut out);
        assert_eq!(
            seqs(&out),
            [5, 6],
            "3 is dropped, 6 follows the key picture"
        );
        assert_eq!(r.lost, 3, "2, 3 and 4");
    }

    #[test]
    fn the_clock_takes_the_quickest_round_trip() {
        let mut c = Clock::default();
        // The sharing computer's clock is 5 s ahead; a slow round trip first.
        c.pong(1_000_000, 6_030_000, 1_080_000);
        assert!(c.known);
        assert_eq!(c.rtt_us, 80_000);
        c.pong(2_000_000, 7_001_000, 2_002_000);
        assert_eq!(c.rtt_us, 2_000);
        assert_eq!(c.offset_us, 5_000_000);
    }

    #[test]
    fn the_sender_skips_when_the_window_is_full_and_gives_up_when_late() {
        let f = FastFlow::new(30);
        let i = Duration::from_millis(33);
        let mut tickets = Vec::new();
        for n in 0..window(30) {
            match f.turn(i) {
                Turn::Go { ticket, key, .. } => {
                    assert_eq!(key, n == 0, "only the first is a key picture");
                    tickets.push(ticket);
                }
                _ => panic!("room for {} pictures", window(30)),
            }
        }
        // Full: this turn is skipped (after waiting one interval for room).
        let t = Instant::now();
        assert!(matches!(f.turn(i), Turn::Skip));
        assert!(t.elapsed() >= i);
        // An acknowledgement makes room.
        f.acked(tickets[0], Duration::from_millis(3));
        assert!(matches!(f.turn(i), Turn::Go { key: false, .. }));
        // Nothing is acknowledged for longer than the deadline: all are given up,
        // and the next picture is a key picture, alone.
        std::thread::sleep(Duration::from_millis(270));
        let generation = *f.generation.borrow();
        match f.turn(i) {
            Turn::Go { ticket, key, .. } => {
                assert!(key, "a key picture after a give-up");
                assert_eq!(*f.generation.borrow(), generation + 1);
                assert!(f.begin(ticket).is_some());
                assert!(f.begin(tickets[1]).is_none(), "the old ones were given up");
                assert!(f.dropped() >= window(30) as u32);
                // Only that one until it is acknowledged.
                assert!(matches!(f.turn(i), Turn::Skip));
                f.acked(ticket, Duration::from_millis(3));
                assert!(matches!(f.turn(i), Turn::Go { key: false, .. }));
            }
            _ => panic!("a key picture goes out"),
        }
        f.stop();
        assert!(matches!(f.turn(i), Turn::Stop));
    }
}
