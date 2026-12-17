//! One module on one transport: an [`Instance`]. Each has its own on/off switch, its
//! own health, its own tasks and its own fault wall. Its work comes through the lanes
//! ([`crate::lane`]): one per module and paired computer, shared by the module's two
//! instances, so one computer's work for one module keeps its order whichever transport
//! carries it, each piece handed to the instance of the transport it came on.
//!
//! What the wall does, exactly:
//!
//! - **A panic in a call** into the module (a link change, a message, a stream or
//!   connection handed over, its start) marks this instance [`Health::Failed`]: its
//!   tasks end, the module ends its sessions with every computer this instance served
//!   ([`FeatureModule::stop_peer`], on each computer's lane), it says so in the log, and
//!   the [`crate::ModuleSet`] starts it again after a pause. The pause doubles with each
//!   fault in a row and goes back to the shortest once the instance has run for a
//!   healthy while ([`crate::RestartPlan`]).
//! - **A panic in one of its tasks** ([`Ctx::spawn`]) that serves one paired computer
//!   ends only that computer's tasks of this instance, and the module ends its other
//!   sessions with that computer ([`FeatureModule::stop_peer`]) on that computer's lane,
//!   right after the piece of its work in hand, so a session that piece starts meanwhile
//!   ends too. The instance keeps running for every other computer and takes that
//!   computer's work again at once. A task that serves no computer fails the instance as
//!   above.
//! - **A slow or stuck call** holds up only that module's work from that computer
//!   (logged after [`crate::lane::STUCK_NOTE`]); a running call can't be ended from
//!   outside. Streams waiting behind it are capped ([`crate::lane::STREAM_BUDGET`]).
//!
//! Nothing else is touched: the other modules, and this module's instance on the other
//! transport, keep running. Sessions that a feature crate runs on tasks of its own
//! (screen pictures, camera, microphone, transfers) are ended by the module's
//! `stop_peer`, which ends all of that computer's sessions of the feature: both
//! instances share one backend, and a session on the link moves with the link's path.
//! A panic inside one of those tasks is not seen by the wall and is contained by Tokio
//! to that one session, as in Evani.Link 0.6.5.

use std::{
    any::Any,
    collections::HashSet,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::EndpointId;
use tokio::task::AbortHandle;
use tracing::{debug, info, warn};

use crate::{
    lane::{self, Lanes, Work},
    module::{FeatureModule, ModuleId},
    transport::{Links, TransportKind},
};

/// An instance's health.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Not started yet, or stopped.
    Stopped,
    /// Running.
    Running,
    /// Switched off for this transport.
    Disabled,
    /// A fault stopped it: where, and the fault in words. It starts again by itself
    /// after a pause.
    Failed { what: String, why: String },
}

impl Health {
    pub fn is_running(&self) -> bool {
        matches!(self, Health::Running)
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, Health::Failed { .. })
    }
}

/// One line of [`crate::ModuleSet::health`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceReport {
    pub module: ModuleId,
    pub transport: TransportKind,
    pub enabled: bool,
    pub health: Health,
    /// Faults that stopped the whole instance, since the agent started.
    pub faults: u32,
    /// Faults that ended one paired computer's sessions only, since the agent started.
    pub session_faults: u32,
    /// Work waiting for it on its lanes now.
    pub queued: usize,
}

/// Told when an instance fails (the set schedules its restart).
pub(crate) type FaultHook = Arc<dyn Fn(&Arc<Instance>) + Send + Sync>;

/// One task of an instance, and the paired computer it serves.
struct Task {
    peer: Option<EndpointId>,
    handle: AbortHandle,
}

/// One module running on one transport.
pub struct Instance {
    module: Arc<dyn FeatureModule>,
    id: ModuleId,
    transport: TransportKind,
    links: Links,
    enabled: AtomicBool,
    health: Mutex<Health>,
    faults: AtomicU32,
    session_faults: AtomicU32,
    /// Faults in a row, for the restart pause.
    streak: AtomicU32,
    /// When it last started running.
    started: Mutex<Option<Instant>>,
    /// Moves on at every start and stop, so a task of an earlier run can neither fail
    /// nor outlive the new one.
    run: AtomicU64,
    tasks: Mutex<Vec<Task>>,
    /// The module set's lanes (one per module and paired computer).
    lanes: Arc<Lanes>,
    /// Work waiting for it on the lanes.
    queued: AtomicUsize,
    /// What the lanes are busy with for it now: (computer, what, since).
    busy: Mutex<Vec<(EndpointId, &'static str, Instant)>>,
    /// The paired computers it served in its current run (it took a stream, connection,
    /// message or call for them, or a change of their link while it had a path): those
    /// whose sessions end when it stops or fails, also once their link has moved to the
    /// other transport.
    served: Mutex<HashSet<EndpointId>>,
    on_fault: Mutex<Option<FaultHook>>,
    me: Weak<Instance>,
}

impl std::fmt::Debug for Instance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Instance")
            .field("module", &self.id)
            .field("transport", &self.transport)
            .field("health", &self.health())
            .finish()
    }
}

