//! Camera sharing end to end on this PC (0.6.4): two real `evani-link-agent` processes, each
//! with its own settings folder, paired and linked over 127.0.0.1 (this computer: the home
//! network), driven through the local API as Evani.App drives them.
//!
//! Nothing real is used: the sharing agent's camera is a moving test pattern
//! (`EVANI_LINK_TEST_CAMERA`), and the other agent's virtual camera is a stand-in that a "call
//! app" opens at once (`EVANI_LINK_TEST_VCAM=open`): nothing is added to Windows, no real
//! camera is opened.
//!
//! | Test | Checks |
//! |---|---|
//! | `switch_pictures_off_and_unpair` | the camera isn't lent before "Allow peripherals" is on; turning it on shows the PC as a source on the other one, whose virtual camera gets pictures that decode (its count climbs) while the sharing PC names who uses its camera; Stop (`PUT /v1/camera` false) ends the pictures within a second and the virtual camera says why; lending it again brings them back by itself; unpairing ends them and the virtual camera goes; nothing new is saved in either settings folder but logs |
//! | `the_camera_waits_for_the_switch` | with the switch on for no PC the camera isn't lent, and putting it on is refused (409) |

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use link_agent::{AgentDirs, product::forget_secrets, stop};
use link_api::{
    CameraState, Client, DeviceId, JoinRequest, LinkState, PairingState, VirtualCameraState,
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
    async fn start(name: &str, f: &Folder) -> Agent {
        Agent::start_with(name, f, "open").await
    }

    async fn start_with(name: &str, f: &Folder, vcam: &str) -> Agent {
        let child = Command::new(AGENT)
            .arg("--config-dir")
            .arg(f.path())
            .env("EVANI_LINK_TEST_BIND", "127.0.0.1:0")
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .env("EVANI_LINK_DEVICE_NAME", name)
            .env("EVANI_LINK_TEST_FAST", "1")
            .env("EVANI_LINK_TEST_SCREEN", "pattern:640x360")
            // Never a real camera, never a real virtual camera.
            .env("EVANI_LINK_TEST_CAMERA", "pattern")
            .env("EVANI_LINK_TEST_VCAM", vcam)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the agent");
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

    async fn camera(&self) -> CameraState {
        self.c.camera().await.unwrap()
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

/// The camera lines of an agent's log files (for a failure's message).
fn print_camera_log(dir: &Path) {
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
                    l.contains("camera") || l.contains("error") || l.contains("warn")
                }) {
                    eprintln!("{line}");
                }
            }
        }
    }
}

/// Every file in a settings folder and its size, logs left out.
fn files(dir: &Path) -> BTreeMap<PathBuf, u64> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let rel = p.strip_prefix(dir).unwrap().to_path_buf();
            let low = rel.to_string_lossy().to_lowercase();
            if low.contains("log") {
                continue;
            }
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(p),
                Ok(m) => {
                    out.insert(rel, m.len());
                }
                Err(_) => {}
            }
        }
    }
    out
}

