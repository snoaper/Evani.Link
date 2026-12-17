//! Job runner and sandbox: the execution side of BUILD-PLAN M7 (SPEC 5.3 "Running",
//! 5.5 "Cancel", 7.1 "A job misbehaves on the worker", 8 "Out of memory", "Stall or
//! timeout", 8.1 "Sleep and wake", 9.1, 9.2).
//!
//! [`Runner::start`] takes a `JobStart`, checks the job type and its parameters
//! against the [`Registry`], prepares the job's [`JobFolder`], builds the tool's
//! argument list from typed fields, and starts the tool in the system's sandbox
//! (Windows: Job Object and a Low integrity token, see `win.rs`; macOS:
//! `sandbox-exec` and its own process group, see `unix.rs`). A supervisor thread
//! then watches it:
//!
//! - memory (Windows: the Job Object's limit; macOS: process footprints), disk use
//!   of the job folder, and graphics memory (NVML on Windows): over → stopped with
//!   `insufficient_resources`;
//! - the time limit, counted only while the job may run (paused time and time the
//!   computer slept do not count): over → stopped with `timeout`; optional stall
//!   limit (no output for a while) → `timeout`;
//! - progress and log lines (the job host's line protocol, [`protocol`], or the job
//!   type's own reading of its tool's lines), forwarded as [`RunEvent`]s, rate
//!   limited;
//! - cancel kills the whole process tree and deletes the job folder; pause freezes
//!   the tree (SPEC 8: "Job checkpoints and pauses", low battery).

pub mod adapter;
pub mod env;
pub mod folder;
pub mod gpu;
pub mod macos_profile;
pub mod protocol;

#[cfg(windows)]
mod win;
#[cfg(windows)]
use self::win as platform;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use self::unix as platform;

#[cfg(not(any(windows, unix)))]
mod unsupported;
#[cfg(not(any(windows, unix)))]
use self::unsupported as platform;

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_proto::{DeclineReason, FailReason, JobId, JobStart, Param};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub use folder::{JobFolder, OutputFile};

use crate::jobtype::{
    InvocationContext, JobType, JobTypeError, LineState, Params, Refusal, Registry, ToolLine,
};

/// Longest line read from a job; the rest of a longer line is dropped.
pub const MAX_LINE_BYTES: usize = 8 * 1024;
/// Longest log line forwarded, in characters.
pub const MAX_LOG_CHARS: usize = 1000;
/// Log lines forwarded per second at most; the rest are counted and left out.
pub const MAX_LOG_LINES_PER_SEC: u32 = 200;
/// Lines kept for `JobFailed.last_log` (SPEC 8 "the last log lines").
pub const LAST_LOG_LINES: usize = 40;

/// True while a process with this ID is running (for checks after cancel).
pub fn process_alive(pid: u32) -> bool {
    platform::process_alive(pid)
}

/// The Windows command line the runner builds for a program and its arguments
/// (exposed for tests and diagnostics).
#[cfg(windows)]
pub fn windows_command_line(program: &Path, args: &[OsString]) -> io::Result<Vec<u16>> {
    win::command_line(program, args)
}

/// Settings of the runner.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// Where job folders live, e.g. `%LOCALAPPDATA%\Evani.Link\jobs`.
    pub jobs_root: PathBuf,
    /// The open-to-jobs processor share (SPEC 4.1), 1 to 100. Windows caps the
    /// job's processor use at this share of the whole computer.
    pub cpu_percent: u8,
    /// How often limits are checked.
    pub tick: Duration,
    /// How often disk use and graphics memory are measured.
    pub measure_every: Duration,
}

impl RunnerConfig {
    pub fn new(jobs_root: impl Into<PathBuf>) -> Self {
        Self {
            jobs_root: jobs_root.into(),
            cpu_percent: 80,
            tick: Duration::from_millis(100),
            measure_every: Duration::from_secs(1),
        }
    }
}

/// One job to run: what, where and under which limits.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub job: JobId,
    pub job_type: String,
    pub params: Vec<Param>,
    pub folder: JobFolder,
    pub limits: RunLimits,
}

/// Limits for one job (SPEC 5.3). Zero means "the job type's default"; a zero
/// graphics memory limit means it is not watched; a zero CPU share means the
/// runner's [`RunnerConfig::cpu_percent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunLimits {
    /// Run time, not counting time paused or asleep.
    pub time: Duration,
    pub memory_bytes: u64,
    /// The whole job folder, inputs included.
    pub disk_bytes: u64,
    /// `disk_bytes` came from the owner's "Disk space for jobs, at most" setting.
    pub disk_from_setting: bool,
    pub vram_bytes: u64,
    pub cpu_percent: u8,
}

impl RunLimits {
    /// The limits `JobStart` carries.
    pub fn from_start(s: &JobStart) -> Self {
        Self {
            time: Duration::from_secs(s.time_limit_secs),
            memory_bytes: s.memory_limit_bytes,
            disk_bytes: s.disk_limit_bytes,
            disk_from_setting: false,
            vram_bytes: s.vram_limit_bytes,
            cpu_percent: 0,
        }
    }
}

