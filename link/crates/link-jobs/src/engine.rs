//! The job protocol between one pair of computers (SPEC 5.2 to 5.5 and 5.7, SPEC
//! 8.1, SPEC 2.7; BUILD-PLAN M7 "Dispatch and return", "Sleep rules",
//! "Credentials").
//!
//! One [`Engine`] per paired computer drives both directions at once (SPEC 5.6):
//! the jobs this computer sends to the other, and the jobs it runs for the other.
//! It is generic over two small interfaces so it can be tested with nothing but
//! memory, and wired to the real thing by the agent:
//!
//! - [`PeerLink`]: send a [`Msg`], receive [`LinkEvent`]s, and move a folder to or
//!   from the other computer (the agent implements it on `link-core` and
//!   `link-transfer`; [`memory`] has an in-memory pair for tests and demos).
//! - [`Executor`]: run a job of a type in a folder with limits, report progress,
//!   log lines and the outcome, obey cancel, pause and resume (the execution side,
//!   `crate::runner`, implements it).
//!
//! Everything else it needs (Premium, the open-to-jobs settings, the system state,
//! the reports, credentials, the "ask me" card) comes through [`Environment`];
//! [`FixedEnvironment`] is a settable one.
//!
//! What it does, in SPEC order:
//! - **Offer** (SPEC 4.4): the requester filters by the other's capability report
//!   ([`crate::checks::peer_can_run`]), sends `JobOffer`, and counts no answer in
//!   30 s as declined (`no_reply`). The worker runs [`crate::checks::check_offer`],
//!   asks the person if "ask me" is on, and answers `JobAccept` (resources held
//!   60 s), `JobQueued` (position and estimate) or `JobDecline`. Offers are
//!   rate-limited per peer.
//! - **Dispatch** (SPEC 5.2): the inputs go with [`PeerLink::send_folder`]; when
//!   they are verified the requester sends `JobStart`.
//! - **Running** (SPEC 5.3): the worker runs the job through the [`Executor`],
//!   sends `JobProgress`, `JobLog` and a `JobHeartbeat` every 10 s.
//! - **Result** (SPEC 5.4): `JobResult`, the result folder, `ResultAck`, then the
//!   worker deletes the job folder. A result the requester never collects is
//!   deleted after 7 days (configurable) and the deletion is written to the journal.
//! - **Cancel** (SPEC 5.5): from either side at any time; partial files are deleted
//!   on both sides and both lists say who cancelled and why.
//! - **Restarts** (SPEC 5.7): every state change is journaled; after a restart the
//!   journal is replayed, and after every reconnect both sides compare journals
//!   (`JournalSync`) and continue. A repeated or out-of-order message changes
//!   nothing (sequence numbers per job).
//! - **Sleep** (SPEC 8.1): a sleeping worker pauses the job; a sleeping requester
//!   leaves it running and its result held; waiting does not count as run time.
//! - **Premium lapse** (SPEC 2.7): running jobs and transfers on the way finish;
//!   jobs offered, queued or accepted but not started are cancelled `not_entitled`.
//! - **Credentials** (SPEC 6.5, BUILD-PLAN 3.2): named in the offer, never sent; a
//!   `CredentialGrant` is refused and its bytes wiped.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_proto::{
    CapabilityReport, FailReason, JobId, JobOffer, JobSize, JobState, Msg, Param, Requirements,
    ResourceReport, Side, TransferId, TransferPurpose,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::conditions::{OpenSettings, SystemState};
use crate::offers::SharedLedger;
use crate::state::JobLists;

#[path = "dispatch/actor.rs"]
mod actor;
pub use actor::{MAX_JOB_SECS, resolve_time_limit};
#[path = "dispatch/folders.rs"]
pub mod folders;
#[path = "dispatch/memory.rs"]
pub mod memory;

/// "Evani Premium has ended..." (SPEC 2.7).
pub const PREMIUM_ENDED: &str =
    "Evani Premium has ended. The running job will finish. New jobs need Premium.";

// ---------------------------------------------------------------------------
// The link
// ---------------------------------------------------------------------------

/// Why the link went down (SPEC 8, 8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DownCause {
    /// Keep-alive silence, network change, the other computer vanished.
    Offline,
    /// The other computer said it is going to sleep (`Goodbye (sleeping)`).
    Asleep,
    /// The other computer is quitting.
    Quitting,
    /// The other computer is updating.
    Updating,
}

