//! Plan 1.1 robustness checks of BUILD-PLAN M2 (and M3 check 13, M4 check 9's
//! core half) with real link sessions on 127.0.0.1, in this process:
//!
//! * M2 check 10: a peer that sends only stream data (no keep-alive) keeps the
//!   link ready; total silence moves the other side to "reconnecting".
//! * M2 check 11: a peer that connects and stalls is closed at the handshake
//!   limit with `handshake_timeout`; a handshake that finishes in time succeeds.
//! * M2 check 12: `next_attempt_at` and `attempt` are published while not linked
//!   and cleared on success; never more than 4 dials in flight across all peers.
//! * M2 check 13: a fresh lookup on every attempt (a fake discovery gives a dead
//!   address first, the live one next); the log names the address kind and the
//!   adapter; a remembered address that keeps failing is dropped.
//! * M2 check 14 / M4 check 9 (core half): one `unknown_peer` per key per
//!   10 minutes.
//! * M2 check 15: binding fails 3 times after a "network change": the node waits
//!   about 1, 2 and 5 s, says "Waiting for the network", then links.
//! * M3 check 13: our own key on the other end is refused with `same_identity`.
//!
//! Timings are shortened (the logic is the same as with the product's numbers;
//! the schedule itself is checked with a fake clock in `link_core::retry`).
//! Introductions are off, nothing leaves this PC, every folder is temporary.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use iroh::{
    EndpointId, SecretKey,
    endpoint::{RecvStream, SendStream, presets},
};
use link_core::{
    connlog::ConnLog,
    diag::link as spike,
    handshake::LinkState,
    intro::Introductions,
    node::{Node, NodeConfig, NodeEvent, StreamHandler, Timing},
    premium::AccountChecks,
    refusal::RefusalCode,
    retry::{Phase, RetryPlan},
};
use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now};
use link_proto::StreamKind;
use link_trust::paired::PairedDevice;

fn test_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("robustness")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn key(tag: &str) -> SecretKey {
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

fn timing() -> Timing {
    Timing {
        keepalive: Duration::from_millis(500),
        silence: Duration::from_secs(3),
        direct_wait: Duration::from_secs(5),
        connect_timeout: Duration::from_secs(2),
        hello_timeout: Duration::from_secs(10),
        retry: RetryPlan {
            phases: vec![Phase {
                every: Duration::from_secs(1),
                lasts: Duration::from_secs(30),
            }],
            cap: Duration::from_secs(3),
            jitter: 0.0,
            slow_skips: 1,
        },
        handshake_limit: Duration::from_secs(4),
        liveness_check: Duration::from_millis(200),
        mute_keepalive: false,
        test_hello_delay: Duration::ZERO,
    }
}

fn config(name: &str, dir: &Path, t: Timing) -> NodeConfig {
    let mut cfg = NodeConfig::new(dir.to_path_buf(), name);
    cfg.bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.portmap = false;
    cfg.introductions = Introductions::Off;
    cfg.timing = t;
    cfg
}

fn ent() -> Arc<AccountChecks> {
    let claim = preview_premium_claim(unix_now()).unwrap();
    Arc::new(AccountChecks::new(
        PREVIEW_ACCOUNT,
        Arc::new(RwLock::new(Some(claim))),
    ))
}

fn prepare(n: &Node, secret: &SecretKey) {
    let now = unix_now();
    let proof = preview_account_proof(*secret.public().as_bytes(), now).unwrap();
    let claim = preview_premium_claim(now).unwrap();
    n.update_local(|l| {
        l.account_proof = Some(proof);
        l.premium_claim = Some(claim);
    });
}

async fn node_with(name: &str, secret: &SecretKey, dir: &Path, t: Timing) -> Node {
    let n = Node::start(config(name, dir, t), secret.clone(), &[], ent())
        .await
        .unwrap();
    prepare(&n, secret);
    n
}

async fn addr_of(ep: &iroh::Endpoint) -> SocketAddr {
    *spike::local_addr(ep, false, Duration::from_secs(5))
        .await
        .ip_addrs()
        .next()
        .expect("a loopback address")
}

async fn wait_for(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

fn state(n: &Node, k: &EndpointId) -> Option<LinkState> {
    n.peer(k).map(|s| s.state)
}

/// Reads and drops whatever arrives on a stream (stands in for a transfer).
struct Sink(Arc<AtomicU64>);

impl Sink {
    fn drain(&self, mut recv: RecvStream) {
        let n = self.0.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(Some(k)) = recv.read(&mut buf).await {
                n.fetch_add(k as u64, Ordering::SeqCst);
            }
        });
    }
}

