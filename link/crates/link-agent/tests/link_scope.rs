//! 0.6.2: "Same network only" (`link_scope`) fails closed, is the default, and
//! narrows at once (the independent review of 0.6.1: M1, S1 and S2), with real
//! `evani-link-agent` processes driven through the local API as Evani.App drives
//! them.
//!
//! | Test | Finding |
//! |---|---|
//! | `a_damaged_settings_file_starts_local_and_is_left_alone_until_the_owner_chooses` | M1 |
//! | `only_the_relay_trial_pc_moves_to_internet_every_other_pc_starts_local` | S1 |
//! | `choosing_same_network_only_starts_the_links_again_at_once` | S2 |
//!
//! Nothing leaves this PC: introductions are off, the agents bind 127.0.0.1, local
//! discovery is off, and the relay address in the trial file is a `.invalid` name
//! that never resolves. Folders are temporary under `.evani/tmp/link-agent/`, and
//! every key-store entry an agent made is removed afterwards.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use link_agent::{AgentDirs, logs, product::forget_secrets, stop};
use link_api::{Client, IntroductionsMode, LinkScope, SettingsPatch};

const AGENT: &str = env!("CARGO_BIN_EXE_evani-link-agent");
/// A start limit on a busy shared PC, not a product timing (see product_loopback.rs).
const START_LIMIT: Duration = Duration::from_secs(180);
const SETTINGS: &str = "link-settings.json";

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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-agent");
    std::fs::create_dir_all(&root).unwrap();
    root
}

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
    fn write(&self, text: &[u8]) {
        std::fs::write(self.path().join(SETTINGS), text).unwrap();
    }
    fn read(&self) -> Vec<u8> {
        std::fs::read(self.path().join(SETTINGS)).unwrap()
    }
    fn text(&self) -> String {
        String::from_utf8(self.read()).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = forget_secrets(self.0.path());
    }
}

struct Agent {
    dir: PathBuf,
    child: Option<Child>,
    c: Client,
}

