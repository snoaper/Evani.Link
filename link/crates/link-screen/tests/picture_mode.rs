//! Picture mode end to end: a sharing computer whose graphics card has no H.264
//! encoder (forced here with the test hook `EVANI_LINK_TEST_NO_HW_ENCODER`, so it runs
//! the same on every PC) and a viewer that asks for video first.
//!
//! | Checks |
//! |---|
//! | the computer offers only pictures (`codecs` `["jpeg"]`) and says why in one plain line |
//! | on a screen connection of its own (0.4.0 and later) the watch starts in picture mode: `Started` says JPEG, on the processor, not the card, and JPEG pictures arrive and change |
//! | on the link's own stream (the way computers before 0.4.0 watch) the same |
//! | a viewer that shows only H.264 is refused plainly, never sent a software encoder's video |
//!
//! The viewer's side is the same code as in 0.6.2 (watch.rs, fast.rs and proto.rs
//! didn't change), so an older computer watches a computer in picture mode as this
//! test does. Nothing real is captured: the sharing side shows a test pattern.
//!
//! One test in this program: the hook is set before anything else runs.

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode,
    endpoint::{Connection, PortmapperConfig, presets},
};
use link_proto::StreamKind;
use link_screen::{
    Codec, Dialer, FastEvent, Gate, RefuseReason, ScreenShare, ShareConfig, Source, WatchError,
    WatchEvent, WatchRequest, encode, watch_fast,
};

const FAST_ALPN: &[u8] = b"evani-link-screen-test/2";
const LINK_ALPN: &[u8] = b"evani-link-screen-test/1";

async fn endpoint(alpn: &[u8]) -> Endpoint {
    let binding = Endpoint::builder(presets::Minimal)
        .alpns(vec![alpn.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind();
    tokio::time::timeout(Duration::from_secs(10), binding)
        .await
        .expect("an endpoint starts in 10 s")
        .unwrap()
}

fn addr_of(ep: &Endpoint) -> EndpointAddr {
    let mut a = EndpointAddr::new(ep.id());
    for s in ep.bound_sockets() {
        a = a.with_ip_addr(s);
    }
    a
}

fn share() -> ScreenShare {
    let gate: Gate = Arc::new(|_| Ok(()));
    let s = ScreenShare::new(
        ShareConfig::new(
            "Test PC",
            Source::TestPattern {
                width: 640,
                height: 360,
            },
        ),
        gate,
    );
    s.set_sharing(true);
    s
}

/// What a viewer asks for: video first, pictures as well (every Evani viewer does).
fn video_first() -> WatchRequest {
    WatchRequest {
        codecs: vec![Codec::H264, Codec::Jpeg],
        max_fps: 30,
        max_width: 1920,
        max_height: 1080,
    }
}

fn is_jpeg(data: &[u8]) -> bool {
    data.len() > 4 && data[..2] == [0xFF, 0xD8] && data[data.len() - 2..] == [0xFF, 0xD9]
}

#[test]
fn a_computer_without_a_video_chip_shares_in_picture_mode() {
    // SAFETY: the only test in this program, before any thread of its own starts.
    unsafe { std::env::set_var(encode::NO_HARDWARE_ENV, "1") };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            what_it_offers();
            on_a_screen_connection().await;
            on_the_links_own_stream().await;
        });
}

fn what_it_offers() {
    assert_eq!(encode::hardware_h264(), None);
    assert_eq!(encode::available(), vec![Codec::Jpeg]);
    assert_eq!(
        encode::choose(&[Codec::H264, Codec::Jpeg]),
        Some(Codec::Jpeg)
    );
    assert_eq!(encode::picture_mode(), Some(encode::PICTURE_MODE_NO_CHIP));
    assert!(encode::new_encoder(Codec::H264, 640, 360, 30).is_err());
    let st = share().status();
    assert_eq!(st.codecs, vec![Codec::Jpeg], "only pictures are offered");
    eprintln!("offers {:?}: {}", st.codecs, encode::PICTURE_MODE_NO_CHIP);
}

