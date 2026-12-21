//! The [`ModuleSet`]: every feature module, run as one [`Instance`] per transport, and
//! the router that hands each thing arriving on the link to the instance it belongs to.
//!
//! - Streams on the link (by their first byte) go to their owner's instance for the
//!   transport the peer's link is on now; the input stream's first frame is read on a
//!   task of its own and says whose it is.
//! - Connections beside the link (screen, camera, microphone) go to their owner's
//!   instance for the transport of the connection's own path.
//! - Link changes go to every module's instance for the transport the peer is on (or
//!   was last on).
//! - Control messages go to their owner's instance (jobs).
//!
//! Everything for one module from one paired computer waits on one lane
//! ([`crate::lane`]), shared by the module's two instances, and is handed over in the
//! order it came on a thread of the lane's own, each piece to the instance of the
//! transport it came on. So one computer's job messages and link changes keep their
//! order when its path moves between the home network and the internet, and the router
//! and the agent's event loop only put work on lanes: a module that is slow, stuck or
//! failed never keeps work from another module, or from the same module for another
//! computer. When an agent needs one module to have heard a link change before it goes
//! on (jobs before the local API's link event), it waits on the [`Heard`] this returns,
//! with a time limit of its own.
//!
//! A stream for an instance that is switched off or has failed is refused with the
//! link's "error" code (also when it stopped while the stream waited on its lane, and
//! when a stuck module already has [`crate::lane::STREAM_BUDGET`] streams waiting from
//! that computer), a connection is closed with "error" and `module_stopped`; anything
//! else is exactly as before.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use link_core::node::{PeerStatus, StreamHandler};
use link_proto::{Msg, StreamKind, close_code};
use tokio::sync::oneshot;
use tracing::{debug, info};

use crate::{
    instance::{FaultHook, Instance, InstanceReport, panic_words},
    lane::{Lanes, Work, refuse},
    module::{
        FeatureModule, InputOpenKind, ModuleId, Owner, owner_of_class, owner_of_conn,
        owner_of_input, owner_of_stream,
    },
    transport::{InternetTransport, Links, LocalTransport, Transport, TransportKind},
};

/// How long a failed instance waits before it starts again: `first`, doubling with
/// each fault in a row, at most `max`. An instance that ran for `healthy` before its
/// next fault starts the count again from `first`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPlan {
    pub first: Duration,
    pub max: Duration,
    pub healthy: Duration,
}

impl Default for RestartPlan {
    fn default() -> Self {
        RestartPlan {
            first: Duration::from_secs(1),
            max: Duration::from_secs(60),
            healthy: Duration::from_secs(5 * 60),
        }
    }
}

impl RestartPlan {
    /// The pause after the `streak`th fault in a row (from 1).
    pub fn pause(&self, streak: u32) -> Duration {
        let doublings = streak.saturating_sub(1).min(16);
        self.first.saturating_mul(1u32 << doublings).min(self.max)
    }
}

/// Done once every instance a link change went to has had it, or couldn't have it
/// (switched off, failed, stopped, turned away). See [`ModuleSet::on_peer_where`].
#[derive(Debug, Default)]
pub struct Heard(Vec<oneshot::Receiver<()>>);

impl Heard {
    /// Waits until it is done (with no limit: give it one).
    pub async fn wait(self) {
        for rx in self.0 {
            let _ = rx.await;
        }
    }

    /// Whether it is done now.
    pub fn done(&mut self) -> bool {
        self.0.retain_mut(|rx| {
            matches!(
                rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            )
        });
        self.0.is_empty()
    }
}

/// Every feature module, one instance per transport, and the router.
pub struct ModuleSet {
    links: Links,
    local: LocalTransport,
    internet: InternetTransport,
    modules: Vec<Arc<dyn FeatureModule>>,
    instances: BTreeMap<(ModuleId, TransportKind), Arc<Instance>>,
    /// One lane per module and paired computer, shared by the module's instances.
    lanes: Arc<Lanes>,
    restart: Mutex<RestartPlan>,
    closed: AtomicBool,
}

impl std::fmt::Debug for ModuleSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleSet")
            .field("modules", &self.module_ids())
            .finish()
    }
}

