//! Check 5: an event for a link-state change arrives within 1 s; and the other
//! changes (pairing, jobs, open state, settings) arrive on the same stream.

use std::time::{Duration, Instant};

use link_api::fake::fake_device_id;
use link_api::*;

use crate::common::{start, start_with};

async fn next_event(ev: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(5), ev.next())
        .await
        .expect("an event within 5 s")
        .expect("stream open")
        .expect("event reads")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check5_a_link_state_event_arrives_within_1_s() {
    let r = start(FakeCore::demo()).await;
    let omen = fake_device_id(0xa1);
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));

    let mut worst = Duration::ZERO;
    let mut total = Duration::ZERO;
    let rounds = 20u32;
    for i in 0..rounds {
        let (link, path) = if i % 2 == 0 {
            (LinkState::Asleep, PathStatus::asleep("Omen 16"))
        } else {
            (
                LinkState::Ready,
                PathStatus::new(PathKind::DirectSameNetwork),
            )
        };
        let t0 = Instant::now();
        r.core.set_link(&omen, link, path.clone()).unwrap();
        loop {
            if let Event::LinkState { peer } = next_event(&mut ev).await {
                let dt = t0.elapsed();
                assert_eq!(peer.id, omen);
                assert_eq!(peer.link, link);
                assert_eq!(peer.path, path);
                worst = worst.max(dt);
                total += dt;
                break;
            }
        }
    }
    eprintln!(
        "check 5: {rounds} link-state events, worst {:.2} ms, mean {:.2} ms",
        worst.as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0 / rounds as f64
    );
    assert!(worst < Duration::from_secs(1), "worst {worst:?}");
    drop(ev);
    r.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_cover_pairing_jobs_open_settings_and_removal() {
    let r = start(FakeCore::demo()).await;
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));
    let c = &r.client;

    c.set_open(&OpenRequest {
        open: true,
        conditions: None,
    })
    .await
    .unwrap();
    c.update_settings(&SettingsPatch {
        never_use_signalling: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    let offer = c.pairing_offer().await.unwrap();
    c.send_job(&NewJob {
        job_type: "selftest.hash".into(),
        title: None,
        params: vec![],
        inputs: vec![],
        run_on: None,
        direct_only: false,
        time_limit_secs: None,
        expected_secs: None,
        expected_result_bytes: None,
    })
    .await
    .unwrap();
    c.remove_peer(&fake_device_id(0xb2)).await.unwrap();

    let mut seen = std::collections::HashSet::new();
    let want = ["open", "settings", "pairing", "job", "peer_removed"];
    while !want.iter().all(|k| seen.contains(*k)) {
        let e = next_event(&mut ev).await;
        match &e {
            Event::Open { open } => assert_eq!(open.text, "Open to jobs"),
            Event::Settings { settings } => assert!(settings.never_use_signalling),
            Event::Pairing { pairing } => assert_eq!(pairing.id, offer.id),
            _ => {}
        }
        seen.insert(e.kind());
    }
    // The status now says introductions are off.
    assert_eq!(
        c.status().await.unwrap().introductions.mode,
        IntroductionsMode::Off
    );
    drop(ev);
    r.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quiet_streams_get_keepalives_and_end_on_shutdown() {
    let r = start_with(FakeCore::new(), |c| {
        c.events_keepalive = Duration::from_millis(200);
    })
    .await;
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));
    assert_eq!(next_event(&mut ev).await, Event::Keepalive);
    r.server.shutdown().await;
    let end = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ev.next().await {
                None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(end.is_ok(), "the stream ends when the server stops");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_reader_is_told_it_missed_events() {
    let r = start(FakeCore::demo()).await;
    let omen = fake_device_id(0xa1);
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));
    // Far more than the bus and every buffer on the way keep, published
    // without reading (about 1.6 KB each).
    let burst = EventBus::DEFAULT_CAPACITY * 8;
    for _ in 0..burst {
        r.core.set_link(
            &omen,
            LinkState::Ready,
            PathStatus::new(PathKind::DirectSameNetwork),
        );
    }
    let mut lagged = false;
    for _ in 0..burst {
        match next_event(&mut ev).await {
            Event::Lagged { missed } => {
                assert!(missed > 0);
                lagged = true;
                break;
            }
            Event::LinkState { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(
        lagged,
        "a lagged event tells the client to fetch the state again"
    );
    drop(ev);
    r.server.shutdown().await;
}
