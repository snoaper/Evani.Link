//! "Allow peripherals" end to end on this PC (0.6.4): two real `evani-link-agent` processes,
//! each with its own settings folder, paired and linked over 127.0.0.1 (this computer: the home
//! network), driven through the local API as Evani.App drives them.
//!
//! Nothing real is used: the screen and camera are test patterns, the microphone is a test
//! tone, the virtual camera a stand-in a "call app" opens at once, and keyboard and mouse run
//! on stand-ins (`EVANI_LINK_TEST_*`).
//!
//! | Test | Checks |
//! |---|---|
//! | `one_switch_lends_every_device_and_off_ends_them` | not chosen keeps today's behaviour (the screen follows "Share this screen", no camera or microphone); On lends the screen, camera and microphone at once (pictures, decoded camera pictures, sound to two readers sharing one feed) and ticks Keyboard & mouse; Off ends the sound, the camera and the screen within two seconds, unticks Keyboard & mouse, and "Share this screen" can't let that PC back in |
//! | `the_switch_is_remembered_and_a_bad_file_is_off` | the switch holds after a restart (the camera and microphone are lent from the start); a damaged file is Off for every PC until it is set again, and is kept |
//! | `an_older_pc_gets_nothing_new` | a PC on another version shows `update_needed` and is lent nothing, even with the switch on; an unknown PC is a 404 and changes nothing |

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use link_agent::{AgentDirs, product::forget_secrets, stop};
use link_api::{
    Client, DeviceId, JoinRequest, LinkState, PairingState, PeripheralsLink, PeripheralsState,
    ScreenRecord, StreamQuery, VirtualCameraState, mic::MicRecord,
};

const AGENT: &str = env!("CARGO_BIN_EXE_evani-link-agent");
const START_LIMIT: Duration = Duration::from_secs(90);

macro_rules! wait_until {
    ($limit:expr, $what:expr, $cond:expr) => {{
        let started = Instant::now();
        loop {
            if $cond {
                break started.elapsed();
            }
            assert!(
                started.elapsed() < $limit,
                "timed out after {:?}: {}",
                $limit,
                $what
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }};
}

fn tmp_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join(".evani")
        .join("tmp")
        .join("link-agent");
    std::fs::create_dir_all(&root).unwrap();
    root
}

/// A settings folder; its key-store entries are removed when it goes.
struct Folder(tempfile::TempDir);

impl Folder {
    fn new(tag: &str) -> Self {
        Folder(
            tempfile::Builder::new()
                .prefix(&format!("{tag}-"))
                .tempdir_in(tmp_root())
                .unwrap(),
        )
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = forget_secrets(self.0.path());
    }
}

struct Agent {
    name: String,
    dir: PathBuf,
    child: Option<Child>,
    c: Client,
}

impl Agent {
    async fn start(name: &str, f: &Folder, extra: &[(&str, &str)]) -> Agent {
        let mut cmd = Command::new(AGENT);
        cmd.arg("--config-dir")
            .arg(f.path())
            .env("EVANI_LINK_TEST_BIND", "127.0.0.1:0")
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .env("EVANI_LINK_DEVICE_NAME", name)
            .env("EVANI_LINK_TEST_FAST", "1")
            // Never a real screen, camera, virtual camera, microphone, mouse or keyboard.
            .env("EVANI_LINK_TEST_SCREEN", "pattern:640x360")
            .env("EVANI_LINK_TEST_CAMERA", "pattern")
            .env("EVANI_LINK_TEST_VCAM", "open")
            .env("EVANI_LINK_TEST_MIC", "tone")
            .env("EVANI_LINK_TEST_INPUT", "synthetic")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let child = cmd.spawn().expect("start the agent");
        let c = Client::new(f.path().to_path_buf())
            .unwrap()
            .with_timeout(Duration::from_secs(20));
        let a = Agent {
            name: name.into(),
            dir: f.path().to_path_buf(),
            child: Some(child),
            c,
        };
        wait_until!(
            START_LIMIT,
            format!("{name} answers"),
            a.c.status().await.is_ok()
        );
        a
    }

    async fn id(&self) -> DeviceId {
        self.c.status().await.unwrap().device.id
    }

    async fn link(&self, id: &DeviceId) -> Option<LinkState> {
        self.c
            .peers()
            .await
            .ok()?
            .into_iter()
            .find(|p| &p.id == id)
            .map(|p| p.link)
    }

    async fn periph(&self) -> PeripheralsState {
        self.c.peripherals().await.unwrap()
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let dirs = AgentDirs::under(&self.dir);
            let _ = stop::request_stop(&dirs);
            let end = Instant::now() + Duration::from_secs(15);
            while Instant::now() < end {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn pair(a: &Agent, b: &Agent) {
    let offer = a.c.pairing_offer().await.unwrap();
    let join =
        b.c.pairing_join(&JoinRequest {
            code: offer.code.clone().expect("a code"),
            ticket: offer.ticket.clone(),
        })
        .await
        .unwrap();
    wait_until!(
        Duration::from_secs(30),
        format!("{} and {} both ask the question", a.name, b.name),
        a.c.pairing(&offer.id).await.unwrap().state == PairingState::ConfirmNeeded
            && b.c.pairing(&join.id).await.unwrap().state == PairingState::ConfirmNeeded
    );
    a.c.pairing_confirm(&offer.id).await.unwrap();
    b.c.pairing_confirm(&join.id).await.unwrap();
    wait_until!(
        Duration::from_secs(30),
        format!("{} and {} are paired", a.name, b.name),
        a.c.pairing(&offer.id).await.unwrap().state == PairingState::Paired
            && b.c.pairing(&join.id).await.unwrap().state == PairingState::Paired
    );
}

async fn both_ready(a: &Agent, b: &Agent) -> (DeviceId, DeviceId) {
    let (ia, ib) = (a.id().await, b.id().await);
    wait_until!(
        Duration::from_secs(40),
        format!("{} and {} are linked", a.name, b.name),
        a.link(&ib).await == Some(LinkState::Ready) && b.link(&ia).await == Some(LinkState::Ready)
    );
    (ia, ib)
}

fn peer<'a>(s: &'a PeripheralsState, id: &DeviceId) -> &'a link_api::PeripheralsPeer {
    s.peers
        .iter()
        .find(|p| &p.id == id)
        .unwrap_or_else(|| panic!("{id:?} is listed: {s:#?}"))
}

/// The microphone lines of an agent's log files (for a failure's message).
fn print_log(dir: &Path, words: &[&str]) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.to_string_lossy().to_lowercase().contains("log")
                && let Ok(text) = std::fs::read_to_string(&p)
            {
                for line in text.lines().filter(|l| {
                    let l = l.to_lowercase();
                    words.iter().any(|w| l.contains(w)) || l.contains("warn")
                }) {
                    eprintln!("{line}");
                }
            }
        }
    }
}