/// Files that are new, or grew by more than a few kilobytes (a single camera picture is
/// over 1 MB unencoded and tens of kilobytes encoded).
fn grown(before: &BTreeMap<PathBuf, u64>, after: &BTreeMap<PathBuf, u64>) -> Vec<String> {
    after
        .iter()
        .filter(|(p, n)| match before.get(*p) {
            // New and over 1 KB: the unpair's own bookkeeping (the app store's empty temp
            // file, the rewritten paired list) stays under it; a picture never would.
            None => **n > 1024,
            Some(b) => **n > b + 8 * 1024,
        })
        .map(|(p, n)| format!("{} ({n} bytes)", p.display()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn switch_pictures_off_and_unpair() {
    let (fa, fb) = (Folder::new("camera-a"), Folder::new("camera-b"));
    let a = Agent::start("Studio PC", &fa).await;
    let b = Agent::start("Omen", &fb).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // Not lent before "Allow peripherals" is on; nothing offered, so no virtual camera.
    let (ca, cb) = (a.camera().await, b.camera().await);
    assert!(!ca.sharing && !cb.sharing);
    assert_eq!(ca.text, "Off. Your other PC can't use this PC's camera.");
    assert!(cb.sources.is_empty());
    assert_eq!(cb.virtual_camera.state, VirtualCameraState::None);

    // A turns on Allow peripherals for B: B lists A, makes "Studio PC camera", a call app
    // opens it at once and pictures come and decode; A names B as the PC using its camera.
    a.c.set_peripherals(&ib, true).await.unwrap();
    let saved_a = files(fa.path());
    let saved_b = files(fb.path());
    assert!(a.camera().await.sharing);
    let began = Instant::now();
    let took = loop {
        let c = b.camera().await;
        if c.sources.iter().any(|s| s.id == ia)
            && c.virtual_camera.state == VirtualCameraState::InUse
            && c.virtual_camera.pictures >= 15
        {
            break began.elapsed();
        }
        if began.elapsed() > Duration::from_secs(30) {
            let ca = a.camera().await;
            for (who, dir) in [("A", fa.path()), ("B", fb.path())] {
                eprintln!("---- {who}'s log (camera lines) ----");
                print_camera_log(dir);
            }
            panic!(
                "B's virtual camera got no pictures in 30 s.
B: {c:#?}
A: {ca:#?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let cb = b.camera().await;
    assert_eq!(
        cb.virtual_camera.name.as_deref(),
        Some("Studio PC camera"),
        "{cb:?}"
    );
    assert_eq!(cb.setup, link_api::CameraSetup::Ready);
    let ca = a.camera().await;
    assert_eq!(ca.in_use_by.as_ref().map(|p| &p.id), Some(&ib), "{ca:?}");
    assert_eq!(ca.text, "Omen is using this camera.");
    eprintln!("pictures after {took:?}");
    // They keep coming.
    let n1 = b.camera().await.virtual_camera.pictures;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let n2 = b.camera().await.virtual_camera.pictures;
    assert!(n2 >= n1 + 20, "pictures stalled: {n1} then {n2} in 2 s");

    // Stop is instant: A's camera is let go within a second, B's camera says why.
    let t = Instant::now();
    let off = a.c.set_camera(false).await.unwrap();
    assert!(!off.sharing);
    wait_until!(
        Duration::from_secs(1),
        "A's camera is let go",
        a.camera().await.in_use_by.is_none()
    );
    let off_took = t.elapsed();
    wait_until!(
        Duration::from_secs(5),
        "B's camera says the camera was switched off",
        {
            let v = b.camera().await.virtual_camera;
            v.state == VirtualCameraState::NoPicture && v.text.contains("switched off")
        }
    );
    eprintln!("off took {off_took:?}");
    let stopped = b.camera().await.virtual_camera.pictures;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let still = b.camera().await.virtual_camera.pictures;
    assert!(still <= stopped + 1, "pictures kept coming after off");

    // Lent again: the call app that still has the camera open gets pictures by itself.
    a.c.set_camera(true).await.unwrap();
    wait_until!(
        Duration::from_secs(20),
        "pictures come back after on again",
        {
            let v = b.camera().await.virtual_camera;
            v.state == VirtualCameraState::InUse && v.pictures >= 5
        }
    );
    assert!(a.camera().await.in_use_by.is_some());

    // B unpairs: A's camera is let go at once and B's virtual camera goes.
    let t = Instant::now();
    b.c.remove_peer(&ia).await.unwrap();
    wait_until!(
        Duration::from_secs(3),
        "A's camera is let go after the unpair",
        a.camera().await.in_use_by.is_none()
    );
    eprintln!("unpair took {:?}", t.elapsed());
    wait_until!(
        Duration::from_secs(5),
        "B's virtual camera is gone",
        b.camera().await.virtual_camera.state == VirtualCameraState::None
    );

    // Nothing was recorded or saved: no new files and nothing that grew, logs aside.
    let (after_a, after_b) = (files(fa.path()), files(fb.path()));
    let (ga, gb) = (grown(&saved_a, &after_a), grown(&saved_b, &after_b));
    // Unpairing rewrites the paired list (a few hundred bytes); nothing else may appear.
    assert!(ga.is_empty(), "the sharing PC saved: {ga:?}");
    assert!(gb.is_empty(), "the other PC saved: {gb:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_camera_waits_for_the_switch() {
    let f = Folder::new("camera-switch");
    let a = Agent::start("Studio PC", &f).await;
    assert!(
        !a.camera().await.sharing,
        "not lent with the switch on for no PC"
    );
    let refused = a.c.set_camera(true).await.unwrap_err();
    assert_eq!(refused.status(), Some(409), "{refused}");
    assert!(
        refused.to_string().contains("Allow peripherals"),
        "{refused}"
    );
    assert!(!a.camera().await.sharing);
}

/// How many times an agent's logs say a camera couldn't be added.
fn refusals(dir: &Path) -> usize {
    let mut n = 0;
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
                n += text
                    .lines()
                    .filter(|l| l.contains("couldn't be added"))
                    .count();
            }
        }
    }
    n
}

/// 21 Nov 2026: with Windows' camera privacy setting blocking the virtual camera, the agent tried again at once,
/// about 850 times a second (a whole processor core, an 8 MB log every half minute). Now a failed camera is tried
/// again after 2 s, then 4, 8 …: a handful of tries in 7 s, and the card says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_camera_is_not_tried_again_at_once() {
    let (fa, fb) = (
        Folder::new("camera-refused-a"),
        Folder::new("camera-refused-b"),
    );
    let a = Agent::start("Studio PC", &fa).await;
    let b = Agent::start_with("Omen", &fb, "fail").await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;
    a.c.set_peripherals(&ib, true).await.unwrap();
    wait_until!(
        Duration::from_secs(30),
        "B says its camera couldn't be added",
        {
            let v = b.camera().await.virtual_camera;
            v.state == VirtualCameraState::Failed && v.text.contains("(test)")
        }
    );
    let first = Instant::now();
    tokio::time::sleep(Duration::from_secs(7)).await;
    let n = refusals(fb.path());
    eprintln!("{n} tries in {:?}", first.elapsed());
    // the first, then after 2 s and 4 s more (8 s would be the next): 3, one more for a peer event at most
    assert!(n >= 2, "it is tried again after a wait ({n})");
    assert!(n <= 5, "tried {n} times in 7 s: it is tried again at once");
    assert_eq!(
        b.camera().await.virtual_camera.state,
        VirtualCameraState::Failed
    );
}
