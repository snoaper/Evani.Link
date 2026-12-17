//! Screen sharing end to end on this PC: two real `evani-link-agent` processes,
//! each with its own settings folder, paired and linked over 127.0.0.1, driven
//! through the local API exactly as the tray window and Evani.App drive them.
//! The sharing agent shares a moving test pattern (`EVANI_LINK_TEST_SCREEN`), so
//! nothing of this PC's real screen is captured.
//!
//! | Test | Checks |
//! |---|---|
//! | `share_list_watch_and_stop` | sharing starts off; the list is empty (the empty state); turning sharing on lists the PC within a few seconds; watching gets pictures that keep updating on a screen connection of its own (JPEG and, on Windows, H.264), with a summary once a second that has the measured delay; a key picture comes when the viewer asks for one, and asking is refused while nothing is watched; the sharing PC lists its watcher; turning sharing off ends the pictures and empties the list |
//! | `the_links_own_stream_still_carries_pictures` | a viewer that uses the link's own screen stream (what a computer before 0.4.0 has) still gets pictures, a summary without a delay figure, and a key picture when it asks |
//! | `unpaired_agent_cannot_list_or_watch` | an agent that isn't paired sees nothing and can't watch |

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use link_agent::{AgentDirs, product::forget_secrets, stop};
use link_api::{Client, DeviceId, JoinRequest, LinkState, PairingState, ScreenRecord, StreamQuery};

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
        Self::start_with(name, f, &[]).await
    }

    /// With more environment variables for this agent only.
    async fn start_with(name: &str, f: &Folder, env: &[(&str, &str)]) -> Agent {
        let child = Command::new(AGENT)
            .arg("--config-dir")
            .arg(f.path())
            .env("EVANI_LINK_TEST_BIND", "127.0.0.1:0")
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .env("EVANI_LINK_DEVICE_NAME", name)
            .env("EVANI_LINK_TEST_FAST", "1")
            .env("EVANI_LINK_TEST_SCREEN", "pattern:640x360")
            .env_remove("EVANI_LINK_TEST_SCREEN_TRANSPORT")
            .envs(env.iter().copied())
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
}

impl Drop for Agent {
    fn drop(&mut self) {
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

/// Watches `id` from `viewer` and checks that pictures keep coming and changing.
/// Watches `id` from `viewer` and checks what arrives: a `started` record that
/// names the way the pictures travel (`transport`), pictures in order that keep
/// changing, and a `stats` record once a second.
async fn watch_and_check(
    viewer: &Agent,
    id: &DeviceId,
    codec: &str,
    transport: &str,
) -> link_api::ScreenStream {
    let q = StreamQuery {
        codecs: vec![codec.into()],
        ..StreamQuery::default()
    };
    let mut s = viewer.c.screen_stream(id, &q).await.unwrap();
    let ScreenRecord::Json(started) = s.next().await.unwrap().unwrap() else {
        panic!("the stream starts with a JSON record");
    };
    assert_eq!(started["type"], "started");
    assert_eq!(started["codec"], codec);
    assert_eq!(started["width"], 640);
    assert_eq!(started["source"]["name"], "Studio PC");
    assert_eq!(started["transport"], transport, "{started}");
    if transport == "fast" {
        assert!(
            started["encoder"].as_str().is_some_and(|e| !e.is_empty()),
            "the encoder is named: {started}"
        );
    }
    let t0 = Instant::now();
    let mut last = 0;
    let mut fingerprints = std::collections::HashSet::new();
    let mut lat = Vec::new();
    let mut stats: Vec<serde_json::Value> = Vec::new();
    let n = 40;
    let mut secs = 0.0;
    // 40 pictures, then on until a summary came (they come once a second).
    while lat.len() < n || stats.is_empty() {
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "{} pictures and {} summaries in 30 s",
            lat.len(),
            stats.len()
        );
        match s.next().await.unwrap().unwrap() {
            ScreenRecord::Picture(h, data) => {
                assert!(h.seq > last, "pictures in order: {} after {last}", h.seq);
                last = h.seq;
                assert!(!data.is_empty());
                fingerprints.insert(
                    data.iter()
                        .fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(*b as u64)),
                );
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                lat.push(now.saturating_sub(h.captured_unix_ms));
                if lat.len() == n {
                    secs = t0.elapsed().as_secs_f64();
                }
            }
            ScreenRecord::Json(v) if v["type"] == "stats" => stats.push(v),
            ScreenRecord::Json(v) => panic!("unexpected {v}"),
        }
    }
    lat.sort();
    let fps = (n - 1) as f64 / secs;
    let summary = stats.last().unwrap();
    eprintln!(
        "{codec} through the API ({transport}): {n} pictures, {fps:.1} a second, capture-to-API median {} ms; summary {summary}",
        lat[lat.len() / 2]
    );
    assert!(fingerprints.len() > n / 2, "the pictures keep changing");
    assert!(fps >= 10.0, "{fps:.1} pictures a second is too slow");
    assert!(
        lat[lat.len() / 2] < 200,
        "latency median {} ms",
        lat[lat.len() / 2]
    );
    assert_eq!(summary["transport"], transport);
    assert!(summary["fps"].as_u64().is_some_and(|f| f > 0), "{summary}");
    if transport == "fast" {
        // The delay is measured (the two clocks' difference is taken out).
        let p50 = summary["latency_ms"]["p50"].as_f64();
        assert!(p50.is_some_and(|d| (0.0..200.0).contains(&d)), "{summary}");
        assert_eq!(summary["reconnects"], 0);
        assert!(summary["stages_ms"]["encode"].is_number(), "{summary}");
    } else {
        assert!(summary["latency_ms"].is_null(), "{summary}");
    }
    s
}