/// Reads a microphone stream until `n` sound records came (each 20 ms of 48 kHz mono); returns
/// the `started` record.
async fn hear(s: &mut link_api::MicStream, n: usize) -> serde_json::Value {
    let mut started = None;
    let mut got = 0;
    let r = tokio::time::timeout(Duration::from_secs(20), async {
        while got < n {
            match s.next().await.expect("the stream goes on").unwrap() {
                MicRecord::Json(v) if v["type"] == "started" => started = Some(v),
                MicRecord::Json(v) => panic!("unexpected {v}"),
                MicRecord::Audio(a) => {
                    assert_eq!(a.pcm.len(), 1920, "20 ms of 16-bit mono at 48 kHz");
                    got += 1;
                }
                MicRecord::Other(_) => {}
            }
        }
    })
    .await;
    assert!(r.is_ok(), "only {got} of {n} sound records came");
    started.expect("the stream starts with `started`")
}

/// Reads a microphone stream until it ends; returns the `ended` record.
async fn ended(s: &mut link_api::MicStream, limit: Duration) -> serde_json::Value {
    tokio::time::timeout(limit, async {
        loop {
            match s.next().await {
                Some(Ok(MicRecord::Json(v))) if v["type"] == "ended" => return v,
                Some(Ok(_)) => {}
                other => panic!("the stream stopped without `ended`: {other:?}"),
            }
        }
    })
    .await
    .expect("the sound ends in time")
}