impl StreamHandler for Sink {
    fn on_bi(&self, _: EndpointId, _: StreamKind, _: SendStream, recv: RecvStream) {
        self.drain(recv);
    }
    fn on_uni(&self, _: EndpointId, _: StreamKind, recv: RecvStream) {
        self.drain(recv);
    }
}

/// Two nodes, paired, A knowing B's address. Returns (a, b, ka, kb).
async fn pair(
    tag: &str,
    ta: Timing,
    tb: Timing,
) -> (Node, Node, EndpointId, EndpointId, SecretKey, SecretKey) {
    let root = test_dir(tag);
    let (sa, sb) = (key(&format!("{tag}-a")), key(&format!("{tag}-b")));
    let (ka, kb) = (sa.public(), sb.public());
    let (da, db) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let a = node_with("A", &sa, &da, ta).await;
    let b = node_with("B", &sb, &db, tb).await;
    let ab = addr_of(b.endpoint()).await;
    a.remembered().remember(&kb.to_string(), ab);
    b.add_peer(&device(&ka, "A"));
    a.add_peer(&device(&kb, "B"));
    (a, b, ka, kb, sa, sb)
}

/// M2 check 10: A sends no keep-alive and answers none, only transfer data on a
/// one-way stream. B (silence limit 3 s) keeps the link ready for 8 s; A keeps
/// its own view ready from B's keep-alives. Once A stops sending, B notices at
/// about 3 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_check10_stream_data_alone_keeps_the_link_and_silence_is_noticed() {
    let mut muted = timing();
    muted.mute_keepalive = true;
    let (a, b, ka, kb, _, _) = pair("check10", muted, timing()).await;
    let got = Arc::new(AtomicU64::new(0));
    b.set_stream_handler(Arc::new(Sink(got.clone())));
    assert!(
        wait_for(Duration::from_secs(20), || state(&a, &kb)
            == Some(LinkState::Ready)
            && state(&b, &ka) == Some(LinkState::Ready))
        .await,
        "both ready"
    );
    let conn = a.connection(&kb).expect("A's connection");
    let mut s = conn.open_uni().await.unwrap();
    s.write_all(&[StreamKind::TransferChunks as u8])
        .await
        .unwrap();
    let start = Instant::now();
    let mut dropped_at = None;
    while start.elapsed() < Duration::from_secs(8) {
        s.write_all(&[7u8; 4096]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        if state(&b, &ka) != Some(LinkState::Ready) {
            dropped_at = Some(start.elapsed());
            break;
        }
    }
    assert!(
        dropped_at.is_none(),
        "B dropped the link at {dropped_at:?} during data"
    );
    assert!(got.load(Ordering::SeqCst) > 100_000, "B received the data");
    assert_eq!(
        state(&a, &kb),
        Some(LinkState::Ready),
        "A's own view is unchanged"
    );
    // Now A goes completely quiet: B must notice in about 3 s (plus one check).
    let quiet = Instant::now();
    assert!(
        wait_for(Duration::from_secs(10), || state(&b, &ka)
            != Some(LinkState::Ready))
        .await,
        "B notices the silence"
    );
    let at = quiet.elapsed();
    assert!(
        at >= Duration::from_millis(2500) && at <= Duration::from_millis(4500),
        "noticed after {at:?}"
    );
    drop(s);
    tokio::join!(a.shutdown(), b.shutdown());
}

