//! Screen sharing end to end on this PC, over a real QUIC connection between two
//! Iroh endpoints on 127.0.0.1: one shares a synthetic test pattern (nothing real
//! is captured), the other probes and watches.
//!
//! | Test | Checks |
//! |---|---|
//! | `sharing_is_off_by_default` | a new share says "not sharing" and refuses to be watched |
//! | `unpaired_computer_is_refused_before_any_picture` | the gate's refusal comes first, no picture follows |
//! | `jpeg_pictures_keep_updating` / `h264_pictures_keep_updating` | pictures arrive in order, change, at a good rate and latency |
//! | `an_interrupted_watch_loses_no_picture` | a `next` that is dropped half-way through a picture loses nothing: every picture still arrives whole and in order |
//! | `a_key_picture_comes_when_asked` | `request_key` gets a key picture within a few pictures |
//! | `turning_sharing_off_ends_the_pictures` | the watcher gets `Ended(SharingStopped)` |
//! | `announcements_reach_the_hook` | "I started sharing" reaches the other side |

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode,
    endpoint::{Connection, PortmapperConfig, presets},
};
use link_proto::StreamKind;
use link_screen::{
    Codec, EndReason, Gate, ProbeAnswer, RefuseReason, ScreenShare, ShareConfig, ShareStatus,
    Source, WatchError, WatchEvent, WatchRequest,
};

const ALPN: &[u8] = b"evani-link-screen-test/1";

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

fn addr_of(ep: &Endpoint) -> EndpointAddr {
    let mut a = EndpointAddr::new(ep.id());
    for s in ep.bound_sockets() {
        a = a.with_ip_addr(s);
    }
    a
}

/// The sharing side's stream router: the first byte says the stream kind, as on
/// the real link.
fn serve(conn: Connection, share: ScreenShare) {
    tokio::spawn(async move {
        let peer = conn.remote_id();
        while let Ok((send, mut recv)) = conn.accept_bi().await {
            let mut b = [0u8; 1];
            if recv.read_exact(&mut b).await.is_err() {
                continue;
            }
            assert_eq!(b[0], StreamKind::Screen as u8);
            share.handle(peer, send, recv);
        }
    });
}

struct Pair {
    _a: Endpoint,
    _b: Endpoint,
    /// The watcher's connection to the sharing side.
    to_sharer: Connection,
    share: ScreenShare,
    watcher_id: EndpointId,
}

async fn pair(gate: Gate) -> Pair {
    let a = endpoint().await;
    let b = endpoint().await;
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
    let b2 = b.clone();
    let accept = tokio::spawn(async move { b2.accept().await.unwrap().await.unwrap() });
    let to_sharer = a.connect(addr_of(&b), ALPN).await.unwrap();
    let sharer_side = accept.await.unwrap();
    serve(sharer_side, share.clone());
    Pair {
        watcher_id: a.id(),
        _a: a,
        _b: b,
        to_sharer,
        share,
    }
}