/// Why a job could not be started.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// Unknown job type, missing tool (`missing_capability`) or parameters that
    /// break the type's rules (`policy`).
    #[error("{0}")]
    Refused(Refusal),
    /// An input file is missing or the job type could not build its arguments.
    #[error("{0}")]
    Input(String),
    /// The same job is already running here (a repeated `JobStart`).
    #[error("This job is already running.")]
    AlreadyRunning,
    #[error("The job's folder could not be prepared ({0}).")]
    Folder(io::Error),
    #[error(transparent)]
    Sandbox(#[from] SpawnError),
}

impl StartError {
    /// The `JobFailed` reason to send (SPEC 5, Appendix A).
    pub fn fail_reason(&self) -> FailReason {
        match self {
            StartError::Sandbox(_) => FailReason::Sandbox,
            StartError::Input(_) => FailReason::ToolError,
            _ => FailReason::Other,
        }
    }
    /// The `JobDecline` reason when the same check refuses an offer.
    pub fn decline_reason(&self) -> Option<DeclineReason> {
        match self {
            StartError::Refused(r) => Some(r.reason),
            StartError::AlreadyRunning => Some(DeclineReason::Busy),
            _ => None,
        }
    }
}

/// The sandbox could not be set up; the job did not run.
#[derive(Debug, thiserror::Error)]
#[error("The job could not be started safely: Evani.Link could not {what} ({source}).")]
pub struct SpawnError {
    what: &'static str,
    #[source]
    source: io::Error,
}

impl SpawnError {
    pub(crate) fn new(what: &'static str, source: io::Error) -> Self {
        Self { what, source }
    }
}

/// What the platform sandbox needs to start a job. Not every system reads every field.
#[allow(dead_code)]
pub(crate) struct SpawnRequest<'a> {
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    pub cwd: &'a Path,
    pub folder: &'a JobFolder,
    pub memory_bytes: u64,
    pub max_processes: u32,
    pub cpu_percent: u8,
    pub minimal_privileges: bool,
}

/// A started job: its process tree and its output pipes.
pub(crate) struct Spawned {
    pub tree: platform::Tree,
    pub stdout: File,
    pub stderr: File,
}

/// Limit hits the platform reports from its own bookkeeping.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TreeSignals {
    pub memory_limit: bool,
    pub process_limit: bool,
}

/// Something that happened while a job ran. `Finished` is always the last event.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEvent {
    /// The job's program started, with its process ID.
    Started {
        pid: u32,
    },
    /// How far the job is, in thousandths, with an optional note.
    Progress {
        permille: u16,
        note: String,
    },
    /// Log lines, in order (batched and rate limited).
    Log(Vec<String>),
    /// The job reported a process it started (diagnostics only; the runner tracks
    /// the real process tree itself).
    ChildProcess {
        pid: u32,
        role: String,
    },
    Paused,
    Resumed,
    Finished(RunOutcome),
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    Succeeded(JobOutput),
    Failed(JobFailure),
    /// Cancelled from either side; the tree is gone and the folder deleted.
    Cancelled {
        folder_removed: bool,
        message: String,
    },
}

impl RunOutcome {
    pub fn fail_reason(&self) -> Option<FailReason> {
        match self {
            RunOutcome::Failed(f) => Some(f.reason),
            _ => None,
        }
    }
}

/// A finished job's result, ready for the result manifest (SPEC 5.4).
#[derive(Debug, Clone, PartialEq)]
pub struct JobOutput {
    pub exit_code: i32,
    /// The `out/` folder.
    pub out_dir: PathBuf,
    pub files: Vec<OutputFile>,
    /// One plain sentence about the result.
    pub summary: String,
    /// Time the job ran, not counting pauses and sleep.
    pub active: Duration,
}

/// A failed job, for `JobFailed` (SPEC 8).
#[derive(Debug, Clone, PartialEq)]
pub struct JobFailure {
    pub reason: FailReason,
    /// A plain sentence.
    pub message: String,
    pub exit_code: Option<i32>,
    pub last_log: Vec<String>,
}

enum Control {
    Cancel,
    Pause,
    Resume,
}

struct Shared {
    finished: AtomicBool,
    paused: AtomicBool,
    root_pid: u32,
    pids: Mutex<Vec<u32>>,
    active_ms: AtomicU64,
}

/// Controls a running job from any thread.
#[derive(Clone)]
pub struct RunControl {
    tx: Sender<Control>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RunControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunControl")
            .field("root_pid", &self.shared.root_pid)
            .field("finished", &self.is_finished())
            .finish()
    }
}