/// M2 check 11: B waits longer than A's handshake limit before its `Hello`: A
/// closes with `handshake_timeout` and its sentence, and no ready session is left
/// on either side. A `Hello` sent in time (before the limit) links.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_check11_a_stalled_handshake_is_closed_at_the_limit() {
    // Stalls past the 4 s limit.
    let mut slow = timing();
    slow.test_hello_delay = Duration::from_secs(6);
    slow.retry = RetryPlan::every(Duration::from_secs(600));
    let mut ta = timing();
    ta.retry = RetryPlan::every(Duration::from_secs(600));
    let (a, b, ka, kb, _, _) = pair("check11-stall", ta, slow).await;
    let mut ev = a.subscribe();
    let started = Instant::now();
    let refused = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(NodeEvent::Refused { code, .. }) = ev.recv().await
                && code == RefusalCode::HandshakeTimeout
            {
                return started.elapsed();
            }
        }
    })
    .await
    .expect("A refuses with handshake_timeout");
    assert!(
        refused >= Duration::from_millis(3500) && refused <= Duration::from_secs(8),
        "closed after {refused:?} (limit 4 s plus connecting)"
    );
    let st = a.peer(&kb).unwrap();
    assert_ne!(st.state, LinkState::Ready);
    assert_eq!(st.refusal, Some(RefusalCode::HandshakeTimeout));
    assert!(
        st.detail
            .as_deref()
            .is_some_and(|d| d.contains("30 seconds")),
        "{:?}",
        st.detail
    );
    assert!(a.connection(&kb).is_none(), "no session left on A");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(b.connection(&ka).is_none(), "no session left on B");
    tokio::join!(a.shutdown(), b.shutdown());

    // In time: Hello after 2.5 s with the 4 s limit.
    let mut late = timing();
    late.test_hello_delay = Duration::from_millis(2500);
    let (a, b, ka, kb, _, _) = pair("check11-intime", timing(), late).await;
    assert!(
        wait_for(Duration::from_secs(15), || state(&a, &kb)
            == Some(LinkState::Ready)
            && state(&b, &ka) == Some(LinkState::Ready))
        .await,
        "a handshake finished before the limit links"
    );
    tokio::join!(a.shutdown(), b.shutdown());
}

