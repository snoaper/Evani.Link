//! BUILD-PLAN M2 checks 3 and 5 with real link sessions (`link_core::node`) on
//! 127.0.0.1, in this process:
//!
//! * check 3: both sides dial at the same moment, 50 times; each time exactly one
//!   connection is left per pair (both ends hold the two sides of one connection).
//! * check 5: the spike (protocol 1, `diag`) and the product (protocol 2) refuse each
//!   other with a plain message, and nothing is sent.
//!
//! Introductions are off, nothing leaves this PC, and every folder is temporary.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use iroh::{EndpointId, SecretKey};
use link_core::{
    connlog::{ConnLog, Outcome},
    diag::{self, link as spike},
    handshake::LinkState,
    intro::Introductions,
    node::{Node, NodeConfig, Timing},
    premium::AccountChecks,
};
use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now};
use link_trust::paired::PairedDevice;

fn test_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("sessions")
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

/// A product node on 127.0.0.1 with a valid preview account proof and Premium claim.
async fn node(name: &str, secret: &SecretKey, dir: &Path) -> Node {
    let mut cfg = NodeConfig::new(dir.to_path_buf(), name);
    cfg.bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.portmap = false;
    cfg.introductions = Introductions::Off;
    cfg.timing = quick_timing();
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

async fn addr_of(ep: &iroh::Endpoint) -> SocketAddr {
    *spike::local_addr(ep, false, Duration::from_secs(5))
        .await
        .ip_addrs()
        .next()
        .expect("a loopback address")
}

async fn wait_ready(n: &Node, peer: &EndpointId, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if n.peer(peer).is_some_and(|s| s.state == LinkState::Ready) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Both hold a ready connection to each other, unchanged for 300 ms.
async fn settled(
    a: &Node,
    kb: &EndpointId,
    b: &Node,
    ka: &EndpointId,
    limit: Duration,
) -> Option<(iroh::endpoint::Connection, iroh::endpoint::Connection)> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if let (Some(ca), Some(cb)) = (a.connection(kb), b.connection(ka)) {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let same = |n: &Node, k: &EndpointId, c: &iroh::endpoint::Connection| {
                n.connection(k)
                    .is_some_and(|x| x.stable_id() == c.stable_id())
            };
            if same(a, kb, &ca) && same(b, ka, &cb) {
                return Some((ca, cb));
            }
        } else {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check3_both_dial_at_once_50_times_one_connection_each_time() {
    let root = test_dir("check3");
    for round in 0..50 {
        let (sa, sb) = (key(&format!("a{round}")), key(&format!("b{round}")));
        let (ka, kb) = (sa.public(), sb.public());
        let (da, db) = (
            root.join(format!("{round}-a")),
            root.join(format!("{round}-b")),
        );
        std::fs::create_dir_all(&da).unwrap();
        std::fs::create_dir_all(&db).unwrap();
        let (a, b) = tokio::join!(node("A", &sa, &da), node("B", &sb, &db));
        let (aa, ab) = tokio::join!(addr_of(a.endpoint()), addr_of(b.endpoint()));
        a.remembered().remember(&kb.to_string(), ab);
        b.remembered().remember(&ka.to_string(), aa);
        // Both start their session (and dial) at the same moment.
        let (dev_a, dev_b) = (device(&ka, "A"), device(&kb, "B"));
        tokio::join!(async { a.add_peer(&dev_b) }, async { b.add_peer(&dev_a) });
        let (ra, rb) = tokio::join!(
            wait_ready(&a, &kb, Duration::from_secs(20)),
            wait_ready(&b, &ka, Duration::from_secs(20))
        );
        assert!(ra && rb, "round {round}: both reach ready");
        // When B's dial lands first, both reach ready on it, and A's own dial then
        // replaces it (the lower key's connection wins), with a fresh handshake.
        // Wait for that to settle, then look twice: one connection, unchanged.
        let (ca, cb) = settled(&a, &kb, &b, &ka, Duration::from_secs(20))
            .await
            .unwrap_or_else(|| panic!("round {round}: both hold a ready connection"));
        assert_ne!(
            ca.side(),
            cb.side(),
            "round {round}: A and B must hold the two ends of one connection"
        );
        assert!(ca.close_reason().is_none() && cb.close_reason().is_none());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(a.connection(&kb).unwrap().stable_id(), ca.stable_id());
        assert_eq!(b.connection(&ka).unwrap().stable_id(), cb.stable_id());
        assert_eq!(a.peer(&kb).unwrap().state, LinkState::Ready);
        assert_eq!(b.peer(&ka).unwrap().state, LinkState::Ready);
        tokio::join!(a.shutdown(), b.shutdown());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check5_spike_dialling_the_product_is_refused_in_its_own_words() {
    let dir = test_dir("check5-spike-dials");
    let (sp, ss) = (key("product-5a"), key("spike-5a"));
    let product = node("Product", &sp, &dir).await;
    // The product has the spike's key pinned (the owner's old pairing carried over).
    product.add_peer(&device(&ss.public(), "Old test"));
    let target =
        iroh::EndpointAddr::new(sp.public()).with_ip_addr(addr_of(product.endpoint()).await);

    let mut opts = spike::Options {
        device_name: "Old test".into(),
        bind: Some("127.0.0.1:0".parse().unwrap()),
        portmap: false,
        direct_wait: Duration::from_secs(5),
        secret_key: Some(ss.clone()),
        ..Default::default()
    };
    opts.trusted.pin(diag::trust::TrustedDevice {
        key: sp.public(),
        name: "Product".into(),
        os: "windows".into(),
        arch: "x86_64".into(),
        paired_at: 0,
    });
    let ep = spike::bind(&opts).await.unwrap();
    let file = dir.join("payload.bin");
    std::fs::write(&file, vec![7u8; 64 * 1024]).unwrap();
    let err = spike::connect_and_send(&ep, target, &opts, &file)
        .await
        .expect_err("protocol 1 must be refused");
    let refusal = err
        .downcast_ref::<diag::path::Refusal>()
        .unwrap_or_else(|| panic!("a plain refusal, got: {err:#}"));
    assert!(
        matches!(refusal, diag::path::Refusal::VersionMismatch(_)),
        "{refusal}"
    );
    let text = refusal.to_string();
    assert!(text.contains("version"), "{text}");
    // Nothing was linked on the product's side.
    assert_ne!(
        product.peer(&ss.public()).map(|s| s.state),
        Some(LinkState::Ready)
    );
    ep.close().await;
    product.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check5_product_dialling_the_spike_is_refused_and_sends_nothing() {
    let dir = test_dir("check5-product-dials");
    let (sp, ss) = (key("product-5b"), key("spike-5b"));
    let mut opts = spike::Options {
        device_name: "Old test".into(),
        bind: Some("127.0.0.1:0".parse().unwrap()),
        portmap: false,
        direct_wait: Duration::from_secs(5),
        secret_key: Some(ss.clone()),
        ..Default::default()
    };
    opts.trusted.pin(diag::trust::TrustedDevice {
        key: sp.public(),
        name: "Product".into(),
        os: "windows".into(),
        arch: "x86_64".into(),
        paired_at: 0,
    });
    let ep = spike::bind(&opts).await.unwrap();
    let spike_addr = addr_of(&ep).await;
    let out_dir = dir.join("received");
    let listener = {
        let (ep, opts, out_dir) = (ep.clone(), opts.clone(), out_dir.clone());
        tokio::spawn(async move {
            tokio::time::timeout(
                Duration::from_secs(8),
                spike::accept_and_receive(&ep, &opts, &out_dir),
            )
            .await
        })
    };

    let pdir = dir.join("product");
    std::fs::create_dir_all(&pdir).unwrap();
    let product = node("Product", &sp, &pdir).await;
    product
        .remembered()
        .remember(&ss.public().to_string(), spike_addr);
    product.add_peer(&device(&ss.public(), "Old test"));

    // The product logs the attempt with the plain reason.
    let log = ConnLog::new(&pdir);
    let end = Instant::now() + Duration::from_secs(15);
    let rec = loop {
        if let Some(r) = log.read_all().into_iter().next() {
            break r;
        }
        assert!(Instant::now() < end, "the attempt should be logged");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(rec.outcome, Outcome::Failed);
    let reason = rec.reason.unwrap_or_default();
    assert!(
        reason.contains("older Evani.Link") && reason.contains("nothing was sent"),
        "{reason}"
    );
    assert_ne!(
        product.peer(&ss.public()).map(|s| s.state),
        Some(LinkState::Ready)
    );
    product.shutdown().await;
    // The spike never got a connection it could use, and received nothing.
    match listener.await.unwrap() {
        Err(_timeout) => {}
        Ok(r) => assert!(r.is_err(), "the spike must not complete a link"),
    }
    assert!(!out_dir.exists(), "nothing may arrive at the spike");
    ep.close().await;
}