impl ModuleSet {
    /// A set of `modules` on `links`, one instance of each per transport, not started.
    /// Panics if two modules have the same [`ModuleId`] (a programming error).
    pub fn new(links: Links, mut modules: Vec<Arc<dyn FeatureModule>>) -> Arc<Self> {
        modules.sort_by_key(|m| m.id());
        for w in modules.windows(2) {
            assert_ne!(w[0].id(), w[1].id(), "two modules named {}", w[0].id());
        }
        let lanes = Lanes::new();
        let mut instances = BTreeMap::new();
        for m in &modules {
            for t in TransportKind::ALL {
                instances.insert(
                    (m.id(), t),
                    Instance::new(m.clone(), t, links.clone(), lanes.clone()),
                );
            }
        }
        let set = Arc::new(ModuleSet {
            local: LocalTransport::new(links.clone()),
            internet: InternetTransport::new(links.clone()),
            links,
            modules,
            instances,
            lanes,
            restart: Mutex::new(RestartPlan::default()),
            closed: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&set);
        let hook: FaultHook = Arc::new(move |inst: &Arc<Instance>| {
            if let Some(set) = weak.upgrade() {
                set.schedule_restart(inst);
            }
        });
        for inst in set.instances.values() {
            inst.set_fault_hook(hook.clone());
        }
        set
    }

    pub fn links(&self) -> &Links {
        &self.links
    }

    /// The transport of `kind`.
    pub fn transport(&self, kind: TransportKind) -> &dyn Transport {
        match kind {
            TransportKind::Local => &self.local,
            TransportKind::Internet => &self.internet,
        }
    }

    /// The modules in this set.
    pub fn module_ids(&self) -> Vec<ModuleId> {
        self.modules.iter().map(|m| m.id()).collect()
    }

    pub fn has(&self, m: ModuleId) -> bool {
        self.modules.iter().any(|x| x.id() == m)
    }

    /// Module `m`'s instance on transport `t`.
    pub fn instance(&self, m: ModuleId, t: TransportKind) -> Option<&Arc<Instance>> {
        self.instances.get(&(m, t))
    }

    /// Every instance's health.
    pub fn health(&self) -> Vec<InstanceReport> {
        self.instances.values().map(|i| i.report()).collect()
    }

    pub fn set_restart_plan(&self, plan: RestartPlan) {
        *self.restart.lock().unwrap_or_else(|p| p.into_inner()) = plan;
    }

    /// Switches module `m` on or off on transport `t`.
    pub fn set_enabled(&self, m: ModuleId, t: TransportKind, on: bool) {
        if let Some(i) = self.instance(m, t) {
            i.set_enabled(on);
        }
    }

    /// Opens the lanes (inside the current Tokio runtime; without one, work runs on the
    /// caller's thread) and starts every instance.
    pub fn start(&self) {
        self.lanes.open();
        for inst in self.instances.values() {
            inst.start();
        }
    }

    /// Plugs the set into the node: every stream on the link, and the screen, camera
    /// and microphone connections of the modules in this set.
    pub fn install(self: &Arc<Self>) {
        self.install_with_updates(None);
    }

    /// The product owns the optional signed-release channel. Older products
    /// decline this stream without disturbing the rest of the connection.
    pub fn install_with_updates(self: &Arc<Self>, updates: Option<UpdateHandler>) {
        let node = self.links.node().clone();
        node.set_stream_handler(Arc::new(Router(Arc::downgrade(self), updates)));
        for alpn in [
            link_proto::SCREEN_ALPN,
            link_proto::CAMERA_ALPN,
            link_proto::AUDIO_ALPN,
        ] {
            let Some(Owner::Module(m)) = owner_of_conn(alpn) else {
                continue;
            };
            if !self.has(m) {
                continue;
            }
            let weak = Arc::downgrade(self);
            let h: link_core::node::ScreenConnHandler = Arc::new(move |peer, conn| {
                if let Some(set) = weak.upgrade() {
                    set.on_conn(peer, alpn, conn);
                }
            });
            if alpn == link_proto::SCREEN_ALPN {
                node.set_screen_handler(h);
            } else if alpn == link_proto::CAMERA_ALPN {
                node.set_camera_handler(h);
            } else {
                node.set_audio_handler(h);
            }
        }
    }

    /// Stops every instance (no new work, their tasks end, work still waiting on a
    /// lane is turned away), then ends every module for good (the agent stops): each
    /// module's `dispose` closes its sessions ("closing").
    pub fn stop(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        for inst in self.instances.values() {
            inst.halt();
        }
        self.lanes.close();
        for m in &self.modules {
            let m = m.clone();
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.dispose())) {
                tracing::warn!(
                    "Evani.Link's {} faulted while closing: {}",
                    m.id().words(),
                    panic_words(p)
                );
            }
        }
    }

    fn schedule_restart(self: &Arc<Self>, inst: &Arc<Instance>) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let plan = *self.restart.lock().unwrap_or_else(|p| p.into_inner());
        let pause = plan.pause(inst.next_streak(plan.healthy));
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        info!(
            "Evani.Link starts its {} on the {} transport again in {} s.",
            inst.module().words(),
            inst.transport(),
            pause.as_secs_f32()
        );
        let (inst, set) = (Arc::downgrade(inst), Arc::downgrade(self));
        rt.spawn(async move {
            tokio::time::sleep(pause).await;
            let (Some(inst), Some(set)) = (inst.upgrade(), set.upgrade()) else {
                return;
            };
            if set.closed.load(Ordering::SeqCst) || !inst.health().is_failed() || !inst.restart() {
                return;
            }
            // The set may have stopped while it started again: it stays stopped then.
            if set.closed.load(Ordering::SeqCst) {
                inst.halt();
                return;
            }
            // It missed the link changes while it was stopped: give it the links on its
            // transport as they are now, behind whatever already waits on their lanes.
            for st in set.links.node().peers() {
                if set.links.transport_of_status(&st) == inst.transport() {
                    inst.push(Work::Peer {
                        status: st,
                        heard: Vec::new(),
                    });
                }
            }
        });
    }

    /// A link changed: every module's instance on the peer's transport hears it, on that
    /// module's lane for the peer (returns at once).
    pub fn on_peer(&self, st: &PeerStatus) {
        self.on_peer_where(st, |_| true);
    }

    /// A link changed: the instances (on the peer's transport) of the modules `which`
    /// picks hear it, each on its module's lane for the peer, in order with the peer's
    /// other work for that module. Returns at once; the [`Heard`] is done once each of
    /// them has had it. For an agent that needs some modules to hear first.
    pub fn on_peer_where(&self, st: &PeerStatus, which: impl Fn(ModuleId) -> bool) -> Heard {
        let t = self.links.transport_of_status(st);
        let mut heard = Vec::new();
        for m in self.modules.iter().filter(|m| which(m.id())) {
            let Some(inst) = self.instance(m.id(), t) else {
                continue;
            };
            let (tx, rx) = oneshot::channel();
            heard.push(rx);
            inst.push(Work::Peer {
                status: st.clone(),
                heard: vec![tx],
            });
        }
        Heard(heard)
    }

    /// A control message: for its owner's instance on the peer's transport (jobs), on
    /// that module's lane for the peer, in order with the peer's link changes and its
    /// earlier messages whichever transport they came on. False if no module owns it
    /// here. While the instance is off or has failed it is dropped, as for a computer
    /// without that feature.
    pub fn on_message(&self, peer: EndpointId, msg: &Msg) -> bool {
        let Owner::Module(m) = owner_of_class(msg.class()) else {
            return false;
        };
        let t = self.links.transport_of(&peer);
        let Some(inst) = self.instance(m, t) else {
            return false;
        };
        inst.push(Work::Message {
            peer,
            msg: msg.clone(),
        });
        true
    }

    /// A connection beside the link (screen, camera, microphone) from a pinned computer.
    pub fn on_conn(&self, peer: EndpointId, alpn: &'static [u8], conn: Connection) {
        let Some(Owner::Module(m)) = owner_of_conn(alpn) else {
            conn.close(VarInt::from_u32(close_code::ERROR), b"not handled");
            return;
        };
        let t = self.links.transport_of_conn(&peer, &conn);
        match self.instance(m, t) {
            Some(inst) if inst.is_live() => inst.push(Work::Conn { peer, alpn, conn }),
            _ => conn.close(VarInt::from_u32(close_code::ERROR), b"module_stopped"),
        }
    }

    fn route_bi(
        self: &Arc<Self>,
        peer: EndpointId,
        kind: StreamKind,
        send: SendStream,
        recv: RecvStream,
    ) {
        let m = match owner_of_stream(kind) {
            Owner::Core => return refuse(recv, close_code::PROTOCOL_VIOLATION),
            Owner::Module(m) => m,
        };
        if !self.has(m) {
            // Not a feature this computer runs: refused as an unknown kind.
            return refuse(recv, close_code::PROTOCOL_VIOLATION);
        }
        if kind == StreamKind::Input {
            return self.route_input(peer, send, recv);
        }
        let t = self.links.transport_of(&peer);
        match self.instance(m, t) {
            Some(inst) if inst.is_live() => inst.push(Work::Stream {
                peer,
                kind,
                send,
                recv,
            }),
            _ => refuse(recv, close_code::ERROR),
        }
    }

    fn route_uni(self: &Arc<Self>, peer: EndpointId, kind: StreamKind, recv: RecvStream) {
        let m = match owner_of_stream(kind) {
            Owner::Core => return refuse(recv, close_code::PROTOCOL_VIOLATION),
            Owner::Module(m) => m,
        };
        if !self.has(m) {
            return refuse(recv, close_code::PROTOCOL_VIOLATION);
        }
        let t = self.links.transport_of(&peer);
        match self.instance(m, t) {
            Some(inst) if inst.is_live() => inst.push(Work::Uni { peer, kind, recv }),
            _ => refuse(recv, close_code::ERROR),
        }
    }

    /// The input stream is shared by keyboard and mouse, the clipboard and the files of
    /// a drag: its first frame says whose it is. Read on a task of its own, which then
    /// hands the stream to its owner's instance (inside its wall, off every lane).
    fn route_input(self: &Arc<Self>, peer: EndpointId, send: SendStream, mut recv: RecvStream) {
        let set = Arc::downgrade(self);
        tokio::spawn(async move {
            let _ = send.set_priority(StreamKind::Input.priority());
            let open = match link_input::service::read_open(&mut recv).await {
                Ok(o) => o,
                Err(e) => {
                    debug!("input stream from {}: {e:#}", peer.fmt_short());
                    return;
                }
            };
            let Some(set) = set.upgrade() else { return };
            let m = owner_of_input(InputOpenKind::of(&open));
            let t = set.links.transport_of(&peer);
            let Some(inst) = set.instance(m, t) else {
                return refuse(recv, close_code::ERROR);
            };
            let mut slot = Some((open, send, recv));
            inst.call_for(Some(peer), "an input stream", |m, ctx| {
                if let Some((open, send, recv)) = slot.take()
                    && let Some(work) = m.on_input(ctx, peer, open, send, recv)
                {
                    ctx.spawn("an input stream", work);
                }
            });
            // Switched off or failed (before or since it arrived): refused.
            if let Some((_, _, recv)) = slot {
                refuse(recv, close_code::ERROR);
            }
        });
    }
}

pub type UpdateHandler = Arc<dyn Fn(EndpointId, SendStream, RecvStream) + Send + Sync>;
struct Router(Weak<ModuleSet>, Option<UpdateHandler>);

impl StreamHandler for Router {
    fn on_bi(&self, peer: EndpointId, kind: StreamKind, send: SendStream, recv: RecvStream) {
        if kind == StreamKind::Update
            && let Some(handler) = &self.1
        {
            return handler(peer, send, recv);
        }
        match self.0.upgrade() {
            Some(set) => set.route_bi(peer, kind, send, recv),
            None => refuse(recv, close_code::ERROR),
        }
    }

    fn on_uni(&self, peer: EndpointId, kind: StreamKind, recv: RecvStream) {
        match self.0.upgrade() {
            Some(set) => set.route_uni(peer, kind, recv),
            None => refuse(recv, close_code::ERROR),
        }
    }
}