fn trust_all() -> Gate {
    Arc::new(|_| Ok(()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharing_is_off_by_default() {
    let p = pair(trust_all()).await;
    assert!(!p.share.sharing());
    match link_screen::probe(&p.to_sharer).await.unwrap() {
        ProbeAnswer::Status(s) => {
            assert!(!s.sharing);
            assert_eq!(s.name, "Test PC");
        }
        other => panic!("expected a status, got {other:?}"),
    }
    match link_screen::watch(&p.to_sharer, &WatchRequest::default()).await {
        Err(WatchError::Refused { reason, message }) => {
            assert_eq!(reason, RefuseReason::NotSharing);
            assert!(message.contains("Share this screen"), "{message}");
        }
        Err(e) => panic!("expected a refusal, got {e}"),
        Ok(_) => panic!("watching must be refused while sharing is off"),
    }
    assert!(p.share.watchers().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpaired_computer_is_refused_before_any_picture() {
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
    let p = pair(gate).await;
    p.share.set_sharing(true);
    // Even with sharing on, the stranger learns nothing and gets no picture.
    match link_screen::probe(&p.to_sharer).await.unwrap() {
        ProbeAnswer::Refused { reason, .. } => assert_eq!(reason, RefuseReason::NotPaired),
        other => panic!("expected a refusal, got {other:?}"),
    }
    match link_screen::watch(&p.to_sharer, &WatchRequest::default()).await {
        Err(WatchError::Refused { reason, .. }) => assert_eq!(reason, RefuseReason::NotPaired),
        Err(e) => panic!("expected a refusal, got {e}"),
        Ok(_) => panic!("an unpaired computer must not get pictures"),
    }
    assert!(p.share.watchers().is_empty(), "never counted as a watcher");
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked, vec![p.watcher_id, p.watcher_id]);
}

async fn pictures_keep_updating(codec: Codec) {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let req = WatchRequest {
        codecs: vec![codec],
        max_fps: 30,
        max_width: 1920,
        max_height: 1080,
    };
    let mut w = link_screen::watch(&p.to_sharer, &req).await.unwrap();
    assert_eq!(w.started.codec, codec);
    assert_eq!((w.started.width, w.started.height), (640, 360));
    assert_eq!(p.share.watchers(), vec![p.watcher_id]);
    let t0 = Instant::now();
    let mut seqs = Vec::new();
    let mut lat = Vec::new();
    let mut distinct = std::collections::HashSet::new();
    let mut keys = 0;
    while seqs.len() < 45 {
        match w.next().await.expect("more pictures").unwrap() {
            WatchEvent::Picture(h, data) => {
                assert_eq!(h.len as usize, data.len());
                assert_eq!((h.width, h.height), (640, 360));
                if seqs.is_empty() {
                    assert!(h.key, "the first picture is a key picture");
                }
                if h.key {
                    keys += 1;
                }
                match codec {
                    Codec::Jpeg => assert_eq!(&data[..2], &[0xFF, 0xD8]),
                    Codec::H264 => assert_eq!(&data[..3], &[0, 0, 0]),
                }
                seqs.push(h.seq);
                lat.push(now_ms().saturating_sub(h.captured_unix_ms));
                distinct.insert(blake_ish(&data));
            }
            WatchEvent::Ended { message, .. } => panic!("ended early: {message}"),
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    let fps = (seqs.len() - 1) as f64 / secs;
    lat.sort();
    let median = lat[lat.len() / 2];
    eprintln!(
        "{codec:?}: {} pictures in {secs:.2} s = {fps:.1} per second; capture-to-arrival median {median} ms, max {} ms; {keys} key",
        seqs.len(),
        lat[lat.len() - 1]
    );
    assert!(
        seqs.windows(2).all(|s| s[1] == s[0] + 1),
        "in order, none lost: {seqs:?}"
    );
    assert!(distinct.len() > seqs.len() / 2, "the pictures change");
    assert!(fps >= 10.0, "too slow: {fps:.1} pictures a second");
    assert!(median < 200, "capture-to-arrival median {median} ms");
    w.stop().await;
    // The sharing side notices and lets the watcher go.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !p.share.watchers().is_empty() {
        assert!(Instant::now() < deadline, "the watcher is still listed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn blake_ish(data: &[u8]) -> u64 {
    // A cheap fingerprint (FNV-1a) to tell pictures apart.
    data.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100000001b3)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jpeg_pictures_keep_updating() {
    pictures_keep_updating(Codec::Jpeg).await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h264_pictures_keep_updating() {
    if link_screen::encode::hardware_h264().is_none() {
        eprintln!("skipped: no graphics card H.264 encoder here (picture mode)");
        return;
    }
    pictures_keep_updating(Codec::H264).await;
}

fn request(codec: Codec) -> WatchRequest {
    WatchRequest {
        codecs: vec![codec],
        max_fps: 30,
        max_width: 1920,
        max_height: 1080,
    }
}

/// A watch whose `next` is given up again and again before it answers (as when it
/// is one arm of a `select!` and another arm wins) still gets every picture whole
/// and in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_watch_loses_no_picture() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let mut w = link_screen::watch(&p.to_sharer, &request(Codec::Jpeg))
        .await
        .unwrap();
    let mut seqs = Vec::new();
    let mut interrupted = 0u32;
    let deadline = Instant::now() + Duration::from_secs(30);
    while seqs.len() < 40 {
        assert!(Instant::now() < deadline, "only {} pictures", seqs.len());
        // A JPEG of this size is many packets: some of these waits end with half
        // of one read.
        let wait = Duration::from_micros(200 + (interrupted as u64 % 8) * 400);
        match tokio::time::timeout(wait, w.next()).await {
            Err(_) => interrupted += 1,
            Ok(Some(Ok(WatchEvent::Picture(h, data)))) => {
                assert_eq!(h.len as usize, data.len());
                assert_eq!(&data[..2], &[0xFF, 0xD8], "picture {} starts", h.seq);
                assert_eq!(
                    &data[data.len() - 2..],
                    &[0xFF, 0xD9],
                    "picture {} ends",
                    h.seq
                );
                seqs.push(h.seq);
            }
            Ok(other) => panic!("the watch ended: {other:?}"),
        }
    }
    eprintln!("{} pictures, interrupted {interrupted} times", seqs.len());
    assert!(interrupted >= 40, "interrupted only {interrupted} times");
    assert!(
        seqs.windows(2).all(|s| s[1] == s[0] + 1),
        "in order, none lost: {seqs:?}"
    );
    w.stop().await;
}

/// Asking for a key picture gets one soon, long before the encoder would add one
/// by itself.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_picture_comes_when_asked() {
    if link_screen::encode::hardware_h264().is_none() {
        eprintln!("skipped: no graphics card H.264 encoder here (picture mode)");
        return;
    }
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let mut w = link_screen::watch(&p.to_sharer, &request(Codec::H264))
        .await
        .unwrap();
    let mut keys = Vec::new();
    for n in 1..=30u32 {
        match w.next().await.expect("more pictures").unwrap() {
            WatchEvent::Picture(h, _) if h.key => keys.push(n),
            WatchEvent::Picture(..) => {}
            WatchEvent::Ended { message, .. } => panic!("ended early: {message}"),
        }
        if n == 8 {
            w.request_key().await.unwrap();
        }
    }
    eprintln!("key pictures at {keys:?} of 30 (asked after picture 8)");
    assert_eq!(keys.first(), Some(&1), "the first picture is a key picture");
    assert!(
        keys.iter().any(|n| (9..=20).contains(n)),
        "no key picture soon after asking: {keys:?}"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_sharing_off_ends_the_pictures() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let req = WatchRequest {
        codecs: vec![Codec::Jpeg],
        ..WatchRequest::default()
    };
    let mut w = link_screen::watch(&p.to_sharer, &req).await.unwrap();
    for _ in 0..3 {
        assert!(matches!(
            w.next().await.unwrap().unwrap(),
            WatchEvent::Picture(..)
        ));
    }
    p.share.set_sharing(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match w.next().await.expect("an end message").unwrap() {
            WatchEvent::Picture(..) => assert!(Instant::now() < deadline),
            WatchEvent::Ended { reason, message } => {
                assert_eq!(reason, EndReason::SharingStopped);
                assert!(message.contains("stopped sharing"), "{message}");
                break;
            }
        }
    }
    assert!(w.next().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcements_reach_the_hook() {
    // Here the watcher's side is the one that gets told.
    let p = pair(trust_all()).await;
    let heard = Arc::new(Mutex::new(Vec::<ShareStatus>::new()));
    {
        let heard = heard.clone();
        p.share
            .on_announce(Arc::new(move |_, st| heard.lock().unwrap().push(st)));
    }
    let st = ShareStatus {
        sharing: true,
        name: "Omen 16".into(),
        width: 1920,
        height: 1080,
        codecs: vec![Codec::H264, Codec::Jpeg],
    };
    link_screen::announce(&p.to_sharer, &st).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while heard.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(heard.lock().unwrap()[0], st);
}

/// Opt-in: H.264 and JPEG speed at 1080p (`cargo test -p link-screen -- --ignored`).
#[test]
#[ignore = "speed check; run by hand"]
fn encode_speed_at_1080p() {
    use link_screen::capture::{Capturer, TestPattern};
    for codec in link_screen::encode::available() {
        let mut p = TestPattern::new(1920, 1080);
        let mut e = link_screen::encode::new_encoder(codec, 1920, 1080, 30).unwrap();
        let frames: Vec<_> = (0..60).map(|_| p.capture().unwrap().clone()).collect();
        let t0 = Instant::now();
        let mut bytes = 0;
        for f in &frames {
            if let Some(x) = e.encode(f).unwrap() {
                bytes += x.data.len();
            }
        }
        let per = t0.elapsed() / 60;
        eprintln!(
            "{codec:?} 1920x1080: {per:?} a picture to encode, {} KB a picture",
            bytes / 60 / 1024
        );
    }
}

/// Opt-in: the real screen can be captured (in memory only; nothing is saved).
#[test]
#[ignore = "touches the real screen; run by hand"]
fn real_screen_capture_works() {
    let mut c = link_screen::capture::open(&Source::Screen).unwrap();
    let t0 = Instant::now();
    let mut size = (0, 0);
    for _ in 0..30 {
        let f = c.capture().unwrap();
        size = (f.width, f.height);
        assert_eq!(f.data.len(), f.stride * f.height as usize);
    }
    eprintln!(
        "{}: {}x{}, {:?} a picture",
        c.method(),
        size.0,
        size.1,
        t0.elapsed() / 30
    );
    assert!(size.0 > 0 && size.1 > 0);
}
