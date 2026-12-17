//! The screen connection end to end on this PC: two Iroh endpoints, one shares a
//! synthetic test pattern (nothing real is captured), the other watches on a
//! connection of its own.
//!
//! | Test | Checks |
//! |---|---|
//! | `pictures_arrive_in_order_with_their_timings` | a key picture first, then every picture in order; a summary a second with delay, stages and counts |
//! | `an_unpaired_computer_gets_no_picture_on_a_screen_connection` | the gate's refusal comes first; no picture stream is ever opened; never listed as a watcher |
//! | `nothing_readable_on_the_wire` | every datagram between the two passes a recorder: no picture bytes show in any of them |
//! | `a_five_second_drop_resumes_on_a_fresh_key_picture` | the network between the two is cut for 5 s: the same watch reconnects by itself and starts again with a key picture captured after the cut, never old pictures |
//!
//! The last two put a UDP forwarder between the endpoints. The watcher is bound to
//! 127.0.0.1 only and the sharing side to [::1] only, so Iroh cannot find a direct
//! path around it.

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode,
    endpoint::{PortmapperConfig, presets},
};
use link_screen::{
    Codec, Dialer, FastEvent, FastWatching, Gate, Quality, RefuseReason, ScreenShare, ShareConfig,
    Source, StallReason, WatchError, WatchRequest,
    proto::{FastHeader, FastToSharer, FastToWatcher, MAX_MSG},
    watch_fast,
};
use tokio::net::UdpSocket;

const ALPN: &[u8] = b"evani-link-screen-test/2";

async fn endpoint(bind: &str) -> Endpoint {
    let binding = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr(bind.parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind();
    // A set-up that doesn't finish says so, instead of a test that never ends.
    tokio::time::timeout(Duration::from_secs(10), binding)
        .await
        .unwrap_or_else(|_| panic!("an endpoint on {bind} didn't start in 10 s"))
        .unwrap()
}

/// Waits for `n` pictures, at most `limit`: summaries and notes keep coming while
/// no picture does, so the wait needs an end of its own.
async fn pictures(w: &mut FastWatching, n: usize, limit: Duration) -> Vec<(FastHeader, Vec<u8>)> {
    let until = Instant::now() + limit;
    let mut got = Vec::new();
    while got.len() < n {
        assert!(
            Instant::now() < until,
            "only {} of {n} pictures arrived in {limit:?}",
            got.len()
        );
        if let FastEvent::Picture(h, data) = next(w).await {
            got.push((h, data));
        }
    }
    got
}

fn trust_all() -> Gate {
    Arc::new(|_| Ok(()))
}

fn unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}

/// The sharing side: every connection that comes in is a screen connection.
fn serve(ep: Endpoint, share: ScreenShare) {
    tokio::spawn(async move {
        while let Some(incoming) = ep.accept().await {
            let share = share.clone();
            tokio::spawn(async move {
                if let Ok(conn) = incoming.await {
                    share.handle_fast(conn.remote_id(), conn, None);
                }
            });
        }
    });
}

fn dialer(watcher: &Endpoint, sharer: EndpointId, at: SocketAddr) -> Dialer {
    let watcher = watcher.clone();
    Arc::new(move || {
        let watcher = watcher.clone();
        Box::pin(async move {
            let addr = EndpointAddr::new(sharer).with_ip_addr(at);
            Ok(watcher.connect(addr, ALPN).await?)
        })
    })
}

struct Pair {
    watcher: Endpoint,
    sharer: Endpoint,
    share: ScreenShare,
}

async fn pair(gate: Gate, sharer_bind: &str) -> Pair {
    let watcher = endpoint("127.0.0.1:0").await;
    let sharer = endpoint(sharer_bind).await;
    let share = ScreenShare::new(
        ShareConfig::new(
            "Test PC",
            Source::TestPattern {
                width: 640,
                height: 360,
            },
        ),
        gate,
    );
    serve(sharer.clone(), share.clone());
    Pair {
        watcher,
        sharer,
        share,
    }
}