/// Asks for a key picture through the API and waits for it on the same stream: the
/// pictures carry on (no new `started`), and the key picture comes long before one
/// would by itself.
#[cfg(windows)]
async fn ask_for_a_key_picture(viewer: &Agent, id: &DeviceId, s: &mut link_api::ScreenStream) {
    // A few plain pictures first, so a key picture of the start isn't taken for
    // the answer.
    let t0 = Instant::now();
    let mut plain = 0;
    while plain < 5 {
        assert!(t0.elapsed() < Duration::from_secs(10), "no plain pictures");
        if let ScreenRecord::Picture(h, _) = s.next().await.unwrap().unwrap() {
            plain = if h.key { 0 } else { plain + 1 };
        }
    }
    assert!(viewer.c.screen_key(id).await.unwrap().asked);
    let t = Instant::now();
    let mut waited = 0;
    loop {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "no key picture, {waited} pictures after asking"
        );
        match s.next().await.unwrap().unwrap() {
            ScreenRecord::Picture(h, _) if h.key => break,
            ScreenRecord::Picture(..) => waited += 1,
            ScreenRecord::Json(v) if v["type"] == "stats" => {}
            ScreenRecord::Json(v) => panic!("unexpected {v}"),
        }
    }
    eprintln!(
        "a key picture came {waited} pictures and {:?} after asking",
        t.elapsed()
    );
    assert!(waited <= 20, "{waited} pictures before the key picture");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn share_list_watch_and_stop() {
    let (fa, fb) = (Folder::new("screen-a"), Folder::new("screen-b"));
    let a = Agent::start("Studio PC", &fa).await;
    let b = Agent::start("Omen 16", &fb).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // Sharing starts off on both, and the list is the empty state.
    assert!(!a.c.screen_share().await.unwrap().sharing);
    assert!(!b.c.screen_share().await.unwrap().sharing);
    let none = b.c.screen_sources().await.unwrap();
    assert!(none.sources.is_empty());
    assert_eq!(none.looked_at, 1);
    assert!(
        none.text.contains("Open Evani on the other PC"),
        "{}",
        none.text
    );
    assert!(none.text.contains("Look again"));
    let refused = b.c.screen_stream(&ia, &StreamQuery::default()).await;
    let Err(e) = refused else {
        panic!("watching a PC that isn't sharing must be refused")
    };
    assert!(e.to_string().contains("isn't sharing"), "{e}");
    // A key picture can be asked for only on a screen that is being watched here.
    let e = b.c.screen_key(&ia).await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(409), "conflict"), "{e}");
    assert!(e.to_string().contains("isn't being watched"), "{e}");

    // A turns sharing on: B's list shows it within a few seconds, both by the
    // event (the announcement) and by "Look again".
    let mut events = b.c.events().await.unwrap();
    let on = a.c.set_screen_share(true).await.unwrap();
    assert!(on.sharing);
    let t = Instant::now();
    let heard = loop {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "no screen_sources event"
        );
        match tokio::time::timeout(Duration::from_secs(5), events.next()).await {
            Ok(Some(Ok(link_api::Event::ScreenSources { sources })))
                if !sources.sources.is_empty() =>
            {
                break sources;
            }
            Ok(Some(Ok(_))) => {}
            other => panic!("events stream: {other:?}"),
        }
    };
    eprintln!("listed by the event after {:?}", t.elapsed());
    assert_eq!(heard.sources[0].peer.id, ia);
    let t = Instant::now();
    let look = b.c.screen_sources().await.unwrap();
    eprintln!("Look again answered in {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(3));
    assert_eq!(look.sources.len(), 1);
    let src = &look.sources[0];
    assert_eq!(src.peer.name, "Studio PC");
    assert_eq!((src.width, src.height), (640, 360));
    assert!(src.codecs.contains(&"jpeg".to_string()));

    // B watches A: JPEG, then H.264 (Windows).
    let s = watch_and_check(&b, &ia, "jpeg", "fast").await;
    wait_until!(
        Duration::from_secs(5),
        "A lists B as watching",
        a.c.screen_share()
            .await
            .unwrap()
            .watchers
            .iter()
            .any(|w| w.id == ib)
    );
    assert_eq!(
        a.c.screen_share().await.unwrap().text,
        "Omen 16 is watching this screen."
    );
    drop(s);
    wait_until!(
        Duration::from_secs(10),
        "A sees B stop watching",
        a.c.screen_share().await.unwrap().watchers.is_empty()
    );
    #[cfg(windows)]
    let mut s = watch_and_check(&b, &ia, "h264", "fast").await;
    #[cfg(not(windows))]
    let mut s = watch_and_check(&b, &ia, "jpeg", "fast").await;
    // A reader that starts in the middle asks for a key picture and gets one.
    #[cfg(windows)]
    ask_for_a_key_picture(&b, &ia, &mut s).await;

    // A turns sharing off: B's pictures end with a plain sentence, and the list
    // is empty again.
    a.c.set_screen_share(false).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let ended = loop {
        assert!(Instant::now() < deadline, "the pictures didn't end");
        match s.next().await {
            Some(Ok(ScreenRecord::Picture(..))) => {}
            Some(Ok(ScreenRecord::Json(v))) if v["type"] == "stats" => {}
            Some(Ok(ScreenRecord::Json(v))) => break v,
            other => panic!("stream: {other:?}"),
        }
    };
    assert_eq!(ended["type"], "ended");
    assert_eq!(ended["reason"], "sharing_stopped");
    assert!(
        ended["message"]
            .as_str()
            .unwrap()
            .contains("stopped sharing")
    );
    wait_until!(
        Duration::from_secs(5),
        "B's list is empty again",
        b.c.screen_sources().await.unwrap().sources.is_empty()
    );
}

