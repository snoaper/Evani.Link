//! Proves the relay flag, the "Direct only" gate and the introductions server
//! with real relayed connections. Runs only with `--features relay-test`.
//!
//! A throwaway relay server from Iroh's test utilities runs on 127.0.0.1 inside
//! this test (self-signed certificate, nothing leaves the computer); for the
//! lookup by key, a throwaway DNS and pkarr server too (the same mechanism as
//! n0's `dns.iroh.link`). Then:
//!   * with "Direct only" off on both sides and a relay-only listener, the file
//!     goes across and both reports say RELAYED;
//!   * with "Direct only" on, both sides refuse and nothing is sent;
//!   * introductions only: two computers that can reach each other directly
//!     connect through the relay (found by key alone), the payload waits while
//!     the only path is the relay, and goes once the path is direct, with no
//!     application data counted on the relay path;
//!   * introductions only, but no direct path possible: aborted, nothing sent;
//!   * the real program: `connect` with no ticket finds the paired computer by
//!     its key through the relay and sends directly.

use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayUrl,
    endpoint::presets::Preset,
    test_utils::{DnsPkarrServer, run_relay_server},
    tls::CaTlsConfig,
};
use link_core::diag::{
    intro::Introductions,
    link::{self, Options},
    path::Refusal,
    trust::{self, TrustList, TrustedDevice},
};

/// The two test computers count as paired with each other.
fn pair_in_memory(a: &mut Options, a_id: EndpointId, b: &mut Options, b_id: EndpointId) {
    let entry = |key: EndpointId, name: &str| TrustedDevice {
        key,
        name: name.into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        paired_at: 0,
    };
    a.trusted = TrustList::new();
    a.trusted.pin(entry(b_id, &b.device_name));
    b.trusted = TrustList::new();
    b.trusted.pin(entry(a_id, &a.device_name));
}