fn req(codec: Codec) -> WatchRequest {
    WatchRequest {
        codecs: vec![codec],
        max_fps: 60,
        max_width: 1920,
        max_height: 1080,
    }
}

async fn next(w: &mut FastWatching) -> FastEvent {
    tokio::time::timeout(Duration::from_secs(20), w.next())
        .await
        .expect("an event in time")
        .expect("the watch is still open")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pictures_arrive_in_order_with_their_timings() {
    let p = pair(trust_all(), "127.0.0.1:0").await;
    p.share.set_sharing(true);
    let at = p.sharer.bound_sockets()[0];
    let dial = dialer(&p.watcher, p.sharer.id(), at);
    // H.264 only on a graphics card; else picture mode.
    let codec = if link_screen::encode::hardware_h264().is_some() {
        Codec::H264
    } else {
        Codec::Jpeg
    };
    let mut w = watch_fast(dial, &req(codec)).await.unwrap();
    assert_eq!(w.started.codec, codec);
    assert_eq!((w.started.width, w.started.height), (640, 360));
    assert_eq!(p.share.watchers(), vec![p.watcher.id()]);
    let fps = w.started.fps;
    let t0 = Instant::now();
    let mut seqs = Vec::new();
    let mut stats = Vec::new();
    while t0.elapsed() < Duration::from_secs(4) || stats.len() < 2 {
        match next(&mut w).await {
            FastEvent::Picture(h, data) => {
                assert_eq!(h.len as usize, data.len());
                if seqs.is_empty() {
                    assert!(h.key, "the first picture is a key picture");
                }
                assert!(h.captured_unix_us <= h.sent_unix_us);
                seqs.push(h.seq);
            }
            FastEvent::Stats(s) => stats.push(s),
            other => panic!("unexpected {other:?}"),
        }
        assert!(t0.elapsed() < Duration::from_secs(30));
    }
    let secs = t0.elapsed().as_secs_f64();
    // What arrived, before anything is asserted about it.
    eprintln!(
        "{} pictures in {secs:.1} s, {} summaries",
        seqs.len(),
        stats.len()
    );
    for s in &stats {
        eprintln!("  {s:?}");
    }
    assert!(!seqs.is_empty(), "no picture arrived at all");
    assert!(
        seqs.windows(2).all(|s| s[1] > s[0]),
        "pictures come in order: {seqs:?}"
    );
    let last = stats.last().unwrap();
    // One key picture starts the watch; no other is made unless one is asked for
    // (a picture counted as not received would make the next one a key picture).
    let keys: u32 = stats.iter().map(|s| s.keys).sum();
    assert!(
        keys <= 2,
        "key pictures only when asked: {keys} in {secs:.1} s"
    );
    let with_delay: Vec<_> = stats.iter().filter_map(|s| s.latency_ms).collect();
    assert!(
        !with_delay.is_empty(),
        "the delay is known once a ping came back"
    );
    let median = with_delay[with_delay.len() / 2][0];
    eprintln!(
        "{} ({}), asked 60 got {fps}: {} pictures in {secs:.1} s = {:.1} a second; delay median {median:.1} ms; stages capture {:.2} encode {:.2} send {:.2} network {:.2} receive {:.2} ms; {} of {} expected delivered ({:.2}% dropped), round trip {:.2} ms",
        w.started.encoder,
        w.started.codec_string,
        seqs.len(),
        seqs.len() as f64 / secs,
        last.capture_ms,
        last.encode_ms,
        last.send_ms,
        last.network_ms,
        last.receive_ms,
        last.total_delivered,
        last.total_expected,
        last.dropped_share() * 100.0,
        last.rtt_ms
    );
    assert!(
        seqs.len() as f64 / secs >= 10.0,
        "too slow: {} pictures in {secs:.1} s",
        seqs.len()
    );
    assert!((0.0..1000.0).contains(&median), "delay {median} ms");
    assert!(last.total_delivered > 0 && last.total_expected >= last.total_delivered);
    assert_eq!(last.reconnects, 0);
    w.stop().await;
    // The sharing side notices and lets the watcher go.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !p.share.watchers().is_empty() {
        assert!(Instant::now() < deadline, "the watcher is still listed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpaired_computer_gets_no_picture_on_a_screen_connection() {
    let asked = Arc::new(Mutex::new(Vec::<EndpointId>::new()));
    let gate: Gate = {
        let asked = asked.clone();
        Arc::new(move |peer: &EndpointId| {
            asked.lock().unwrap().push(*peer);
            Err((
                RefuseReason::NotPaired,
                "Only your paired computers can see this screen.".into(),
            ))
        })
    };
    let p = pair(gate, "127.0.0.1:0").await;
    // Even with sharing on, the stranger gets a refusal and nothing else.
    p.share.set_sharing(true);
    let at = p.sharer.bound_sockets()[0];
    match watch_fast(dialer(&p.watcher, p.sharer.id(), at), &req(Codec::Jpeg)).await {
        Err(WatchError::Refused { reason, message }) => {
            assert_eq!(reason, RefuseReason::NotPaired);
            assert!(message.contains("paired"), "{message}");
        }
        Err(e) => panic!("expected a refusal, got {e}"),
        Ok(_) => panic!("an unpaired computer must not get pictures"),
    }
    // By hand, to watch the connection itself: the refusal is the only thing sent,
    // no picture stream is ever opened, and the connection is closed.
    let addr = EndpointAddr::new(p.sharer.id()).with_ip_addr(at);
    let conn = p.watcher.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let hello = FastToSharer::Hello {
        req: req(Codec::Jpeg),
    };
    link_proto::write_frame(&mut send, &hello, MAX_MSG)
        .await
        .unwrap();
    let reply: FastToWatcher = link_proto::read_frame(&mut recv, MAX_MSG).await.unwrap();
    assert!(
        matches!(
            reply,
            FastToWatcher::Refused {
                reason: RefuseReason::NotPaired,
                ..
            }
        ),
        "{reply:?}"
    );
    match tokio::time::timeout(Duration::from_secs(3), conn.accept_uni()).await {
        Ok(Ok(_)) => panic!("a picture stream was opened for an unpaired computer"),
        Ok(Err(_)) => {} // the sharing side closed the connection
        Err(_) => panic!("the connection stayed open after the refusal"),
    }
    assert!(p.share.watchers().is_empty(), "never counted as a watcher");
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked, vec![p.watcher.id(), p.watcher.id()]);
}

/// A UDP forwarder between the watcher (IPv4 loopback) and the sharing side (IPv6
/// loopback): it can record every datagram and drop them all.
struct Forwarder {
    /// Where the watcher dials.
    front: SocketAddr,
    cut: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    forwarded: Arc<AtomicU64>,
}

async fn forwarder(sharer: SocketAddr, record: bool) -> Forwarder {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("[::1]:0").await.unwrap());
    let f = Forwarder {
        front: front.local_addr().unwrap(),
        cut: Arc::new(AtomicBool::new(false)),
        seen: Arc::new(Mutex::new(Vec::new())),
        forwarded: Arc::new(AtomicU64::new(0)),
    };
    let client = Arc::new(Mutex::new(None::<SocketAddr>));
    {
        let (front, back, client) = (front.clone(), back.clone(), client.clone());
        let (cut, seen, n) = (f.cut.clone(), f.seen.clone(), f.forwarded.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            while let Ok((len, from)) = front.recv_from(&mut buf).await {
                *client.lock().unwrap() = Some(from);
                if cut.load(Ordering::Relaxed) {
                    continue;
                }
                if record {
                    seen.lock().unwrap().push(buf[..len].to_vec());
                }
                n.fetch_add(len as u64, Ordering::Relaxed);
                let _ = back.send_to(&buf[..len], sharer).await;
            }
        });
    }
    {
        let (cut, seen, n) = (f.cut.clone(), f.seen.clone(), f.forwarded.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            while let Ok((len, _)) = back.recv_from(&mut buf).await {
                if cut.load(Ordering::Relaxed) {
                    continue;
                }
                if record {
                    seen.lock().unwrap().push(buf[..len].to_vec());
                }
                n.fetch_add(len as u64, Ordering::Relaxed);
                let to = *client.lock().unwrap();
                if let Some(to) = to {
                    let _ = front.send_to(&buf[..len], to).await;
                }
            }
        });
    }
    f
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_readable_on_the_wire() {
    let p = pair(trust_all(), "[::1]:0").await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], true).await;
    // JPEG: every picture starts with the same well-known bytes, so they would be
    // easy to find in a datagram if they travelled in the clear.
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    let mut w = watch_fast(dial, &req(Codec::Jpeg)).await.unwrap();
    let pictures: Vec<Vec<u8>> = pictures(&mut w, 12, Duration::from_secs(20))
        .await
        .into_iter()
        .map(|(_, data)| data)
        .collect();
    w.stop().await;
    let seen = f.seen.lock().unwrap().clone();
    let on_the_wire: usize = seen.iter().map(Vec::len).sum();
    let picture_bytes: usize = pictures.iter().map(Vec::len).sum();
    eprintln!(
        "{} datagrams, {on_the_wire} bytes passed the recorder; {} pictures, {picture_bytes} bytes arrived",
        seen.len(),
        pictures.len()
    );
    assert!(
        on_the_wire > picture_bytes,
        "the pictures did travel through the recorder"
    );
    assert_eq!(&pictures[0][..3], &[0xFF, 0xD8, 0xFF], "JPEG pictures");
    // Pieces of the pictures as they arrived: the start (the same in every JPEG),
    // the middle and the end of each.
    let mut pieces: Vec<&[u8]> = Vec::new();
    for d in &pictures {
        assert!(d.len() > 200);
        pieces.push(&d[..24]);
        pieces.push(&d[d.len() / 2..d.len() / 2 + 24]);
        pieces.push(&d[d.len() - 24..]);
    }
    for (i, piece) in pieces.iter().enumerate() {
        let found = seen
            .iter()
            .any(|dgram| dgram.windows(piece.len()).any(|w| w == *piece));
        assert!(
            !found,
            "piece {i} of a picture is readable in a datagram: not encrypted"
        );
    }
    // The stream's own words are not readable either.
    for word in [&b"JFIF"[..], b"on the processor"] {
        let found = seen
            .iter()
            .any(|dgram| dgram.windows(word.len()).any(|w| w == word));
        assert!(!found, "{:?} is readable", String::from_utf8_lossy(word));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_five_second_drop_resumes_on_a_fresh_key_picture() {
    let p = pair(trust_all(), "[::1]:0").await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], false).await;
    // H.264 only on a graphics card; else picture mode.
    let codec = if link_screen::encode::hardware_h264().is_some() {
        Codec::H264
    } else {
        Codec::Jpeg
    };
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    let mut w = watch_fast(dial, &req(codec)).await.unwrap();
    pictures(&mut w, 20, Duration::from_secs(20)).await;

    // The network between the two goes away for five seconds.
    f.cut.store(true, Ordering::Relaxed);
    let cut_at = Instant::now();
    let mut stalled_after = None;
    let mut during = 0;
    while cut_at.elapsed() < Duration::from_secs(5) {
        let left = Duration::from_secs(5).saturating_sub(cut_at.elapsed());
        match tokio::time::timeout(left, w.next()).await {
            Err(_) => break,
            Ok(None) => panic!("the watch ended during the drop"),
            Ok(Some(FastEvent::Stalled { .. })) => {
                stalled_after.get_or_insert(cut_at.elapsed());
            }
            Ok(Some(FastEvent::Picture(..))) => {
                // Only what was already here when the cut came.
                assert!(
                    cut_at.elapsed() < Duration::from_millis(500),
                    "a picture arrived {:?} into the drop",
                    cut_at.elapsed()
                );
                during += 1;
            }
            Ok(Some(FastEvent::Stats(_))) => {}
            Ok(Some(other)) => panic!("unexpected {other:?} during the drop"),
        }
    }
    let stalled_after = stalled_after.expect("the watch noticed the drop");
    assert!(
        stalled_after < Duration::from_secs(3),
        "noticed after {stalled_after:?}"
    );

    // The network is back.
    let back_unix_us = unix_us();
    let back_at = Instant::now();
    f.cut.store(false, Ordering::Relaxed);
    let mut resumed = false;
    let mut after = Vec::new();
    let mut first_after = None;
    while after.len() < 20 {
        match next(&mut w).await {
            FastEvent::Stalled { .. } | FastEvent::Stats(_) => {}
            FastEvent::Resumed { started, changed } => {
                assert!(!changed, "the same picture size and encoding as before");
                assert_eq!((started.width, started.height), (640, 360));
                resumed = true;
            }
            FastEvent::Picture(h, _) => {
                assert!(resumed, "pictures only after the connection is back");
                if after.is_empty() {
                    first_after = Some(back_at.elapsed());
                    assert!(h.key, "pictures start again with a key picture");
                }
                assert!(
                    h.captured_unix_us >= back_unix_us,
                    "an old picture was delivered after the drop: captured {} ms before the network came back",
                    (back_unix_us - h.captured_unix_us) / 1000
                );
                after.push(h.seq);
            }
            FastEvent::Ended { reason, message } => {
                panic!("the watch ended instead of reconnecting: {reason:?} {message}")
            }
        }
        assert!(
            back_at.elapsed() < Duration::from_secs(20),
            "pictures didn't come back"
        );
    }
    let first_after = first_after.unwrap();
    eprintln!(
        "a 5 s drop: noticed after {stalled_after:?} ({during} pictures still arrived at its start), pictures back {first_after:?} after the network returned, starting with a key picture"
    );
    assert!(
        first_after < Duration::from_secs(4),
        "pictures came back only {first_after:?} after the network"
    );
    assert!(after.windows(2).all(|s| s[1] > s[0]), "in order: {after:?}");
    // One watcher, as before: the old watch on the sharing side made way.
    assert_eq!(p.share.watchers(), vec![p.watcher.id()]);
    w.stop().await;
}

