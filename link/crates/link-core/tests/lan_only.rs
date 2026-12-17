//! "Same network only" (0.6.1) with real link sessions on 127.0.0.1, in this
//! process. Nothing leaves this PC: introductions are off, every folder is
//! temporary, and nothing is advertised on the network.
//!
//! A loopback path is this computer, which "Same network only" allows. To prove
//! the refusals on loopback, a test map ([`ScopeGuard::set_test_map`]) makes the
//! guard see that path as an internet address or as a relay; everything else
//! (the connection, the handshake, the close, the status) is real.
//!
//! * LAN allowed: two computers with "Same network only" link.
//! * relay refused, public direct refused: on both sides, with the plain status.
//! * a link that moves to a relay mid-connection is dropped, and comes back.
//! * switching to "Same network only" while linked drops an internet link at once.
//! * pairing: refused off the network on both the joining and the showing side.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use iroh::{EndpointAddr, EndpointId, SecretKey};
use link_core::{
    diag::link as spike,
    handshake::LinkState,
    intro::Introductions,
    node::{Node, NodeConfig, PathStatus, PeerStatus, Timing},
    pairing::{self, Setup, Stage},
    path::PathKind,
    premium::AccountChecks,
    refusal::RefusalCode,
    scope::{self, LinkScope, PathMap},
};
use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now};
use link_proto::close_code;
use link_trust::{code::PairCode, paired::PairedDevice};

fn test_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("lan_only")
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

fn quick_timing() -> Timing {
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
            cap: Duration::from_secs(2),
            jitter: 0.0,
            slow_skips: 1,
        },
        handshake_limit: Duration::from_secs(15),
        liveness_check: Duration::from_millis(250),
        mute_keepalive: false,
        test_hello_delay: Duration::ZERO,
    }
}

fn ent() -> Arc<AccountChecks> {
    let claim = preview_premium_claim(unix_now()).unwrap();
    Arc::new(AccountChecks::new(
        PREVIEW_ACCOUNT,
        Arc::new(RwLock::new(Some(claim))),
    ))
}

/// A product node on 127.0.0.1 with a valid preview account proof and Premium claim.
async fn node(name: &str, secret: &SecretKey, dir: &Path, scope: LinkScope) -> Node {
    let mut cfg = NodeConfig::new(dir.to_path_buf(), name);
    cfg.bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.portmap = false;
    cfg.introductions = Introductions::Off;
    cfg.timing = quick_timing();
    cfg.link_scope = scope;
    let now = unix_now();
    let claim = preview_premium_claim(now).unwrap();
    let n = Node::start(cfg, secret.clone(), &[], ent()).await.unwrap();
    let proof = preview_account_proof(*secret.public().as_bytes(), now).unwrap();
    n.update_local(|l| {
        l.account_proof = Some(proof);
        l.premium_claim = Some(claim);
    });
    n
}

async fn addr_of(ep: &iroh::Endpoint) -> SocketAddr {
    *spike::local_addr(ep, false, Duration::from_secs(5))
        .await
        .ip_addrs()
        .next()
        .expect("a loopback address")
}

struct Pair {
    a: Node,
    b: Node,
    ka: EndpointId,
    kb: EndpointId,
    aa: SocketAddr,
}

/// Two nodes that know each other's loopback address. Sessions start with `link`.
async fn pair(name: &str, sa: LinkScope, sb: LinkScope) -> Pair {
    let root = test_dir(name);
    let (da, db) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let (xa, xb) = (key(&format!("{name}-a")), key(&format!("{name}-b")));
    let (a, b) = tokio::join!(node("A", &xa, &da, sa), node("B", &xb, &db, sb));
    let (aa, ab) = tokio::join!(addr_of(a.endpoint()), addr_of(b.endpoint()));
    let (ka, kb) = (xa.public(), xb.public());
    a.remembered().remember(&kb.to_string(), ab);
    b.remembered().remember(&ka.to_string(), aa);
    Pair { a, b, ka, kb, aa }
}

impl Pair {
    fn link(&self) {
        self.a.add_peer(&device(&self.kb, "B"));
        self.b.add_peer(&device(&self.ka, "A"));
    }

    async fn shutdown(self) {
        tokio::join!(self.a.shutdown(), self.b.shutdown());
    }
}

/// The guard sees every direct path as this internet address.
fn as_internet() -> PathMap {
    Arc::new(|k: &PathKind| match k {
        PathKind::Direct(sa) => {
            PathKind::Direct(SocketAddr::new([81, 2, 69, 160].into(), sa.port()))
        }
        k => k.clone(),
    })
}

/// The guard sees every path as a relay.
fn as_relay() -> PathMap {
    Arc::new(|_: &PathKind| PathKind::Relayed("https://relay.example.org./".into()))
}

async fn wait_for(
    n: &Node,
    peer: &EndpointId,
    limit: Duration,
    f: impl Fn(&PeerStatus) -> bool,
) -> Option<PeerStatus> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if let Some(s) = n.peer(peer).filter(|s| f(s)) {
            return Some(s);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    n.peer(peer)
        .inspect(|s| eprintln!("last status: {s:?}"))
        .filter(|s| f(s))
}

