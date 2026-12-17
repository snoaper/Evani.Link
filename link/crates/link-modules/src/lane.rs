//! The lanes: one per feature module and paired computer. Everything that comes for a
//! module from one paired computer (its link changes, job messages, streams and
//! connections, and the order to end its sessions) waits on that one lane, in the
//! order it came, whichever transport carried it, and is handed over one piece at a
//! time on a thread of the lane's own. Each piece goes to the module's instance for the
//! transport it came on: the transport travels with the work ([`Item`]).
//!
//! So:
//!
//! - **One computer's work for one module keeps its order across both transports.** A
//!   link whose path moves between the home network and the internet (a LAN path
//!   falling back to the relay, or coming back) can't put a later job message before an
//!   earlier one, or an older link change after a newer one: both instances of a module
//!   share one backend (one job engine per computer, one screen share), and in Evani.Link
//!   0.6.5 everything was handled in one order.
//! - **A module that is slow or stuck holds up only its own work from that computer.**
//!   Every other module, and the same module for every other computer, keep getting
//!   their work at once. The node's stream router and the agent's event loop only put
//!   work on lanes and never wait for a module.
//! - **A stuck module can't use up the link's stream credit.** The one link a paired
//!   computer has carries every module's streams, and QUIC lets that computer have only
//!   so many open at once. Streams and connections waiting on one lane are capped at
//!   [`STREAM_BUDGET`]; past it, new ones are refused with the link's "error" code at
//!   once (as for a module that is switched off), so they never pile up behind a stuck
//!   module, and the other modules keep their credit.
//! - **A lane that is full ([`MAX_QUEUED`]) keeps the newest link change** instead of
//!   dropping it: the older ones waiting for the same instance are dropped, as the
//!   newest says where the link is now.
//!
//! A lane's thread starts when work arrives and ends after a quiet while ([`LINGER`]),
//! so idle computers cost no threads. It enters the agent's Tokio runtime, so a module
//! can start tasks from there as before. Before the lanes are opened (no runtime), work
//! runs on the caller's thread, as everything did in Evani.Link 0.6.5, still one piece
//! at a time per lane.