// ---------------------------------------------------------------------------
// Link blips: a link that is "not ready" for a while does not end a watch
// ---------------------------------------------------------------------------

/// What the sharing side's gate answers, changed while a test runs.
const READY: u8 = 0;
const LINK_NOT_READY: u8 = 1;
const NOT_SAME_NETWORK: u8 = 2;
const NOT_PAIRED: u8 = 3;

fn switchable_gate(mode: Arc<std::sync::atomic::AtomicU8>) -> Gate {
    Arc::new(move |_| match mode.load(Ordering::Relaxed) {
        READY => Ok(()),
        LINK_NOT_READY => Err((RefuseReason::LinkNotReady, "link isn't ready".to_string())),
        NOT_SAME_NETWORK => Err((RefuseReason::NotSameNetwork, "not same network".to_string())),
        _ => Err((RefuseReason::NotPaired, "not paired".to_string())),
    })
}

async fn pair_with_wait(gate: Gate, sharer_bind: &str, link_wait: Duration) -> Pair {
    let watcher = endpoint("127.0.0.1:0").await;
    let sharer = endpoint(sharer_bind).await;
    let mut cfg = ShareConfig::new(
        "Test PC",
        Source::TestPattern {
            width: 640,
            height: 360,
        },
    );
    cfg.link_wait = link_wait;
    let share = ScreenShare::new(cfg, gate);
    serve(sharer.clone(), share.clone());
    Pair {
        watcher,
        sharer,
        share,
    }
}

