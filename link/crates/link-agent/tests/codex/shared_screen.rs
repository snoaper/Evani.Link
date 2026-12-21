//! Two consumers on the same receiving computer must not replace each other.
//! Only disposable agents and a generated pattern are used.
use super::*;
use link_api::{ScreenRecord, ScreenStream, StreamQuery};

const TIMEOUT: Duration = Duration::from_secs(12);

async fn first(stream: &mut ScreenStream) -> Value {
    let rec = tokio::time::timeout(TIMEOUT, stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ScreenRecord::Json(v) = rec else {
        panic!("missing stream description")
    };
    assert_eq!(v["type"], "started");
    v
}

async fn pictures(stream: &mut ScreenStream, n: usize, needs_key: bool) -> Vec<(u64, u64, u64)> {
    tokio::time::timeout(TIMEOUT, async {
        let mut frames = Vec::new();
        let mut key = needs_key;
        while frames.len() < n {
            match stream.next().await.expect("open viewer").unwrap() {
                ScreenRecord::Picture(h, bytes) => {
                    assert!(!bytes.is_empty());
                    assert!(!key || h.key, "a decoder must start at a key frame");
                    key = false;
                    frames.push((h.seq, h.pts_us, h.captured_unix_ms));
                }
                ScreenRecord::Json(j) => match j["type"].as_str().unwrap() {
                    "started" => key = true,
                    "stats" => assert_eq!(j["reconnects"].as_u64().unwrap_or(0), 0),
                    other => panic!("unexpected {other} with two local viewers: {j}"),
                },
            }
        }
        assert!(
            frames
                .windows(2)
                .all(|p| p[1].0 > p[0].0 && p[1].1 > p[0].1)
        );
        frames
    })
    .await
    .expect("pictures must keep moving")
}

async fn ended(mut stream: ScreenStream) {
    tokio::time::timeout(TIMEOUT, async {
        while let Some(rec) = stream.next().await {
            if let ScreenRecord::Json(v) = rec.unwrap()
                && v["type"] == "ended"
            {
                assert_eq!(v["reason"], "sharing_stopped");
                return;
            }
        }
        panic!("no final sharing_stopped");
    })
    .await
    .expect("stopping sharing ends each local viewer");
}

async fn scenario(classic: bool) {
    let mut env = vec![
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
        ("EVANI_LINK_TEST_NO_TRAY", "1"),
    ];
    if classic {
        env.push(("EVANI_LINK_TEST_SCREEN_TRANSPORT", "classic"));
    }
    let (mut viewer_dir, mut sender_dir) = (Folder::new("view"), Folder::new("send"));
    if cfg!(all(target_os = "macos", feature = "isolated-desktop-test")) {
        env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
        viewer_dir.ephemeral_keys = true;
        sender_dir.ephemeral_keys = true;
    }
    let a = Agent::start("Viewer", &viewer_dir, &env).await;
    let b = Agent::start("Sender", &sender_dir, &env).await;
    pair(&a, &b).await;
    let (_, source) = both_ready(&a, &b).await;
    let q = StreamQuery {
        codecs: vec!["jpeg".into()],
        max_fps: 20,
        ..Default::default()
    };
    assert!(a.c.screen_stream(&source, &q).await.is_err());
    b.c.set_screen_share(true).await.unwrap();
    let mut tray = a.c.screen_stream(&source, &q).await.unwrap();
    let started = first(&mut tray).await;
    let transport = if classic { "classic" } else { "fast" };
    assert_eq!(started["transport"], transport);
    let initial = pictures(&mut tray, 5, true).await;
    let mut live = a.c.screen_stream(&source, &q).await.unwrap();
    let other = first(&mut live).await;
    assert_eq!(other["codec"], "jpeg");
    assert_eq!(other["transport"], transport);
    let (l, r) = tokio::join!(
        pictures(&mut tray, 30, false),
        pictures(&mut live, 30, true)
    );
    let common = l.iter().filter(|h| r.contains(h)).count();
    assert!(common >= 20, "only {common} frames matched");
    assert!(initial.last().unwrap().0 < l[0].0);
    assert_eq!(b.c.screen_share().await.unwrap().watchers.len(), 1);
    println!("{transport}: {common} common frames, one remote watcher, no interruptions.");
    drop(tray);
    assert!(a.c.screen_key(&source).await.unwrap().asked);
    pictures(&mut live, 5, false).await;
    let mut again = a.c.screen_stream(&source, &q).await.unwrap();
    first(&mut again).await;
    pictures(&mut again, 4, true).await;
    drop(again);
    pictures(&mut live, 4, false).await;
    drop(live);
    wait_until!(
        TIMEOUT,
        "last viewer releases sender",
        b.c.screen_share().await.unwrap().watchers.is_empty()
    );
    assert!(a.c.screen_key(&source).await.is_err());
    // The Link window can show both formats at 60 fps. A JPEG-only app
    // needs a smaller feed. Only one orderly change is allowed and the
    // original timeline must advance without a stall or an ended record.
    let mut flexible =
        a.c.screen_stream(
            &source,
            &StreamQuery {
                max_fps: 60,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let before = first(&mut flexible).await;
    assert_eq!(before["transport"], transport);
    let old = pictures(&mut flexible, 4, true).await;
    let smaller = StreamQuery {
        max_width: 320,
        max_height: 180,
        max_fps: 15,
        ..q.clone()
    };
    let mut small = a.c.screen_stream(&source, &smaller).await.unwrap();
    let next = first(&mut small).await;
    assert_eq!(next["codec"], "jpeg");
    assert_eq!(next["fps"], 15);
    assert_eq!(next["width"], 320);
    assert_eq!(next["height"], 180);
    let change = tokio::time::timeout(TIMEOUT, async {
        loop {
            if let ScreenRecord::Json(v) = flexible.next().await.unwrap().unwrap() {
                if v["type"] == "stats" {
                    continue;
                }
                assert_eq!(v, next);
                break;
            }
        }
    })
    .await;
    change.expect("existing viewer never got the new description");
    let (a1, b1) = tokio::join!(
        pictures(&mut flexible, 10, true),
        pictures(&mut small, 10, true)
    );
    assert!(old.last().unwrap().0 < a1[0].0 && old.last().unwrap().1 < a1[0].1);
    assert!(a1.iter().filter(|h| b1.contains(h)).count() >= 8);
    let strict = StreamQuery {
        codecs: vec!["h264".into()],
        ..StreamQuery::default()
    };
    assert!(a.c.screen_stream(&source, &strict).await.is_err());
    let (a2, b2) = tokio::join!(
        pictures(&mut flexible, 5, false),
        pictures(&mut small, 5, false)
    );
    assert_eq!(
        a2, b2,
        "an incompatible request must leave both viewers alone"
    );
    drop(small);
    pictures(&mut flexible, 4, false).await;
    drop(flexible);
    wait_until!(
        TIMEOUT,
        "both sizes released",
        b.c.screen_share().await.unwrap().watchers.is_empty()
    );
    println!(
        "{transport}: once to 320x180/15, both readers kept moving, incompatible request refused."
    );
    let (x, y) = tokio::join!(
        a.c.screen_stream(&source, &q),
        a.c.screen_stream(&source, &q)
    );
    let (mut x, mut y) = (x.unwrap(), y.unwrap());
    first(&mut x).await;
    first(&mut y).await;
    tokio::join!(pictures(&mut x, 6, true), pictures(&mut y, 6, true));
    assert_eq!(b.c.screen_share().await.unwrap().watchers.len(), 1);
    b.c.set_screen_share(false).await.unwrap();
    tokio::join!(ended(x), ended(y));
    wait_until!(
        TIMEOUT,
        "revocation closes sender",
        b.c.screen_share().await.unwrap().watchers.is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Uses two isolated agents with synthetic displays"]
async fn two_local_viewers() {
    scenario(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Uses two isolated agents with synthetic displays"]
async fn two_local_viewers_classic() {
    scenario(true).await;
}

#[cfg(feature = "isolated-desktop-test")]
mod audio {
    use super::*;
    use link_api::{MicStream, mic::MicRecord};

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "Two disposable agents with generated audio and no desktop access"]
    async fn simple_home_owners_exchange_sound_and_microphone_in_both_directions() {
        use link_api::{
            HomeAudioDevice::{Microphone, Output},
            MediaDevice, MediaRequest,
        };
        let env = [
            ("EVANI_LINK_TEST_INPUT", "synthetic"),
            ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
            ("EVANI_LINK_TEST_MIC", "tone:440"),
            ("EVANI_LINK_TEST_NO_TRAY", "1"),
            ("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"),
        ];
        let (mut va, mut vb) = (Folder::new("desk-a"), Folder::new("desk-b"));
        va.ephemeral_keys = true;
        vb.ephemeral_keys = true;
        let a = Agent::start("PC", &va, &env).await;
        let b = Agent::start("Mac", &vb, &env).await;
        pair(&a, &b).await;
        let (ia, ib) = both_ready(&a, &b).await;
        assert!(a.c.choose_home_audio(&ib, Output, false).await.is_err());
        for (c, peer) in [(&a.c, &ib), (&b.c, &ia)] {
            c.remember_home_share(peer, true).await.unwrap();
            c.set_media(&MediaRequest {
                id: peer.clone(),
                device: MediaDevice::Mic,
                allowed: true,
            })
            .await
            .unwrap();
        }
        a.c.choose_home_audio(&ib, Output, false).await.unwrap();
        b.c.choose_home_audio(&ia, Output, true).await.unwrap();
        a.c.choose_home_audio(&ib, Microphone, true).await.unwrap();
        wait_until!(
            TIMEOUT,
            "Mac uses PC microphone",
            b.c.mic_setup().await.unwrap().preferences.receive.as_ref() == Some(&ia)
        );
        wait_until!(
            TIMEOUT,
            "both sides confirmed the same audio owners",
            a.c.screen_share().await.unwrap().audio_confirmed
                && b.c.screen_share().await.unwrap().audio_confirmed
        );
        let mut feed = b.c.speaker_stream(&ia).await.unwrap();
        state(&mut feed, "started").await;
        blocks(&mut feed, 8).await;
        drop(feed);
        a.c.choose_home_audio(&ib, Output, true).await.unwrap();
        wait_until!(
            TIMEOUT,
            "one click reverses the sound",
            b.c.screen_share()
                .await
                .unwrap()
                .sound_to
                .as_ref()
                .is_some_and(|p| p.id == ia)
        );
        assert!(a.c.screen_share().await.unwrap().sound_to.is_none());
        assert_eq!(
            b.c.mic_setup().await.unwrap().preferences.receive.as_ref(),
            Some(&ia)
        );
        let mut feed = a.c.speaker_stream(&ib).await.unwrap();
        state(&mut feed, "started").await;
        blocks(&mut feed, 8).await;
        drop(feed);
        b.c.choose_home_audio(&ia, Microphone, true).await.unwrap();
        wait_until!(
            TIMEOUT,
            "PC uses Mac microphone",
            a.c.mic_setup().await.unwrap().preferences.receive.as_ref() == Some(&ib)
        );
        assert!(b.c.mic_setup().await.unwrap().preferences.receive.is_none());
        b.c.set_paused(true).await.unwrap();
        assert!(b.c.screen_share().await.unwrap().sound_to.is_none());
        b.c.set_paused(false).await.unwrap();
        wait_until!(
            TIMEOUT,
            "fixed speakers after resume",
            b.c.screen_share()
                .await
                .unwrap()
                .sound_to
                .as_ref()
                .is_some_and(|p| p.id == ia)
        );
        b.c.set_screen_speaker(None).await.unwrap();
        a.c.choose_home_audio(&ib, Output, true).await.unwrap();
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(b.c.screen_share().await.unwrap().sound_to.is_none());
        assert!(b.c.screen_share().await.unwrap().output_here.is_none());
        println!(
            "Home switched each owner independently. Both stereo directions, resume and manual Stop passed."
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "Two disposable agents with generated audio and no desktop access"]
    async fn home_connection_restores_only_the_chosen_pair_and_audio() {
        let mut env = vec![
            ("EVANI_LINK_TEST_INPUT", "synthetic"),
            ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
            ("EVANI_LINK_TEST_NO_TRAY", "1"),
        ];
        let (mut va, mut vb, mut vc) = (
            Folder::new("one-a"),
            Folder::new("one-b"),
            Folder::new("one-c"),
        );
        if cfg!(target_os = "macos") {
            env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
            for f in [&mut va, &mut vb, &mut vc] {
                f.ephemeral_keys = true;
            }
        }
        let a = Agent::start("First", &va, &env).await;
        #[allow(unused_mut)]
        let mut b = Agent::start("Owner", &vb, &env).await;
        let c = Agent::start("Other", &vc, &env).await;
        pair(&a, &b).await;
        pair(&c, &b).await;
        let (listener, source) = both_ready(&a, &b).await;
        let (other, _) = both_ready(&c, &b).await;
        let saved = b.c.remember_home_share(&listener, true).await.unwrap();
        assert_eq!(saved.reconnect_to.unwrap().id, listener);
        assert!(saved.reconnect_sound && !saved.reconnect_speaker);
        assert!(b.c.remember_home_share(&other, true).await.is_err());
        b.c.set_screen_speaker(Some(&listener)).await.unwrap();
        let mut audio = a.c.speaker_stream(&source).await.unwrap();
        state(&mut audio, "started").await;
        blocks(&mut audio, 8).await;
        assert!(c.c.screen_sources().await.unwrap().sources.is_empty());
        b.c.set_paused(true).await.unwrap();
        let suspended = b.c.screen_share().await.unwrap();
        assert!(!suspended.sharing && suspended.sound_to.is_none() && suspended.reconnect_speaker);
        state(&mut audio, "paused").await;
        b.c.set_paused(false).await.unwrap();
        state(&mut audio, "started").await;
        blocks(&mut audio, 8).await;
        drop(audio);
        // On Mac, the disposable keys intentionally expire with this process.
        // Exercise actual shutdown and re-pair-free restart on Windows.
        #[cfg(windows)]
        {
            b.stop().await;
            b = Agent::start("Owner", &vb, &env).await;
            assert_eq!(b.id().await, source);
            both_ready(&a, &b).await;
            both_ready(&c, &b).await;
            wait_until!(
                TIMEOUT,
                "automatic speaker after clean restart",
                b.c.screen_share()
                    .await
                    .unwrap()
                    .sound_to
                    .as_ref()
                    .is_some_and(|p| p.id == listener)
            );
            let mut voice = a.c.speaker_stream(&source).await.unwrap();
            state(&mut voice, "started").await;
            blocks(&mut voice, 8).await;
            drop(voice);
            assert_eq!(a.c.screen_sources().await.unwrap().sources.len(), 1);
            assert!(c.c.screen_sources().await.unwrap().sources.is_empty());
        }
        b.c.set_screen_speaker(None).await.unwrap();
        both_ready(&a, &b).await;
        // A re-dial may replace the first connection immediately after a restart.
        // Wait for that handoff before exercising the user's next edit.
        wait_until!(
            TIMEOUT,
            "active share after the restart settles",
            b.c.screen_share()
                .await
                .unwrap()
                .screen_to
                .as_ref()
                .is_some_and(|p| p.id == listener)
        );
        b.c.share_screen_to(&listener, false).await.unwrap();
        b.c.set_paused(true).await.unwrap();
        b.c.set_paused(false).await.unwrap();
        let muted = b.c.screen_share().await.unwrap();
        assert!(
            muted.sharing && !muted.sound && muted.sound_to.is_none() && !muted.reconnect_sound
        );
        b.c.set_screen_share(false).await.unwrap();
        let sound_only = b.c.set_screen_speaker(Some(&listener)).await.unwrap();
        assert!(!sound_only.reconnect_screen && sound_only.reconnect_speaker);
        b.c.set_paused(true).await.unwrap();
        b.c.set_paused(false).await.unwrap();
        let restored = b.c.screen_share().await.unwrap();
        assert!(!restored.sharing && !restored.sound && restored.sound_to.unwrap().id == listener);
        b.c.set_screen_speaker(None).await.unwrap();
        b.c.stop_home_connection(&listener).await.unwrap();
        b.c.set_paused(true).await.unwrap();
        b.c.set_paused(false).await.unwrap();
        assert!(b.c.screen_share().await.unwrap().reconnect_to.is_none());
        assert!(!b.c.screen_share().await.unwrap().sharing);
        b.c.remember_home_share(&listener, true).await.unwrap();
        b.c.remove_peer(&listener).await.unwrap();
        assert!(b.c.screen_share().await.unwrap().reconnect_to.is_none());
        assert!(!b.dir.join("home-connection.json").exists());
        println!(
            "Generated stereo resumed for the same pairing. Pause, explicit mute, Stop, unpair and third-peer isolation passed."
        );
    }

    async fn state(stream: &mut MicStream, kind: &str) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let MicRecord::Json(v) = stream.next().await.expect("sound stream open").unwrap()
                {
                    if v["type"] == "idle" {
                        continue;
                    }
                    assert_eq!(v["type"], kind, "unexpected sound state {v}");
                    if kind == "started" {
                        assert_eq!(v["sample_rate"], 48_000);
                        assert_eq!(v["channels"], 2);
                        assert_eq!(v["codec"], "pcm_s16le");
                    }
                    return;
                }
            }
        })
        .await
        .expect("screen sound state did not change");
    }
    async fn blocks(stream: &mut MicStream, count: usize) -> Vec<(u64, u64, u64)> {
        tokio::time::timeout(Duration::from_secs(6), async {
            let mut seen = Vec::new();
            while seen.len() < count {
                match stream.next().await.expect("sound stayed open").unwrap() {
                    MicRecord::Audio(a) => {
                        assert_eq!(a.pcm.len(), 3840);
                        let mut peaks = [0i16; 2];
                        for frame in a.pcm.as_chunks::<4>().0 {
                            for (i, p) in peaks.iter_mut().enumerate() {
                                *p = (*p).max(i16::from_le_bytes([frame[2 * i], frame[2 * i + 1]]));
                            }
                        }
                        assert!(
                            (5100..5300).contains(&peaks[0]) && (2500..2700).contains(&peaks[1])
                        );
                        if let Some(&(last, pts, _)) = seen.last() {
                            assert_eq!(a.seq, last + 1);
                            assert_eq!(a.pts_us, pts + 20_000);
                        }
                        seen.push((a.seq, a.pts_us, a.captured_unix_ms));
                    }
                    MicRecord::Json(v) => assert_eq!(v["type"], "idle"),
                    _ => panic!("invalid audio"),
                }
            }
            seen
        })
        .await
        .expect("sound timed out")
    }
    async fn quiet(stream: &mut MicStream) {
        let got = tokio::time::timeout(Duration::from_millis(180), stream.next()).await;
        if let Ok(Some(v)) = got {
            assert!(matches!(v.unwrap(),MicRecord::Json(v) if v["type"]=="idle"));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "Uses disposable agents, pictures and synthetic stereo tones only"]
    async fn stereo_with_and_without_pictures() {
        let mut env = vec![
            ("EVANI_LINK_TEST_INPUT", "synthetic"),
            ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
            ("EVANI_LINK_TEST_NO_TRAY", "1"),
        ];
        let (mut viewer_dir, mut sender_dir) = (Folder::new("listener"), Folder::new("speaker"));
        if cfg!(target_os = "macos") {
            env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
            viewer_dir.ephemeral_keys = true;
            sender_dir.ephemeral_keys = true;
        }
        let a = Agent::start("Viewer", &viewer_dir, &env).await;
        let b = Agent::start("Sender", &sender_dir, &env).await;
        pair(&a, &b).await;
        let (listener, source) = both_ready(&a, &b).await;
        assert!(a.c.screen_sound(&source).await.is_err());
        let share = b.c.screen_share().await.unwrap();
        assert!(!share.sound && share.sound_to.is_none() && !share.sharing);
        let mut speaker = a.c.speaker_stream(&source).await.unwrap();
        state(&mut speaker, "paused").await;
        quiet(&mut speaker).await;
        let s = b.c.set_screen_speaker(Some(&listener)).await.unwrap();
        assert!(!s.sharing && !s.sound && s.watchers.is_empty());
        assert_eq!(s.sound_to.unwrap().id, listener);
        assert!(a.c.screen_sources().await.unwrap().sources.is_empty());
        state(&mut speaker, "started").await;
        blocks(&mut speaker, 12).await;
        assert_eq!(
            b.c.screen_share()
                .await
                .unwrap()
                .sound_status
                .get(listener.as_str()),
            Some(&link_api::SoundStatus::Sending)
        );
        b.c.set_screen_speaker(None).await.unwrap();
        state(&mut speaker, "paused").await;
        quiet(&mut speaker).await;
        assert!(b.c.screen_share().await.unwrap().sound_status.is_empty());
        // A legacy picture-only share never grants new desktop sound.
        assert!(!b.c.set_screen_share(true).await.unwrap().sound);
        let mut view =
            a.c.screen_stream(
                &source,
                &StreamQuery {
                    codecs: vec!["jpeg".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        first(&mut view).await;
        pictures(&mut view, 2, true).await;
        let mut one = a.c.screen_sound(&source).await.unwrap();
        state(&mut one, "paused").await;
        quiet(&mut one).await;
        assert!(b.c.share_screen_with_sound(true).await.unwrap().sound);
        state(&mut one, "started").await;
        state(&mut speaker, "started").await;
        let mut two = a.c.screen_sound(&source).await.unwrap();
        state(&mut two, "started").await;
        let (x, y, z) = tokio::join!(
            blocks(&mut one, 40),
            blocks(&mut two, 40),
            blocks(&mut speaker, 40)
        );
        let shared = x.iter().filter(|v| y.contains(v) && z.contains(v)).count();
        assert!(shared >= 30, "{shared} matching audio blocks");
        println!(
            "{shared} matching stereo blocks for three local listeners with one picture watch."
        );
        drop(two);
        blocks(&mut one, 4).await;
        b.c.share_screen_with_sound(false).await.unwrap();
        state(&mut one, "paused").await;
        quiet(&mut one).await;
        pictures(&mut view, 4, false).await;
        b.c.set_screen_speaker(Some(&listener)).await.unwrap();
        state(&mut one, "started").await;
        state(&mut speaker, "paused").await;
        state(&mut speaker, "started").await;
        blocks(&mut one, 3).await;
        drop(view);
        tokio::time::timeout(Duration::from_secs(3), async {
            while one.next().await.is_some() {}
        })
        .await
        .expect("picture sound did not stop");
        assert!(a.c.screen_sound(&source).await.is_err());
        b.c.set_screen_share(false).await.unwrap();
        blocks(&mut speaker, 6).await;
        b.c.set_screen_speaker(None).await.unwrap();
        state(&mut speaker, "paused").await;
        quiet(&mut speaker).await;
        drop(speaker);
        println!(
            "Speaker works without video. Screen and independent audio permissions both revoked."
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    #[ignore = "Uses three disposable agents and synthetic pictures and tones"]
    async fn home_share_selects_one_peer_and_honours_revocation() {
        let mut env = vec![
            ("EVANI_LINK_TEST_INPUT", "synthetic"),
            ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
            ("EVANI_LINK_TEST_NO_TRAY", "1"),
        ];
        let (mut va, mut vb, mut vc) = (
            Folder::new("first"),
            Folder::new("owner"),
            Folder::new("second"),
        );
        if cfg!(target_os = "macos") {
            env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
            va.ephemeral_keys = true;
            vb.ephemeral_keys = true;
            vc.ephemeral_keys = true;
        }
        let a = Agent::start("First", &va, &env).await;
        let b = Agent::start("Owner", &vb, &env).await;
        let c = Agent::start("Second", &vc, &env).await;
        pair(&a, &b).await;
        pair(&c, &b).await;
        let (first_id, owner) = both_ready(&a, &b).await;
        let (second_id, _) = both_ready(&c, &b).await;
        let q = StreamQuery {
            codecs: vec!["jpeg".into()],
            max_fps: 20,
            ..Default::default()
        };
        let s = b.c.share_screen_to(&first_id, true).await.unwrap();
        assert_eq!(s.screen_to.unwrap().id, first_id);
        assert!(s.sound && s.sound_to.is_none());
        let mut v = a.c.screen_stream(&owner, &q).await.unwrap();
        first(&mut v).await;
        pictures(&mut v, 3, true).await;
        let mut a_sound = a.c.screen_sound(&owner).await.unwrap();
        state(&mut a_sound, "started").await;
        blocks(&mut a_sound, 4).await;
        assert!(c.c.screen_sources().await.unwrap().sources.is_empty());
        assert!(c.c.screen_stream(&owner, &q).await.is_err());
        let mut c_sound = c.c.speaker_stream(&owner).await.unwrap();
        state(&mut c_sound, "paused").await;
        quiet(&mut c_sound).await;
        let s = b.c.set_screen_speaker(Some(&second_id)).await.unwrap();
        assert_eq!(s.sound_to.unwrap().id, second_id);
        assert_eq!(s.screen_to.unwrap().id, first_id);
        state(&mut c_sound, "started").await;
        blocks(&mut c_sound, 5).await;
        let reports = b.c.screen_share().await.unwrap().sound_status;
        assert_eq!(reports.len(), 2);
        assert!(
            reports
                .values()
                .all(|s| *s == link_api::SoundStatus::Sending)
        );
        assert!(c.c.screen_stream(&owner, &q).await.is_err());
        b.c.set_peripherals(&second_id, false).await.unwrap();
        state(&mut c_sound, "paused").await;
        let current = b.c.screen_share().await.unwrap();
        assert!(current.sound_to.is_none());
        assert_eq!(current.sound_status.len(), 1);
        assert!(current.sound_status.contains_key(first_id.as_str()));
        pictures(&mut v, 4, false).await;
        // Toggling another computer's independent speaker must not restart this mix.
        blocks(&mut a_sound, 24).await;
        b.c.set_peripherals(&first_id, false).await.unwrap();
        wait_until!(
            TIMEOUT,
            "group denial releases the Home screen",
            b.c.screen_share().await.unwrap().watchers.is_empty()
        );
        let s = b.c.screen_share().await.unwrap();
        assert!(!s.sharing && !s.sound && s.screen_to.is_none());
        assert!(a.c.screen_stream(&owner, &q).await.is_err());
        println!(
            "Only the selected computer received pictures and sound. Separate speaker and screen revocations succeeded."
        );
    }
}