fn test_dir(name: &str) -> std::path::PathBuf {
    let base = std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
    let dir = base.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn opts(relay: &RelayUrl, allow_relay: bool, name: &str) -> Options {
    Options {
        device_name: name.into(),
        introductions: Introductions::Own(relay.clone()),
        allow_relay,
        portmap: false,
        direct_wait: Duration::from_secs(3),
        insecure_relay_tls: true,
        ..Default::default()
    }
}

/// Listener with no IP sockets: it can only be reached through the relay.
async fn relay_only_listener(o: &Options) -> Endpoint {
    link::endpoint_builder(o)
        .unwrap()
        .clear_ip_transports()
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .bind()
        .await
        .unwrap()
}

async fn dialler(o: &Options) -> Endpoint {
    link::endpoint_builder(o)
        .unwrap()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .bind()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn relayed_link_is_flagged_when_allowed() {
    let (_map, relay, _server) = run_relay_server().await.unwrap();
    let dir = test_dir("relay-allowed");
    let file = dir.join("relay-test.bin");
    let sent_hash = link_core::diag::testdata::generate(&file, 3 << 20, "relay").unwrap();

    let mut lo = opts(&relay, true, "Listener");
    let l_ep = relay_only_listener(&lo).await;
    let mut dopts = opts(&relay, true, "Dialler");
    let d_ep = dialler(&dopts).await;
    pair_in_memory(&mut lo, l_ep.id(), &mut dopts, d_ep.id());
    let target = EndpointAddr::new(l_ep.id()).with_relay_url(relay.clone());

    let out_dir = dir.join("received");
    let (lr, dr) = tokio::join!(
        link::accept_and_receive(&l_ep, &lo, &out_dir),
        link::connect_and_send(&d_ep, target, &dopts, &file),
    );
    let (lr, dr) = (lr.unwrap(), dr.unwrap());
    println!(
        "listener path: {} / relay_used={}",
        lr.path_at_start, lr.relay_used
    );
    println!(
        "dialler  path: {} / relay_used={}",
        dr.path_at_start, dr.relay_used
    );

    assert!(dr.path_at_start.is_relayed(), "{}", dr.path_at_start);
    assert!(lr.path_at_start.is_relayed(), "{}", lr.path_at_start);
    assert!(dr.relay_used && lr.relay_used);
    assert!(dr.path_at_start.to_string().starts_with("RELAYED through "));
    assert_eq!(dr.hash, sent_hash);
    assert_eq!(lr.hash, sent_hash);
    l_ep.close().await;
    d_ep.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_only_refuses_a_relay_only_path() {
    let (_map, relay, _server) = run_relay_server().await.unwrap();
    let dir = test_dir("relay-refused");
    let file = dir.join("relay-test.bin");
    link_core::diag::testdata::generate(&file, 1 << 20, "refused").unwrap();

    // "Direct only" on for both: the relay may only help set up the connection.
    let mut lo = opts(&relay, false, "Listener");
    let l_ep = relay_only_listener(&lo).await;
    let mut dopts = opts(&relay, false, "Dialler");
    let d_ep = dialler(&dopts).await;
    pair_in_memory(&mut lo, l_ep.id(), &mut dopts, d_ep.id());
    let target = EndpointAddr::new(l_ep.id()).with_relay_url(relay.clone());

    let out_dir = dir.join("received");
    let (lr, dr) = tokio::join!(
        link::accept_and_receive(&l_ep, &lo, &out_dir),
        link::connect_and_send(&d_ep, target, &dopts, &file),
    );
    let derr = dr.expect_err("dialler must refuse");
    let lerr = lr.expect_err("listener must refuse");
    println!("dialler:  {derr:#}");
    println!("listener: {lerr:#}");
    let d = derr.downcast_ref::<Refusal>().expect("a plain refusal");
    assert!(matches!(d, Refusal::NoDirectPath(_)), "{d}");
    assert!(
        d.to_string()
            .contains("\"Direct only\" is on, so nothing was sent"),
        "{d}"
    );
    assert!(
        matches!(
            lerr.downcast_ref::<Refusal>(),
            Some(Refusal::NoDirectPath(_))
        ),
        "{lerr:#}"
    );
    // Nothing reached the listener's folder.
    assert!(!out_dir.exists());
    l_ep.close().await;
    d_ep.close().await;
}

/// Two computers that can reach each other directly (both on 127.0.0.1), with
/// an introductions server: the listener publishes the relay it waits at
/// under its key, the dialler knows only the key.
async fn lookup_endpoint(o: &Options, dns: &DnsPkarrServer) -> Endpoint {
    dns.preset()
        .apply(link::endpoint_builder(o).unwrap())
        .bind()
        .await
        .unwrap()
}

fn introductions_only(relay: &RelayUrl, name: &str) -> Options {
    Options {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        direct_wait: Duration::from_secs(20),
        ..opts(relay, false, name)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn payload_waits_while_relayed_and_goes_once_direct() {
    let (_map, relay, _server) = run_relay_server().await.unwrap();
    let dns = DnsPkarrServer::run().await.unwrap();
    let dir = test_dir("relayed-then-direct");
    let file = dir.join("hold-test.bin");
    let sent_hash = link_core::diag::testdata::generate(&file, 4 << 20, "hold").unwrap();

    let mut lo = introductions_only(&relay, "Listener");
    let mut dopts = introductions_only(&relay, "Dialler");
    let l_ep = lookup_endpoint(&lo, &dns).await;
    let d_ep = lookup_endpoint(&dopts, &dns).await;
    pair_in_memory(&mut lo, l_ep.id(), &mut dopts, d_ep.id());
    // The listener has published where it waits; the dialler gets only its key.
    dns.on_endpoint(&l_ep.id(), Duration::from_secs(20))
        .await
        .unwrap();
    let target = EndpointAddr::new(l_ep.id());

    let out_dir = dir.join("received");
    let (lr, dr) = tokio::join!(
        link::accept_and_receive(&l_ep, &lo, &out_dir),
        link::connect_and_send(&d_ep, target, &dopts, &file),
    );
    let (lr, dr) = (lr.unwrap(), dr.unwrap());
    for (who, r) in [("listener", &lr), ("dialler", &dr)] {
        println!(
            "{who}: at connect {} / direct after {:.3} s / at start {} / server: {}",
            r.path_at_connect,
            r.direct_after.as_secs_f64(),
            r.path_at_start,
            r.helper
        );
        // Connected through the relay first: the payload had to wait.
        assert!(
            r.path_at_connect.is_relayed(),
            "{who}: {}",
            r.path_at_connect
        );
        // It went only once the path was direct, and stayed direct.
        assert!(r.path_at_start.is_direct(), "{who}: {}", r.path_at_start);
        assert!(r.path_at_end.is_direct(), "{who}: {}", r.path_at_end);
        assert!(!r.relay_used, "{who}");
        // The relay carried connection setup, and not one application-data frame.
        assert!(r.helper.total_bytes() > 0, "{who}: {}", r.helper);
        assert!(r.helper.no_app_data(), "{who}: {}", r.helper);
        assert!(r.helper.total_bytes() < 64 * 1024, "{who}: {}", r.helper);
        assert_eq!(r.introductions, "own");
    }
    assert!(dr.found_by_key);
    assert_eq!(dr.hash, sent_hash);
    assert_eq!(lr.hash, sent_hash);
    assert_eq!(lr.bytes, 4 << 20);
    l_ep.close().await;
    d_ep.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relayed_only_connection_aborts_with_nothing_sent() {
    let (_map, relay, _server) = run_relay_server().await.unwrap();
    let dir = test_dir("relayed-only");
    let file = dir.join("never-sent.bin");
    link_core::diag::testdata::generate(&file, 8 << 20, "never").unwrap();

    // Introductions only, "Direct only" on. The listener has no IP sockets,
    // like a computer whose network never lets a hole punch through. It waits
    // longer than the dialler, so the dialler is the one that gives up (and
    // closes the link) after its 3 s.
    let mut lo = opts(&relay, false, "Listener");
    lo.direct_wait = Duration::from_secs(10);
    let l_ep = relay_only_listener(&lo).await;
    // direct_wait 3 s; dialler() binds it to 127.0.0.1.
    let mut dopts = opts(&relay, false, "Dialler");
    let d_ep = dialler(&dopts).await;
    pair_in_memory(&mut lo, l_ep.id(), &mut dopts, d_ep.id());
    // Dialled by key, as `connect` does without a ticket.
    let target = link::target_for(l_ep.id(), None, &dopts.introductions).unwrap();
    assert!(target.ip_addrs().next().is_none());

    let out_dir = dir.join("received");
    let (lr, dr) = tokio::join!(
        link::accept_and_receive(&l_ep, &lo, &out_dir),
        link::connect_and_send(&d_ep, target, &dopts, &file),
    );
    for (who, r) in [("dialler", dr), ("listener", lr)] {
        let e = r.expect_err(who);
        println!("{who}: {e:#}");
        let refusal = e
            .downcast_ref::<Refusal>()
            .unwrap_or_else(|| panic!("{who}: {e:#}"));
        assert!(
            matches!(refusal, Refusal::NoDirectPath(_)),
            "{who}: {refusal}"
        );
        assert_eq!(refusal.exit_code(), 3);
        let m = refusal.to_string();
        assert!(
            m.starts_with("Could not open a direct path between the two computers"),
            "{who}: {m}"
        );
        assert!(m.to_lowercase().contains("nothing was sent"), "{who}: {m}");
        if who == "dialler" {
            // The side that gave up says why, in plain words.
            assert!(
                m.starts_with(
                    "Could not open a direct path between the two computers within 3 seconds; \
                     nothing was sent."
                ),
                "{m}"
            );
            assert!(
                m.contains("found each other through the introductions server"),
                "{m}"
            );
            assert!(
                m.contains("\"Direct only\" is on, so nothing was sent through the server"),
                "{m}"
            );
        }
    }
    // Not one byte of the 8 MiB file arrived.
    assert!(!out_dir.exists());
    l_ep.close().await;
    d_ep.close().await;
}

/// A started `evani-link` process whose output arrives line by line.
struct Proc {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    stderr: Option<thread::JoinHandle<String>>,
}

const EXE: &str = env!("CARGO_BIN_EXE_evani-link");
const WAIT: Duration = Duration::from_secs(90);

impl Proc {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(EXE)
            .arg("diag")
            .args(args)
            .env(
                "EVANI_LINK_CONFIG_DIR",
                Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-config-given"),
            )
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start evani-link");
        let out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        Proc {
            child,
            lines,
            seen: Vec::new(),
            stderr: Some(stderr),
        }
    }

    fn wait_for(&mut self, prefix: &str) -> String {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if let Some(rest) = line.strip_prefix(prefix) {
                        return rest.to_string();
                    }
                }
                Err(_) => {
                    let _ = self.child.kill();
                    panic!(
                        "no line starting with {prefix:?}; saw:\n{}",
                        self.seen.join("\n")
                    );
                }
            }
        }
    }

    fn finish(mut self) -> (i32, String, String) {
        let deadline = std::time::Instant::now() + WAIT;
        let code = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status.code().unwrap_or(-1);
            }
            if std::time::Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("process did not finish; saw:\n{}", self.seen.join("\n"));
            }
            thread::sleep(Duration::from_millis(50));
        };
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(2)) {
            self.seen.push(line);
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        (code, self.seen.join("\n"), stderr)
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // Only ever our own child, by its handle.
        let _ = self.child.kill();
    }
}