/// Notes a stall reason (once in a row); a watch that ends in a blip fails the test.
fn note(e: &FastEvent, reasons: &mut Vec<StallReason>) {
    match e {
        FastEvent::Stalled { reason, .. } => {
            if reasons.last() != Some(reason) {
                reasons.push(*reason);
            }
        }
        FastEvent::Ended { reason, message } => {
            panic!("the watch ended in a link blip: {reason:?} {message}")
        }
        _ => {}
    }
}

/// Drops the network for `cut`, keeps the sharing side's link answering `during`
/// for `refused_for` more after the network is back, then lets it be ready. The
/// viewer never asks again by itself: the one `FastWatching` has to carry on.
/// Returns the reasons it was told about.
async fn blip(during: u8, cut: Duration, refused_for: Duration) -> Vec<StallReason> {
    let mode = Arc::new(std::sync::atomic::AtomicU8::new(READY));
    let p = pair_with_wait(
        switchable_gate(mode.clone()),
        "[::1]:0",
        Duration::from_millis(300),
    )
    .await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], false).await;
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    let mut w = watch_fast(dial, &req(Codec::Jpeg)).await.unwrap();
    pictures(&mut w, 10, Duration::from_secs(20)).await;

    // The link goes: the network is cut and the sharing side's view says `during`.
    mode.store(during, Ordering::Relaxed);
    f.cut.store(true, Ordering::Relaxed);
    let mut reasons: Vec<StallReason> = Vec::new();
    let until = Instant::now() + cut;
    while Instant::now() < until {
        if let Ok(Some(e)) = tokio::time::timeout(until - Instant::now(), w.next()).await {
            note(&e, &mut reasons);
        }
    }
    // The network is back, but the sharing side's link is still not ready.
    f.cut.store(false, Ordering::Relaxed);
    let until = Instant::now() + refused_for;
    while Instant::now() < until {
        if let Ok(Some(e)) = tokio::time::timeout(until - Instant::now(), w.next()).await {
            note(&e, &mut reasons);
        }
    }
    // The link is ready again.
    mode.store(READY, Ordering::Relaxed);
    let back_unix_us = unix_us();
    let mut resumed = false;
    let mut after = 0;
    let back_at = Instant::now();
    while after < 10 {
        assert!(
            back_at.elapsed() < Duration::from_secs(20),
            "the watch didn't come back by itself"
        );
        match next(&mut w).await {
            FastEvent::Resumed { .. } => resumed = true,
            FastEvent::Picture(h, _) if resumed => {
                if after == 0 {
                    assert!(h.key, "pictures start again with a key picture");
                }
                assert!(h.captured_unix_us >= back_unix_us, "an old picture");
                after += 1;
            }
            e => note(&e, &mut reasons),
        }
    }
    w.stop().await;
    reasons
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_is_not_ready_for_a_while_does_not_end_the_watch() {
    let reasons = blip(
        LINK_NOT_READY,
        Duration::from_secs(2),
        Duration::from_secs(4),
    )
    .await;
    eprintln!("link blip, stall reasons told to the viewer: {reasons:?}");
    assert!(
        reasons.contains(&StallReason::LinkNotReady),
        "the viewer is told the link isn't ready: {reasons:?}"
    );
}