/// A computer older than 0.4.0 has no screen connections: the pictures then travel
/// on the link's own stream, as before (here the viewer is told to use that way).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_links_own_stream_still_carries_pictures() {
    let (fa, fb) = (Folder::new("screen-a3"), Folder::new("screen-b3"));
    let a = Agent::start("Studio PC", &fa).await;
    let b = Agent::start_with(
        "Omen 16",
        &fb,
        &[("EVANI_LINK_TEST_SCREEN_TRANSPORT", "classic")],
    )
    .await;
    pair(&a, &b).await;
    let (ia, _ib) = both_ready(&a, &b).await;
    assert!(a.c.set_screen_share(true).await.unwrap().sharing);
    drop(watch_and_check(&b, &ia, "jpeg", "classic").await);
    #[cfg(windows)]
    {
        let mut s = watch_and_check(&b, &ia, "h264", "classic").await;
        ask_for_a_key_picture(&b, &ia, &mut s).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpaired_agent_cannot_list_or_watch() {
    let (fa, fc) = (Folder::new("screen-a2"), Folder::new("screen-c"));
    let a = Agent::start("Studio PC", &fa).await;
    let c = Agent::start("Stranger", &fc).await;
    a.c.set_screen_share(true).await.unwrap();
    let ia = a.id().await;
    // Not paired: nothing to list, and watching A is refused as an unknown computer.
    let list = c.c.screen_sources().await.unwrap();
    assert!(list.sources.is_empty());
    assert_eq!(list.looked_at, 0);
    match c.c.screen_stream(&ia, &StreamQuery::default()).await {
        Err(e) => assert_eq!(e.code(), "unknown_peer", "{e}"),
        Ok(_) => panic!("an unpaired computer must not watch"),
    }
    let e = c.c.screen_key(&ia).await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(404), "unknown_peer"), "{e}");
    assert!(a.c.screen_share().await.unwrap().watchers.is_empty());
}