use std::{
    collections::{HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use link_core::node::PeerStatus;
use link_proto::{Msg, StreamKind, close_code};
use tokio::{runtime::Handle, sync::oneshot};
use tracing::{info, warn};

use crate::{
    instance::{Instance, SLOW_CALL},
    module::ModuleId,
};

/// At most this much work waits on one lane (one module, one paired computer); more is
/// turned away (a stream or connection refused with "error", a job message dropped)
/// until the module catches up. A link change is never turned away: it replaces the
/// older ones waiting for the same instance.
pub const MAX_QUEUED: usize = 4096;

/// At most this many streams and connections wait on one lane (one module, one paired
/// computer). More are refused with the link's "error" code at once, so a module that is
/// stuck holds at most this many of the stream credit the computer's link shares with
/// every other module. Far above what one module ever has waiting while it answers: a
/// lane hands each over in microseconds.
pub const STREAM_BUDGET: usize = 32;

/// A lane busy with one piece of work for this long is said to be stuck in the log
/// (once), the next time work arrives for it.
pub(crate) const STUCK_NOTE: Duration = Duration::from_secs(5);

/// A lane's thread with nothing to do ends after this long (the next work starts a new
/// one).
pub(crate) const LINGER: Duration = Duration::from_secs(10);

/// One piece of work for one instance, about one paired computer.
pub(crate) enum Work {
    /// A link changed. Each of `heard` is dropped once the instance has had the change,
    /// or couldn't have it (switched off, failed, stopped, turned away).
    Peer {
        status: PeerStatus,
        heard: Vec<oneshot::Sender<()>>,
    },
    /// A control message of a class the module owns.
    Message { peer: EndpointId, msg: Msg },
    /// A two-way stream on the link (its first byte already read).
    Stream {
        peer: EndpointId,
        kind: StreamKind,
        send: SendStream,
        recv: RecvStream,
    },
    /// A one-way stream on the link (its first byte already read).
    Uni {
        peer: EndpointId,
        kind: StreamKind,
        recv: RecvStream,
    },
    /// A connection beside the link (screen, camera, microphone).
    Conn {
        peer: EndpointId,
        alpn: &'static [u8],
        conn: Connection,
    },
    /// End this computer's sessions of the instance, of run `run` (a task serving it
    /// faulted, or the instance failed or was switched off). It goes ahead of the work
    /// waiting on the lane: it runs as soon as the piece in hand is done.
    StopPeer { peer: EndpointId, run: u64 },
}

impl Work {
    /// What it is, for log lines and fault reports.
    pub(crate) fn what(&self) -> &'static str {
        match self {
            Work::Peer { .. } => "a link change",
            Work::Message { .. } => "a message",
            Work::Stream { .. } | Work::Uni { .. } => "a stream",
            Work::Conn { .. } => "a connection",
            Work::StopPeer { .. } => "ending a computer's sessions",
        }
    }

    /// The paired computer it is about (and so its lane).
    pub(crate) fn peer(&self) -> EndpointId {
        match self {
            Work::Peer { status, .. } => status.key,
            Work::Message { peer, .. }
            | Work::Stream { peer, .. }
            | Work::Uni { peer, .. }
            | Work::Conn { peer, .. }
            | Work::StopPeer { peer, .. } => *peer,
        }
    }

    /// A stream or connection: it holds the other computer's stream credit (or a
    /// connection) while it waits, and counts against [`STREAM_BUDGET`].
    fn held(&self) -> bool {
        matches!(
            self,
            Work::Stream { .. } | Work::Uni { .. } | Work::Conn { .. }
        )
    }

    /// Turns it away, as for an instance that is switched off or has failed: a stream
    /// is refused with the link's "error" code, a connection is closed with "error"
    /// and `module_stopped`; a link change or a message is dropped.
    pub(crate) fn refuse(self) {
        match self {
            Work::Stream { recv, .. } | Work::Uni { recv, .. } => refuse(recv, close_code::ERROR),
            Work::Conn { conn, .. } => {
                conn.close(VarInt::from_u32(close_code::ERROR), b"module_stopped")
            }
            Work::Peer { .. } | Work::Message { .. } | Work::StopPeer { .. } => {}
        }
    }
}

/// Stops a stream with `code`.
pub(crate) fn refuse(mut recv: RecvStream, code: u32) {
    let _ = recv.stop(VarInt::from_u32(code));
}

/// A piece of work and the instance (the transport) it is for.
pub(crate) struct Item {
    pub inst: Arc<Instance>,
    pub work: Work,
}

impl Item {
    /// Turned away before or after it waited.
    fn refuse(self, waited: bool) {
        if waited {
            self.inst.unqueue();
        }
        self.work.refuse();
    }
}

#[derive(Clone)]
enum Mode {
    /// Not opened yet: work runs on the caller's thread.
    Inline,
    /// A thread of the lane's own, in this runtime, takes the work.
    Open(Handle),
    /// The module set stopped: work is turned away.
    Closed,
}

/// What a lane is busy with now.
struct Busy {
    inst: Arc<Instance>,
    what: &'static str,
    since: Instant,
    /// Said to be stuck in the log.
    told: bool,
}

struct Inner {
    mode: Mode,
    queue: VecDeque<Item>,
    /// Streams and connections in `queue`.
    held: usize,
    /// A thread (or, inline, a caller) is taking work from the lane.
    draining: bool,
    busy: Option<Busy>,
    /// Said in the log that it is full, or over its stream budget (until it has room).
    full_told: bool,
    budget_told: bool,
}

/// One module's lane for one paired computer.
pub(crate) struct Lane {
    module: ModuleId,
    peer: EndpointId,
    /// The computer's name when the lane was made, for log lines (so a log line never
    /// asks the node while the lane is locked).
    name: String,
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Lane {
    fn new(module: ModuleId, peer: EndpointId, name: String, mode: Mode) -> Lane {
        Lane {
            module,
            peer,
            name,
            inner: Mutex::new(Inner {
                mode,
                queue: VecDeque::new(),
                held: 0,
                draining: false,
                busy: None,
                full_told: false,
                budget_told: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// "screen sharing on the local transport for Desk", for log lines.
    fn who(&self, inst: &Instance) -> String {
        format!("{} for {}", inst.who(), self.name)
    }

    /// From inline to a thread of its own in `rt`.
    fn open(&self, rt: &Handle) {
        let mut g = self.lock();
        if matches!(g.mode, Mode::Inline) {
            g.mode = Mode::Open(rt.clone());
        }
    }

    /// Closes the lane: the work waiting on it is turned away (streams refused with
    /// "error"), new work is turned away, and its thread ends.
    fn close(&self) {
        let waiting = {
            let mut g = self.lock();
            g.mode = Mode::Closed;
            g.held = 0;
            std::mem::take(&mut g.queue)
        };
        self.wake.notify_all();
        for item in waiting {
            item.refuse(true);
        }
    }

    /// Puts `item` on the lane, behind the work waiting there (a [`Work::StopPeer`]
    /// goes ahead of it); it never waits for the module, unless the lane isn't opened
    /// and this caller takes the work itself.
    fn push(self: &Arc<Self>, mut item: Item) {
        let mut g = self.lock();
        if matches!(g.mode, Mode::Closed) {
            drop(g);
            return item.refuse(false);
        }
        self.note_stuck(&mut g);
        if item.work.held() && g.held >= STREAM_BUDGET {
            if !g.budget_told {
                g.budget_told = true;
                warn!(
                    "Evani.Link's {} has {STREAM_BUDGET} streams waiting; it turns new ones \
                     away until it catches up. Every other feature carries on.",
                    self.who(&item.inst)
                );
            }
            drop(g);
            return item.refuse(false);
        }
        if g.queue.len() >= MAX_QUEUED {
            match &mut item.work {
                // The newest link change says where the link is now: it replaces the
                // older ones waiting for the same instance, and is done for them too.
                Work::Peer { heard, .. } => {
                    let older = take_changes(&mut g.queue, &item.inst);
                    heard.extend(older);
                }
                Work::StopPeer { .. } => {}
                _ => {
                    if !g.full_told {
                        g.full_told = true;
                        warn!(
                            "Evani.Link's {} has {MAX_QUEUED} things waiting; it turns new \
                             ones away until it catches up. Every other feature carries on.",
                            self.who(&item.inst)
                        );
                    }
                    drop(g);
                    return item.refuse(false);
                }
            }
        }
        if item.work.held() {
            g.held += 1;
        }
        item.inst.enqueue();
        if matches!(item.work, Work::StopPeer { .. }) {
            g.queue.push_front(item);
        } else {
            g.queue.push_back(item);
        }
        if g.draining {
            drop(g);
            self.wake.notify_one();
            return;
        }
        g.draining = true;
        let mode = g.mode.clone();
        drop(g);
        let on_thread = match mode {
            Mode::Open(rt) => self.spawn(rt),
            Mode::Inline | Mode::Closed => false,
        };
        if !on_thread {
            self.drain(None);
        }
    }

    /// Starts the lane's thread. False if it can't (the caller takes the work then).
    fn spawn(self: &Arc<Self>, rt: Handle) -> bool {
        let lane = self.clone();
        let started = std::thread::Builder::new()
            .name(format!(
                "evani-link-{}-{}",
                self.module.tag(),
                self.peer.fmt_short()
            ))
            .spawn(move || {
                let _rt = rt.enter();
                lane.drain(Some(LINGER));
            });
        match started {
            Ok(_) => true,
            Err(e) => {
                warn!("Evani.Link couldn't start a module's own thread ({e}); it runs inline.");
                false
            }
        }
    }

    /// Takes the work, one piece at a time, until there is none (for `linger` more, on
    /// a thread of its own).
    fn drain(&self, linger: Option<Duration>) {
        loop {
            let Some(item) = self.next(linger) else {
                return;
            };
            let Item { inst, work } = item;
            let _ = catch_unwind(AssertUnwindSafe(|| inst.take(work)));
            let done = self.lock().busy.take();
            if let Some(b) = done {
                let took = b.since.elapsed();
                if b.told {
                    info!(
                        "Evani.Link's {} answered {} again after {} s.",
                        self.who(&b.inst),
                        b.what,
                        took.as_secs()
                    );
                } else if took >= SLOW_CALL {
                    info!(
                        "Evani.Link's {} took {} ms over {}.",
                        self.who(&b.inst),
                        took.as_millis(),
                        b.what
                    );
                }
            }
        }
    }

    /// The next piece of work, marked as the one in hand; `None` (and the lane no
    /// longer drained) once there is none.
    fn next(&self, linger: Option<Duration>) -> Option<Item> {
        let mut g = self.lock();
        loop {
            if let Some(item) = g.queue.pop_front() {
                if item.work.held() {
                    g.held = g.held.saturating_sub(1);
                }
                if g.held < STREAM_BUDGET / 2 {
                    g.budget_told = false;
                }
                if g.queue.len() < MAX_QUEUED / 2 {
                    g.full_told = false;
                }
                item.inst.unqueue();
                g.busy = Some(Busy {
                    inst: item.inst.clone(),
                    what: item.work.what(),
                    since: Instant::now(),
                    told: false,
                });
                return Some(item);
            }
            match (linger, &g.mode) {
                (Some(wait), Mode::Open(_)) => {
                    let (back, slept) = self
                        .wake
                        .wait_timeout(g, wait)
                        .unwrap_or_else(|p| p.into_inner());
                    g = back;
                    if slept.timed_out() && g.queue.is_empty() {
                        g.draining = false;
                        return None;
                    }
                }
                _ => {
                    g.draining = false;
                    return None;
                }
            }
        }
    }

    fn note_stuck(&self, g: &mut Inner) {
        if let Some(b) = g.busy.as_mut()
            && !b.told
            && b.since.elapsed() >= STUCK_NOTE
        {
            b.told = true;
            warn!(
                "Evani.Link's {} has been busy with {} for {} s; what comes for it waits, \
                 every other feature carries on.",
                self.who(&b.inst),
                b.what,
                b.since.elapsed().as_secs()
            );
        }
    }
}

/// Takes the link changes waiting for `inst` off `queue`: what they were to tell once
/// heard.
fn take_changes(queue: &mut VecDeque<Item>, inst: &Arc<Instance>) -> Vec<oneshot::Sender<()>> {
    let mut heard = Vec::new();
    let mut kept = VecDeque::with_capacity(queue.len());
    for item in queue.drain(..) {
        match item.work {
            Work::Peer { heard: h, .. } if Arc::ptr_eq(&item.inst, inst) => {
                heard.extend(h);
                item.inst.unqueue();
            }
            work => kept.push_back(Item {
                inst: item.inst,
                work,
            }),
        }
    }
    *queue = kept;
    heard
}

/// Every lane of a module set, by module and paired computer, made when work first
/// comes for one.
pub(crate) struct Lanes {
    state: Mutex<LanesState>,
}

struct LanesState {
    mode: Mode,
    by: HashMap<(ModuleId, EndpointId), Arc<Lane>>,
}

impl Lanes {
    pub(crate) fn new() -> Arc<Lanes> {
        Arc::new(Lanes {
            state: Mutex::new(LanesState {
                mode: Mode::Inline,
                by: HashMap::new(),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, LanesState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Opens the lanes in the current Tokio runtime: each takes its work on a thread of
    /// its own from now on. False (work keeps running on the caller's thread) without a
    /// runtime, or once closed.
    pub(crate) fn open(&self) -> bool {
        let Ok(rt) = Handle::try_current() else {
            return false;
        };
        let mut s = self.lock();
        if !matches!(s.mode, Mode::Inline) {
            return matches!(s.mode, Mode::Open(_));
        }
        s.mode = Mode::Open(rt.clone());
        for lane in s.by.values() {
            lane.open(&rt);
        }
        true
    }

    /// Closes every lane (the module set stopped): work waiting is turned away, new work
    /// too, and their threads end.
    pub(crate) fn close(&self) {
        let lanes: Vec<Arc<Lane>> = {
            let mut s = self.lock();
            s.mode = Mode::Closed;
            s.by.values().cloned().collect()
        };
        for lane in lanes {
            lane.close();
        }
    }

    /// Puts `work` for `inst` on the lane of `inst`'s module and the computer it is
    /// about.
    pub(crate) fn push(&self, inst: Arc<Instance>, work: Work) {
        let key = (inst.module(), work.peer());
        let found = {
            let s = self.lock();
            if matches!(s.mode, Mode::Closed) {
                drop(s);
                return work.refuse();
            }
            s.by.get(&key).cloned()
        };
        let lane = match found {
            Some(lane) => lane,
            None => {
                // The name is looked up before the lanes are locked.
                let name = inst.peer_name(&key.1);
                let mut s = self.lock();
                if matches!(s.mode, Mode::Closed) {
                    drop(s);
                    return work.refuse();
                }
                let mode = s.mode.clone();
                s.by.entry(key)
                    .or_insert_with(|| Arc::new(Lane::new(key.0, key.1, name, mode)))
                    .clone()
            }
        };
        lane.push(Item { inst, work });
    }
}