impl RunControl {
    /// Kill the whole process tree and delete the job folder (SPEC 5.5). The
    /// `Finished(Cancelled)` event confirms it. False when the job already ended.
    pub fn cancel(&self) -> bool {
        self.tx.send(Control::Cancel).is_ok()
    }
    /// Freeze the job; paused time does not count against its time limit.
    pub fn pause(&self) -> bool {
        self.tx.send(Control::Pause).is_ok()
    }
    pub fn resume(&self) -> bool {
        self.tx.send(Control::Resume).is_ok()
    }
    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }
    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }
    /// The job's first process.
    pub fn root_pid(&self) -> u32 {
        self.shared.root_pid
    }
    /// Every process of the job, as last seen by the supervisor.
    pub fn process_ids(&self) -> Vec<u32> {
        self.shared
            .pids
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default()
    }
    /// Time the job has run, not counting pauses and sleep.
    pub fn active_time(&self) -> Duration {
        Duration::from_millis(self.shared.active_ms.load(Ordering::Relaxed))
    }
}

/// A job that has started. Read its events; the last one is `Finished`.
pub struct RunningJob {
    job: JobId,
    control: RunControl,
    events: UnboundedReceiver<RunEvent>,
}

impl RunningJob {
    pub fn job(&self) -> JobId {
        self.job
    }
    pub fn control(&self) -> RunControl {
        self.control.clone()
    }
    pub async fn next_event(&mut self) -> Option<RunEvent> {
        self.events.recv().await
    }
    pub fn try_next_event(&mut self) -> Option<RunEvent> {
        self.events.try_recv().ok()
    }
    /// Read events until the job ends; return how it ended.
    pub async fn wait(mut self) -> RunOutcome {
        while let Some(ev) = self.events.recv().await {
            if let RunEvent::Finished(o) = ev {
                return o;
            }
        }
        lost_runner()
    }
    pub fn into_parts(self) -> (RunControl, UnboundedReceiver<RunEvent>) {
        (self.control, self.events)
    }
}

fn lost_runner() -> RunOutcome {
    RunOutcome::Failed(JobFailure {
        reason: FailReason::Other,
        message: "The job runner stopped unexpectedly.".into(),
        exit_code: None,
        last_log: Vec::new(),
    })
}

/// Starts and watches jobs.
pub struct Runner {
    registry: Arc<Registry>,
    config: RunnerConfig,
    cpu_percent: AtomicU8,
    active: Arc<Mutex<HashMap<JobId, RunControl>>>,
}

impl std::fmt::Debug for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("jobs_root", &self.config.jobs_root)
            .finish()
    }
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    time: Duration,
    memory: u64,
    /// Memory checked against the process footprint (macOS adds graphics memory).
    tree_memory: u64,
    disk: u64,
    disk_from_setting: bool,
    stall: Option<Duration>,
    max_processes: u32,
}