/// M2 check 12: while not linked the peer carries `next_attempt_at` and
/// `attempt`; on success they clear. With 9 dead peers, never more than 4 dials
/// are in flight at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_check12_retry_fields_and_at_most_four_dials_in_flight() {
    let root = test_dir("check12");
    let s = key("check12-me");
    let n = node_with("Me", &s, &root, timing()).await;
    // Nine paired computers that are not there (dead loopback ports).
    let mut keys = Vec::new();
    for i in 0..9u16 {
        let k = key(&format!("check12-dead-{i}")).public();
        n.remembered()
            .remember(&k.to_string(), SocketAddr::from(([127, 0, 0, 1], 9 + i)));
        n.add_peer(&device(&k, &format!("Dead {i}")));
        keys.push(k);
    }
    let t0 = Instant::now();
    let mut saw_future = false;
    while t0.elapsed() < Duration::from_secs(8) {
        for k in &keys {
            let st = n.peer(k).unwrap();
            assert!(st.state != LinkState::Ready);
            if let Some(at) = st.next_attempt_at {
                let now = SystemTime::now();
                if at > now {
                    saw_future = true;
                    let secs = st.retry_in_secs(now).unwrap();
                    assert!(secs <= 4, "retry_in_secs {secs} within the plan's cap");
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (total, max, _) = n.dial_counts();
    assert!(saw_future, "next_attempt_at is published ahead of time");
    assert!(total > 9, "dials keep coming ({total})");
    assert!(max <= 4, "at most 4 dials in flight, saw {max}");
    assert!(max >= 2, "dials do run side by side ({max})");
    assert!(
        keys.iter().all(|k| n.peer(k).unwrap().attempt >= 1),
        "attempts are counted"
    );
    n.shutdown().await;

    // A success clears them.
    let (a, b, ka, kb, _, _) = pair("check12-ok", timing(), timing()).await;
    assert!(
        wait_for(Duration::from_secs(15), || state(&a, &kb)
            == Some(LinkState::Ready))
        .await
    );
    let st = a.peer(&kb).unwrap();
    assert_eq!((st.next_attempt_at, st.attempt), (None, 0));
    assert!(b.peer(&ka).unwrap().next_attempt_at.is_none());
    tokio::join!(a.shutdown(), b.shutdown());
}

/// M2 check 13: a fake discovery returns a dead address on attempt 1 and the
/// live one (with the dead one) on attempt 2: the link comes up on attempt 2 with
/// no restart; the connection log names the address kind and the adapter. Then:
/// a remembered address that failed 3 attempts in a row is dropped once the peer
/// is reached elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_check13_fresh_lookup_every_attempt() {
    let root = test_dir("check13");
    let (sa, sb) = (key("check13-a"), key("check13-b"));
    let (ka, kb) = (sa.public(), sb.public());
    let (da, db) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let a = node_with("A", &sa, &da, timing()).await;
    let b = node_with("B", &sb, &db, timing()).await;
    let live = addr_of(b.endpoint()).await;
    let dead: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let asked = Arc::new(Mutex::new(Vec::<(u32, Vec<SocketAddr>)>::new()));
    {
        let asked = asked.clone();
        a.set_lookup_hook(Some(Arc::new(move |k: EndpointId, attempt: u32| {
            assert_eq!(k, kb);
            let r = if attempt <= 1 {
                vec![dead]
            } else {
                vec![dead, live]
            };
            asked.lock().unwrap().push((attempt, r.clone()));
            r
        })));
    }
    b.add_peer(&device(&ka, "A"));
    a.add_peer(&device(&kb, "B"));
    assert!(
        wait_for(Duration::from_secs(20), || state(&a, &kb)
            == Some(LinkState::Ready))
        .await,
        "linked with no restart"
    );
    let asked = asked.lock().unwrap().clone();
    assert!(
        asked.len() >= 2,
        "asked again on the next attempt: {asked:?}"
    );
    assert_eq!(asked[0], (1, vec![dead]));
    assert_eq!(asked[1].0, 2);
    let log = ConnLog::new(&da).read_all();
    let win = log
        .iter()
        .rev()
        .find(|r| r.ms_to_direct.is_some())
        .expect("a success line");
    assert_eq!(
        win.address_kind.as_deref(),
        Some("this_computer"),
        "{win:?}"
    );
    assert!(win.adapter.is_some(), "the adapter is named: {win:?}");
    assert_eq!(win.adapter_kind.as_deref(), Some("loopback"), "{win:?}");
    tokio::join!(a.shutdown(), b.shutdown());

    // A remembered dead address, then the live one only from attempt 4: after
    // the link, the dead one is gone from the remembered list.
    let root = test_dir("check13-drop");
    let (sa, sb) = (key("check13d-a"), key("check13d-b"));
    let (ka, kb) = (sa.public(), sb.public());
    let (da, db) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let a = node_with("A", &sa, &da, timing()).await;
    let b = node_with("B", &sb, &db, timing()).await;
    let live = addr_of(b.endpoint()).await;
    a.remembered().remember(&kb.to_string(), dead);
    a.set_lookup_hook(Some(Arc::new(move |_, attempt: u32| {
        if attempt >= 4 { vec![live] } else { Vec::new() }
    })));
    b.add_peer(&device(&ka, "A"));
    a.add_peer(&device(&kb, "B"));
    assert!(
        wait_for(Duration::from_secs(40), || state(&a, &kb)
            == Some(LinkState::Ready))
        .await,
        "linked on the fourth attempt"
    );
    let kept = a.remembered().get(&kb.to_string()).addrs;
    assert!(
        !kept.contains(&dead),
        "the dead address was dropped: {kept:?}"
    );
    assert!(kept.contains(&live), "{kept:?}");
    tokio::join!(a.shutdown(), b.shutdown());
}

/// M2 check 14 / M4 check 9 (core half): an unpaired key that dials twice gives
/// exactly one `unknown_peer` event; nothing is paired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_check14_unknown_peer_is_reported_once() {
    let root = test_dir("check14");
    let s = key("check14-me");
    let n = node_with("Me", &s, &root, timing()).await;
    let target = iroh::EndpointAddr::new(s.public()).with_ip_addr(addr_of(n.endpoint()).await);
    let mut ev = n.subscribe();
    let stranger = key("check14-stranger");
    let ep = iroh::Endpoint::builder(presets::Minimal)
        .secret_key(stranger.clone())
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind()
        .await
        .unwrap();
    for _ in 0..2 {
        if let Ok(c) = ep.connect(target.clone(), link_proto::ALPN).await {
            let _ = tokio::time::timeout(Duration::from_secs(3), c.closed()).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut unknown = 0;
    let mut refused = Vec::new();
    while let Ok(e) = ev.try_recv() {
        match e {
            NodeEvent::RefusedUnknown { key } => {
                assert_eq!(key, stranger.public());
                unknown += 1;
            }
            NodeEvent::Refused { code, .. } => refused.push(code),
            _ => {}
        }
    }
    assert_eq!(unknown, 1, "one event per key per 10 minutes");
    assert_eq!(refused, vec![RefusalCode::NotPaired]);
    assert!(n.peers().is_empty(), "nothing was paired");
    ep.close().await;
    n.shutdown().await;
}

/// M3 check 13: a second endpoint with the node's own key dials it: refused with
/// `same_identity`; no session is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_check13_same_identity_is_refused() {
    let root = test_dir("check13-same");
    let s = key("same-me");
    let n = node_with("Me", &s, &root, timing()).await;
    let target = iroh::EndpointAddr::new(s.public()).with_ip_addr(addr_of(n.endpoint()).await);
    let mut ev = n.subscribe();
    let twin = iroh::Endpoint::builder(presets::Minimal)
        .secret_key(s.clone())
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind()
        .await
        .unwrap();
    let res = twin.connect(target, link_proto::ALPN).await;
    let mut close = None;
    if let Ok(c) = &res {
        close = tokio::time::timeout(Duration::from_secs(3), c.closed())
            .await
            .ok();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut codes = Vec::new();
    while let Ok(e) = ev.try_recv() {
        if let NodeEvent::Refused { code, .. } = e {
            codes.push(code);
        }
    }
    match res {
        // The agent saw it: refused with same_identity, closed with its code.
        Ok(_) => {
            assert_eq!(codes, vec![RefusalCode::SameIdentity]);
            let reason = format!("{close:?}");
            assert!(
                reason.contains("14") || reason.contains("same_identity"),
                "{reason}"
            );
        }
        // Iroh itself refuses to dial its own identity: nothing reached the agent.
        Err(e) => {
            assert!(
                codes.is_empty() || codes == vec![RefusalCode::SameIdentity],
                "{e:#}"
            );
        }
    }
    assert!(n.peers().is_empty(), "no session was created");
    assert!(
        RefusalCode::SameIdentity
            .sentence()
            .contains("same identity"),
        "the plain sentence"
    );
    twin.close().await;
    n.shutdown().await;
}

/// M2 check 15: the first 3 binds fail as after a wake with the network not up:
/// the node keeps trying at about 1, 2 and 5 s, says "Waiting for the network"
/// each time, then binds and links with no restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_check15_bind_failure_waits_for_the_network() {
    let root = test_dir("check15");
    let (sa, sb) = (key("check15-a"), key("check15-b"));
    let (ka, kb) = (sa.public(), sb.public());
    let (da, db) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let b = node_with("B", &sb, &db, timing()).await;
    let cfg = config("A", &da, timing());
    cfg.test_fail_binds.store(3, Ordering::SeqCst);
    let waits = Arc::new(Mutex::new(Vec::new()));
    let w2 = waits.clone();
    let t0 = Instant::now();
    let a = Node::start_retrying(cfg, sa.clone(), &[device(&kb, "B")], ent(), move |s, d| {
        w2.lock().unwrap().push((s.to_string(), d, t0.elapsed()));
    })
    .await;
    prepare(&a, &sa);
    let took = t0.elapsed();
    let waits = waits.lock().unwrap().clone();
    assert_eq!(waits.len(), 3, "{waits:?}");
    let delays: Vec<u64> = waits.iter().map(|w| w.1.as_secs()).collect();
    assert_eq!(delays, vec![1, 2, 5]);
    assert!(
        waits
            .iter()
            .all(|w| w.0.starts_with("Waiting for the network"))
    );
    assert!(
        took >= Duration::from_secs(8) && took < Duration::from_secs(15),
        "{took:?}"
    );
    let ab = addr_of(b.endpoint()).await;
    a.remembered().remember(&kb.to_string(), ab);
    b.add_peer(&device(&ka, "A"));
    a.dial_now(&kb).await;
    assert!(
        wait_for(Duration::from_secs(20), || state(&a, &kb)
            == Some(LinkState::Ready))
        .await,
        "ready without a restart"
    );
    tokio::join!(a.shutdown(), b.shutdown());
}

/// M3 check 10 (the core half): after `Goodbye (sleeping)` no dial starts while
/// the computer "sleeps", even past the retry cap (the retry timer fires but the
/// dial is refused before it counts), and the other side shows it asleep. The
/// wake (network-change hook) links again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_check10_no_dial_while_asleep_then_one_pass_on_wake() {
    let (a, b, ka, kb, _, _) = pair("check10sleep", timing(), timing()).await;
    assert!(
        wait_for(Duration::from_secs(20), || state(&a, &kb)
            == Some(LinkState::Ready)
            && state(&b, &ka) == Some(LinkState::Ready))
        .await,
        "both ready"
    );
    a.goodbye_all(link_proto::GoodbyeReason::Sleeping).await;
    assert!(
        wait_for(Duration::from_secs(5), || state(&b, &ka)
            == Some(LinkState::Asleep))
        .await,
        "B shows A asleep (the goodbye was sent before the link closed): {:?}",
        state(&b, &ka)
    );
    let (before, _, _) = a.dial_counts();
    // Longer than twice the retry cap (3 s).
    tokio::time::sleep(Duration::from_secs(8)).await;
    let (after, _, now) = a.dial_counts();
    assert_eq!(before, after, "no dial started while asleep");
    assert_eq!(now, 0, "no dial in flight");
    assert_ne!(
        state(&a, &kb),
        Some(LinkState::Ready),
        "no link while asleep"
    );
    // The wake.
    a.network_changed().await;
    assert!(
        wait_for(Duration::from_secs(15), || state(&a, &kb)
            == Some(LinkState::Ready)
            && state(&b, &ka) == Some(LinkState::Ready))
        .await,
        "ready again after the wake"
    );
    tokio::join!(a.shutdown(), b.shutdown());
}

/// M6 check 15 (robustness 1): bulk data at full speed with A's keep-alives
/// switched off: B's link stays `ready` for the whole transfer (512 MiB on
/// loopback; B's silence limit is 3 s), so a long transfer never looks like a
/// dead link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check15_no_false_dead_link_during_bulk_data() {
    let mut muted = timing();
    muted.mute_keepalive = true;
    let (a, b, ka, kb, _, _) = pair("check15bulk", muted, timing()).await;
    let got = Arc::new(AtomicU64::new(0));
    b.set_stream_handler(Arc::new(Sink(got.clone())));
    assert!(
        wait_for(Duration::from_secs(20), || state(&a, &kb)
            == Some(LinkState::Ready)
            && state(&b, &ka) == Some(LinkState::Ready))
        .await,
        "both ready"
    );
    let conn = a.connection(&kb).expect("A's connection");
    let mut s = conn.open_uni().await.unwrap();
    s.write_all(&[StreamKind::TransferChunks as u8])
        .await
        .unwrap();
    let block = vec![9u8; 1024 * 1024];
    let total = 512u64 * 1024 * 1024;
    let start = Instant::now();
    let mut sent = 0u64;
    while sent < total {
        s.write_all(&block).await.unwrap();
        sent += block.len() as u64;
        assert_eq!(
            state(&b, &ka),
            Some(LinkState::Ready),
            "B left ready after {} MiB ({:?})",
            sent >> 20,
            start.elapsed()
        );
    }
    s.finish().unwrap();
    assert!(
        wait_for(Duration::from_secs(30), || got.load(Ordering::SeqCst)
            >= total)
        .await,
        "B received it all"
    );
    assert_eq!(
        state(&b, &ka),
        Some(LinkState::Ready),
        "still ready at the end"
    );
    eprintln!(
        "m6 check 15: 512 MiB in {:?}, link ready throughout",
        start.elapsed()
    );
    drop(s);
    tokio::join!(a.shutdown(), b.shutdown());
}
