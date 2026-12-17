//! The product end to end on this PC: real `evani-link-agent` processes, each with
//! its own settings folder, linked over 127.0.0.1 and driven through the local
//! control API exactly as the CLI and the tray drive them.
//!
//! | Test | BUILD-PLAN check |
//! |---|---|
//! | `pair_link_events_and_hash_jobs_both_ways` | M7 3 (small; `..._1_gib` is the full size), M4 5, M10 3 and 4 through the API |
//! | `send_a_folder_of_20000_files_with_long_paths_and_check_it` | the owner's 0.2.0 folder test (`test:full`) |
//! | `cancel_from_either_side_while_sending_and_running` | M7 4 |
//! | `worker_killed_mid_run_then_restarted`, `requester_away_then_retention` | M7 5 |
//! | `restart_on_a_busy_pc_keeps_keys_and_pairings` | M2 4 and robustness 7 with a busy key store |
//! | `restart_after_the_key_store_dropped_writes_keeps_keys_and_pairings` | M2 4 with a key store that drops writes |
//! | `declines_closed_unknown_premium_and_version` | M7 7 and 8 |
//! | `simulated_sleep_shows_asleep_then_ready` | M3 3 (the loopback peer's half) |
//! | `stranger_with_a_valid_proof_is_refused_and_the_list_is_unchanged` | M5 3 (the connection half) |
//! | `connection_stats_after_20_attempts_with_5_failures` | M2 7 |
//! | `three_agents_*` | M2 2 (fast timings in the quick run; real timings in `test:full`) |
//!
//! Nothing here leaves this PC: introductions are off, the agents bind 127.0.0.1, and
//! local discovery is off. Every folder is temporary under `.evani/tmp/link-agent/`,
//! and every key-store entry an agent made is removed afterwards.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use link_agent::{AgentDirs, product::forget_secrets, stop};
use link_api::{
    Client, DeviceId, Event, Job, JobDirection, JobParam, JobState, JoinRequest, LinkState, NewJob,
    OpenRequest, PairingState, ParamValue, PathKind, Peer, SettingsPatch,
};

const AGENT: &str = env!("CARGO_BIN_EXE_evani-link-agent");
/// How long an agent may take to answer after it starts. Alone it takes a few
/// seconds; 40 s was too short when the whole workspace's tests ran 8 files at a
/// time next to other builds on this shared PC (three restarts timed out, then all
/// passed alone in 49 s); 90 s was too short next to a CPU-heavy build, when
/// reading the free disk and graphics card took a minute once. A start limit, not
/// a product timing.
const START_LIMIT: Duration = Duration::from_secs(180);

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