impl Runner {
    pub fn new(registry: Arc<Registry>, config: RunnerConfig) -> Self {
        let cpu = config.cpu_percent.clamp(1, 100);
        Self {
            registry,
            config,
            cpu_percent: AtomicU8::new(cpu),
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    pub fn jobs_root(&self) -> &Path {
        &self.config.jobs_root
    }

    /// Change the processor share for jobs started from now on.
    pub fn set_cpu_percent(&self, percent: u8) {
        self.cpu_percent
            .store(percent.clamp(1, 100), Ordering::Relaxed);
    }

    /// The folder of a job (nothing is created).
    pub fn folder(&self, job: JobId) -> JobFolder {
        JobFolder::new(&self.config.jobs_root, job)
    }

    /// Create the job's folder, so the transfer engine can write the inputs into
    /// [`JobFolder::inputs`] (SPEC 5.2). Idempotent.
    pub fn prepare(&self, job: JobId) -> io::Result<JobFolder> {
        let f = self.folder(job);
        f.create()?;
        Ok(f)
    }

    /// Delete a job's folder (after `ResultAck`, at the end of retention, after a
    /// failed job's one retry). Retries briefly while files are still busy.
    pub fn remove_folder(&self, job: JobId) -> io::Result<()> {
        self.folder(job).remove()
    }

    /// The control of a running job.
    pub fn control(&self, job: JobId) -> Option<RunControl> {
        self.active.lock().ok()?.get(&job).cloned()
    }

    /// Jobs running now (for `ResourceReport.jobs_running`).
    pub fn running(&self) -> Vec<JobId> {
        self.active
            .lock()
            .map(|m| m.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Start a job in its folder under [`RunnerConfig::jobs_root`] (SPEC 5.2 step 4:
    /// after every input is verified). Zero limits in `start` take the job type's
    /// defaults; `vram_limit_bytes` zero means graphics memory is not watched.
    pub fn start(&self, start: &JobStart) -> Result<RunningJob, StartError> {
        self.run(RunRequest {
            job: start.job,
            job_type: start.job_type.clone(),
            params: start.params.clone(),
            folder: self.folder(start.job),
            limits: RunLimits::from_start(start),
        })
    }

    /// Start a job described by a [`RunRequest`] in the sandbox.
    pub fn run(&self, start: RunRequest) -> Result<RunningJob, StartError> {
        if self.control(start.job).is_some() {
            return Err(StartError::AlreadyRunning);
        }
        let (jt, tool) = self
            .registry
            .resolve(&start.job_type)
            .map_err(StartError::Refused)?;
        let policy = |message: String| {
            StartError::Refused(Refusal {
                reason: DeclineReason::Policy,
                message,
            })
        };
        let params =
            Params::check(jt.params(), &start.params).map_err(|e| policy(e.to_string()))?;
        jt.validate(&params).map_err(|e| policy(e.to_string()))?;

        let folder = start.folder.clone();
        folder.create().map_err(StartError::Folder)?;
        let cpu = if start.limits.cpu_percent == 0 {
            self.cpu_percent.load(Ordering::Relaxed)
        } else {
            start.limits.cpu_percent.clamp(1, 100)
        };
        let threads = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        let ctx = InvocationContext {
            params,
            tool: &tool,
            folder: &folder,
            cpu_threads: (threads * u32::from(cpu) / 100).max(1),
        };
        let inv = jt.invocation(&ctx).map_err(|e| match e {
            JobTypeError::Params(p) => policy(p.to_string()),
            other => StartError::Input(other.to_string()),
        })?;
        let tool_dir = tool.path.parent().unwrap_or(Path::new("."));
        let env = env::build(std::env::vars_os(), &folder, tool_dir, start.job, &inv.env)
            .map_err(|e| StartError::Input(e.to_string()))?;

        let defaults = jt.default_limits();
        let needs = jt.sandbox();
        let nz = |v: u64, d: u64| if v == 0 { d } else { v };
        let memory = nz(start.limits.memory_bytes, defaults.memory_bytes);
        let vram = start.limits.vram_bytes;
        let limits = Limits {
            time: if start.limits.time.is_zero() {
                defaults.time
            } else {
                start.limits.time
            },
            memory,
            tree_memory: if cfg!(target_os = "macos") {
                memory.saturating_add(vram)
            } else {
                memory
            },
            disk: nz(start.limits.disk_bytes, defaults.disk_bytes),
            disk_from_setting: start.limits.disk_from_setting && start.limits.disk_bytes > 0,
            stall: needs.stall_secs.map(Duration::from_secs),
            max_processes: needs.max_processes,
        };

        let work = folder.work();
        let req = SpawnRequest {
            program: &tool.path,
            args: &inv.args,
            env: &env,
            cwd: &work,
            folder: &folder,
            memory_bytes: limits.tree_memory,
            max_processes: needs.max_processes,
            cpu_percent: cpu,
            minimal_privileges: needs.minimal_privileges,
        };
        let spawned = platform::spawn(&req)?;
        tracing::info!(
            job = %start.job.short(),
            job_type = %start.job_type,
            pid = spawned.tree.root_pid(),
            "job started in the sandbox"
        );

        let (line_tx, line_rx) = mpsc::sync_channel(4096);
        let Spawned {
            tree,
            stdout,
            stderr,
        } = spawned;
        let root_pid = tree.root_pid();
        spawn_reader(stdout, Stream::Out, line_tx.clone())
            .map_err(|e| SpawnError::new("read the job's output", e))?;
        spawn_reader(stderr, Stream::Err, line_tx)
            .map_err(|e| SpawnError::new("read the job's errors", e))?;

        let (ctl_tx, ctl_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = unbounded_channel();
        let shared = Arc::new(Shared {
            finished: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            root_pid,
            pids: Mutex::new(vec![root_pid]),
            active_ms: AtomicU64::new(0),
        });
        let control = RunControl {
            tx: ctl_tx,
            shared: shared.clone(),
        };
        if let Ok(mut m) = self.active.lock() {
            m.insert(start.job, control.clone());
        }
        let now = Instant::now();
        let sup = Supervisor {
            job: start.job,
            jt,
            params: start.params.clone(),
            folder,
            tree,
            lines: line_rx,
            control: ctl_rx,
            events: ev_tx,
            shared,
            active: self.active.clone(),
            limits,
            clock: ActiveClock::new(now, Duration::from_secs(5)),
            tick: self.config.tick,
            measure_every: self.config.measure_every,
            last_measure: now,
            gpu: gpu::GpuWatch::start(vram),
            line_state: LineState::default(),
            pending_logs: Vec::new(),
            last_flush: now,
            second_start: now,
            lines_this_second: 0,
            dropped: 0,
            pending_progress: None,
            last_progress: None,
            last_log: VecDeque::new(),
            summary: None,
            fatal: None,
            eof: [false, false],
            paused: false,
        };
        let job = start.job;
        let active = self.active.clone();
        let spawned_thread = std::thread::Builder::new()
            .name(format!("evani-job-{}", job.short()))
            .spawn(move || sup.run());
        if let Err(e) = spawned_thread {
            if let Ok(mut m) = active.lock() {
                m.remove(&job);
            }
            return Err(SpawnError::new("watch the job", e).into());
        }
        Ok(RunningJob {
            job,
            control,
            events: ev_rx,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Out,
    Err,
}

enum ReaderMsg {
    Line(Stream, String),
    Eof(Stream),
}

fn spawn_reader(file: File, stream: Stream, tx: SyncSender<ReaderMsg>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("evani-job-pipe".into())
        .spawn(move || {
            let mut r = BufReader::with_capacity(64 * 1024, file);
            let mut buf = Vec::with_capacity(256);
            loop {
                buf.clear();
                match read_line_capped(&mut r, &mut buf, MAX_LINE_BYTES) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        while matches!(buf.last(), Some(b'\n' | b'\r')) {
                            buf.pop();
                        }
                        let line = String::from_utf8_lossy(&buf).into_owned();
                        if tx.send(ReaderMsg::Line(stream, line)).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(ReaderMsg::Eof(stream));
        })?;
    Ok(())
}

/// Read one line, keeping at most `cap` bytes of it. Returns bytes consumed.
fn read_line_capped<R: BufRead>(r: &mut R, out: &mut Vec<u8>, cap: usize) -> io::Result<usize> {
    let mut total = 0;
    loop {
        let buf = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(total);
        }
        let (used, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        let room = cap.saturating_sub(out.len());
        out.extend_from_slice(&buf[..used.min(room)]);
        r.consume(used);
        total += used;
        if done {
            return Ok(total);
        }
    }
}

/// Time a job may run, not counting pauses or gaps (the computer slept).
#[derive(Debug, Clone)]
pub(crate) struct ActiveClock {
    active: Duration,
    last: Instant,
    paused: bool,
    max_step: Duration,
    activity_at: Duration,
}

impl ActiveClock {
    pub(crate) fn new(now: Instant, max_step: Duration) -> Self {
        Self {
            active: Duration::ZERO,
            last: now,
            paused: false,
            max_step,
            activity_at: Duration::ZERO,
        }
    }
    /// Count the time since the last tick, at most `max_step` (a longer gap means the
    /// computer slept or this thread was frozen with it).
    pub(crate) fn tick(&mut self, now: Instant) {
        let d = now.saturating_duration_since(self.last);
        self.last = now;
        if !self.paused {
            self.active += d.min(self.max_step);
        }
    }
    pub(crate) fn set_paused(&mut self, now: Instant, paused: bool) {
        self.tick(now);
        self.paused = paused;
        if !paused {
            self.activity_at = self.active;
        }
    }
    pub(crate) fn active(&self) -> Duration {
        self.active
    }
    pub(crate) fn note_activity(&mut self) {
        self.activity_at = self.active;
    }
    pub(crate) fn quiet_for(&self) -> Duration {
        self.active.saturating_sub(self.activity_at)
    }
}

enum Stop {
    Exited(i32),
    Cancelled,
    Fail(FailReason, String),
}

/// Why a job was stopped for disk space, naming which limit applied: the owner's
/// setting, or the room the job itself was given (inputs, expected result and
/// headroom), which the setting has nothing to do with.
pub fn disk_stop_message(limit: u64, from_setting: bool) -> String {
    let size = crate::checks::human_bytes(limit);
    if from_setting {
        format!(
            "This computer's setting “Disk space for jobs, at most” ({size}) is too small \
             for this job, so it was stopped. Raise the setting to run it here."
        )
    } else {
        format!(
            "This job needed more working space than it was given (about {size}) and was \
             stopped. The setting “Disk space for jobs” is not the cause."
        )
    }
}

fn mib(b: u64) -> u64 {
    b.div_ceil(1 << 20)
}

/// "2 seconds", "5 minutes", "1 hour 30 minutes".
pub fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    let plural = |n: u64, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if s < 120 {
        plural(s.max(1), "second")
    } else if s < 3600 {
        plural(s / 60, "minute")
    } else if s % 3600 / 60 == 0 {
        plural(s / 3600, "hour")
    } else {
        format!(
            "{} {}",
            plural(s / 3600, "hour"),
            plural(s % 3600 / 60, "minute")
        )
    }
}

fn clean_log(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .take(MAX_LOG_CHARS)
        .collect()
}

struct Supervisor {
    job: JobId,
    jt: Arc<dyn JobType>,
    params: Vec<Param>,
    folder: JobFolder,
    tree: platform::Tree,
    lines: Receiver<ReaderMsg>,
    control: Receiver<Control>,
    events: UnboundedSender<RunEvent>,
    shared: Arc<Shared>,
    active: Arc<Mutex<HashMap<JobId, RunControl>>>,
    limits: Limits,
    clock: ActiveClock,
    tick: Duration,
    measure_every: Duration,
    last_measure: Instant,
    gpu: Option<gpu::GpuWatch>,
    line_state: LineState,
    pending_logs: Vec<String>,
    last_flush: Instant,
    second_start: Instant,
    lines_this_second: u32,
    dropped: u64,
    pending_progress: Option<(u16, String)>,
    last_progress: Option<Instant>,
    last_log: VecDeque<String>,
    summary: Option<String>,
    fatal: Option<String>,
    eof: [bool; 2],
    paused: bool,
}

impl Supervisor {
    fn run(mut self) {
        let _ = self.events.send(RunEvent::Started {
            pid: self.shared.root_pid,
        });
        let stop = self.watch();
        self.finish(stop);
    }

    fn watch(&mut self) -> Stop {
        loop {
            // Requests from the dispatch side or the person at this computer.
            loop {
                match self.control.try_recv() {
                    Ok(Control::Cancel) => return Stop::Cancelled,
                    Ok(Control::Pause) => self.pause(),
                    Ok(Control::Resume) => self.resume(),
                    Err(_) => break,
                }
            }

            let sig = self.tree.poll(self.tick);
            let now = Instant::now();
            self.clock.tick(now);
            self.shared
                .active_ms
                .store(self.clock.active().as_millis() as u64, Ordering::Relaxed);
            self.drain_lines(now);
            if let Ok(mut p) = self.shared.pids.lock() {
                *p = self.tree.process_ids();
            }

            if let Some(stop) = self.check_limits(sig, now) {
                return stop;
            }
            if let Some(m) = self.fatal.take() {
                return Stop::Fail(FailReason::ToolError, m);
            }
            if let Some(code) = self.tree.root_exit() {
                if code != 0 {
                    // A limit the system enforced (Windows: the Job Object's memory
                    // limit) is reported by a message that can arrive a moment after
                    // the program ended because of it. Read the messages up to "no
                    // process left" (at most half a second) before deciding why.
                    let late = self.settle(Duration::from_millis(500));
                    if let Some(stop) = self.limit_signals(late) {
                        return stop;
                    }
                }
                return Stop::Exited(code);
            }
            self.flush(now, false);
        }
    }

    /// Read the platform's messages until every process of the job has ended, or
    /// `patience` runs out.
    fn settle(&mut self, patience: Duration) -> TreeSignals {
        let deadline = Instant::now() + patience;
        let mut all = TreeSignals::default();
        loop {
            let s = self.tree.poll(Duration::from_millis(20));
            all.memory_limit |= s.memory_limit;
            all.process_limit |= s.process_limit;
            if all.memory_limit || self.tree.settled() || Instant::now() >= deadline {
                return all;
            }
        }
    }

    /// The stop a platform message means, if any.
    fn limit_signals(&self, sig: TreeSignals) -> Option<Stop> {
        let l = self.limits;
        if sig.memory_limit {
            return Some(Stop::Fail(
                FailReason::InsufficientResources,
                format!(
                    "The job used more memory than its limit of {} MB and was stopped.",
                    mib(l.memory)
                ),
            ));
        }
        if sig.process_limit {
            return Some(Stop::Fail(
                FailReason::Sandbox,
                format!(
                    "The job tried to run more than {} programs at once and was stopped.",
                    l.max_processes
                ),
            ));
        }
        None
    }

    fn check_limits(&mut self, sig: TreeSignals, now: Instant) -> Option<Stop> {
        let l = self.limits;
        if sig.memory_limit || sig.process_limit {
            return self.limit_signals(sig);
        }
        if let Some(used) = self.tree.memory_bytes()
            && used > l.tree_memory
        {
            return Some(Stop::Fail(
                FailReason::InsufficientResources,
                format!(
                    "The job used more memory than its limit of {} MB and was stopped.",
                    mib(l.tree_memory)
                ),
            ));
        }
        if self.clock.active() > l.time {
            return Some(Stop::Fail(
                FailReason::Timeout,
                format!(
                    "The job ran longer than its time limit of {} and was stopped.",
                    human_duration(l.time)
                ),
            ));
        }
        if let Some(stall) = l.stall
            && !self.paused
            && self.clock.quiet_for() > stall
        {
            return Some(Stop::Fail(
                FailReason::Timeout,
                "The job stopped making progress and was ended.".into(),
            ));
        }
        if now.saturating_duration_since(self.last_measure) >= self.measure_every {
            self.last_measure = now;
            if self.folder.size_bytes() > l.disk {
                return Some(Stop::Fail(
                    FailReason::InsufficientResources,
                    disk_stop_message(l.disk, l.disk_from_setting),
                ));
            }
            if let Some(g) = &mut self.gpu
                && let gpu::GpuCheck::Over(msg) = g.check()
            {
                return Some(Stop::Fail(FailReason::InsufficientResources, msg));
            }
        }
        None
    }

    fn pause(&mut self) {
        if self.paused {
            return;
        }
        match self.tree.suspend() {
            Ok(()) => {
                self.paused = true;
                self.clock.set_paused(Instant::now(), true);
                self.shared.paused.store(true, Ordering::Release);
                let _ = self.events.send(RunEvent::Paused);
            }
            Err(e) => {
                tracing::warn!(job = %self.job.short(), error = %e, "could not pause the job")
            }
        }
    }

    fn resume(&mut self) {
        if !self.paused {
            return;
        }
        if let Err(e) = self.tree.resume() {
            tracing::warn!(job = %self.job.short(), error = %e, "could not resume the job");
        }
        self.paused = false;
        self.clock.set_paused(Instant::now(), false);
        self.shared.paused.store(false, Ordering::Release);
        let _ = self.events.send(RunEvent::Resumed);
    }

    fn drain_lines(&mut self, now: Instant) {
        for _ in 0..4096 {
            match self.lines.try_recv() {
                Ok(msg) => self.on_reader(msg, now),
                Err(_) => break,
            }
        }
    }

    fn on_reader(&mut self, msg: ReaderMsg, now: Instant) {
        match msg {
            ReaderMsg::Eof(s) => self.eof[s as usize] = true,
            ReaderMsg::Line(s, line) => {
                self.clock.note_activity();
                self.on_line(s, &line, now);
            }
        }
    }

    fn on_line(&mut self, stream: Stream, line: &str, now: Instant) {
        if stream == Stream::Out
            && let Some(p) = protocol::parse(line)
        {
            match p {
                protocol::HostLine::Progress { permille, note } => {
                    self.pending_progress = Some((permille, clean_log(note)));
                }
                protocol::HostLine::Log(t) => self.log(clean_log(t), now),
                protocol::HostLine::Summary(t) => self.summary = Some(clean_log(t)),
                protocol::HostLine::Pid { pid, role } => {
                    let _ = self.events.send(RunEvent::ChildProcess {
                        pid,
                        role: clean_log(role),
                    });
                }
                protocol::HostLine::Version(_) => {}
            }
            return;
        }
        let params = Params::unchecked(&self.params);
        match self.jt.parse_line(line, &params, &mut self.line_state) {
            Some(ToolLine::Progress { permille, note }) => {
                self.pending_progress = Some((permille.min(1000), clean_log(&note)));
            }
            Some(ToolLine::Summary(s)) => self.summary = Some(clean_log(&s)),
            Some(ToolLine::Log(s)) => self.log(clean_log(&s), now),
            Some(ToolLine::Fatal(m)) => {
                self.log(clean_log(line), now);
                self.fatal.get_or_insert(m);
            }
            None => self.log(clean_log(line), now),
        }
    }

    fn log(&mut self, line: String, now: Instant) {
        if self.last_log.len() >= LAST_LOG_LINES {
            self.last_log.pop_front();
        }
        self.last_log.push_back(line.clone());
        if now.saturating_duration_since(self.second_start) >= Duration::from_secs(1) {
            self.second_start = now;
            self.lines_this_second = 0;
            if self.dropped > 0 {
                let n = std::mem::take(&mut self.dropped);
                self.pending_logs
                    .push(format!("({n} more lines were left out.)"));
            }
        }
        if self.lines_this_second >= MAX_LOG_LINES_PER_SEC {
            self.dropped += 1;
            return;
        }
        self.lines_this_second += 1;
        self.pending_logs.push(line);
    }

    fn flush(&mut self, now: Instant, force: bool) {
        if !self.pending_logs.is_empty()
            && (force
                || self.pending_logs.len() >= 50
                || now.saturating_duration_since(self.last_flush) >= Duration::from_millis(250))
        {
            let batch = std::mem::take(&mut self.pending_logs);
            let _ = self.events.send(RunEvent::Log(batch));
            self.last_flush = now;
        }
        if let Some((permille, _)) = &self.pending_progress {
            let due = force
                || *permille >= 1000
                || self
                    .last_progress
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(200));
            if due && let Some((permille, note)) = self.pending_progress.take() {
                let _ = self.events.send(RunEvent::Progress { permille, note });
                self.last_progress = Some(now);
            }
        }
    }

    /// Read what is left in the pipes, until both close or `patience` runs out.
    fn drain_until_eof(&mut self, patience: Duration) {
        let deadline = Instant::now() + patience;
        while !(self.eof[0] && self.eof[1]) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.lines.recv_timeout(left) {
                Ok(msg) => self.on_reader(msg, Instant::now()),
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn kill_tree(&mut self) {
        if self.paused {
            let _ = self.tree.resume();
        }
        if let Err(e) = self.tree.kill() {
            tracing::warn!(job = %self.job.short(), error = %e, "could not end every process of the job");
        }
    }

    fn finish(mut self, stop: Stop) {
        let outcome = match stop {
            Stop::Exited(code) => {
                if self.tree.alive_count() > 0 {
                    // The main program ended; nothing it left behind may keep running.
                    self.kill_tree();
                }
                self.drain_until_eof(Duration::from_secs(2));
                if code == 0 {
                    match self.jt.collect_output(&self.folder) {
                        Ok(files) => RunOutcome::Succeeded(JobOutput {
                            exit_code: 0,
                            out_dir: self.folder.outputs(),
                            files,
                            summary: self
                                .summary
                                .clone()
                                .unwrap_or_else(|| "The job finished.".into()),
                            active: self.clock.active(),
                        }),
                        Err(e) => RunOutcome::Failed(JobFailure {
                            reason: FailReason::Sandbox,
                            message: e.to_string(),
                            exit_code: Some(0),
                            last_log: self.last_log.iter().cloned().collect(),
                        }),
                    }
                } else {
                    RunOutcome::Failed(JobFailure {
                        reason: FailReason::ToolError,
                        message: self.jt.failure_message(Some(code)),
                        exit_code: Some(code),
                        last_log: self.last_log.iter().cloned().collect(),
                    })
                }
            }
            Stop::Cancelled => {
                self.kill_tree();
                self.drain_until_eof(Duration::from_secs(1));
                let removed = match self.folder.remove() {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!(job = %self.job.short(), error = %e, "could not delete the cancelled job's folder");
                        false
                    }
                };
                RunOutcome::Cancelled {
                    folder_removed: removed,
                    message: if removed {
                        "The job was cancelled and its files were deleted.".into()
                    } else {
                        "The job was cancelled, but some of its files could not be deleted yet."
                            .into()
                    },
                }
            }
            Stop::Fail(reason, message) => {
                self.kill_tree();
                self.drain_until_eof(Duration::from_secs(1));
                RunOutcome::Failed(JobFailure {
                    reason,
                    message,
                    // The runner ended the program; its exit code means nothing.
                    exit_code: None,
                    last_log: self.last_log.iter().cloned().collect(),
                })
            }
        };
        self.flush(Instant::now(), true);
        if let Ok(mut p) = self.shared.pids.lock() {
            p.clear();
        }
        if let Ok(mut m) = self.active.lock() {
            m.remove(&self.job);
        }
        tracing::info!(job = %self.job.short(), outcome = ?outcome_tag(&outcome), "job ended");
        self.shared.finished.store(true, Ordering::Release);
        let _ = self.events.send(RunEvent::Finished(outcome));
    }
}

fn outcome_tag(o: &RunOutcome) -> &'static str {
    match o {
        RunOutcome::Succeeded(_) => "succeeded",
        RunOutcome::Failed(f) => f.reason.code(),
        RunOutcome::Cancelled { .. } => "cancelled",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_time_and_sleep_gaps_do_not_count() {
        let t0 = Instant::now();
        let mut c = ActiveClock::new(t0, Duration::from_secs(5));
        c.tick(t0 + Duration::from_secs(1));
        assert_eq!(c.active(), Duration::from_secs(1));
        c.set_paused(t0 + Duration::from_secs(2), true);
        assert_eq!(c.active(), Duration::from_secs(2));
        c.tick(t0 + Duration::from_secs(60));
        assert_eq!(c.active(), Duration::from_secs(2), "paused time counted");
        c.set_paused(t0 + Duration::from_secs(61), false);
        assert_eq!(c.active(), Duration::from_secs(2));
        // The computer slept for an hour between two ticks: at most 5 s count.
        c.tick(t0 + Duration::from_secs(61 + 3600));
        assert_eq!(c.active(), Duration::from_secs(7));
    }

    #[test]
    fn stall_is_measured_in_active_time() {
        let t0 = Instant::now();
        let mut c = ActiveClock::new(t0, Duration::from_secs(5));
        c.tick(t0 + Duration::from_secs(3));
        c.note_activity();
        c.tick(t0 + Duration::from_secs(5));
        assert_eq!(c.quiet_for(), Duration::from_secs(2));
    }

    #[test]
    fn long_lines_are_capped_and_split_correctly() {
        let data = format!("{}\nshort\n\nlast", "x".repeat(20_000));
        let mut r = BufReader::with_capacity(16, data.as_bytes());
        let mut out = Vec::new();
        assert!(read_line_capped(&mut r, &mut out, 100).unwrap() > 20_000);
        assert_eq!(out.len(), 100);
        out.clear();
        read_line_capped(&mut r, &mut out, 100).unwrap();
        assert_eq!(out, b"short\n");
        out.clear();
        read_line_capped(&mut r, &mut out, 100).unwrap();
        assert_eq!(out, b"\n");
        out.clear();
        read_line_capped(&mut r, &mut out, 100).unwrap();
        assert_eq!(out, b"last");
        out.clear();
        assert_eq!(read_line_capped(&mut r, &mut out, 100).unwrap(), 0);
    }

    #[test]
    fn durations_read_plainly() {
        assert_eq!(human_duration(Duration::from_secs(1)), "1 second");
        assert_eq!(human_duration(Duration::from_secs(2)), "2 seconds");
        assert_eq!(human_duration(Duration::from_secs(300)), "5 minutes");
        assert_eq!(human_duration(Duration::from_secs(3600)), "1 hour");
        assert_eq!(
            human_duration(Duration::from_secs(5400)),
            "1 hour 30 minutes"
        );
    }

    #[test]
    fn log_text_is_cleaned() {
        assert_eq!(clean_log("a\u{1b}[31mb\tc\u{7}"), "a[31mb\tc");
        assert_eq!(clean_log(&"y".repeat(5000)).len(), MAX_LOG_CHARS);
    }
}