fn ready(s: &PeerStatus) -> bool {
    s.state == LinkState::Ready
}

fn refused_with(sentence: &'static str) -> impl Fn(&PeerStatus) -> bool {
    move |s: &PeerStatus| {
        s.refusal == Some(RefusalCode::NotOnThisNetwork)
            && s.state != LinkState::Ready
            && s.path == PathStatus::Waiting(sentence.to_string())
    }
}

/// Neither side reaches `ready`, or holds a connection for jobs, for `d`.
async fn never_linked(p: &Pair, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        assert!(p.a.connection(&p.kb).is_none(), "A must not hold a link");
        assert!(p.b.connection(&p.ka).is_none(), "B must not hold a link");
        assert_ne!(p.a.peer(&p.kb).map(|s| s.state), Some(LinkState::Ready));
        assert_ne!(p.b.peer(&p.ka).map(|s| s.state), Some(LinkState::Ready));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lan_allowed_both_same_network_only() {
    let p = pair("lan", LinkScope::Local, LinkScope::Local).await;
    assert!(matches!(
        p.a.config().relay_mode(),
        iroh::RelayMode::Disabled
    ));
    assert!(!p.a.config().portmap_on());
    assert!(!p.a.config().relay_for_data());
    assert_eq!(p.a.link_scope(), LinkScope::Local);
    p.link();
    assert!(
        wait_for(&p.a, &p.kb, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    assert!(
        wait_for(&p.b, &p.ka, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    // And it stays up, with a connection for jobs.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(p.a.connection(&p.kb).is_some() && p.b.connection(&p.ka).is_some());
    assert_eq!(p.a.peer(&p.kb).unwrap().refusal, None);
    p.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn public_direct_path_refused_on_both_sides_with_the_plain_status() {
    let p = pair("public", LinkScope::Local, LinkScope::Internet).await;
    p.a.scope_guard().set_test_map(Some(as_internet()));
    p.link();
    let a = wait_for(
        &p.a,
        &p.kb,
        Duration::from_secs(20),
        refused_with(scope::NOT_ON_THIS_NETWORK),
    )
    .await
    .expect("A says the other PC is not on this network");
    assert_eq!(
        a.path.reason(),
        Some("Same network only: the other PC is not on this network.")
    );
    assert_eq!(a.detail.as_deref(), Some(scope::NOT_ON_THIS_NETWORK));
    // B ("Over the internet") is told why by A's close, and links neither.
    wait_for(
        &p.b,
        &p.ka,
        Duration::from_secs(20),
        refused_with(scope::PEER_SAME_NETWORK_ONLY),
    )
    .await
    .expect("B says the other PC allows only its own network");
    never_linked(&p, Duration::from_secs(3)).await;
    // The connection log has the refusal, in the same words.
    let log = p.a.connlog().read_all();
    assert!(
        log.iter()
            .any(|r| r.reason.as_deref() == Some(scope::NOT_ON_THIS_NETWORK)),
        "{log:?}"
    );
    p.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_path_refused_on_both_sides() {
    // Relay seen by the answering side B; A ("Same network only") has no relay at all.
    let p = pair("relay", LinkScope::Internet, LinkScope::Local).await;
    p.b.scope_guard().set_test_map(Some(as_relay()));
    p.link();
    wait_for(
        &p.b,
        &p.ka,
        Duration::from_secs(20),
        refused_with(scope::NOT_ON_THIS_NETWORK),
    )
    .await
    .expect("B refuses the relay path");
    wait_for(
        &p.a,
        &p.kb,
        Duration::from_secs(20),
        refused_with(scope::PEER_SAME_NETWORK_ONLY),
    )
    .await
    .expect("A is told why");
    never_linked(&p, Duration::from_secs(3)).await;
    p.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_moves_to_a_relay_is_dropped_and_comes_back_on_the_lan() {
    let p = pair("migrate", LinkScope::Local, LinkScope::Local).await;
    p.link();
    assert!(
        wait_for(&p.a, &p.kb, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    assert!(
        wait_for(&p.b, &p.ka, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    let before = p.a.connection(&p.kb).expect("a link for jobs");
    // The path "moves to a relay" mid-connection.
    p.a.scope_guard().set_test_map(Some(as_relay()));
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(2), before.closed())
        .await
        .expect("the link is dropped, not kept");
    assert!(started.elapsed() < Duration::from_secs(2));
    let why = before.close_reason();
    assert!(
        matches!(
            &why,
            Some(iroh::endpoint::ConnectionError::LocallyClosed)
                | Some(iroh::endpoint::ConnectionError::ApplicationClosed(_))
        ),
        "{why:?}"
    );
    wait_for(
        &p.a,
        &p.kb,
        Duration::from_secs(10),
        refused_with(scope::NOT_ON_THIS_NETWORK),
    )
    .await
    .expect("A says why");
    never_linked(&p, Duration::from_secs(2)).await;
    // Back on the home network: it links again by itself.
    p.a.scope_guard().set_test_map(None);
    assert!(
        wait_for(&p.a, &p.kb, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    assert!(
        wait_for(&p.b, &p.ka, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    assert!(p.a.connection(&p.kb).is_some());
    p.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switching_to_same_network_only_drops_an_internet_link_at_once() {
    let p = pair("switch", LinkScope::Internet, LinkScope::Internet).await;
    // Over the internet this "internet" path is fine: today's behaviour.
    p.a.scope_guard().set_test_map(Some(as_internet()));
    p.link();
    assert!(
        wait_for(&p.a, &p.kb, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    let conn = p.a.connection(&p.kb).expect("linked over the internet");
    p.a.set_link_scope(LinkScope::Local);
    tokio::time::timeout(Duration::from_secs(2), conn.closed())
        .await
        .expect("dropped at once");
    wait_for(
        &p.a,
        &p.kb,
        Duration::from_secs(10),
        refused_with(scope::NOT_ON_THIS_NETWORK),
    )
    .await
    .expect("A says why");
    never_linked(&p, Duration::from_secs(2)).await;
    p.shutdown().await;
}

fn setup(secret: &SecretKey, name: &str) -> Setup {
    let now = unix_now();
    Setup {
        hello: link_proto::Hello {
            protocol: link_proto::PROTOCOL_VERSION,
            app_version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            os_version: String::new(),
            arch: std::env::consts::ARCH.into(),
            device_name: name.into(),
            account_proof: preview_account_proof(*secret.public().as_bytes(), now).ok(),
            premium_claim: preview_premium_claim(now).ok(),
            open: false,
            roster: None,
        },
        ent: ent(),
        pin: Arc::new(|_| panic!("nothing may be paired")),
        auto_confirm: true,
        lifetime: Duration::from_secs(30),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_is_refused_off_the_network_on_both_sides() {
    let p = pair("pairing", LinkScope::Local, LinkScope::Local).await;
    let code = PairCode::generate().unwrap();

    // Joining side: the ticket's only address is "on the internet": refused
    // before anything is dialled.
    p.b.scope_guard().set_test_map(Some(as_internet()));
    let ticket = EndpointAddr::new(p.ka).with_ip_addr(p.aa);
    let mut join = pairing::join(&p.b, code, Some(ticket), setup(&key("pairing-b"), "B"));
    match tokio::time::timeout(Duration::from_secs(10), join.finished())
        .await
        .unwrap()
    {
        Stage::Failed(m) => assert_eq!(m, scope::PAIRING_NOT_ON_THIS_NETWORK),
        other => panic!("{other:?}"),
    }
    p.b.scope_guard().set_test_map(None);

    // Showing side: a pairing connection that arrives off the network is closed
    // with "not on this network" before anything is read (and no code is used).
    p.a.scope_guard().set_test_map(Some(as_internet()));
    let conn =
        p.b.endpoint()
            .connect(
                EndpointAddr::new(p.ka).with_ip_addr(p.aa),
                link_proto::PAIR_ALPN,
            )
            .await
            .expect("the QUIC connection itself opens");
    tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .expect("closed at once");
    match conn.close_reason() {
        Some(iroh::endpoint::ConnectionError::ApplicationClosed(c)) => assert_eq!(
            c.error_code,
            iroh::endpoint::VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK)
        ),
        other => panic!("{other:?}"),
    }
    // On the home network the same knock is not refused for the network (no
    // code is shown here, so it is turned away as "not pairing").
    p.a.scope_guard().set_test_map(None);
    let conn =
        p.b.endpoint()
            .connect(
                EndpointAddr::new(p.ka).with_ip_addr(p.aa),
                link_proto::PAIR_ALPN,
            )
            .await
            .unwrap();
    tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    match conn.close_reason() {
        Some(iroh::endpoint::ConnectionError::ApplicationClosed(c)) => assert_eq!(
            c.error_code,
            iroh::endpoint::VarInt::from_u32(close_code::PAIRING_FAILED)
        ),
        other => panic!("{other:?}"),
    }
    p.shutdown().await;
}

/// 0.6.2 (S2): releasing the router's port mapping when none is held (port mapping
/// off, as in these tests) answers at once, keeps the endpoint open and leaves a
/// "Same network only" link up. With a mapping held, the vendored Iroh's
/// `release_port_mapping` has the port mapper release it on the router.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn releasing_the_port_mapping_without_one_is_harmless() {
    let p = pair("release", LinkScope::Local, LinkScope::Local).await;
    // 0.6.2 (S1): a node is "Same network only" unless told otherwise.
    assert_eq!(
        NodeConfig::new(PathBuf::from("."), "x").link_scope,
        LinkScope::Local
    );
    p.link();
    assert!(
        wait_for(&p.a, &p.kb, Duration::from_secs(20), ready)
            .await
            .is_some()
    );
    let started = Instant::now();
    assert!(!p.a.release_port_mapping().await, "no mapping was held");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "no pause without one"
    );
    assert!(!p.a.endpoint().is_closed());
    assert!(
        p.a.connection(&p.kb).is_some(),
        "the home-network link stays"
    );
    p.shutdown().await;
}
