//! One shared arrangement for two paired computers, end to end on this PC: two
//! input services over a real QUIC connection between two Iroh endpoints on
//! 127.0.0.1 swap their saved arrangements when the link comes up and after a save,
//! and an older Evani.Link (which can't read the message) changes nothing. Input is
//! synthetic; no real mouse, keyboard or clipboard is touched.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode,
    endpoint::{Connection, PortmapperConfig, presets},
};
use link_input::{
    Host, InputConfig, InputService, PairLayout, Refuse, Screens, Side, Stamp, Use,
    platform::{
        System,
        synthetic::{MemoryClipboard, RecordingSink, SyntheticDrag, SyntheticSource},
    },
    proto::{ClipOffer, Hello},
    service::BoxFut,
};
use link_proto::StreamKind;
use serde::{Deserialize, Serialize};

const ALPN: &[u8] = b"evani-link-layout-test/1";

async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind()
        .await
        .unwrap()
}

fn addr_of(ep: &Endpoint) -> EndpointAddr {
    let mut a = EndpointAddr::new(ep.id());
    for s in ep.bound_sockets() {
        a = a.with_ip_addr(s);
    }
    a
}

/// A computer's saved arrangement for its one peer, and the peer's monitors.
struct TestHost {
    peer: EndpointId,
    conn: Mutex<Option<Connection>>,
    layout: Mutex<Option<PairLayout>>,
    seen: Mutex<Option<Screens>>,
    /// The owner of this computer ticked the other one.
    ticked: AtomicBool,
}

impl Host for TestHost {
    fn check(&self, peer: &EndpointId, _what: Use) -> Result<(), (Refuse, String)> {
        if *peer == self.peer {
            if self.ticked.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err((Refuse::NotAllowed, "not ticked".into()))
            }
        } else {
            Err((Refuse::NotPaired, "not paired".into()))
        }
    }
    fn connection(&self, _peer: &EndpointId) -> Option<Connection> {
        self.conn.lock().unwrap().clone()
    }
    fn peer_name(&self, _peer: &EndpointId) -> String {
        "Other PC".into()
    }
    fn linked_peers(&self) -> Vec<EndpointId> {
        vec![self.peer]
    }
    fn send_files(
        &self,
        _peer: EndpointId,
        _offer: u64,
        _files: Vec<(String, PathBuf)>,
    ) -> BoxFut<'static, Result<([u8; 16], u64, u64), String>> {
        Box::pin(async { Err("no files here".into()) })
    }
    fn expect_files(&self, _peer: EndpointId, _offer: u64, _dest: PathBuf) {}
    fn wait_files(
        &self,
        _peer: EndpointId,
        _offer: u64,
        _transfer: [u8; 16],
    ) -> BoxFut<'static, Result<Vec<PathBuf>, String>> {
        Box::pin(async { Err("no files here".into()) })
    }
    fn staging_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
    fn layout(&self, _peer: &EndpointId) -> Option<PairLayout> {
        self.layout.lock().unwrap().clone()
    }
    fn adopt_layout(&self, _peer: &EndpointId, l: PairLayout) {
        let mut cur = self.layout.lock().unwrap();
        if cur.as_ref().is_none_or(|c| l.stamp.newer_than(&c.stamp)) {
            *cur = Some(l);
        }
    }
    fn peer_screens(&self, _peer: &EndpointId, screens: Screens) {
        *self.seen.lock().unwrap() = Some(screens);
    }
}

struct Pc {
    svc: InputService,
    host: Arc<TestHost>,
    id: [u8; 32],
}

fn make(name: &str, me: EndpointId, peer: EndpointId, screens: Screens) -> Pc {
    let host = Arc::new(TestHost {
        peer,
        conn: Mutex::new(None),
        layout: Mutex::new(None),
        seen: Mutex::new(None),
        ticked: AtomicBool::new(true),
    });
    let sys = System {
        source: Arc::new(SyntheticSource::new(screens.clone())),
        sink: Arc::new(RecordingSink::new(screens)),
        clipboard: Arc::new(MemoryClipboard::default()),
        drag: Arc::new(SyntheticDrag::default()),
    };
    Pc {
        svc: InputService::new(InputConfig::new(name), sys, host.clone()),
        host,
        id: *me.as_bytes(),
    }
}

