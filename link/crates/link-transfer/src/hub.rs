//! The transfer hub (BUILD-PLAN M6): one per agent. It receives the transfer
//! streams the caller's links accept, runs every incoming and outgoing transfer,
//! and holds what they share: the staging folder, the cache, the speed limit and
//! the metered pause.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt};
use link_proto::{StreamKind, TransferId, TransferManifest, TransferPurpose};
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    Direction, EndpointId, MAX_STREAMS, Peer, Progress, START_TIMEOUT, TransferError,
    cache::Cache,
    courtesy::{Courtesy, MeteredCheck, SpeedLimit, SystemMetered},
    error::{Reason, Words},
    manifest::Outgoing,
    names::NameRules,
    recv, send,
    send::SendReport,
    stream_code,
};

/// Decides where an arriving transfer goes and how much disk it may use
/// (SPEC 6.4 "Pre-flight"; the job folder of SPEC 5.2 in BUILD-PLAN M7).
pub trait ReceivePolicy: Send + Sync + 'static {
    /// `Err` declines the transfer with a plain sentence for the sender.
    fn plan(&self, peer: &Peer, manifest: &TransferManifest) -> Result<ReceivePlan, String>;

    /// How long a refusal from [`plan`](Self::plan) is retried before it is final
    /// (default none). Lets a caller register a transfer a moment after the peer
    /// was told to start it.
    fn grace(&self) -> Duration {
        Duration::ZERO
    }
}

/// Where an arriving transfer's files go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivePlan {
    /// The folder the manifest's relative paths are placed under.
    pub dest: PathBuf,
    /// Most bytes this transfer may still need on this computer (for example
    /// the "disk allowed for jobs" setting). `None`: only the free disk counts.
    pub allowed_bytes: Option<u64>,
}

/// Puts every transfer in `<root>/<transfer ID in hex>`, with an optional cap.
#[derive(Debug, Clone)]
pub struct FolderPolicy {
    pub root: PathBuf,
    pub allowed_bytes: Option<u64>,
}

impl ReceivePolicy for FolderPolicy {
    fn plan(&self, _peer: &Peer, manifest: &TransferManifest) -> Result<ReceivePlan, String> {
        Ok(ReceivePlan {
            dest: self.root.join(manifest.transfer.hex()),
            allowed_bytes: self.allowed_bytes,
        })
    }
}

/// The agent's policy: a transfer is taken only when the caller expects it (a
/// job's inputs or result, an update package) and goes where the caller said
/// (BUILD-PLAN M7 `receive_folder`, M9b). Anything else is declined with a plain
/// sentence. Subscribe to the hub's events before calling [`expect`], so the
/// [`HubEvent::IncomingStarted`] of the transfer is not missed.
///
/// [`expect`]: ExpectedTransfers::expect
#[derive(Default)]
pub struct ExpectedTransfers {
    expected: Mutex<Vec<(EndpointId, TransferPurpose, ReceivePlan)>>,
}

impl ExpectedTransfers {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// From now on, a transfer from `peer` for `purpose` goes by `plan`.
    pub fn expect(&self, peer: EndpointId, purpose: TransferPurpose, plan: ReceivePlan) {
        let mut v = self.expected.lock().unwrap_or_else(|e| e.into_inner());
        v.retain(|(p, u, _)| !(*p == peer && *u == purpose));
        v.push((peer, purpose, plan));
    }

    /// Stops expecting it (the job ended or was cancelled).
    pub fn forget(&self, peer: &EndpointId, purpose: &TransferPurpose) {
        self.expected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(p, u, _)| !(p == peer && u == purpose));
    }
}

impl ReceivePolicy for ExpectedTransfers {
    fn plan(&self, peer: &Peer, manifest: &TransferManifest) -> Result<ReceivePlan, String> {
        self.expected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(p, u, _)| *p == peer.id && *u == manifest.purpose)
            .map(|(_, _, plan)| plan.clone())
            .ok_or_else(|| {
                "These files weren't expected here, so they were refused. Start the job again."
                    .to_string()
            })
    }

    fn grace(&self) -> Duration {
        Duration::from_secs(5)
    }
}

