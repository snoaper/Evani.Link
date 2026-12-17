//! Shared rig for the dispatch tests (BUILD-PLAN M7): two engines joined by an
//! in-memory link with a checked folder-copy transfer, and a fake executor.
//!
//! Computer A ("Desk") is usually the requester, computer B ("Omen") the worker.
//! Test files go under `.evani/tmp/link-jobs/` and are deleted afterwards.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_jobs::conditions::{OpenSettings, SystemState};
use link_jobs::engine::memory::{End, MemoryHub};
use link_jobs::engine::{
    AskPolicy, Engine, EngineConfig, EngineEvent, EngineHandle, EventKind, ExecCommand, ExecEvent,
    ExecLimits, ExecOutcome, ExecSpec, Executor, FixedEnvironment, FixedState, JobRequest, Premium,
    Timings,
};
use link_jobs::offers::{SharedLedger, shared_ledger};
use link_jobs::state::{JobLists, JobRecord};
use link_proto::{
    CapabilityReport, JobId, JobOffer, JobState, OpenConditions, Param, ParamValue, PowerSource,
    ResourceReport, Side,
};
use tokio::sync::{broadcast, mpsc};

pub const VERSION: &str = "0.2.0";
pub const A_NAME: &str = "Desk";
pub const B_NAME: &str = "Omen";

pub fn tmp(prefix: &str) -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base)
        .unwrap()
}

/// The spec's timers, shortened so a test runs in seconds.
pub fn fast() -> Timings {
    Timings {
        tick: Duration::from_millis(20),
        check_every: Duration::from_millis(50),
        heartbeat: Duration::from_millis(200),
        ask_timeout: Duration::from_secs(3),
        cancel_grace: Duration::from_secs(3),
        ..Timings::default()
    }
}

pub fn caps(os: &str) -> CapabilityReport {
    CapabilityReport {
        os: os.into(),
        os_version: "test".into(),
        arch: "x86_64".into(),
        cpu_model: "Test CPU".into(),
        cores: 8,
        threads: 16,
        ram_bytes: 32 << 30,
        gpus: vec![],
        disk_for_jobs_bytes: 100 << 30,
        power: PowerSource::Mains,
        job_types: vec![
            "test.hash".into(),
            "test.sleep".into(),
            "test.oneshot".into(),
        ],
        tools: vec![],
    }
}

pub fn state() -> FixedState {
    FixedState {
        premium: Premium {
            own: true,
            peer: true,
        },
        settings: OpenSettings {
            open: true,
            conditions: OpenConditions {
                mains_only: true,
                ..OpenConditions::default()
            },
            ..OpenSettings::default()
        },
        system: SystemState {
            power: PowerSource::Mains,
            idle_secs: Some(3600),
            local_hour: Some(12),
            ..SystemState::default()
        },
        caps: caps("windows"),
        resources: ResourceReport {
            cpu_free_permille: 900,
            ram_free_bytes: 24 << 30,
            disk_free_bytes: 100 << 30,
            ..ResourceReport::default()
        },
        credentials: vec!["Shared".into()],
        ask: AskPolicy::Yes,
    }
}

/// Every start the fake executor saw: job, type, resume flag.
pub type Starts = Arc<Mutex<Vec<(JobId, String, bool)>>>;

/// Runs `test.hash` (hashes its inputs), `test.sleep` (steps with progress,
/// resumable) and `test.oneshot` (the same, not resumable). Parameters: `steps`,
/// `step_ms`, `result_kb`.
#[derive(Clone, Default)]
pub struct FakeExec {
    pub starts: Starts,
    /// The limits each job was started with, in start order.
    pub limits: Arc<Mutex<Vec<(JobId, ExecLimits)>>>,
}

const TYPES: [&str; 3] = ["test.hash", "test.sleep", "test.oneshot"];

fn int(params: &[Param], name: &str, default: i64) -> i64 {
    params
        .iter()
        .find(|p| p.name == name)
        .and_then(|p| match p.value {
            ParamValue::Int(v) => Some(v),
            _ => None,
        })
        .unwrap_or(default)
}

impl Executor for FakeExec {
    fn check(&self, offer: &JobOffer) -> Result<(), String> {
        if TYPES.contains(&offer.job_type.as_str()) {
            Ok(())
        } else {
            Err(format!(
                "This computer can't run jobs of type {}.",
                offer.job_type
            ))
        }
    }

    fn resumable(&self, job_type: &str) -> bool {
        job_type != "test.oneshot"
    }

    /// Types have their own run-time defaults, as the real ones do (blender 12 h):
    /// `test.sleep` 2 hours, `test.oneshot` 48 hours (above the ceiling), the
    /// others none (the engine's one hour).
    fn default_time_limit(&self, job_type: &str) -> Option<Duration> {
        match job_type {
            "test.sleep" => Some(Duration::from_secs(2 * 3600)),
            "test.oneshot" => Some(Duration::from_secs(48 * 3600)),
            _ => None,
        }
    }