/// What a module is given with every call: which instance it is, which paired
/// computer the call is about, and the instance's spawner.
pub struct Ctx {
    inst: Arc<Instance>,
    run: u64,
    peer: Option<EndpointId>,
}

impl Ctx {
    /// The transport this instance runs on.
    pub fn transport(&self) -> TransportKind {
        self.inst.transport
    }

    /// The module.
    pub fn module(&self) -> ModuleId {
        self.inst.id
    }

    /// The paired computer this call is about, if it is about one. Tasks started with
    /// [`Ctx::spawn`] in this call serve it.
    pub fn peer(&self) -> Option<EndpointId> {
        self.peer
    }

    /// Starts a task for this instance, serving [`Ctx::peer`]. It ends when the
    /// instance stops; a panic in it ends that computer's tasks only (or, for a task
    /// that serves no computer, stops this instance). An error it returns is logged
    /// (debug), as the features always did. Nothing is started for a run that has
    /// already stopped or failed (a call that began before it did).
    pub fn spawn<F>(&self, what: &'static str, fut: F)
    where
        F: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            debug!(
                "{} on {}: {what} not started: no runtime",
                self.inst.id, self.inst.transport
            );
            return;
        };
        let peer = self.peer;
        let handle = {
            // Checked and recorded under the task list's lock: a stop or a fault that
            // ends the tasks either sees this one or keeps it from starting.
            let mut tasks = self.inst.tasks.lock().unwrap_or_else(|p| p.into_inner());
            if self.inst.run.load(Ordering::SeqCst) != self.run || !self.inst.health().is_running()
            {
                debug!(
                    "{} on {}: {what} not started: the instance stopped",
                    self.inst.id, self.inst.transport
                );
                return;
            }
            let handle = rt.spawn(fut);
            tasks.retain(|t| !t.handle.is_finished());
            tasks.push(Task {
                peer,
                handle: handle.abort_handle(),
            });
            handle
        };
        let (inst, run) = (self.inst.clone(), self.run);
        rt.spawn(async move {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => debug!("{} on {}: {what}: {e:#}", inst.id, inst.transport),
                Err(e) if e.is_panic() => {
                    inst.task_fault(run, peer, what, panic_words(e.into_panic()))
                }
                // Ended because the instance stopped, or its computer's tasks ended.
                Err(_) => {}
            }
        });
    }
}

/// The words of a panic.
pub(crate) fn panic_words(p: Box<dyn Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic".to_string()
    }
}

impl Instance {
    pub(crate) fn new(
        module: Arc<dyn FeatureModule>,
        transport: TransportKind,
        links: Links,
        lanes: Arc<Lanes>,
    ) -> Arc<Self> {
        let id = module.id();
        Arc::new_cyclic(|me| Instance {
            module,
            id,
            transport,
            links,
            enabled: AtomicBool::new(true),
            health: Mutex::new(Health::Stopped),
            faults: AtomicU32::new(0),
            session_faults: AtomicU32::new(0),
            streak: AtomicU32::new(0),
            started: Mutex::new(None),
            run: AtomicU64::new(0),
            tasks: Mutex::new(Vec::new()),
            lanes,
            queued: AtomicUsize::new(0),
            busy: Mutex::new(Vec::new()),
            served: Mutex::new(HashSet::new()),
            on_fault: Mutex::new(None),
            me: me.clone(),
        })
    }