/// 0.4.1 sharing sides answered `NotSameNetwork` while their view of the link
/// caught up; a watch that was already running treats it as a blip too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_not_same_network_answer_during_a_blip_does_not_end_a_running_watch() {
    let reasons = blip(
        NOT_SAME_NETWORK,
        Duration::from_secs(2),
        Duration::from_secs(3),
    )
    .await;
    assert!(reasons.contains(&StallReason::LinkNotReady), "{reasons:?}");
}

/// A settings answer is still final: the person has to change something.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_that_is_no_longer_paired_still_ends_the_watch() {
    let mode = Arc::new(std::sync::atomic::AtomicU8::new(READY));
    let p = pair_with_wait(
        switchable_gate(mode.clone()),
        "[::1]:0",
        Duration::from_millis(300),
    )
    .await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], false).await;
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    let mut w = watch_fast(dial, &req(Codec::Jpeg)).await.unwrap();
    pictures(&mut w, 5, Duration::from_secs(20)).await;
    mode.store(NOT_PAIRED, Ordering::Relaxed);
    f.cut.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    f.cut.store(false, Ordering::Relaxed);
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(Instant::now() < until, "the watch never ended");
        if let FastEvent::Ended { message, .. } = next(&mut w).await {
            assert!(message.contains("not paired"), "{message}");
            break;
        }
    }
}