/// Test hooks, never set in the product.
#[doc(hidden)]
pub trait TestHooks: Send + Sync + 'static {
    /// Called on the receiver's disk thread just after a chunk's bytes were
    /// written to its partial file (BUILD-PLAN M6 acceptance check 4 damages them).
    fn after_chunk_written(
        &self,
        _path: &str,
        _chunk: u32,
        _part_file: &Path,
        _offset: u64,
        _len: u64,
    ) {
    }

    /// Free disk space the receiver should believe it has where `path` is:
    /// `Some(..)` replaces the system's answer (a synthetic quota, BUILD-PLAN M6
    /// check 14, so no real disk is ever filled); `None` asks the system.
    fn free_space(&self, _path: &Path) -> Option<Option<u64>> {
        None
    }

    /// Called on the sender before a chunk is sent; the sender waits this long
    /// first (a stalled sender, M6 check 10's `timed_out`).
    fn delay_before_sending(&self, _path: &str, _chunk: u32) -> Option<Duration> {
        None
    }
}

/// Limits of a receiving hub (BUILD-PLAN M6, robustness 8). Lowered by tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Most items (files) in one transfer (default 100,000).
    pub max_items: usize,
    /// Most transfers received at once (default 16); one more is declined `busy`.
    pub max_incoming: usize,
    /// With nothing arriving for this long, the missing chunks are asked for
    /// again (default 60 s).
    pub stall_timeout: Duration,
    /// After this many such asks with nothing arriving, the transfer stops with
    /// `timed_out` and keeps what it has (default 3).
    pub stall_retries: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_items: crate::MAX_ITEMS,
            max_incoming: crate::MAX_INCOMING,
            stall_timeout: Duration::from_secs(60),
            stall_retries: 3,
        }
    }
}

/// Settings of a hub.
pub struct HubConfig {
    /// This computer's name, for sentences the other side shows ("Laptop B needs…").
    pub device_name: String,
    /// Partial files and journals, one folder per transfer. Best on the same volume
    /// as the destination folders, so the final move is a rename.
    pub staging_dir: PathBuf,
    /// Where arriving transfers go.
    pub policy: Arc<dyn ReceivePolicy>,
    /// The content-addressed cache, if any. Best on the same volume as the
    /// destinations, so files enter it as hard links.
    pub cache: Option<Arc<Cache>>,
    /// Chunk streams per round, 1 to 8 (default 6).
    pub streams: usize,
    /// Free disk kept beyond what a transfer needs, before it starts and after
    /// every chunk written (default 1 GiB; the plan's floor is 512 MiB).
    pub headroom_bytes: u64,
    /// What this computer can hold (default: [`NameRules::for_this_computer`]).
    pub name_rules: NameRules,
    /// Item count, transfers at once, stall handling (default: [`Limits::default`]).
    pub limits: Limits,
    /// Speed limit for all transfers together, in bytes per second (default none).
    pub speed_limit: Option<u64>,
    /// Pause while the connection is metered (default on).
    pub pause_on_metered: bool,
    /// Where the metered state comes from (default: the system's).
    pub metered: Arc<dyn MeteredCheck>,
    /// Staging folders of transfers that never finished are removed after this
    /// long (default 7 days, like an uncollected result, SPEC 5.4).
    pub staging_max_age: Duration,
    #[doc(hidden)]
    pub test_hooks: Option<Arc<dyn TestHooks>>,
}

impl HubConfig {
    pub fn new(
        device_name: impl Into<String>,
        staging_dir: impl Into<PathBuf>,
        policy: Arc<dyn ReceivePolicy>,
    ) -> Self {
        HubConfig {
            device_name: device_name.into(),
            staging_dir: staging_dir.into(),
            policy,
            cache: None,
            streams: crate::DEFAULT_STREAMS,
            headroom_bytes: crate::DEFAULT_HEADROOM_BYTES,
            name_rules: NameRules::for_this_computer(),
            limits: Limits::default(),
            speed_limit: None,
            pause_on_metered: true,
            metered: Arc::new(SystemMetered::new()),
            staging_max_age: Duration::from_secs(7 * 24 * 3600),
            test_hooks: None,
        }
    }
}

