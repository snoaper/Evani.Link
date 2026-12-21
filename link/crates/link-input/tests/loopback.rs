//! Shared keyboard and mouse end to end on this PC: two input services over a real
//! QUIC connection between two Iroh endpoints on 127.0.0.1. Input is synthetic
//! (a test source and a recording sink). The explicitly ignored browser test
//! uses a native source on a disposable Windows Sandbox desktop only.

#[cfg(windows)]
#[path = "support/browser_guest.rs"]
mod browser_guest;
#[cfg(windows)]
#[path = "support/edge.rs"]
mod edge;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode,
    endpoint::{Connection, PortmapperConfig, presets},
};
use link_input::{
    ClipContent, FetchTo, Host, Hotkey, InputConfig, InputService, Key, Mode, PeerState, Refuse,
    Screens, Side, Use,
    platform::{
        Blocked, Captured, Desk, System,
        synthetic::{Injected, MemoryClipboard, RecordingSink, SyntheticDrag, SyntheticSource},
    },
    proto::{DragReply, Open},
    service::BoxFut,
};
use link_proto::StreamKind;

const ALPN: &[u8] = b"evani-link-input-test/1";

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

/// Files "sent" by one side and taken by the other (stands in for the transfer engine).
type Shelf = Arc<Mutex<HashMap<u64, Vec<(String, PathBuf)>>>>;

struct TestHost {
    shared_keyboard: AtomicBool,
    name: String,
    peer: EndpointId,
    conn: Mutex<Option<Connection>>,
    screen_grant: AtomicBool,
    paired: AtomicBool,
    allowed: AtomicBool,
    premium: AtomicBool,
    /// The link counts as the internet (the agent's place detection, 0.5.0).
    internet: AtomicBool,
    /// More paired computers (A in a trio links to B and C).
    extra: Mutex<Vec<(EndpointId, Connection)>>,
    shelf: Shelf,
    dests: Mutex<HashMap<u64, PathBuf>>,
    staging: PathBuf,
    /// This computer's Downloads folder (`None`: it has none).
    downloads: Mutex<Option<PathBuf>>,
    /// How long the transfer engine takes to bring files here, in milliseconds.
    slow_files: AtomicU64,
    /// Free space on this computer's drives, in bytes.
    free: AtomicU64,
}

impl Host for TestHost {
    fn shared_keyboard(&self, _peer: &EndpointId) -> bool {
        self.shared_keyboard.load(Ordering::SeqCst)
    }
    fn sharing_pointer(&self, peer: &EndpointId) -> bool {
        *peer == self.peer && self.screen_grant.load(Ordering::SeqCst)
    }
    fn codex_screen(&self) -> bool {
        true
    }
    fn check(&self, peer: &EndpointId, _what: Use) -> Result<(), (Refuse, String)> {
        let known = *peer == self.peer || self.extra.lock().unwrap().iter().any(|(k, _)| k == peer);
        if !known || !self.paired.load(Ordering::SeqCst) {
            return Err((Refuse::NotPaired, "not paired".into()));
        }
        if !self.premium.load(Ordering::SeqCst) {
            return Err((Refuse::NoPremium, "needs Premium".into()));
        }
        if !self.allowed.load(Ordering::SeqCst) {
            return Err((
                Refuse::NotAllowed,
                format!("{} hasn't allowed it", self.name),
            ));
        }
        Ok(())
    }
    fn connection(&self, peer: &EndpointId) -> Option<Connection> {
        if *peer != self.peer {
            return self
                .extra
                .lock()
                .unwrap()
                .iter()
                .find(|(k, _)| k == peer)
                .map(|(_, c)| c.clone());
        }
        self.conn.lock().unwrap().clone()
    }
    fn peer_name(&self, peer: &EndpointId) -> String {
        if *peer == self.peer {
            "Other PC".into()
        } else {
            "Third PC".into()
        }
    }
    fn linked_peers(&self) -> Vec<EndpointId> {
        let mut v = vec![self.peer];
        v.extend(self.extra.lock().unwrap().iter().map(|(k, _)| *k));
        v
    }
    fn send_files(
        &self,
        _peer: EndpointId,
        offer: u64,
        files: Vec<(String, PathBuf)>,
    ) -> BoxFut<'static, Result<([u8; 16], u64, u64), String>> {
        let shelf = self.shelf.clone();
        Box::pin(async move {
            let total = files.iter().map(|(_, p)| p.metadata().unwrap().len()).sum();
            let n = files.len() as u64;
            shelf.lock().unwrap().insert(offer, files);
            Ok(([7; 16], n, total))
        })
    }
    fn expect_files(&self, _peer: EndpointId, offer: u64, dest: PathBuf) {
        self.dests.lock().unwrap().insert(offer, dest);
    }
    fn wait_files(
        &self,
        _peer: EndpointId,
        offer: u64,
        _transfer: [u8; 16],
    ) -> BoxFut<'static, Result<Vec<PathBuf>, String>> {
        let shelf = self.shelf.clone();
        let dest = self.dests.lock().unwrap().get(&offer).cloned().unwrap();
        let slow = Duration::from_millis(self.slow_files.load(Ordering::SeqCst));
        Box::pin(async move {
            tokio::time::sleep(slow).await;
            let files = shelf.lock().unwrap().remove(&offer).ok_or("nothing sent")?;
            let mut out = Vec::new();
            for (rel, src) in files {
                let to = dest.join(rel);
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                std::fs::copy(&src, &to).unwrap();
                out.push(to);
            }
            Ok(out)
        })
    }
    fn staging_dir(&self) -> PathBuf {
        self.staging.clone()
    }
    fn over_internet(&self, _peer: &EndpointId) -> bool {
        self.internet.load(Ordering::SeqCst)
    }
    fn downloads_dir(&self) -> Option<PathBuf> {
        self.downloads.lock().unwrap().clone()
    }
    fn free_space(&self, _dir: &std::path::Path) -> Option<u64> {
        Some(self.free.load(Ordering::SeqCst))
    }
}

struct Side_ {
    svc: InputService,
    host: Arc<TestHost>,
    source: SyntheticSource,
    sink: RecordingSink,
    clip: MemoryClipboard,
    drag: SyntheticDrag,
}