fn serve(conn: Connection, svc: InputService) {
    tokio::spawn(async move {
        let peer = conn.remote_id();
        while let Ok((send, mut recv)) = conn.accept_bi().await {
            let mut k = [0u8; 1];
            if recv.read_exact(&mut k).await.is_err() {
                continue;
            }
            assert_eq!(k[0], StreamKind::Input as u8);
            svc.handle(peer, send, recv);
        }
    });
}

/// What Evani.Link 0.4.2 reads as the first frame of an input stream (0.4.1 knew
/// only the first three).
#[derive(Debug, Serialize, Deserialize)]
#[allow(dead_code)]
enum OldOpen {
    Control(Hello),
    Offer(ClipOffer),
    Fetch { offer: u64 },
    DragList { drag: u64 },
    DragFile { drag: u64, index: u32, offset: u64 },
}

/// The other end as an older Evani.Link: it reads the first frame with its own
/// (older) message list, fails, and drops the stream, as 0.4 does.
fn serve_old(conn: Connection, failed_reads: Arc<Mutex<u32>>) {
    tokio::spawn(async move {
        while let Ok((_send, mut recv)) = conn.accept_bi().await {
            let mut k = [0u8; 1];
            if recv.read_exact(&mut k).await.is_err() {
                continue;
            }
            let r: Result<OldOpen, _> =
                link_proto::frame::read_frame(&mut recv, link_input::proto::MAX_MSG).await;
            if r.is_err() {
                *failed_reads.lock().unwrap() += 1;
            }
        }
    });
}

struct Two {
    _eps: (Endpoint, Endpoint),
    a: Pc,
    b: Pc,
    cb: Connection,
}

/// A (Laptop, 16:10) and B (Desk, 21:9), linked. Nothing is saved yet.
async fn two(old_b: Option<Arc<Mutex<u32>>>) -> Two {
    let ea = endpoint().await;
    let eb = endpoint().await;
    let a = make("Laptop", ea.id(), eb.id(), Screens::single(2880, 1800));
    let b = make("Desk", eb.id(), ea.id(), Screens::single(3440, 1440));
    let eb2 = eb.clone();
    let accept = tokio::spawn(async move { eb2.accept().await.unwrap().await.unwrap() });
    let ca = ea.connect(addr_of(&eb), ALPN).await.unwrap();
    let cb = accept.await.unwrap();
    *a.host.conn.lock().unwrap() = Some(ca.clone());
    *b.host.conn.lock().unwrap() = Some(cb.clone());
    serve(ca, a.svc.clone());
    match old_b {
        Some(n) => serve_old(cb.clone(), n),
        None => serve(cb.clone(), b.svc.clone()),
    }
    Two {
        _eps: (ea, eb),
        a,
        b,
        cb,
    }
}