#[tokio::test(flavor = "multi_thread")]
async fn one_switch_lends_every_device_and_off_ends_them() {
    let (fa, fb) = (Folder::new("periph-a"), Folder::new("periph-b"));
    let a = Agent::start("Studio PC", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // Not chosen (as right after the update): nothing new is lent, and the screen still
    // follows "Share this screen".
    let s = a.periph().await;
    let p = peer(&s, &ib);
    assert!(!p.chosen && !p.allowed, "{p:?}");
    assert_eq!(p.state, PeripheralsLink::Ready, "{p:?}");
    assert!(
        !p.devices.camera && !p.devices.mic && !p.devices.screen,
        "{p:?}"
    );
    assert!(
        s.supports.screen && s.supports.camera && s.supports.mic,
        "{s:?}"
    );
    let refused = a.c.set_camera(true).await.unwrap_err();
    assert_eq!(refused.status(), Some(409), "{refused}");
    assert_eq!(
        refused.status(),
        b.c.set_mic(true).await.unwrap_err().status()
    );
    let refused = b.c.mic_stream(&ia).await.err().expect("not lent");
    assert_eq!(refused.status(), Some(409), "{refused}");
    a.c.set_screen_share(true).await.unwrap();
    assert!(
        peer(&a.periph().await, &ib).devices.screen,
        "Share this screen as before"
    );
    let off = a.c.set_screen_share(false).await.unwrap();
    assert!(!off.sharing);
    assert!(!peer(&a.periph().await, &ib).devices.screen);

    // On: A lends B its screen, camera and microphone at once.
    let on = a.c.set_peripherals(&ib, true).await.unwrap();
    let p = peer(&on, &ib);
    assert!(p.chosen && p.allowed, "{p:?}");
    assert!(
        p.devices.screen && p.devices.camera && p.devices.mic,
        "{p:?}"
    );
    assert!(p.changed_unix_ms > 0);
    assert!(a.c.camera().await.unwrap().sharing);
    assert!(a.c.mic().await.unwrap().sharing);
    assert!(
        !a.c.screen_share().await.unwrap().sharing,
        "the owner's own Share this screen stays as it was"
    );
    if on.supports.input {
        let i = a.c.input().await.unwrap();
        assert!(i.enabled, "Keyboard & mouse is turned on");
        assert!(
            i.peers.iter().any(|x| x.id == ib && x.allowed),
            "B is ticked: {i:?}"
        );
    }

    // The microphone: B hears A's tone; two readers share one feed (one listener on A).
    wait_until!(
        Duration::from_secs(10),
        "B lists A's microphone",
        b.c.mic().await.unwrap().sources.iter().any(|s| s.id == ia)
    );
    let mut s1 = b.c.mic_stream(&ia).await.unwrap();
    let started = hear(&mut s1, 10).await;
    assert_eq!(started["codec"], "pcm_s16le", "{started}");
    assert_eq!(started["sample_rate"], 48000, "{started}");
    assert_eq!(started["source"]["id"], serde_json::json!(ia), "{started}");
    let mut s2 = b.c.mic_stream(&ia).await.unwrap();
    hear(&mut s2, 5).await;
    let m = a.c.mic().await.unwrap();
    assert_eq!(m.in_use_by.as_ref().map(|p| &p.id), Some(&ib), "{m:?}");
    assert_eq!(m.text, "Omen is listening to this microphone.");

    // The camera: B's call app gets pictures from A's camera.
    let began = Instant::now();
    loop {
        let c = b.c.camera().await.unwrap();
        if c.virtual_camera.state == VirtualCameraState::InUse && c.virtual_camera.pictures >= 5 {
            break;
        }
        if began.elapsed() > Duration::from_secs(30) {
            for (who, dir) in [("A", fa.path()), ("B", fb.path())] {
                eprintln!("---- {who}'s log ----");
                print_log(dir, &["camera"]);
            }
            panic!("B's virtual camera got no pictures in 30 s: {c:#?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The screen: B sees A's screen with A's "Share this screen" off.
    let q = StreamQuery {
        codecs: vec!["jpeg".into()],
        ..StreamQuery::default()
    };
    let mut screen = b.c.screen_stream(&ia, &q).await.unwrap();
    let pic = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let ScreenRecord::Picture(..) = screen.next().await.unwrap().unwrap() {
                return;
            }
        }
    })
    .await;
    assert!(pic.is_ok(), "a picture of A's screen arrives");

    // Off: every stream of B ends at once, and B is unticked.
    let t = Instant::now();
    let off = a.c.set_peripherals(&ib, false).await.unwrap();
    let p = peer(&off, &ib);
    assert!(p.chosen && !p.allowed, "{p:?}");
    assert!(
        !p.devices.screen && !p.devices.camera && !p.devices.mic && !p.devices.input,
        "{p:?}"
    );
    let e = ended(&mut s1, Duration::from_secs(3)).await;
    assert_eq!(e["reason"], "sharing_stopped", "{e}");
    let sound_took = t.elapsed();
    ended(&mut s2, Duration::from_secs(3)).await;
    wait_until!(
        Duration::from_secs(2),
        "A's camera and microphone are let go",
        a.c.camera().await.unwrap().in_use_by.is_none()
            && a.c.mic().await.unwrap().in_use_by.is_none()
    );
    let screen_end = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match screen.next().await {
                Some(Ok(ScreenRecord::Json(v))) if v["type"] == "ended" => return Some(v),
                Some(Ok(_)) => {}
                _ => return None,
            }
        }
    })
    .await;
    assert!(screen_end.is_ok(), "A's screen stops for B");
    eprintln!(
        "sound ended {sound_took:?} after Off; all ended {:?}",
        t.elapsed()
    );
    assert!(!a.c.camera().await.unwrap().sharing);
    assert!(!a.c.mic().await.unwrap().sharing);
    let i = a.c.input().await.unwrap();
    assert!(
        i.peers.iter().all(|x| x.id != ib || !x.allowed),
        "B is unticked: {i:?}"
    );

    // While Off, A's own switches can't let B back in.
    a.c.set_screen_share(true).await.unwrap();
    assert!(!peer(&a.periph().await, &ib).devices.screen);
    let refused = b.c.screen_stream(&ia, &q).await.err().expect("still off");
    assert_eq!(refused.status(), Some(409), "{refused}");
    assert!(a.c.set_camera(true).await.is_err());
    assert!(b.c.mic_stream(&ia).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_switch_is_remembered_and_a_bad_file_is_off() {
    let (fa, fb) = (Folder::new("periph-keep-a"), Folder::new("periph-keep-b"));
    let mut a = Agent::start("Studio PC", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;
    a.c.set_peripherals(&ib, true).await.unwrap();
    // A Stop isn't remembered; the switch is.
    a.c.set_mic(false).await.unwrap();
    a.stop();

    let mut a = Agent::start("Studio PC", &fa, &[]).await;
    let p = peer(&a.periph().await, &ib).clone();
    assert!(p.chosen && p.allowed, "remembered: {p:?}");
    assert!(
        a.c.camera().await.unwrap().sharing,
        "the camera follows the switch from the start"
    );
    assert!(
        a.c.mic().await.unwrap().sharing,
        "a Stop lasts until a restart"
    );
    a.stop();

    // A damaged file: Off for every PC, kept when the switch is set again.
    let file = fa.path().join("peripherals.json");
    std::fs::write(&file, "{ this is not json").unwrap();
    let a = Agent::start("Studio PC", &fa, &[]).await;
    let s = a.periph().await;
    let p = peer(&s, &ib);
    assert!(!p.allowed && p.chosen, "fail closed: {p:?}");
    assert!(s.text.contains("off for every PC"), "{}", s.text);
    assert!(!a.c.camera().await.unwrap().sharing);
    assert!(!a.c.mic().await.unwrap().sharing);
    let again = a.c.set_peripherals(&ib, true).await.unwrap();
    assert!(peer(&again, &ib).allowed);
    assert!(fa.path().join("peripherals.json.damaged").exists());
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["version"], 1, "{saved}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_pc_gets_nothing_new() {
    let (fa, fb) = (Folder::new("periph-old-a"), Folder::new("periph-old-b"));
    let a = Agent::start("Studio PC", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // An unknown PC: 404, and nothing changes.
    let stranger = DeviceId::parse(&"c3".repeat(32)).unwrap();
    let before = a.periph().await;
    let err = a.c.set_peripherals(&stranger, true).await.unwrap_err();
    assert_eq!(err.code(), "unknown_peer", "{err}");
    assert_eq!(a.periph().await.peers, before.peers);

    a.c.set_peripherals(&ib, true).await.unwrap();
    b.stop();
    b = Agent::start("Omen", &fb, &[("EVANI_LINK_TEST_VERSION", "0.2.99")]).await;
    wait_until!(
        Duration::from_secs(40),
        "A sees that Omen needs an update",
        a.link(&ib).await == Some(LinkState::UpdateNeeded)
    );
    let s = a.periph().await;
    let p = peer(&s, &ib);
    assert_eq!(p.state, PeripheralsLink::UpdateNeeded, "{p:?}");
    assert!(p.allowed, "the switch itself is kept: {p:?}");
    assert_eq!(
        p.devices,
        link_api::Devices::default(),
        "nothing is lent: {p:?}"
    );
    assert!(p.text.contains("version"), "{}", p.text);
    // The older PC can't use anything here.
    let err = b.c.mic_stream(&ia).await.err().expect("not linked");
    assert_eq!(err.status(), Some(409), "{err}");
    assert!(
        b.c.screen_stream(&ia, &StreamQuery::default())
            .await
            .is_err()
    );
}

/// The owner's report (19 November 2026): with Allow peripherals on for each other (the one
/// switch Evani.App has), what is copied on one PC must be offered to the other. Evani.App
/// ships no tray, so nothing else can turn "Share what I copy" on.
#[tokio::test(flavor = "multi_thread")]
async fn the_one_switch_shares_what_is_copied_too() {
    let (fa, fb) = (Folder::new("clip-a"), Folder::new("clip-b"));
    let a = Agent::start("Studio PC", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    let on = a.c.set_peripherals(&ib, true).await.unwrap();
    b.c.set_peripherals(&ia, true).await.unwrap();
    if !on.supports.input {
        return; // no Premium in this build: keyboard and mouse can't be lent at all
    }
    for (who, x) in [("A", &a), ("B", &b)] {
        let i = x.c.input().await.unwrap();
        assert!(i.enabled, "{who}: Keyboard & mouse is on: {i:?}");
        let c = x.c.clipboard().await.unwrap();
        assert!(
            c.sharing,
            "{who}: what is copied is shared with the PC it lends its keyboard and mouse to: {c:?}"
        );
    }
}