/// What the link tells the engine.
// `Msg` is the big variant; each event is moved once, so boxing buys nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum LinkEvent {
    /// The link is up and the handshake passed (SPEC 3.1). `peer_version` is the
    /// other computer's app version from its `Hello`; `relayed` = the path goes
    /// through a relay.
    Up { peer_version: String, relayed: bool },
    /// The link is down.
    Down { cause: DownCause },
    /// The path changed (SPEC 6.3: "direct only" jobs pause while relayed).
    Path { relayed: bool },
    /// A message from the other computer.
    Msg(Msg),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("The other computer isn't connected.")]
    Down,
    #[error("The message couldn't be sent: {0}")]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    #[error("The connection dropped during the transfer.")]
    LinkDown,
    #[error("The other computer refused the files: {0}")]
    Declined(String),
    #[error("The transfer failed: {0}")]
    Failed(String),
}

/// Progress of one transfer, written by the [`PeerLink`] implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Meter {
    /// The manifest was exchanged: files are on the way.
    pub started: bool,
    /// Bytes verified so far.
    pub done: u64,
    /// Bytes in the whole transfer.
    pub total: u64,
}

/// The link to one other computer, as the engine needs it.
///
/// Rules for implementations: `recv` returns `None` only when the link object is
/// finished for good; every message of one job must arrive in the order it was
/// sent (send them on one ordered stream, SPEC 1.5 "one two-way stream per
/// job"), or the sequence check drops late ones; a transfer future that is
/// dropped must stop writing at once, so the engine can delete partial files.
pub trait PeerLink: Send + Sync + 'static {
    /// Send one message. Fails at once when the link is down.
    fn send(&self, msg: Msg) -> impl Future<Output = Result<(), LinkError>> + Send;

    /// The next event from the link.
    fn recv(&self) -> impl Future<Output = Option<LinkEvent>> + Send;

    /// Send every file under `folder` as transfer `transfer` for `purpose`
    /// (`JobInputs` or `JobResult`). Resolves when the other side has verified every
    /// file (`TransferComplete`, SPEC 6.4). Called again after a reconnect: the
    /// implementation resumes from verified chunks.
    fn send_folder(
        &self,
        transfer: TransferId,
        purpose: TransferPurpose,
        folder: PathBuf,
        meter: watch::Sender<Meter>,
    ) -> impl Future<Output = Result<(), TransferError>> + Send;

    /// Receive the transfer for `purpose` into `into`, verifying every file.
    /// `expect` is the transfer ID if the other side announced it. Resolves with
    /// the transfer's ID when every file is verified.
    fn receive_folder(
        &self,
        expect: Option<TransferId>,
        purpose: TransferPurpose,
        into: PathBuf,
        meter: watch::Sender<Meter>,
    ) -> impl Future<Output = Result<TransferId, TransferError>> + Send;
}

// ---------------------------------------------------------------------------
// The executor
// ---------------------------------------------------------------------------

/// Limits a job runs under (SPEC 5.3), already reduced to this computer's own
/// shares (the worker never takes the requester's word for them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExecLimits {
    /// Run time, not counting time paused (SPEC 8.1).
    pub time_limit: Duration,
    pub memory_bytes: u64,
    /// The job's whole folder, inputs included.
    pub disk_bytes: u64,
    /// `disk_bytes` is the owner's "Disk space for jobs, at most" setting (it was
    /// smaller than what the job asked for), so a disk stop names the setting.
    pub disk_from_setting: bool,
    pub vram_bytes: u64,
    /// CPU rate cap from the open-to-jobs share.
    pub cpu_percent: u8,
}

