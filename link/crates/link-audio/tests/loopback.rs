//! Microphone sharing end to end on this PC, over real QUIC connections between two Iroh
//! endpoints on 127.0.0.1. The lending side lends a synthetic test tone: no microphone is ever
//! opened.
//!
//! | Test | Checks |
//! |---|---|
//! | `lending_is_off_by_default` | a new share says "not lent" and refuses to be listened to |
//! | `an_untrusted_computer_is_refused_first` | the gate's refusal comes before any sound |
//! | `not_lent_to_this_computer_is_refused` | the lend hook's sentence, `not_sharing`, no sound |
//! | `sound_arrives_paced_and_in_order` | chunks of 960 samples, numbered, at about 50 a second |
//! | `switching_off_ends_the_sound_at_once` | the listener gets `ended` `sharing_stopped` |
//! | `a_revoke_ends_only_that_listener_with_the_hooks_words` | `revoke` ends with the lend sentence |
//! | `stopping_closes_the_microphone` | the listener list empties when the listener stops |
//! | `announcements_reach_the_hook` | "I now lend you my microphone" reaches the other side |

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode,
    endpoint::{Connection, PortmapperConfig, presets},
};
use link_audio::{
    FRAME_SAMPLES, ListenError, ListenEvent, ListenRequest, MicConfig, MicProbe, MicShare,
    MicSource, MicStatus, PCM_FRAME_BYTES,
};
use link_proto::StreamKind;
use link_screen::{EndReason, Gate, RefuseReason};

const LINK: &[u8] = b"evani-link-audio-test-link/1";
const AUDIO: &[u8] = b"evani-link-audio-test/1";

async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .alpns(vec![LINK.to_vec(), AUDIO.to_vec()])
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

struct Pair {
    a: Endpoint,
    b: Endpoint,
    /// The listener's link to the lending side.
    link: Connection,
    share: MicShare,
}

impl Pair {
    /// A microphone connection of its own, as the agent's dialler makes one.
    async fn dial(&self) -> Connection {
        self.a.connect(addr_of(&self.b), AUDIO).await.unwrap()
    }
}

/// The lending side's router: link streams by their first byte, microphone connections to the
/// share, as on the real link.
async fn pair(gate: Gate) -> Pair {
    let a = endpoint().await;
    let b = endpoint().await;
    let share = MicShare::new(
        MicConfig::new("Test PC", MicSource::TestTone { hz: 440 }),
        gate,
    );
    let b2 = b.clone();
    let s2 = share.clone();
    tokio::spawn(async move {
        while let Some(incoming) = b2.accept().await {
            let Ok(conn) = incoming.await else { continue };
            let peer = conn.remote_id();
            if conn.alpn() == AUDIO {
                s2.handle_conn(peer, conn, None);
                continue;
            }
            let s3 = s2.clone();
            tokio::spawn(async move {
                while let Ok((send, mut recv)) = conn.accept_bi().await {
                    let mut k = [0u8; 1];
                    if recv.read_exact(&mut k).await.is_err() {
                        continue;
                    }
                    assert_eq!(k[0], StreamKind::Audio as u8);
                    s3.handle(peer, send, recv);
                }
            });
        }
    });
    let link = a.connect(addr_of(&b), LINK).await.unwrap();
    Pair { a, b, link, share }
}

fn trust_all() -> Gate {
    Arc::new(|_| Ok(()))
}

async fn next_chunk(l: &mut link_audio::Listening) -> link_audio::Chunk {
    match tokio::time::timeout(Duration::from_secs(5), l.next()).await {
        Ok(Some(ListenEvent::Chunk(c))) => c,
        other => panic!("expected a chunk, got {other:?}"),
    }
}