/// The job helper must sit next to the agent (the installer puts it there).
fn require_jobhost() {
    let p = Path::new(AGENT).with_file_name(format!(
        "evani-link-jobhost{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        p.is_file(),
        "{} is missing: run the tests with `cargo test --workspace` (it builds link-jobs' \
         evani-link-jobhost next to the agent)",
        p.display()
    );
}

/// A settings folder; its key-store entries are removed when it goes.
struct Folder {
    dir: tempfile::TempDir,
    ephemeral_keys: bool,
}

impl Folder {
    fn new(tag: &str) -> Self {
        // Keep Unix socket paths under macOS's limit even in a long CI checkout.
        #[cfg(target_os = "macos")]
        let parent = PathBuf::from("/tmp");
        #[cfg(not(target_os = "macos"))]
        let parent = tmp_root();
        Folder {
            dir: tempfile::Builder::new()
                .prefix(&format!("{tag}-"))
                .tempdir_in(parent)
                .unwrap(),
            ephemeral_keys: false,
        }
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // A failed test keeps the agent's logs for the cause (the folder itself goes);
        // EVANI_LINK_TEST_KEEP_LOGS keeps them after a pass too (slow-run checks).
        if std::thread::panicking() || std::env::var_os("EVANI_LINK_TEST_KEEP_LOGS").is_some() {
            let logs = self.dir.path().join("logs");
            let name = self.dir.path().file_name().unwrap_or_default().to_owned();
            let keep = tmp_root().join("failed-logs").join(name);
            if let Ok(entries) = std::fs::read_dir(&logs) {
                let _ = std::fs::create_dir_all(&keep);
                for e in entries.flatten() {
                    let _ = std::fs::copy(e.path(), keep.join(e.file_name()));
                }
                eprintln!("agent logs kept in {}", keep.display());
            }
        }
        if !self.ephemeral_keys {
            let _ = forget_secrets(self.dir.path());
        }
    }
}

// These desktop tests create disposable agents. On a Mac build them only
// with in-memory keys, even when someone manually runs every ignored test.
#[cfg(any(not(target_os = "macos"), feature = "isolated-desktop-test"))]
#[path = "codex/desktop.rs"]
mod codex_desktop;

/// One running agent.
struct Agent {
    name: String,
    dir: PathBuf,
    child: Option<Child>,
    c: Client,
}

impl Agent {
    async fn start(name: &str, f: &Folder, env: &[(&str, &str)]) -> Agent {
        Self::start_with(name, f.path(), env, &[], true).await
    }

    async fn start_with(
        name: &str,
        dir: &Path,
        env: &[(&str, &str)],
        args: &[&str],
        fast: bool,
    ) -> Agent {
        let mut cmd = Command::new(AGENT);
        cmd.arg("--config-dir")
            .arg(dir)
            .args(args)
            .env("EVANI_LINK_TEST_BIND", "127.0.0.1:0")
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .env("EVANI_LINK_DEVICE_NAME", name)
            .env_remove("EVANI_LINK_TEST_EPHEMERAL_KEYS")
            .env_remove("EVANI_LINK_TEST_FAST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if fast {
            cmd.env("EVANI_LINK_TEST_FAST", "1");
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        #[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
        if env.contains(&("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1")) {
            cmd.env("EVANI_LINK_MAC_SETUP", "1")
                .stdout(std::fs::File::create(dir.join("startup-steps")).unwrap());
        }
        let child = cmd.spawn().expect("start the agent");
        let c = Client::new(dir.to_path_buf())
            .unwrap()
            .with_timeout(Duration::from_secs(20));
        let a = Agent {
            name: name.into(),
            dir: dir.to_path_buf(),
            child: Some(child),
            c,
        };
        wait_until!(
            START_LIMIT,
            format!("{name} answers"),
            a.c.status().await.is_ok()
        );
        #[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
        if env.contains(&("EVANI_LINK_TEST_EPHEMERAL_KEYS", "1")) {
            assert_eq!(std::fs::read(dir.join("startup-steps")).unwrap(), b"123");
        }
        a
    }

    /// Ends the process at once, as a crash would.
    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// A clean stop (Goodbye `quitting`).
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

    async fn id(&self) -> DeviceId {
        self.c.status().await.unwrap().device.id
    }

    async fn peer(&self, id: &DeviceId) -> Option<Peer> {
        self.c.peers().await.ok()?.into_iter().find(|p| &p.id == id)
    }

    async fn link(&self, id: &DeviceId) -> Option<LinkState> {
        self.peer(id).await.map(|p| p.link)
    }

    async fn job(&self, id: &link_api::JobId) -> Option<Job> {
        self.c.job(id).await.ok()
    }

    /// The job folders on this computer whose name is the job's ID.
    fn job_folders(&self, job: &link_api::JobId) -> Vec<PathBuf> {
        fn walk(dir: &Path, name: &str, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if e.file_name().to_string_lossy() == name {
                        out.push(p.clone());
                    }
                    walk(&p, name, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.dir.join("jobs"), job.as_str(), &mut out);
        out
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

/// Pairs two agents through the API, both answering Yes to "Pair with ...?".
async fn pair(a: &Agent, b: &Agent) {
    let offer = a.c.pairing_offer().await.unwrap();
    assert_eq!(offer.state, PairingState::WaitingForOther);
    let code = offer.code.clone().expect("a code");
    let join =
        b.c.pairing_join(&JoinRequest {
            code,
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
    let qa = a.c.pairing(&offer.id).await.unwrap();
    assert_eq!(
        qa.question.as_deref(),
        Some(&*format!("Pair with {}?", b.name))
    );
    assert!(!qa.peer.as_ref().unwrap().fingerprint.is_empty());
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

async fn open(a: &Agent) {
    let s =
        a.c.set_open(&OpenRequest {
            open: true,
            conditions: None,
        })
        .await
        .unwrap();
    assert!(s.open);
}

fn param(name: &str, v: ParamValue) -> JobParam {
    JobParam {
        name: name.into(),
        value: v,
    }
}

fn sleep_job(on: &DeviceId, secs: i64) -> NewJob {
    NewJob {
        job_type: "selftest.sleep".into(),
        title: Some(format!("Sleep {secs} s")),
        params: vec![param("secs", ParamValue::Int(secs))],
        inputs: vec![],
        run_on: Some(on.clone()),
        direct_only: false,
        time_limit_secs: None,
        expected_secs: None,
        expected_result_bytes: None,
    }
}

/// Writes `size` bytes of varied data and returns the folder and the BLAKE3 hex.
fn make_input(dir: &Path, size: u64) -> (PathBuf, String) {
    use std::io::Write;
    let folder = dir.join("input");
    std::fs::create_dir_all(&folder).unwrap();
    let mut f = std::io::BufWriter::new(std::fs::File::create(folder.join("data.bin")).unwrap());
    let mut xof = blake3::Hasher::new()
        .update(b"evani-link test data")
        .finalize_xof();
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        xof.fill(&mut buf[..n]);
        f.write_all(&buf[..n]).unwrap();
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    f.flush().unwrap();
    (folder, hasher.finalize().to_hex().to_string())
}

fn hash_job(on: &DeviceId, input: &Path) -> NewJob {
    NewJob {
        job_type: "selftest.hash".into(),
        title: Some("Hash the test data".into()),
        params: vec![param("file", ParamValue::InputPath("data.bin".into()))],
        inputs: vec![input.display().to_string()],
        run_on: Some(on.clone()),
        direct_only: false,
        time_limit_secs: None,
        expected_secs: None,
        expected_result_bytes: None,
    }
}

async fn wait_job_end(a: &Agent, id: &link_api::JobId, limit: Duration) -> Job {
    let started = Instant::now();
    loop {
        let last = a.job(id).await;
        if let Some(j) = &last
            && j.state.is_end()
        {
            return j.clone();
        }
        assert!(
            started.elapsed() < limit,
            "timed out after {limit:?}: job {id} doesn't end on {}; last seen: {}",
            a.name,
            last.map(|j| j.to_string())
                .unwrap_or_else(|| "not listed".into())
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn hash_jobs_both_ways(size: u64) {
    require_jobhost();
    let (fa, fb) = (Folder::new("hash-a"), Folder::new("hash-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // Both see the other as "Direct, this computer" (M10 check 3's words).
    let pa = a.peer(&ib).await.unwrap();
    assert_eq!(pa.path.kind, PathKind::DirectThisComputer, "{pa}");
    assert_eq!(pa.path.text, "Direct, this computer");
    assert_eq!(
        b.peer(&ia).await.unwrap().path.kind,
        PathKind::DirectThisComputer
    );

    // M10 check 4 / M4 check 5: "Open to jobs" turned on (as the CLI does) shows in
    // this computer's events within 1 s, and as a link-state change on the other.
    let mut ev_b = b.c.events().await.unwrap();
    let mut ev_a = a.c.events().await.unwrap();
    let t0 = Instant::now();
    open(&b).await;
    let local = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(Ok(e)) = ev_b.next().await {
            if let Event::Open { open } = e
                && open.open
            {
                return t0.elapsed();
            }
        }
        Duration::MAX
    })
    .await
    .expect("the Open event arrives within 1 s");
    let remote = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(Ok(e)) = ev_a.next().await {
            if let Event::LinkState { peer } = e
                && peer.id == ib
                && peer.open.open
            {
                return t0.elapsed();
            }
        }
        Duration::MAX
    })
    .await
    .expect("the other computer's link-state event arrives within 1 s");
    println!("open event here after {local:?}, on the other computer after {remote:?}");
    open(&a).await;

    // M7 check 3: selftest.hash both ways at once; each returns the right digest.
    let dir = Folder::new("hash-input");
    let (input, digest) = make_input(dir.path(), size);
    let started = Instant::now();
    let (job_ab, job_ba) = (hash_job(&ib, &input), hash_job(&ia, &input));
    let (ja, jb) = tokio::join!(a.c.send_job(&job_ab), b.c.send_job(&job_ba));
    let (ja, jb) = (ja.unwrap(), jb.unwrap());
    let limit = Duration::from_secs(120 + size / (5 << 20));
    let (da, db) = tokio::join!(
        wait_job_end(&a, &ja.id, limit),
        wait_job_end(&b, &jb.id, limit)
    );
    println!(
        "{} MiB hashed both ways in {:.1} s",
        size >> 20,
        started.elapsed().as_secs_f64()
    );
    for (who, j) in [("Desk -> Omen", &da), ("Omen -> Desk", &db)] {
        assert_eq!(j.state, JobState::Done, "{who}: {j}");
        let folder = PathBuf::from(j.result_folder.as_deref().expect("a result folder"));
        let text = std::fs::read_to_string(folder.join("hashes.txt"))
            .unwrap_or_else(|e| panic!("{who}: no hashes.txt in {}: {e}", folder.display()));
        assert!(
            text.lines()
                .any(|l| l.starts_with(&digest) && l.ends_with("data.bin")),
            "{who}: expected {digest} in {text}"
        );
    }
    // The worker side lists the job it ran, done.
    let worked = b.c.jobs().await.unwrap().running_for_others;
    assert!(
        worked
            .iter()
            .any(|j| j.id == ja.id && j.state == JobState::Done)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_link_events_and_hash_jobs_both_ways() {
    hash_jobs_both_ways(32 << 20).await;
}

/// The owner's 0.2.0 test: "Send a folder and check it arrived" (the tray's job:
/// `selftest.hash`, no parameters, the folder as the input) on a folder of 20,000
/// small files in deep folders, millions of characters of paths in all. 0.2.0 refused to start it ("The job's
/// argument list is longer than Windows allows"); now it runs and every file comes
/// back with the right digest.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: writes 20,000 files (about 4 minutes here); runs in npm run test:full"]
async fn send_a_folder_of_20000_files_with_long_paths_and_check_it() {
    const N: usize = 20_000;
    require_jobhost();
    let (fa, fb) = (Folder::new("many-a"), Folder::new("many-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_, ib) = both_ready(&a, &b).await;
    open(&b).await;

    let dir = Folder::new("many-input");
    let input = dir.path().join("release");
    // Deep and long, but each full path on the worker stays under Windows' 260
    // characters: with long paths off in Windows the worker refuses longer ones on
    // purpose (link-transfer's names check, with a plain fix in its message).
    // `link-jobs`' exec_many_files runs the job itself on paths over 260.
    let long = "folder-for-path-test";
    let mut want = std::collections::HashMap::with_capacity(N);
    let made = Instant::now();
    for i in 0..N {
        let rel = format!(
            "{long}-{}/{long}-{}/{long}-{}/level {}/file {i:06}.txt",
            i / 1000,
            (i / 100) % 10,
            (i / 10) % 10,
            i % 3
        );
        let p = input.join(&rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let body = format!("file {i}\n");
        std::fs::write(&p, &body).unwrap();
        want.insert(rel, blake3::hash(body.as_bytes()).to_hex().to_string());
    }
    let chars: usize = want
        .keys()
        .map(|k| input.join(k).as_os_str().len() + 3)
        .sum();
    assert!(chars > 32_767 * 10, "{chars} characters of paths");
    println!(
        "{N} files ({chars} characters of paths) written in {:.1} s",
        made.elapsed().as_secs_f64()
    );

    let started = Instant::now();
    let job = NewJob {
        job_type: "selftest.hash".into(),
        title: Some("Test job: send a folder and check it".into()),
        params: vec![],
        inputs: vec![input.display().to_string()],
        run_on: Some(ib.clone()),
        direct_only: false,
        time_limit_secs: None,
        expected_secs: None,
        expected_result_bytes: None,
    };
    let j = a.c.send_job(&job).await.unwrap();
    let done = wait_job_end(&a, &j.id, Duration::from_secs(900)).await;
    println!(
        "{N} files sent and checked in {:.1} s",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(done.state, JobState::Done, "{done}");
    let folder = PathBuf::from(done.result_folder.as_deref().expect("a result folder"));
    let text = std::fs::read_to_string(folder.join("hashes.txt")).unwrap();
    let got: std::collections::HashMap<String, String> = text
        .lines()
        .map(|l| {
            // The worker may keep the folder's own name in front of each path.
            let name = &l[66..];
            let name = name.strip_prefix("release/").unwrap_or(name);
            (name.to_string(), l[..64].to_string())
        })
        .collect();
    assert_eq!(got.len(), N, "every file is listed once");
    assert!(got == want, "every file arrived with the right content");
}

/// M7 check 3 at the plan's size (1 GB each way). `npm run test:full` runs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: 1 GiB each way; runs in npm run test:full"]
async fn pair_link_events_and_hash_jobs_both_ways_1_gib() {
    hash_jobs_both_ways(1 << 30).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_from_either_side_while_sending_and_running() {
    require_jobhost();
    let (fa, fb) = (Folder::new("cancel-a"), Folder::new("cancel-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;
    open(&b).await;

    // Running: cancel from the requester, then from the worker.
    for by_worker in [false, true] {
        let j = a.c.send_job(&sleep_job(&ib, 120)).await.unwrap();
        wait_until!(
            Duration::from_secs(60),
            "the sleep job runs",
            a.job(&j.id)
                .await
                .is_some_and(|x| x.state == JobState::Running)
        );
        let who = if by_worker {
            b.c.cancel_job(&j.id).await.unwrap();
            "worker"
        } else {
            a.c.cancel_job(&j.id).await.unwrap();
            "requester"
        };
        for side in [&a, &b] {
            let end = wait_job_end(side, &j.id, Duration::from_secs(30)).await;
            assert_eq!(end.state, JobState::Cancelled, "{}: {end}", side.name);
            assert_eq!(
                end.cancelled.as_ref().unwrap().by,
                who,
                "{}: {end}",
                side.name
            );
        }
        wait_until!(
            Duration::from_secs(20),
            "both job folders are gone",
            a.job_folders(&j.id).is_empty() && b.job_folders(&j.id).is_empty()
        );
    }

    // Sending: a slow transfer (speed limit) cancelled from either side.
    a.c.update_settings(&SettingsPatch {
        speed_limit_bytes_per_sec: Some(2 << 20),
        ..Default::default()
    })
    .await
    .unwrap();
    let dir = Folder::new("cancel-input");
    let (input, _) = make_input(dir.path(), 64 << 20);
    for by_worker in [false, true] {
        let j = a.c.send_job(&hash_job(&ib, &input)).await.unwrap();
        wait_until!(
            Duration::from_secs(60),
            "the inputs are being sent",
            a.job(&j.id)
                .await
                .is_some_and(|x| x.state == JobState::Sending)
        );
        let who = if by_worker {
            wait_until!(
                Duration::from_secs(30),
                "the worker lists the job",
                b.job(&j.id).await.is_some()
            );
            b.c.cancel_job(&j.id).await.unwrap();
            "worker"
        } else {
            a.c.cancel_job(&j.id).await.unwrap();
            "requester"
        };
        for side in [&a, &b] {
            let end = wait_job_end(side, &j.id, Duration::from_secs(30)).await;
            assert_eq!(end.state, JobState::Cancelled, "{}: {end}", side.name);
            assert_eq!(
                end.cancelled.as_ref().unwrap().by,
                who,
                "{}: {end}",
                side.name
            );
        }
        wait_until!(
            Duration::from_secs(20),
            "both job folders are gone after a cancel while sending",
            a.job_folders(&j.id).is_empty() && b.job_folders(&j.id).is_empty()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_killed_mid_run_then_restarted() {
    require_jobhost();
    let (fa, fb) = (Folder::new("resume-a"), Folder::new("resume-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;
    open(&b).await;

    // 1. The worker's agent is killed mid-run and restarted: the journals are
    //    compared and the job ends as its type defines (resumed and done, or failed).
    let j = a.c.send_job(&sleep_job(&ib, 6)).await.unwrap();
    wait_until!(
        Duration::from_secs(60),
        "the job runs",
        b.job(&j.id)
            .await
            .is_some_and(|x| x.state == JobState::Running)
    );
    b.kill();
    b = Agent::start("Omen", &fb, &[]).await;
    let end_a = wait_job_end(&a, &j.id, Duration::from_secs(90)).await;
    let end_b = wait_job_end(&b, &j.id, Duration::from_secs(30)).await;
    println!("after the worker restarted: requester {end_a}; worker {end_b}");
    assert!(
        matches!(end_a.state, JobState::Done | JobState::Failed),
        "{end_a}"
    );
    assert_eq!(end_a.state, end_b.state, "both sides agree");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requester_away_then_retention() {
    require_jobhost();
    let (fa, fb) = (Folder::new("away-a"), Folder::new("away-b"));
    let mut a = Agent::start("Desk", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;
    open(&b).await;

    // 2. The requester is away when the job finishes: the result waits on the worker
    //    and is collected after the requester comes back.
    let j = a.c.send_job(&sleep_job(&ib, 3)).await.unwrap();
    wait_until!(
        Duration::from_secs(60),
        "the job runs",
        b.job(&j.id)
            .await
            .is_some_and(|x| x.state == JobState::Running)
    );
    a.stop().await;
    wait_until!(
        Duration::from_secs(30),
        "the worker holds the finished result",
        b.job(&j.id)
            .await
            .is_some_and(|x| matches!(x.state, JobState::Returning | JobState::Paused))
    );
    println!(
        "worker while the requester is away: {}",
        b.job(&j.id).await.unwrap()
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    a = Agent::start("Desk", &fa, &[]).await;
    let done = wait_job_end(&a, &j.id, Duration::from_secs(60)).await;
    assert_eq!(
        done.state,
        JobState::Done,
        "collected after reconnect: {done}"
    );
    assert!(done.result_folder.is_some());

    // 3. Retention 5 s: an uncollected result is deleted and the deletion recorded.
    b.stop().await;
    b = Agent::start("Omen", &fb, &[("EVANI_LINK_TEST_RETENTION_SECS", "5")]).await;
    both_ready(&a, &b).await;
    let j = a.c.send_job(&sleep_job(&ib, 2)).await.unwrap();
    wait_until!(
        Duration::from_secs(60),
        "the job runs",
        b.job(&j.id)
            .await
            .is_some_and(|x| x.state == JobState::Running)
    );
    a.stop().await;
    let gone = wait_job_end(&b, &j.id, Duration::from_secs(60)).await;
    assert_eq!(gone.state, JobState::Failed, "{gone}");
    let why = gone.failed.as_ref().unwrap().message.clone();
    assert!(why.contains("never collected"), "{why}");
    wait_until!(
        Duration::from_secs(20),
        "the worker's job folder is deleted",
        b.job_folders(&j.id).is_empty()
    );
    // The agent's log has the deletion too.
    let logs = std::fs::read_dir(fb.path().join("logs"))
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .collect::<String>();
    assert!(
        logs.contains("uncollected result removed after the retention period"),
        "the deletion is logged"
    );
}

/// A restart while the PC is very busy. In the 0.6.5 clipboard runs, under load, a
/// restarted agent found its key-store secrets missing for a moment: one came back
/// with a new device key (its partner then refused it as unknown), the other called
/// its own paired list "changed outside Evani.Link" and came up with no pairings.
/// The key store here hides each secret for its first reads, as Credential Manager
/// did: both computers keep their keys and their pairing, and link again. A list that
/// really was edited is still refused, and left as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_on_a_busy_pc_keeps_keys_and_pairings() {
    let (fa, fb) = (Folder::new("busy-a"), Folder::new("busy-b"));
    let mut a = Agent::start("Desk", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    let list = |f: &Folder| std::fs::read(f.path().join(link_trust::paired::PAIRED_FILE)).unwrap();
    let (list_a, list_b) = (list(&fa), list(&fb));

    // One at a time, as in `requester_away_then_retention`: the one still running
    // is where the other finds it again (each start binds a new loopback port, and
    // there is no discovery here).
    let busy = [("EVANI_LINK_TEST_KEYSTORE_MISSES", "3")];
    for desk in [true, false] {
        let (x, id) = if desk { (&mut a, &ia) } else { (&mut b, &ib) };
        let (name, folder) = (x.name.clone(), if desk { &fa } else { &fb });
        x.stop().await;
        *x = Agent::start(&name, folder, &busy).await;
        assert_eq!(&x.id().await, id, "{name} kept its device key");
        let s = x.c.status().await.unwrap();
        assert_eq!(s.pairings_refused, None, "{name}: the list is trusted");
        assert_eq!(s.peers_total, 1, "{name}: still paired");
        both_ready(&a, &b).await;
    }
    assert_eq!(list(&fa), list_a, "Desk's list is as it was");
    assert_eq!(list(&fb), list_b, "Omen's list is as it was");

    // A list edited outside Evani.Link is still refused on a busy PC, and kept.
    a.stop().await;
    let path = fa.path().join(link_trust::paired::PAIRED_FILE);
    let text = String::from_utf8(list_a).unwrap();
    let forged_key = iroh::SecretKey::from_bytes(blake3::hash(b"forged").as_bytes())
        .public()
        .to_string();
    let forged = text.replace(ib.as_str(), &forged_key);
    assert_ne!(forged, text, "the list names Omen's key");
    std::fs::write(&path, &forged).unwrap();
    a = Agent::start("Desk", &fa, &busy).await;
    let s = a.c.status().await.unwrap();
    let why = s.pairings_refused.expect("an edited list is refused");
    assert!(why.contains("changed outside Evani.Link"), "{why}");
    assert_eq!(s.peers_total, 0, "nobody is trusted");
    assert_eq!(a.id().await, ia, "Desk still has its own key");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        forged.as_bytes(),
        "kept as it is"
    );
}

/// The cause of the 0.6.5 runs' lost keys: with several programs writing to it at
/// once, Credential Manager said "done" to a new key or seal key and then dropped
/// it (`link_trust::keystore::Settle` says what was seen), so the restarted computer
/// had no key, or its list looked changed, and nothing linked. Here the key store
/// drops the first write of every secret: each is written again until it stays.
/// And a key and seal key the store loses while the agent runs are put back (the
/// same ones) before it stops. Both computers restart with their keys and pairing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_after_the_key_store_dropped_writes_keeps_keys_and_pairings() {
    let (fa, fb) = (Folder::new("drops-a"), Folder::new("drops-b"));
    let drops = [("EVANI_LINK_TEST_KEYSTORE_DROPS", "1")];
    let mut a = Agent::start("Desk", &fa, &drops).await;
    let mut b = Agent::start("Omen", &fb, &drops).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // Omen's key store loses its key and seal key while it runs (this test's own
    // entries, in Omen's folder's scope): Omen puts them back. That they are the
    // same ones shows at its restart below (its key, and its list still trusted).
    use link_trust::{identity::DEVICE_KEY, keystore::SecretStore as _, paired::SEAL_KEY};
    let omen_store = link_trust::keystore::OsStore::for_config_dir(fb.path());
    omen_store.delete(DEVICE_KEY).unwrap();
    omen_store.delete(SEAL_KEY).unwrap();
    wait_until!(
        Duration::from_secs(60),
        "Omen puts back its key and seal key",
        omen_store.get(DEVICE_KEY).is_ok_and(|v| v.is_some())
            && omen_store.get(SEAL_KEY).is_ok_and(|v| v.is_some())
    );

    for desk in [true, false] {
        let (x, id) = if desk { (&mut a, &ia) } else { (&mut b, &ib) };
        let (name, folder) = (x.name.clone(), if desk { &fa } else { &fb });
        x.stop().await;
        *x = Agent::start(&name, folder, &[]).await;
        assert_eq!(&x.id().await, id, "{name} kept its device key");
        let s = x.c.status().await.unwrap();
        assert_eq!(s.pairings_refused, None, "{name}: the list is trusted");
        assert_eq!(s.peers_total, 1, "{name}: still paired");
        both_ready(&a, &b).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declines_closed_unknown_premium_and_version() {
    let (fa, fb) = (Folder::new("decline-a"), Folder::new("decline-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;

    // Closed to jobs: not_open.
    let j = a.c.send_job(&sleep_job(&ib, 1)).await.unwrap();
    let end = wait_job_end(&a, &j.id, Duration::from_secs(40)).await;
    assert_eq!(end.state, JobState::Declined, "{end}");
    assert_eq!(end.declined.as_ref().unwrap().code, "not_open", "{end}");

    // A type the worker doesn't have (missing_capability): the sender sees it in the
    // worker's capability report and refuses before offering, in plain words. (The
    // worker's own decline with missing_capability is link-jobs' check table.)
    open(&b).await;
    let err =
        a.c.send_job(&NewJob {
            job_type: "test.no-such-type".into(),
            title: None,
            params: vec![],
            inputs: vec![],
            run_on: Some(ib.clone()),
            direct_only: false,
            time_limit_secs: None,
            expected_secs: None,
            expected_result_bytes: None,
        })
        .await
        .unwrap_err();
    println!("Unknown type: {err}");
    assert!(
        err.to_string().contains("can't run this kind of job"),
        "{err}"
    );

    // Premium forced off on the worker: the link stops at "Premium needed" and no job
    // can be offered (the worker would decline it with not_entitled).
    b.stop().await;
    b = Agent::start("Omen", &fb, &[("EVANI_LINK_TEST_NO_PREMIUM", "1")]).await;
    let ia = a.id().await;
    wait_until!(
        Duration::from_secs(40),
        "the computer without Premium shows Premium is needed",
        b.link(&ia).await == Some(LinkState::PremiumNeeded)
    );
    wait_until!(
        Duration::from_secs(40),
        "the other computer shows Premium is needed too",
        a.link(&ib).await == Some(LinkState::PremiumNeeded)
    );
    let err = a.c.send_job(&sleep_job(&ib, 1)).await.unwrap_err();
    println!("Premium off, sending to it: {err}");
    assert!(err.to_string().contains("Premium"), "{err}");
    let err = b.c.send_job(&sleep_job(&ia, 1)).await.unwrap_err();
    println!("Premium off, sending from it: {err}");
    assert!(err.to_string().contains("Premium"), "{err}");
    let st = b.c.status().await.unwrap();
    assert!(!st.premium.state.allows_jobs(), "{:?}", st.premium);
    let refused =
        b.c.set_open(&OpenRequest {
            open: true,
            conditions: None,
        })
        .await;
    assert!(refused.is_err(), "open to jobs needs Premium");

    // A different version on the worker: "update needed", jobs wait.
    b.stop().await;
    b = Agent::start("Omen", &fb, &[("EVANI_LINK_TEST_VERSION", "0.2.99")]).await;
    wait_until!(
        Duration::from_secs(40),
        "the link says an update is needed",
        a.link(&ib).await == Some(LinkState::UpdateNeeded)
    );
    let err = a.c.send_job(&sleep_job(&ib, 1)).await.unwrap_err();
    println!("Version differs: {err}");
    assert!(err.to_string().contains("different version"), "{err}");
    drop(b);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simulated_sleep_shows_asleep_then_ready() {
    let (fa, fb) = (Folder::new("sleep-a"), Folder::new("sleep-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    let (_ia, ib) = both_ready(&a, &b).await;
    b.stop().await;
    // B comes back, links, then runs the real sleep and wake code paths once the
    // test says so (both sides ready), asleep for 5 s. This PC never sleeps.
    let go = fb.path().join("simulate-now");
    let _ = std::fs::remove_file(&go);
    let go_env = go.to_string_lossy().to_string();
    b = Agent::start_with(
        "Omen",
        fb.path(),
        &[("EVANI_LINK_TEST_SIMULATE_WHEN_FILE", go_env.as_str())],
        &["--simulate-sleep", "5"],
        true,
    )
    .await;
    let ia = a.id().await;
    wait_until!(
        Duration::from_secs(30),
        "Omen is linked again before its sleep, on both sides",
        a.link(&ib).await == Some(LinkState::Ready) && b.link(&ia).await == Some(LinkState::Ready)
    );
    // Let a duplicate connection from the simultaneous redial settle first.
    tokio::time::sleep(Duration::from_millis(500)).await;
    wait_until!(
        Duration::from_secs(20),
        "still ready on both sides",
        a.link(&ib).await == Some(LinkState::Ready) && b.link(&ia).await == Some(LinkState::Ready)
    );
    std::fs::write(&go, b"go").unwrap();
    wait_until!(
        Duration::from_secs(20),
        "Desk shows Omen asleep (not failed)",
        a.link(&ib).await == Some(LinkState::Asleep)
    );
    let p = a.peer(&ib).await.unwrap();
    assert_eq!(p.path.kind, PathKind::AsleepOffline, "{p}");
    let t = wait_until!(
        Duration::from_secs(40),
        "ready again after the simulated wake",
        a.link(&ib).await == Some(LinkState::Ready)
    );
    println!("ready again {t:?} after it showed asleep (the sleep itself lasts 5 s)");
    assert!(
        t < Duration::from_secs(5 + 30),
        "within 30 s after the wake"
    );
    drop(b);
}

/// A product node in this test process with a valid preview proof and claim.
async fn stranger_node(dir: &Path, secret: &iroh::SecretKey) -> link_core::node::Node {
    use link_core::{intro::Introductions, node::NodeConfig, premium::AccountChecks};
    use link_entitlement::{
        PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now,
    };
    let mut cfg = NodeConfig::new(dir.to_path_buf(), "Stranger");
    cfg.bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.portmap = false;
    cfg.introductions = Introductions::Off;
    cfg.timing = link_agent::product::fast_timing();
    let now = unix_now();
    let claim = preview_premium_claim(now).unwrap();
    let ent = Arc::new(AccountChecks::new(
        PREVIEW_ACCOUNT,
        Arc::new(RwLock::new(Some(claim.clone()))),
    ));
    let n = link_core::node::Node::start(cfg, secret.clone(), &[], ent)
        .await
        .unwrap();
    let proof = preview_account_proof(*secret.public().as_bytes(), now).unwrap();
    n.update_local(|l| {
        l.account_proof = Some(proof);
        l.premium_claim = Some(claim);
    });
    n
}

/// The agent's own address, read from a pairing ticket (then the offer is cancelled).
async fn agent_addr(a: &Agent) -> SocketAddr {
    let offer = a.c.pairing_offer().await.unwrap();
    let t = link_core::ticket::decode(offer.ticket.as_deref().unwrap()).unwrap();
    a.c.pairing_cancel(&offer.id).await.unwrap();
    *t.ip_addrs().next().unwrap()
}

fn device(key: &iroh::EndpointId, name: &str) -> link_trust::paired::PairedDevice {
    link_trust::paired::PairedDevice {
        key: key.to_string(),
        name: name.into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        paired_at: 0,
        account: Some(link_entitlement::PREVIEW_ACCOUNT.into()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stranger_with_a_valid_proof_is_refused_and_the_list_is_unchanged() {
    let (fa, fb) = (Folder::new("stranger-a"), Folder::new("stranger-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    both_ready(&a, &b).await;
    let list = fa.path().join(link_trust::paired::PAIRED_FILE);
    let before = std::fs::read(&list).unwrap();
    let peers_before = a.c.peers().await.unwrap().len();

    // A stranger with a valid account proof and Premium claim (anyone can make a
    // preview one) that has Desk pinned on its side dials Desk.
    let sdir = Folder::new("stranger-s");
    let secret = iroh::SecretKey::from_bytes(blake3::hash(b"stranger").as_bytes());
    let s = stranger_node(sdir.path(), &secret).await;
    let a_key: iroh::EndpointId = a.id().await.as_str().parse().unwrap();
    s.remembered()
        .remember(&a_key.to_string(), agent_addr(&a).await);
    s.add_peer(&device(&a_key, "Desk"));
    let log = link_core::connlog::ConnLog::new(sdir.path());
    let rec = wait_until!(
        Duration::from_secs(20),
        "the stranger's attempt ends",
        !log.read_all().is_empty()
    );
    let _ = rec;
    let r = log.read_all().remove(0);
    println!("stranger: {:?} {:?}", r.outcome, r.reason);
    assert_ne!(
        s.peer(&a_key).map(|p| p.state),
        Some(link_core::handshake::LinkState::Ready)
    );
    s.shutdown().await;

    assert_eq!(
        std::fs::read(&list).unwrap(),
        before,
        "the paired list file is byte-identical"
    );
    assert_eq!(a.c.peers().await.unwrap().len(), peers_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connection_stats_after_20_attempts_with_5_failures() {
    use link_core::{connlog::ConnLog, node::Timing};
    // The scripted run: 20 attempts by this computer ("Desk"), each its own session
    // start, 15 to a computer that is there and 5 to one that is not.
    let desk = Folder::new("stats-desk");
    let desk_key = iroh::SecretKey::from_bytes(blake3::hash(b"stats-desk").as_bytes());
    let omen_key = iroh::SecretKey::from_bytes(blake3::hash(b"stats-omen").as_bytes());
    let one_try = Timing {
        connect_timeout: Duration::from_secs(2),
        retry: link_core::retry::RetryPlan::every(Duration::from_secs(600)),
        ..link_agent::product::fast_timing()
    };
    let log = ConnLog::new(desk.path());
    for i in 0..20 {
        let fail = i % 4 == 3;
        let odir = Folder::new("stats-omen");
        let omen = stranger_node(odir.path(), &omen_key).await;
        omen.add_peer(&device(&desk_key.public(), "Desk"));
        let omen_addr = agent_addr_of(&omen).await;
        let target = if fail {
            // Nothing listens here: the port of a socket that was just closed.
            let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let a = s.local_addr().unwrap();
            drop(s);
            a
        } else {
            omen_addr
        };
        let d = {
            use link_core::{intro::Introductions, node::NodeConfig};
            let mut cfg = NodeConfig::new(desk.path().to_path_buf(), "Desk");
            cfg.bind = Some("127.0.0.1:0".parse().unwrap());
            cfg.portmap = false;
            cfg.introductions = Introductions::Off;
            cfg.timing = one_try.clone();
            let ent = Arc::new(link_core::premium::AccountChecks::new(
                link_entitlement::PREVIEW_ACCOUNT,
                Arc::new(RwLock::new(Some(
                    link_entitlement::preview_premium_claim(link_entitlement::unix_now()).unwrap(),
                ))),
            ));
            let n = link_core::node::Node::start(cfg, desk_key.clone(), &[], ent)
                .await
                .unwrap();
            let now = link_entitlement::unix_now();
            let proof = link_entitlement::preview_account_proof(*desk_key.public().as_bytes(), now)
                .unwrap();
            let claim = link_entitlement::preview_premium_claim(now).unwrap();
            n.update_local(|l| {
                l.account_proof = Some(proof);
                l.premium_claim = Some(claim);
            });
            n
        };
        d.remembered().forget(&omen_key.public().to_string());
        d.remembered()
            .remember(&omen_key.public().to_string(), target);
        d.add_peer(&device(&omen_key.public(), "Omen"));
        wait_until!(
            Duration::from_secs(20),
            format!("attempt {} is logged", i + 1),
            log.read_all().len() > i
        );
        d.shutdown().await;
        omen.shutdown().await;
    }
    let records = log.read_all();
    assert_eq!(records.len(), 20, "{records:?}");

    // `evani-link stats connections` reads this through the agent's API.
    let a = Agent::start("Desk", &desk, &[]).await;
    let s = a.c.connection_stats().await.unwrap();
    println!("{}", s.text);
    assert_eq!(s.attempts, 20);
    assert_eq!(s.direct_this_computer, 15);
    assert_eq!(s.direct_percent, Some(75.0));
    assert_eq!(s.no_direct_reasons.get("not_reachable"), Some(&5));
    assert!(
        s.text.starts_with("20 connection attempts, 75% direct."),
        "{}",
        s.text
    );
    assert!(s.median_secs_to_direct.is_some());
}

async fn agent_addr_of(n: &link_core::node::Node) -> SocketAddr {
    *link_core::diag::link::local_addr(n.endpoint(), false, Duration::from_secs(5))
        .await
        .ip_addrs()
        .next()
        .unwrap()
}

/// M2 check 2: three agents, all paired; kill B; A and C show it "reconnecting";
/// restart B; every pair is ready again with no user action.
async fn three_agents(fast: bool, reconnecting_within: Duration, ready_within: Duration) {
    let (fa, fb, fc) = (
        Folder::new("three-a"),
        Folder::new("three-b"),
        Folder::new("three-c"),
    );
    let start = |n: &'static str, f: &Folder| {
        let dir = f.path().to_path_buf();
        async move { Agent::start_with(n, &dir, &[], &[], fast).await }
    };
    let a = start("A", &fa).await;
    let mut b = start("B", &fb).await;
    let c = start("C", &fc).await;
    pair(&a, &b).await;
    pair(&a, &c).await;
    pair(&b, &c).await;
    let (ia, ib) = both_ready(&a, &b).await;
    let (_, ic) = both_ready(&a, &c).await;
    both_ready(&b, &c).await;

    b.kill();
    let t = wait_until!(
        reconnecting_within + Duration::from_secs(1),
        "A and C show B reconnecting",
        a.link(&ib).await == Some(LinkState::Reconnecting)
            && c.link(&ib).await == Some(LinkState::Reconnecting)
    );
    println!("B shown as reconnecting after {t:?}");
    assert!(t <= reconnecting_within, "{t:?}");

    b = start("B", &fb).await;
    let t0 = Instant::now();
    wait_until!(
        ready_within,
        "every pair is ready again",
        a.link(&ib).await == Some(LinkState::Ready)
            && c.link(&ib).await == Some(LinkState::Ready)
            && b.link(&ia).await == Some(LinkState::Ready)
            && b.link(&ic).await == Some(LinkState::Ready)
    );
    println!("all pairs ready {:?} after B restarted", t0.elapsed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_agents_reconnect_after_one_is_killed_fast_timings() {
    // Fast timings: 3 s of silence means "reconnecting". The bound leaves room for
    // a busy shared PC (polling two agents' APIs); the real 15 s bound is exact.
    three_agents(true, Duration::from_secs(8), Duration::from_secs(20)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: the real 15 s and 40 s timings; runs in npm run test:full"]
async fn three_agents_reconnect_after_one_is_killed_real_timings() {
    three_agents(false, Duration::from_secs(15), Duration::from_secs(40)).await;
}

#[test]
fn job_direction_words_are_stable() {
    // A tiny guard that the API's two lists keep their names (M10 reads them).
    assert_eq!(
        serde_json::to_string(&JobDirection::RunningForOther).unwrap(),
        "\"running_for_other\""
    );
}

/// M3 check 11: the agent starts (as after a wake or a sign-in) while the network
/// is held down for about 18 s (the first four binds fail: 1 + 2 + 5 + 10 s). It
/// does not exit, it logs "Waiting for the network" with each next try, and the
/// peer is `ready` within 10 s of the network coming back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_check11_network_held_down_at_start_then_ready() {
    let (fa, fb) = (Folder::new("netdown-a"), Folder::new("netdown-b"));
    let a = Agent::start("Desk", &fa, &[]).await;
    let mut b = Agent::start("Omen", &fb, &[]).await;
    pair(&a, &b).await;
    both_ready(&a, &b).await;
    b.stop().await;
    let began = Instant::now();
    let b = Agent::start("Omen", &fb, &[("EVANI_LINK_TEST_FAIL_BINDS", "4")]).await;
    let held = began.elapsed();
    assert!(
        held >= Duration::from_secs(15),
        "the network was held down for {held:?}"
    );
    let back = Instant::now();
    both_ready(&a, &b).await;
    let ready_in = back.elapsed();
    assert!(
        ready_in <= Duration::from_secs(10),
        "ready {ready_in:?} after the network came back"
    );
    let mut log = String::new();
    for e in std::fs::read_dir(fb.path().join("logs")).unwrap().flatten() {
        if e.file_name().to_string_lossy().starts_with("agent-") {
            log.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
        }
    }
    let waits = log.matches("Waiting for the network").count();
    assert!(waits >= 4, "four waits logged, found {waits}:\n{log}");
    let starts = log.matches("Evani.Link agent started.").count();
    assert_eq!(starts, 2, "no exit and restart while waiting:\n{log}");
}

/// The CPU time a process has used so far, in milliseconds.
fn cpu_ms(pid: u32) -> u64 {
    let mut sys = sysinfo::System::new();
    let p = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[p]), true);
    sys.process(p)
        .map(|x| x.accumulated_cpu_time())
        .unwrap_or(0)
}

/// M2 check 12 (the cost of a computer that is down): three agents on loopback
/// with the real timings, all paired; one is stopped; over the next minute
/// (`EVANI_LINK_TEST_CPU_SECS`, 600 for the plan's full 10 minutes) each of the
/// other two uses under 4 % of one core while it keeps trying the stopped one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: measures for a minute (10 with EVANI_LINK_TEST_CPU_SECS=600); runs in npm run test:full"]
async fn m2_check12_a_stopped_peer_costs_under_4_percent_of_a_core() {
    let (fa, fb, fc) = (
        Folder::new("cpu-a"),
        Folder::new("cpu-b"),
        Folder::new("cpu-c"),
    );
    let a = Agent::start_with("Desk", fa.path(), &[], &[], false).await;
    let b = Agent::start_with("Omen", fb.path(), &[], &[], false).await;
    let mut c = Agent::start_with("Mac", fc.path(), &[], &[], false).await;
    pair(&a, &b).await;
    pair(&a, &c).await;
    pair(&b, &c).await;
    both_ready(&a, &b).await;
    both_ready(&a, &c).await;
    both_ready(&b, &c).await;
    c.stop().await;
    // Let both notice and settle into the schedule.
    tokio::time::sleep(Duration::from_secs(20)).await;
    let secs: u64 = std::env::var("EVANI_LINK_TEST_CPU_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let pids = [
        a.child.as_ref().unwrap().id(),
        b.child.as_ref().unwrap().id(),
    ];
    let before: Vec<u64> = pids.iter().map(|p| cpu_ms(*p)).collect();
    let t0 = Instant::now();
    tokio::time::sleep(Duration::from_secs(secs)).await;
    let wall = t0.elapsed().as_millis() as f64;
    for (i, pid) in pids.iter().enumerate() {
        let used = cpu_ms(*pid).saturating_sub(before[i]) as f64;
        let pct = used / wall * 100.0;
        eprintln!(
            "m2 check 12: {} used {used:.0} ms of CPU in {wall:.0} ms ({pct:.2} % of one core) with Mac stopped",
            ["Desk", "Omen"][i]
        );
        assert!(pct < 4.0, "{pct:.2} % of one core");
    }
}

/// 0.5.0 internet mode, on one PC: both agents count their direct link as the
/// internet (`EVANI_LINK_TEST_PATH=internet`). The link says "Direct, internet",
/// the other PC runs a job, the switch hotkeys have their defaults, a change is
/// kept after a restart, bad ones are refused, and screen sharing works over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn over_the_internet_jobs_run_screens_show_and_switch_hotkeys_are_kept() {
    use link_api::{InputPatch, InputPeerPatch, ScreenRecord, StreamQuery};
    require_jobhost();
    let env = [
        ("EVANI_LINK_TEST_PATH", "internet"),
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
    ];
    let (fa, fb) = (Folder::new("wan-a"), Folder::new("wan-b"));
    // 0.6.2: "Same network only" is the default and ignores the internet test hook,
    // so both PCs have chosen "Over the internet", as the owner would.
    let internet = serde_json::to_vec(&link_api::Settings {
        link_scope: link_api::LinkScope::Internet,
        ..Default::default()
    })
    .unwrap();
    for f in [&fa, &fb] {
        std::fs::write(f.path().join("link-settings.json"), &internet).unwrap();
    }
    let mut a = Agent::start("Desk", &fa, &env).await;
    let b = Agent::start("Laptop", &fb, &env).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    let pa = a.peer(&ib).await.unwrap();
    assert_eq!(pa.path.kind, PathKind::DirectInternet, "{pa}");
    assert_eq!(
        b.peer(&ia).await.unwrap().path.kind,
        PathKind::DirectInternet
    );

    // The laptop is a worker over the internet and finishes a job.
    open(&b).await;
    wait_until!(
        Duration::from_secs(10),
        "the laptop shows as open to jobs",
        a.peer(&ib).await.is_some_and(|p| p.open.open)
    );
    let dir = Folder::new("wan-input");
    let (input, digest) = make_input(dir.path(), 1 << 20);
    let j = a.c.send_job(&hash_job(&ib, &input)).await.unwrap();
    let done = wait_job_end(&a, &j.id, Duration::from_secs(120)).await;
    assert_eq!(done.state, JobState::Done, "{done}");
    let folder = PathBuf::from(done.result_folder.as_deref().unwrap());
    let text = std::fs::read_to_string(folder.join("hashes.txt")).unwrap();
    assert!(text.contains(&digest), "{text}");

    // Switch hotkeys: the defaults (0.5.3: Alt+Shift+1 for the first other PC,
    // none for this PC), then the owner's own, kept after a restart.
    let i = a.c.input().await.unwrap();
    assert_eq!(i.own_switch_hotkey, "");
    assert_eq!(i.network, "auto");
    let p = i.peers.iter().find(|p| p.id == ib).unwrap();
    assert_eq!(p.switch_hotkey, "Alt+Shift+1");
    assert_eq!(p.place, "internet");
    let bad =
        a.c.set_input(&InputPatch {
            own_switch_hotkey: Some("Ctrl+Alt+Esc".into()),
            ..InputPatch::default()
        })
        .await;
    assert!(bad.is_err(), "the release hotkey can't be a switch hotkey");
    let clash =
        a.c.set_input(&InputPatch {
            own_switch_hotkey: Some("Alt+Shift+1".into()),
            ..InputPatch::default()
        })
        .await;
    assert!(clash.is_err(), "two PCs can't share a switch hotkey");
    let set =
        a.c.set_input(&InputPatch {
            own_switch_hotkey: Some("ctrl+shift+9".into()),
            peers: vec![InputPeerPatch {
                id: ib.clone(),
                side: None,
                allowed: None,
                switch_hotkey: Some("Ctrl+Shift+F5".into()),
            }],
            ..InputPatch::default()
        })
        .await
        .unwrap();
    assert_eq!(set.own_switch_hotkey, "Ctrl+Shift+9");
    a.stop().await;
    let a = Agent::start("Desk", &fa, &env).await;
    let i = a.c.input().await.unwrap();
    assert_eq!(i.own_switch_hotkey, "Ctrl+Shift+9", "kept after a restart");
    let p = i.peers.iter().find(|p| p.id == ib).unwrap();
    assert_eq!(p.switch_hotkey, "Ctrl+Shift+F5", "kept after a restart");
    both_ready(&a, &b).await;

    // Screen sharing over the internet: refused while off (not for the network),
    // then pictures on the link's own stream.
    let off = a.c.screen_stream(&ib, &StreamQuery::default()).await;
    let msg = format!("{:?}", off.err());
    assert!(!msg.contains("same network"), "{msg}");
    b.c.set_screen_share(true).await.unwrap();
    let q = StreamQuery {
        codecs: vec!["jpeg".into()],
        ..StreamQuery::default()
    };
    let mut s = a.c.screen_stream(&ib, &q).await.unwrap();
    let ScreenRecord::Json(started) = s.next().await.unwrap().unwrap() else {
        panic!("the stream starts with a JSON record");
    };
    assert_eq!(started["type"], "started", "{started}");
    assert_eq!(started["transport"], "classic", "{started}");
    let pic = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let ScreenRecord::Picture(..) = s.next().await.unwrap().unwrap() {
                return;
            }
        }
    })
    .await;
    assert!(pic.is_ok(), "a picture arrives over the internet link");
}

/// The owner's 0.5.3 request at home: the view opens through the API (what the
/// hotkey does, and Evani.App's way in), on the home network, with the other
/// PC's "Share this screen" off; its picture streams; closing it ends the
/// control on the other PC.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_home_the_full_screen_view_opens_through_the_api_and_shows_the_screen() {
    use link_api::{InputPatch, InputPeerPatch, ScreenRecord, StreamQuery};
    let env = [
        ("EVANI_LINK_TEST_INPUT", "synthetic"),
        ("EVANI_LINK_TEST_SCREEN", "pattern:640x360"),
    ];
    let (fa, fb) = (Folder::new("view-a"), Folder::new("view-b"));
    let a = Agent::start("Desk", &fa, &env).await;
    let b = Agent::start("Laptop", &fb, &env).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;
    a.c.set_input(&InputPatch {
        enabled: Some(true),
        ..InputPatch::default()
    })
    .await
    .unwrap();
    b.c.set_input(&InputPatch {
        enabled: Some(true),
        peers: vec![InputPeerPatch {
            id: ia.clone(),
            side: None,
            allowed: Some(true),
            switch_hotkey: None,
        }],
        ..InputPatch::default()
    })
    .await
    .unwrap();
    wait_until!(
        Duration::from_secs(20),
        "the laptop is ready to be used from the desk",
        input_peer(&a.c.input().await.unwrap(), &ib).state == "ready"
    );
    let i = a.c.input().await.unwrap();
    let p = input_peer(&i, &ib);
    assert_eq!(p.place, "home", "{p:?}");
    assert_eq!(p.switch_hotkey, "Alt+Shift+1");
    assert!(p.text.contains("Alt+Shift+1"), "{}", p.text);
    assert!(
        !b.c.screen_share().await.unwrap().sharing,
        "Share this screen is off"
    );

    let i = a.c.open_view(&ib, None).await.unwrap();
    let v = i.remote_view.clone().expect("the view is open");
    assert_eq!((v.id.clone(), v.name.as_str()), (ib.clone(), "Laptop"));
    assert_eq!((v.monitor_index, v.monitor.w, v.monitor.h), (0, 1920, 1080));
    assert_eq!(v.by, "api");
    assert_eq!(v.hotkey, "Alt+Shift+1");
    assert_eq!(v.back, "Alt+Shift+1 or Ctrl+Alt+Esc");
    assert_eq!(v.place, "home");
    assert!(v.full, "the laptop took the view message");
    assert!(
        v.stream
            .starts_with(&format!("/v1/screen/sources/{}/stream?", ib.as_str())),
        "{}",
        v.stream
    );
    assert_eq!(i.mode, "controlling");
    wait_until!(
        Duration::from_secs(10),
        "the laptop is controlled by the desk",
        b.c.input().await.unwrap().mode == "controlled"
    );
    // Its screen shows, with "Share this screen" still off there.
    let q = StreamQuery::parse(v.stream.split_once('?').map(|(_, q)| q)).unwrap();
    let q = StreamQuery {
        codecs: vec!["jpeg".into()],
        ..q
    };
    let mut s = a.c.screen_stream(&ib, &q).await.unwrap();
    let ScreenRecord::Json(started) = s.next().await.unwrap().unwrap() else {
        panic!("the stream starts with a JSON record");
    };
    assert_eq!(started["type"], "started", "{started}");
    let pic = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let ScreenRecord::Picture(..) = s.next().await.unwrap().unwrap() {
                return;
            }
        }
    })
    .await;
    assert!(pic.is_ok(), "a picture of the laptop arrives at home");
    drop(s);
    // An unknown monitor is refused in plain words; the view stays.
    let e = a.c.open_view(&ib, Some(7)).await.unwrap_err();
    assert!(format!("{e}").contains("monitor"), "{e}");
    // Closed: the laptop is let go.
    let i = a.c.close_view().await.unwrap();
    assert_eq!(i.remote_view, None);
    wait_until!(
        Duration::from_secs(10),
        "the laptop is no longer controlled",
        b.c.input().await.unwrap().mode == "ready"
    );
}

fn input_peer(s: &link_api::InputState, id: &DeviceId) -> link_api::InputPeer {
    s.peers
        .iter()
        .find(|p| &p.id == id)
        .cloned()
        .expect("the paired computer is listed")
}

fn place(id: &DeviceId, side: link_api::ScreenSide) -> link_api::InputPatch {
    link_api::InputPatch {
        peers: vec![link_api::InputPeerPatch {
            id: id.clone(),
            side: Some(side),
            allowed: None,
            switch_hotkey: None,
        }],
        ..Default::default()
    }
}

/// The owner ticks a computer ("Share keyboard and mouse" with it), nothing else.
fn allow(id: &DeviceId) -> link_api::InputPatch {
    link_api::InputPatch {
        peers: vec![link_api::InputPeerPatch {
            id: id.clone(),
            side: None,
            allowed: Some(true),
            switch_hotkey: None,
        }],
        ..Default::default()
    }
}

/// The owner's 0.5 request: both PCs show one arrangement. A save while linked
/// reaches the other PC at once, mirrored; a save made while the other PC is away
/// reaches it when it links up again; both show the same "last saved" stamp; and
/// each PC learns the other's live monitors (stand-ins here: 1920 × 1080).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_arrangement_syncs_on_save_and_on_connect_mirrored() {
    use link_api::ScreenSide as S;
    let env = [("EVANI_LINK_TEST_INPUT", "1")];
    let (fa, fb) = (Folder::new("layout-a"), Folder::new("layout-b"));
    let a = Agent::start("Laptop", &fa, &env).await;
    let mut b = Agent::start("Desk", &fb, &env).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // 1. Saved on A while linked: Desk is to the right of Laptop. Desk hasn't ticked
    //    Laptop yet, so it does not use the placement (security review S1) ...
    a.c.set_input(&allow(&ib)).await.unwrap();
    let st = a.c.set_input(&place(&ib, S::Right)).await.unwrap();
    let saved = input_peer(&st, &ib).saved.expect("the save is stamped");
    assert_eq!(saved.by, ia);
    assert_eq!(saved.by_name, "Laptop");
    assert_eq!(st.last_saved.as_ref(), Some(&saved));
    tokio::time::sleep(Duration::from_secs(2)).await;
    let untouched = input_peer(&b.c.input().await.unwrap(), &ia);
    assert_eq!(
        untouched.saved, None,
        "an unticked computer can't place itself"
    );
    assert_ne!(untouched.side, S::Left, "Laptop is not placed on Desk");
    //    ... and takes it the moment Desk ticks Laptop: Laptop is to the left, with
    //    Laptop's stamp.
    b.c.set_input(&allow(&ia)).await.unwrap();
    wait_until!(
        Duration::from_secs(20),
        "Desk shows Laptop on its left with Laptop's save",
        b.c.input().await.is_ok_and(|s| {
            let p = input_peer(&s, &ia);
            p.side == S::Left && p.saved.as_ref() == Some(&saved)
        })
    );
    let sb = b.c.input().await.unwrap();
    assert_eq!(
        sb.last_saved.as_ref(),
        Some(&saved),
        "the same last-saved line"
    );
    // Each knows the other's monitors.
    assert_eq!(input_peer(&sb, &ia).screen.len(), 1);
    assert_eq!(input_peer(&sb, &ia).screen[0].w, 1920);
    wait_until!(
        Duration::from_secs(20),
        "Laptop knows Desk's monitors",
        a.c.input()
            .await
            .is_ok_and(|s| input_peer(&s, &ib).screen.len() == 1)
    );

    // 2. Saved on Desk while linked: it goes the other way (Laptop above Desk).
    let st = b.c.set_input(&place(&ia, S::Above)).await.unwrap();
    let saved2 = input_peer(&st, &ia).saved.unwrap();
    assert_eq!(saved2.version, saved.version + 1);
    wait_until!(
        Duration::from_secs(20),
        "Laptop shows Desk below it with Desk's save",
        a.c.input().await.is_ok_and(|s| {
            let p = input_peer(&s, &ib);
            p.side == S::Below && p.saved.as_ref() == Some(&saved2)
        })
    );

    // 3. Desk is away; Laptop saves Desk to its left. When Desk comes back and
    //    links up, it takes that newer save: Laptop to its right.
    b.stop().await;
    let st = a.c.set_input(&place(&ib, S::Left)).await.unwrap();
    let saved3 = input_peer(&st, &ib).saved.unwrap();
    assert!(saved3.version > saved2.version);
    // (Desk still holds its own older save, Laptop above it, until they link.)
    b = Agent::start("Desk", &fb, &env).await;
    both_ready(&a, &b).await;
    wait_until!(
        Duration::from_secs(30),
        "Desk takes Laptop's newer save on connect",
        b.c.input().await.is_ok_and(|s| {
            let p = input_peer(&s, &ia);
            p.side == S::Right && p.saved.as_ref() == Some(&saved3)
        })
    );
    // Laptop kept its own (it was the newest).
    let sa = a.c.input().await.unwrap();
    assert_eq!(input_peer(&sa, &ib).side, S::Left);
    assert_eq!(sa.last_saved, b.c.input().await.unwrap().last_saved);
}
