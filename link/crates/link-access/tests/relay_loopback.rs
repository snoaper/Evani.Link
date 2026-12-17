//! BUILD-PLAN M11a checks 2, 3 and 4 on this PC, loopback only: an iroh-relay 1.4.1
//! server in this process, configured from `link/hints/relay.test.toml`, asking a
//! real `evani-link-access` over HTTP, dialled by real iroh 1.4.1 endpoints.
//!
//! Run: `cargo test -p link-access --features relay-test -- --include-ignored --nocapture`
//! (the numbers recorded in `link/docs/milestones/M11a.md` come from that output).

#[path = "support/loopback.rs"]
mod loopback;
#[path = "support/relay_toml.rs"]
mod relay_toml;

use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::{EndpointAddr, SecretKey, Watcher};
use iroh_relay::{
    client::ClientBuilder,
    protos::relay::{ClientToRelayMsg, Datagrams, RelayToClientMsg, Status},
};
use link_access::{AccessServer, Config, RELAY_DENIAL_REASON};
use loopback::*;
use n0_future::{SinkExt, StreamExt};

/// Wait limit for anything that should take well under a second on loopback.
const QUICK: Duration = Duration::from_secs(15);

/// M11a check 2: the relay from relay.test.toml with evani-link-access in test mode
/// ("everyone"). Two endpoints with no IP transports connect through it. The relay's
/// own counters show what set-up cost, and that no connection went over the token
/// bucket.
#[tokio::test(flavor = "multi_thread")]
async fn check2_two_relay_only_endpoints_connect_and_setup_stays_under_the_bucket() {
    let dir = test_dir("check2");
    let cert = write_test_cert(dir.path());
    let access = AccessServer::start(&Config::everyone_on_loopback())
        .await
        .unwrap();
    let cfg = parse(&test_config_table(Ports::any(), &access.check_url(), None));
    let (rate, burst) = cfg
        .client_rx()
        .map(|(r, b)| (r, b.unwrap_or(r)))
        .expect("bucket");
    let server = spawn_relay(&cfg, dir.path()).await;
    let quic = server
        .quic_addr()
        .expect("QUIC address discovery is on in relay.test.toml");
    assert!(quic.ip().is_loopback());
    let url = relay_url(&server);
    let map = relay_map(&url, Some(quic.port()));

    let listener = relay_only_endpoint(SecretKey::generate(), map.clone(), &cert).await;
    let dialler = relay_only_endpoint(SecretKey::generate(), map, &cert).await;
    tokio::time::timeout(QUICK, async {
        tokio::join!(listener.online(), dialler.online())
    })
    .await
    .expect("both endpoints reach the relay");
    let before = Counters::read(&server);
    let started = Instant::now();

    let target = EndpointAddr::new(listener.id()).with_relay_url(url.clone());
    let (accepted, connected) = tokio::time::timeout(QUICK, async {
        tokio::join!(
            async { listener.accept().await.expect("incoming").await },
            dialler.connect(target, TEST_ALPN)
        )
    })
    .await
    .expect("connect through the relay within 15 s");
    let in_conn = accepted.expect("listener side of the connection");
    let out_conn = connected.expect("dialler side of the connection");
    assert_eq!(in_conn.remote_id(), dialler.id());
    let setup_time = started.elapsed();
    let setup = Counters::read(&server).since(before);

    // Then 20 s idle, in four windows: keep-alive traffic only. Over a relay-only
    // path every QUIC keep-alive and acknowledgement goes through the relay, so this
    // is the most an idle link can cost. The bucket is per computer; the counters are
    // for both, so the per-computer figure is half (the two sides are symmetric).
    let window = Duration::from_secs(5);
    let mut windows = Vec::new();
    let before_idle = Counters::read(&server);
    for _ in 0..4 {
        let w0 = Counters::read(&server);
        tokio::time::sleep(window).await;
        windows.push(Counters::read(&server).since(w0).bytes_recv);
    }
    let idle_counts = Counters::read(&server).since(before_idle);
    let idle_secs = window.as_secs_f64() * windows.len() as f64;
    let idle_rate_each = idle_counts.bytes_recv as f64 / idle_secs / 2.0;
    let peak_rate_each =
        windows.iter().copied().max().unwrap_or(0) as f64 / window.as_secs_f64() / 2.0;

    println!("M11a check 2 (in-process iroh-relay 1.4.1, relay.test.toml):");
    println!("  connected through the relay in {setup_time:?}");
    println!(
        "  set-up datagrams through the relay: {} bytes received from the two computers, {} bytes forwarded",
        setup.bytes_recv, setup.bytes_sent
    );
    println!(
        "  token bucket per computer: {rate} bytes/s, burst {burst} bytes; connections throttled during set-up: {}",
        setup.conns_rx_ratelimited
    );
    println!(
        "  idle {idle_secs:.0} s afterwards: {} bytes received from both computers, per 5 s window {windows:?}",
        idle_counts.bytes_recv
    );
    println!(
        "  idle rate per computer: {idle_rate_each:.0} bytes/s on average, {peak_rate_each:.0} bytes/s in the busiest window (bucket {rate}); connections throttled while idle: {}",
        idle_counts.conns_rx_ratelimited
    );
    println!(
        "  access checks answered by evani-link-access: {:?}",
        access.service().stats()
    );

    assert!(
        setup.bytes_recv > 0,
        "set-up must have gone through the relay"
    );
    assert!(
        setup.bytes_recv < u64::from(burst),
        "set-up for both computers together ({} bytes) must fit in one computer's burst ({burst} bytes)",
        setup.bytes_recv
    );
    assert_eq!(
        setup.conns_rx_ratelimited, 0,
        "no connection may hit the bucket during set-up"
    );
    assert_eq!(setup.bytes_rx_ratelimited, 0);
    assert_eq!(
        idle_counts.conns_rx_ratelimited, 0,
        "an idle link must never hit the bucket"
    );
    assert!(
        idle_rate_each < f64::from(rate),
        "idle traffic {idle_rate_each:.0} B/s per computer must stay under {rate} B/s"
    );
    assert!(
        access.service().stats().allowed >= 2,
        "both computers were checked and let in"
    );

    out_conn.close(0u32.into(), b"done");
    dialler.close().await;
    listener.close().await;
    server.shutdown().await.unwrap();
    access.shutdown().await;
}