/// 0.4.0 and later: pictures on a screen connection of their own.
async fn on_a_screen_connection() {
    let sharer = endpoint(FAST_ALPN).await;
    let watcher = endpoint(FAST_ALPN).await;
    let s = share();
    {
        let (ep, s) = (sharer.clone(), s.clone());
        tokio::spawn(async move {
            while let Some(incoming) = ep.accept().await {
                let s = s.clone();
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        s.handle_fast(conn.remote_id(), conn, None);
                    }
                });
            }
        });
    }
    let (id, at) = (sharer.id(), sharer.bound_sockets()[0]);
    let dial: Dialer = {
        let watcher = watcher.clone();
        Arc::new(move || {
            let watcher = watcher.clone();
            Box::pin(async move {
                Ok(watcher
                    .connect(EndpointAddr::new(id).with_ip_addr(at), FAST_ALPN)
                    .await?)
            })
        })
    };
    let mut w = watch_fast(dial.clone(), &video_first()).await.unwrap();
    eprintln!("screen connection: started {:?}", w.started);
    assert_eq!(w.started.codec, Codec::Jpeg, "picture mode from the start");
    assert!(!w.started.hardware);
    assert_eq!(w.started.encoder, "JPEG on the processor");
    assert_eq!(w.started.codec_string, "");
    assert_eq!((w.started.width, w.started.height), (640, 360));
    let until = Instant::now() + Duration::from_secs(30);
    let mut seen = std::collections::HashSet::new();
    let mut n = 0;
    while n < 20 {
        assert!(Instant::now() < until, "only {n} pictures arrived");
        let ev = tokio::time::timeout(Duration::from_secs(20), w.next())
            .await
            .expect("an event in time")
            .expect("the watch is still open");
        if let FastEvent::Picture(h, data) = ev {
            assert_eq!(h.len as usize, data.len());
            assert!(is_jpeg(&data), "picture {} is a whole JPEG", h.seq);
            seen.insert(data.len() * 131 + data[data.len() / 3] as usize);
            n += 1;
        }
    }
    assert!(seen.len() > 1, "the pictures change");
    eprintln!("screen connection: {n} JPEG pictures arrived");
    w.stop().await;

    // A viewer that shows only video is told plainly; nothing else is tried.
    let only_video = WatchRequest {
        codecs: vec![Codec::H264],
        ..video_first()
    };
    match watch_fast(dial, &only_video).await {
        Err(WatchError::Refused { reason, message }) => {
            assert_eq!(reason, RefuseReason::NoCodec, "{message}");
        }
        Err(e) => panic!("expected a refusal, got {e}"),
        Ok(_) => panic!("no video without the card's encoder"),
    }
}

/// Computers before 0.4.0: pictures on a stream of the link itself.
async fn on_the_links_own_stream() {
    let a = endpoint(LINK_ALPN).await;
    let b = endpoint(LINK_ALPN).await;
    let s = share();
    let b2 = b.clone();
    let accept = tokio::spawn(async move { b2.accept().await.unwrap().await.unwrap() });
    let to_sharer: Connection = a.connect(addr_of(&b), LINK_ALPN).await.unwrap();
    let sharer_side = accept.await.unwrap();
    {
        let s = s.clone();
        tokio::spawn(async move {
            let peer = sharer_side.remote_id();
            while let Ok((send, mut recv)) = sharer_side.accept_bi().await {
                let mut k = [0u8; 1];
                if recv.read_exact(&mut k).await.is_err() {
                    continue;
                }
                assert_eq!(k[0], StreamKind::Screen as u8);
                s.handle(peer, send, recv);
            }
        });
    }
    let mut w = link_screen::watch(&to_sharer, &video_first())
        .await
        .unwrap();
    eprintln!("link stream: started {:?}", w.started);
    assert_eq!(w.started.codec, Codec::Jpeg, "picture mode from the start");
    assert_eq!(w.started.codec_string, "");
    let mut n = 0;
    while n < 10 {
        match w.next().await.expect("more pictures").unwrap() {
            WatchEvent::Picture(h, data) => {
                assert_eq!(h.len as usize, data.len());
                assert!(is_jpeg(&data), "picture {} is a whole JPEG", h.seq);
                n += 1;
            }
            WatchEvent::Ended { message, .. } => panic!("ended early: {message}"),
        }
    }
    eprintln!("link stream: {n} JPEG pictures arrived");
    w.stop().await;
    drop((a, b));
}