impl Agent {
    async fn start(name: &str, f: &Folder) -> Agent {
        let child = Command::new(AGENT)
            .arg("--config-dir")
            .arg(f.path())
            .env("EVANI_LINK_TEST_BIND", "127.0.0.1:0")
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .env("EVANI_LINK_DEVICE_NAME", name)
            .env("EVANI_LINK_TEST_FAST", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the agent");
        let c = Client::new(f.path().to_path_buf())
            .unwrap()
            .with_timeout(Duration::from_secs(40));
        let a = Agent {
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

    async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = self.c.quit().await;
            let end = Instant::now() + Duration::from_secs(20);
            while Instant::now() < end {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The agent's own bound address, read from a pairing ticket (then the offer is
    /// cancelled). `None` while its links are starting again.
    async fn addr(&self) -> Option<SocketAddr> {
        let offer = self.c.pairing_offer().await.ok()?;
        let t = link_core::ticket::decode(offer.ticket.as_deref()?).ok()?;
        let _ = self.c.pairing_cancel(&offer.id).await;
        t.ip_addrs().next().copied()
    }

    fn logs(&self) -> String {
        let dirs = AgentDirs::under(&self.dir);
        let mut out = String::new();
        for f in logs::list_files(&dirs.logs, logs::LOG_PREFIX, logs::LOG_EXT) {
            out.push_str(&std::fs::read_to_string(&f.path).unwrap_or_default());
        }
        out
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = stop::request_stop(&AgentDirs::under(&self.dir));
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

/// What 0.5.3 to 0.6.1 saved on an ordinary PC (no link_scope).
const OLD_BUILT_IN: &str = r#"{"introductions":{"choice":"built_in","servers":[]},"direct_only":true,
  "own_relay_url":null,"never_use_signalling":false,"ask_before_peer_update":false,
  "retention_days":7,"cache_cap_bytes":20000000000,"speed_limit_bytes_per_sec":null,
  "keep_awake_for_jobs":true}"#;
/// What they saved on the owner's private relay-trial PCs (introductions "own").
const OLD_RELAY_TRIAL: &str = r#"{"introductions":{"choice":"own","servers":["https://relay.invalid/"]},
  "direct_only":false,"own_relay_url":"https://relay.invalid/","never_use_signalling":false,
  "ask_before_peer_update":false,"retention_days":7,"cache_cap_bytes":20000000000,
  "speed_limit_bytes_per_sec":null,"keep_awake_for_jobs":true}"#;

/// M1: a settings file that is there but damaged starts "Same network only" (the
/// status says so), nothing is saved over it, and only the owner's own choice of a
/// scope starts new settings (the damaged file is kept beside them).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_settings_file_starts_local_and_is_left_alone_until_the_owner_chooses() {
    let f = Folder::new("scope-damaged");
    // Truncated mid-write, after "internet".
    let damaged = br#"{"settings_version":2,"link_scope":"internet","direct_only":tr"#;
    f.write(damaged);
    let mut a = Agent::start("Damaged", &f).await;
    let status = a.c.status().await.unwrap();
    let words = status.settings_refused.clone().expect("the status says so");
    assert!(words.contains("Same network only is on"), "{words}");
    assert_eq!(status.introductions.mode, IntroductionsMode::Off);
    assert_eq!(a.c.settings().await.unwrap().link_scope, LinkScope::Local);
    // Another setting: refused, the file is untouched.
    let e =
        a.c.update_settings(&SettingsPatch {
            retention_days: Some(3),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(e.status(), Some(409), "{e}");
    assert_eq!(f.read(), damaged, "left as it was");
    // The owner chooses again: new settings, the damaged file kept.
    let s =
        a.c.update_settings(&SettingsPatch {
            link_scope: Some(LinkScope::Local),
            retention_days: Some(3),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s.link_scope, LinkScope::Local);
    assert_eq!(s.retention_days, 3);
    let text = f.text();
    assert!(text.contains("\"link_scope\": \"local\""), "{text}");
    assert!(text.contains("\"settings_version\": 2"), "{text}");
    assert_eq!(
        std::fs::read(f.path().join("link-settings.json.damaged")).unwrap(),
        damaged
    );
    assert!(a.c.status().await.unwrap().settings_refused.is_none());
    a.stop().await;
}

/// S1: "Same network only" is the default. A PC that saved settings before 0.6.2
/// starts "Same network only", except the owner's private relay-trial PC
/// (introductions "own"), which moves once to an explicit "Over the internet".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_relay_trial_pc_moves_to_internet_every_other_pc_starts_local() {
    let trial = Folder::new("scope-trial");
    trial.write(OLD_RELAY_TRIAL.as_bytes());
    let mut a = Agent::start("Trial", &trial).await;
    assert_eq!(
        a.c.settings().await.unwrap().link_scope,
        LinkScope::Internet
    );
    let text = trial.text();
    assert!(
        text.contains("\"link_scope\": \"internet\""),
        "written: {text}"
    );
    assert!(text.contains("\"settings_version\": 2"), "{text}");
    a.stop().await;
    // Moved once: started again, it reads its explicit choice and writes nothing.
    let before = trial.read();
    let mut a = Agent::start("Trial", &trial).await;
    assert_eq!(
        a.c.settings().await.unwrap().link_scope,
        LinkScope::Internet
    );
    assert_eq!(trial.read(), before, "only once");
    a.stop().await;

    let ordinary = Folder::new("scope-ordinary");
    ordinary.write(OLD_BUILT_IN.as_bytes());
    let mut b = Agent::start("Ordinary", &ordinary).await;
    assert_eq!(b.c.settings().await.unwrap().link_scope, LinkScope::Local);
    assert_eq!(
        b.c.status().await.unwrap().introductions.mode,
        IntroductionsMode::Off
    );
    let text = ordinary.text();
    assert!(
        text.contains("\"link_scope\": \"local\""),
        "written: {text}"
    );
    b.stop().await;

    let fresh = Folder::new("scope-new");
    let mut c = Agent::start("New", &fresh).await;
    assert_eq!(c.c.settings().await.unwrap().link_scope, LinkScope::Local);
    c.stop().await;
}

/// S2: choosing "Same network only" while running closes the ways in from the
/// internet at once: the router's port mapping is released and the links start
/// again on a new endpoint bound with no relay, no port mapping and no
/// introductions, without a restart. Choosing it again changes nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn choosing_same_network_only_starts_the_links_again_at_once() {
    let f = Folder::new("scope-narrow");
    // A whole 0.6.2 settings file that says "Over the internet" (a partial one is
    // refused as damaged, M1).
    let internet = link_api::Settings {
        link_scope: LinkScope::Internet,
        ..Default::default()
    };
    f.write(&serde_json::to_vec(&internet).unwrap());
    let mut a = Agent::start("Narrow", &f).await;
    assert_eq!(
        a.c.settings().await.unwrap().link_scope,
        LinkScope::Internet
    );
    let before = a.addr().await.expect("bound");
    let s =
        a.c.update_settings(&SettingsPatch {
            link_scope: Some(LinkScope::Local),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s.link_scope, LinkScope::Local);
    wait_until!(
        Duration::from_secs(60),
        "the links start again",
        a.addr().await.is_some_and(|x| x != before)
    );
    let after = a.addr().await;
    wait_until!(
        Duration::from_secs(20),
        "the log says why",
        a.logs()
            .contains("Same network only: Evani.Link starts its links again")
    );
    assert_eq!(a.c.settings().await.unwrap().link_scope, LinkScope::Local);
    assert_eq!(
        a.c.status().await.unwrap().introductions.mode,
        IntroductionsMode::Off
    );
    // Already bound for "Same network only": nothing starts again.
    a.c.update_settings(&SettingsPatch {
        link_scope: Some(LinkScope::Local),
        ..Default::default()
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(a.addr().await, after, "no second start");
    assert_eq!(
        a.logs()
            .matches("Same network only: Evani.Link starts its links again")
            .count(),
        1
    );
    a.stop().await;
}