/// M11a check 3: evani-link-access answers `false` for one computer's key (it is not
/// on the allow file). That computer cannot use the relay: iroh reports the relay's
/// denial, it never comes online, and it can neither reach nor be reached by an
/// allowed computer.
#[tokio::test(flavor = "multi_thread")]
async fn check3_a_computer_the_access_check_turns_away_cannot_use_the_relay() {
    let dir = test_dir("check3");
    let cert = write_test_cert(dir.path());
    let allowed_key = SecretKey::generate();
    let refused_key = SecretKey::generate();
    let allow_path = dir.path().join("allow.txt");
    std::fs::write(
        &allow_path,
        format!("# only the allowed computer\n{}\n", allowed_key.public()),
    )
    .unwrap();
    let access = AccessServer::start(&Config::allow_file_on_loopback(&allow_path))
        .await
        .unwrap();
    let cfg = parse(&test_config_table(Ports::any(), &access.check_url(), None));
    let server = spawn_relay(&cfg, dir.path()).await;
    let url = relay_url(&server);
    let map = relay_map(&url, server.quic_addr().map(|a| a.port()));

    let allowed = relay_only_endpoint(allowed_key, map.clone(), &cert).await;
    tokio::time::timeout(QUICK, allowed.online())
        .await
        .expect("the allowed computer comes online");

    let refused = relay_only_endpoint(refused_key, map, &cert).await;
    let mut status = refused.home_relay_status().stream();
    let (reason, error_text) = tokio::time::timeout(QUICK, async {
        while let Some(list) = status.next().await {
            if let Some(s) = list.iter().find(|s| s.auth_denied_reason().is_some()) {
                return (
                    s.auth_denied_reason().map(str::to_owned),
                    s.last_error().map(|e| format!("{e:#}")),
                );
            }
        }
        (None, None)
    })
    .await
    .expect("the refused computer learns it was turned away within 15 s");
    let came_online = tokio::time::timeout(Duration::from_secs(3), refused.online())
        .await
        .is_ok();

    // Neither direction works through the relay.
    let to_allowed = EndpointAddr::new(allowed.id()).with_relay_url(url.clone());
    let refused_dials = tokio::time::timeout(
        Duration::from_secs(10),
        refused.connect(to_allowed, TEST_ALPN),
    )
    .await;
    let to_refused = EndpointAddr::new(refused.id()).with_relay_url(url.clone());
    let allowed_dials = tokio::time::timeout(
        Duration::from_secs(10),
        allowed.connect(to_refused, TEST_ALPN),
    )
    .await;
    let describe = |r: &Result<
        Result<iroh::endpoint::Connection, iroh::endpoint::ConnectError>,
        tokio::time::error::Elapsed,
    >| match r {
        Err(_) => "no connection after 10 s (timed out)".to_string(),
        Ok(Err(e)) => format!("error: {e:#}"),
        Ok(Ok(_)) => "CONNECTED (wrong)".to_string(),
    };

    println!("M11a check 3 (allow file lists only the allowed computer):");
    println!("  RelayStatus::auth_denied_reason() = {reason:?}");
    println!("  RelayStatus::last_error()         = {error_text:?}");
    println!("  refused computer came online: {came_online}");
    println!(
        "  refused -> allowed through the relay: {}",
        describe(&refused_dials)
    );
    println!(
        "  allowed -> refused through the relay: {}",
        describe(&allowed_dials)
    );
    println!("  access checks: {:?}", access.service().stats());

    assert_eq!(reason.as_deref(), Some(RELAY_DENIAL_REASON));
    assert!(
        error_text
            .as_deref()
            .is_some_and(|e| e.contains("The relay denied our authentication (not authorized)")),
        "{error_text:?}"
    );
    assert!(!came_online, "a turned-away computer must not come online");
    assert!(
        !matches!(refused_dials, Ok(Ok(_))),
        "the refused computer must not connect"
    );
    assert!(
        !matches!(allowed_dials, Ok(Ok(_))),
        "nobody can reach the refused computer"
    );
    let stats = access.service().stats();
    assert!(stats.denied >= 1 && stats.allowed >= 1, "{stats:?}");

    refused.close().await;
    allowed.close().await;
    server.shutdown().await.unwrap();
    access.shutdown().await;
}

