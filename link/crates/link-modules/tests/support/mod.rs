//! A test rig: real link-core nodes on 127.0.0.1, linked with each other, with
//! throwaway in-memory keys (never a key store), and every module of `link-modules`
//! on the first node, each backed by a recorder that answers, records and can be told
//! to fault.
//!
//! Both transports are tested on loopback: the first node's classifier puts each other
//! node on the transport the test says (the node itself keeps "Same network only",
//! which allows loopback).

#![allow(dead_code)]

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use iroh::{
    EndpointId, SecretKey,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_core::{
    diag::link as spike,
    handshake::LinkState,
    intro::Introductions,
    node::{Node, NodeConfig, NodeEvent, PeerStatus, Timing},
    premium::AccountChecks,
};
use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now};
use link_input::proto::{MAX_MSG, Open};
use link_modules::{
    FeatureModule, Links, ModuleId, ModuleSet, RestartPlan, TransportKind,
    modules::{
        camera_mic::{CameraMicBackend, CameraMicModule},
        clipboard::{ClipboardBackend, ClipboardModule},
        files::{FilesBackend, FilesModule},
        input::{InputBackend, InputModule},
        jobs::{JobsBackend, JobsModule},
        project_sync::{ProjectSyncBackend, ProjectSyncModule},
        screen::{ScreenBackend, ScreenModule},
    },
    transport::BoxFuture,
};
use link_proto::{Msg, OpenConditions, OpenState, StreamKind, frame::write_frame};
use link_trust::paired::PairedDevice;

/// The byte every recorder answers with.
pub const ACK: u8 = 0xA5;

pub fn test_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("link-modules")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A throwaway key, the same for the same tag (in memory only).
pub fn key(tag: &str) -> SecretKey {
    SecretKey::from_bytes(blake3::hash(tag.as_bytes()).as_bytes())
}

fn device(key: &EndpointId, name: &str) -> PairedDevice {
    PairedDevice {
        key: key.to_string(),
        name: name.into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        paired_at: 0,
        account: Some(PREVIEW_ACCOUNT.into()),
    }
}

pub fn fast_timing() -> Timing {
    Timing {
        keepalive: Duration::from_millis(500),
        silence: Duration::from_secs(3),
        direct_wait: Duration::from_secs(5),
        connect_timeout: Duration::from_secs(5),
        hello_timeout: Duration::from_secs(10),
        retry: link_core::retry::RetryPlan {
            phases: vec![link_core::retry::Phase {
                every: Duration::from_secs(1),
                lasts: Duration::from_secs(10),
            }],
            cap: Duration::from_secs(3),
            jitter: 0.0,
            slow_skips: 1,
        },
        handshake_limit: Duration::from_secs(15),
        liveness_check: Duration::from_millis(250),
        mute_keepalive: false,
        test_hello_delay: Duration::ZERO,
    }
}

pub async fn node(name: &str, secret: &SecretKey, dir: &std::path::Path) -> Node {
    let mut cfg = NodeConfig::new(dir.to_path_buf(), name);
    cfg.bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.portmap = false;
    cfg.introductions = Introductions::Off;
    cfg.timing = fast_timing();
    let now = unix_now();
    let claim = preview_premium_claim(now).unwrap();
    let ent = Arc::new(AccountChecks::new(
        PREVIEW_ACCOUNT,
        Arc::new(RwLock::new(Some(claim.clone()))),
    ));
    let n = Node::start(cfg, secret.clone(), &[], ent).await.unwrap();
    let proof = preview_account_proof(*secret.public().as_bytes(), now).unwrap();
    n.update_local(|l| {
        l.account_proof = Some(proof);
        l.premium_claim = Some(claim);
    });
    n
}

async fn addr_of(n: &Node) -> std::net::SocketAddr {
    *spike::local_addr(n.endpoint(), false, Duration::from_secs(5))
        .await
        .ip_addrs()
        .next()
        .expect("a loopback address")
}

/// Pins `a` and `b` to each other with their loopback addresses.
pub async fn pair(a: &Node, an: &str, b: &Node, bn: &str) {
    let (aa, ab) = tokio::join!(addr_of(a), addr_of(b));
    a.remembered().remember(&b.id().to_string(), ab);
    b.remembered().remember(&a.id().to_string(), aa);
    a.add_peer(&device(&b.id(), bn));
    b.add_peer(&device(&a.id(), an));
}