fn result_field<'a>(out: &'a str, key: &str) -> &'a str {
    let line = out
        .lines()
        .find(|l| l.starts_with("RESULT "))
        .unwrap_or_else(|| panic!("no RESULT line in:\n{out}"));
    line.split_whitespace()
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no {key}= in {line}"))
}

/// Two settings folders whose computers are paired with each other, made
/// directly on disk (pairing itself is tested in two_instances.rs).
fn paired_configs(dir: &Path) -> (PathBuf, PathBuf) {
    let (a, b) = (dir.join("config-listener"), dir.join("config-dialler"));
    let ka = trust::load_or_create_key(&a.join(trust::KEY_FILE))
        .unwrap()
        .public();
    let kb = trust::load_or_create_key(&b.join(trust::KEY_FILE))
        .unwrap()
        .public();
    for (cfg, key, name) in [(&a, kb, "Dialler"), (&b, ka, "Listener")] {
        let mut list = TrustList::new();
        list.pin(TrustedDevice {
            key,
            name: name.into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            paired_at: 0,
        });
        list.save(&cfg.join(trust::TRUST_FILE)).unwrap();
    }
    (a, b)
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_without_a_ticket_finds_the_paired_computer_by_key() {
    let (_map, relay, _server) = run_relay_server().await.unwrap();
    let relay = relay.to_string();
    let dir = test_dir("no-ticket");
    tokio::task::spawn_blocking(move || {
        let (lcfg, dcfg) = paired_configs(&dir);
        let s = |p: &Path| p.to_str().unwrap().to_string();
        let (lcfg, dcfg) = (s(&lcfg), s(&dcfg));
        let (recv, sent) = (s(&dir.join("received")), s(&dir.join("sent")));
        let common = [
            "--introductions",
            relay.as_str(),
            "--insecure-relay-tls-for-tests",
            "--bind",
            "127.0.0.1:0",
            "--no-portmap",
            "--direct-wait",
            "20",
        ];
        let mut largs = vec![
            "listen",
            "--name",
            "Listener",
            "--out-dir",
            &recv,
            "--config-dir",
            &lcfg,
        ];
        largs.extend(common);
        let mut listener = Proc::start(&largs);
        listener.wait_for("Reachable by key through the introductions server");
        listener.wait_for("Waiting for a paired computer");

        // No ticket at all: the paired computer is found by its key.
        let mut dargs = vec![
            "connect",
            "--name",
            "Dialler",
            "--size-mb",
            "2",
            "--work-dir",
            &sent,
            "--config-dir",
            &dcfg,
        ];
        dargs.extend(common);
        let (dcode, dout, derr) = Proc::start(&dargs).finish();
        let (lcode, lout, lerr) = listener.finish();
        println!("--- dialler ---\n{dout}\n{derr}\n--- listener ---\n{lout}\n{lerr}");
        assert_eq!((dcode, lcode), (0, 0));

        // The one-line flag on every run names the server and says it carries
        // no job data.
        for out in [&dout, &lout] {
            let banner = out
                .lines()
                .find(|l| l.starts_with("Introductions server: "))
                .unwrap();
            assert!(banner.contains(relay.trim_end_matches('/')), "{banner}");
            assert!(
                banner.ends_with("(connection hints only; no job data passes through it)."),
                "{banner}"
            );
            assert_eq!(result_field(out, "status"), "ok");
            assert_eq!(result_field(out, "path"), "direct");
            assert_eq!(result_field(out, "relay_used"), "no");
            assert_eq!(result_field(out, "introductions"), "own");
            assert_eq!(result_field(out, "helper_data_frames"), "0");
            assert!(out.contains("Speed: 2.10 MB (2097152 bytes) in "), "{out}");
        }
        assert!(
            dout.contains("Looking up Listener by its key through the introductions server"),
            "{dout}"
        );
        assert!(
            dout.contains("Found by: its key, through the introductions server"),
            "{dout}"
        );
        assert_eq!(result_field(&dout, "path_at_connect"), "relayed");
        assert!(dout.contains("Path at connect: RELAYED through "), "{dout}");
        assert!(dout.contains("nothing was sent before that"), "{dout}");
        assert_eq!(result_field(&dout, "blake3"), result_field(&lout, "blake3"));
    })
    .await
    .unwrap();
}