struct Pair {
    _eps: (Endpoint, Endpoint),
    _dir: tempfile::TempDir,
    a: Side_,
    b: Side_,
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

fn make(name: &str, peer: EndpointId, shelf: Shelf, staging: PathBuf) -> Side_ {
    make_on(name, peer, shelf, staging, Screens::single(1920, 1080))
}

fn make_on(
    name: &str,
    peer: EndpointId,
    shelf: Shelf,
    staging: PathBuf,
    screens: Screens,
) -> Side_ {
    make_with_system(name, peer, shelf, staging, screens, None)
}

fn make_with_system(
    name: &str,
    peer: EndpointId,
    shelf: Shelf,
    staging: PathBuf,
    screens: Screens,
    system: Option<System>,
) -> Side_ {
    let source = SyntheticSource::new(screens.clone());
    let sink = RecordingSink::new(screens);
    let clip = MemoryClipboard::default();
    let drag = SyntheticDrag::default();
    let host = Arc::new(TestHost {
        shared_keyboard: AtomicBool::new(false),
        name: name.into(),
        peer,
        conn: Mutex::new(None),
        screen_grant: AtomicBool::new(false),
        paired: AtomicBool::new(true),
        allowed: AtomicBool::new(true),
        premium: AtomicBool::new(true),
        internet: AtomicBool::new(false),
        extra: Mutex::new(Vec::new()),
        shelf,
        dests: Mutex::new(HashMap::new()),
        staging,
        downloads: Mutex::new(None),
        slow_files: AtomicU64::new(0),
        free: AtomicU64::new(u64::MAX),
    });
    let sys = system.unwrap_or_else(|| System {
        source: Arc::new(source.clone()),
        sink: Arc::new(sink.clone()),
        clipboard: Arc::new(clip.clone()),
        drag: Arc::new(drag.clone()),
    });
    let svc = InputService::new(InputConfig::new(name), sys, host.clone());
    Side_ {
        svc,
        host,
        source,
        sink,
        clip,
        drag,
    }
}

/// A (Laptop) and B (Desk), linked; B is to the right of A. Everything is off.
async fn pair() -> Pair {
    pair_on(Screens::single(1920, 1080), Screens::single(1920, 1080)).await
}

/// [`pair`] with these monitors on A and B.
async fn pair_on(sa: Screens, sb: Screens) -> Pair {
    let ea = endpoint().await;
    let eb = endpoint().await;
    let dir = tempfile::tempdir().unwrap();
    let shelf: Shelf = Arc::default();
    let a = make_on("Laptop", eb.id(), shelf.clone(), dir.path().join("a"), sa);
    let b = make_on("Desk", ea.id(), shelf, dir.path().join("b"), sb);
    connect_pair(ea, eb, dir, a, b).await
}

async fn connect_pair(
    ea: Endpoint,
    eb: Endpoint,
    dir: tempfile::TempDir,
    a: Side_,
    b: Side_,
) -> Pair {
    // B must be accepting while A connects (the handshake needs both sides).
    let eb2 = eb.clone();
    let accept = tokio::spawn(async move { eb2.accept().await.unwrap().await.unwrap() });
    let ca = ea.connect(addr_of(&eb), ALPN).await.unwrap();
    let cb = accept.await.unwrap();
    *a.host.conn.lock().unwrap() = Some(ca.clone());
    *b.host.conn.lock().unwrap() = Some(cb.clone());
    serve(ca, a.svc.clone());
    serve(cb, b.svc.clone());
    Pair {
        _eps: (ea, eb),
        _dir: dir,
        a,
        b,
    }
}

fn turn_on(p: &Pair) {
    // B first: were A's first question to reach B while B is still off, B would
    // say no and A would only ask again 15 seconds later.
    let mut cb = p.b.svc.config();
    cb.enabled = true;
    p.b.svc.set_config(cb);
    let mut ca = p.a.svc.config();
    ca.enabled = true;
    ca.layout = vec![(p.a.host.peer, Side::Right)];
    p.a.svc.set_config(ca);
}

async fn until(what: &str, ms: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_millis(ms), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn peer_state(s: &InputService) -> Option<PeerState> {
    s.status().peers.first().map(|(_, st)| st.clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_control_needs_local_grant_and_releases_keys() {
    use link_input::proto::Button;
    use link_proto::assist::{Action, Point};
    let p = pair().await;
    turn_on(&p);
    until("ready", 4000, || p.b.svc.status().mode == Mode::Ready).await;
    let to = p.a.host.peer;
    let from = p.b.host.peer;
    let click = Action::Click {
        at: Point {
            x: 639,
            y: 359,
            width: 640,
            height: 360,
        },
        right: false,
        double: false,
    };
    assert!(p.a.svc.codex_send(to, click.clone()).await.is_err());
    assert!(p.b.sink.events().is_empty());
    p.b.svc.grant_codex(from).unwrap();
    p.a.svc.codex_send(to, click.clone()).await.unwrap();
    assert_eq!(p.b.sink.pointer(), (1919, 1079));
    assert!(
        p.b.sink
            .take()
            .contains(&Injected::Button(Button::Left, false))
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    p.a.svc
        .codex_send(
            to,
            Action::Keys {
                chord: vec![224, 22],
            },
        )
        .await
        .unwrap();
    assert!(p.b.sink.held_keys().is_empty());
    assert_eq!(
        p.b.sink.take(),
        vec![
            Injected::Key(Key::LEFT_CTRL, true),
            Injected::Key(Key(22), true),
            Injected::Key(Key(22), false),
            Injected::Key(Key::LEFT_CTRL, false)
        ]
    );
    p.b.sink.set_blocked(Some(Blocked::Locked));
    assert!(p.a.svc.codex_send(to, click.clone()).await.is_err());
    p.b.sink.set_blocked(None);
    assert!(p.b.svc.codex_status().is_none());
    assert!(p.a.svc.codex_send(to, click.clone()).await.is_err());
    p.b.svc.grant_codex(from).unwrap();
    p.b.svc.release();
    assert!(p.a.svc.codex_send(to, click).await.is_err());
    assert!(p.b.sink.events().is_empty());
    assert!(!p.a.source.grabbed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accessibility_recovers_without_another_prompt_or_config_change() {
    let p = pair().await;
    p.b.source.log.lock().unwrap().accessibility = Some(false);
    turn_on(&p);
    assert_eq!(p.b.svc.capture_health(), (Some(false), false));
    assert!(p.b.svc.status().problem.unwrap().contains("Accessibility"));
    until("missing tap prevents accepting the peer", 3000, || {
        matches!(peer_state(&p.a.svc), Some(PeerState::Refused { .. }))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1150)).await;
    {
        let mut state = p.b.source.log.lock().unwrap();
        assert_eq!((state.permission_requests, state.attempts), (1, 1));
        state.accessibility = Some(true);
    }
    until("auto-start after granting permission", 4000, || {
        p.b.svc.capture_health() == (Some(true), true) && p.b.svc.status().problem.is_none()
    })
    .await;
    p.a.svc.refresh_sessions();
    until("peer can now enter", 3000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.b.source.log.lock().unwrap().accessibility = Some(false);
    p.b.sink.set_blocked(Some(Blocked::NoPermission));
    p.b.source.feed(Captured::Lost(
        link_input::platform::LostReason::PermissionRevoked,
    ));
    until("stops on revocation", 3000, || {
        p.b.svc.status().problem.is_some() && !p.a.source.grabbed()
    })
    .await;
    p.b.sink.set_blocked(None);
    p.b.source.log.lock().unwrap().accessibility = Some(true);
    until("recovers after a second grant", 4000, || {
        p.b.svc.capture_health() == (Some(true), true) && p.b.svc.status().problem.is_none()
    })
    .await;
    let state = p.b.source.log.lock().unwrap();
    assert_eq!((state.permission_requests, state.attempts), (1, 3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_sharing_does_not_repeat_the_setup_prompt() {
    let p = pair().await;
    p.b.source.log.lock().unwrap().accessibility = Some(false);
    let mut cfg = p.b.svc.config();
    cfg.enabled = true;
    p.b.svc.restore_config(cfg.clone());
    assert_eq!(p.b.svc.capture_health(), (Some(false), false));
    assert_eq!(p.b.source.log.lock().unwrap().permission_requests, 0);
    p.b.source.log.lock().unwrap().accessibility = Some(true);
    until("start after later approval", 4000, || {
        p.b.svc.capture_health() == (Some(true), true)
    })
    .await;
    assert_eq!(p.b.source.log.lock().unwrap().permission_requests, 0);
    cfg.enabled = false;
    p.b.svc.set_config(cfg.clone());
    p.b.source.log.lock().unwrap().accessibility = Some(false);
    cfg.enabled = true;
    p.b.svc.set_config(cfg);
    assert_eq!(p.b.source.log.lock().unwrap().permission_requests, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_accessibility_grant_cannot_restart_disabled_sharing() {
    let p = pair().await;
    p.b.source.log.lock().unwrap().accessibility = Some(false);
    turn_on(&p);
    let mut cb = p.b.svc.config();
    cb.enabled = false;
    p.b.svc.set_config(cb);
    p.b.source.log.lock().unwrap().accessibility = Some(true);
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(p.b.svc.capture_health(), (Some(true), false));
    assert!(!p.b.source.running());
    assert_eq!(p.b.source.log.lock().unwrap().attempts, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_accessibility_keeps_the_left_edge_local_and_recovers() {
    let p = pair().await;
    p.b.sink.set_blocked(Some(Blocked::NoPermission));
    let mut cb = p.b.svc.config();
    cb.enabled = true;
    p.b.svc.set_config(cb);
    let mut ca = p.a.svc.config();
    ca.enabled = true;
    ca.layout = vec![(p.a.host.peer, Side::Left)];
    p.a.svc.set_config(ca);
    let refused = || {
        matches!(
            peer_state(&p.a.svc),
            Some(PeerState::Refused { reason: Refuse::Failed, message })
                if message.contains("Accessibility")
        )
    };
    until("missing permission shown before crossing", 5000, refused).await;
    let push = || {
        p.a.source.feed(Captured::Move {
            pos: (0, 270),
            delta: Some((-6, 0)),
        });
        for _ in 0..8 {
            p.a.source.move_by(-6, 0);
        }
    };
    push();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!p.a.source.grabbed());
    assert!(p.b.sink.events().is_empty());
    assert!(p.b.sink.dropped().is_empty());
    p.b.sink.set_blocked(None);
    p.a.svc.refresh_sessions();
    until("ready after permission granted", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    push();
    until("crossed left", 3000, || {
        matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    p.b.sink.set_blocked(Some(Blocked::NoPermission));
    until("revoked permission blocks further crossing", 4000, refused).await;
    until("local mouse released", 2000, || !p.a.source.grabbed()).await;
    let first =
        p.a.svc
            .status()
            .alert
            .expect("show permission instructions");
    assert!(first.1.contains("Accessibility"));
    push();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!p.a.source.grabbed());
    assert_eq!(p.a.svc.status().alert, Some(first));
}

/// Moves A's pointer to its right edge and pushes through.
async fn cross(p: &Pair) {
    p.a.source.feed(Captured::Move {
        pos: (1919, 540),
        delta: Some((5, 0)),
    });
    for _ in 0..7 {
        p.a.source.move_by(6, 0);
    }
    until("crossed onto B", 3000, || {
        matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn off_by_default_and_refused_while_off() {
    let p = pair().await;
    assert_eq!(p.a.svc.status().mode, Mode::Off);
    assert_eq!(p.b.svc.status().mode, Mode::Off);
    assert!(!p.a.source.running(), "nothing is watched while off");
    // A on, B still off: B refuses.
    let mut ca = p.a.svc.config();
    ca.enabled = true;
    ca.layout = vec![(p.a.host.peer, Side::Right)];
    p.a.svc.set_config(ca);
    until("B refused (off)", 5000, || {
        matches!(
            peer_state(&p.a.svc),
            Some(PeerState::Refused {
                reason: Refuse::Off,
                ..
            })
        )
    })
    .await;
    // Pushing through the edge does nothing: nothing is grabbed or injected.
    for _ in 0..8 {
        p.a.source.feed(Captured::Move {
            pos: (1925, 540),
            delta: Some((6, 0)),
        });
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!p.a.source.grabbed());
    assert!(p.b.sink.events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_allowed_unpaired_and_no_premium_are_refused() {
    for (what, set) in [
        (Refuse::NotAllowed, 0),
        (Refuse::NotPaired, 1),
        (Refuse::NoPremium, 2),
    ] {
        let p = pair().await;
        let flag = match set {
            0 => &p.b.host.allowed,
            1 => &p.b.host.paired,
            _ => &p.b.host.premium,
        };
        flag.store(false, Ordering::SeqCst);
        turn_on(&p);
        until("refused", 5000, || {
            matches!(peer_state(&p.a.svc), Some(PeerState::Refused { reason, .. }) if reason == what)
        })
        .await;
        assert!(p.b.sink.events().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_control_mid_crossing_returns_the_pointer_without_blocking() {
    let p = ready_pair().await;
    cross(&p).await;
    assert!(p.a.source.grabbed());
    p.b.host.allowed.store(false, Ordering::SeqCst);
    let svc = p.b.svc.clone();
    let (done, rx) = tokio::sync::oneshot::channel();
    let handle = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let _enter = handle.enter();
        svc.set_config(svc.config());
        let _ = done.send(());
    });
    tokio::time::timeout(Duration::from_secs(3), rx)
        .await
        .expect("revocation blocked on the active input lock")
        .unwrap();
    until("controller stopped and pointer returned", 3000, || {
        !p.a.source.grabbed() && !matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crossing_moves_types_and_comes_back() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    assert!(p.a.source.grabbed(), "A's pointer is held while on B");
    // B's pointer came in at its left edge, half way down.
    until("warped in", 2000, || {
        p.b.sink.events().contains(&Injected::Warp(16, 540))
    })
    .await;
    // What was left of the push after crossing carries on on B; let it land.
    let moved = |p: &Pair| -> i32 {
        p.b.sink
            .events()
            .iter()
            .filter_map(|e| match e {
                Injected::Move(dx, _) => Some(*dx),
                _ => None,
            })
            .sum()
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    let before = moved(&p);
    let x0 = p.b.sink.pointer().0;
    // Moves arrive (merged), keys arrive in B's terms.
    for _ in 0..20 {
        p.a.source.move_by(3, 1);
    }
    p.a.source.key(Key::A, true);
    p.a.source.key(Key::A, false);
    until("moves and keys on B", 2000, || {
        let ev = p.b.sink.events();
        ev.contains(&Injected::Key(Key::A, false)) && p.b.sink.pointer().0 >= x0 + 60
    })
    .await;
    assert_eq!(moved(&p) - before, 60, "every move arrives, merged");
    // Push back through B's left edge (after its short cooldown): control returns
    // to A, at A's right edge.
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..40 {
        if !p.a.source.grabbed() {
            break;
        }
        p.a.source.move_by(-30, 0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    assert!(matches!(p.a.svc.status().mode, Mode::Ready));
    let (x, _) = p.a.source.pointer();
    assert!(x > 1800, "came back at the right edge ({x})");
    assert!(p.b.sink.held_keys().is_empty());
}

/// A computer that is slow to inject (each move takes 40 ms, as a busy Mac's
/// window server can) must stay close behind the hand while it moves. Before
/// 0.6.10 every queued move was placed one by one, so the pointer fell behind by
/// the whole queue until the next 250 ms snapshot caught it up (the worst trail
/// in a second of movement was 250 ms or more). Now the waiting moves are folded
/// into one: about two moves' time behind at worst.
// Enough threads that the slow side's injecting can't hold up the sending side
// (in real life they are two computers).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_computer_stays_close_behind_the_hand() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let x0 = p.b.sink.pointer().0;
    p.b.sink.set_move_cost(Duration::from_millis(40));
    // About 1.5 s of steady movement, one mouse report every 8 ms (or as near as
    // this computer's timer allows), noting when each total was reached.
    let mut fed: Vec<(Instant, i32)> = Vec::new();
    let mut worst = Duration::ZERO;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1500) {
        p.a.source.move_by(2, 0);
        fed.push((Instant::now(), 2 * fed.len() as i32 + 2));
        tokio::time::sleep(Duration::from_millis(8)).await;
        // How long ago the hand was where B's pointer is now.
        let shown = p.b.sink.pointer().0 - x0;
        if let Some((t, _)) = fed.iter().find(|(_, total)| *total > shown) {
            worst = worst.max(t.elapsed());
        }
    }
    let total = 2 * fed.len() as i32;
    until("B's pointer reached the last spot", 5000, || {
        p.b.sink.pointer().0 >= x0 + total
    })
    .await;
    eprintln!(
        "{} reports in {} ms; worst trail while moving: {} ms",
        fed.len(),
        start.elapsed().as_millis(),
        worst.as_millis()
    );
    assert_eq!(p.b.sink.pointer().0, x0 + total, "no movement is lost");
    assert!(
        worst < Duration::from_millis(200),
        "the pointer trailed up to {} ms behind the hand",
        worst.as_millis()
    );
}

/// On a slow computer a click made between moves still lands where the hand
/// was when it clicked, not after the moves that followed it: the click's own
/// total is placed first, then the moves after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_click_between_moves_lands_where_the_hand_clicked() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let x0 = p.b.sink.pointer().0;
    p.b.sink.set_move_cost(Duration::from_millis(40));
    for round in 0..3 {
        for _ in 0..25 {
            p.a.source.move_by(2, 0);
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        let clicked_at = x0 + 100 * round + 50;
        p.a.source.feed(Captured::Button {
            button: Button::Right,
            down: true,
        });
        for _ in 0..25 {
            p.a.source.move_by(2, 0);
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        p.a.source.feed(Captured::Button {
            button: Button::Right,
            down: false,
        });
        until("the press arrived", 5000, || {
            p.b.sink.button_spots.lock().unwrap().len() >= 2 * (round as usize + 1)
        })
        .await;
        let spots = p.b.sink.button_spots.lock().unwrap().clone();
        let (b, down, at) = spots[2 * round as usize];
        assert_eq!((b, down), (Button::Right, true));
        assert_eq!(
            at.0, clicked_at,
            "round {round}: the press lands where the hand clicked"
        );
        let (_, down, at) = spots[2 * round as usize + 1];
        assert!(!down);
        assert_eq!(
            at.0,
            clicked_at + 50,
            "round {round}: the release lands where the hand let go"
        );
    }
}

/// One step of a push towards `side` (in the moving computer's own terms).
fn toward(side: Side, n: i32) -> (i32, i32) {
    match side {
        Side::Left => (-n, 0),
        Side::Right => (n, 0),
        Side::Above => (0, -n),
        Side::Below => (0, n),
    }
}

/// The owner's two-laptop test: B starts on A's right (the default for a newly
/// paired PC), then the owner places it on another side in the arranger while the
/// link is up. Crossing off that edge and back must put A's pointer on the same
/// edge it left from, at the same height (or width), never on the opposite edge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coming_back_lands_on_the_edge_it_left_from_after_moving_the_pc() {
    let screens = Screens::single(1920, 1080);
    for side in [Side::Left, Side::Right, Side::Above, Side::Below] {
        let p = pair().await;
        turn_on(&p);
        until("B ready", 5000, || {
            peer_state(&p.a.svc) == Some(PeerState::Ready)
        })
        .await;
        // The arranger: B now sits on `side` of A, and B (as its own arranger
        // shows) has A on the mirror side. The session that is up stays up.
        let mut ca = p.a.svc.config();
        ca.layout = vec![(p.a.host.peer, side)];
        p.a.svc.set_config(ca);
        let mut cb = p.b.svc.config();
        cb.layout = vec![(p.b.host.peer, side.opposite())];
        p.b.svc.set_config(cb);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Leave A a quarter of the way along that edge.
        let start = match side {
            Side::Left => (0, 270),
            Side::Right => (1919, 270),
            Side::Above => (480, 0),
            Side::Below => (480, 1079),
        };
        let f = screens.fraction(start.0, start.1, side);
        p.a.source.feed(Captured::Move {
            pos: start,
            delta: Some(toward(side, 5)),
        });
        for _ in 0..8 {
            let (dx, dy) = toward(side, 6);
            p.a.source.move_by(dx, dy);
        }
        until("crossed onto B", 3000, || {
            matches!(p.b.svc.status().mode, Mode::Controlled(_))
        })
        .await;
        // B's pointer came in on B's edge that faces A, at the same fraction.
        let came_in = screens.entry_point(side.opposite(), f, 16.0);
        until("warped in on B's facing edge", 2000, || {
            p.b.sink
                .events()
                .contains(&Injected::Warp(came_in.0, came_in.1))
        })
        .await;
        // Back through that same edge of B (after its short cooldown).
        tokio::time::sleep(Duration::from_millis(200)).await;
        for _ in 0..40 {
            if !p.a.source.grabbed() {
                break;
            }
            let (dx, dy) = toward(side.opposite(), 30);
            p.a.source.move_by(dx, dy);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        until("back on A", 3000, || !p.a.source.grabbed()).await;
        let back = p.a.source.pointer();
        assert_eq!(
            back,
            screens.entry_point(side, f, 16.0),
            "B on A's {}: the pointer must come back on A's {} edge at the same place",
            side.name(),
            side.name()
        );
        assert!(p.b.sink.held_keys().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hotkey_takes_the_mouse_back_and_lets_go_of_keys() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.a.source.key(Key::LEFT_SHIFT, true);
    until("shift held on B", 2000, || {
        p.b.sink.held_keys() == vec![Key::LEFT_SHIFT]
    })
    .await;
    // Ctrl+Alt+Esc on A.
    p.a.source.key(Key::LEFT_CTRL, true);
    p.a.source.key(Key::LEFT_ALT, true);
    p.a.source.key(Key::ESCAPE, true);
    until("back on A", 2000, || !p.a.source.grabbed()).await;
    until("B let go of everything", 2000, || {
        p.b.sink.held_keys().is_empty()
    })
    .await;
    assert!(
        !p.b.sink
            .events()
            .contains(&Injected::Key(Key::ESCAPE, true)),
        "the hotkey is never sent"
    );
    // On the controlled side, its own hotkey stops the control too.
    for k in [Key::ESCAPE, Key::LEFT_ALT, Key::LEFT_CTRL, Key::LEFT_SHIFT] {
        p.a.source.key(k, false);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    cross(&p).await;
    p.b.source.key(Key::LEFT_CTRL, true);
    p.b.source.key(Key::LEFT_ALT, true);
    p.b.source.key(Key::ESCAPE, true);
    until("A got its mouse back", 2000, || !p.a.source.grabbed()).await;
    assert!(matches!(p.b.svc.status().mode, Mode::Ready));
}

/// Input streams served as tasks that can be stopped from outside, as Evani.Link's
/// module instances serve them; once stopped, new ones are refused (a failed instance).
#[derive(Clone, Default)]
struct Stoppable {
    tasks: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    stopped: Arc<AtomicBool>,
}

impl Stoppable {
    fn stop(&self) {
        let mut tasks = self.tasks.lock().unwrap();
        self.stopped.store(true, Ordering::SeqCst);
        for t in tasks.drain(..) {
            t.abort();
        }
    }
}

fn serve_stoppable(conn: Connection, svc: InputService, s: Stoppable) {
    tokio::spawn(async move {
        let peer = conn.remote_id();
        while let Ok((send, mut recv)) = conn.accept_bi().await {
            let mut k = [0u8; 1];
            if recv.read_exact(&mut k).await.is_err() {
                continue;
            }
            assert_eq!(k[0], StreamKind::Input as u8);
            let mut tasks = s.tasks.lock().unwrap();
            if s.stopped.load(Ordering::SeqCst) {
                let _ = recv.stop(iroh::endpoint::VarInt::from_u32(1));
                continue;
            }
            let svc = svc.clone();
            let task = tokio::spawn(async move {
                let open = link_input::service::read_open(&mut recv).await?;
                svc.serve_open(peer, open, send, recv).await
            });
            tasks.push(task.abort_handle());
        }
    });
}

/// [`pair`], with B's side served by [`serve_stoppable`].
async fn pair_stoppable() -> (Pair, Stoppable) {
    let ea = endpoint().await;
    let eb = endpoint().await;
    let dir = tempfile::tempdir().unwrap();
    let shelf: Shelf = Arc::default();
    let a = make("Laptop", eb.id(), shelf.clone(), dir.path().join("a"));
    let b = make("Desk", ea.id(), shelf, dir.path().join("b"));
    let eb2 = eb.clone();
    let accept = tokio::spawn(async move { eb2.accept().await.unwrap().await.unwrap() });
    let ca = ea.connect(addr_of(&eb), ALPN).await.unwrap();
    let cb = accept.await.unwrap();
    *a.host.conn.lock().unwrap() = Some(ca.clone());
    *b.host.conn.lock().unwrap() = Some(cb.clone());
    serve(ca, a.svc.clone());
    let s = Stoppable::default();
    serve_stoppable(cb, b.svc.clone(), s.clone());
    let p = Pair {
        _eps: (ea, eb),
        _dir: dir,
        a,
        b,
    };
    (p, s)
}

/// The keyboard-and-mouse session's task is stopped from outside while a key is held
/// (its module instance stopped or failed): the computer being controlled still lets
/// go of every key and is no longer "controlled".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_stopped_from_outside_lets_go_of_every_key() {
    let (p, served) = pair_stoppable().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.a.source.key(Key::LEFT_SHIFT, true);
    until("shift held on B", 2000, || {
        p.b.sink.held_keys() == vec![Key::LEFT_SHIFT]
    })
    .await;
    served.stop();
    until("B let go of everything", 2000, || {
        p.b.sink.held_keys().is_empty()
    })
    .await;
    until("B no longer controlled", 2000, || {
        matches!(p.b.svc.status().mode, Mode::Ready)
    })
    .await;
}

/// A fault inside the keyboard-and-mouse session itself, while a key is held (the
/// injecting code panics): the session's task ends, and the computer being controlled
/// still lets go of every key and is no longer "controlled".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_faults_lets_go_of_every_key() {
    let (p, _served) = pair_stoppable().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.a.source.key(Key::LEFT_SHIFT, true);
    until("shift held on B", 2000, || {
        p.b.sink.held_keys() == vec![Key::LEFT_SHIFT]
    })
    .await;
    p.b.sink.panic_on_press(Some(Key::A));
    p.a.source.key(Key::A, true);
    until("B let go of everything", 2000, || {
        p.b.sink.held_keys().is_empty()
    })
    .await;
    until("B no longer controlled", 2000, || {
        matches!(p.b.svc.status().mode, Mode::Ready)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_alt_delete_is_never_sent() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.a.source.key(Key::LEFT_CTRL, true);
    p.a.source.key(Key::LEFT_ALT, true);
    p.a.source.key(Key::DELETE, true);
    p.a.source.key(Key::DELETE, false);
    p.a.source.key(Key::A, true);
    until("A arrives", 2000, || {
        p.b.sink.events().contains(&Injected::Key(Key::A, true))
    })
    .await;
    assert!(
        !p.b.sink
            .events()
            .iter()
            .any(|e| matches!(e, Injected::Key(Key::DELETE, _)))
    );
}

/// AltGr from a Windows keyboard with an AltGr layout: the hook reports Windows'
/// made-up left Ctrl, then right Alt. Only right Alt and the key travel (the other
/// PC makes its own Ctrl for its own layout); AltGr+Esc isn't the release hotkey,
/// AltGr+Delete is never sent, and nothing is left held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn altgr_travels_as_right_alt_and_is_not_the_hotkey() {
    let two = Key(0x1F);
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    let src = &p.a.source;
    // AltGr+2, AltGr+Esc, AltGr+Delete, then let go.
    src.key(Key::ALTGR_CTRL, true);
    src.key(Key::RIGHT_ALT, true);
    src.key(two, true);
    src.key(two, false);
    src.key(Key::ESCAPE, true);
    src.key(Key::ESCAPE, false);
    src.key(Key::DELETE, true);
    src.key(Key::DELETE, false);
    src.key(Key::ALTGR_CTRL, false);
    src.key(Key::RIGHT_ALT, false);
    until("right Alt let go on B", 2000, || {
        p.b.sink
            .events()
            .contains(&Injected::Key(Key::RIGHT_ALT, false))
    })
    .await;
    assert!(
        p.a.source.grabbed(),
        "AltGr+Esc must not take the mouse back"
    );
    let keys: Vec<(Key, bool)> =
        p.b.sink
            .events()
            .iter()
            .filter_map(|e| match e {
                Injected::Key(k, d) => Some((*k, *d)),
                _ => None,
            })
            .collect();
    assert_eq!(
        keys,
        vec![
            (Key::RIGHT_ALT, true),
            (two, true),
            (two, false),
            (Key::ESCAPE, true),
            (Key::ESCAPE, false),
            (Key::RIGHT_ALT, false),
        ],
        "only right Alt and the keys travel; Delete never does"
    );
    assert!(p.b.sink.held_keys().is_empty());
    // A real Ctrl+Alt+Esc still releases.
    src.key(Key::LEFT_CTRL, true);
    src.key(Key::LEFT_ALT, true);
    src.key(Key::ESCAPE, true);
    until("back on A", 2000, || !p.a.source.grabbed()).await;
    until("B let go", 2000, || p.b.sink.held_keys().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_link_lets_go_of_every_key() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.a.source.key(Key::LEFT_CTRL, true);
    p.a.source.key(Key::C, true);
    until("held on B", 2000, || p.b.sink.held_keys().len() == 2).await;
    // The link drops.
    let conn = p.a.host.conn.lock().unwrap().take().unwrap();
    conn.close(0u32.into(), b"gone");
    until("B let go", 3000, || p.b.sink.held_keys().is_empty()).await;
    until("A has its mouse back", 3000, || !p.a.source.grabbed()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_injected_while_locked() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    p.b.sink.set_blocked(Some(link_input::Blocked::Locked));
    p.a.source.feed(Captured::Move {
        pos: (1919, 540),
        delta: Some((5, 0)),
    });
    for _ in 0..7 {
        p.a.source.move_by(6, 0);
    }
    until("A came back (B locked)", 3000, || {
        p.a.svc.status().notice.is_some() && !p.a.source.grabbed()
    })
    .await;
    p.a.source.key(Key::A, true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !p.b.sink
            .events()
            .iter()
            .any(|e| matches!(e, Injected::Key(..)))
    );
}

fn clip_on(s: &InputService) {
    let mut c = s.config();
    c.clipboard = true;
    s.set_config(c);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_are_announced_fetched_on_demand_and_never_echoed() {
    let p = pair().await;
    clip_on(&p.a.svc);
    clip_on(&p.b.svc);
    tokio::time::sleep(Duration::from_millis(400)).await; // first look
    p.a.clip
        .copy(ClipContent::Text("hello from the laptop".into()));
    until("B sees the offer", 5000, || !p.b.svc.offers().is_empty()).await;
    // B takes it by itself (0.6.5): no crossing and no Paste from is needed.
    until("B's clipboard holds it", 3000, || {
        p.b.clip.content() == Some(ClipContent::Text("hello from the laptop".into()))
    })
    .await;
    let peer_a = p.b.host.peer;
    // Asking again (the tray's Paste from) is fine and changes nothing.
    let got = p.b.svc.fetch(peer_a, FetchTo::Clipboard).await.unwrap();
    assert!(got.text.contains("some text"), "{}", got.text);
    // B's watcher sees the change but never offers it back to A.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(p.a.svc.offers().is_empty(), "no echo");
    // Into a folder: text becomes a .txt file.
    let dir = tempfile::tempdir().unwrap();
    let saved =
        p.b.svc
            .fetch(peer_a, FetchTo::Folder(dir.path().into()))
            .await
            .unwrap();
    assert_eq!(
        std::fs::read_to_string(&saved.saved[0]).unwrap(),
        "hello from the laptop"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copied_files_come_through_and_big_ones_are_refused() {
    let p = pair().await;
    clip_on(&p.a.svc);
    clip_on(&p.b.svc);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let src = tempfile::tempdir().unwrap();
    let f = src.path().join("report.pdf");
    std::fs::write(&f, vec![1u8; 4096]).unwrap();
    p.a.clip.copy(ClipContent::Files(vec![f]));
    until("B sees the files", 5000, || !p.b.svc.offers().is_empty()).await;
    let dest = tempfile::tempdir().unwrap();
    let r =
        p.b.svc
            .fetch(p.b.host.peer, FetchTo::Folder(dest.path().into()))
            .await
            .unwrap();
    assert_eq!(r.saved, vec![dest.path().join("report.pdf")]);
    assert_eq!(std::fs::read(&r.saved[0]).unwrap().len(), 4096);
    // Not allowed on A: refused there, with A's sentence.
    p.a.host.allowed.store(false, Ordering::SeqCst);
    let e =
        p.b.svc
            .fetch(p.b.host.peer, FetchTo::Clipboard)
            .await
            .unwrap_err();
    assert_eq!(e.reason, Refuse::NotAllowed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_announced_while_sharing_what_i_copy_is_off() {
    let p = pair().await;
    clip_on(&p.b.svc);
    p.a.clip.copy(ClipContent::Text("secret".into()));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(p.b.svc.offers().is_empty());
    let e =
        p.b.svc
            .fetch(p.b.host.peer, FetchTo::Clipboard)
            .await
            .unwrap_err();
    assert_eq!(e.reason, Refuse::Gone);
}

// ---------------------------------------------------------------- file drag and Snap

async fn press_back(p: &Pair) {
    for _ in 0..15 {
        if !p.a.source.grabbed() {
            break;
        }
        p.a.source.move_by(-20, 0);
        tokio::time::sleep(Duration::from_millis(18)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_and_pc_repeat_the_same_edge_row_with_either_mouse() {
    use link_input::Os;
    for (side, src, dst) in [
        (Side::Right, Os::Mac, Os::Windows),
        (Side::Left, Os::Windows, Os::Mac),
    ] {
        let screens = Screens::single(3440, 1440);
        let p = pair_on(screens.clone(), screens).await;
        let mut b = p.b.svc.config();
        b.os = dst;
        b.enabled = true;
        p.b.svc.set_config(b);
        let mut a = p.a.svc.config();
        a.enabled = true;
        a.os = src;
        a.layout = vec![(p.a.host.peer, side)];
        p.a.svc.set_config(a);
        until("home connection", 5000, || {
            peer_state(&p.a.svc) == Some(PeerState::Ready)
        })
        .await;
        let (edge, inset, other, sign) = if side == Side::Right {
            (3439, 3423, 16, 1)
        } else {
            (0, 16, 3423, -1)
        };
        for y in [55, 300, 720, 821, 1030, 1101, 1390] {
            tokio::time::sleep(Duration::from_millis(170)).await;
            for (dx, dy) in [(120, 0), (19, 3), (19, 7)] {
                p.a.source.feed(Captured::Move {
                    pos: (edge, y + dy),
                    delta: Some((dx * sign, dy)),
                });
            }
            until("remote entry", 2000, || {
                matches!(p.b.svc.status().mode, Mode::Controlled(_))
            })
            .await;
            assert_eq!(p.b.sink.pointer(), (other, y));
            let hidden = p.a.source.pointer();
            if src == Os::Mac {
                assert_eq!(hidden, (1720, y + 7));
                // Exercise a warp reported by the first real movement after a
                // pause. The receiver's short landing protection is over.
                tokio::time::sleep(Duration::from_millis(95)).await;
                p.a.source.move_by(-1720, 720 - y);
            }
            // An unnumbered edge report was already queued before the grab.
            p.a.source.feed(Captured::Move {
                pos: (edge, y + 7),
                delta: None,
            });
            p.a.source.feed(Captured::Move {
                pos: (hidden.0 + 300 * sign, hidden.1),
                delta: None,
            });
            until("a relative move from the actual pin", 2000, || {
                p.b.sink.pointer() == (other + 300 * sign, y)
            })
            .await;
            tokio::time::sleep(Duration::from_millis(180)).await;
            p.a.source.move_by(-400 * sign, 0);
            until("return impact", 2000, || {
                p.b.sink.pointer() == (3439 - edge, y)
            })
            .await;
            for drift in [3, 2] {
                p.a.source.move_by(-20 * sign, drift);
                tokio::time::sleep(Duration::from_millis(28)).await;
            }
            until("control returned", 2000, || !p.a.source.grabbed()).await;
            assert_eq!(p.a.source.pointer(), (inset, y));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_origin_reversal_stays_on_pc_until_continued_pressure() {
    use link_input::{InputSource, Os};
    let p = pair().await;
    let mut cfg = p.a.svc.config();
    cfg.os = Os::Mac;
    p.a.svc.set_config(cfg);
    let mut cfg = p.b.svc.config();
    cfg.os = Os::Windows;
    p.b.svc.set_config(cfg);
    turn_on(&p);
    until("ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    let waiting = p.a.source.pointer();
    assert_eq!(waiting, (960, 540));
    let before = p.a.svc.pointer().unwrap().crossings;
    assert!(p.a.svc.pointer().unwrap().hidden_by_link);
    assert!(!p.b.svc.pointer().unwrap().hidden_by_link);
    p.a.source.move_by(600, 0);
    until("in PC", 2000, || p.b.sink.pointer().0 >= 610).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    p.a.source.move_by(-300, 0);
    until("back half way", 2000, || p.b.sink.pointer().0 < 400).await;
    assert!(p.a.source.grabbed());
    assert_eq!(p.a.source.pointer(), waiting);
    // Leftward reversals followed by a click in the middle of the PC
    // must not reveal or move the Mac pointer, even after a pause.
    for _ in 0..5 {
        for dx in [140, -45, -85, -10] {
            p.a.source.move_by(dx, 0);
            tokio::time::sleep(Duration::from_millis(12)).await;
            let source = p.a.svc.pointer().unwrap();
            assert!(source.hidden_by_link);
            assert_eq!(source.crossings, before);
            assert_eq!(p.a.source.pointer(), waiting);
            assert!(!p.b.svc.pointer().unwrap().hidden_by_link);
        }
    }
    let left = link_input::proto::Button::Left;
    for down in [true, false] {
        p.a.source.feed(Captured::Button { button: left, down });
    }
    until("click delivered only to the PC", 2000, || {
        p.b.sink.events().contains(&Injected::Button(left, false))
    })
    .await;
    assert!(p.a.sink.events().is_empty());
    assert_eq!(p.a.source.pointer(), waiting);
    // B cannot also claim A while receiving the same mouse.
    for _ in 0..12 {
        p.b.source.move_by(-400, 0);
    }
    p.a.source.move_by(-900, 0);
    until("at wall", 2000, || p.b.sink.pointer().0 == 0).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(p.a.source.grabbed());
    assert!(!p.b.source.grabbed());
    assert_eq!(p.a.source.pointer(), waiting);
    press_back(&p).await;
    until("return", 2000, || !p.a.source.grabbed()).await;
    assert!(!p.a.svc.pointer().unwrap().hidden_by_link);
    assert_eq!(p.a.svc.pointer().unwrap().crossings, before + 1);
    assert_eq!(p.a.source.pointer(), (1903, 540));
    assert!(p.b.source.parked());
    p.b.source.move_by(5, 0);
    assert!(!p.b.source.parked());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drag_back_carries_thumbnail_and_bytes_on_the_same_mouse() {
    let p = ready_pair().await;
    cross(&p).await;
    let src = tempfile::tempdir().unwrap();
    *p.b.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    tokio::time::sleep(Duration::from_millis(220)).await;
    let left = link_input::proto::Button::Left;
    p.a.source.feed(Captured::Button {
        button: left,
        down: true,
    });
    until("button on B", 2000, || {
        p.b.sink.events().contains(&Injected::Button(left, true))
    })
    .await;
    press_back(&p).await;
    until("return drag started", 3000, || p.a.drag.pending().is_some()).await;
    assert!(!p.a.source.grabbed());
    assert!(p.a.drag.pending().unwrap().icon_png.is_some());
    assert!(p.a.drag.press());
    p.a.source.feed(Captured::Button {
        button: left,
        down: false,
    });
    let dest = tempfile::tempdir().unwrap();
    let dir = dest.path().to_owned();
    let drag = p.a.drag.clone();
    let result = tokio::task::spawn_blocking(move || drag.drop_into(&dir))
        .await
        .unwrap();
    assert_eq!(result, Ok((4, 3_000_011)));
    for item in [
        "Holiday/raw/clip.mov",
        "Holiday/raw/empty.bin",
        "Holiday/notes.txt",
        "one.txt",
    ] {
        assert_eq!(
            std::fs::read(src.path().join(item)).unwrap(),
            std::fs::read(dest.path().join(item)).unwrap()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_primary_clicks_arrive_in_order_on_windows_with_no_tab_or_stuck_button() {
    use link_input::Os;
    let p = keyboard_pair(Os::Mac, Os::Windows, false).await;
    let mut expected = Vec::new();
    for (button, held) in [
        (Button::Left, 0),
        (Button::Left, 0),
        (Button::Right, 35),
        (Button::Left, 410),
        (Button::Left, 40),
    ] {
        p.a.source.log.lock().unwrap().hardware_left = Some(button == Button::Left);
        p.a.source.feed(Captured::Button { button, down: true });
        expected.push(Injected::Button(button, true));
        if held > 0 {
            // Hardware polling is only for a website drag. Even a change
            // in that state cannot manufacture a normal mouse-up.
            p.a.source.log.lock().unwrap().hardware_left = Some(false);
            tokio::time::sleep(Duration::from_millis(held)).await;
        }
        p.a.source.feed(Captured::Button {
            button,
            down: false,
        });
        expected.push(Injected::Button(button, false));
    }
    p.a.source.key(Key::A, true);
    p.a.source.key(Key::A, false);
    until("ordered stream drained", 2000, || {
        p.b.sink.events().contains(&Injected::Key(Key::A, false))
    })
    .await;
    let actual: Vec<_> =
        p.b.sink
            .take()
            .into_iter()
            .filter(|ev| matches!(ev, Injected::Button(..)))
            .collect();
    assert_eq!(actual, expected);
    assert!(p.b.drag.website_badge.lock().unwrap().is_none());
    assert!(p.b.drag.opened.lock().unwrap().is_empty());
    assert!(p.a.source.grabbed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_primary_hold_cannot_be_cut_short_by_receiver_motion() {
    use link_input::Os;
    let p = keyboard_pair(Os::Mac, Os::Windows, false).await;
    let button = Button::Left;
    p.a.source.feed(Captured::Button { button, down: true });
    until("primary button down", 2000, || {
        p.b.sink.events().contains(&Injected::Button(button, true))
    })
    .await;
    p.b.source.log.lock().unwrap().local_motion += 3;
    p.a.source.move_by(32, 4);
    tokio::time::sleep(Duration::from_millis(100)).await;
    p.b.source.log.lock().unwrap().local_motion += 3;
    tokio::time::sleep(Duration::from_millis(340)).await;
    assert!(p.a.source.grabbed(), "held click lost its mouse owner");
    assert!(!p.b.sink.events().contains(&Injected::Button(button, false)));
    p.a.source.feed(Captured::Button {
        button,
        down: false,
    });
    until("real button up", 2000, || {
        p.b.sink.events().contains(&Injected::Button(button, false))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(230)).await;
    assert!(p.a.source.grabbed(), "stale motion stole the next click");
    for _ in 0..3 {
        p.b.source.log.lock().unwrap().local_motion += 1;
        tokio::time::sleep(Duration::from_millis(160)).await;
    }
    assert!(p.a.source.grabbed(), "isolated corrections accumulated");
    p.b.source.log.lock().unwrap().local_motion += 4;
    until("fresh Windows movement can take over", 1500, || {
        !p.a.source.grabbed() && p.b.svc.status().mode == Mode::Ready
    })
    .await;
    assert_eq!(
        p.a.svc.pointer().unwrap().crossings,
        p.b.svc.pointer().unwrap().crossings
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_tab_hardware_release_ends_the_badge_on_either_mouse_path() {
    let url = "https://example.org/hotel?place=one#details";
    for returning in [false, true] {
        let p = ready_pair().await;
        if returning {
            cross(&p).await;
            tokio::time::sleep(Duration::from_millis(240)).await;
            *p.b.drag.website.lock().unwrap() = Some(url.into());
            p.a.source.feed(Captured::Button {
                button: link_input::proto::Button::Left,
                down: true,
            });
            until("remote button", 2000, || {
                p.b.sink
                    .events()
                    .contains(&Injected::Button(link_input::proto::Button::Left, true))
            })
            .await;
            p.a.source.log.lock().unwrap().hardware_left = Some(true);
            press_back(&p).await;
        } else {
            p.a.source.log.lock().unwrap().hardware_left = Some(true);
            *p.a.drag.website.lock().unwrap() = Some(url.into());
            p.a.drag.left.store(true, Ordering::SeqCst);
            cross(&p).await;
        }
        let receiver = if returning { &p.a.drag } else { &p.b.drag };
        until("website preview", 2000, || {
            receiver.website_badge.lock().unwrap().is_some()
        })
        .await;
        if !returning {
            p.b.source.log.lock().unwrap().local_motion += 3;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(receiver.website_badge.lock().unwrap().is_some());
        assert!(receiver.opened.lock().unwrap().is_empty());
        // A browser swallowed the regular event. Only the hardware changed.
        p.a.source.log.lock().unwrap().hardware_left = Some(false);
        until("hardware release", 1500, || {
            receiver.opened.lock().unwrap().len() == 1
        })
        .await;
        assert!(receiver.website_badge.lock().unwrap().is_none());
        p.a.source.feed(Captured::Button {
            button: link_input::proto::Button::Left,
            down: false,
        });
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert_eq!(receiver.opened.lock().unwrap().as_slice(), [url]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_tab_never_auto_opens_on_an_unconfirmed_or_cancelled_button() {
    let p = ready_pair().await;
    p.a.source.log.lock().unwrap().hardware_left = Some(false);
    *p.a.drag.website.lock().unwrap() = Some("https://example.org/".into());
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("badge", 2000, || {
        p.b.drag.website_badge.lock().unwrap().is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(p.b.drag.opened.lock().unwrap().is_empty());
    p.a.source.log.lock().unwrap().hardware_left = Some(true);
    tokio::time::sleep(Duration::from_millis(120)).await;
    p.a.source.key(Key::ESCAPE, true);
    p.a.source.key(Key::ESCAPE, false);
    until("cancelled", 1000, || {
        p.b.drag.website_badge.lock().unwrap().is_none()
    })
    .await;
    p.a.source.log.lock().unwrap().hardware_left = Some(false);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(p.b.drag.opened.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_to_windows_hardware_switch_frees_the_edge_without_a_manual_release() {
    let p = ready_pair().await;
    let mut b = p.b.svc.config();
    b.layout = vec![(p.b.host.peer, Side::Left)];
    p.b.svc.set_config(b);
    until("both senders", 5000, || {
        peer_state(&p.b.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    p.a.source.move_by(81, 22);
    p.b.source.move_by(12, 2);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        p.a.source.grabbed(),
        "a warp or injected event cannot take over"
    );
    let warps = p.a.source.log.lock().unwrap().warps.len();
    p.b.source.log.lock().unwrap().local_motion += 3;
    p.b.source.move_by(14, 3);
    until("position one is active", 1500, || {
        !p.a.source.grabbed() && p.b.svc.status().mode == Mode::Ready
    })
    .await;
    assert!(p.a.source.log.lock().unwrap().parked);
    assert_eq!(p.a.source.log.lock().unwrap().warps.len(), warps);
    p.b.source.feed(Captured::Move {
        pos: (0, 400),
        delta: Some((-5, 0)),
    });
    for _ in 0..10 {
        p.b.source.move_by(-8, 0);
    }
    until("Windows can cross back", 2500, || {
        p.b.source.grabbed() && matches!(p.a.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    p.a.source.log.lock().unwrap().local_motion += 3;
    p.a.source.move_by(11, 2);
    until("position three is active again", 1500, || {
        !p.b.source.grabbed() && p.a.svc.status().mode == Mode::Ready
    })
    .await;
    assert!(p.b.source.log.lock().unwrap().parked);
    assert!(!p.a.source.log.lock().unwrap().parked);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_separate_keyboard_follows_only_the_active_saved_mouse_pair() {
    let p = ready_pair().await;
    for pc in [&p.a, &p.b] {
        pc.host.shared_keyboard.store(true, Ordering::SeqCst);
    }
    let mut b = p.b.svc.config();
    b.layout = vec![(p.b.host.peer, Side::Left)];
    p.b.svc.set_config(b);
    until("ready for both directions", 5000, || {
        peer_state(&p.b.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(240)).await;
    press_back(&p).await;
    until("keyboard follows pointer home", 2000, || {
        p.b.source.log.lock().unwrap().desk_keyboard
    })
    .await;
    assert!(!p.b.source.grabbed());
    assert!(p.b.source.log.lock().unwrap().parked);
    // Choosing or changing the microphone must leave the paired keyboard
    // and the physical pointer exactly where the user last placed them.
    p.b.svc.reset_idle_pointer();
    p.a.svc.reset_idle_pointer();
    assert_eq!(p.b.svc.idle_pointer(None), None);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(p.b.source.log.lock().unwrap().desk_keyboard);
    p.b.source.key(Key::A, true);
    p.b.source.key(Key::A, false);
    until("typing at cursor", 2000, || {
        p.a.sink.events().contains(&Injected::Key(Key::A, false))
    })
    .await;
    assert!(
        !p.b.source
            .log
            .lock()
            .unwrap()
            .seen
            .iter()
            .any(|(k, _)| *k == Key::A)
    );
    assert!(p.a.sink.events().contains(&Injected::Key(Key::A, true)));
    p.b.source.key(Key::LEFT_SHIFT, true);
    until("modifier follows too", 2000, || {
        p.a.sink
            .events()
            .contains(&Injected::Key(Key::LEFT_SHIFT, true))
    })
    .await;
    p.b.source.log.lock().unwrap().local_motion += 3;
    p.b.source.move_by(45, 0);
    until("switch returns held keys", 2000, || {
        p.a.sink
            .events()
            .contains(&Injected::Key(Key::LEFT_SHIFT, false))
    })
    .await;
    p.b.source.key(Key::LEFT_SHIFT, false);
    until("inactive cursor hidden", 2000, || {
        p.a.source.log.lock().unwrap().desk_keyboard
    })
    .await;
    p.a.source.key(Key::S, true);
    p.a.source.key(Key::S, false);
    until("other keyboard follows", 2000, || {
        p.b.sink.events().contains(&Injected::Key(Key::S, false))
    })
    .await;
    assert!(!p.b.source.log.lock().unwrap().desk_keyboard);
    p.b.sink.set_blocked(Some(Blocked::Locked));
    p.a.source.key(Key::C, true);
    p.a.source.key(Key::C, false);
    until("locked desktop returns keyboard", 2000, || {
        !p.a.source.log.lock().unwrap().desk_keyboard
    })
    .await;
    assert!(!p.b.sink.events().contains(&Injected::Key(Key::C, true)));
    assert!(!p.a.source.log.lock().unwrap().parked);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_shared_keyboard_does_not_redirect_after_release_or_a_missing_grant() {
    for (a, both) in [(false, false), (true, false), (false, true), (true, true)] {
        let p = ready_pair().await;
        p.a.host.shared_keyboard.store(a, Ordering::SeqCst);
        p.b.host.shared_keyboard.store(both, Ordering::SeqCst);
        let mut b = p.b.svc.config();
        b.layout = vec![(p.b.host.peer, Side::Left)];
        p.b.svc.set_config(b);
        until("paired", 5000, || {
            peer_state(&p.b.svc) == Some(PeerState::Ready)
        })
        .await;
        cross(&p).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        press_back(&p).await;
        until("crossed", 2000, || !p.a.source.grabbed()).await;
        if a && both {
            until("follows", 2000, || {
                p.b.source.log.lock().unwrap().desk_keyboard
            })
            .await;
            p.b.svc.release();
            until("local release", 2000, || {
                !p.b.source.log.lock().unwrap().desk_keyboard
            })
            .await;
        }
        p.b.source.key(Key::A, true);
        p.b.source.key(Key::A, false);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            p.b.source
                .log
                .lock()
                .unwrap()
                .seen
                .contains(&(Key::A, true))
        );
        assert!(!p.a.sink.events().contains(&Injected::Key(Key::A, true)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_secure_app_keeps_only_the_pointer_and_a_real_lock_still_hands_back() {
    let p = ready_pair().await;
    p.b.sink.set_blocked(Some(Blocked::SecureInput));
    cross(&p).await;
    until("controller knows typing is protected", 2000, || {
        p.a.svc
            .status()
            .notice
            .is_some_and(|s| s.contains("Typing is protected"))
    })
    .await;
    p.b.sink.take();
    p.a.source.move_by(41, 8);
    p.a.source.key(Key::A, true);
    p.a.source.key(Key::A, false);
    p.a.source.feed(Captured::Button {
        button: Button::Left,
        down: true,
    });
    p.a.source.feed(Captured::Button {
        button: Button::Left,
        down: false,
    });
    until("ordinary mouse click reached the app", 1500, || {
        p.b.sink
            .events()
            .contains(&Injected::Button(Button::Left, false))
    })
    .await;
    let protected = p.b.sink.take();
    assert!(protected.iter().any(|e| matches!(e, Injected::Move(..))));
    assert!(!protected.iter().any(|e| matches!(e, Injected::Key(..))));
    p.b.sink.set_blocked(None);
    until("normal keys resumed", 1500, || {
        p.a.svc
            .status()
            .notice
            .is_some_and(|s| s.contains("Keyboard and mouse are ready"))
    })
    .await;
    p.a.source.key(Key::C, true);
    p.a.source.key(Key::C, false);
    until("keys delivered once unlocked", 1500, || {
        p.b.sink.events().contains(&Injected::Key(Key::C, false))
    })
    .await;
    p.b.sink.set_blocked(Some(Blocked::Locked));
    until(
        "operating system lock releases the controller",
        2000,
        || !p.a.source.grabbed(),
    )
    .await;
    assert!(p.b.svc.status().mode == Mode::Ready);
    p.b.sink.take();
    p.a.source.move_by(20, 0);
    p.a.source.key(Key::S, true);
    p.a.source.key(Key::S, false);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(p.b.sink.events().is_empty());
    p.b.sink.set_blocked(None);
    tokio::time::sleep(Duration::from_millis(300)).await;
    cross(&p).await;
    assert!(p.a.source.grabbed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn website_waits_for_release_and_escape_cancels() {
    let url = "https://example.org/doc?q=a%20b#position";
    for escape in [true, false] {
        let p = ready_pair().await;
        *p.a.drag.website.lock().unwrap() = Some(url.into());
        p.a.drag.left.store(true, Ordering::SeqCst);
        cross(&p).await;
        until("only the tab host is shown", 2000, || {
            p.b.drag.website_badge.lock().unwrap().as_deref() == Some("example.org")
        })
        .await;
        assert!(p.b.drag.opened.lock().unwrap().is_empty());
        if escape {
            p.a.source.key(Key::ESCAPE, true);
            p.a.source.key(Key::ESCAPE, false);
        }
        p.a.source.feed(Captured::Button {
            button: link_input::proto::Button::Left,
            down: false,
        });
        if escape {
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(p.b.drag.opened.lock().unwrap().is_empty());
        } else {
            until("opened once", 2000, || {
                p.b.drag.opened.lock().unwrap().as_slice() == [url]
            })
            .await;
        }
        assert!(p.b.drag.website_badge.lock().unwrap().is_none());
    }
}

/// Start on A, pick up a browser tab on B with A's mouse, then drop on A.
/// A detached tab is a moving window even when B is being controlled remotely.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_or_windows_mouse_brings_a_tab_back_to_its_default_browser() {
    use link_input::{Os, proto::Button};
    let url = "https://example.org/a%20b?first=1&second=2#mac";
    for (owner, browser, cancel) in [
        (Os::Mac, Os::Windows, false),
        (Os::Windows, Os::Mac, false),
        (Os::Windows, Os::Windows, false),
        (Os::Mac, Os::Windows, true),
    ] {
        let p = pair().await;
        for (end, os) in [(&p.a, owner), (&p.b, browser)] {
            let mut cfg = end.svc.config();
            cfg.os = os;
            end.svc.set_config(cfg);
        }
        turn_on(&p);
        until("tab pair ready", 5000, || {
            peer_state(&p.a.svc) == Some(PeerState::Ready)
        })
        .await;
        cross(&p).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let button = |down| {
            p.a.source.feed(Captured::Button {
                button: Button::Left,
                down,
            })
        };
        button(true);
        until("pressed on other computer", 2000, || {
            p.b.sink
                .events()
                .contains(&Injected::Button(Button::Left, true))
        })
        .await;
        p.b.source.moving.store(true, Ordering::SeqCst);
        *p.b.drag.website.lock().unwrap() = Some(url.into());
        press_back(&p).await;
        until("tab has come back", 2500, || {
            p.a.drag.website_badge.lock().unwrap().as_deref() == Some("example.org")
        })
        .await;
        assert!(!p.a.source.grabbed());
        assert!(p.a.drag.opened.lock().unwrap().is_empty());
        if cancel {
            p.a.source.key(Key::ESCAPE, true);
            p.a.source.key(Key::ESCAPE, false);
        }
        button(false);
        button(false);
        until("preview ended", 1500, || {
            p.a.drag.website_badge.lock().unwrap().is_none()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(90)).await;
        if cancel {
            assert!(p.a.drag.opened.lock().unwrap().is_empty());
        } else {
            assert_eq!(p.a.drag.opened.lock().unwrap().as_slice(), [url]);
        }
        assert!(p.b.drag.opened.lock().unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mac_tab_handoff_cancels_on_return_disconnect_or_permission_loss() {
    use link_input::proto::Button;
    for action in ["back", "disconnect", "permission"] {
        let p = ready_pair().await;
        p.a.drag.left.store(true, Ordering::SeqCst);
        p.a.source.moving.store(true, Ordering::SeqCst);
        *p.a.drag.website.lock().unwrap() = Some("https://example.org/secret?q=hidden".into());
        cross(&p).await;
        until("host preview", 2000, || {
            p.b.drag.website_badge.lock().unwrap().as_deref() == Some("example.org")
        })
        .await;
        p.a.source.moving.store(false, Ordering::SeqCst);
        // A stationary pointer and a heartbeat do not count as a drop.
        tokio::time::sleep(Duration::from_millis(650)).await;
        assert!(p.b.drag.website_badge.lock().unwrap().is_some());
        match action {
            "back" => press_back(&p).await,
            "disconnect" => {
                let mut c = p.a.svc.config();
                c.enabled = false;
                p.a.svc.set_config(c);
            }
            _ => p.b.host.allowed.store(false, Ordering::SeqCst),
        }
        p.a.source.feed(Captured::Button {
            button: Button::Left,
            down: false,
        });
        until("tab cancelled", 2500, || {
            p.b.drag.website_badge.lock().unwrap().is_none()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(p.b.drag.opened.lock().unwrap().is_empty());
        assert!(p.a.drag.opened.lock().unwrap().is_empty());
    }
}

/// Files to drag: a folder with a small, an empty and a 3 MB file, and one file.
fn drag_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let top = dir.join("Holiday");
    std::fs::create_dir_all(top.join("raw")).unwrap();
    std::fs::write(top.join("notes.txt"), b"sunny").unwrap();
    std::fs::write(top.join("raw").join("empty.bin"), b"").unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(top.join("raw").join("clip.mov"), &big).unwrap();
    let one = dir.join("one.txt");
    std::fs::write(&one, b"single").unwrap();
    vec![top, one]
}

async fn ready_pair() -> Pair {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    p
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_being_moved_keeps_the_pointer_here() {
    let p = ready_pair().await;
    p.a.source.moving.store(true, Ordering::SeqCst);
    for _ in 0..8 {
        p.a.source.feed(Captured::Move {
            pos: (1925, 540),
            delta: Some((6, 0)),
        });
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !p.a.source.grabbed(),
        "no crossing while a window moves (Snap)"
    );
    assert!(!matches!(p.b.svc.status().mode, Mode::Controlled(_)));
    // Let go of the window: crossing works again.
    p.a.source.moving.store(false, Ordering::SeqCst);
    cross(&p).await;
    assert!(p.a.source.grabbed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_splitter_drag_stays_local_with_one_catch_per_press() {
    let p = ready_pair().await;
    // Left button held, but no files (selecting text, say): the catcher finds
    // nothing and the gesture must remain local.
    p.a.drag.left.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        for _ in 0..9 {
            p.a.source.feed(Captured::Move {
                pos: (1919, 540),
                delta: Some((10, 0)),
            });
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(!p.a.source.grabbed());
    assert_eq!(p.a.drag.catches.load(Ordering::SeqCst), 1);
    assert_eq!(p.b.drag.starts.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn releasing_before_the_native_press_notification_still_drops_once() {
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join("quick.txt");
    std::fs::write(&path, b"quick").unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(vec![path]);
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("ready to press", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press_before_notification());
    let left = link_input::proto::Button::Left;
    p.a.source.feed(Captured::Button {
        button: left,
        down: false,
    });
    let releases = || {
        p.b.sink
            .events()
            .iter()
            .filter(|e| **e == Injected::Button(left, false))
            .count()
    };
    until("the native press was released", 2000, || releases() == 1).await;
    assert!(p.b.drag.press(), "deliver the delayed notification");
    tokio::time::sleep(Duration::from_millis(330)).await;
    assert_eq!(releases(), 1);
    assert!(!p.b.drag.cancelled());
    let dest = tempfile::tempdir().unwrap();
    let dir = dest.path().to_owned();
    let drag = p.b.drag.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || drag.drop_into(&dir))
            .await
            .unwrap(),
        Ok((1, 5))
    );
    assert_eq!(
        std::fs::read(dest.path().join("quick.txt")).unwrap(),
        b"quick"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dragged_files_copy_through_the_link() {
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    let paths = drag_files(src.path());
    *p.a.drag.next_catch.lock().unwrap() = Some(paths.clone());
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    // B gets the list (names and sizes, never A's paths) and starts its drag.
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    let list = p.b.drag.pending().unwrap();
    let names: Vec<String> = list.items.iter().map(|i| i.path.join("/")).collect();
    assert_eq!(
        names,
        [
            "Holiday",
            "Holiday/notes.txt",
            "Holiday/raw",
            "Holiday/raw/clip.mov",
            "Holiday/raw/empty.bin",
            "one.txt"
        ]
    );
    assert_eq!(list.total_bytes, 3_000_000 + 5 + 6);
    assert!(
        list.icon_png.is_some(),
        "the first item's picture comes along"
    );
    let src_text = src.path().to_string_lossy().to_string();
    assert!(
        !format!("{list:?}").contains(&src_text),
        "no local path travels"
    );
    assert!(p.b.drag.press());
    // Letting go on A drops on B: B's held left button goes up.
    p.a.source.feed(Captured::Button {
        button: link_input::proto::Button::Left,
        down: false,
    });
    until("B let go of the left button", 2000, || {
        p.b.sink
            .events()
            .contains(&Injected::Button(link_input::proto::Button::Left, false))
    })
    .await;
    // The copying program reads every file through the link.
    let dest = tempfile::tempdir().unwrap();
    let d2 = dest.path().to_path_buf();
    let drag = p.b.drag.clone();
    let r = tokio::task::spawn_blocking(move || drag.drop_into(&d2))
        .await
        .unwrap();
    assert_eq!(r, Ok((4, 3_000_011)));
    for rel in [
        "Holiday/notes.txt",
        "Holiday/raw/clip.mov",
        "Holiday/raw/empty.bin",
    ] {
        let a = std::fs::read(src.path().join(rel)).unwrap();
        let b = std::fs::read(dest.path().join(rel)).unwrap();
        assert_eq!(a, b, "{rel}");
    }
    assert_eq!(
        std::fs::read(dest.path().join("one.txt")).unwrap(),
        b"single"
    );
    // A hears how it went.
    until("A says it copied", 3000, || {
        p.a.svc
            .status()
            .notice
            .is_some_and(|n| n.starts_with("Copied 4 files"))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn going_back_across_the_edge_cancels_the_drag() {
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press());
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..40 {
        if !p.a.source.grabbed() {
            break;
        }
        p.a.source.move_by(-30, 0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    until("B's drag cancelled", 2000, || p.b.drag.cancelled()).await;
    // Nothing is left pressed on B.
    until("B let go of the left button", 2000, || {
        p.b.sink
            .events()
            .contains(&Injected::Button(link_input::proto::Button::Left, false))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_changes_mid_drag_leaves_no_partial_copy() {
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    let paths = drag_files(src.path());
    *p.a.drag.next_catch.lock().unwrap() = Some(paths);
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press());
    // The big file shrinks after it was dragged.
    std::fs::write(src.path().join("Holiday/raw/clip.mov"), b"short now").unwrap();
    let dest = tempfile::tempdir().unwrap();
    let d2 = dest.path().to_path_buf();
    let drag = p.b.drag.clone();
    let r = tokio::task::spawn_blocking(move || drag.drop_into(&d2))
        .await
        .unwrap();
    assert!(r.is_err(), "the copy fails: {r:?}");
    assert!(!dest.path().join("Holiday/raw/clip.mov").exists());
    until("A says it didn't copy", 3000, || {
        p.a.svc
            .status()
            .notice
            .is_some_and(|n| n.contains("didn't copy"))
    })
    .await;
}

/// Asks A, as a (hostile) B would, for drag `drag` over the real link: its list, or
/// one file from an offset.
async fn ask_a_for_the_drag(p: &Pair, drag: u64, file: Option<(u32, u64)>) -> DragReply {
    let conn = p.b.host.conn.lock().unwrap().clone().unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(&[StreamKind::Input as u8]).await.unwrap();
    let open = match file {
        None => Open::DragList { drag },
        Some((index, offset)) => Open::DragFile {
            drag,
            index,
            offset,
        },
    };
    link_proto::frame::write_frame(&mut send, &open, link_input::proto::MAX_MSG)
        .await
        .unwrap();
    send.finish().unwrap();
    link_proto::frame::read_frame(&mut recv, link_input::proto::MAX_DRAG_LIST)
        .await
        .unwrap()
}

/// Security review S3 (18 Nov 2026): a drag taken back across the edge with the
/// button still down was never dropped, so what it offered must be gone at once
/// (it used to stay readable for 10 minutes).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drag_taken_back_across_the_edge_is_no_longer_readable() {
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    let drag = p.b.drag.pending().unwrap().drag;
    // While it is held over B, B can read it.
    assert!(matches!(
        ask_a_for_the_drag(&p, drag, None).await,
        DragReply::List(_)
    ));
    // The pointer goes back with the button still down.
    assert!(p.b.drag.press());
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..40 {
        if !p.a.source.grabbed() {
            break;
        }
        p.a.source.move_by(-30, 0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    let t = Instant::now();
    loop {
        match ask_a_for_the_drag(&p, drag, None).await {
            DragReply::Refused { reason, .. } => {
                assert_eq!(reason, Refuse::Gone);
                break;
            }
            other => assert!(
                t.elapsed() < Duration::from_secs(3),
                "still served after the drag was taken back: {other:?}"
            ),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Its files can't be pulled either.
    assert!(matches!(
        ask_a_for_the_drag(&p, drag, Some((1, 0))).await,
        DragReply::Refused {
            reason: Refuse::Gone,
            ..
        }
    ));
}

/// Security review S2 (18 Nov 2026): the computer a drag lands on refuses it over the
/// internet itself, not only the computer it comes from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_receiving_computer_refuses_a_file_drag_over_the_internet_too() {
    let p = ready_pair().await;
    // Only B counts the link as the internet (A, modified or out of date, doesn't).
    p.b.host.internet.store(true, Ordering::SeqCst);
    let src = tempfile::tempdir().unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("A is told it didn't copy", 3000, || {
        p.a.svc
            .status()
            .notice
            .is_some_and(|n| n.contains("didn't copy") && n.contains("internet"))
    })
    .await;
    assert!(p.b.drag.pending().is_none(), "no drag starts on B");
    assert_eq!(p.b.drag.starts.load(Ordering::SeqCst), 0);
}

// ------------------------------------------------------------ over the internet

fn hk(s: &str) -> Hotkey {
    Hotkey::parse(s).unwrap()
}

/// Presses a hotkey on A's keyboard and lets go of it again.
fn press(p: &Pair, h: &str) {
    let h = hk(h);
    let mut mods = Vec::new();
    if h.ctrl {
        mods.push(Key::LEFT_CTRL);
    }
    if h.shift {
        mods.push(Key::LEFT_SHIFT);
    }
    if h.alt {
        mods.push(Key::LEFT_ALT);
    }
    for m in &mods {
        p.a.source.key(*m, true);
    }
    p.a.source.key(h.key, true);
    p.a.source.key(h.key, false);
    for m in mods.iter().rev() {
        p.a.source.key(*m, false);
    }
}

/// Both sides on, A's switch hotkeys set (B = Ctrl+Shift+2, A itself =
/// Ctrl+Shift+1), and the link counted as the internet on both sides.
async fn internet_pair() -> Pair {
    let p = pair().await;
    turn_on(&p);
    let mut ca = p.a.svc.config();
    ca.switch_keys = vec![(p.a.host.peer, hk("Ctrl+Shift+2"))];
    ca.own_switch = Some(hk("Ctrl+Shift+1"));
    p.a.svc.set_config(ca);
    p.a.host.internet.store(true, Ordering::SeqCst);
    p.b.host.internet.store(true, Ordering::SeqCst);
    p.a.svc.set_internet([p.a.host.peer].into_iter().collect());
    p.b.svc.set_internet([p.b.host.peer].into_iter().collect());
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    p
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_the_internet_the_edge_never_crosses_and_the_hotkey_switches() {
    let p = internet_pair().await;
    // The switch hotkey is kept from the app in front.
    until("hotkey swallowed", 2000, || {
        p.a.source.log.lock().unwrap().swallow == vec![hk("Ctrl+Shift+2")]
    })
    .await;
    // Pushing through the shared edge: the pointer stays here, with a notice.
    p.a.source.feed(Captured::Move {
        pos: (1919, 540),
        delta: Some((5, 0)),
    });
    for _ in 0..7 {
        p.a.source.move_by(6, 0);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!p.a.source.grabbed(), "no hand-off over the internet");
    assert!(!matches!(p.b.svc.status().mode, Mode::Controlled(_)));
    let notice = p.a.svc.status().notice.unwrap_or_default();
    assert!(
        notice.contains("internet") && notice.contains("Ctrl+Shift+2"),
        "{notice}"
    );
    // Somewhere in the middle of A's screen, then B's hotkey.
    p.a.source.feed(Captured::Move {
        pos: (800, 400),
        delta: Some((0, 0)),
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    press(&p, "Ctrl+Shift+2");
    until("on B by the hotkey", 3000, || {
        matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    assert!(p.a.source.grabbed());
    assert!(matches!(p.a.svc.status().mode, Mode::Controlling(_)));
    // The hotkey itself never reaches B.
    let digit2 = hk("Ctrl+Shift+2").key;
    assert!(!p.b.sink.events().contains(&Injected::Key(digit2, true)));
    // Typing and moving drive B.
    p.a.source.key(Key::X, true);
    p.a.source.key(Key::X, false);
    until("x typed on B", 2000, || {
        p.b.sink.events().contains(&Injected::Key(Key::X, true))
    })
    .await;
    // Pushing B's pointer hard against B's edge towards A gives nothing back.
    for _ in 0..40 {
        p.a.source.move_by(-80, 0);
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        p.a.source.grabbed(),
        "B's edge doesn't hand back over the internet"
    );
    assert!(matches!(p.b.svc.status().mode, Mode::Controlled(_)));
    // The same hotkey again: back on A, where the pointer was.
    press(&p, "Ctrl+Shift+2");
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    until("B let go", 2000, || {
        !matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    assert_eq!(p.a.source.pointer(), (800, 400));
    assert!(p.b.sink.held_keys().is_empty(), "nothing left held on B");
    // In again, and back with A's own hotkey.
    tokio::time::sleep(Duration::from_millis(100)).await;
    press(&p, "Ctrl+Shift+2");
    until("on B again", 3000, || p.a.source.grabbed()).await;
    press(&p, "Ctrl+Shift+1");
    until("back with A's own hotkey", 3000, || !p.a.source.grabbed()).await;
    // The release hotkey still works too.
    press(&p, "Ctrl+Shift+2");
    until("on B a third time", 3000, || p.a.source.grabbed()).await;
    press(&p, "Ctrl+Alt+Esc");
    until("back with Ctrl+Alt+Esc", 3000, || !p.a.source.grabbed()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_the_internet_copied_text_and_files_come_back_with_the_hotkey() {
    let p = internet_pair().await;
    clip_on(&p.a.svc);
    clip_on(&p.b.svc);
    tokio::time::sleep(Duration::from_millis(400)).await;
    // Text copied here goes over with the hotkey.
    p.a.clip.copy(ClipContent::Text("from the desk".into()));
    until("B sees A's copy", 5000, || !p.b.svc.offers().is_empty()).await;
    press(&p, "Ctrl+Shift+2");
    until("on B", 3000, || p.a.source.grabbed()).await;
    until("B has A's text", 3000, || {
        p.b.clip.content() == Some(ClipContent::Text("from the desk".into()))
    })
    .await;
    // On B, files are copied; coming back brings them onto A's clipboard.
    let src = tempfile::tempdir().unwrap();
    let f = src.path().join("notes.txt");
    std::fs::write(&f, vec![7u8; 2048]).unwrap();
    p.b.clip.copy(ClipContent::Files(vec![f]));
    until("A sees B's files", 5000, || {
        p.a.svc
            .offers()
            .iter()
            .any(|(_, o)| matches!(o.kind, link_input::ClipKind::Files { .. }))
    })
    .await;
    press(&p, "Ctrl+Shift+2");
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    until("the files are on A's clipboard", 5000, || {
        matches!(p.a.clip.content(), Some(ClipContent::Files(_)))
    })
    .await;
    let Some(ClipContent::Files(got)) = p.a.clip.content() else {
        unreachable!()
    };
    assert_eq!(got.len(), 1);
    assert_eq!(
        std::fs::read(&got[0]).unwrap().len(),
        2048,
        "the whole file"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_the_internet_a_file_drag_is_refused_with_an_on_screen_notice() {
    let p = internet_pair().await;
    let src = tempfile::tempdir().unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    p.a.drag.left.store(true, Ordering::SeqCst);
    p.a.source.feed(Captured::Move {
        pos: (1919, 540),
        delta: Some((5, 0)),
    });
    for _ in 0..7 {
        p.a.source.move_by(6, 0);
    }
    until("the refusal pops up", 2000, || {
        p.a.svc.status().alert.is_some()
    })
    .await;
    let (_, text) = p.a.svc.status().alert.unwrap();
    assert!(
        text.contains("Dragging files") && text.contains("internet"),
        "{text}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!p.a.source.grabbed(), "the pointer stays here");
    assert_eq!(
        p.a.drag.catches.load(Ordering::SeqCst),
        0,
        "nothing is caught"
    );
    assert!(p.b.drag.pending().is_none(), "no drag starts on B");
    assert_eq!(p.b.drag.starts.load(Ordering::SeqCst), 0);
}

/// The UAC regression (owner's report, 17 Nov 2026): A's own mouse was on B when
/// an administrator prompt came up on A. Windows sends nothing to the hooks on
/// that secure screen, so A used to keep swallowing its own mouse afterwards.
/// Now the switch gives A its mouse and keyboard back at once, B lets go of
/// every key, keys held on A before the prompt are forgotten (their releases
/// went to the prompt), and crossing works again, prompt after prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_prompt_here_gives_the_mouse_back_and_resyncs() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    for round in 0..3 {
        cross(&p).await;
        assert!(p.a.source.grabbed(), "round {round}: A's mouse is on B");
        // Ctrl goes down on A (and to B); then the prompt comes up on A, and
        // Ctrl's release goes to the prompt, where the hooks never see it.
        p.a.source.key(Key::LEFT_CTRL, true);
        until("Ctrl held on B", 2000, || {
            p.b.sink.held_keys() == vec![Key::LEFT_CTRL]
        })
        .await;
        p.a.source.feed(Captured::Desktop(Desk::Secure));
        until("A has its own mouse back", 2000, || !p.a.source.grabbed()).await;
        // The grab goes a moment before the status says so.
        until("A says it is ready again", 2000, || {
            p.a.svc.status().mode == Mode::Ready
                && p.a
                    .svc
                    .status()
                    .notice
                    .is_some_and(|n| n.contains("prompt"))
        })
        .await;
        let notice = p.a.svc.status().notice.unwrap_or_default();
        assert!(
            notice.contains("administrator prompt"),
            "round {round}: notice {notice:?}"
        );
        until("B let go of Ctrl", 2000, || p.b.sink.held_keys().is_empty()).await;
        until("B no longer controlled", 2000, || {
            p.b.svc.status().mode == Mode::Ready
        })
        .await;
        // The prompt is answered: back on the desktop, nothing is swallowed.
        p.a.source.feed(Captured::Desktop(Desk::Normal));
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(!p.a.source.grabbed(), "round {round}: nothing swallowed");
        assert_eq!(p.a.svc.status().mode, Mode::Ready);
    }
    // Ctrl's lost release is forgotten: Alt+Esc alone is not Ctrl+Alt+Esc, so it
    // doesn't take the mouse back, and it reaches B.
    cross(&p).await;
    p.a.source.key(Key::LEFT_ALT, true);
    p.a.source.key(Key::ESCAPE, true);
    p.a.source.key(Key::ESCAPE, false);
    p.a.source.key(Key::LEFT_ALT, false);
    until("Esc reached B", 2000, || {
        p.b.sink
            .events()
            .contains(&Injected::Key(Key::ESCAPE, false))
    })
    .await;
    assert!(
        p.a.source.grabbed(),
        "a key held before the prompt must not make Alt+Esc the hotkey"
    );
    assert!(p.b.sink.held_keys().is_empty(), "nothing left held on B");
    // And the real hotkey still works.
    p.a.source.key(Key::LEFT_CTRL, true);
    p.a.source.key(Key::LEFT_ALT, true);
    p.a.source.key(Key::ESCAPE, true);
    until("back on A", 2000, || !p.a.source.grabbed()).await;
}

/// A prompt on the controlled computer: control ends and goes back to the
/// computer the mouse belongs to; the key releases Windows threw away while the
/// prompt was up are sent again once the desktop is back, so nothing stays held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_prompt_there_ends_control_and_lets_go_after() {
    let p = pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.a.source.key(Key::LEFT_SHIFT, true);
    until("Shift held on B", 2000, || {
        p.b.sink.held_keys() == vec![Key::LEFT_SHIFT]
    })
    .await;
    // The prompt comes up on B: nothing injected there reaches it.
    p.b.sink.set_desk(Desk::Secure);
    p.b.sink.set_blocked(Some(Blocked::SecureDesktop));
    until("A came back", 3000, || !p.a.source.grabbed()).await;
    let notice = p.a.svc.status().notice.unwrap_or_default();
    assert!(notice.contains("administrator prompt"), "notice {notice:?}");
    assert!(
        p.b.sink
            .dropped()
            .contains(&Injected::Key(Key::LEFT_SHIFT, false)),
        "the release was tried, and lost on the prompt"
    );
    // A's Shift goes up while A is home: B no longer listens.
    p.a.source.key(Key::LEFT_SHIFT, false);
    // The prompt is answered: the release is sent again.
    p.b.sink.set_blocked(None);
    p.b.sink.set_desk(Desk::Normal);
    until("Shift let go on B", 2000, || {
        p.b.sink.held_keys().is_empty()
    })
    .await;
    // And control works again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    cross(&p).await;
    p.a.source.key(Key::A, true);
    p.a.source.key(Key::A, false);
    until("A typed on B", 2000, || {
        p.b.sink.events().contains(&Injected::Key(Key::A, false))
    })
    .await;
}

// ------------------------------------------------- the full-screen view (0.5.3)

use link_input::{Monitor, Rect, ShortcutModel, ViewBy, proto::Button};

fn mon(x: i32, y: i32, w: i32, h: i32) -> Monitor {
    Monitor {
        rect: Rect::new(x, y, w, h),
        scale: 1.0,
    }
}

/// A desk with two monitors: the main one at (0, 0) and one to its right.
fn two_screens() -> Screens {
    Screens {
        monitors: vec![mon(0, 0, 2560, 1440), mon(2560, 0, 1920, 1080)],
    }
}

/// Three monitors: one left of the main one (negative x), the main one, one right.
fn three_screens() -> Screens {
    Screens {
        monitors: vec![
            mon(-1920, 0, 1920, 1080),
            mon(0, 0, 2560, 1440),
            mon(2560, 200, 1920, 1080),
        ],
    }
}

/// Both on, at home (not the internet), B to the right of A, and A's switch
/// hotkey for B the 0.5.3 default for the first other PC: Alt+Shift+1. No own
/// hotkey (the default since 0.5.3).
async fn home_view_pair(sa: Screens, sb: Screens) -> Pair {
    let p = pair_on(sa, sb).await;
    turn_on(&p);
    let mut ca = p.a.svc.config();
    ca.switch_keys = vec![(p.a.host.peer, hk("Alt+Shift+1"))];
    ca.own_switch = None;
    p.a.svc.set_config(ca);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    until("Alt+Shift+1 kept from the app in front", 2000, || {
        p.a.source.log.lock().unwrap().swallow == vec![hk("Alt+Shift+1")]
    })
    .await;
    p
}

/// A's pointer is here (as the hook reports it).
async fn point(p: &Pair, x: i32, y: i32) {
    p.a.source.feed(Captured::Move {
        pos: (x, y),
        delta: Some((0, 0)),
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// What B's own Windows reads from the keys injected there.
fn shortcuts_on(sink: &RecordingSink) -> ShortcutModel {
    let mut m = ShortcutModel::default();
    for e in sink.events() {
        if let Injected::Key(k, d) = e {
            m.key(k, d);
        }
    }
    m
}

fn held_buttons(sink: &RecordingSink) -> Vec<Button> {
    let mut held = Vec::new();
    for e in sink.events() {
        match e {
            Injected::Button(b, true) if !held.contains(&b) => held.push(b),
            Injected::Button(b, false) => held.retain(|x| *x != b),
            _ => {}
        }
    }
    held
}

fn a_system(p: &Pair) -> (u32, u32, u32) {
    let l = p.a.source.log.lock().unwrap();
    (
        l.system.language_switches,
        l.system.layout_switches,
        l.system.menus,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_home_the_hotkey_opens_the_view_and_the_same_hotkey_closes_it() {
    let p = home_view_pair(Screens::single(1920, 1080), two_screens()).await;
    let (a_id, b_id) = (p.b.host.peer, p.a.host.peer);
    point(&p, 800, 400).await;
    press(&p, "Alt+Shift+1");
    until("on B by the hotkey, at home", 3000, || {
        matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    assert!(p.a.source.grabbed());
    let v = p.a.svc.status().view.expect("A shows B full screen");
    assert_eq!(v.peer, b_id);
    assert_eq!(
        (v.monitor_index, v.monitor.rect),
        (0, Rect::new(0, 0, 1920, 1080))
    );
    assert_eq!(v.by, ViewBy::Hotkey);
    assert!(v.full, "B understands the view message");
    assert_eq!(v.remote_monitors, 2);
    until("B knows it is shown in A's view", 2000, || {
        p.b.svc.status().viewed_by == Some(a_id)
    })
    .await;
    // B's pointer starts in the middle of its main monitor (the one shown).
    until(
        "B's pointer in the middle of its main monitor",
        2000,
        || p.b.sink.pointer() == (1280, 720),
    )
    .await;
    // The digit never reached B, nor the app in front on A.
    let one = hk("Alt+Shift+1").key;
    assert!(!p.b.sink.events().contains(&Injected::Key(one, true)));
    assert!(!p.a.source.log.lock().unwrap().seen.contains(&(one, true)));
    // A's Windows didn't switch the input language or open a menu.
    assert_eq!(a_system(&p), (0, 0, 0), "Alt+Shift went unnoticed on A");
    // B's pointer stays on the monitor shown: pushed far right, it stops at its
    // edge instead of going onto the second monitor nobody sees.
    for _ in 0..40 {
        p.a.source.move_by(80, 0);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(p.b.sink.pointer().0 <= 2559, "{:?}", p.b.sink.pointer());
    // Pushed hard against B's edge towards A: nothing comes back (it's a view).
    for _ in 0..60 {
        p.a.source.move_by(-80, 0);
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(p.a.source.grabbed(), "a view's edge gives nothing back");
    assert!(p.b.sink.pointer().0 >= 0);
    // Typing goes to B.
    p.a.source.key(Key::X, true);
    p.a.source.key(Key::X, false);
    until("x typed on B", 2000, || {
        p.b.sink.events().contains(&Injected::Key(Key::X, true))
    })
    .await;
    // The same hotkey again: back on A, where the pointer was.
    press(&p, "Alt+Shift+1");
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    until("B let go", 2000, || {
        !matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    assert_eq!(p.a.source.pointer(), (800, 400));
    assert_eq!(p.a.svc.status().view, None);
    until("B no longer shown", 2000, || {
        p.b.svc.status().viewed_by.is_none()
    })
    .await;
    assert!(p.b.sink.held_keys().is_empty(), "nothing left held on B");
    // On B, Alt and Shift went down (typed there) and the mask key came after
    // them, so B's Windows didn't switch its language or open a menu either.
    assert!(p.b.sink.events().contains(&Injected::Key(Key::MASK, true)));
    let b = shortcuts_on(&p.b.sink);
    assert_eq!((b.language_switches, b.layout_switches, b.menus), (0, 0, 0));
    assert_eq!(a_system(&p), (0, 0, 0));
    // Edge crossing still works at home, and it opens no view.
    tokio::time::sleep(Duration::from_millis(200)).await;
    cross(&p).await;
    assert!(p.a.source.grabbed(), "edge crossing works at home");
    assert_eq!(p.a.svc.status().view, None, "crossing the edge is no view");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_view_covers_the_monitor_under_the_pointer_and_the_others_stay_here() {
    let p = home_view_pair(three_screens(), Screens::single(1920, 1080)).await;
    for (at, index, rect) in [
        ((-500, 300), 0, Rect::new(-1920, 0, 1920, 1080)),
        ((3000, 900), 2, Rect::new(2560, 200, 1920, 1080)),
        ((100, 100), 1, Rect::new(0, 0, 2560, 1440)),
    ] {
        point(&p, at.0, at.1).await;
        press(&p, "Alt+Shift+1");
        until("in the view", 3000, || p.a.source.grabbed()).await;
        let v = p.a.svc.status().view.expect("a view");
        assert_eq!(
            (v.monitor_index, v.monitor.rect),
            (index, rect),
            "pointer at {at:?}"
        );
        // This PC's pointer waits where it was, on that monitor (hidden by the
        // view); the other monitors keep showing this PC.
        let pin = p.a.source.log.lock().unwrap().grab.as_ref().unwrap().pin;
        assert_eq!(pin, at);
        press(&p, "Alt+Shift+1");
        until("back", 3000, || !p.a.source.grabbed()).await;
        assert_eq!(p.a.source.pointer(), at);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(a_system(&p), (0, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_the_internet_the_alt_shift_hotkey_opens_the_same_view() {
    let p = internet_pair().await;
    let mut ca = p.a.svc.config();
    ca.switch_keys = vec![(p.a.host.peer, hk("Alt+Shift+1"))];
    ca.own_switch = None;
    p.a.svc.set_config(ca);
    until("Alt+Shift+1 kept back", 2000, || {
        p.a.source.log.lock().unwrap().swallow == vec![hk("Alt+Shift+1")]
    })
    .await;
    point(&p, 300, 300).await;
    press(&p, "Alt+Shift+1");
    until("on B over the internet", 3000, || {
        matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    let v = p.a.svc.status().view.expect("a view over the internet too");
    assert_eq!(v.peer, p.a.host.peer);
    until("B shown", 2000, || p.b.svc.status().viewed_by.is_some()).await;
    press(&p, "Alt+Shift+1");
    until("back", 3000, || !p.a.source.grabbed()).await;
    assert_eq!(p.a.svc.status().view, None);
    assert_eq!(a_system(&p), (0, 0, 0));
    let b = shortcuts_on(&p.b.sink);
    assert_eq!((b.language_switches, b.menus), (0, 0));
}

struct Trio {
    p: Pair,
    c: Side_,
    _ec: Endpoint,
}

/// A linked to B (right of it) and to C (not placed next to it); all on, at
/// home. A's hotkeys: Alt+Shift+1 for B, Alt+Shift+2 for C.
async fn trio() -> Trio {
    let p = pair().await;
    let ec = endpoint().await;
    let c = make(
        "Den",
        p._eps.0.id(),
        Arc::default(),
        p._dir.path().join("c"),
    );
    let ec2 = ec.clone();
    let accept = tokio::spawn(async move { ec2.accept().await.unwrap().await.unwrap() });
    let ac = p._eps.0.connect(addr_of(&ec), ALPN).await.unwrap();
    let cc = accept.await.unwrap();
    p.a.host.extra.lock().unwrap().push((ec.id(), ac.clone()));
    *c.host.conn.lock().unwrap() = Some(cc.clone());
    serve(ac, p.a.svc.clone());
    serve(cc, c.svc.clone());
    turn_on(&p);
    let mut cc_cfg = c.svc.config();
    cc_cfg.enabled = true;
    c.svc.set_config(cc_cfg);
    let mut ca = p.a.svc.config();
    ca.switch_keys = vec![
        (p.a.host.peer, hk("Alt+Shift+1")),
        (ec.id(), hk("Alt+Shift+2")),
    ];
    ca.own_switch = None;
    p.a.svc.set_config(ca);
    let c_id = ec.id();
    until("B and C ready", 5000, || {
        let st = p.a.svc.status();
        [p.a.host.peer, c_id].iter().all(|id| {
            st.peers
                .iter()
                .any(|(k, s)| k == id && *s == PeerState::Ready)
        })
    })
    .await;
    until("both hotkeys kept back", 2000, || {
        p.a.source.log.lock().unwrap().swallow.len() == 2
    })
    .await;
    Trio { p, c, _ec: ec }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_pc_has_its_own_hotkey_and_another_one_switches_straight_across() {
    let t = trio().await;
    let p = &t.p;
    let c_id = t._ec.id();
    point(p, 640, 360).await;
    press(p, "Alt+Shift+1");
    until("on B", 3000, || {
        matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    p.a.source.key(Key::A, true);
    until("A held down on B", 2000, || {
        p.b.sink.held_keys() == vec![Key::A]
    })
    .await;
    // C's hotkey while on B: straight to C, and B lets go of everything.
    press(p, "Alt+Shift+2");
    until("on C", 3000, || {
        matches!(t.c.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    until("B let go", 2000, || {
        !matches!(p.b.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    assert!(p.b.sink.held_keys().is_empty(), "the A key went up on B");
    assert!(p.a.source.grabbed(), "still in a view");
    assert_eq!(p.a.svc.status().view.map(|v| v.peer), Some(c_id));
    assert_eq!(p.a.svc.status().mode, Mode::Controlling(c_id));
    p.a.source.key(Key::A, false);
    // C, not placed next to A, still works by its hotkey; typing goes there.
    p.a.source.key(Key::X, true);
    p.a.source.key(Key::X, false);
    until("x typed on C", 2000, || {
        t.c.sink.events().contains(&Injected::Key(Key::X, true))
    })
    .await;
    assert!(!p.b.sink.events().contains(&Injected::Key(Key::X, true)));
    // Back from C with C's own hotkey, where the pointer was before B.
    press(p, "Alt+Shift+2");
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    assert_eq!(p.a.source.pointer(), (640, 360));
    assert_eq!(p.a.svc.status().view, None);
    until("C let go", 2000, || {
        !matches!(t.c.svc.status().mode, Mode::Controlled(_))
    })
    .await;
    assert!(t.c.sink.held_keys().is_empty());
    for sink in [&p.b.sink, &t.c.sink] {
        let m = shortcuts_on(sink);
        assert_eq!((m.language_switches, m.menus), (0, 0));
    }
    assert_eq!(a_system(p), (0, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn altgr_is_untouched_by_the_alt_shift_hotkeys_and_ctrl_alt_esc_still_releases() {
    let p = home_view_pair(Screens::single(1920, 1080), Screens::single(1920, 1080)).await;
    let one = hk("Alt+Shift+1").key;
    let altgr = |shift: bool, down_up: &dyn Fn()| {
        p.a.source.key(Key::ALTGR_CTRL, true);
        p.a.source.key(Key::RIGHT_ALT, true);
        if shift {
            p.a.source.key(Key::LEFT_SHIFT, true);
        }
        down_up();
        if shift {
            p.a.source.key(Key::LEFT_SHIFT, false);
        }
        p.a.source.key(Key::RIGHT_ALT, false);
        p.a.source.key(Key::ALTGR_CTRL, false);
    };
    let digit = || {
        p.a.source.key(one, true);
        p.a.source.key(one, false);
    };
    // Here: AltGr+1 and AltGr+Shift+1 are typing, not the hotkey.
    altgr(false, &digit);
    altgr(true, &digit);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!p.a.source.grabbed(), "AltGr never opens the view");
    let seen = p.a.source.log.lock().unwrap().seen.clone();
    assert_eq!(
        seen.iter().filter(|e| **e == (one, true)).count(),
        2,
        "both reached the app in front"
    );
    // In the view: AltGr+1 travels as right Alt + 1, AltGr's made-up Ctrl stays.
    press(&p, "Alt+Shift+1");
    until("in the view", 3000, || p.a.source.grabbed()).await;
    altgr(false, &digit);
    until("AltGr+1 typed on B", 2000, || {
        let e = p.b.sink.events();
        e.contains(&Injected::Key(Key::RIGHT_ALT, true)) && e.contains(&Injected::Key(one, true))
    })
    .await;
    assert!(p.a.source.grabbed(), "AltGr+1 doesn't close the view");
    assert!(
        !p.b.sink
            .events()
            .contains(&Injected::Key(Key::ALTGR_CTRL, true))
    );
    // Ctrl+Alt+Esc (the release hotkey) still brings everything back.
    press(&p, "Ctrl+Alt+Esc");
    until("back with Ctrl+Alt+Esc", 3000, || !p.a.source.grabbed()).await;
    assert_eq!(p.a.svc.status().view, None);
    until("B let go", 2000, || p.b.sink.held_keys().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_view_lets_go_of_every_held_key_and_button() {
    let p = home_view_pair(Screens::single(1920, 1080), Screens::single(1920, 1080)).await;
    press(&p, "Alt+Shift+1");
    until("in the view", 3000, || p.a.source.grabbed()).await;
    // Held on B: Shift, X and the left button.
    p.a.source.key(Key::LEFT_SHIFT, true);
    p.a.source.key(Key::X, true);
    p.a.source.feed(Captured::Button {
        button: Button::Left,
        down: true,
    });
    until("held on B", 2000, || {
        p.b.sink.held_keys().len() == 2 && held_buttons(&p.b.sink) == vec![Button::Left]
    })
    .await;
    // Closed by the hotkey (Shift and X still down here): all of it goes up on B.
    p.a.source.key(Key::LEFT_ALT, true);
    p.a.source.key(hk("Alt+Shift+1").key, true);
    until("back", 3000, || !p.a.source.grabbed()).await;
    until("everything let go on B", 2000, || {
        p.b.sink.held_keys().is_empty() && held_buttons(&p.b.sink).is_empty()
    })
    .await;
    for k in [
        hk("Alt+Shift+1").key,
        Key::LEFT_ALT,
        Key::X,
        Key::LEFT_SHIFT,
    ] {
        p.a.source.key(k, false);
    }
    p.a.source.feed(Captured::Button {
        button: Button::Left,
        down: false,
    });
    // And closed through the API (Evani.App's way): the same.
    tokio::time::sleep(Duration::from_millis(100)).await;
    p.a.svc.open_view(p.a.host.peer, None).await.unwrap();
    until("in the view again", 3000, || p.a.source.grabbed()).await;
    p.a.source.key(Key::C, true);
    p.a.source.feed(Captured::Button {
        button: Button::Right,
        down: true,
    });
    until("held on B again", 2000, || {
        p.b.sink.held_keys() == vec![Key::C] && held_buttons(&p.b.sink) == vec![Button::Right]
    })
    .await;
    p.a.svc.close_view().await.unwrap();
    assert!(!p.a.source.grabbed());
    until("let go on B again", 2000, || {
        p.b.sink.held_keys().is_empty() && held_buttons(&p.b.sink).is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_api_opens_the_view_on_a_chosen_monitor_and_says_why_it_cant() {
    let p = home_view_pair(two_screens(), Screens::single(1920, 1080)).await;
    point(&p, 100, 100).await;
    // Monitor 2 here (index 1), asked for by Evani.App.
    p.a.svc.open_view(p.a.host.peer, Some(1)).await.unwrap();
    let v = p.a.svc.status().view.expect("a view");
    assert_eq!((v.monitor_index, v.by), (1, ViewBy::Api));
    assert_eq!(v.monitor.rect, Rect::new(2560, 0, 1920, 1080));
    let pin = p.a.source.log.lock().unwrap().grab.as_ref().unwrap().pin;
    assert_eq!(
        pin,
        (3520, 540),
        "the pointer waits in that monitor's middle"
    );
    // Asked again for the same: nothing changes.
    p.a.svc.open_view(p.a.host.peer, Some(1)).await.unwrap();
    assert!(p.a.source.grabbed());
    // The same PC's hotkey still closes it.
    press(&p, "Alt+Shift+1");
    until("back", 3000, || !p.a.source.grabbed()).await;
    assert_eq!(p.a.source.pointer(), (3520, 540));
    // A monitor that isn't there, a PC that isn't paired, sharing off: refused,
    // in plain words.
    let e = p.a.svc.open_view(p.a.host.peer, Some(5)).await.unwrap_err();
    assert!(e.contains("monitor"), "{e}");
    let stranger = p._eps.0.id();
    let e = p.a.svc.open_view(stranger, None).await.unwrap_err();
    assert!(e.contains("isn't ready"), "{e}");
    let mut ca = p.a.svc.config();
    ca.enabled = false;
    p.a.svc.set_config(ca);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let e = p.a.svc.open_view(p.a.host.peer, None).await.unwrap_err();
    assert!(e.contains("off"), "{e}");
    // Closing with no view open is fine.
    p.a.svc.close_view().await.unwrap();
}

// ---------------------------------------------------------------- the shared clipboard

/// The owner's report (19 November 2026): "copy from one computer and then paste it
/// in another" did nothing. Copy on A, move the pointer straight over to B, paste.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_made_just_before_crossing_can_be_pasted_on_the_other_pc() {
    let p = ready_pair().await;
    clip_on(&p.a.svc);
    clip_on(&p.b.svc);
    tokio::time::sleep(Duration::from_millis(400)).await; // first look
    let text = ClipContent::Text("copied on the laptop a moment ago".into());
    p.a.clip.copy(text.clone());
    cross(&p).await;
    until("B's clipboard holds what A copied", 3000, || {
        p.b.clip.content() == Some(text.clone())
    })
    .await;
}

/// The same the other way: something copied on B while A's mouse and keyboard are
/// on it, then the pointer goes straight back to A.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_made_on_the_pc_in_use_comes_back_with_the_pointer() {
    let p = ready_pair().await;
    clip_on(&p.a.svc);
    clip_on(&p.b.svc);
    tokio::time::sleep(Duration::from_millis(400)).await; // first look
    cross(&p).await;
    // The edge just crossed rests for a moment before it gives the pointer back.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let text = ClipContent::Text("copied on the desk PC while using it".into());
    p.b.clip.copy(text.clone());
    for _ in 0..40 {
        if !p.a.source.grabbed() {
            break;
        }
        p.a.source.move_by(-30, 0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    until("back on A", 3000, || !p.a.source.grabbed()).await;
    until("A's clipboard holds what was copied on B", 3000, || {
        p.a.clip.content() == Some(text.clone())
    })
    .await;
}

/// Text copied with its formatting arrives with it (HTML and RTF beside the text).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn formatted_text_arrives_with_its_formatting() {
    let p = pair().await;
    clip_on(&p.a.svc);
    clip_on(&p.b.svc);
    tokio::time::sleep(Duration::from_millis(400)).await; // first look
    let rich = ClipContent::Rich {
        text: "bold and plain".into(),
        html: Some("<html><body><b>bold</b> and plain</body></html>".into()),
        rtf: Some(br"{\rtf1\ansi {\b bold} and plain}".to_vec()),
    };
    p.a.clip.copy(rich.clone());
    until("B's clipboard holds the formatted text", 3000, || {
        p.b.clip.content() == Some(rich.clone())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(p.a.svc.offers().is_empty(), "no echo");
}

/// A pair whose clipboards tell of a copy at once (a listener, like Windows) and
/// take copied files as a promise, with "Share what I copy" on.
async fn promise_pair() -> Pair {
    let p = pair().await;
    for s in [&p.a, &p.b] {
        s.clip.listens.store(true, Ordering::SeqCst);
        s.clip.takes_promises.store(true, Ordering::SeqCst);
        clip_on(&s.svc);
    }
    tokio::time::sleep(Duration::from_millis(300)).await; // first look
    p
}

/// Asks A, as B would, for the files of A's copy `offer`: the list, or one file.
async fn ask_a_for_the_copy(p: &Pair, offer: u64, file: Option<(u32, u64)>) -> DragReply {
    let conn = p.b.host.conn.lock().unwrap().clone().unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(&[StreamKind::Input as u8]).await.unwrap();
    let open = match file {
        None => Open::ClipList { offer },
        Some((index, offset)) => Open::ClipFile {
            offer,
            index,
            offset,
        },
    };
    link_proto::frame::write_frame(&mut send, &open, link_input::proto::MAX_MSG)
        .await
        .unwrap();
    send.finish().unwrap();
    link_proto::frame::read_frame(&mut recv, link_input::proto::MAX_DRAG_LIST)
        .await
        .unwrap()
}

/// The owner's report (19 November 2026), for files: copied on A, they can be pasted
/// on B at once, with no crossing and no question. Only names and sizes travel
/// until something is pasted; then each file is read through the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copied_files_are_promised_at_once_and_read_as_they_are_pasted() {
    let p = promise_pair().await;
    let src = tempfile::tempdir().unwrap();
    let paths = drag_files(src.path());
    let copied = Instant::now();
    p.a.clip.copy(ClipContent::Files(paths));
    until("B's clipboard promises A's files", 3000, || {
        p.b.clip.promised().is_some()
    })
    .await;
    assert!(
        copied.elapsed() < Duration::from_secs(1),
        "within a second of the copy ({:?})",
        copied.elapsed()
    );
    let promise = p.b.clip.promised().unwrap();
    let names: Vec<String> = promise
        .list
        .items
        .iter()
        .map(|i| i.path.join("/"))
        .collect();
    assert_eq!(
        names,
        [
            "Holiday",
            "Holiday/notes.txt",
            "Holiday/raw",
            "Holiday/raw/clip.mov",
            "Holiday/raw/empty.bin",
            "one.txt"
        ]
    );
    assert_eq!(promise.list.total_bytes, 3_000_011);
    let src_text = src.path().to_string_lossy().to_string();
    assert!(
        !format!("{:?}", promise.list).contains(&src_text),
        "no local path travels"
    );
    assert!(
        p.b.clip.writes.lock().unwrap().is_empty(),
        "nothing was brought to B before the paste"
    );
    // Paste on B: every file is read through the link, whole.
    let dest = tempfile::tempdir().unwrap();
    let (clip, d2) = (p.b.clip.clone(), dest.path().to_path_buf());
    let r = tokio::task::spawn_blocking(move || clip.paste_promise_into(&d2))
        .await
        .unwrap();
    assert_eq!(r, Ok((4, 3_000_011)));
    for rel in [
        "Holiday/notes.txt",
        "Holiday/raw/clip.mov",
        "Holiday/raw/empty.bin",
        "one.txt",
    ] {
        let a = std::fs::read(src.path().join(rel)).unwrap();
        let b = std::fs::read(dest.path().join(rel)).unwrap();
        assert_eq!(a, b, "{rel}");
    }
    // What B holds is its own: never offered back to A.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(p.a.svc.offers().is_empty(), "no echo");
    // Only that copy is served, and only while A allows B and shares what it copies.
    let offer = p.a.svc.own_offer().unwrap().id;
    assert!(matches!(
        ask_a_for_the_copy(&p, offer, None).await,
        DragReply::List(_)
    ));
    assert!(matches!(
        ask_a_for_the_copy(&p, offer + 1, None).await,
        DragReply::Refused {
            reason: Refuse::Gone,
            ..
        }
    ));
    assert!(matches!(
        ask_a_for_the_copy(&p, offer, Some((99, 0))).await,
        DragReply::Refused {
            reason: Refuse::Failed,
            ..
        }
    ));
    p.a.host.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        ask_a_for_the_copy(&p, offer, Some((1, 0))).await,
        DragReply::Refused {
            reason: Refuse::NotAllowed,
            ..
        }
    ));
    p.a.host.allowed.store(true, Ordering::SeqCst);
    let mut off = p.a.svc.config();
    off.clipboard = false;
    p.a.svc.set_config(off);
    assert!(matches!(
        ask_a_for_the_copy(&p, offer, None).await,
        DragReply::Refused { .. }
    ));
}

/// Drag follow-up 1, for a paste: the link drops while a copied file is being
/// pasted. The read ends at once (not after its 30 second limit), it is said on
/// screen, and the same promise works again when the link is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_lost_mid_paste_ends_the_read_at_once_and_says_so() {
    use link_input::drag::{READ_HARD, READ_IDLE};
    let p = promise_pair().await;
    let src = tempfile::tempdir().unwrap();
    let big = src.path().join("film.mov");
    let bytes: Vec<u8> = (0..8_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&big, &bytes).unwrap();
    p.a.clip.copy(ClipContent::Files(vec![big]));
    until("B's clipboard promises the file", 3000, || {
        p.b.clip.promised().is_some()
    })
    .await;
    let promise = p.b.clip.promised().unwrap();
    // A program starts pasting: the first bytes arrive, the rest waits to be read.
    let pipe = (promise.open)(0, 0);
    let first = pipe.clone();
    let n = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 64 * 1024];
        first.read(&mut buf, Duration::from_secs(5))
    })
    .await
    .unwrap()
    .unwrap();
    assert!(n > 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let peer_a = p.b.host.peer;
    let dropped = Instant::now();
    p.b.svc.on_link(peer_a, false);
    let rest = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 16 * 1024 * 1024];
        pipe.read_full(&mut buf, READ_IDLE, READ_HARD)
    })
    .await
    .unwrap();
    assert!(rest.is_err(), "the read fails: {rest:?}");
    assert!(
        dropped.elapsed() < Duration::from_secs(2),
        "at once, not after the read's time limit ({:?})",
        dropped.elapsed()
    );
    until("it is said on screen", 2000, || {
        p.b.svc
            .status()
            .alert
            .is_some_and(|(_, t)| t.contains("dropped") && t.contains("pasted"))
    })
    .await;
    // The link is back: the promise still on the clipboard pastes the whole file.
    p.b.svc.on_link(peer_a, true);
    let dest = tempfile::tempdir().unwrap();
    let (clip, d2) = (p.b.clip.clone(), dest.path().to_path_buf());
    let r = tokio::task::spawn_blocking(move || clip.paste_promise_into(&d2))
        .await
        .unwrap();
    assert_eq!(r, Ok((1, 8_000_000)));
    assert_eq!(std::fs::read(dest.path().join("film.mov")).unwrap(), bytes);
}

/// [`promise_pair`] with the shared keyboard and mouse on, and files copied on A
/// that B's clipboard already promises. Returns the folder the files are in.
async fn promised_and_ready() -> (Pair, tempfile::TempDir) {
    let p = promise_pair().await;
    turn_on(&p);
    until("B ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    let src = tempfile::tempdir().unwrap();
    p.a.clip.copy(ClipContent::Files(drag_files(src.path())));
    until("B's clipboard promises A's files", 3000, || {
        p.b.clip.promised().is_some()
    })
    .await;
    (p, src)
}

/// The folders of files brought to B (one per copy), as they are on its disk now.
fn staged_on(b: &Side_) -> Vec<PathBuf> {
    std::fs::read_dir(&b.host.staging)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n != "copied" && n != "dragged")
                })
                .collect()
        })
        .unwrap_or_default()
}

/// For the programs that take nothing but files on this disk: once the pointer
/// has crossed, the files promised on B's clipboard are also brought to B whole,
/// in the background, and then stand on its clipboard as files of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn promised_files_are_also_brought_over_once_the_pointer_crosses() {
    let (p, src) = promised_and_ready().await;
    // Until the crossing only the names and sizes are on B.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(p.b.clip.writes.lock().unwrap().is_empty());
    assert!(staged_on(&p.b).is_empty());
    cross(&p).await;
    until(
        "the files stand on B's clipboard as its own files",
        5000,
        || matches!(p.b.clip.content(), Some(ClipContent::Files(_))),
    )
    .await;
    let Some(ClipContent::Files(tops)) = p.b.clip.content() else {
        unreachable!()
    };
    let names: Vec<String> = tops
        .iter()
        .map(|t| t.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["Holiday", "one.txt"]);
    for rel in ["notes.txt", "raw/clip.mov", "raw/empty.bin"] {
        let a = std::fs::read(src.path().join("Holiday").join(rel)).unwrap();
        assert_eq!(std::fs::read(tops[0].join(rel)).unwrap(), a, "{rel}");
    }
    assert_eq!(std::fs::read(&tops[1]).unwrap(), b"single");
    assert!(
        tops.iter().all(|t| t.starts_with(&p.b.host.staging)),
        "on B's own disk"
    );
    assert!(p.b.clip.promised().is_none(), "they replace the promise");
    // Once, and what B holds is still its own: never offered back to A.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(p.b.clip.writes.lock().unwrap().len(), 1);
    assert!(p.a.svc.offers().is_empty(), "no echo");
}

/// A paste from the promise is never pulled away from under the program that is
/// pasting: once one has begun, the clipboard keeps the promise, whether the
/// paste began before the pointer crossed or while the files were on their way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paste_that_has_begun_keeps_the_promise_on_the_clipboard() {
    // Begun before the crossing: nothing is brought over at all.
    let (p, _src) = promised_and_ready().await;
    let promise = p.b.clip.promised().unwrap();
    promise.used.store(true, Ordering::SeqCst);
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(p.b.clip.promised().is_some(), "the promise stays");
    assert!(p.b.clip.writes.lock().unwrap().is_empty());
    assert!(staged_on(&p.b).is_empty(), "nothing was brought over");

    // Begun while the files were on their way: they are thrown away again.
    let (p, _src) = promised_and_ready().await;
    p.b.host.slow_files.store(700, Ordering::SeqCst);
    let promise = p.b.clip.promised().unwrap();
    cross(&p).await;
    until("the files are on their way to B", 3000, || {
        !p.b.host.dests.lock().unwrap().is_empty()
    })
    .await;
    promise.used.store(true, Ordering::SeqCst);
    until("what was brought over is removed again", 5000, || {
        p.b.host.shelf.lock().unwrap().is_empty() && staged_on(&p.b).is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(p.b.clip.promised().is_some(), "the promise stays");
    assert!(p.b.clip.writes.lock().unwrap().is_empty());
}

/// Files are brought over in the background only while the drive keeps room to
/// spare; without it the promise alone serves the paste.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn promised_files_are_not_brought_over_onto_a_nearly_full_drive() {
    let (p, src) = promised_and_ready().await;
    p.b.host.free.store(200 * 1024 * 1024, Ordering::SeqCst);
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(p.b.clip.writes.lock().unwrap().is_empty());
    assert!(staged_on(&p.b).is_empty(), "nothing was brought over");
    // The promise still pastes every file.
    let dest = tempfile::tempdir().unwrap();
    let (clip, d2) = (p.b.clip.clone(), dest.path().to_path_buf());
    let r = tokio::task::spawn_blocking(move || clip.paste_promise_into(&d2))
        .await
        .unwrap();
    assert_eq!(r, Ok((4, 3_000_011)));
    assert_eq!(
        std::fs::read(dest.path().join("Holiday/raw/clip.mov")).unwrap(),
        std::fs::read(src.path().join("Holiday/raw/clip.mov")).unwrap()
    );
}

/// The owner's rule: a drag let go where nothing takes files goes to the Downloads
/// folder of the computer it was let go on, under names that are free there, and
/// both computers say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drag_let_go_on_nothing_goes_to_downloads() {
    use link_input::proto::DragOutcome;
    let p = ready_pair().await;
    let downloads = tempfile::tempdir().unwrap();
    std::fs::write(downloads.path().join("one.txt"), b"already here").unwrap();
    *p.b.host.downloads.lock().unwrap() = Some(downloads.path().to_path_buf());
    let src = tempfile::tempdir().unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press());
    let drag = p.b.drag.clone();
    let outcome = tokio::task::spawn_blocking(move || drag.drop_nowhere())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        DragOutcome::Downloads {
            files: 4,
            bytes: 3_000_011
        }
    );
    // What was there stays; the dragged file of the same name got a free one.
    let read = |rel: &str| std::fs::read(downloads.path().join(rel)).unwrap();
    assert_eq!(read("one.txt"), b"already here");
    assert_eq!(read("one (2).txt"), b"single");
    assert_eq!(read("Holiday/notes.txt"), b"sunny");
    assert_eq!(read("Holiday/raw/clip.mov").len(), 3_000_000);
    until("B says where the files went", 3000, || {
        p.b.svc
            .status()
            .alert
            .is_some_and(|(_, t)| t.contains("Downloads"))
    })
    .await;
    until("A says where the files went", 3000, || {
        p.a.svc
            .status()
            .notice
            .is_some_and(|n| n.contains("Downloads"))
    })
    .await;
}

/// Drag follow-up 1: the link drops while dragged files are being copied. The
/// read ends at once, not after its 30 second limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_lost_mid_drag_copy_ends_the_read_at_once() {
    use link_input::drag::{DropEvent, READ_HARD, READ_IDLE};
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    let big = src.path().join("film.mov");
    std::fs::write(&big, vec![7u8; 8_000_000]).unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(vec![big]);
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press());
    // Dropped: the copying program reads the first bytes, the rest waits.
    let s = p.b.drag.take_drop().unwrap();
    s.token.set_dropped();
    (s.events)(DropEvent::Dropped);
    let pipe = (s.open)(0, 0);
    let first = pipe.clone();
    let n = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 64 * 1024];
        first.read(&mut buf, Duration::from_secs(5))
    })
    .await
    .unwrap()
    .unwrap();
    assert!(n > 0);
    let dropped = Instant::now();
    p.b.svc.on_link(p.b.host.peer, false);
    let rest = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 16 * 1024 * 1024];
        pipe.read_full(&mut buf, READ_IDLE, READ_HARD)
    })
    .await
    .unwrap();
    assert!(rest.is_err(), "the read fails: {rest:?}");
    assert!(
        dropped.elapsed() < Duration::from_secs(2),
        "at once ({:?})",
        dropped.elapsed()
    );
    assert!(s.token.cancelled(), "the whole copy is called off");
}

/// The link really goes while dragged files are being copied: the control the
/// drag came with is over before the copy ends. How the copy ended is still said
/// on screen, on the computer the files were going to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drag_copy_cut_short_after_control_ended_is_still_said_on_screen() {
    use link_input::drag::{DropEvent, READ_HARD, READ_IDLE};
    use link_input::proto::DragOutcome;
    let p = ready_pair().await;
    let src = tempfile::tempdir().unwrap();
    let big = src.path().join("film.mov");
    std::fs::write(&big, vec![7u8; 8_000_000]).unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(vec![big]);
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("drag started on B", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press());
    let s = p.b.drag.take_drop().unwrap();
    s.token.set_dropped();
    (s.events)(DropEvent::Dropped);
    let pipe = (s.open)(0, 0);
    let first = pipe.clone();
    let n = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 64 * 1024];
        first.read(&mut buf, Duration::from_secs(5))
    })
    .await
    .unwrap()
    .unwrap();
    assert!(n > 0);
    // The connection itself closes, and B's control session ends with it.
    let conn = p.b.host.conn.lock().unwrap().take().unwrap();
    conn.close(0u32.into(), b"gone");
    until("A's control of B is over", 5000, || {
        p.b.svc
            .status()
            .notice
            .is_some_and(|n| n.contains("The link to Laptop ended"))
    })
    .await;
    p.b.svc.on_link(p.b.host.peer, false);
    let rest = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 16 * 1024 * 1024];
        pipe.read_full(&mut buf, READ_IDLE, READ_HARD)
    })
    .await
    .unwrap();
    assert!(rest.is_err(), "the read fails: {rest:?}");
    assert!(p.b.svc.status().alert.is_none(), "nothing said yet");
    // The session is gone for good before the copying program gives up.
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.token.set_done();
    (s.events)(DropEvent::Ended(DragOutcome::Failed(
        "the link to Laptop stopped.".into(),
    )));
    until("B says the files didn't arrive", 2000, || {
        p.b.svc
            .status()
            .alert
            .is_some_and(|(_, t)| t.contains("didn't copy to Desk") && t.contains("stopped"))
    })
    .await;
}

/// Something that can't be carried is said (the "why it didn't come over" line),
/// and the next copy that goes through clears it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_cant_be_carried_says_why() {
    let p = promise_pair().await;
    p.a.clip
        .copy_unknown("That kind of copy stays on this computer.");
    until("A says why", 3000, || {
        p.a.svc.status().clip_why.as_deref() == Some("That kind of copy stays on this computer.")
    })
    .await;
    assert!(p.b.svc.offers().is_empty());
    p.a.clip.copy(ClipContent::Text("plain again".into()));
    until("the line is cleared", 3000, || {
        p.a.svc.status().clip_why.is_none()
    })
    .await;
    // A linked paired PC that isn't allowed: its reason is the line.
    p.a.host.allowed.store(false, Ordering::SeqCst);
    p.a.clip.copy(ClipContent::Text("not for B".into()));
    until("A says B isn't allowed", 3000, || {
        p.a.svc
            .status()
            .clip_why
            .is_some_and(|w| w.contains("hasn't allowed"))
    })
    .await;
}

// Region selection is a local OS shortcut, separate from clipboard transfer,
// screen viewing and Codex. Both participants have synthetic keyboards.
async fn keyboard_pair(from: link_input::Os, to: link_input::Os, swap: bool) -> Pair {
    let p = pair().await;
    for (side, os) in [(&p.b, to), (&p.a, from)] {
        let mut cfg = side.svc.config();
        cfg.os = os;
        cfg.swap_ctrl_cmd = swap;
        side.svc.set_config(cfg);
    }
    turn_on(&p);
    until("ready for shortcuts", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    cross(&p).await;
    p.b.sink.take();
    p
}

async fn chord_events(p: &Pair, keys: &[Key], repeats: usize) -> Vec<(Key, bool)> {
    for &k in keys {
        p.a.source.key(k, true);
    }
    for _ in 0..repeats {
        p.a.source.key(*keys.last().unwrap(), true);
    }
    for &k in keys.iter().rev() {
        p.a.source.key(k, false);
    }
    // A following ordinary character is a barrier on the ordered stream.
    p.a.source.key(Key::A, true);
    p.a.source.key(Key::A, false);
    until("all shortcut events arrived", 3000, || {
        p.b.sink.events().contains(&Injected::Key(Key::A, false))
    })
    .await;
    assert!(p.b.sink.held_keys().is_empty());
    let mut keys: Vec<_> =
        p.b.sink
            .take()
            .into_iter()
            .filter_map(|ev| match ev {
                Injected::Key(k, down) => Some((k, down)),
                _ => None,
            })
            .collect();
    assert_eq!(keys.pop(), Some((Key::A, false)));
    assert_eq!(keys.pop(), Some((Key::A, true)));
    keys
}

fn down_and_up(keys: &[Key]) -> Vec<(Key, bool)> {
    keys.iter()
        .map(|k| (*k, true))
        .chain(keys.iter().rev().map(|k| (*k, false)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn region_selector_from_windows_is_local_to_the_mac_and_fires_once() {
    use link_input::Os;
    let p = keyboard_pair(Os::Windows, Os::Mac, true).await;
    assert_eq!(
        chord_events(&p, &[Key::PRINT_SCREEN], 3).await,
        down_and_up(&[Key::LEFT_CTRL, Key::LEFT_META, Key::LEFT_SHIFT, Key::FOUR])
    );
    assert_eq!(
        chord_events(&p, &[Key::LEFT_META, Key::LEFT_SHIFT, Key::S], 4).await,
        down_and_up(&[Key::LEFT_CTRL, Key::LEFT_SHIFT, Key::LEFT_META, Key::FOUR])
    );
    assert_eq!(
        chord_events(&p, &[Key::RIGHT_SHIFT, Key::RIGHT_META, Key::S], 0).await,
        down_and_up(&[Key::RIGHT_SHIFT, Key::RIGHT_CTRL, Key::LEFT_META, Key::FOUR])
    );
    for key in [Key::C, Key::V, Key::X] {
        assert_eq!(
            chord_events(&p, &[Key::LEFT_CTRL, key], 0).await,
            down_and_up(&[Key::LEFT_META, key])
        );
    }
    // Save As, escape, keyboard-only region capture and extra modifiers still work.
    for key in [Key::S, Key::FOUR] {
        assert_eq!(
            chord_events(&p, &[Key::LEFT_CTRL, Key::LEFT_SHIFT, key], 0).await,
            down_and_up(&[Key::LEFT_META, Key::LEFT_SHIFT, key])
        );
    }
    assert_eq!(
        chord_events(&p, &[Key::ESCAPE], 0).await,
        down_and_up(&[Key::ESCAPE])
    );
    assert_eq!(
        chord_events(
            &p,
            &[Key::LEFT_META, Key::LEFT_SHIFT, Key::LEFT_ALT, Key::S],
            0
        )
        .await,
        down_and_up(&[Key::LEFT_CTRL, Key::LEFT_SHIFT, Key::LEFT_ALT, Key::S])
    );
    assert!(!p.a.svc.config().clipboard && !p.b.svc.config().clipboard);
    assert!(p.a.clip.content().is_none() && p.b.clip.content().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn region_selector_respects_key_swap_and_same_os_shortcuts() {
    use link_input::Os;
    let p = keyboard_pair(Os::Windows, Os::Mac, false).await;
    let win_s = [Key::LEFT_META, Key::LEFT_SHIFT, Key::S];
    let ctrl_s = [Key::LEFT_CTRL, Key::LEFT_SHIFT, Key::S];
    assert_eq!(
        chord_events(&p, &win_s, 1).await,
        down_and_up(&[Key::LEFT_META, Key::LEFT_SHIFT, Key::LEFT_CTRL, Key::FOUR])
    );
    assert_eq!(chord_events(&p, &ctrl_s, 0).await, down_and_up(&ctrl_s));
    for os in [Os::Mac, Os::Windows] {
        let p = keyboard_pair(os, os, true).await;
        assert_eq!(chord_events(&p, &ctrl_s, 0).await, down_and_up(&ctrl_s));
        assert_eq!(chord_events(&p, &win_s, 0).await, down_and_up(&win_s));
        assert_eq!(
            chord_events(&p, &[Key::PRINT_SCREEN], 0).await,
            down_and_up(&[Key::PRINT_SCREEN])
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn region_selector_uses_the_senders_ctrl_setting_and_leaves_save_as_alone() {
    use link_input::Os;
    for swap in [true, false] {
        let p = keyboard_pair(Os::Windows, Os::Mac, swap).await;
        let mut cfg = p.b.svc.config();
        cfg.swap_ctrl_cmd = !swap;
        p.b.svc.set_config(cfg);
        let win = if swap { Key::LEFT_CTRL } else { Key::LEFT_META };
        let ctrl = if swap { Key::LEFT_META } else { Key::LEFT_CTRL };
        assert_eq!(
            chord_events(&p, &[Key::LEFT_CTRL, Key::LEFT_SHIFT, Key::S], 1).await,
            vec![
                (ctrl, true),
                (Key::LEFT_SHIFT, true),
                (Key::S, true),
                (Key::S, true),
                (Key::S, false),
                (Key::LEFT_SHIFT, false),
                (ctrl, false)
            ]
        );
        assert_eq!(
            chord_events(&p, &[Key::LEFT_META, Key::LEFT_SHIFT, Key::S], 1).await,
            down_and_up(&[win, Key::LEFT_SHIFT, ctrl, Key::FOUR])
        );
        // A release can arrive after all modifiers and a late auto-repeat.
        for key in [Key::LEFT_META, Key::LEFT_SHIFT, Key::S] {
            p.a.source.key(key, true);
        }
        p.a.source.key(Key::LEFT_META, false);
        p.a.source.key(Key::LEFT_SHIFT, false);
        p.a.source.key(Key::S, true);
        p.a.source.key(Key::S, false);
        let events = chord_events(&p, &[Key::S], 0).await;
        assert_eq!(
            events.iter().filter(|e| **e == (Key::FOUR, true)).count(),
            1
        );
        assert_eq!(events.iter().filter(|e| **e == (Key::S, true)).count(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn region_selector_cannot_open_on_a_locked_mac() {
    use link_input::Os;
    for keys in [
        &[Key::PRINT_SCREEN][..],
        &[Key::LEFT_META, Key::LEFT_SHIFT, Key::S],
    ] {
        let p = keyboard_pair(Os::Windows, Os::Mac, true).await;
        p.b.sink.set_blocked(Some(link_input::Blocked::Locked));
        for &k in keys {
            p.a.source.key(k, true);
        }
        for &k in keys.iter().rev() {
            p.a.source.key(k, false);
        }
        until("locked Mac returned control", 3000, || {
            !p.a.source.grabbed()
        })
        .await;
        assert!(
            !p.b.sink
                .events()
                .iter()
                .any(|e| matches!(e, Injected::Key(_, true)))
        );
        assert!(p.b.sink.held_keys().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observing_both_pointers_requires_screen_and_input_but_does_not_grant_control() {
    let p = ready_pair().await;
    let peer = p.a.host.peer;
    assert!(p.a.svc.peer_pointer(peer).await.is_none());
    p.b.host.screen_grant.store(true, Ordering::SeqCst);
    cross(&p).await;
    let here = p.a.svc.pointer().unwrap();
    let there = p.a.svc.peer_pointer(peer).await.unwrap();
    assert!(here.hidden_by_link);
    assert!(!there.hidden_by_link);
    assert_eq!(here.crossings, there.crossings);
    assert!(p.b.svc.codex_status().is_none());
    tokio::time::sleep(Duration::from_millis(210)).await;
    press_back(&p).await;
    let there = p.a.svc.peer_pointer(peer).await.unwrap();
    assert_eq!(there.crossings, 2);
    assert!(there.hidden_by_link);
    assert!(!p.a.svc.pointer().unwrap().hidden_by_link);
    assert_eq!(p.b.svc.idle_pointer(None), Some(p.b.host.peer));
    p.b.host.allowed.store(false, Ordering::SeqCst);
    assert!(p.a.svc.peer_pointer(peer).await.is_none());
    p.b.host.allowed.store(true, Ordering::SeqCst);
    p.b.sink.set_blocked(Some(Blocked::Locked));
    assert!(p.a.svc.peer_pointer(peer).await.is_none());
}

// The PC holds the real button. A Mac receiver has no native button press
// to release. Exercise the transfer engine with that exact arrangement.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn mac_preview_awaits_remote_release_and_delivers_the_full_file() {
    let p = ready_pair().await;
    p.b.drag.direct.store(true, Ordering::SeqCst);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("photo.png");
    let bytes: Vec<_> = (0..38646).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file, &bytes).unwrap();
    *p.a.drag.next_catch.lock().unwrap() = Some(vec![file]);
    p.a.drag.left.store(true, Ordering::SeqCst);
    cross(&p).await;
    until("Mac receives offer", 3000, || p.b.drag.pending().is_some()).await;
    assert!(p.b.drag.press());
    let preview = p.b.drag.take_drop().unwrap();
    assert!(preview.list.icon_png.is_some());
    let x0 = p.b.sink.pointer().0;
    for _ in 0..10 {
        p.a.source.move_by(30, 0);
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert!(preview.token.dragging() && !preview.token.dropped() && !preview.token.cancelled());
    assert_eq!(p.b.svc.pointer().unwrap().file_previews, 1);
    p.a.source.move_by(12, 21);
    p.a.source.feed(Captured::Button {
        button: link_input::proto::Button::Left,
        down: false,
    });
    let token = preview.token.clone();
    let point = tokio::task::spawn_blocking(move || token.wait_release(Duration::from_secs(3)))
        .await
        .unwrap();
    assert_eq!(point, Some((x0 + 312, 561)));
    assert!(
        !p.b.sink
            .events()
            .iter()
            .any(|e| matches!(e, Injected::Button(..)))
    );
    let file = (preview.open)(0, 0);
    let out = tokio::task::spawn_blocking(move || {
        let mut result = vec![0u8; 38646];
        let count = file
            .read_full(&mut result, Duration::from_secs(3), Duration::from_secs(5))
            .unwrap();
        assert_eq!(count, result.len());
        result
    })
    .await
    .unwrap();
    assert_eq!(out, bytes);
    preview.token.set_done();
    (preview.events)(link_input::drag::DropEvent::Ended(
        link_input::proto::DragOutcome::Copied {
            files: 1,
            bytes: out.len() as u64,
        },
    ));
    assert_eq!(p.b.svc.pointer().unwrap().completed_drops, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn mac_file_release_during_preview_setup_copies_once_from_either_mouse() {
    use link_input::{
        drag::DropEvent,
        proto::{Button, DragOutcome},
    };
    for physical_on_mac in [false, true] {
        let p = ready_pair().await;
        let src = tempfile::tempdir().unwrap();
        let file = src.path().join("Thumbnail.png");
        let bytes: Vec<_> = (0..142875).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file, &bytes).unwrap();
        let mac = if physical_on_mac { &p.a } else { &p.b };
        mac.drag.direct.store(true, Ordering::SeqCst);
        let button = Button::Left;
        if physical_on_mac {
            cross(&p).await;
            *p.b.drag.next_catch.lock().unwrap() = Some(vec![file]);
            tokio::time::sleep(Duration::from_millis(220)).await;
            p.a.source.feed(Captured::Button { button, down: true });
            until("remote down", 2000, || {
                p.b.sink.events().contains(&Injected::Button(button, true))
            })
            .await;
            press_back(&p).await;
        } else {
            *p.a.drag.next_catch.lock().unwrap() = Some(vec![file]);
            p.a.drag.left.store(true, Ordering::SeqCst);
            cross(&p).await;
        }
        until("file recognised", 3000, || mac.drag.pending().is_some()).await;
        let preview = mac.drag.take_drop().unwrap();
        let landing = if physical_on_mac {
            link_input::InputSink::warp(&mac.sink, 1255, 901);
            (1255, 901)
        } else {
            let (x, y) = mac.sink.pointer();
            p.a.source.move_by(176, 65);
            (x + 176, y + 65)
        };
        p.a.source.feed(Captured::Button {
            button,
            down: false,
        });
        // The worker has the offer, but its first image has not appeared.
        until("real button-up is retained", 2000, || {
            preview.token.dropped()
        })
        .await;
        assert!(!preview.token.cancelled());
        preview.token.set_dragging();
        (preview.events)(DropEvent::Pressed);
        assert_eq!(preview.token.wait_release(Duration::ZERO), Some(landing));
        (preview.events)(DropEvent::Dropped);
        let pipe = (preview.open)(0, 0);
        let len = bytes.len();
        let received = tokio::task::spawn_blocking(move || {
            let mut out = vec![0; len];
            assert_eq!(
                pipe.read_full(&mut out, Duration::from_secs(3), Duration::from_secs(6))
                    .unwrap(),
                len
            );
            out
        })
        .await
        .unwrap();
        assert_eq!(received, bytes);
        preview.token.set_done();
        (preview.events)(DropEvent::Ended(DragOutcome::Copied {
            files: 1,
            bytes: len as u64,
        }));
        assert_eq!(mac.svc.pointer().unwrap().completed_drops, 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn mac_preview_accepts_a_return_with_the_mouse_physically_on_the_mac() {
    let p = ready_pair().await;
    p.a.drag.direct.store(true, Ordering::SeqCst);
    cross(&p).await;
    let src = tempfile::tempdir().unwrap();
    *p.b.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
    tokio::time::sleep(Duration::from_millis(220)).await;
    let button = link_input::proto::Button::Left;
    p.a.source.feed(Captured::Button { button, down: true });
    until("press on PC", 2000, || {
        p.b.sink.events().contains(&Injected::Button(button, true))
    })
    .await;
    press_back(&p).await;
    until("Mac shows the return preview", 3000, || {
        p.a.drag.pending().is_some()
    })
    .await;
    assert!(p.a.drag.press());
    let preview = p.a.drag.take_drop().unwrap();
    link_input::InputSink::warp(&p.a.sink, 900, 570);
    p.a.source.feed(Captured::Button {
        button,
        down: false,
    });
    let token = preview.token.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || token.wait_release(Duration::from_secs(3)))
            .await
            .unwrap(),
        Some((900, 570))
    );
    preview.token.set_done();
    (preview.events)(link_input::drag::DropEvent::Ended(
        link_input::proto::DragOutcome::NotTaken,
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn mac_preview_never_commits_on_escape_crossing_back_or_disconnect() {
    for case in 0..3 {
        let p = ready_pair().await;
        p.b.drag.direct.store(true, Ordering::SeqCst);
        let src = tempfile::tempdir().unwrap();
        *p.a.drag.next_catch.lock().unwrap() = Some(drag_files(src.path()));
        p.a.drag.left.store(true, Ordering::SeqCst);
        cross(&p).await;
        until("received preview", 3000, || p.b.drag.pending().is_some()).await;
        assert!(p.b.drag.press());
        let preview = p.b.drag.take_drop().unwrap();
        tokio::time::sleep(Duration::from_millis(210)).await;
        match case {
            0 => {
                p.a.source.key(Key::ESCAPE, true);
                p.a.source.key(Key::ESCAPE, false);
            }
            1 => press_back(&p).await,
            _ => p.b.svc.on_link(p.b.host.peer, false),
        }
        until("cancelled", 2000, || preview.token.cancelled()).await;
        p.a.source.feed(Captured::Button {
            button: link_input::proto::Button::Left,
            down: false,
        });
        assert_eq!(preview.token.wait_release(Duration::ZERO), None);
        assert!(!preview.token.dropped());
        assert!(
            !p.b.sink
                .events()
                .iter()
                .any(|e| matches!(e, Injected::Button(..)))
        );
        assert_eq!(p.b.svc.pointer().unwrap().completed_drops, 0);
    }
}