/// Waits until both ends see the link ready and the connection has settled.
pub async fn wait_linked(a: &Node, b: &Node) -> Connection {
    let (ka, kb) = (a.id(), b.id());
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let ready = a.peer(&kb).is_some_and(|s| s.state == LinkState::Ready)
            && b.peer(&ka).is_some_and(|s| s.state == LinkState::Ready);
        if ready && let (Some(ca), Some(_)) = (a.connection(&kb), b.connection(&ka)) {
            tokio::time::sleep(Duration::from_millis(400)).await;
            if a.connection(&kb)
                .is_some_and(|x| x.stable_id() == ca.stable_id())
                && a.peer(&kb).is_some_and(|s| s.state == LinkState::Ready)
            {
                return ca;
            }
        }
        assert!(Instant::now() < end, "the two nodes link");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// What a recorder saw: (what, from whom).
pub type Seen = Arc<Mutex<Vec<(&'static str, EndpointId)>>>;

/// One recorder for every module's backend. It answers each stream with [`ACK`],
/// records each call, and panics ("forced fault") for a peer it is told to.
#[derive(Clone, Default)]
pub struct Rec {
    pub seen: Seen,
    /// Calls for this peer panic.
    pub fault_for: Arc<Mutex<Option<EndpointId>>>,
    /// Kept so connections stay open until the test ends.
    pub conns: Arc<Mutex<Vec<Connection>>>,
    pub peer_changes: Arc<Mutex<HashMap<EndpointId, usize>>>,
    pub closed: Arc<Mutex<bool>>,
    /// Link changes panic while set.
    pub fault_changes: Arc<std::sync::atomic::AtomicBool>,
    /// The computers whose sessions the backend was told to end (`end_peer`).
    pub ended: Arc<Mutex<Vec<EndpointId>>>,
}

impl Rec {
    fn note(&self, what: &'static str, peer: EndpointId) {
        if *self.fault_for.lock().unwrap() == Some(peer) {
            panic!("forced fault in {what}");
        }
        self.seen.lock().unwrap().push((what, peer));
    }

    pub fn count(&self, what: &str, peer: &EndpointId) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(w, p)| *w == what && p == peer)
            .count()
    }

    pub fn fault_for(&self, peer: Option<EndpointId>) {
        *self.fault_for.lock().unwrap() = peer;
    }

    fn ack(mut send: SendStream) -> BoxFuture<'static, anyhow::Result<()>> {
        Box::pin(async move {
            send.write_all(&[ACK]).await?;
            send.finish()?;
            let _ = send.stopped().await;
            Ok(())
        })
    }

    fn ack_now(send: SendStream) {
        tokio::spawn(Self::ack(send));
    }

    fn changed(&self, st: &PeerStatus) {
        if self.fault_changes.load(std::sync::atomic::Ordering::SeqCst) {
            panic!("forced fault in a link change");
        }
        *self.peer_changes.lock().unwrap().entry(st.key).or_default() += 1;
    }

    pub fn changes(&self, peer: &EndpointId) -> usize {
        self.peer_changes
            .lock()
            .unwrap()
            .get(peer)
            .copied()
            .unwrap_or(0)
    }

    fn end(&self, peer: EndpointId) {
        self.ended.lock().unwrap().push(peer);
    }

    /// How often the backend was told to end `peer`'s sessions.
    pub fn ended(&self, peer: &EndpointId) -> usize {
        self.ended
            .lock()
            .unwrap()
            .iter()
            .filter(|p| *p == peer)
            .count()
    }
}

/// A backend that faults while answering, after it took the call (a fault inside a
/// task of the instance, not in the call itself).
fn faulting_task(rec: &Rec, peer: EndpointId) -> bool {
    *rec.fault_for.lock().unwrap() == Some(peer)
}

pub struct RecInput(pub Rec);
pub struct RecClip(pub Rec);
pub struct RecFiles(pub Rec);
pub struct RecScreen(pub Rec);
pub struct RecCamMic(pub Rec);
pub struct RecJobs(pub Rec);
pub struct RecSync(pub Rec);

