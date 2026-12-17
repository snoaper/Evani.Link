//! Plan 1.1 robustness checks 8–11 over the real pipe against the fake core:
//! 8 typed refusals arrive as `link_refused`; 9 an unknown computer arrives as
//! one `unknown_peer` within 1 s and changes nothing; 10 the diagnostics scan and
//! the `log_level` round trip with its (shortened) hour; 11 adapters, the
//! `bind_adapter` setting and the retry fields on peers.
//!
//! What the real core does is proven in `link-core`: which codes it sends
//! (`refusal`, `tests/robustness.rs`), the 10-minute quiet time for an unknown key
//! (M2 check 14), the retry schedule (M2 check 12).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use link_api::fake::fake_device_id;
use link_api::*;

use crate::common::start;

async fn next_event(ev: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(5), ev.next())
        .await
        .expect("an event within 5 s")
        .expect("stream open")
        .expect("event reads")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// M4 check 8: six typed refusal codes, each as a `link_refused` event with its
/// code, its sentence and the computer it is about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_check8_six_refusal_codes_arrive_as_link_refused_events() {
    let r = start(FakeCore::demo()).await;
    let omen = fake_device_id(0xa1);
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));
    let codes = [
        ("not_paired", None),
        ("trust_list_unreadable", None),
        ("same_identity", None),
        ("handshake_timeout", Some(&omen)),
        ("version_mismatch", Some(&omen)),
        ("not_entitled", Some(&omen)),
    ];
    for (code, id) in codes {
        let sentence = format!("Plain sentence for {code}.");
        r.core.refuse_link(id, code, &sentence);
        loop {
            if let Event::LinkRefused {
                peer_id,
                peer_name,
                code: got,
                sentence: s,
            } = next_event(&mut ev).await
            {
                assert_eq!(got, code);
                assert_eq!(s, sentence);
                assert_eq!(peer_id.as_ref(), id);
                assert_eq!(peer_name.is_some(), id.is_some(), "{code}: {peer_name:?}");
                break;
            }
        }
    }
    drop(ev);
    r.server.shutdown().await;
}

/// M4 check 9: an unknown computer gives one `unknown_peer` event with its short
/// fingerprint within 1 s, and the paired list is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_check9_unknown_peer_event_within_1_s_and_nothing_changes() {
    let r = start(FakeCore::demo()).await;
    let before = r.client.peers().await.unwrap();
    let changes = r.core.mutations();
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));
    let fp = "7c2e-91ab-04d3-55f0";
    let t0 = Instant::now();
    r.core.unknown_peer_knocks(fp);
    loop {
        if let Event::UnknownPeer {
            fingerprint,
            at_unix,
        } = next_event(&mut ev).await
        {
            assert_eq!(fingerprint, fp);
            assert!(at_unix > 0);
            break;
        }
    }
    let dt = t0.elapsed();
    assert!(dt < Duration::from_secs(1), "arrived after {dt:?}");
    assert_eq!(
        r.client.peers().await.unwrap(),
        before,
        "paired list unchanged"
    );
    assert_eq!(r.core.mutations(), changes, "nothing changed");
    drop(ev);
    r.server.shutdown().await;
}

