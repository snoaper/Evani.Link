//! Screen connections (`link_proto::SCREEN_ALPN`) at the node, on 127.0.0.1:
//!
//! * a key that is not pinned is closed with "not paired" right after the encrypted
//!   handshake, exactly like on the link: the screen handler never sees it and not
//!   one byte is sent to it;
//! * a paired, linked computer's screen connection reaches the handler, and the
//!   link itself is left as it was.
//!
//! Introductions are off, nothing leaves this PC, and every folder is temporary.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey,
    endpoint::{ConnectError, Connection, ConnectionError, PortmapperConfig, VarInt, presets},
};
use link_core::{
    diag::link as spike,
    handshake::LinkState,
    intro::Introductions,
    node::{Node, NodeConfig, Timing},
    premium::AccountChecks,
};
use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now};
use link_proto::{SCREEN_ALPN, close_code};
use link_trust::paired::PairedDevice;

fn test_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("screen-conn")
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

async fn node(name: &str, secret: &SecretKey, dir: &Path) -> Node {
    let mut cfg = NodeConfig::new(dir.to_path_buf(), name);
    cfg.bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.portmap = false;
    cfg.introductions = Introductions::Off;
    cfg.timing = Timing {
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
    };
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

async fn addr_of(ep: &Endpoint) -> SocketAddr {
    *spike::local_addr(ep, false, Duration::from_secs(5))
        .await
        .ip_addrs()
        .next()
        .expect("a loopback address")
}

/// The connections the screen handler was given, with who made each.
type Given = Arc<Mutex<Vec<(EndpointId, Connection)>>>;

/// Counts and keeps what the screen handler was given.
fn counting_handler(node: &Node) -> (Arc<AtomicUsize>, Given) {
    let calls = Arc::new(AtomicUsize::new(0));
    let got = Arc::new(Mutex::new(Vec::new()));
    let (c, g) = (calls.clone(), got.clone());
    node.set_screen_handler(Arc::new(move |peer, conn| {
        c.fetch_add(1, Ordering::SeqCst);
        g.lock().unwrap().push((peer, conn));
    }));
    (calls, got)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpaired_key_is_closed_before_the_screen_handler_sees_it() {
    let dir = test_dir("stranger");
    let sp = key("screen-product");
    let product = node("Product", &sp, &dir).await;
    // The product is paired with someone, just not with the stranger.
    product.add_peer(&device(&key("screen-someone-else").public(), "Paired one"));
    let (calls, _got) = counting_handler(&product);
    let target = EndpointAddr::new(sp.public()).with_ip_addr(addr_of(product.endpoint()).await);

    // A stranger that speaks the screen protocol itself, as a modified program could.
    let stranger = Endpoint::builder(presets::Minimal)
        .alpns(vec![SCREEN_ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind()
        .await
        .unwrap();
    let (got, reason) = match stranger.connect(target, SCREEN_ALPN).await {
        // Cut off while the handshake was still finishing.
        Err(ConnectError::Connection { source, .. }) => (0usize, source),
        Err(e) => panic!("the stranger could not connect at all: {e:#}"),
        Ok(conn) => {
            let mut got = 0usize;
            if let Ok((mut send, mut recv)) = conn.open_bi().await {
                let _ = send.write_all(b"show me your screen").await;
                let mut buf = [0u8; 64];
                if let Ok(Some(n)) = recv.read(&mut buf).await {
                    got += n;
                }
            }
            // No picture stream either.
            if let Ok(Ok(mut s)) =
                tokio::time::timeout(Duration::from_millis(500), conn.accept_uni()).await
            {
                let mut buf = [0u8; 64];
                if let Ok(Some(n)) = s.read(&mut buf).await {
                    got += n;
                }
            }
            (got, conn.closed().await)
        }
    };
    assert_eq!(got, 0, "the stranger got not one byte");
    match reason {
        ConnectionError::ApplicationClosed(c) => {
            assert_eq!(c.error_code, VarInt::from_u32(close_code::NOT_PAIRED));
            assert_eq!(&c.reason[..], b"not_paired");
        }
        other => panic!("unexpected close: {other:?}"),
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "screen sharing never saw the stranger"
    );
    stranger.close().await;
    product.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_computer_opens_a_screen_connection_beside_the_link() {
    let root = test_dir("paired");
    let (sa, sb) = (key("screen-a"), key("screen-b"));
    let (ka, kb) = (sa.public(), sb.public());
    let (da, db) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let (a, b) = tokio::join!(node("A", &sa, &da), node("B", &sb, &db));
    let (aa, ab) = tokio::join!(addr_of(a.endpoint()), addr_of(b.endpoint()));
    a.remembered().remember(&kb.to_string(), ab);
    b.remembered().remember(&ka.to_string(), aa);
    a.add_peer(&device(&kb, "B"));
    b.add_peer(&device(&ka, "A"));
    let (calls, got) = counting_handler(&b);

    // Not linked yet, or just linking: no screen connection without the link.
    let end = Instant::now() + Duration::from_secs(20);
    let link = loop {
        if let (Some(ca), Some(_)) = (a.connection(&kb), b.connection(&ka)) {
            tokio::time::sleep(Duration::from_millis(400)).await;
            if a.connection(&kb)
                .is_some_and(|x| x.stable_id() == ca.stable_id())
            {
                break ca;
            }
        }
        assert!(Instant::now() < end, "the two nodes link");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let screen = a.dial_screen(&kb).await.expect("a screen connection");
    assert_eq!(screen.alpn(), SCREEN_ALPN);
    assert_eq!(screen.remote_id(), kb);
    let end = Instant::now() + Duration::from_secs(5);
    while calls.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < end, "the handler is called");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    {
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, ka, "the handler is told who it is");
        assert_eq!(got[0].1.alpn(), SCREEN_ALPN);
    }
    // The link itself is the same connection as before, still ready.
    assert_ne!(screen.stable_id(), link.stable_id());
    assert_eq!(a.connection(&kb).unwrap().stable_id(), link.stable_id());
    assert!(link.close_reason().is_none());
    assert_eq!(a.peer(&kb).unwrap().state, LinkState::Ready);
    assert_eq!(b.peer(&ka).unwrap().state, LinkState::Ready);
    // Closing the screen connection leaves the link alone too.
    screen.close(VarInt::from_u32(0), b"done");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(link.close_reason().is_none());
    assert_eq!(a.peer(&kb).unwrap().state, LinkState::Ready);

    // A computer that isn't paired has no link, so there is nothing to dial.
    let nobody = key("screen-nobody").public();
    assert!(a.dial_screen(&nobody).await.is_err());
    tokio::join!(a.shutdown(), b.shutdown());
}