/// What the engine asks the executor to run.
#[derive(Debug)]
pub struct ExecSpec {
    pub job: JobId,
    pub job_type: String,
    pub params: Vec<Param>,
    /// The verified inputs (read only for the job).
    pub inputs: PathBuf,
    /// The job's own working folder.
    pub work: PathBuf,
    /// Where the job writes its result; this folder is sent back.
    pub result: PathBuf,
    pub limits: ExecLimits,
    /// `true` after a restart: carry on from the last checkpoint.
    pub resume: bool,
    /// Cancel, pause and resume. When it closes (the engine stopped), stop the job.
    pub commands: mpsc::UnboundedReceiver<ExecCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecCommand {
    /// Stop the job and its whole process tree (SPEC 5.5).
    Cancel,
    /// Freeze the job; its time limit stops counting (SPEC 8.1).
    Pause,
    Resume,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExecEvent {
    Progress { permille: u16, note: String },
    Log(Vec<String>),
    Finished(ExecOutcome),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExecOutcome {
    Succeeded {
        exit_code: Option<i32>,
        summary: String,
    },
    Failed {
        reason: FailReason,
        message: String,
        last_log: Vec<String>,
    },
    /// Stopped because the engine sent [`ExecCommand::Cancel`].
    Cancelled,
}

/// Runs jobs on this computer (the execution side implements it).
pub trait Executor: Send + Sync + 'static {
    /// Whether this computer can run the offered job: a known type and valid
    /// parameters. `Err` is a plain sentence (declined `missing_capability`).
    fn check(&self, offer: &JobOffer) -> Result<(), String>;

    /// Whether a job of this type carries on after a restart (from a checkpoint),
    /// or must be marked failed (SPEC 8 "A job whose process died restarts from its
    /// last checkpoint, or is marked failed if it cannot").
    fn resumable(&self, job_type: &str) -> bool;

    /// The run time this job type gets when the requester names no limit and
    /// gives no estimate (blender 12 h, ...). `None`: not known, the engine uses
    /// one hour. The engine still holds it to [`MAX_JOB_SECS`].
    fn default_time_limit(&self, _job_type: &str) -> Option<Duration> {
        None
    }

    /// Start the job. The events end with one [`ExecEvent::Finished`].
    fn start(
        &self,
        spec: ExecSpec,
    ) -> impl Future<Output = Result<mpsc::Receiver<ExecEvent>, String>> + Send;
}

// ---------------------------------------------------------------------------
// The environment
// ---------------------------------------------------------------------------

/// Both Premium claims, as `link-entitlement` judges them now (SPEC 2.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Premium {
    pub own: bool,
    pub peer: bool,
}

impl Premium {
    pub fn both(&self) -> bool {
        self.own && self.peer
    }
}

/// A boxed future for the "ask me" card.
pub type AskFuture = Pin<Box<dyn Future<Output = Option<bool>> + Send>>;

/// Everything else the engine reads. Called often (about once a second): cache
/// slow facts.
pub trait Environment: Send + Sync + 'static {
    fn premium(&self) -> Premium;
    fn open_settings(&self) -> OpenSettings;
    fn system_state(&self) -> SystemState;
    fn capabilities(&self) -> CapabilityReport;
    /// The live report (SPEC 4.3). `disk_free_bytes` already reduced to the
    /// person's disk cap ([`crate::reports::ResourceSampler`] does that). The engine
    /// fills in the job counts and the open flag.
    fn resources(&self) -> ResourceReport;
    /// Whether this computer holds the named credential in its key store (SPEC 6.5).
    fn holds_credential(&self, name: &str) -> bool;
    /// Show the "ask me" card (SPEC 4.1). `Some(true)` = yes, `Some(false)` = no,
    /// `None` = no answer. The engine stops waiting after `Timings::ask_timeout`.
    fn ask_user(&self, from: &str, offer: &JobOffer) -> AskFuture;
}

/// How [`FixedEnvironment`] answers the "ask me" card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskPolicy {
    Yes,
    No,
    /// Never answers (the engine's timeout decides).
    Silent,
}

/// The state behind [`FixedEnvironment`].
#[derive(Debug, Clone)]
pub struct FixedState {
    pub premium: Premium,
    pub settings: OpenSettings,
    pub system: SystemState,
    pub caps: CapabilityReport,
    pub resources: ResourceReport,
    pub credentials: Vec<String>,
    pub ask: AskPolicy,
}

/// An [`Environment`] whose answers are set by hand: for tests, demos and the
/// `diag` commands.
#[derive(Debug)]
pub struct FixedEnvironment {
    state: Mutex<FixedState>,
}

impl FixedEnvironment {
    pub fn new(state: FixedState) -> Self {
        FixedEnvironment {
            state: Mutex::new(state),
        }
    }

