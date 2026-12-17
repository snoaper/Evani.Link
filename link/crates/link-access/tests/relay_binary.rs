//! BUILD-PLAN M11a checks 2 and 3 with the real programs, not in-process copies:
//! the iroh-relay 1.4.1 binary (the one the Dockerfile builds, with the same
//! `cargo install iroh-relay@1.4.1 --locked --features server`) started with
//! `--config-path relay.test.toml`, and the `evani-link-access` binary in allow-file
//! mode with a shared token, the way `deploy.sh` runs them (token from the
//! environment, `RUST_LOG=warn`).
//!
//! Also checks SPEC 7.4 on the relay's log at the deployed level: no device key, in
//! full or shortened, appears in it.
//!
//! Needs the relay binary: set `EVANI_LINK_IROH_RELAY` to its path, or install it into
//! the project's tools folder with
//!   cargo install iroh-relay@1.4.1 --locked --features server --root .evani/tmp/tools/iroh-relay
//! Without it the test prints how and passes, unless `EVANI_LINK_REQUIRE_RELAY_BIN=1`.

#[path = "support/loopback.rs"]
mod loopback;
#[path = "support/relay_toml.rs"]
mod relay_toml;

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use iroh::{EndpointAddr, SecretKey, Watcher};
use link_access::RELAY_DENIAL_REASON;
use loopback::*;
use n0_future::StreamExt;

const QUICK: Duration = Duration::from_secs(20);
const TOKEN: &str = "test-token-0123456789abcdef0123456789";

fn relay_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EVANI_LINK_IROH_RELAY") {
        return Some(PathBuf::from(p));
    }
    let exe = if cfg!(windows) {
        "iroh-relay.exe"
    } else {
        "iroh-relay"
    };
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.evani/tmp/tools/iroh-relay/bin")
        .join(exe);
    p.exists().then_some(p)
}