/// M4 check 10: `GET /v1/diagnostics` holds the listed fields and none of a
/// registered secret, ticket, pairing code, API token or peer address, even when
/// they are in the connection log; `log_level` round-trips and returns to
/// `normal` by itself when its (shortened) hour is up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_check10_diagnostics_scan_and_log_level_round_trip() {
    let r = start(FakeCore::demo()).await;
    let ticket = "endpointabc123ticketzz9q8w7e6r5t4y3u2i1o0p";
    let code = "482-913";
    let token = "tok_9f8e7d6c5b4a39281706f5e4d3c2b1a0";
    let secret = "s3cr3t-premium-claim-value";
    let ip = "192.168.1.77";
    for s in [ticket, code, token, secret, ip] {
        r.core.register_secret(s);
    }
    r.core.add_connection_log(format!(
        "dial Omen at {ip}:4433 with ticket {ticket} code {code} token {token} claim {secret}"
    ));
    let d = r.client.diagnostics().await.unwrap();
    for field in ["Evani.Link", "Firewall", "Omen"] {
        assert!(d.text.contains(field), "has {field}:\n{}", d.text);
    }
    for s in [ticket, code, token, secret, ip] {
        assert!(!d.text.contains(s), "{s} leaked:\n{}", d.text);
    }
    assert!(!d.contains.is_empty());

    // The log level: debug for a (shortened) hour, then normal by itself.
    r.core.set_debug_hold(Duration::from_secs(1));
    let s = r
        .client
        .update_settings(&SettingsPatch {
            log_level: Some(LogLevel::Debug),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s.log_level, LogLevel::Debug);
    assert!(s.log_level_until_unix.is_some());
    assert_eq!(
        r.client.settings().await.unwrap().log_level,
        LogLevel::Debug
    );
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let s = r.client.settings().await.unwrap();
    assert_eq!(s.log_level, LogLevel::Normal, "back to normal by itself");
    assert_eq!(s.log_level_until_unix, None);
    // And switched back by hand.
    r.client
        .update_settings(&SettingsPatch {
            log_level: Some(LogLevel::Debug),
            ..Default::default()
        })
        .await
        .unwrap();
    let s = r
        .client
        .update_settings(&SettingsPatch {
            log_level: Some(LogLevel::Normal),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s.log_level, LogLevel::Normal);
    assert_eq!(s.log_level_until_unix, None);
    r.server.shutdown().await;
}

/// M4 check 11: `GET /v1/adapters` lists the adapters, `bind_adapter` round-trips
/// (a name that isn't an adapter is refused, an empty one means any), and peers
/// carry `retry_in_secs`, `next_attempt_at`, `attempt` and the short fingerprint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_check11_adapters_bind_adapter_and_retry_fields_round_trip() {
    let r = start(FakeCore::demo()).await;
    let list = r.client.adapters().await.unwrap();
    assert!(!list.adapters.is_empty(), "the demo has adapters");
    assert_eq!(list.chosen, None, "any adapter at first");
    let name = list.adapters[0].name.clone();
    let s = r
        .client
        .update_settings(&SettingsPatch {
            bind_adapter: Some(name.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s.bind_adapter.as_deref(), Some(&*name));
    assert_eq!(
        r.client.adapters().await.unwrap().chosen.as_deref(),
        Some(&*name)
    );
    assert_eq!(
        r.client.settings().await.unwrap().bind_adapter.as_deref(),
        Some(&*name)
    );
    let bad = r
        .client
        .update_settings(&SettingsPatch {
            bind_adapter: Some("No Such Adapter 9".into()),
            ..Default::default()
        })
        .await;
    assert!(bad.is_err(), "an unknown adapter name is refused");
    assert_eq!(
        r.client.settings().await.unwrap().bind_adapter.as_deref(),
        Some(&*name),
        "unchanged by the refused request"
    );
    let s = r
        .client
        .update_settings(&SettingsPatch {
            bind_adapter: Some(String::new()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s.bind_adapter, None, "empty means any");

    // Retry fields.
    let omen = fake_device_id(0xa1);
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(next_event(&mut ev).await, Event::Connected { .. }));
    let t = now_ms();
    r.core.set_retry(&omen, Some(12), 3).unwrap();
    let p = r
        .client
        .peers()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.id == omen)
        .unwrap();
    assert_eq!(p.retry_in_secs, Some(12));
    assert_eq!(p.attempt, 3);
    let at = p.next_attempt_at.expect("next_attempt_at");
    assert!(
        at >= t + 11_000 && at <= now_ms() + 12_000,
        "next_attempt_at {at} vs now {t}"
    );
    assert!(!p.fingerprint.is_empty(), "short fingerprint");
    loop {
        if let Event::LinkState { peer } = next_event(&mut ev).await {
            assert_eq!(peer.id, omen);
            assert_eq!(peer.retry_in_secs, Some(12));
            break;
        }
    }
    drop(ev);
    r.server.shutdown().await;
}