/// The sharing side waits a few seconds for a link that is only reconnecting, so
/// a first request that arrives mid-blip is served, not refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sharing_side_waits_a_moment_for_a_link_that_is_coming_back() {
    let mode = Arc::new(std::sync::atomic::AtomicU8::new(LINK_NOT_READY));
    let p = pair_with_wait(
        switchable_gate(mode.clone()),
        "[::1]:0",
        Duration::from_secs(4),
    )
    .await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], false).await;
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    let m = mode.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        m.store(READY, Ordering::Relaxed);
    });
    let began = Instant::now();
    let mut w = watch_fast(dial, &req(Codec::Jpeg)).await.unwrap();
    assert!(
        began.elapsed() >= Duration::from_millis(1000),
        "it waited for the link: {:?}",
        began.elapsed()
    );
    pictures(&mut w, 3, Duration::from_secs(10)).await;
    w.stop().await;
}

/// ...and a link that stays not ready is answered `LinkNotReady` (retryable), never
/// `NotSameNetwork`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_stays_not_ready_is_refused_as_link_not_ready() {
    let mode = Arc::new(std::sync::atomic::AtomicU8::new(LINK_NOT_READY));
    let p = pair_with_wait(switchable_gate(mode), "[::1]:0", Duration::from_millis(400)).await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], false).await;
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    match watch_fast(dial, &req(Codec::Jpeg)).await {
        Err(WatchError::Refused { reason, .. }) => {
            assert_eq!(reason, RefuseReason::LinkNotReady);
            assert!(reason.is_retryable());
        }
        other => panic!(
            "expected a LinkNotReady refusal, got {:?}",
            other.map(|_| ())
        ),
    }
}