/// A transfer that arrived whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub peer: EndpointId,
    pub transfer: TransferId,
    pub purpose: TransferPurpose,
    /// The destination folder.
    pub dest: PathBuf,
    /// Every file, in manifest order, where it now is.
    pub files: Vec<PathBuf>,
    pub total_bytes: u64,
    /// Bytes that crossed the link in this attempt.
    pub moved_bytes: u64,
    /// Bytes taken from the cache.
    pub cached_bytes: u64,
    /// Bytes already here from an earlier attempt.
    pub resumed_bytes: u64,
    pub rounds: u32,
    pub elapsed: Duration,
}

/// What the hub tells its listeners.
#[derive(Debug, Clone)]
pub enum HubEvent {
    /// A transfer from a peer passed its pre-flight and is starting.
    IncomingStarted {
        peer: EndpointId,
        transfer: TransferId,
        purpose: TransferPurpose,
        progress: watch::Receiver<Progress>,
    },
    /// An incoming transfer ended, whole or not.
    IncomingEnded {
        peer: EndpointId,
        transfer: TransferId,
        result: Result<Arc<Received>, TransferError>,
    },
}

type Key = (EndpointId, TransferId);
/// An incoming transfer that ended, and how.
type Finished = (Key, Result<Arc<Received>, TransferError>);

struct IncomingEntry {
    generation: u64,
    chunks: mpsc::Sender<RecvStream>,
    cancel: CancellationToken,
    cancel_reason: Arc<Mutex<Option<String>>>,
    interrupt: CancellationToken,
    progress: watch::Receiver<Progress>,
    ended: watch::Receiver<bool>,
}

pub(crate) struct HubShared {
    pub device_name: String,
    pub staging_dir: PathBuf,
    pub policy: Arc<dyn ReceivePolicy>,
    pub cache: Option<Arc<Cache>>,
    pub streams: AtomicUsize,
    pub headroom_bytes: u64,
    pub name_rules: NameRules,
    pub limits: Limits,
    pub courtesy: Courtesy,
    pub test_hooks: Option<Arc<dyn TestHooks>>,
    incoming: Mutex<HashMap<Key, IncomingEntry>>,
    outgoing: Mutex<HashMap<TransferId, (u64, CancellationToken)>>,
    finished: Mutex<VecDeque<Finished>>,
    registered: Notify,
    events: broadcast::Sender<HubEvent>,
    generation: AtomicU64,
}

impl HubShared {
    /// The staging folder of one incoming transfer.
    pub fn staging_for(&self, peer: &EndpointId, transfer: &TransferId) -> PathBuf {
        let p: String = peer.as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        self.staging_dir.join(format!("{p}-{}", transfer.hex()))
    }

    fn lock_incoming(&self) -> std::sync::MutexGuard<'_, HashMap<Key, IncomingEntry>> {
        self.incoming.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The transfer hub. Cheap to clone; every clone is the same hub.
#[derive(Clone)]
pub struct TransferHub {
    shared: Arc<HubShared>,
}

impl std::fmt::Debug for TransferHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferHub")
            .field("device_name", &self.shared.device_name)
            .field("staging_dir", &self.shared.staging_dir)
            .finish()
    }
}

/// A transfer being sent. Await [`TransferTask::wait`] for the result.
#[derive(Debug)]
pub struct TransferTask {
    id: TransferId,
    progress: watch::Receiver<Progress>,
    cancel: CancellationToken,
    cancel_reason: Arc<Mutex<Option<String>>>,
    join: tokio::task::JoinHandle<Result<SendReport, TransferError>>,
}

impl TransferTask {
    pub fn id(&self) -> TransferId {
        self.id
    }

    /// Progress updates (about twice a second).
    pub fn progress(&self) -> watch::Receiver<Progress> {
        self.progress.clone()
    }

