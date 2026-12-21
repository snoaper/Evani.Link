//! Check 1: every route has a round-trip test over the real pipe (Windows) or
//! socket (macOS) against the fake core, and the server's own per-route count
//! proves none was missed.

use link_api::fake::fake_device_id;
use link_api::*;

use crate::common::{settings_folder, start};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check1_every_route_round_trips_over_the_real_pipe_or_socket() {
    let r = start(FakeCore::demo()).await;
    let c = &r.client;
    let omen = fake_device_id(0xa1);
    let mac = fake_device_id(0xb2);

    // The test double exposes no Keychain. Setup returns a mode only.
    let setup = c
        .raw(
            "POST",
            "/v1/setup/keychain",
            RawAuth::Token,
            Some(br#"{"action":"status"}"#.to_vec()),
        )
        .await
        .unwrap();
    assert_eq!(setup.status, 200);
    assert_eq!(
        serde_json::from_slice::<KeychainMode>(&setup.body).unwrap(),
        KeychainMode::Unavailable
    );
    // GET /v1/status
    let status = c.status().await.unwrap();
    assert_eq!(status, r.core.snapshot().status);
    assert_eq!(status.premium.text, "Preview: Premium not checked");
    assert_eq!(status.api_version, API_VERSION);

    // GET /v1/peers: the SPEC 1.5 words, the signalling flag, the waiting reason.
    let peers = c.peers().await.unwrap();
    assert_eq!(peers, r.core.snapshot().peers);
    assert_eq!(peers[0].path.text, "Direct, same network");
    assert_eq!(peers[0].signalling.text, "Signalling: not used");
    assert_eq!(peers[1].path.text, "Waiting for a direct path");
    assert!(peers[1].path.reason_text.is_some());
    assert!(!peers[1].path.what_to_try.is_empty());
    assert_eq!(peers[1].signalling.text, "Signalling: hints only");

    // GET/PUT /v1/settings
    assert_eq!(c.settings().await.unwrap(), Settings::default());
    let patch = SettingsPatch {
        direct_only: Some(false),
        own_relay_url: Some("https://relay.example.net".into()),
        retention_days: Some(3),
        ..Default::default()
    };
    let s = c.update_settings(&patch).await.unwrap();
    assert!(!s.direct_only);
    assert_eq!(s.retention_days, 3);
    assert_eq!(r.core.snapshot().settings, s);
    assert!(!c.status().await.unwrap().direct_only);

    // PUT /v1/open
    let cond = OpenConditions {
        hours: Some(HoursWindow { start: 22, end: 7 }),
        ..Default::default()
    };
    let open = c
        .set_open(&OpenRequest {
            open: true,
            conditions: Some(cond.clone()),
        })
        .await
        .unwrap();
    assert_eq!(open.text, "Open to jobs");
    assert_eq!(open.conditions, cond);
    assert!(r.core.snapshot().status.open.open);

    // PUT /v1/paused
    assert!(c.set_paused(true).await.unwrap().paused);
    assert!(c.status().await.unwrap().paused);
    assert!(!c.set_paused(false).await.unwrap().paused);

    // Pairing: offer, get, the other side joins, confirm.
    let offer = c.pairing_offer().await.unwrap();
    assert_eq!(offer.state, PairingState::WaitingForOther);
    assert!(offer.code.is_some() && offer.ticket.is_some());
    assert_eq!(c.pairing(&offer.id).await.unwrap(), offer);
    r.core.other_side_joins(&offer.id, "Omen 16").unwrap();
    let asked = c.pairing(&offer.id).await.unwrap();
    assert_eq!(asked.question.as_deref(), Some("Pair with Omen 16?"));
    let done = c.pairing_confirm(&offer.id).await.unwrap();
    assert_eq!(done.state, PairingState::Paired);
    // Join, then answer No.
    let join = c
        .pairing_join(&JoinRequest {
            code: "4-amber-kite".into(),
            ticket: None,
        })
        .await
        .unwrap();
    assert_eq!(join.state, PairingState::ConfirmNeeded);
    let cancelled = c.pairing_cancel(&join.id).await.unwrap();
    assert_eq!(cancelled.state, PairingState::Cancelled);

    // Jobs: lists, send, get, cancel, retry.
    let lists = c.jobs().await.unwrap();
    assert_eq!(lists, r.core.snapshot().jobs);
    assert_eq!(lists.running_for_others.len(), 1);
    let job = c
        .send_job(&NewJob {
            job_type: "selftest.hash".into(),
            title: Some("Hash my folder".into()),
            params: vec![JobParam {
                name: "rounds".into(),
                value: ParamValue::Int(3),
            }],
            inputs: vec!["C:/data/folder".into()],
            run_on: Some(omen.clone()),
            direct_only: true,
            time_limit_secs: None,
            expected_secs: None,
            expected_result_bytes: None,
        })
        .await
        .unwrap();
    assert_eq!(job.state, JobState::Offered);
    assert_eq!(job.peer.as_ref().map(|p| p.name.as_str()), Some("Omen 16"));
    assert_eq!(c.job(&job.id).await.unwrap(), job);
    let cancelled = c.cancel_job(&job.id).await.unwrap();
    assert_eq!(cancelled.state, JobState::Cancelled);
    assert_eq!(
        cancelled.cancelled.as_ref().map(|x| x.by.as_str()),
        Some("requester")
    );
    let retried = c.retry_job(&job.id).await.unwrap();
    assert_eq!(retried.state, JobState::Offered);

    // Updates.
    let check = c.check_updates().await.unwrap();
    assert_eq!(check.peers.len(), r.core.snapshot().peers.len());
    let up = c.update_peer(&omen).await.unwrap();
    assert_eq!(up.stage, UpdateStage::Requested);
    c.report_release(&ReleaseReport {
        ticket: AppId::from_bytes(&[7; 16]),
        state: ReleaseState::Checking,
    })
    .await
    .unwrap();

    // Stats and log.
    let stats = c.connection_stats().await.unwrap();
    assert_eq!(stats.attempts, 20);
    let page = c.log(LogQuery::default()).await.unwrap();
    assert!(page.entries.len() >= 2, "{page:?}");
    let newer = c
        .log(LogQuery {
            since: Some(page.next),
            limit: Some(10),
        })
        .await
        .unwrap();
    assert!(newer.entries.is_empty());

    // Events: the stream opens and says so first.
    let mut ev = c.events().await.unwrap();
    match ev.next().await {
        Some(Ok(Event::Connected { api_version, .. })) => assert_eq!(api_version, API_VERSION),
        other => panic!("first event: {other:?}"),
    }
    drop(ev);

    // Cache, remove a computer, quit.
    let cleared = c.clear_cache().await.unwrap();
    assert_eq!(cleared.freed_bytes, 1_500_000_000);
    // Camera sharing (0.6.4): off at start, on, off again.
    let cam = c.camera().await.unwrap();
    assert!(!cam.sharing);
    assert_eq!(cam.text, "Off. Your other PC can't use this PC's camera.");
    assert!(c.set_camera(true).await.unwrap().sharing);
    assert!(!c.set_camera(false).await.unwrap().sharing);
    // Allow peripherals (0.6.4): not chosen at first, on for one PC, read back.
    let per = c.peripherals().await.unwrap();
    assert!(per.peers.iter().all(|p| !p.chosen && !p.allowed));
    let per = c.set_peripherals(&omen, true).await.unwrap();
    let o = per.peers.iter().find(|p| p.id == omen).unwrap();
    assert!(o.allowed && o.chosen);
    assert_eq!(c.peripherals().await.unwrap(), per);
    // An unpaired PC changes nothing.
    let stranger = fake_device_id(0xcc);
    assert!(c.set_peripherals(&stranger, true).await.is_err());
    // Microphone (0.6.4): lent with the switch, Stop, a stream from a PC that lends nothing.
    assert!(c.mic().await.unwrap().sharing);
    assert!(!c.set_mic(false).await.unwrap().sharing);
    assert!(
        c.mic_stream(&mac).await.is_err(),
        "Allow peripherals is off for it"
    );
    let mut ms = c.mic_stream(&omen).await.unwrap();
    match ms.next().await {
        Some(Ok(mic::MicRecord::Json(v))) => assert_eq!(v["type"], "started"),
        other => panic!("first record: {other:?}"),
    }
    match ms.next().await {
        Some(Ok(mic::MicRecord::Audio(a))) => {
            assert_eq!((a.seq, a.pcm.len(), a.gap), (1, 1920, false))
        }
        other => panic!("second record: {other:?}"),
    }
    drop(ms);
    let setup = c.mic_setup().await.unwrap();
    assert!(!setup.live);
    assert_eq!(
        setup,
        c.configure_mic(&mic::ConfigureMic::Receive { source: None })
            .await
            .unwrap()
    );
    let outputs = c.audio_outputs().await.unwrap();
    assert!(c.listen_mic(&omen, String::new()).await.is_err());
    let mut listening = c.listen_mic(&omen, outputs[0].id.clone()).await.unwrap();
    assert!(
        matches!(listening.next().await, Some(Ok(mic::MicRecord::Json(v))) if v["type"]=="started")
    );
    assert!(
        matches!(listening.next().await, Some(Ok(mic::MicRecord::Json(v))) if v["type"]=="ended")
    );
    drop(listening);
    let per = c.set_peripherals(&omen, false).await.unwrap();
    assert!(!per.peers.iter().find(|p| p.id == omen).unwrap().allowed);
    assert!(
        c.set_mic(true).await.is_err(),
        "nothing to lend to with the switch off"
    );
    // A media change never turns on the legacy combined switch.
    assert!(c.camera_stream(&stranger).await.is_err());
    assert!(
        c.set_media(&MediaRequest {
            id: stranger.clone(),
            device: MediaDevice::Mic,
            allowed: true
        })
        .await
        .is_err()
    );
    assert_eq!(c.peripherals().await.unwrap(), per);
    let mut device = MediaRequest {
        id: omen.clone(),
        device: MediaDevice::Camera,
        allowed: true,
    };
    let on = c.set_media(&device).await.unwrap();
    let access = on.peers.iter().find(|p| p.id == omen).unwrap();
    assert!(!access.allowed && access.devices.camera && !access.devices.mic);
    assert!(c.select_camera(&stranger).await.is_err());
    assert_eq!(
        c.select_camera(&omen)
            .await
            .unwrap()
            .virtual_camera
            .source
            .unwrap()
            .id,
        omen
    );
    let mut camera = c.camera_stream(&omen).await.unwrap();
    assert!(matches!(camera.next().await, Some(Ok(ScreenRecord::Json(v))) if v["codec"]=="jpeg"));
    assert!(
        matches!(camera.next().await, Some(Ok(ScreenRecord::Picture(_, j))) if j.starts_with(&[255,216]))
    );
    drop(camera);
    device.allowed = false;
    c.set_media(&device).await.unwrap();
    assert!(c.camera_stream(&omen).await.is_err());
    // Screen sharing: off at start, the empty list, then a source and its pictures.
    let share = c.screen_share().await.unwrap();
    assert!(!share.sharing);
    assert_eq!(share.text, "This screen isn't shared.");
    let shared = c.set_screen_share(true).await.unwrap();
    assert!(shared.sharing && !shared.sound && shared.sound_to.is_none());
    assert!(c.screen_sound(&omen).await.is_err());
    let speaker = c.set_screen_speaker(Some(&omen)).await.unwrap();
    assert_eq!(speaker.sound_to.as_ref().unwrap().id, omen);
    assert_eq!(speaker, c.screen_share().await.unwrap());
    let mut listen = c.speaker_stream(&omen).await.unwrap();
    assert!(
        matches!(listen.next().await, Some(Ok(mic::MicRecord::Json(v))) if v["type"]=="paused")
    );
    assert!(c.set_screen_speaker(None).await.unwrap().sound_to.is_none());
    let target = c.share_screen_to(&omen, true).await.unwrap();
    assert!(target.sound);
    assert_eq!(target.screen_to.unwrap().id, omen);
    let muted = c.share_screen_with_sound(false).await.unwrap();
    assert!(!muted.sound);
    assert_eq!(muted.screen_to.unwrap().id, omen);
    let none = c.screen_sources().await.unwrap();
    assert!(none.sources.is_empty());
    assert_eq!(none.text, NO_SOURCES_TEXT);
    r.core.set_screen_source(&omen, Some((1920, 1080)));
    let one = c.screen_sources().await.unwrap();
    assert_eq!(one.sources[0].peer.name, "Omen 16");
    let q = StreamQuery {
        codecs: vec!["jpeg".into()],
        max_width: 640,
        max_height: 360,
        ..StreamQuery::default()
    };
    // A key picture can be asked for only while that screen is watched here.
    let e = c.screen_key(&omen).await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(409), "conflict"));
    let mut stream = c.screen_stream(&omen, &q).await.unwrap();
    assert!(c.screen_key(&omen).await.unwrap().asked);
    let mut listen = c.screen_sound(&omen).await.unwrap();
    assert!(
        matches!(listen.next().await, Some(Ok(mic::MicRecord::Json(v))) if v["reason"]=="sound_off")
    );
    let ScreenRecord::Json(started) = stream.next().await.unwrap().unwrap() else {
        panic!("the stream starts with JSON");
    };
    assert_eq!(started["type"], "started");
    assert_eq!(
        (started["width"].as_u64(), started["height"].as_u64()),
        (Some(640), Some(360))
    );
    for want in 1..=3 {
        let ScreenRecord::Picture(h, jpeg) = stream.next().await.unwrap().unwrap() else {
            panic!("pictures follow");
        };
        assert_eq!(h.seq, want);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }
    drop(stream);
    r.core.set_screen_source(&omen, None);
    let refused = c
        .screen_stream(&omen, &q)
        .await
        .err()
        .expect("not sharing any more");
    assert_eq!(refused.code(), "conflict");
    // Shared keyboard and mouse: off at start, nobody allowed; then on, Omen
    // allowed on the left; Paste from what Omen copied (the demo has 3 files).
    let input = c.input().await.unwrap();
    assert!(!input.enabled && !input.clipboard);
    assert_eq!(input.mode, "off");
    assert!(input.peers.iter().all(|p| !p.allowed));
    let patch = InputPatch {
        enabled: Some(true),
        peers: vec![InputPeerPatch {
            id: omen.clone(),
            side: Some(ScreenSide::Left),
            allowed: Some(true),
            switch_hotkey: None,
        }],
        ..InputPatch::default()
    };
    let on = c.set_input(&patch).await.unwrap();
    assert!(on.enabled && on.mode == "ready");
    let o = on.peers.iter().find(|p| p.id == omen).unwrap();
    assert!(o.allowed && o.side == ScreenSide::Left);
    assert_eq!(c.release_input().await.unwrap().mode, "ready");
    let session = c.assist(&AssistRequest::Status).await.unwrap();
    assert_eq!(session["active"], false);
    // The full-screen view (0.5.3): opened on a monitor, then closed.
    let v = c.open_view(&omen, Some(0)).await.unwrap();
    let rv = v.remote_view.expect("the view is open");
    assert_eq!(
        (rv.id, rv.monitor_index, rv.by.as_str()),
        (omen.clone(), 0, "api")
    );
    assert!(rv.stream.contains("/stream?"), "{}", rv.stream);
    assert_eq!(v.mode, "controlling");
    let bad = c.open_view(&omen, Some(9)).await.unwrap_err();
    assert_eq!(bad.code(), "conflict");
    let closed = c.close_view().await.unwrap();
    assert!(closed.remote_view.is_none() && closed.mode == "ready");
    let clip = c.clipboard().await.unwrap();
    assert_eq!(clip.peers[0].kind, "files");
    let pasted = c.paste_from(&omen, None).await.unwrap();
    assert!(pasted.text.contains("from Omen 16"), "{pasted:?}");

    // App messages and files (section 9, 0.6.0).
    let mid = AppId::from_bytes(&[0x0f; 16]);
    let posted = c
        .app_post_message(&AppMessageRequest {
            to: omen.clone(),
            channel: "evani.sync".into(),
            id: mid.clone(),
            body: "{\"hello\":1}".into(),
        })
        .await
        .unwrap();
    assert_eq!(posted.state, AppMessageState::Delivered);
    assert_eq!(posted.to.name, "Omen 16");
    let seq = r
        .core
        .app_message_arrives(&omen, "evani.sync", mid.clone(), "{\"hi\":2}");
    let page = c
        .app_messages(&AppMessagesQuery {
            channel: "evani.sync".into(),
            after: 0,
            limit: 100,
            wait_ms: 1000,
        })
        .await
        .unwrap();
    assert_eq!((page.next, page.messages.len()), (seq, 1));
    assert_eq!(page.messages[0].from.id, omen);
    assert!(c.app_ack("evani.sync", seq).await.unwrap().ok);
    let fid = AppId::from_bytes(&[0x7b; 16]);
    let sha = Sha256Hex::from_bytes(&[0x9c; 32]);
    let exp = c
        .app_expect_file(
            &fid,
            &AppFileExpect {
                from: omen.clone(),
                channel: "evani.sync".into(),
                size: 10,
                sha256: sha.clone(),
            },
        )
        .await
        .unwrap();
    assert!(exp.ok);
    assert!(c.app_forget_expected(&fid).await.unwrap().ok);
    let sent = c
        .app_send_file(&AppFileRequest {
            to: omen.clone(),
            channel: "evani.sync".into(),
            id: fid.clone(),
            file: "7b7b.bundle".into(),
            size: 10,
            sha256: sha,
        })
        .await
        .unwrap();
    assert_eq!(sent.direction, AppFileDirection::Sent);
    assert_eq!(
        c.app_files(Some("evani.sync")).await.unwrap().files.len(),
        1
    );
    assert_eq!(c.app_file(&fid).await.unwrap().id, fid);
    assert!(c.app_delete_file(&fid).await.unwrap().ok);
    assert_eq!(c.app_file(&fid).await.unwrap_err().code(), "not_found");
    let removed = c.remove_peer(&mac).await.unwrap();
    assert!(
        removed.ok && removed.text.contains("MacBook Air"),
        "{removed:?}"
    );
    assert!(c.peers().await.unwrap().iter().all(|p| p.id != mac));
    // Remove all pairings (the way out of a refused list, robustness 7).
    let all = c.remove_all_peers().await.unwrap();
    assert!(all.ok && all.text.contains("All pairings"), "{all:?}");
    assert!(c.peers().await.unwrap().is_empty());
    let after = c.status().await.unwrap();
    assert_eq!((after.peers_total, after.pairings_refused), (0, None));
    // Robustness 9 and 4: diagnostics and the adapter list.
    assert!(!c.diagnostics().await.unwrap().text.is_empty());
    assert!(!c.adapters().await.unwrap().adapters.is_empty());
    assert!(c.quit().await.unwrap().ok);
    assert!(r.core.quit_requested());

    // The server counted at least one successful answer for every route.
    let missed: Vec<String> = r
        .server
        .route_hits()
        .into_iter()
        .filter(|(_, n)| *n == 0)
        .map(|(s, _)| s.label())
        .collect();
    assert!(missed.is_empty(), "routes never round-tripped: {missed:?}");
    eprintln!("check 1: {} routes round-tripped", ROUTES.len());
    r.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check1_errors_come_back_as_plain_json_sentences() {
    let r = start(FakeCore::demo()).await;
    let c = &r.client;

    // Unknown computer, job, pairing: 404 with a sentence.
    let e = c.remove_peer(&fake_device_id(0x77)).await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(404), "unknown_peer"));
    assert_eq!(e.to_string(), "That computer isn't on the paired list.");
    let e = c.job(&JobId::from_bytes(&[9; 16])).await.unwrap_err();
    assert_eq!(e.code(), "unknown_job");
    let e = c
        .pairing(&PairingId::from_bytes(&[9; 16]))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_pairing");

    // A finished job can't be cancelled: 409.
    let done = JobId::from_bytes(&[0x03; 16]);
    let e = c.cancel_job(&done).await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(409), "conflict"));

    // Bad IDs, bad bodies, wrong method, unknown path, too large, not JSON.
    let raw = |m: &'static str, p: &'static str, b: Option<&'static str>| {
        let c = c.clone();
        async move {
            c.raw(m, p, RawAuth::Token, b.map(|s| s.as_bytes().to_vec()))
                .await
                .unwrap()
        }
    };
    let bad_id = raw("DELETE", "/v1/peers/not-hex", None).await;
    assert_eq!(bad_id.status, 400);
    let msg = bad_id.json().unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.ends_with('.'), "{msg}");
    assert_eq!(raw("PUT", "/v1/open", Some("{\"open\":")).await.status, 400);
    assert_eq!(raw("PUT", "/v1/open", None).await.status, 400);
    assert_eq!(
        raw("PUT", "/v1/settings", Some("{\"direct_onyl\":true}"))
            .await
            .status,
        400
    );
    assert_eq!(
        raw(
            "PUT",
            "/v1/settings",
            Some("{\"own_relay_url\":\"ftp://x\"}")
        )
        .await
        .status,
        400
    );
    assert_eq!(
        raw("POST", "/v1/jobs", Some("{\"job_type\":\"rm -rf /\"}"))
            .await
            .status,
        400
    );
    assert_eq!(raw("GET", "/v1/log?since=abc", None).await.status, 400);
    let wrong = raw("POST", "/v1/status", None).await;
    assert_eq!(wrong.status, 405);
    assert_eq!(wrong.json().unwrap()["error"]["code"], "method_not_allowed");
    assert_eq!(raw("GET", "/v1/nothing-here", None).await.status, 404);
    let big = format!("{{\"code\":\"{}\"}}", "x".repeat(2 << 20));
    let resp = c
        .raw(
            "POST",
            "/v1/pairing/join",
            RawAuth::Token,
            Some(big.into_bytes()),
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 413);

    // Premium needed: 403 with the reason.
    r.core.set_premium(PremiumState::Missing);
    let e = c
        .set_open(&OpenRequest {
            open: true,
            conditions: None,
        })
        .await
        .unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(403), "premium_needed"));
    assert!(e.to_string().contains("Premium"));
    let e = c.pairing_offer().await.unwrap_err();
    assert_eq!(e.code(), "premium_needed");
    r.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_running_gives_the_plain_sentence_and_shutdown_cleans_up() {
    let dir = settings_folder();
    let c = Client::new(dir.path()).unwrap();
    let e = c.status().await.unwrap_err();
    assert_eq!(e.code(), "not_running");
    if cfg!(windows) {
        assert_eq!(
            e.to_string(),
            "Evani.Link isn't running on this computer. Start it from the Start menu."
        );
    }

    let r = start(FakeCore::new()).await;
    let info_path = r.server.endpoint().info_path();
    let info: EndpointInfo = serde_json::from_slice(&std::fs::read(&info_path).unwrap()).unwrap();
    assert_eq!(info.pid, std::process::id());
    assert_eq!(info.address, r.server.endpoint().address());
    let client = r.client.clone();
    r.server.shutdown().await;
    assert!(
        !info_path.exists(),
        "api-endpoint.json is removed on shutdown"
    );
    assert_eq!(client.status().await.unwrap_err().code(), "not_running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_settings_folders_get_two_endpoints_and_the_token_survives_a_restart() {
    let a = start(FakeCore::new()).await;
    let b = start(FakeCore::new()).await;
    assert_ne!(a.server.endpoint().address(), b.server.endpoint().address());
    a.client.status().await.unwrap();
    b.client.status().await.unwrap();

    let token_before = std::fs::read_to_string(a.dir.path().join(TOKEN_FILE)).unwrap();
    let dir = a.dir;
    a.server.shutdown().await;
    let again = ApiServer::start(
        ServerConfig::new(dir.path()),
        std::sync::Arc::new(FakeCore::new()),
    )
    .await
    .unwrap();
    let token_after = std::fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap();
    assert_eq!(
        token_before, token_after,
        "a valid token is kept across restarts"
    );
    a.client.status().await.unwrap();
    again.shutdown().await;
    b.server.shutdown().await;
}