    /// Change the state.
    pub fn update(&self, f: impl FnOnce(&mut FixedState)) {
        let mut g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g);
    }

    pub fn get(&self) -> FixedState {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Environment for FixedEnvironment {
    fn premium(&self) -> Premium {
        self.get().premium
    }
    fn open_settings(&self) -> OpenSettings {
        self.get().settings
    }
    fn system_state(&self) -> SystemState {
        self.get().system
    }
    fn capabilities(&self) -> CapabilityReport {
        self.get().caps
    }
    fn resources(&self) -> ResourceReport {
        self.get().resources
    }
    fn holds_credential(&self, name: &str) -> bool {
        self.get().credentials.iter().any(|c| c == name)
    }
    fn ask_user(&self, _from: &str, _offer: &JobOffer) -> AskFuture {
        let policy = self.get().ask;
        Box::pin(async move {
            match policy {
                AskPolicy::Yes => Some(true),
                AskPolicy::No => Some(false),
                AskPolicy::Silent => std::future::pending().await,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Configuration, events, requests
// ---------------------------------------------------------------------------

/// The engine's timers. Defaults are the spec's (proposed) values; tests shorten
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    /// SPEC 4.4: no answer to an offer in 30 s counts as declined.
    pub offer_timeout: Duration,
    /// SPEC 4.4: resources reserved for 60 s after accepting.
    pub reservation: Duration,
    /// SPEC 5.3: a heartbeat every 10 s.
    pub heartbeat: Duration,
    /// SPEC 5.4: an uncollected result is kept 7 days.
    pub retention: Duration,
    /// How long the "ask me" card waits (under the requester's 30 s).
    pub ask_timeout: Duration,
    /// Ended jobs stay in the lists this long.
    pub history: Duration,
    /// How often timers are checked.
    pub tick: Duration,
    /// How often Premium, the open state and the reports are looked at.
    pub check_every: Duration,
    /// SPEC 4.3 pacing of the live report.
    pub report_min_gap: Duration,
    pub report_max_gap: Duration,
    /// How long a cancelled job's process gets to stop before its folder is
    /// deleted anyway.
    pub cancel_grace: Duration,
    /// Extra run time allowed over a job's time limit before the engine itself
    /// stops it (the executor enforces the limit first).
    pub time_limit_grace: Duration,
    /// Attempts at a transfer while the link stays up.
    pub transfer_attempts: u32,
}

impl Default for Timings {
    fn default() -> Self {
        Timings {
            offer_timeout: Duration::from_secs(30),
            reservation: Duration::from_secs(60),
            heartbeat: Duration::from_secs(10),
            retention: Duration::from_secs(7 * 24 * 3600),
            ask_timeout: Duration::from_secs(25),
            history: Duration::from_secs(30 * 24 * 3600),
            tick: Duration::from_millis(250),
            check_every: Duration::from_secs(1),
            report_min_gap: Duration::from_secs(2),
            report_max_gap: Duration::from_secs(15),
            cancel_grace: Duration::from_secs(10),
            time_limit_grace: Duration::from_secs(30),
            transfer_attempts: 3,
        }
    }
}

/// One engine's settings.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// This computer's name, for sentences.
    pub my_name: String,
    /// The other computer's name.
    pub peer_name: String,
    /// A stable, folder-safe ID for the other computer (for example the first 16
    /// hex characters of its device key): letters, digits, `-` and `_`, 1 to 64.
    pub peer_id: String,
    /// This computer's app version (SPEC 3.2).
    pub my_version: String,
    /// The per-user data folder. Jobs live in `<data_dir>/jobs/`.
    pub data_dir: PathBuf,
    pub timings: Timings,
    /// Send the capability report, the open state and the paced live report on
    /// this link (SPEC 4.2, 4.3). Off if the agent sends them itself.
    pub send_reports: bool,
    /// Offers taken from this peer: a burst, then one per interval.
    pub offer_burst: u32,
    pub offer_every: Duration,
}

impl EngineConfig {
    pub fn new(
        my_name: &str,
        peer_name: &str,
        peer_id: &str,
        my_version: &str,
        data_dir: &Path,
    ) -> Self {
        EngineConfig {
            my_name: my_name.into(),
            peer_name: peer_name.into(),
            peer_id: peer_id.into(),
            my_version: my_version.into(),
            data_dir: data_dir.into(),
            timings: Timings::default(),
            send_reports: true,
            offer_burst: 10,
            offer_every: Duration::from_secs(6),
        }
    }
}

/// Something the person may want to know (for the UI and the log).
#[derive(Debug, Clone, PartialEq)]
pub struct EngineEvent {
    pub job: Option<JobId>,
    pub role: Option<Side>,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    /// A job moved. `line` is the new status line.
    State {
        from: JobState,
        to: JobState,
        line: String,
    },
    Progress {
        permille: u16,
        note: String,
    },
    Log {
        lines: Vec<String>,
    },
    /// A job's folder was deleted (cancel, failure, delivered result, expiry).
    FolderRemoved {
        path: PathBuf,
    },
    /// A job's folder could not be deleted; it is tried again at the next start.
    FolderNotRemoved {
        path: PathBuf,
        error: String,
    },
    /// Worker: the result is ready but the requester is away; it is held.
    ResultHeld,
    /// Worker: an uncollected result was deleted after the retention period; the
    /// deletion is in the journal (SPEC 5.4).
    ResultExpired {
        message: String,
    },
    /// Requester: the checked result is in `dir`.
    ResultReady {
        dir: PathBuf,
    },
    /// A credential grant arrived and was refused (off in 1.0).
    CredentialGrantRefused {
        name: String,
    },
    /// SPEC 2.7.
    PremiumEnded {
        message: String,
    },
    /// The other computer's capability report arrived.
    PeerCapabilities,
    /// Journals were compared after a reconnect.
    Synced,
    /// A plain sentence about the other computer ("Omen is asleep...").
    Notice {
        message: String,
    },
}

/// How long a new job waits for the other computer's first capability report.
const REPORT_WAIT: Duration = Duration::from_secs(10);

/// What the requester asks to run (BUILD-PLAN M7; SPEC 4.4 offer fields).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobRequest {
    pub job_type: String,
    pub title: String,
    pub params: Vec<Param>,
    pub requirements: Requirements,
    /// The input folder (never changed or deleted by Evani.Link). `None` = no
    /// inputs.
    pub inputs: Option<PathBuf>,
    pub expected_result_bytes: u64,
    pub expected_secs: u64,
    pub deadline_unix: Option<u64>,
    /// Credentials by name only (SPEC 6.5).
    pub credentials: Vec<String>,
    pub direct_only: bool,
    /// 0 = not asked: three times `expected_secs` plus five minutes if that is
    /// set, else the job type's own default on the worker (blender 12 h, others
    /// 1 h). Whatever is asked, the worker holds it to [`MAX_JOB_SECS`].
    pub time_limit_secs: u64,
    /// 0 = the job's RAM requirement (the worker caps it at its share either way).
    pub memory_limit_bytes: u64,
    pub disk_limit_bytes: u64,
    pub vram_limit_bytes: u64,
}

/// Why a job could not be sent. Every message is a plain sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubmitError {
    #[error("{0} isn't connected right now.")]
    NotConnected(String),
    #[error("Evani.Link needs Evani Premium on both computers to send jobs.")]
    NotEntitled,
    #[error("{0} runs a different version of Evani.Link. Jobs wait until both match.")]
    VersionMismatch(String),
    #[error("{0} hasn't said yet what it can run. Try again in a moment.")]
    NoReport(String),
    #[error("{0}")]
    CantRun(String),
    #[error("Too many jobs were sent in a short time. Try again in a minute.")]
    TooMany,
    #[error("The input folder can't be read: {0}")]
    Inputs(String),
    #[error("{0}")]
    BadJob(String),
    #[error("Evani.Link couldn't save the job: {0}")]
    Journal(String),
    #[error("The job engine has stopped.")]
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error("There is no such job.")]
    NoSuchJob,
    #[error("That job has already ended.")]
    AlreadyEnded,
    #[error("The job engine has stopped.")]
    Stopped,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("The other computer's ID can only hold letters, digits, - and _.")]
    BadPeerId,
    #[error(transparent)]
    Journal(#[from] crate::journal::JournalError),
}

// The submit request is the big variant; commands are moved once into the actor.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Command {
    Submit {
        req: JobRequest,
        size: JobSize,
        reply: oneshot::Sender<Result<JobId, SubmitError>>,
    },
    Cancel {
        role: Side,
        job: JobId,
        reason: String,
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Lists {
        reply: oneshot::Sender<JobLists>,
    },
    Sleep {
        reply: oneshot::Sender<()>,
    },
    Refresh {
        reply: oneshot::Sender<()>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Starts engines.
pub struct Engine;

impl Engine {
    /// Start the engine for one peer: replays the journal, then runs until
    /// [`EngineHandle::shutdown`]. `ledger` is shared by every peer's engine on
    /// this computer ([`crate::offers::shared_ledger`]).
    pub fn spawn<L: PeerLink, X: Executor>(
        cfg: EngineConfig,
        link: L,
        exec: X,
        env: Arc<dyn Environment>,
        ledger: SharedLedger,
    ) -> Result<EngineHandle, StartError> {
        if cfg.peer_id.is_empty()
            || cfg.peer_id.len() > 64
            || !cfg
                .peer_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(StartError::BadPeerId);
        }
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (events, _) = broadcast::channel(1024);
        let actor = actor::Actor::new(
            cfg,
            Arc::new(link),
            Arc::new(exec),
            env,
            ledger,
            events.clone(),
        )?;
        let task = tokio::spawn(actor.run(cmd_rx));
        Ok(EngineHandle {
            cmd: cmd_tx,
            events,
            task: Some(task),
        })
    }
}

/// Talks to a running engine.
pub struct EngineHandle {
    cmd: mpsc::Sender<Command>,
    events: broadcast::Sender<EngineEvent>,
    task: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// Send a job to the other computer. Returns its job ID once the offer is out.
    pub async fn submit(&self, req: JobRequest) -> Result<JobId, SubmitError> {
        let inputs = req.inputs.clone();
        let (bytes, files) = match inputs {
            Some(dir) => tokio::task::spawn_blocking(move || folders::measure(&dir))
                .await
                .map_err(|e| SubmitError::Inputs(e.to_string()))?
                .map_err(|e| SubmitError::Inputs(e.to_string()))?,
            None => (0, 0),
        };
        let size = JobSize {
            input_bytes: bytes,
            input_files: files,
            result_bytes: req.expected_result_bytes,
        };
        // The other computer sends what it can run right after the link comes up;
        // a job sent in that first moment waits for it instead of failing.
        let waited_until = tokio::time::Instant::now() + REPORT_WAIT;
        loop {
            let (reply, rx) = oneshot::channel();
            self.cmd
                .send(Command::Submit {
                    req: req.clone(),
                    size: size.clone(),
                    reply,
                })
                .await
                .map_err(|_| SubmitError::Stopped)?;
            match rx.await.map_err(|_| SubmitError::Stopped)? {
                Err(SubmitError::NoReport(_)) if tokio::time::Instant::now() < waited_until => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                other => return other,
            }
        }
    }

    /// Cancel a job in either list (SPEC 5.5). `reason` is shown on both computers.
    pub async fn cancel(&self, role: Side, job: JobId, reason: &str) -> Result<(), EngineError> {
        let (reply, rx) = oneshot::channel();
        self.cmd
            .send(Command::Cancel {
                role,
                job,
                reason: reason.into(),
                reply,
            })
            .await
            .map_err(|_| EngineError::Stopped)?;
        rx.await.map_err(|_| EngineError::Stopped)?
    }

    /// Both job lists (SPEC 5.6).
    pub async fn lists(&self) -> Result<JobLists, EngineError> {
        let (reply, rx) = oneshot::channel();
        self.cmd
            .send(Command::Lists { reply })
            .await
            .map_err(|_| EngineError::Stopped)?;
        rx.await.map_err(|_| EngineError::Stopped)
    }

    /// Events for the UI and the log.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    /// The OS says this computer is about to sleep (SPEC 8.1): transfers stop at
    /// once and the journal is saved. Send `Goodbye (sleeping)` after this returns.
    pub async fn going_to_sleep(&self) -> Result<(), EngineError> {
        let (reply, rx) = oneshot::channel();
        self.cmd
            .send(Command::Sleep { reply })
            .await
            .map_err(|_| EngineError::Stopped)?;
        rx.await.map_err(|_| EngineError::Stopped)
    }

    /// Look at Premium, the open-to-jobs settings and the system state now (for
    /// example right after the person changed a setting).
    pub async fn refresh(&self) -> Result<(), EngineError> {
        let (reply, rx) = oneshot::channel();
        self.cmd
            .send(Command::Refresh { reply })
            .await
            .map_err(|_| EngineError::Stopped)?;
        rx.await.map_err(|_| EngineError::Stopped)
    }

    /// Save the journal and stop. Jobs carry on after the next start (SPEC 5.7).
    pub async fn shutdown(mut self) {
        let (reply, rx) = oneshot::channel();
        if self.cmd.send(Command::Shutdown { reply }).await.is_ok() {
            let _ = rx.await;
        }
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }

    /// Stop at once without writing anything more, as a crash would (tests).
    pub fn abort(mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// A new random job or transfer ID.
pub(crate) fn random_id() -> [u8; 16] {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // No OS randomness: fall back to the clock and a counter (IDs only need to
        // be unique to this requester, SPEC 5.6).
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let t = crate::journal::now_ms();
        b[..8].copy_from_slice(&t.to_le_bytes());
        b[8..].copy_from_slice(&n.to_le_bytes());
    }
    b
}