    /// Cancels on purpose (SPEC 5.5): the receiver is told and deletes its partial
    /// files. `reason` is a short plain phrase, or empty.
    pub fn cancel(&self, reason: &str) {
        *self.cancel_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.to_string());
        self.cancel.cancel();
    }

    /// A handle that can cancel the transfer from elsewhere.
    pub fn canceller(&self) -> impl Fn(&str) + Send + Sync + 'static {
        let token = self.cancel.clone();
        let reason = self.cancel_reason.clone();
        move |why: &str| {
            *reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
            token.cancel();
        }
    }

    /// Waits for the end of the transfer.
    pub async fn wait(self) -> Result<SendReport, TransferError> {
        match self.join.await {
            Ok(r) => r,
            Err(e) => Err(TransferError::Local(
                Reason::Unsupported,
                format!("The transfer stopped unexpectedly on this computer: {e}."),
            )),
        }
    }
}

impl TransferHub {
    /// Starts a hub. Creates the staging folder and removes staging folders older
    /// than [`HubConfig::staging_max_age`].
    pub fn new(cfg: HubConfig) -> Result<TransferHub, TransferError> {
        std::fs::create_dir_all(&cfg.staging_dir).map_err(|e| {
            TransferError::Local(
                Reason::WriteFailed,
                format!(
                    "Can't create the transfer folder {}: {e}.",
                    cfg.staging_dir.display()
                ),
            )
        })?;
        prune_staging(&cfg.staging_dir, cfg.staging_max_age);
        let (events, _) = broadcast::channel(256);
        Ok(TransferHub {
            shared: Arc::new(HubShared {
                device_name: cfg.device_name,
                staging_dir: cfg.staging_dir,
                policy: cfg.policy,
                cache: cfg.cache,
                streams: AtomicUsize::new(cfg.streams.clamp(1, MAX_STREAMS)),
                headroom_bytes: cfg.headroom_bytes,
                name_rules: cfg.name_rules,
                limits: cfg.limits,
                courtesy: Courtesy {
                    speed: SpeedLimit::new(cfg.speed_limit),
                    pause_on_metered: AtomicBool::new(cfg.pause_on_metered),
                    metered: cfg.metered,
                },
                test_hooks: cfg.test_hooks,
                incoming: Mutex::new(HashMap::new()),
                outgoing: Mutex::new(HashMap::new()),
                finished: Mutex::new(VecDeque::new()),
                registered: Notify::new(),
                events,
                generation: AtomicU64::new(0),
            }),
        })
    }