    async fn start(&self, spec: ExecSpec) -> Result<mpsc::Receiver<ExecEvent>, String> {
        self.limits.lock().unwrap().push((spec.job, spec.limits));
        self.starts
            .lock()
            .unwrap()
            .push((spec.job, spec.job_type.clone(), spec.resume));
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(run_fake(spec, tx));
        Ok(rx)
    }
}

/// Hex BLAKE3 digest lines of every file under `dir`, sorted: what `test.hash`
/// writes.
pub fn digest_of(dir: &Path) -> String {
    let files = link_jobs::engine::folders::list_files(dir).unwrap();
    let mut out = String::new();
    for (rel, _) in files {
        let bytes = std::fs::read(dir.join(&rel)).unwrap();
        out.push_str(&format!("{} {}\n", blake3::hash(&bytes).to_hex(), rel));
    }
    out
}

async fn run_fake(mut spec: ExecSpec, tx: mpsc::Sender<ExecEvent>) {
    if spec.job_type == "test.hash" {
        let inputs = spec.inputs.clone();
        let digest = tokio::task::spawn_blocking(move || digest_of(&inputs))
            .await
            .unwrap();
        std::fs::write(spec.result.join("digest.txt"), digest).unwrap();
        let _ = tx
            .send(ExecEvent::Progress {
                permille: 1000,
                note: "hashed".into(),
            })
            .await;
        let _ = tx
            .send(ExecEvent::Finished(ExecOutcome::Succeeded {
                exit_code: Some(0),
                summary: "Hashed the inputs.".into(),
            }))
            .await;
        return;
    }
    let steps = int(&spec.params, "steps", 10).max(1);
    let step = Duration::from_millis(int(&spec.params, "step_ms", 50) as u64);
    let result_kb = int(&spec.params, "result_kb", 1) as usize;
    let mut i = 0;
    let mut paused = false;
    while i < steps {
        tokio::select! {
            cmd = spec.commands.recv() => match cmd {
                // The engine is gone: the process dies with it.
                None => return,
                Some(ExecCommand::Cancel) => {
                    let _ = tx.send(ExecEvent::Finished(ExecOutcome::Cancelled)).await;
                    return;
                }
                Some(ExecCommand::Pause) => paused = true,
                Some(ExecCommand::Resume) => paused = false,
            },
            _ = tokio::time::sleep(step), if !paused => {
                i += 1;
                let ev = ExecEvent::Progress {
                    permille: (i * 1000 / steps) as u16,
                    note: format!("step {i} of {steps}"),
                };
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        }
    }
    std::fs::write(spec.result.join("out.bin"), vec![0x5au8; result_kb * 1024]).unwrap();
    if spec.resume {
        std::fs::write(spec.result.join("resumed.txt"), b"resumed").unwrap();
    }
    let _ = tx
        .send(ExecEvent::Finished(ExecOutcome::Succeeded {
            exit_code: Some(0),
            summary: "Slept.".into(),
        }))
        .await;
}

/// One computer of the rig.
pub struct Peer {
    pub handle: Option<EngineHandle>,
    pub env: Arc<FixedEnvironment>,
    pub exec: FakeExec,
    pub cfg: EngineConfig,
    pub ledger: SharedLedger,
    pub end: End,
}

impl Peer {
    pub fn h(&self) -> &EngineHandle {
        self.handle.as_ref().expect("engine running")
    }

    /// The job folder this computer keeps for `job` in `role`.
    pub fn job_dir(&self, role: Side, job: JobId) -> PathBuf {
        let l = link_jobs::engine::folders::Layout::new(&self.cfg.data_dir, &self.cfg.peer_id);
        match role {
            Side::Requester => l.sent_job(job),
            Side::Worker => l.work_job(job),
        }
    }

    pub fn journal_dir(&self) -> PathBuf {
        link_jobs::engine::folders::Layout::new(&self.cfg.data_dir, &self.cfg.peer_id).journal
    }
}

pub struct Rig {
    pub hub: MemoryHub,
    pub a: Peer,
    pub b: Peer,
    pub dir: tempfile::TempDir,
}

fn spawn_peer(
    hub: &MemoryHub,
    end: End,
    cfg: EngineConfig,
    env: Arc<FixedEnvironment>,
    exec: FakeExec,
    ledger: SharedLedger,
) -> Peer {
    let link = hub.attach(end);
    let handle =
        Engine::spawn(cfg.clone(), link, exec.clone(), env.clone(), ledger.clone()).unwrap();
    Peer {
        handle: Some(handle),
        env,
        exec,
        cfg,
        ledger,
        end,
    }
}

impl Rig {
    pub fn new(prefix: &str, t: Timings) -> Rig {
        Self::with(prefix, t, |_| {}, |_| {})
    }

    /// A rig whose configurations can be adjusted before the engines start.
    pub fn with(
        prefix: &str,
        t: Timings,
        tweak_a: impl FnOnce(&mut EngineConfig),
        tweak_b: impl FnOnce(&mut EngineConfig),
    ) -> Rig {
        let dir = tmp(prefix);
        let hub = MemoryHub::new();
        let mut ca = EngineConfig::new(A_NAME, B_NAME, "omen", VERSION, &dir.path().join("a"));
        ca.timings = t;
        tweak_a(&mut ca);
        let mut cb = EngineConfig::new(B_NAME, A_NAME, "desk", VERSION, &dir.path().join("b"));
        cb.timings = t;
        tweak_b(&mut cb);
        let a = spawn_peer(
            &hub,
            End::A,
            ca,
            Arc::new(FixedEnvironment::new(state())),
            FakeExec::default(),
            shared_ledger(1, 4),
        );
        let b = spawn_peer(
            &hub,
            End::B,
            cb,
            Arc::new(FixedEnvironment::new(state())),
            FakeExec::default(),
            shared_ledger(1, 4),
        );
        Rig { hub, a, b, dir }
    }

    pub fn peer(&self, end: End) -> &Peer {
        match end {
            End::A => &self.a,
            End::B => &self.b,
        }
    }

    fn peer_mut(&mut self, end: End) -> &mut Peer {
        match end {
            End::A => &mut self.a,
            End::B => &mut self.b,
        }
    }

    /// Bring the link up with the same version on both sides and wait until both
    /// engines have compared journals.
    pub async fn connect(&self) {
        self.connect_hearing(VERSION, VERSION).await;
    }

    pub async fn connect_hearing(&self, a_hears: &str, b_hears: &str) {
        let mut ea = self.a.h().subscribe();
        let mut eb = self.b.h().subscribe();
        self.hub.up(a_hears, b_hears, false);
        wait_event(&mut ea, 10, |e| e.kind == EventKind::Synced).await;
        wait_event(&mut eb, 10, |e| e.kind == EventKind::Synced).await;
    }

    /// Kill one engine as a crash would (nothing more is written).
    pub fn kill(&mut self, end: End) {
        if let Some(h) = self.peer_mut(end).handle.take() {
            h.abort();
        }
    }

    /// Start a fresh engine for `end` on the same folders, as after a restart.
    pub fn restart(&mut self, end: End) {
        let hub = self.hub.clone();
        let p = self.peer_mut(end);
        let cfg = p.cfg.clone();
        let env = p.env.clone();
        let exec = p.exec.clone();
        let ledger = shared_ledger(1, 4);
        *p = spawn_peer(&hub, end, cfg, env, exec, ledger);
    }
}

/// A request for a fake job.
pub fn request(job_type: &str, inputs: Option<&Path>, params: &[(&str, i64)]) -> JobRequest {
    JobRequest {
        job_type: job_type.into(),
        title: format!("Test {job_type}"),
        params: params
            .iter()
            .map(|(n, v)| Param {
                name: (*n).into(),
                value: ParamValue::Int(*v),
            })
            .collect(),
        inputs: inputs.map(Path::to_path_buf),
        expected_secs: 5,
        ..JobRequest::default()
    }
}

/// A folder of input files under the rig's temp folder.
pub fn inputs(rig: &Rig, name: &str, files: &[(&str, usize)]) -> PathBuf {
    let d = rig.dir.path().join(name);
    for (i, (f, size)) in files.iter().enumerate() {
        let p = d.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let bytes: Vec<u8> = (0..*size).map(|n| ((n * 31 + i * 7) % 251) as u8).collect();
        std::fs::write(p, bytes).unwrap();
    }
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Wait up to `secs` for an event matching `pred`.
pub async fn wait_event(
    rx: &mut broadcast::Receiver<EngineEvent>,
    secs: u64,
    pred: impl Fn(&EngineEvent) -> bool,
) -> EngineEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(e)) if pred(&e) => return e,
            Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => panic!("engine stopped"),
            Err(_) => panic!("no matching event within {secs} s"),
        }
    }
}