async fn until(what: &str, ms: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_millis(ms), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn save(pc: &Pc, name: &str, side: Option<Side>, ms: u64) -> PairLayout {
    let last = pc.host.layout.lock().unwrap().clone();
    let l = PairLayout {
        side,
        stamp: Stamp::next(last.as_ref().map(|l| &l.stamp), ms, pc.id, name),
    };
    *pc.host.layout.lock().unwrap() = Some(l.clone());
    l
}

fn layout(pc: &Pc) -> Option<PairLayout> {
    pc.host.layout.lock().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_connect_the_newest_save_wins_on_both_and_is_mirrored() {
    let t = two(None).await;
    // Apart, A saved "B is to my right" twice; B saved "A is above me" once, later.
    save(&t.a, "Laptop", Some(Side::Left), 1_000);
    let a_save = save(&t.a, "Laptop", Some(Side::Right), 2_000);
    save(&t.b, "Desk", Some(Side::Above), 9_000);
    // The link comes up (both sides see it).
    t.a.svc.on_link(t.a.host.peer, true);
    t.b.svc.on_link(t.b.host.peer, true);
    // A's save is the newer one (version 2 against 1): B takes it, mirrored.
    until("B uses A's arrangement", 5000, || {
        layout(&t.b).is_some_and(|l| l.stamp == a_save.stamp)
    })
    .await;
    assert_eq!(layout(&t.b).unwrap().side, Some(Side::Left));
    assert_eq!(layout(&t.a), Some(a_save.clone()));
    // Each now knows the other's live monitors.
    until("both know the other's monitors", 5000, || {
        t.a.host.seen.lock().unwrap().is_some() && t.b.host.seen.lock().unwrap().is_some()
    })
    .await;
    assert_eq!(
        t.a.host.seen.lock().unwrap().as_ref().unwrap().bounds().w,
        3440
    );
    assert_eq!(
        t.b.host.seen.lock().unwrap().as_ref().unwrap().bounds().w,
        2880
    );

    // A save on B while linked goes to A at once: "A is below me" means B is above A.
    let b_save = save(&t.b, "Desk", Some(Side::Below), 3_000);
    assert_eq!(b_save.stamp.version, 3, "one more than the newest seen (2)");
    t.b.svc.sync_layout(t.b.host.peer);
    until("A uses B's new arrangement", 5000, || {
        layout(&t.a).is_some_and(|l| l.stamp == b_save.stamp)
    })
    .await;
    assert_eq!(layout(&t.a).unwrap().side, Some(Side::Above));
    // Both hold the same save ("Last saved ... on Desk").
    assert_eq!(layout(&t.a).unwrap().stamp.by_name, "Desk");
    assert_eq!(layout(&t.b).unwrap().stamp, layout(&t.a).unwrap().stamp);

    // Swapping again changes nothing.
    t.a.svc.sync_layout(t.a.host.peer);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(layout(&t.a).unwrap().stamp, b_save.stamp);
    assert_eq!(layout(&t.b), Some(b_save));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_computer_that_never_saved_takes_the_other_ones_arrangement() {
    let t = two(None).await;
    let b_save = save(&t.b, "Desk", Some(Side::Right), 5_000);
    t.a.svc.on_link(t.a.host.peer, true);
    until("A uses B's arrangement", 5000, || layout(&t.a).is_some()).await;
    let a = layout(&t.a).unwrap();
    assert_eq!(a.side, Some(Side::Left));
    assert_eq!(a.stamp, b_save.stamp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_evani_link_is_not_synced_and_nothing_breaks() {
    let failed = Arc::new(Mutex::new(0));
    let t = two(Some(failed.clone())).await;
    let a_save = save(&t.a, "Laptop", Some(Side::Right), 1_000);
    t.a.svc.on_link(t.a.host.peer, true);
    t.a.svc.sync_layout(t.a.host.peer);
    // The older computer couldn't read the message (and dropped it) ...
    until("the older computer dropped the message", 5000, || {
        *failed.lock().unwrap() >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // ... and nothing changed here: same arrangement, no monitors learned.
    assert_eq!(layout(&t.a), Some(a_save));
    assert!(t.a.host.seen.lock().unwrap().is_none());
    // The link itself is still up and the service still answers.
    assert!(t.cb.close_reason().is_none());
    let _ = t.a.svc.status();
    let _ = t.b.svc.status();
}

/// Security review S1 (18 Nov 2026): a paired computer that this one hasn't ticked
/// must not be able to place itself next to this one (that is where the pointer
/// can cross to it). Its monitors are still learned; its placement is used only once
/// the owner ticks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_computer_that_isnt_ticked_cannot_place_itself_next_to_this_one() {
    let t = two(None).await;
    t.a.host.ticked.store(false, Ordering::SeqCst);
    // B saved "A is to my left" long ago (a very high version, as a hostile B would
    // send): it would put B on A's right edge.
    let mut b_save = save(&t.b, "Desk", Some(Side::Left), 5_000);
    b_save.stamp.version = u64::MAX - 1;
    *t.b.host.layout.lock().unwrap() = Some(b_save.clone());
    t.a.svc.on_link(t.a.host.peer, true);
    t.b.svc.on_link(t.b.host.peer, true);
    until("A learns B's monitors", 5000, || {
        t.a.host.seen.lock().unwrap().is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        layout(&t.a),
        None,
        "B isn't ticked: its placement is not used"
    );
    // The owner ticks B: the next swap takes the arrangement.
    t.a.host.ticked.store(true, Ordering::SeqCst);
    t.a.svc.sync_layout(t.a.host.peer);
    until("A uses B's arrangement once B is ticked", 5000, || {
        layout(&t.a).is_some_and(|l| l.stamp == b_save.stamp)
    })
    .await;
    assert_eq!(layout(&t.a).unwrap().side, Some(Side::Right));
}
