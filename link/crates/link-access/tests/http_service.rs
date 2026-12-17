//! BUILD-PLAN M11a, `link-access`: the service over a real loopback TCP connection,
//! answering exactly as iroh-relay 1.4.1's HTTP callout expects, and the binary's
//! plain configuration errors.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    process::Command,
    time::Duration,
};

use link_access::{AccessServer, Config, StatsSnapshot};

const A: &str = "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b";
const B: &str = "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35";

/// Sends one HTTP/1.1 request the way the relay does (POST, no body) and returns
/// (status, body). Plain blocking TCP so this test does not share code with the
/// server.
fn post(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nConnection: close\r\n"
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("a status line");
    let body = out.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_mode_answers_true_over_tcp() {
    let server = AccessServer::start(&Config::everyone_on_loopback())
        .await
        .unwrap();
    let addr = server.local_addr();
    assert!(addr.ip().is_loopback());
    assert!(server.check_url().ends_with("/relay-access"));
    let r = tokio::task::spawn_blocking(move || {
        post(
            addr,
            "/relay-access",
            &[("X-Iroh-Endpoint-Id", A), ("X-Iroh-NodeId", A)],
        )
    })
    .await
    .unwrap();
    assert_eq!(r, (200, "true".to_string()));
    let stats = server.shutdown().await;
    assert_eq!(
        stats,
        StatsSnapshot {
            allowed: 1,
            denied: 0,
            rejected: 0
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_file_mode_answers_false_for_unlisted_keys_over_tcp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("allow.txt");
    std::fs::write(&path, format!("# preview\n{A}\n")).unwrap();
    let server = AccessServer::start(&Config::allow_file_on_loopback(&path))
        .await
        .unwrap();
    let addr = server.local_addr();
    let (a, b, none) = tokio::task::spawn_blocking(move || {
        (
            post(addr, "/relay-access", &[("X-Iroh-Endpoint-Id", A)]),
            post(addr, "/relay-access", &[("X-Iroh-Endpoint-Id", B)]),
            post(addr, "/relay-access", &[]),
        )
    })
    .await
    .unwrap();
    assert_eq!(a, (200, "true".to_string()));
    assert_eq!(b, (200, "false".to_string()));
    assert_eq!(none, (400, "false".to_string()));
    let stats = server.shutdown().await;
    assert_eq!(
        stats,
        StatsSnapshot {
            allowed: 1,
            denied: 1,
            rejected: 1
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_port_is_a_plain_error() {
    let first = AccessServer::start(&Config::everyone_on_loopback())
        .await
        .unwrap();
    let mut cfg = Config::everyone_on_loopback();
    cfg.listen = first.local_addr();
    let err = AccessServer::start(&cfg).await.unwrap_err().to_string();
    assert!(
        err.starts_with(&format!("Could not listen on {}", first.local_addr())),
        "{err}"
    );
    assert!(err.contains("choose another with --listen"), "{err}");
    first.shutdown().await;
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_evani-link-access"))
}

#[test]
fn binary_reports_configuration_mistakes_in_one_sentence() {
    let out = bin().env_remove("EVANI_LINK_ACCESS_MODE").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        err.trim(),
        "evani-link-access: Choose a mode with --mode: everyone (tests only), allow-file or account-service."
    );

    let out = bin()
        .args(["--mode", "allow-file", "--allow-file", "/no/such/allow.txt"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("The allow file /no/such/allow.txt could not be read"),
        "{err}"
    );

    let out = bin().arg("--help").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--allow-file <PATH>"));
}

#[test]
fn binary_checks_an_allow_file() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("allow.txt");
    std::fs::write(&good, format!("{A}\n{B}  # second\n")).unwrap();
    let out = bin().arg("--check-allow-file").arg(&good).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("is fine: 2 device keys."));

    let bad = dir.path().join("bad.txt");
    std::fs::write(&bad, format!("{A}\nnot a key\n")).unwrap();
    let out = bin().arg("--check-allow-file").arg(&bad).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Line 2 of the allow file"));
}