pub async fn record(h: &EngineHandle, role: Side, job: JobId) -> Option<JobRecord> {
    h.lists().await.ok()?.find(role, job).cloned()
}

/// Wait up to `secs` until the job reaches `state` in this engine's list.
pub async fn wait_state(
    h: &EngineHandle,
    role: Side,
    job: JobId,
    state: JobState,
    secs: u64,
) -> JobRecord {
    let mut rx = h.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(r) = record(h, role, job).await
            && r.state == state
        {
            return r;
        }
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(broadcast::error::RecvError::Closed)) => panic!("engine stopped"),
            Err(_) => {
                let r = record(h, role, job).await;
                panic!(
                    "job did not reach {} within {secs} s; it is {:?}",
                    state.tag(),
                    r.map(|r| (r.state, r.pause, r.end))
                );
            }
        }
    }
}

/// Wait until the folder removal of `job` is reported, or the folder is gone.
pub async fn wait_folder_gone(rx: &mut broadcast::Receiver<EngineEvent>, path: &Path, secs: u64) {
    if !path.exists() {
        return;
    }
    let p = path.to_path_buf();
    wait_event(
        rx,
        secs,
        move |e| matches!(&e.kind, EventKind::FolderRemoved { path } if *path == p),
    )
    .await;
    assert!(!path.exists(), "{} still exists", path.display());
}

pub fn lists_states(l: &JobLists) -> Vec<(JobId, JobState, u32)> {
    l.sent
        .iter()
        .chain(l.running_for_others.iter())
        .map(|r| (r.job, r.state, r.seq_in))
        .collect()
}