/// A child process we started, stopped by its own handle (its PID) when dropped.
struct Proc(Child);
impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_tcp(addr: SocketAddr, limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn http_get(addr: SocketAddr, path: &str) -> Option<String> {
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Sum of all samples of a Prometheus metric whose name contains `part`.
fn metric(text: &str, part: &str) -> Option<u64> {
    let mut found = None;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut it = line.split_whitespace();
        let (Some(name), Some(value)) = (it.next(), it.next()) else {
            continue;
        };
        if name.contains(part) {
            let v = value.parse::<f64>().ok()? as u64;
            found = Some(found.unwrap_or(0) + v);
        }
    }
    found
}

fn write_text(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "slow: test:full (starts the iroh-relay 1.4.1 binary)"]
async fn real_relay_binary_with_relay_test_toml_and_real_access_check() {
    let Some(relay_bin) = relay_binary() else {
        let msg = "The iroh-relay 1.4.1 binary is not installed. Install it with: cargo install iroh-relay@1.4.1 --locked --features server --root .evani/tmp/tools/iroh-relay";
        if std::env::var("EVANI_LINK_REQUIRE_RELAY_BIN").as_deref() == Ok("1") {
            panic!("{msg}");
        }
        println!("SKIPPED: {msg}");
        return;
    };
    let dir = test_dir("binary");
    let cert = write_test_cert(dir.path());

    // Three computers: two on the allow file, one not.
    let (l_key, d_key, x_key) = (
        SecretKey::generate(),
        SecretKey::generate(),
        SecretKey::generate(),
    );
    let allow_dir = dir.path().join("allow");
    std::fs::create_dir_all(&allow_dir).unwrap();
    write_text(
        &allow_dir.join("allow.txt"),
        &format!("# test computers\n{}\n{}\n", l_key.public(), d_key.public()),
    );
    let token_file = dir.path().join("token");
    write_text(&token_file, TOKEN);

    // evani-link-access, as deploy.sh runs it (allow-file mode, token required).
    let access_port = Ports::free().http;
    let access_addr: SocketAddr = format!("127.0.0.1:{access_port}").parse().unwrap();
    let access_log = std::fs::File::create(dir.path().join("access.log")).unwrap();
    let access_proc = Proc(
        Command::new(env!("CARGO_BIN_EXE_evani-link-access"))
            .args(["--mode", "allow-file", "--listen", &access_addr.to_string()])
            .arg("--allow-file")
            .arg(allow_dir.join("allow.txt"))
            .arg("--token-file")
            .arg(&token_file)
            .stdout(Stdio::null())
            .stderr(access_log)
            .spawn()
            .expect("start evani-link-access"),
    );
    assert!(
        wait_for_tcp(access_addr, QUICK),
        "evani-link-access did not start listening"
    );

    // iroh-relay with relay.test.toml: only the ports and the access URL changed.
    let ports = Ports::free();
    let table = test_config_table(ports, &format!("http://{access_addr}/relay-access"), None);
    let cfg = parse(&table);
    write_text(
        &dir.path().join("relay.test.toml"),
        &toml::to_string(&table).unwrap(),
    );
    let relay_log_path = dir.path().join("relay.log");
    let relay_log = std::fs::File::create(&relay_log_path).unwrap();
    let relay_proc = Proc(
        Command::new(&relay_bin)
            .args(["--config-path", "relay.test.toml"])
            .current_dir(dir.path())
            .env("RUST_LOG", "warn")
            .env("IROH_RELAY_HTTP_BEARER_TOKEN", TOKEN)
            .stdout(Stdio::null())
            .stderr(relay_log)
            .spawn()
            .expect("start iroh-relay"),
    );
    let https: SocketAddr = format!("127.0.0.1:{}", ports.https).parse().unwrap();
    let metrics_addr: SocketAddr = format!("127.0.0.1:{}", ports.metrics).parse().unwrap();
    assert!(
        wait_for_tcp(https, QUICK),
        "iroh-relay did not start; its log: {}",
        std::fs::read_to_string(&relay_log_path).unwrap_or_default()
    );
    assert!(
        wait_for_tcp(metrics_addr, QUICK),
        "the relay's counters are not served"
    );

    let url: iroh::RelayUrl = format!("https://{https}").parse().unwrap();
    let map = relay_map(
        &url,
        cfg.tls
            .as_ref()
            .and_then(|t| t.quic_bind_addr)
            .map(|a| a.port()),
    );
    let (l_id, d_id, x_id) = (l_key.public(), d_key.public(), x_key.public());

    // Check 2: two allowed relay-only computers connect through the real relay.
    let listener = relay_only_endpoint(l_key, map.clone(), &cert).await;
    let dialler = relay_only_endpoint(d_key, map.clone(), &cert).await;
    tokio::time::timeout(QUICK, async {
        tokio::join!(listener.online(), dialler.online())
    })
    .await
    .expect("both allowed computers reach the relay binary");
    let before = http_get(metrics_addr, "/metrics").expect("metrics");
    let target = EndpointAddr::new(l_id).with_relay_url(url.clone());
    let started = Instant::now();
    let (accepted, connected) = tokio::time::timeout(QUICK, async {
        tokio::join!(
            async { listener.accept().await.expect("incoming").await },
            dialler.connect(target, TEST_ALPN)
        )
    })
    .await
    .expect("connect through the relay binary");
    let conn = connected.expect("dialler connected");
    assert_eq!(accepted.expect("listener accepted").remote_id(), d_id);
    let took = started.elapsed();
    let after = http_get(metrics_addr, "/metrics").expect("metrics");
    let recv = |t: &str| metric(t, "bytes_recv").unwrap_or(0);
    let throttled = |t: &str| metric(t, "conns_rx_ratelimited").unwrap_or(0);
    let setup_bytes = recv(&after) - recv(&before);

    // Check 3: the computer not on the allow file is turned away.
    let refused = relay_only_endpoint(x_key, map, &cert).await;
    let mut status = refused.home_relay_status().stream();
    let reason = tokio::time::timeout(QUICK, async {
        while let Some(list) = status.next().await {
            if let Some(r) = list
                .iter()
                .find_map(|s| s.auth_denied_reason().map(str::to_owned))
            {
                return Some(r);
            }
        }
        None
    })
    .await
    .expect("the refused computer is told within 20 s");

    println!(
        "M11a checks 2 and 3 with the iroh-relay 1.4.1 binary ({}):",
        relay_bin.display()
    );
    println!(
        "  connected through the relay in {took:?}; set-up datagram bytes from the relay's own counters: {setup_bytes}"
    );
    println!("  connections throttled: {}", throttled(&after));
    println!("  refused computer: auth_denied_reason = {reason:?}");

    assert!(setup_bytes > 0 && setup_bytes < 256 * 1024, "{setup_bytes}");
    assert_eq!(throttled(&after), 0);
    assert_eq!(reason.as_deref(), Some(RELAY_DENIAL_REASON));

    conn.close(0u32.into(), b"done");
    refused.close().await;
    dialler.close().await;
    listener.close().await;
    drop(relay_proc);
    drop(access_proc);

    // SPEC 7.4: at the deployed log level the relay writes no device key.
    let log = std::fs::read_to_string(&relay_log_path).unwrap_or_default();
    let access_log = std::fs::read_to_string(dir.path().join("access.log")).unwrap_or_default();
    println!(
        "  relay log at RUST_LOG=warn: {} lines; access log: {} lines",
        log.lines().count(),
        access_log.lines().count()
    );
    for id in [l_id, d_id, x_id] {
        let full = id.to_string();
        let short = id.fmt_short().to_string();
        for (name, text) in [("relay", &log), ("access", &access_log)] {
            assert!(
                !text.contains(&full),
                "the {name} log holds a full device key:\n{text}"
            );
            assert!(
                !text.contains(&short),
                "the {name} log holds a shortened device key:\n{text}"
            );
        }
    }
    // Shown only after the checks above: these lines hold no device key.
    for line in log.lines() {
        println!("    relay log: {line}");
    }
    for line in access_log.lines() {
        println!("    access log: {line}");
    }
}