async fn ended(l: &mut link_audio::Listening) -> (EndReason, String) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, l.next()).await {
            Ok(Some(ListenEvent::Chunk(_))) => continue,
            Ok(Some(ListenEvent::Ended { reason, message })) => return (reason, message),
            other => panic!("expected the end, got {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lending_is_off_by_default() {
    let p = pair(trust_all()).await;
    assert!(!p.share.sharing());
    match link_audio::probe(&p.link).await.unwrap() {
        MicProbe::Status(s) => {
            assert!(!s.sharing);
            assert!(s.codecs.is_empty());
            assert_eq!(s.name, "Test PC");
        }
        other => panic!("{other:?}"),
    }
    match link_audio::listen(p.dial().await, &ListenRequest::default()).await {
        Err(ListenError::Refused { reason, message }) => {
            assert_eq!(reason, RefuseReason::NotSharing);
            assert!(message.contains("Allow peripherals"), "{message}");
        }
        Err(e) => panic!("expected a refusal, got {e}"),
        Ok(_) => panic!("listening must be refused while lending is off"),
    }
    assert!(p.share.listeners().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_untrusted_computer_is_refused_first() {
    let p = pair(Arc::new(|_| {
        Err((
            RefuseReason::NotPaired,
            "Only your paired PCs can use this microphone.".into(),
        ))
    }))
    .await;
    p.share.set_sharing(true);
    match link_audio::probe(&p.link).await.unwrap() {
        MicProbe::Refused { reason, .. } => assert_eq!(reason, RefuseReason::NotPaired),
        other => panic!("{other:?}"),
    }
    match link_audio::listen(p.dial().await, &ListenRequest::default()).await {
        Err(ListenError::Refused { reason, .. }) => assert_eq!(reason, RefuseReason::NotPaired),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("an untrusted computer must hear nothing"),
    }
    assert!(p.share.listeners().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn not_lent_to_this_computer_is_refused() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    p.share.on_lend(Arc::new(|_| {
        Err("Test PC has Allow peripherals off for this PC.".into())
    }));
    match link_audio::probe(&p.link).await.unwrap() {
        MicProbe::Status(s) => assert!(!s.sharing, "not lent means not sharing for this PC"),
        other => panic!("{other:?}"),
    }
    match link_audio::listen(p.dial().await, &ListenRequest::default()).await {
        Err(ListenError::Refused { reason, message }) => {
            assert_eq!(reason, RefuseReason::NotSharing);
            assert!(message.contains("Allow peripherals off"), "{message}");
        }
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("must be refused"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sound_arrives_paced_and_in_order() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    match link_audio::probe(&p.link).await.unwrap() {
        MicProbe::Status(s) => assert!(s.sharing),
        other => panic!("{other:?}"),
    }
    let mut l = link_audio::listen(p.dial().await, &ListenRequest::default())
        .await
        .unwrap();
    assert_eq!(l.started.sample_rate, 48_000);
    assert_eq!(l.started.channels, 1);
    assert_eq!(l.started.frame_samples as usize, FRAME_SAMPLES);
    assert_eq!(p.share.listeners().len(), 1);
    let first = next_chunk(&mut l).await;
    let t0 = Instant::now();
    let mut last = first.seq;
    for _ in 0..25 {
        let c = next_chunk(&mut l).await;
        assert_eq!(c.seq, last + 1, "in order, none missing");
        assert_eq!(c.data.len(), PCM_FRAME_BYTES);
        assert!(c.data.iter().any(|b| *b != 0), "the tone is there");
        last = c.seq;
    }
    // 25 chunks of 20 ms: about half a second (paced in real time, not all at once).
    let took = t0.elapsed();
    assert!(took >= Duration::from_millis(400), "{took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    l.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switching_off_ends_the_sound_at_once() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let mut l = link_audio::listen(p.dial().await, &ListenRequest::default())
        .await
        .unwrap();
    next_chunk(&mut l).await;
    let t0 = Instant::now();
    p.share.set_sharing(false);
    let (reason, message) = ended(&mut l).await;
    assert_eq!(reason, EndReason::SharingStopped);
    assert!(message.contains("stopped lending"), "{message}");
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_ends_only_that_listener_with_the_hooks_words() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let lent = Arc::new(AtomicBool::new(true));
    let l2 = lent.clone();
    p.share.on_lend(Arc::new(move |_| {
        if l2.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("Test PC switched Allow peripherals off.".into())
        }
    }));
    let mut l = link_audio::listen(p.dial().await, &ListenRequest::default())
        .await
        .unwrap();
    next_chunk(&mut l).await;
    lent.store(false, Ordering::SeqCst);
    assert!(p.share.revoke(&p.a.id()));
    let (reason, message) = ended(&mut l).await;
    assert_eq!(reason, EndReason::SharingStopped);
    assert!(message.contains("Allow peripherals off"), "{message}");
    // Lending as such stays on (for other PCs the switch is on for).
    assert!(p.share.sharing());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_closes_the_microphone() {
    let p = pair(trust_all()).await;
    p.share.set_sharing(true);
    let mut l = link_audio::listen(p.dial().await, &ListenRequest::default())
        .await
        .unwrap();
    next_chunk(&mut l).await;
    assert_eq!(p.share.listeners().len(), 1);
    l.stop().await;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !p.share.listeners().is_empty() {
        assert!(Instant::now() < deadline, "the listener must go");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcements_reach_the_hook() {
    let p = pair(trust_all()).await;
    let heard: Arc<Mutex<Vec<MicStatus>>> = Arc::default();
    let h2 = heard.clone();
    p.share.on_announce(Arc::new(move |_, st| {
        h2.lock().unwrap().push(st);
    }));
    let st = MicStatus {
        sharing: true,
        name: "Other PC".into(),
        codecs: vec![link_audio::AudioCodec::Pcm16],
    };
    link_audio::announce(&p.link, &st).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while heard.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(heard.lock().unwrap()[0], st);
}