    pub(crate) fn set_fault_hook(&self, hook: FaultHook) {
        *self.on_fault.lock().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    pub fn module(&self) -> ModuleId {
        self.id
    }

    pub fn transport(&self) -> TransportKind {
        self.transport
    }

    pub fn health(&self) -> Health {
        self.health
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Running and switched on: it takes new work.
    pub fn is_live(&self) -> bool {
        self.is_enabled() && self.health().is_running()
    }

    /// Faults that stopped the whole instance, since the agent started.
    pub fn faults(&self) -> u32 {
        self.faults.load(Ordering::SeqCst)
    }

    /// Faults that ended one paired computer's sessions only, since the agent started.
    pub fn session_faults(&self) -> u32 {
        self.session_faults.load(Ordering::SeqCst)
    }

    /// Faults in a row, as the restart pause counts them (back to one after a healthy
    /// while, [`crate::RestartPlan::healthy`]).
    pub fn fault_streak(&self) -> u32 {
        self.streak.load(Ordering::SeqCst)
    }

    /// Work waiting for it on its lanes now.
    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    /// What its lanes have been busy with for it longest, and for how long, if anything.
    pub fn busy(&self) -> Option<(&'static str, Duration)> {
        self.busy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .min_by_key(|(_, _, since)| *since)
            .map(|(_, what, since)| (*what, since.elapsed()))
    }

    /// The paired computers it took work for in its current run: their sessions end
    /// when it stops or fails.
    pub fn served(&self) -> Vec<EndpointId> {
        self.served
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .copied()
            .collect()
    }

    pub fn report(&self) -> InstanceReport {
        InstanceReport {
            module: self.id,
            transport: self.transport,
            enabled: self.is_enabled(),
            health: self.health(),
            faults: self.faults(),
            session_faults: self.session_faults(),
            queued: self.queued(),
        }
    }

    /// "keyboard and mouse sharing on the local transport", for log lines.
    pub(crate) fn who(&self) -> String {
        format!("{} on the {} transport", self.id.words(), self.transport)
    }

    /// A paired computer's name, for log lines.
    pub(crate) fn peer_name(&self, peer: &EndpointId) -> String {
        self.links
            .node()
            .peer(peer)
            .map(|s| s.name)
            .unwrap_or_else(|| peer.fmt_short().to_string())
    }

    fn set_health(&self, h: Health) {
        *self.health.lock().unwrap_or_else(|p| p.into_inner()) = h;
    }

    fn arc(&self) -> Option<Arc<Instance>> {
        self.me.upgrade()
    }

    fn ctx(&self, run: u64, peer: Option<EndpointId>) -> Option<Ctx> {
        self.arc().map(|inst| Ctx { inst, run, peer })
    }

    fn forget_served(&self) -> Vec<EndpointId> {
        self.served
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .collect()
    }

    /// Ends this instance's tasks: all of them, or those serving `peer`.
    fn end_tasks(&self, peer: Option<EndpointId>) {
        let ended: Vec<AbortHandle> = {
            let mut tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
            let mut ended = Vec::new();
            tasks.retain(|t| {
                let end = peer.is_none() || t.peer == peer;
                if end {
                    ended.push(t.handle.clone());
                }
                !end
            });
            ended
        };
        for t in ended {
            t.abort();
        }
    }

    /// Puts work for it on the lane of its module and the computer the work is about,
    /// in order behind what waits there; it never waits for the module.
    pub(crate) fn push(&self, work: Work) {
        match self.arc() {
            Some(inst) => self.lanes.push(inst, work),
            None => work.refuse(),
        }
    }

    /// One more piece of work waits for it on a lane.
    pub(crate) fn enqueue(&self) {
        self.queued.fetch_add(1, Ordering::SeqCst);
    }

    /// One piece of work waiting for it left its lane.
    pub(crate) fn unqueue(&self) {
        let mut n = self.queued.load(Ordering::SeqCst);
        while n > 0 {
            match self
                .queued
                .compare_exchange_weak(n, n - 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return,
                Err(now) => n = now,
            }
        }
    }

    /// A lane hands over a piece of work.
    pub(crate) fn take(&self, work: Work) {
        let entry = (work.peer(), work.what(), Instant::now());
        self.busy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(entry);
        self.run_work(work);
        let mut busy = self.busy.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(i) = busy.iter().position(|b| *b == entry) {
            busy.swap_remove(i);
        }
    }

    /// Hands one piece of work to the module inside the wall. A stream or connection
    /// the module can't take (the instance stopped or failed since it was routed here)
    /// is refused with "error", as one arriving then would be.
    fn run_work(&self, work: Work) {
        match work {
            Work::Peer { status, heard } => {
                // A change heard while the link has no path (it came here because the
                // link was last on this transport, or before it ever had a path) doesn't
                // make the computer one this instance serves.
                let serves = TransportKind::of_path(&status.path).is_some();
                self.call_inner(Some(status.key), serves, "a link change", |m, ctx| {
                    m.on_peer(ctx, &status)
                });
                drop(heard);
            }
            Work::Message { peer, msg } => {
                self.call_for(Some(peer), "a message", |m, ctx| {
                    m.on_message(ctx, peer, &msg)
                });
            }
            Work::Stream {
                peer,
                kind,
                send,
                recv,
            } => {
                let mut slot = Some((send, recv));
                self.call_for(Some(peer), "a stream", |m, ctx| {
                    if let Some((send, recv)) = slot.take() {
                        m.on_stream(ctx, peer, kind, send, recv);
                    }
                });
                if let Some((_, recv)) = slot {
                    lane::refuse(recv, link_proto::close_code::ERROR);
                }
            }
            Work::Uni { peer, kind, recv } => {
                let mut slot = Some(recv);
                self.call_for(Some(peer), "a stream", |m, ctx| {
                    if let Some(recv) = slot.take() {
                        m.on_uni(ctx, peer, kind, recv);
                    }
                });
                if let Some(recv) = slot {
                    lane::refuse(recv, link_proto::close_code::ERROR);
                }
            }
            Work::Conn { peer, alpn, conn } => {
                let mut slot = Some(conn);
                self.call_for(Some(peer), "a connection", |m, ctx| {
                    if let Some(conn) = slot.take() {
                        m.on_conn(ctx, peer, alpn, conn);
                    }
                });
                if let Some(conn) = slot {
                    Work::Conn { peer, alpn, conn }.refuse();
                }
            }
            Work::StopPeer { peer, run } => self.end_peer(peer, run),
        }
    }

    /// Ends `peer`'s sessions of run `run`, on its lane: its tasks of that run (those
    /// started since the fault too, while the run goes on), then the module's own
    /// sessions with it.
    fn end_peer(&self, peer: EndpointId, run: u64) {
        if self.run.load(Ordering::SeqCst) == run {
            self.end_tasks(Some(peer));
        }
        let now = self.run.load(Ordering::SeqCst);
        if let Some(ctx) = self.ctx(now, Some(peer))
            && let Err(p) = catch_unwind(AssertUnwindSafe(|| self.module.stop_peer(&ctx, peer)))
        {
            warn!(
                "Evani.Link's {} faulted while ending the sessions of {}: {}",
                self.who(),
                self.peer_name(&peer),
                panic_words(p)
            );
        }
    }

    /// Calls into the module inside the fault wall, while the instance is live, on the
    /// caller's thread. `None`: it isn't live, or the call panicked (the instance has
    /// failed).
    pub fn call<R>(
        &self,
        what: &'static str,
        f: impl FnOnce(&dyn FeatureModule, &Ctx) -> R,
    ) -> Option<R> {
        self.call_for(None, what, f)
    }

    /// [`Instance::call`] about paired computer `peer`: tasks the call starts serve it,
    /// and its sessions end when the instance stops or fails.
    pub fn call_for<R>(
        &self,
        peer: Option<EndpointId>,
        what: &'static str,
        f: impl FnOnce(&dyn FeatureModule, &Ctx) -> R,
    ) -> Option<R> {
        self.call_inner(peer, true, what, f)
    }

    /// [`Instance::call_for`]; `serves`: the call makes `peer` one of the computers it
    /// serves in this run.
    fn call_inner<R>(
        &self,
        peer: Option<EndpointId>,
        serves: bool,
        what: &'static str,
        f: impl FnOnce(&dyn FeatureModule, &Ctx) -> R,
    ) -> Option<R> {
        if !self.is_live() {
            return None;
        }
        let run = self.run.load(Ordering::SeqCst);
        let ctx = self.ctx(run, peer)?;
        if let Some(peer) = peer
            && serves
        {
            self.served
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(peer);
        }
        match catch_unwind(AssertUnwindSafe(|| f(self.module.as_ref(), &ctx))) {
            Ok(r) => Some(r),
            Err(p) => {
                self.fault(run, what, panic_words(p));
                None
            }
        }
    }

    /// Starts the instance (if it is switched on). False if it is off or its start
    /// failed.
    pub fn start(&self) -> bool {
        if !self.is_enabled() {
            self.set_health(Health::Disabled);
            return false;
        }
        let run = self.run.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(ctx) = self.ctx(run, None) else {
            return false;
        };
        self.forget_served();
        self.set_health(Health::Running);
        *self.started.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
        match catch_unwind(AssertUnwindSafe(|| self.module.start(&ctx))) {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                self.fault(run, "its start", format!("{e:#}"));
                false
            }
            Err(p) => {
                self.fault(run, "its start", panic_words(p));
                false
            }
        }
    }

    /// Stops the instance (switched off, or before a restart): no new work, its tasks
    /// end, and the module ends its sessions with every computer it served
    /// ([`FeatureModule::stop_peer`], on each computer's lane, right after the piece of
    /// its work in hand).
    pub fn stop(&self) {
        self.stop_with(true);
    }

    /// The agent stops: no new work and its tasks end. The module's other sessions are
    /// closed by its `dispose` right after ("closing"), not one computer at a time.
    pub(crate) fn halt(&self) {
        self.stop_with(false);
    }

    fn stop_with(&self, sessions: bool) {
        let was_running = self.health().is_running();
        let run = self.run.fetch_add(1, Ordering::SeqCst);
        self.set_health(if self.is_enabled() {
            Health::Stopped
        } else {
            Health::Disabled
        });
        self.end_tasks(None);
        let served = self.forget_served();
        if sessions && was_running {
            for peer in served {
                self.push(Work::StopPeer { peer, run });
            }
            self.module_stop(run + 1);
        }
    }

    /// The module's own [`FeatureModule::stop`], inside the wall, for run `run`.
    fn module_stop(&self, run: u64) {
        if let Some(ctx) = self.ctx(run, None)
            && let Err(p) = catch_unwind(AssertUnwindSafe(|| self.module.stop(&ctx)))
        {
            warn!(
                "Evani.Link's {} faulted while stopping: {}",
                self.who(),
                panic_words(p)
            );
        }
    }

    /// Switches the instance on or off for its transport.
    pub fn set_enabled(&self, on: bool) {
        let was = self.enabled.swap(on, Ordering::SeqCst);
        if on && !was {
            self.start();
        } else if !on && was {
            self.stop();
        }
    }

    /// Starts a stopped or failed instance again.
    pub fn restart(&self) -> bool {
        if self.health().is_running() {
            return true;
        }
        self.stop();
        let ok = self.start();
        if ok {
            info!("Evani.Link's {} runs again.", self.who());
        }
        ok
    }

    /// Counts a fault in a row and returns how many there are now: back to one when
    /// the instance had been running for `healthy` before this fault.
    pub(crate) fn next_streak(&self, healthy: Duration) -> u32 {
        let ran = self
            .started
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map(|t| t.elapsed());
        if ran.is_some_and(|d| d >= healthy) {
            self.streak.store(1, Ordering::SeqCst);
            1
        } else {
            self.streak.fetch_add(1, Ordering::SeqCst) + 1
        }
    }

    /// A fault in run `run` that stops the whole instance: it fails (once per run), its
    /// tasks end, the module ends its sessions with every computer it served (each on
    /// that computer's lane), and the set is told.
    pub(crate) fn fault(&self, run: u64, what: &str, why: String) {
        if self.run.load(Ordering::SeqCst) != run {
            return;
        }
        {
            let mut h = self.health.lock().unwrap_or_else(|p| p.into_inner());
            if !h.is_running() {
                return;
            }
            *h = Health::Failed {
                what: what.to_string(),
                why: why.clone(),
            };
        }
        self.faults.fetch_add(1, Ordering::SeqCst);
        warn!(
            "Evani.Link's {} stopped after a fault in {what} ({why}); the sessions it served \
             ended. Every other feature, and this one on the other transport, keep running.",
            self.who()
        );
        self.end_tasks(None);
        for peer in self.forget_served() {
            self.push(Work::StopPeer { peer, run });
        }
        self.module_stop(run);
        let hook = self
            .on_fault
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let (Some(hook), Some(inst)) = (hook, self.arc()) {
            hook(&inst);
        }
    }

    /// A panic in a task of run `run` that served `peer`: only that computer's tasks of
    /// this instance end, and the module ends its other sessions with it on its lane,
    /// right after the piece of its work in hand (so whatever that piece starts ends
    /// too); the instance keeps running for everyone (that computer included, from its
    /// next stream). A task that served no computer fails the whole instance.
    pub(crate) fn task_fault(&self, run: u64, peer: Option<EndpointId>, what: &str, why: String) {
        let Some(peer) = peer else {
            return self.fault(run, what, why);
        };
        if self.run.load(Ordering::SeqCst) != run || !self.health().is_running() {
            return;
        }
        self.session_faults.fetch_add(1, Ordering::SeqCst);
        let name = self.peer_name(&peer);
        warn!(
            "Evani.Link's {} hit a fault in {what} for {name} ({why}); {name}'s sessions of it \
             ended. Every other computer's keep running.",
            self.who()
        );
        self.end_tasks(Some(peer));
        self.push(Work::StopPeer { peer, run });
    }
}

/// A call into a module that took longer than this is logged.
pub(crate) const SLOW_CALL: Duration = Duration::from_millis(250);