impl InputBackend for RecInput {
    fn serve(
        &self,
        peer: EndpointId,
        _o: Open,
        send: SendStream,
        _r: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        self.0.note("input", peer);
        Rec::ack(send)
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

impl ClipboardBackend for RecClip {
    fn serve(
        &self,
        peer: EndpointId,
        _o: Open,
        send: SendStream,
        _r: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        self.0.note("clipboard", peer);
        Rec::ack(send)
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

impl FilesBackend for RecFiles {
    fn transfer_control(&self, peer: EndpointId, send: SendStream, _r: RecvStream) {
        self.0.note("transfer_control", peer);
        Rec::ack_now(send);
    }
    fn transfer_chunks(&self, peer: EndpointId, _r: RecvStream) {
        self.0.note("transfer_chunks", peer);
    }
    fn serve_drag(
        &self,
        peer: EndpointId,
        _o: Open,
        send: SendStream,
        _r: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        // A fault inside the instance's own task: the call itself returns.
        let late = faulting_task(&self.0, peer);
        if !late {
            self.0.note("drag", peer);
        }
        Box::pin(async move {
            if late {
                panic!("forced fault while serving a drag");
            }
            Rec::ack(send).await
        })
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn end_peer(&self, peer: EndpointId) {
        self.0.end(peer);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

impl ScreenBackend for RecScreen {
    fn stream(&self, peer: EndpointId, send: SendStream, _r: RecvStream) {
        self.0.note("screen_stream", peer);
        Rec::ack_now(send);
    }
    fn conn(&self, peer: EndpointId, conn: Connection) {
        self.0.note("screen_conn", peer);
        self.0.conns.lock().unwrap().push(conn);
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn end_peer(&self, peer: EndpointId) {
        self.0.end(peer);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

impl CameraMicBackend for RecCamMic {
    fn camera_stream(&self, peer: EndpointId, send: SendStream, _r: RecvStream) {
        self.0.note("camera_stream", peer);
        Rec::ack_now(send);
    }
    fn camera_conn(&self, peer: EndpointId, conn: Connection) {
        self.0.note("camera_conn", peer);
        self.0.conns.lock().unwrap().push(conn);
    }
    fn mic_stream(&self, peer: EndpointId, send: SendStream, _r: RecvStream) {
        self.0.note("mic_stream", peer);
        Rec::ack_now(send);
    }
    fn mic_conn(&self, peer: EndpointId, conn: Connection) {
        self.0.note("mic_conn", peer);
        self.0.conns.lock().unwrap().push(conn);
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn end_peer(&self, peer: EndpointId) {
        self.0.end(peer);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

impl JobsBackend for RecJobs {
    fn message(&self, peer: EndpointId, _m: &Msg) {
        self.0.note("job_message", peer);
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

impl ProjectSyncBackend for RecSync {
    fn serve(
        &self,
        peer: EndpointId,
        send: SendStream,
        _r: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        self.0.note("app_stream", peer);
        Rec::ack(send)
    }
    fn peer_changed(&self, st: &PeerStatus) {
        self.0.changed(st);
    }
    fn close(&self) {
        *self.0.closed.lock().unwrap() = true;
    }
}

/// Every module with its own recorder.
pub struct Recorders {
    pub by_module: HashMap<ModuleId, Rec>,
}

impl Recorders {
    pub fn get(&self, m: ModuleId) -> &Rec {
        &self.by_module[&m]
    }
}

pub fn all_modules() -> (Vec<Arc<dyn FeatureModule>>, Recorders) {
    let mut by_module = HashMap::new();
    let mut r = |m: ModuleId| {
        let rec = Rec::default();
        by_module.insert(m, rec.clone());
        rec
    };
    let modules: Vec<Arc<dyn FeatureModule>> = vec![
        Arc::new(InputModule(RecInput(r(ModuleId::Input)))),
        Arc::new(FilesModule(RecFiles(r(ModuleId::Files)))),
        Arc::new(ScreenModule(RecScreen(r(ModuleId::Screen)))),
        Arc::new(CameraMicModule(RecCamMic(r(ModuleId::CameraMic)))),
        Arc::new(ClipboardModule(RecClip(r(ModuleId::Clipboard)))),
        Arc::new(JobsModule(RecJobs(r(ModuleId::Jobs)))),
        Arc::new(ProjectSyncModule(RecSync(r(ModuleId::ProjectSync)))),
    ];
    (modules, Recorders { by_module })
}

/// A hub node with the full module set, and other nodes linked to it.
pub struct Rig {
    pub hub: Node,
    pub set: Arc<ModuleSet>,
    pub recs: Recorders,
    pub others: Vec<Node>,
    /// The transport each other node is put on (by the hub's classifier).
    pub placed: Arc<Mutex<HashMap<EndpointId, TransportKind>>>,
}

impl Rig {
    /// The hub and `others.len()` other nodes, each linked to the hub, each other node
    /// placed on its transport.
    pub async fn new(name: &str, others: &[TransportKind]) -> Rig {
        let root = test_dir(name);
        let hk = key(&format!("{name}-hub"));
        std::fs::create_dir_all(root.join("hub")).unwrap();
        let hub = node("Hub", &hk, &root.join("hub")).await;
        let (modules, recs) = all_modules();
        let links = Links::new(hub.clone());
        let placed: Arc<Mutex<HashMap<EndpointId, TransportKind>>> = Arc::default();
        {
            let placed = placed.clone();
            links.set_classifier(Some(Arc::new(move |peer, from_path| {
                from_path?;
                placed.lock().unwrap().get(peer).copied().or(from_path)
            })));
        }
        let set = ModuleSet::new(links, modules);
        set.set_restart_plan(RestartPlan {
            first: Duration::from_millis(500),
            max: Duration::from_millis(500),
            ..RestartPlan::default()
        });
        set.start();
        set.install();
        // The agent's event loop, as far as the modules are concerned.
        {
            let mut rx = hub.subscribe();
            let weak = Arc::downgrade(&set);
            tokio::spawn(async move {
                while let Ok(ev) = rx.recv().await {
                    let Some(set) = weak.upgrade() else { return };
                    match ev {
                        NodeEvent::Peer(st) => {
                            set.on_peer(&st);
                        }
                        NodeEvent::Message { peer, msg } => {
                            set.on_message(peer, &msg);
                        }
                        _ => {}
                    }
                }
            });
        }
        let mut nodes = Vec::new();
        for (i, t) in others.iter().enumerate() {
            let dir = root.join(format!("n{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            let k = key(&format!("{name}-n{i}"));
            let n = node(&format!("N{i}"), &k, &dir).await;
            placed.lock().unwrap().insert(n.id(), *t);
            pair(&hub, "Hub", &n, &format!("N{i}")).await;
            nodes.push(n);
        }
        for n in &nodes {
            wait_linked(&hub, n).await;
        }
        Rig {
            hub,
            set,
            recs,
            others: nodes,
            placed,
        }
    }

    /// Puts node `i` on transport `t` (as its path would).
    pub fn place(&self, i: usize, t: TransportKind) {
        self.placed.lock().unwrap().insert(self.others[i].id(), t);
    }

    pub async fn shutdown(self) {
        self.set.stop();
        for n in &self.others {
            n.shutdown().await;
        }
        self.hub.shutdown().await;
    }
}

/// What came back on a stream: the answer byte, or why there was none.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Ack,
    /// The stream was refused or reset, or nothing came in time.
    Refused,
}

async fn read_answer(mut recv: RecvStream) -> Answer {
    let mut b = [0u8; 1];
    match tokio::time::timeout(Duration::from_secs(5), recv.read_exact(&mut b)).await {
        Ok(Ok(())) if b[0] == ACK => Answer::Ack,
        _ => Answer::Refused,
    }
}

/// Opens a stream of `kind` from `from` to `to`, as each feature does.
pub async fn open(from: &Node, to: &EndpointId, kind: StreamKind) -> (SendStream, RecvStream) {
    let conn = from.connection(to).expect("linked");
    let (mut send, recv) = conn.open_bi().await.expect("a stream");
    let _ = send.set_priority(kind.priority());
    send.write_all(&[kind as u8]).await.expect("the kind byte");
    (send, recv)
}

/// A two-way stream of `kind`, with `body` written after the kind byte: its answer.
pub async fn ask(from: &Node, to: &EndpointId, kind: StreamKind, body: &[u8]) -> Answer {
    let (mut send, recv) = open(from, to, kind).await;
    if !body.is_empty() {
        let _ = send.write_all(body).await;
    }
    read_answer(recv).await
}

/// An input stream opened with `open`: its answer.
pub async fn ask_input(from: &Node, to: &EndpointId, open_msg: &Open) -> Answer {
    let (mut send, recv) = open(from, to, StreamKind::Input).await;
    write_frame(&mut send, open_msg, MAX_MSG)
        .await
        .expect("the opening");
    read_answer(recv).await
}

/// A two-way stream of `kind`, with `body` written after the kind byte: the code the
/// other computer stopped it with (`None`: it wasn't stopped in time).
pub async fn stopped_with(
    from: &Node,
    to: &EndpointId,
    kind: StreamKind,
    body: &[u8],
) -> Option<u64> {
    let (mut send, _recv) = open(from, to, kind).await;
    if !body.is_empty() {
        let _ = send.write_all(body).await;
    }
    match tokio::time::timeout(Duration::from_secs(10), send.stopped()).await {
        Ok(Ok(Some(code))) => Some(code.into_inner()),
        _ => None,
    }
}

/// A one-way stream of `kind` with a few bytes.
pub async fn push_uni(from: &Node, to: &EndpointId, kind: StreamKind) {
    let conn = from.connection(to).expect("linked");
    let mut s = conn.open_uni().await.expect("a stream");
    s.write_all(&[kind as u8, 1, 2, 3]).await.unwrap();
    let _ = s.finish();
}

/// A job-class control message.
pub fn job_report() -> Msg {
    Msg::OpenState(OpenState {
        open: true,
        conditions: OpenConditions::default(),
        paused: None,
    })
}

/// Waits until `f` holds (5 s at most).
pub async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
