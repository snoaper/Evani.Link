//! BUILD-PLAN M3 check 12 (robustness 9), the "while a loopback link carries
//! traffic" half: the agent's own logging (`logs::init`, the global subscriber the
//! agent installs) runs while a live Iroh link on 127.0.0.1 carries a transfer;
//! detailed logging is switched on and back off in the middle of it through
//! `logs::set_debug` (what `PUT /v1/settings` `log_level` calls). The transfer and
//! the link carry on untouched (no restart, no dropped link, no resumed round), the
//! detailed lines appear only while it is on, and a registered secret is masked at
//! both levels.
//!
//! Its own test binary: `logs::init` sets the process-wide subscriber once.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode,
    endpoint::{PortmapperConfig, presets},
};
use link_agent::logs::{self, LogOptions};
use link_transfer::{
    FolderPolicy, HubConfig, Outgoing, Peer, TransferHub, TransferPurpose, courtesy::NeverMetered,
    new_transfer_id, serve_incoming,
};

const ALPN: &[u8] = b"evani-link-m3-check12-test/1";
const MIB: u64 = 1024 * 1024;

fn tmp_dir() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.evani/tmp/link-agent")
        .join(format!("m3-check12-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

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

fn hub(name: &str, dir: &Path) -> TransferHub {
    let mut cfg = HubConfig::new(
        name,
        dir.join("staging"),
        Arc::new(FolderPolicy {
            root: dir.join("dest"),
            allowed_bytes: None,
        }),
    );
    cfg.metered = Arc::new(NeverMetered);
    cfg.headroom_bytes = 64 * MIB;
    TransferHub::new(cfg).unwrap()
}

fn write_data(path: &Path, size: u64) -> blake3::Hash {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut xof = blake3::Hasher::new().update(b"m3 check 12").finalize_xof();
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; MIB as usize];
    for _ in 0..size / MIB {
        xof.fill(&mut buf);
        f.write_all(&buf).unwrap();
        h.update(&buf);
    }
    f.flush().unwrap();
    h.finalize()
}

fn all_logs(dir: &Path) -> String {
    let mut text = String::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if e.file_name().to_string_lossy().starts_with("agent-") {
            text.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
        }
    }
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_check12_log_level_switch_during_live_link_traffic() {
    let dir = tmp_dir();
    let log_dir = dir.join("logs");
    let secret = format!("m3c12-{}-Qz8secret", std::process::id());
    assert!(logs::register_secret(&secret));
    let mut opts = LogOptions::new(&log_dir);
    opts.to_stderr = false;
    opts.filter = Some("info".into());
    let _guard = logs::init(&opts).expect("the agent's logging starts");
    assert!(!logs::debug_on());

    // A live link on 127.0.0.1 and a transfer hub at each end.
    let (a, b) = (endpoint().await, endpoint().await);
    let b2 = b.clone();
    let accept = tokio::spawn(async move { b2.accept().await.unwrap().await.unwrap() });
    let mut to_b = EndpointAddr::new(b.id());
    for s in b.bound_sockets() {
        to_b = to_b.with_ip_addr(s);
    }
    let conn_a = a.connect(to_b, ALPN).await.unwrap();
    let conn_b = accept.await.unwrap();
    let hub_a = hub("Laptop A", &dir.join("a"));
    let hub_b = hub("Laptop B", &dir.join("b"));
    tokio::spawn(serve_incoming(
        conn_b.clone(),
        hub_b.clone(),
        Peer::new(a.id(), "Laptop A"),
    ));
    let size = 192 * MIB;
    let hash = write_data(&dir.join("src/data.bin"), size);
    let out = Arc::new(
        Outgoing::from_dir(
            new_transfer_id(),
            TransferPurpose::Diagnostic,
            &dir.join("src"),
        )
        .await
        .unwrap(),
    );
    // Paced, so the switch lands in the middle (about 4 s in all).
    hub_a.set_speed_limit(Some(48 * MIB));

    // A ticker logs an info and a debug line with the secret every 20 ms. The
    // phase and the switch change under one lock, so each line's phase is exact.
    let phase = Arc::new(Mutex::new("before"));
    let stop = Arc::new(AtomicBool::new(false));
    let ticker = {
        let (phase, stop, secret) = (phase.clone(), stop.clone(), secret.clone());
        tokio::spawn(async move {
            let mut n = 0u32;
            while !stop.load(Ordering::SeqCst) {
                {
                    let p = phase.lock().unwrap();
                    n += 1;
                    tracing::info!(target: "link_agent::m3_check12", "info-{} {n} token {secret}", *p);
                    tracing::debug!(target: "link_agent::m3_check12", "debug-{} {n} token {secret}", *p);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };

    let task = hub_a.send(conn_a.clone(), Peer::new(b.id(), "Laptop B"), out.clone());
    let mut progress = task.progress();
    while progress.borrow().moved_bytes < 32 * MIB {
        progress.changed().await.unwrap();
    }
    {
        let mut p = phase.lock().unwrap();
        assert!(logs::set_debug(true), "switched on while running");
        *p = "during";
    }
    assert!(logs::debug_on());
    while progress.borrow().moved_bytes < 112 * MIB {
        progress.changed().await.unwrap();
    }
    {
        let mut p = phase.lock().unwrap();
        assert!(logs::set_debug(false), "switched back while running");
        *p = "after";
    }
    assert!(!logs::debug_on());
    let report = task
        .wait()
        .await
        .expect("the transfer carries on and finishes");
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop.store(true, Ordering::SeqCst);
    ticker.await.unwrap();

    // No dropped link, no interruption: one round, every byte sent once.
    assert!(conn_a.close_reason().is_none(), "the link never dropped");
    assert!(conn_b.close_reason().is_none(), "the link never dropped");
    assert_eq!(report.rounds, 1, "no resumed round: {report:?}");
    assert_eq!(report.bytes_sent, size);
    let got = hub_b.wait_received(&a.id(), &out.id()).await.unwrap();
    let mut h = blake3::Hasher::new();
    h.update(&std::fs::read(&got.files[0]).unwrap());
    assert_eq!(h.finalize(), hash, "byte-identical");

    let text = all_logs(&log_dir);
    let count = |s: &str| text.matches(s).count();
    assert!(count("info-before") > 0 && count("info-during") > 0 && count("info-after") > 0);
    assert_eq!(count("debug-before"), 0, "no detail before the switch");
    assert!(count("debug-during") > 0, "detail while it is on");
    assert_eq!(count("debug-after"), 0, "no detail after the switch back");
    assert!(!text.contains(&secret), "the secret never reaches the file");
    let lines_with_token = text.lines().filter(|l| l.contains(" token ")).count();
    assert_eq!(
        count(logs::MASK),
        lines_with_token,
        "every line that carried the secret shows the mask"
    );
    eprintln!(
        "m3 check 12: {} info lines before, {} during, {} after; {} detailed lines while on; \
         transfer {} bytes in one round; link up throughout",
        count("info-before"),
        count("info-during"),
        count("info-after"),
        count("debug-during"),
        report.bytes_sent
    );
    conn_a.close(0u32.into(), b"done");
    a.close().await;
    b.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}