/// The sharing side ends the pictures to start them again (its picture quality
/// changed): the viewer carries on by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_on_the_sharing_side_resumes_without_a_new_request() {
    let p = pair(trust_all(), "[::1]:0").await;
    p.share.set_sharing(true);
    let f = forwarder(p.sharer.bound_sockets()[0], false).await;
    let dial = dialer(&p.watcher, p.sharer.id(), f.front);
    let mut w = watch_fast(dial, &req(Codec::Jpeg)).await.unwrap();
    pictures(&mut w, 5, Duration::from_secs(10)).await;
    p.share.set_quality(Quality::LowDelay);
    let mut reasons = Vec::new();
    let mut resumed = false;
    let mut after = 0;
    let until = Instant::now() + Duration::from_secs(20);
    while after < 5 {
        assert!(Instant::now() < until, "the watch didn't resume");
        match next(&mut w).await {
            FastEvent::Stalled { reason, .. } => reasons.push(reason),
            FastEvent::Resumed { .. } => resumed = true,
            FastEvent::Picture(..) if resumed => after += 1,
            FastEvent::Ended { reason, message } => {
                panic!("a restart ended the watch: {reason:?} {message}")
            }
            _ => {}
        }
    }
    assert!(
        reasons.contains(&StallReason::SenderRestarted),
        "{reasons:?}"
    );
    w.stop().await;
}