    /// Sends a transfer over `conn` to `peer`. Sending the same [`Outgoing`] again
    /// after an interruption resumes it.
    pub fn send(&self, conn: Connection, peer: Peer, outgoing: Arc<Outgoing>) -> TransferTask {
        let id = outgoing.id();
        let (ptx, prx) = watch::channel(Progress::new(id, Direction::Sending));
        let cancel = CancellationToken::new();
        let interrupt = CancellationToken::new();
        let cancel_reason = Arc::new(Mutex::new(None));
        let generation = self.shared.generation.fetch_add(1, Ordering::Relaxed);
        self.shared
            .outgoing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, (generation, interrupt.clone()));
        let shared = self.shared.clone();
        let ctx = send::SendCtx {
            shared: shared.clone(),
            conn,
            peer,
            outgoing,
            cancel: cancel.clone(),
            cancel_reason: cancel_reason.clone(),
            interrupt: interrupt.clone(),
            progress: ptx,
        };
        let join = tokio::spawn(async move {
            let result = send::run(ctx).await;
            let mut map = shared.outgoing.lock().unwrap_or_else(|e| e.into_inner());
            if map.get(&id).is_some_and(|(g, _)| *g == generation) {
                map.remove(&id);
            }
            result
        });
        TransferTask {
            id,
            progress: prx,
            cancel,
            cancel_reason,
            join,
        }
    }

    /// Hands over a two-way stream the link accepted whose first byte was
    /// [`StreamKind::TransferControl`]. The hub reads the transfer ID and the
    /// manifest and runs the transfer in its own task.
    pub fn incoming_control(&self, peer: Peer, send: SendStream, recv: RecvStream) {
        let hub = self.clone();
        tokio::spawn(async move { hub.run_incoming(peer, send, recv).await });
    }

    /// Hands over a one-way stream the link accepted whose first byte was
    /// [`StreamKind::TransferChunks`].
    pub fn incoming_chunks(&self, peer: EndpointId, recv: RecvStream) {
        let hub = self.clone();
        tokio::spawn(async move { hub.route_chunks(peer, recv).await });
    }

    /// Listen for incoming transfers starting and ending.
    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.shared.events.subscribe()
    }

    /// Progress of an incoming transfer that is running.
    pub fn incoming_progress(
        &self,
        peer: &EndpointId,
        transfer: &TransferId,
    ) -> Option<watch::Receiver<Progress>> {
        self.shared
            .lock_incoming()
            .get(&(*peer, *transfer))
            .map(|e| e.progress.clone())
    }

    /// Incoming transfers that are running.
    pub fn active_incoming(&self) -> Vec<(EndpointId, TransferId)> {
        self.shared.lock_incoming().keys().copied().collect()
    }

    /// Keep a restart from interrupting either end of a desktop file copy.
    pub fn busy(&self) -> bool {
        if !self.shared.lock_incoming().is_empty() {
            return true;
        }
        !self
            .shared
            .outgoing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Waits until an incoming transfer has ended (or returns at once if it ended
    /// recently). For a job's inputs (SPEC 5.2) before `JobStart` is acted on.
    pub async fn wait_received(
        &self,
        peer: &EndpointId,
        transfer: &TransferId,
    ) -> Result<Arc<Received>, TransferError> {
        let key = (*peer, *transfer);
        let mut events = self.subscribe();
        loop {
            if let Some(r) = self.finished_result(&key) {
                return r;
            }
            match events.recv().await {
                Ok(HubEvent::IncomingEnded {
                    peer: p,
                    transfer: t,
                    result,
                }) if (p, t) == key => return result,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(TransferError::Local(
                        Reason::Unsupported,
                        "The transfer service stopped.".into(),
                    ));
                }
            }
        }
    }

    fn finished_result(&self, key: &Key) -> Option<Result<Arc<Received>, TransferError>> {
        self.shared
            .finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, r)| r.clone())
    }

    /// Cancels an incoming transfer on purpose (SPEC 5.5): the sender is told and
    /// the partial files are deleted. Returns false if it was not running.
    pub fn cancel_incoming(&self, peer: &EndpointId, transfer: &TransferId, reason: &str) -> bool {
        let map = self.shared.lock_incoming();
        match map.get(&(*peer, *transfer)) {
            Some(e) => {
                *e.cancel_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(reason.to_string());
                e.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// Stops every running transfer at a chunk boundary and keeps what arrived, so
    /// each resumes later (SPEC 8.1: going to sleep, quitting, updating).
    pub fn interrupt_all(&self) {
        for e in self.shared.lock_incoming().values() {
            e.interrupt.cancel();
        }
        for t in self
            .shared
            .outgoing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            t.1.cancel();
        }
    }

    /// Stops every transfer coming in from `peer` at a chunk boundary and keeps what
    /// arrived, so each resumes later, as [`TransferHub::interrupt_all`] does for all of
    /// them (the part of Evani.Link taking that computer's transfers stopped). Returns
    /// how many it stopped.
    pub fn interrupt_from(&self, peer: &EndpointId) -> usize {
        let map = self.shared.lock_incoming();
        let mut n = 0;
        for ((from, _), e) in map.iter() {
            if from == peer {
                e.interrupt.cancel();
                n += 1;
            }
        }
        n
    }

    /// Deletes the partial files of an incoming transfer that is not running (a
    /// cancelled job whose sender is away, SPEC 5.5).
    pub fn discard_partial(&self, peer: &EndpointId, transfer: &TransferId) -> std::io::Result<()> {
        if self
            .shared
            .lock_incoming()
            .contains_key(&(*peer, *transfer))
        {
            return Err(std::io::Error::other(
                "the transfer is still running; cancel it first",
            ));
        }
        match std::fs::remove_dir_all(self.shared.staging_for(peer, transfer)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Changes the speed limit (bytes per second, `None` for none) at once.
    pub fn set_speed_limit(&self, bytes_per_sec: Option<u64>) {
        self.shared.courtesy.speed.set(bytes_per_sec);
    }

    pub fn speed_limit(&self) -> Option<u64> {
        self.shared.courtesy.speed.get()
    }

    /// Turns the pause on metered connections on or off.
    pub fn set_pause_on_metered(&self, on: bool) {
        self.shared
            .courtesy
            .pause_on_metered
            .store(on, Ordering::Relaxed);
    }

    /// Chunk streams per round for new rounds (clamped to 1..=8).
    pub fn set_streams(&self, n: usize) {
        self.shared
            .streams
            .store(n.clamp(1, MAX_STREAMS), Ordering::Relaxed);
    }

    pub fn cache(&self) -> Option<Arc<Cache>> {
        self.shared.cache.clone()
    }

    async fn run_incoming(self, peer: Peer, mut send: SendStream, mut recv: RecvStream) {
        let _ = send.set_priority(StreamKind::TransferControl.priority());
        let mut id = [0u8; 16];
        match tokio::time::timeout(START_TIMEOUT, recv.read_exact(&mut id)).await {
            Ok(Ok(())) => {}
            _ => {
                let _ = recv.stop(VarInt::from_u32(stream_code::PROTOCOL));
                let _ = send.reset(VarInt::from_u32(stream_code::PROTOCOL));
                return;
            }
        }
        let id = TransferId(id);
        let key = (peer.id, id);
        let shared = self.shared.clone();

        // One run per transfer: a sender that reconnects replaces the old run,
        // which stops at a chunk boundary and keeps its journal.
        let (chunk_tx, chunk_rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let cancel_reason = Arc::new(Mutex::new(None));
        let interrupt = CancellationToken::new();
        let (ptx, prx) = watch::channel(Progress::new(id, Direction::Receiving));
        let (ended_tx, ended_rx) = watch::channel(false);
        let generation = shared.generation.fetch_add(1, Ordering::Relaxed);
        enum Slot {
            Taken,
            Busy,
            Old(u64, CancellationToken, watch::Receiver<bool>),
        }
        loop {
            let slot = {
                let mut map = shared.lock_incoming();
                match map.get(&key) {
                    Some(e) => Slot::Old(e.generation, e.interrupt.clone(), e.ended.clone()),
                    // Robustness 8: one transfer more than this computer takes at
                    // once is declined `busy` (a resumed one replaces its old run
                    // above and is never counted twice).
                    None if map.len() >= shared.limits.max_incoming => Slot::Busy,
                    None => {
                        map.insert(
                            key,
                            IncomingEntry {
                                generation,
                                chunks: chunk_tx.clone(),
                                cancel: cancel.clone(),
                                cancel_reason: cancel_reason.clone(),
                                interrupt: interrupt.clone(),
                                progress: prx.clone(),
                                ended: ended_rx.clone(),
                            },
                        );
                        Slot::Taken
                    }
                }
            };
            let (old_generation, old_interrupt, mut old_ended) = match slot {
                Slot::Taken => break,
                Slot::Busy => {
                    decline_busy(&shared, &peer, id, send, recv).await;
                    return;
                }
                Slot::Old(g, i, e) => (g, i, e),
            };
            old_interrupt.cancel();
            let _ =
                tokio::time::timeout(Duration::from_secs(120), old_ended.wait_for(|ended| *ended))
                    .await;
            // If the old run is stuck, take its place anyway.
            let mut map = shared.lock_incoming();
            if map
                .get(&key)
                .is_some_and(|e| e.generation == old_generation)
            {
                map.remove(&key);
            }
        }
        shared.registered.notify_waiters();

        let job = recv::RecvJob {
            shared: shared.clone(),
            peer: peer.clone(),
            id,
            send,
            recv,
            chunks: chunk_rx,
            cancel,
            cancel_reason,
            interrupt,
            progress: ptx,
        };
        let result = recv::run(job).await.map(Arc::new);
        if let Err(e) = &result {
            tracing::info!(
                transfer = %id.hex(),
                peer = %peer.id.fmt_short(),
                code = e.code(),
                "incoming transfer ended: {e}"
            );
        }
        {
            let mut map = shared.lock_incoming();
            if map.get(&key).is_some_and(|e| e.generation == generation) {
                map.remove(&key);
            }
        }
        let _ = ended_tx.send(true);
        // A run that was replaced by a newer one is not reported as the end.
        let replaced = shared.lock_incoming().contains_key(&key);
        if !replaced {
            {
                let mut fin = shared.finished.lock().unwrap_or_else(|e| e.into_inner());
                fin.push_back((key, result.clone()));
                while fin.len() > 256 {
                    fin.pop_front();
                }
            }
            let _ = shared.events.send(HubEvent::IncomingEnded {
                peer: peer.id,
                transfer: id,
                result,
            });
        }
    }
}

/// Declines a transfer because this computer is already receiving the most it
/// takes at once: reads the sender's list of files first (so the sender is
/// listening for the answer), then answers with the `busy` sentence.
async fn decline_busy(
    shared: &HubShared,
    peer: &Peer,
    id: TransferId,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let _ = tokio::time::timeout(
        START_TIMEOUT,
        link_proto::read_frame::<_, link_proto::Msg>(&mut recv, crate::MAX_MANIFEST_FRAME),
    )
    .await;
    let sentence = Reason::Busy.sentence(&Words {
        receiver: shared.device_name.clone(),
        ..Default::default()
    });
    let e = crate::recv::decline(&mut send, id, Reason::Busy, sentence).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), send.stopped()).await;
    tracing::info!(
        transfer = %id.hex(),
        peer = %peer.id.fmt_short(),
        code = e.code(),
        "incoming transfer declined: {e}"
    );
}

impl TransferHub {
    pub(crate) fn notify_started(
        shared: &HubShared,
        peer: EndpointId,
        transfer: TransferId,
        purpose: TransferPurpose,
        progress: watch::Receiver<Progress>,
    ) {
        let _ = shared.events.send(HubEvent::IncomingStarted {
            peer,
            transfer,
            purpose,
            progress,
        });
    }

    async fn route_chunks(self, peer: EndpointId, mut recv: RecvStream) {
        let mut id = [0u8; 16];
        match tokio::time::timeout(START_TIMEOUT, recv.read_exact(&mut id)).await {
            Ok(Ok(())) => {}
            _ => {
                let _ = recv.stop(VarInt::from_u32(stream_code::PROTOCOL));
                return;
            }
        }
        let key = (peer, TransferId(id));
        // The sender opens chunk streams only after the receiver's answer, so the
        // transfer is normally registered; wait a little in case this task ran early.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let notified = self.shared.registered.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let tx = self
                .shared
                .lock_incoming()
                .get(&key)
                .map(|e| e.chunks.clone());
            if let Some(tx) = tx {
                if let Err(mpsc::error::SendError(mut recv)) = tx.send(recv).await {
                    let _ = recv.stop(VarInt::from_u32(stream_code::UNKNOWN));
                }
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let _ = recv.stop(VarInt::from_u32(stream_code::UNKNOWN));
                return;
            }
        }
    }
}

/// Runs the accept loop of one link for transfer streams only: reads each new
/// stream's first byte and hands transfer streams to `hub`; refuses other kinds.
/// Returns when the connection closes. The agent, whose link also carries control
/// and job streams, runs its own loop and calls [`TransferHub::incoming_control`]
/// and [`TransferHub::incoming_chunks`] the same way.
pub async fn serve_incoming(conn: Connection, hub: TransferHub, peer: Peer) -> ConnectionError {
    loop {
        tokio::select! {
            bi = conn.accept_bi() => match bi {
                Ok((send, recv)) => {
                    let hub = hub.clone();
                    let peer = peer.clone();
                    tokio::spawn(async move { route_bi(hub, peer, send, recv).await });
                }
                Err(e) => return e,
            },
            uni = conn.accept_uni() => match uni {
                Ok(recv) => {
                    let hub = hub.clone();
                    let id = peer.id;
                    tokio::spawn(async move { route_uni(hub, id, recv).await });
                }
                Err(e) => return e,
            },
        }
    }
}

async fn read_kind(recv: &mut RecvStream) -> Option<StreamKind> {
    let mut b = [0u8; 1];
    match tokio::time::timeout(START_TIMEOUT, recv.read_exact(&mut b)).await {
        Ok(Ok(())) => StreamKind::from_byte(b[0]),
        _ => None,
    }
}

async fn route_bi(hub: TransferHub, peer: Peer, mut send: SendStream, mut recv: RecvStream) {
    match read_kind(&mut recv).await {
        Some(StreamKind::TransferControl) => hub.incoming_control(peer, send, recv),
        _ => {
            let _ = recv.stop(VarInt::from_u32(stream_code::PROTOCOL));
            let _ = send.reset(VarInt::from_u32(stream_code::PROTOCOL));
        }
    }
}

async fn route_uni(hub: TransferHub, peer: EndpointId, mut recv: RecvStream) {
    match read_kind(&mut recv).await {
        Some(StreamKind::TransferChunks) => hub.incoming_chunks(peer, recv),
        _ => {
            let _ = recv.stop(VarInt::from_u32(stream_code::PROTOCOL));
        }
    }
}

/// Removes staging folders whose newest file is older than `max_age`.
fn prune_staging(dir: &Path, max_age: Duration) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let newest = std::fs::read_dir(&path)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.metadata().ok()?.modified().ok())
            .chain(entry.metadata().ok().and_then(|m| m.modified().ok()))
            .max();
        if let Some(t) = newest
            && now.duration_since(t).unwrap_or_default() > max_age
        {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::JobId;

    fn manifest(purpose: TransferPurpose) -> TransferManifest {
        TransferManifest {
            transfer: TransferId([0; 16]),
            purpose,
            chunk_size: crate::DEFAULT_CHUNK_SIZE,
            files: vec![],
        }
    }

    #[test]
    fn expected_transfers_take_only_what_was_announced() {
        let a = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let b = iroh::SecretKey::from_bytes(&[2; 32]).public();
        let policy = ExpectedTransfers::new();
        let job = TransferPurpose::JobInputs(JobId([7; 16]));
        let from_a = Peer::new(a, "Laptop A");
        let err = policy.plan(&from_a, &manifest(job.clone())).unwrap_err();
        assert!(err.contains("weren't expected"), "{err}");
        policy.expect(
            a,
            job.clone(),
            ReceivePlan {
                dest: PathBuf::from("jobs/7"),
                allowed_bytes: Some(10),
            },
        );
        let plan = policy.plan(&from_a, &manifest(job.clone())).unwrap();
        assert_eq!(plan.dest, PathBuf::from("jobs/7"));
        assert_eq!(plan.allowed_bytes, Some(10));
        assert!(
            policy
                .plan(&Peer::new(b, "Laptop B"), &manifest(job.clone()))
                .is_err(),
            "another peer is refused"
        );
        assert!(
            policy
                .plan(&from_a, &manifest(TransferPurpose::Diagnostic))
                .is_err(),
            "another purpose is refused"
        );
        policy.forget(&a, &job);
        assert!(policy.plan(&from_a, &manifest(job)).is_err());
    }

    #[test]
    fn staging_folders_are_per_peer_and_transfer() {
        let a = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let dir = crate::test_dir("hub-staging");
        let hub = TransferHub::new(HubConfig::new(
            "Laptop B",
            dir.join("staging"),
            Arc::new(FolderPolicy {
                root: dir.join("dest"),
                allowed_bytes: None,
            }),
        ))
        .unwrap();
        let s = hub.shared.staging_for(&a, &TransferId([0xab; 16]));
        let name = s.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name.len(), 16 + 1 + 32);
        assert!(name.ends_with(&"ab".repeat(16)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