/// Pushes `total` bytes from one raw relay client to another through `server` and
/// returns (seconds from the first byte sent to the last byte received, whether the
/// sender was told it was throttled, relay counters for the push).
async fn push_through_relay(
    server: &iroh_relay::server::Server,
    cert: &rustls::pki_types::CertificateDer<'static>,
    total: usize,
    chunk: usize,
    limit: Duration,
) -> (f64, bool, Counters) {
    let url = relay_url(server);
    let resolver = iroh::dns::DnsResolver::new();
    let sender_key = SecretKey::generate();
    let receiver_key = SecretKey::generate();
    let receiver_id = receiver_key.public();
    let receiver = ClientBuilder::new(url.clone(), receiver_key, resolver.clone())
        .tls_client_config(client_tls(cert))
        .connect()
        .await
        .expect("receiver connects");
    let sender = ClientBuilder::new(url, sender_key, resolver)
        .tls_client_config(client_tls(cert))
        .connect()
        .await
        .expect("sender connects");

    // Receiver: counts payload bytes, answers the relay's keep-alive pings.
    let (mut rx_stream, mut rx_sink) = receiver.split();
    let receiving = tokio::spawn(async move {
        let mut got = 0usize;
        while got < total {
            match rx_stream.next().await {
                Some(Ok(RelayToClientMsg::Datagrams { datagrams, .. })) => {
                    got += datagrams.contents.len()
                }
                Some(Ok(RelayToClientMsg::Ping(data))) => {
                    let _ = rx_sink.send(ClientToRelayMsg::Pong(data)).await;
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => panic!("receiver lost the relay after {got} bytes: {e:#}"),
                None => panic!("receiver's relay connection ended after {got} bytes"),
            }
        }
        Instant::now()
    });

    // Sender: watches for the relay's "you are being throttled" notice.
    let (mut tx_stream, mut tx_sink) = sender.split();
    let told = tokio::spawn(async move {
        while let Some(msg) = tx_stream.next().await {
            if let Ok(RelayToClientMsg::Status(Status::RateLimited)) = msg {
                return true;
            }
        }
        false
    });

    let before = Counters::read(server);
    let started = Instant::now();
    let payload = Bytes::from(vec![0x5a; chunk]);
    let mut sent = 0;
    while sent < total {
        let n = chunk.min(total - sent);
        tx_sink
            .send(ClientToRelayMsg::Datagrams {
                dst_endpoint_id: receiver_id,
                datagrams: Datagrams::from(payload.slice(..n)),
            })
            .await
            .expect("send through the relay");
        sent += n;
    }
    let finished = tokio::time::timeout(limit, receiving)
        .await
        .unwrap_or_else(|_| panic!("not all {total} bytes arrived within {limit:?}"))
        .expect("receiver task");
    let secs = finished.duration_since(started).as_secs_f64();
    let counts = Counters::read(server).since(before);
    let was_told = tokio::time::timeout(Duration::from_secs(2), told)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
    drop(tx_sink);
    (secs, was_told, counts)
}

fn report_push(
    label: &str,
    total: usize,
    rate: u32,
    burst: u32,
    secs: f64,
    told: bool,
    c: Counters,
) -> f64 {
    let expected = (total as f64 - f64::from(burst)).max(0.0) / f64::from(rate);
    let effective = (total as f64 - f64::from(burst)).max(0.0) / secs;
    println!("M11a check 4 ({label}):");
    println!("  pushed {total} bytes; bucket {rate} bytes/s, burst {burst} bytes");
    println!("  took {secs:.2} s; the bucket alone allows it in {expected:.2} s at the earliest");
    println!("  measured rate after the burst: {effective:.0} bytes/s (configured {rate})");
    println!(
        "  relay counters: {} bytes in, {} bytes read while throttled, {} connection(s) throttled; sender told it was throttled: {told}",
        c.bytes_recv, c.bytes_rx_ratelimited, c.conns_rx_ratelimited
    );
    expected
}

/// M11a check 4, quick form: the relay.test.toml configuration with only the bucket
/// scaled up (128 KB/s, burst 128 KB) so 1 MB takes seconds, not minutes. Without
/// the bucket the same push takes milliseconds on loopback.
#[tokio::test(flavor = "multi_thread")]
async fn check4_pushing_1_mb_is_throttled_to_the_configured_rate_scaled() {
    const RATE: u32 = 128 * 1024;
    const BURST: u32 = 128 * 1024;
    const TOTAL: usize = 1024 * 1024;
    const LIMIT: Duration = Duration::from_secs(60);
    let dir = test_dir("check4-scaled");
    let cert = write_test_cert(dir.path());
    let access = AccessServer::start(&Config::everyone_on_loopback())
        .await
        .unwrap();
    let cfg = parse(&test_config_table(
        Ports::any(),
        &access.check_url(),
        Some((RATE, BURST)),
    ));
    assert_eq!(cfg.client_rx(), Some((RATE, Some(BURST))));
    let server = spawn_relay(&cfg, dir.path()).await;

    let (secs, told, c) = push_through_relay(&server, &cert, TOTAL, 8 * 1024, LIMIT).await;
    let expected = report_push(
        "relay.test.toml with the bucket scaled to 128 KB/s",
        TOTAL,
        RATE,
        BURST,
        secs,
        told,
        c,
    );

    assert!(
        secs >= expected * 0.9,
        "{secs:.2} s is faster than the bucket allows ({expected:.2} s)"
    );
    let effective = (TOTAL as f64 - f64::from(BURST)) / secs;
    assert!(
        effective <= f64::from(RATE) * 1.1,
        "{effective:.0} B/s is over the configured {RATE} B/s"
    );
    assert_eq!(c.conns_rx_ratelimited, 1, "only the sender was throttled");
    assert!(c.bytes_rx_ratelimited > 0);
    assert!(told, "iroh-relay 1.1.0+ tells a throttled client");

    server.shutdown().await.unwrap();
    access.shutdown().await;
}

/// M11a check 4 with relay.test.toml's exact bucket (the production values: 1 KB/s,
/// burst 256 KB). 1 MB takes about 13 minutes, so this is a test:full test.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "slow: test:full (about 13 minutes)"]
async fn check4_pushing_1_mb_is_throttled_to_the_configured_rate_exact() {
    const TOTAL: usize = 1024 * 1024;
    const LIMIT: Duration = Duration::from_secs(30 * 60);
    let dir = test_dir("check4-exact");
    let cert = write_test_cert(dir.path());
    let access = AccessServer::start(&Config::everyone_on_loopback())
        .await
        .unwrap();
    let cfg = parse(&test_config_table(Ports::any(), &access.check_url(), None));
    let (rate, burst) = cfg
        .client_rx()
        .map(|(r, b)| (r, b.unwrap_or(r)))
        .expect("bucket");
    let server = spawn_relay(&cfg, dir.path()).await;

    // 8 KB frames: at 1 KB/s one arrives every 8 s, inside the relay's 15-20 s
    // keep-alive window, so the sender is throttled but not dropped.
    let (secs, told, c) = push_through_relay(&server, &cert, TOTAL, 8 * 1024, LIMIT).await;
    let expected = report_push("relay.test.toml exactly", TOTAL, rate, burst, secs, told, c);

    assert!(
        secs >= expected * 0.9,
        "{secs:.2} s is faster than the bucket allows ({expected:.2} s)"
    );
    let effective = (TOTAL as f64 - f64::from(burst)) / secs;
    assert!(
        effective <= f64::from(rate) * 1.1,
        "{effective:.0} B/s is over the configured {rate} B/s"
    );
    assert_eq!(c.conns_rx_ratelimited, 1);
    assert!(told);

    server.shutdown().await.unwrap();
    access.shutdown().await;
}
