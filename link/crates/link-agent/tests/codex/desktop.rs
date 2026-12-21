use super::*;
use link_api::{AssistRequest, InputPatch};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
struct Stdio {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
    n: u32,
}
impl Drop for Stdio {
    fn drop(&mut self) {
        let _ = self.child.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Stdio {
    fn new(agent: &Agent) -> Self {
        let bin = std::env::var_os("EVANI_BRIDGE_TEST_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(AGENT)
                    .with_file_name(format!("evani-link-codex{}", std::env::consts::EXE_SUFFIX))
            });
        let mut child = Command::new(bin)
            .arg("mcp")
            .env("EVANI_LINK_CONFIG_DIR", &agent.dir)
            .stdin(StdioPipe::piped())
            .stdout(StdioPipe::piped())
            .spawn()
            .expect("Build link-codex before the integration test");
        let reader = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            reader,
            n: 0,
        }
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.n += 1;
        let msg = json!({"jsonrpc":"2.0","id":self.n,"method":method,"params":params});
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{msg}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        let msg: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["id"], self.n);
        msg["result"].clone()
    }
    fn call(&mut self, name: &str, a: Value) -> Result<Value, String> {
        let r = self.rpc("tools/call", json!({"name":name,"arguments":a}));
        let t = r["content"][0]["text"].as_str().unwrap();
        if r["isError"] == true {
            return Err(t.into());
        }
        if name == "link_screen" {
            assert_eq!(r["content"][1]["mimeType"], "image/jpeg");
            assert!(
                r["content"][1]["data"]
                    .as_str()
                    .unwrap()
                    .starts_with("/9j/")
            );
        }
        Ok(serde_json::from_str(t).unwrap())
    }
}
use std::process::Stdio as StdioPipe;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Requires the complete local release, including bridge and jobhost"]
async fn paired_console() {
    let mut env = vec![
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
        ("EVANI_LINK_TEST_NO_TRAY", "1"),
    ];
    let (mut fa, mut fb, mut fc) = (
        Folder::new("desk"),
        Folder::new("laptop"),
        Folder::new("studio"),
    );
    if cfg!(all(target_os = "macos", feature = "isolated-desktop-test")) {
        env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
        for folder in [&mut fa, &mut fb, &mut fc] {
            folder.ephemeral_keys = true;
        }
    }
    let a = Agent::start("Desk", &fa, &env).await;
    let b = Agent::start("Laptop", &fb, &env).await;
    let c = Agent::start("Studio", &fc, &env).await;
    let mut m = Stdio::new(&a);
    assert_eq!(
        m.rpc("initialize", json!({"protocolVersion":"2025-06-18"}))["serverInfo"]["name"],
        "evani-link"
    );
    assert_eq!(
        m.rpc("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .len(),
        11
    );
    assert!(m.call("link_screen", json!({"computer":"Laptop"})).is_err());
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    pair(&a, &c).await;
    let (_, ic) = both_ready(&a, &c).await;
    assert_eq!(
        m.call("link_computers", json!({})).unwrap()["paired"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    println!("Paired two separate workers with one central console.");
    let update = m
        .call("link_update", json!({"computer":ib,"action":"status"}))
        .unwrap();
    assert_eq!(
        update["running_build"],
        include_str!("../../../../APP_VERSION").trim()
    );
    assert_eq!(update["state"], "local_only");
    let blocked = m
        .call("link_update", json!({"computer":ib,"action":"install"}))
        .unwrap();
    assert_eq!(blocked["stage"], "failed");
    assert!(
        m.call(
            "link_update",
            json!({"computer":ib,"action":"install","url":"https://invalid.invalid/"})
        )
        .is_err()
    );
    assert!(
        m.call("link_update", json!({"computer":ib,"action":"change"}))
            .is_err()
    );
    println!(
        "Build checks work without screen access. Unapproved installations and custom sources were refused."
    );
    assert!(m.call("link_screen", json!({"computer":"Laptop"})).is_err());
    for x in [&b, &c] {
        x.c.set_screen_share(true).await.unwrap();
        x.c.set_input(&InputPatch {
            enabled: Some(true),
            clipboard_with_input: Some(false),
            ..allow(&ia)
        })
        .await
        .unwrap();
    }
    // Exercise the real network receiver with a disposable tray stand-in.
    // These test agents have no tray and can never install software.
    use link_api::{ReleaseReport, ReleaseState as State};
    let flag = b.dir.join("auto-update.enabled");
    std::fs::write(&flag, b"1").unwrap();
    b.c.update_settings(&SettingsPatch {
        ask_before_peer_update: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    let ask = m
        .call("link_update", json!({"computer":ib,"action":"install"}))
        .unwrap();
    assert_eq!(ask["stage"], "failed");
    assert!(ask["message"].as_str().unwrap().contains("approval"));
    b.c.update_settings(&SettingsPatch {
        ask_before_peer_update: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    let mut stream = b.c.events().await.unwrap();
    let response = m
        .call("link_update", json!({"computer":ib,"action":"install"}))
        .unwrap();
    assert_eq!(response["stage"], "requested");
    let ticket = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Event::SignedUpdate { ticket, peer } = stream.next().await.unwrap().unwrap() {
                assert_eq!(peer.id, ia);
                break ticket;
            }
        }
    })
    .await
    .unwrap();
    let report = |state| ReleaseReport {
        ticket: ticket.clone(),
        state,
    };
    assert!(
        b.c.report_release(&report(State::Installing))
            .await
            .is_err()
    );
    b.c.report_release(&report(State::Checking)).await.unwrap();
    let again = m
        .call("link_update", json!({"computer":ib,"action":"install"}))
        .unwrap();
    assert_eq!(again["stage"], "checking");
    b.c.report_release(&report(State::Waiting)).await.unwrap();
    assert_eq!(
        m.call("link_update", json!({"computer":ib,"action":"status"}))
            .unwrap()["state"],
        "waiting"
    );
    std::fs::remove_file(&flag).unwrap();
    assert!(
        b.c.report_release(&report(State::Installing))
            .await
            .is_err()
    );
    println!(
        "The receiver coalesced repeat requests and honoured a local cancellation before restart."
    );
    wait_until!(
        Duration::from_secs(30),
        "two shared screens",
        a.c.screen_sources().await.unwrap().sources.len() == 2
    );
    let snap = m.call("link_screen", json!({"computer":ib})).unwrap();
    assert_eq!(snap["width"], 640);
    assert_eq!(snap["pointer_there"]["mode"], "ready");
    assert_eq!(snap["pointer_there"]["hidden_by_link"], false);
    let watch = m
        .call("link_computers", json!({"computer":ib,"watch_seconds":1}))
        .unwrap();
    let observation = &watch["handoff"];
    assert!(observation["samples"].as_u64().unwrap() > 0);
    assert_eq!(observation["access_ended"], false);
    assert_eq!(observation["parked_motion_samples"], 0);
    assert!(
        m.call("link_computers", json!({"computer":ib,"watch_seconds":31}))
            .is_err()
    );
    // Observation and taking a screenshot must not grant input access.
    let denied = m
        .call(
            "link_input",
            json!({"computer":ib,"frame":snap["frame"],"action":"click","x":55,"y":66}),
        )
        .unwrap_err();
    assert!(denied.contains("Codex tab"), "{denied}");
    b.c.assist(&AssistRequest::Grant { peer: ia.clone() })
        .await
        .unwrap();
    let mut n = 0;
    for mut action in [
        json!({"action":"click","x":100,"y":150}),
        json!({"action":"key","key":"Ctrl+S"}),
        json!({"action":"key","key":"Cmd+S"}),
        json!({"action":"type","text":"Hello!"}),
        json!({"action":"drag","x":40,"y":40,"end_x":180,"end_y":100}),
        json!({"action":"scroll","steps":2,"x":55,"y":66}),
    ] {
        tokio::time::sleep(Duration::from_millis(110)).await;
        let shot = m.call("link_screen", json!({"computer":"Laptop"})).unwrap();
        action["frame"] = shot["frame"].clone();
        action["computer"] = json!(ic);
        assert!(m.call("link_input", action.clone()).is_err());
        action["computer"] = json!(ib);
        assert_eq!(
            m.call("link_input", action.clone()).unwrap()["accepted"],
            true
        );
        assert!(m.call("link_input", action).is_err());
        n += 1;
    }
    assert_eq!(
        b.c.assist(&AssistRequest::Status).await.unwrap()["actions"],
        n
    );
    println!(
        "Captured fresh JPEGs, blocked unapproved, replayed and wrong-device input, exercised mouse, key, text, drag and scroll on a recording sink."
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    let file = fa.path().join("share.txt");
    let contents = b"Evani Link transfer check";
    std::fs::write(&file, contents).unwrap();
    let sent = m
        .call("link_send_file", json!({"computer":"Laptop","path":file}))
        .unwrap();
    let id = link_api::AppId::parse(sent["transfer"]["id"].as_str().unwrap()).unwrap();
    wait_until!(
        Duration::from_secs(30),
        "inbox verified",
        b.c.app_file(&id)
            .await
            .is_ok_and(|f| f.state == link_api::AppFileState::Done)
    );
    let target = b.c.app_file(&id).await.unwrap().path.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), contents);
    println!("Verified a private inbox transfer byte for byte.");
    b.c.release_input().await.unwrap();
    assert_eq!(
        b.c.assist(&AssistRequest::Status).await.unwrap()["active"],
        false
    );
    let shot = m.call("link_screen", json!({"computer":"Laptop"})).unwrap();
    assert!(
        m.call(
            "link_input",
            json!({"computer":"Laptop","frame":shot["frame"],"action":"key","key":"Tab"})
        )
        .is_err()
    );
    b.c.assist(&AssistRequest::Grant { peer: ia.clone() })
        .await
        .unwrap();
    b.c.set_paused(true).await.unwrap();
    b.c.set_paused(false).await.unwrap();
    assert_eq!(
        b.c.assist(&AssistRequest::Status).await.unwrap()["active"],
        false
    );
    b.c.assist(&AssistRequest::Grant { peer: ia.clone() })
        .await
        .unwrap();
    let mut deny = allow(&ia);
    deny.peers[0].allowed = Some(false);
    b.c.set_input(&deny).await.unwrap();
    b.c.set_input(&allow(&ia)).await.unwrap();
    assert_eq!(
        b.c.assist(&AssistRequest::Status).await.unwrap()["active"],
        false
    );
    b.c.assist(&AssistRequest::Grant { peer: ia.clone() })
        .await
        .unwrap();
    b.c.set_screen_share(false).await.unwrap();
    assert_eq!(
        b.c.assist(&AssistRequest::Status).await.unwrap()["active"],
        false
    );
    println!(
        "Local release, pause, unticking the controller and disabling sharing revoked access."
    );
    // Permission to send to another computer never grants access in reverse.
    let mut reverse = Stdio::new(&b);
    reverse.rpc("initialize", json!({"protocolVersion":"2025-06-18"}));
    a.c.set_screen_share(true).await.unwrap();
    a.c.set_input(&InputPatch {
        enabled: Some(true),
        clipboard_with_input: Some(false),
        ..allow(&ib)
    })
    .await
    .unwrap();
    wait_until!(
        Duration::from_secs(30),
        "controller sharing back",
        b.c.screen_sources()
            .await
            .unwrap()
            .sources
            .iter()
            .any(|s| s.peer.id == ia)
    );
    let back = json!({"computer":ia,"path":target});
    assert!(reverse.call("link_send_file", back.clone()).is_err());
    a.c.assist(&AssistRequest::Grant { peer: ib.clone() })
        .await
        .unwrap();
    let shot = reverse.call("link_screen", json!({"computer":ia})).unwrap();
    reverse
        .call(
            "link_input",
            json!({"computer":ia,"frame":shot["frame"],"action":"key","key":"Ctrl+S"}),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(125)).await;
    let receipt = reverse.call("link_send_file", back).unwrap();
    let rid = link_api::AppId::parse(receipt["transfer"]["id"].as_str().unwrap()).unwrap();
    wait_until!(
        Duration::from_secs(30),
        "return transfer verified",
        a.c.app_file(&rid)
            .await
            .is_ok_and(|f| f.state == link_api::AppFileState::Done)
    );
    let received = a.c.app_file(&rid).await.unwrap().path.unwrap();
    assert_eq!(std::fs::read(received).unwrap(), contents);
    a.c.assist(&AssistRequest::Stop).await.unwrap();
    a.c.set_screen_share(false).await.unwrap();
    println!("Verified independent reverse permission, screen, input and file round trip.");
    open(&b).await;
    open(&c).await;
    wait_until!(
        Duration::from_secs(20),
        "open to jobs",
        a.peer(&ib).await.unwrap().open.open && a.peer(&ic).await.unwrap().open.open
    );
    let result = m
        .call(
            "link_run",
            json!({"computers":["Laptop","Studio"],"task":"hash","path":file}),
        )
        .unwrap();
    for req in result["requests"].as_array().unwrap() {
        assert!(req["job"].is_object(), "{req}");
        let id = link_api::JobId::parse(req["job"]["id"].as_str().unwrap()).unwrap();
        let job = wait_job_end(&a, &id, Duration::from_secs(75)).await;
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(
            job.peer.unwrap().id.as_str(),
            req["computer"].as_str().unwrap()
        );
        assert!(
            Path::new(&job.result_folder.unwrap())
                .join("hashes.txt")
                .is_file()
        );
    }
    println!("Completed two targeted jobs and retrieved both results.");
}

// Two simultaneous directions with no physical sensors, system drivers,
// input grants, saved personal keys or real peer connections.
#[cfg(any(not(target_os = "macos"), feature = "isolated-desktop-test"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Runs with the isolated desktop integration suite"]
async fn media_both_ways() {
    use link_api::{MediaDevice, MediaRequest, ScreenRecord, mic::MicRecord};
    let mut env = vec![
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
        ("EVANI_LINK_TEST_CAMERA", "pattern"),
        ("EVANI_LINK_TEST_VCAM", "ready"),
        ("EVANI_LINK_TEST_MIC", "tone:440"),
        ("EVANI_LINK_TEST_NO_TRAY", "1"),
    ];
    let (mut fa, mut fb, mut fc) = (Folder::new("one"), Folder::new("two"), Folder::new("three"));
    if cfg!(all(target_os = "macos", feature = "isolated-desktop-test")) {
        env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
        for f in [&mut fa, &mut fb, &mut fc] {
            f.ephemeral_keys = true;
        }
    }
    let a = Agent::start("One", &fa, &env).await;
    let b = Agent::start("Two", &fb, &env).await;
    // Identical user-visible names must not make the virtual camera pick the wrong machine.
    let c = Agent::start("Two", &fc, &env).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    pair(&a, &c).await;
    let (_, ic) = both_ready(&a, &c).await;
    let grant = |id: &DeviceId, device, allowed| MediaRequest {
        id: id.clone(),
        device,
        allowed,
    };
    assert!(a.c.camera_stream(&ib).await.is_err());
    assert!(a.c.mic_stream(&ib).await.is_err());
    assert!(
        b.c.set_media(&grant(&ic, MediaDevice::Camera, true))
            .await
            .is_err()
    );
    for (owner, id) in [(&a, &ib), (&b, &ia)] {
        let p = owner
            .c
            .set_media(&grant(id, MediaDevice::Mic, true))
            .await
            .unwrap();
        let access = p.peers.iter().find(|p| &p.id == id).unwrap();
        assert!(!access.chosen && !access.allowed && access.devices.mic);
        assert!(!access.devices.camera && !access.devices.input && !access.devices.screen);
        owner
            .c
            .set_media(&grant(id, MediaDevice::Camera, true))
            .await
            .unwrap();
        assert!(!owner.c.screen_share().await.unwrap().sharing);
        assert!(!owner.c.input().await.unwrap().enabled);
    }
    assert!(c.c.camera_stream(&ia).await.is_err());
    assert!(c.c.mic_stream(&ia).await.is_err());
    for (viewer, source) in [(&a, &ib), (&b, &ia)] {
        wait_until!(
            Duration::from_secs(12),
            "camera and microphone announced only to the intended peer",
            viewer
                .c
                .camera()
                .await
                .unwrap()
                .sources
                .iter()
                .any(|x| &x.id == source)
                && viewer
                    .c
                    .mic()
                    .await
                    .unwrap()
                    .sources
                    .iter()
                    .any(|x| &x.id == source)
        );
    }
    assert!(c.c.camera().await.unwrap().sources.is_empty());
    assert!(c.c.mic().await.unwrap().sources.is_empty());
    let mut av = a.c.camera_stream(&ib).await.unwrap();
    let mut bv = b.c.camera_stream(&ia).await.unwrap();
    let mut am = a.c.mic_stream(&ib).await.unwrap();
    let mut bm = b.c.mic_stream(&ia).await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        for video in [&mut av, &mut bv] {
            assert!(matches!(video.next().await, Some(Ok(ScreenRecord::Json(v))) if v["codec"]=="jpeg"));
            let mut n = 0;
            while n < 4 {
                match video.next().await.unwrap().unwrap() {
                    ScreenRecord::Picture(h, bytes) => {
                        assert!(bytes.starts_with(&[255,216]) && bytes.ends_with(&[255,217]));
                        assert_eq!((h.width,h.height),(1280,720));
                        n += 1;
                    }
                    ScreenRecord::Json(v) => assert_ne!(v["type"], "ended", "{v}"),
                }
            }
        }
        for sound in [&mut am, &mut bm] {
            assert!(matches!(sound.next().await, Some(Ok(MicRecord::Json(v))) if v["sample_rate"]==48000));
            let mut n = 0;
            while n < 8 {
                match sound.next().await.unwrap().unwrap() {
                    MicRecord::Audio(a) => {
                        assert_eq!(a.pcm.len(), 1920);
                        assert!(a.pcm.iter().any(|x| *x != 0));
                        n += 1;
                    }
                    MicRecord::Json(v) => assert_ne!(v["type"], "ended", "{v}"),
                    _ => {}
                }
            }
        }
    }).await.expect("bidirectional camera and microphone");
    println!("Received 720p JPEG and 48 kHz PCM in both directions. Third peer refused.");
    a.c.set_media(&grant(&ib, MediaDevice::Camera, false))
        .await
        .unwrap();
    wait_until!(
        Duration::from_secs(5),
        "revoked camera closed",
        a.c.camera().await.unwrap().in_use_by.is_none()
    );
    assert!(a.c.mic().await.unwrap().in_use_by.is_some());
    assert!(b.c.camera().await.unwrap().in_use_by.is_some());
    assert!(b.c.camera_stream(&ia).await.is_err());
    a.c.set_media(&grant(&ib, MediaDevice::Mic, false))
        .await
        .unwrap();
    wait_until!(
        Duration::from_secs(5),
        "revoked microphone closed",
        a.c.mic().await.unwrap().in_use_by.is_none()
    );
    assert!(b.c.mic_stream(&ia).await.is_err());
    drop((av, bv, am, bm));
    wait_until!(
        Duration::from_secs(8),
        "viewer close ends both captures",
        b.c.camera().await.unwrap().in_use_by.is_none()
            && b.c.mic().await.unwrap().in_use_by.is_none()
    );
    println!("Stopping one device left the others alone. Closing the viewer stopped capture.");

    #[cfg(feature = "isolated-desktop-test")]
    {
        use link_api::mic::ConfigureMic;
        let endpoint = |source| ConfigureMic::Receive { source };
        let choose = |id: &str| ConfigureMic::Choose {
            input: id.into(),
            follow: false,
            mouse: None,
        };
        let setup = a.c.mic_setup().await.unwrap();
        assert!(setup.installed);
        assert_eq!(setup.inputs[0].id, "tone");
        assert!(!setup.live);
        assert!(
            a.c.configure_mic(&choose("internal-speakers"))
                .await
                .is_err()
        );
        assert_eq!(
            a.c.configure_mic(&choose("tone"))
                .await
                .unwrap()
                .preferences
                .input
                .as_deref(),
            Some("tone")
        );
        assert!(!a.c.mic().await.unwrap().sharing);
        assert!(
            a.c.configure_mic(&endpoint(Some(ic.clone())))
                .await
                .is_err()
        );
        assert!(
            b.c.configure_mic(&endpoint(Some(ia.clone())))
                .await
                .is_err()
        );
        a.c.configure_mic(&endpoint(Some(ib.clone())))
            .await
            .unwrap();
        wait_until!(
            Duration::from_secs(8),
            "an app can read the pinned virtual microphone",
            a.c.mic_setup().await.unwrap().live && b.c.mic().await.unwrap().in_use_by.is_some()
        );
        a.c.set_paused(true).await.unwrap();
        wait_until!(
            Duration::from_secs(5),
            "pause ends call capture",
            !a.c.mic_setup().await.unwrap().live && b.c.mic().await.unwrap().in_use_by.is_none()
        );
        a.c.set_paused(false).await.unwrap();
        wait_until!(
            Duration::from_secs(8),
            "route resumes after pause",
            a.c.mic_setup().await.unwrap().live
        );
        b.c.set_media(&grant(&ia, MediaDevice::Mic, false))
            .await
            .unwrap();
        wait_until!(
            Duration::from_secs(5),
            "turning off microphone at source mutes the route",
            !a.c.mic_setup().await.unwrap().live && b.c.mic().await.unwrap().in_use_by.is_none()
        );
        c.c.set_media(&grant(&ia, MediaDevice::Mic, true))
            .await
            .unwrap();
        wait_until!(
            Duration::from_secs(5),
            "same-name microphone is offered",
            a.c.mic().await.unwrap().sources.iter().any(|s| s.id == ic)
        );
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert!(c.c.mic().await.unwrap().in_use_by.is_none());
        assert!(!a.c.mic_setup().await.unwrap().live);
        b.c.set_media(&grant(&ia, MediaDevice::Mic, true))
            .await
            .unwrap();
        wait_until!(
            Duration::from_secs(8),
            "route only reconnects to the saved microphone",
            a.c.mic_setup().await.unwrap().live && b.c.mic().await.unwrap().in_use_by.is_some()
        );
        a.c.configure_mic(&endpoint(None)).await.unwrap();
        wait_until!(
            Duration::from_secs(5),
            "turning off the receiving switch ends the app session",
            b.c.mic().await.unwrap().in_use_by.is_none()
        );
        assert!(a.c.mic_setup().await.unwrap().preferences.receive.is_none());
        c.c.set_media(&grant(&ia, MediaDevice::Mic, false))
            .await
            .unwrap();
        println!(
            "Call route passed physical selection, pause, revoke, same-name isolation, reconnect and Stop."
        );
        assert!(a.c.listen_mic(&ib, String::new()).await.is_err());
        let mut playback = a.c.listen_mic(&ib, "isolated-silent".into()).await.unwrap();
        assert!(
            matches!(playback.next().await, Some(Ok(MicRecord::Json(v))) if v["type"]=="started")
        );
        assert!(b.c.mic().await.unwrap().in_use_by.is_some());
        if std::env::var("EVANI_LINK_LONG_MEDIA_TEST").as_deref() == Ok("1") {
            let start = std::time::Instant::now();
            let mut pulses = 0;
            tokio::time::timeout(Duration::from_secs(50), async {
                while start.elapsed() < Duration::from_secs(32) {
                    let record = playback
                        .next()
                        .await
                        .expect("playback open")
                        .expect("playback healthy");
                    match record {
                        MicRecord::Json(v) if v["type"] == "playing" => pulses += 1,
                        other => panic!("unexpected local playback response {other:?}"),
                    }
                }
            })
            .await
            .unwrap();
            assert!(pulses >= 6);
            println!(
                "Sustained playback for {:?} with {pulses} heartbeats and no PCM in UI.",
                start.elapsed()
            );
        }
        drop(playback);
        wait_until!(
            Duration::from_secs(8),
            "controller disconnect closes the listening session",
            b.c.mic().await.unwrap().in_use_by.is_none()
        );
    }
    use link_api::{InputChoice, InputDevice, InputPatch};
    let patch = |device, allowed| InputPatch {
        share: Some(InputChoice {
            id: ib.clone(),
            device,
            allowed,
        }),
        ..Default::default()
    };
    let only_mic = b.c.peripherals().await.unwrap();
    let changed =
        a.c.set_input(&patch(InputDevice::Clipboard, true))
            .await
            .unwrap();
    assert!(changed.sharing_copies && !changed.enabled);
    assert!(!changed.peers.iter().any(|p| p.allowed));
    let changed =
        a.c.set_input(&patch(InputDevice::Keyboard, true))
            .await
            .unwrap();
    assert!(changed.enabled && !changed.peers.iter().any(|p| p.allowed));
    let third = changed.peers.iter().find(|p| p.id == ic).unwrap();
    assert_eq!(third.sharing, Some(link_api::InputSharing::default()));
    let changed =
        a.c.set_input(&patch(InputDevice::Control, true))
            .await
            .unwrap();
    assert!(changed.peers.iter().find(|p| p.id == ib).unwrap().allowed);
    assert!(!changed.peers.iter().find(|p| p.id == ic).unwrap().allowed);
    let after = b.c.peripherals().await.unwrap();
    assert_eq!(only_mic.peers[0].media, after.peers[0].media);
    assert!(!a.c.screen_share().await.unwrap().sharing);
    assert!(!a.c.mic().await.unwrap().sharing);
    assert!(!a.c.camera().await.unwrap().sharing);
    println!("Clipboard, sending, and control choices stayed separate across three agents.");

    assert!(a.c.select_camera(&ic).await.is_err(), "not yet offered");
    c.c.set_media(&grant(&ia, MediaDevice::Camera, true))
        .await
        .unwrap();
    wait_until!(
        Duration::from_secs(8),
        "two offers with the same name",
        a.c.camera().await.unwrap().sources.len() == 2
    );
    let sources = a.c.camera().await.unwrap().sources;
    assert_eq!(sources[0].name, sources[1].name);
    assert_ne!(sources[0].id, sources[1].id);
    for id in [&ib, &ic, &ib, &ic] {
        let state = a.c.select_camera(id).await.unwrap();
        assert_eq!(&state.virtual_camera.source.unwrap().id, id);
        wait_until!(
            Duration::from_secs(8),
            "camera selection is bound by ID",
            a.c.camera()
                .await
                .unwrap()
                .virtual_camera
                .source
                .is_some_and(|s| &s.id == id)
        );
    }
    assert!(b.c.camera().await.unwrap().in_use_by.is_none());
    assert!(c.c.camera().await.unwrap().in_use_by.is_none());
    c.c.set_media(&grant(&ia, MediaDevice::Camera, false))
        .await
        .unwrap();
    wait_until!(
        Duration::from_secs(8),
        "selected source disappeared, no substitution",
        {
            let state = a.c.camera().await.unwrap();
            state.sources.len() == 1
                && state.sources[0].id == ib
                && state.virtual_camera.source.is_none()
        }
    );
    assert!(a.c.select_camera(&ic).await.is_err());
    assert_eq!(
        a.c.select_camera(&ib)
            .await
            .unwrap()
            .virtual_camera
            .source
            .unwrap()
            .id,
        ib
    );
    println!("Identical camera names stayed separate and losing one never switched to the other.");
}

// Separately opted into. Two synthetic agents, one actual installed virtual
// input, no real microphone, permissions, playback, pairing or saved keys.
#[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Requires explicit opt-in and an installed, idle Evani.Link Microphone"]
async fn installed_call_input() {
    use link_api::{MediaDevice, MediaRequest, mic::ConfigureMic};
    let Some(reader) = std::env::var_os("EVANI_LINK_MAC_TEST_READER") else {
        return;
    };
    let mut env = vec![
        ("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"),
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_NO_TRAY", "1"),
        ("EVANI_LINK_TEST_CAMERA", "pattern"),
        ("EVANI_LINK_TEST_MIC", "tone:1000"),
    ];
    let (mut fa, mut fb) = (Folder::new("source"), Folder::new("call"));
    fa.ephemeral_keys = true;
    fb.ephemeral_keys = true;
    let a = Agent::start("Mic", &fa, &env).await;
    env.push(("EVANI_LINK_TEST_VIRTUAL_MIC", "installed"));
    let b = Agent::start("Call", &fb, &env).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    let prefs = b.c.mic_setup().await.unwrap();
    assert!(prefs.installed);
    a.c.set_media(&MediaRequest {
        id: ib,
        device: MediaDevice::Mic,
        allowed: true,
    })
    .await
    .unwrap();
    wait_until!(
        Duration::from_secs(8),
        "source offered",
        !b.c.mic().await.unwrap().sources.is_empty()
    );
    b.c.configure_mic(&ConfigureMic::Receive { source: Some(ia) })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(!b.c.mic_setup().await.unwrap().live);
    assert!(a.c.mic().await.unwrap().in_use_by.is_none());
    let run = tokio::task::spawn_blocking(move || Command::new(reader).status().unwrap());
    wait_until!(
        Duration::from_secs(8),
        "virtual device has PCM",
        b.c.mic_setup().await.unwrap().live
    );
    assert!(a.c.mic().await.unwrap().in_use_by.is_some());
    assert!(run.await.unwrap().success());
    wait_until!(
        Duration::from_secs(5),
        "application close releases the physical side",
        a.c.mic().await.unwrap().in_use_by.is_none() && !b.c.mic_setup().await.unwrap().live
    );
    b.c.configure_mic(&ConfigureMic::Receive { source: None })
        .await
        .unwrap();
    println!("Virtual input started on demand, received the network tone and released the source.");
}

// Prove the gate on the actual encrypted microphone stream. Moving the
// synthetic pointer here must not tear down the receiver or leak samples.
#[cfg(feature = "isolated-desktop-test")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Runs with the isolated desktop integration suite"]
async fn microphone_handoffs() {
    use link_api::{
        MediaDevice, MediaRequest,
        mic::{ConfigureMic, MicRecord},
    };
    let mut env = vec![
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
        ("EVANI_LINK_TEST_CAMERA", "pattern"),
        ("EVANI_LINK_TEST_MIC", "tone:440"),
        ("EVANI_LINK_TEST_NO_TRAY", "1"),
    ];
    let (mut fa, mut fb) = (Folder::new("cursor-source"), Folder::new("cursor-target"));
    if cfg!(target_os = "macos") {
        env.push(("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1"));
        fa.ephemeral_keys = true;
        fb.ephemeral_keys = true;
    }
    let a = Agent::start("Mic owner", &fa, &env).await;
    let b = Agent::start("Call app", &fb, &env).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    let select = |follow, mouse| ConfigureMic::Choose {
        input: "tone".into(),
        follow,
        mouse,
    };
    assert!(a.c.configure_mic(&select(true, None)).await.is_err());
    for (peer, id) in [(&a, &ib), (&b, &ia)] {
        peer.c
            .set_input(&InputPatch {
                enabled: Some(true),
                clipboard_with_input: Some(false),
                ..allow(id)
            })
            .await
            .unwrap();
    }
    wait_until!(
        Duration::from_secs(25),
        "both synthetic sessions are ready",
        input_peer(&a.c.input().await.unwrap(), &ib).state == "ready"
            && input_peer(&b.c.input().await.unwrap(), &ia).state == "ready"
    );
    a.c.configure_mic(&select(true, None)).await.unwrap();
    a.c.set_media(&MediaRequest {
        id: ib.clone(),
        device: MediaDevice::Mic,
        allowed: true,
    })
    .await
    .unwrap();
    let mut feed = b.c.mic_stream(&ia).await.unwrap();
    async fn sound(feed: &mut link_api::MicStream, audible: bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut matching = 0;
            while matching < 10 {
                match feed.next().await.unwrap().unwrap() {
                    MicRecord::Audio(a) => {
                        let signal = a.pcm.iter().any(|b| *b != 0);
                        matching = if signal == audible { matching + 1 } else { 0 };
                    }
                    MicRecord::Json(v) => assert_ne!(v["type"], "ended"),
                    _ => {}
                }
            }
        })
        .await
        .expect(if audible {
            "waiting for shared mic"
        } else {
            "waiting for silence"
        });
    }
    sound(&mut feed, false).await;
    wait_until!(
        Duration::from_secs(8),
        "outbound synthetic pointer",
        a.c.open_view(&ib, None).await.is_ok()
    );
    sound(&mut feed, true).await;
    a.c.close_view().await.unwrap();
    sound(&mut feed, false).await;
    a.c.configure_mic(&select(true, Some(ib.clone())))
        .await
        .unwrap();
    sound(&mut feed, true).await;
    wait_until!(
        Duration::from_secs(8),
        "inbound synthetic pointer",
        b.c.open_view(&ia, None).await.is_ok()
    );
    sound(&mut feed, false).await;
    b.c.close_view().await.unwrap();
    sound(&mut feed, true).await;
    a.c.configure_mic(&select(false, None)).await.unwrap();
    sound(&mut feed, true).await;
    b.c.open_view(&ia, None).await.unwrap();
    sound(&mut feed, true).await;
    b.c.close_view().await.unwrap();
    a.c.set_paused(true).await.unwrap();
    wait_until!(
        Duration::from_secs(5),
        "pausing the owner closes its mic",
        a.c.mic().await.unwrap().in_use_by.is_none()
    );
    a.c.set_paused(false).await.unwrap();
    a.c.configure_mic(&select(true, Some(ib.clone())))
        .await
        .unwrap();
    b.c.set_media(&MediaRequest {
        id: ia.clone(),
        device: MediaDevice::Mic,
        allowed: true,
    })
    .await
    .unwrap();
    let receive_b = ConfigureMic::Receive {
        source: Some(ib.clone()),
    };
    wait_until!(
        Duration::from_secs(8),
        "other microphone offered",
        a.c.mic().await.unwrap().sources.iter().any(|s| s.id == ib)
    );
    // Refuse to interrupt a running handoff, but allow switching to the
    // other mic after its owner has stopped sharing.
    assert!(a.c.configure_mic(&receive_b).await.is_err());
    a.c.set_media(&MediaRequest {
        id: ib.clone(),
        device: MediaDevice::Mic,
        allowed: false,
    })
    .await
    .unwrap();
    let saved = a.c.configure_mic(&receive_b).await.unwrap().preferences;
    assert!(!saved.follow && !saved.local && saved.mouse.is_none());
    assert_eq!(saved.receive, Some(ib));
    let stopped =
        a.c.configure_mic(&ConfigureMic::Receive { source: None })
            .await
            .unwrap()
            .preferences;
    assert!(stopped.receive.is_none() && !stopped.local);
    println!(
        "Follow mouse delivered silent and audible PCM for both mouse locations. Both computers kept the call live."
    );
}

#[path = "shared_screen.rs"]
mod shared_screen;
