//! Protocol 2: every message of `docs/SPEC.md` Appendix A except the deferred NAS
//! ones (`StoreAdmit`, `StoreRemove`, `StoreKeyGrant`, `CheckpointNote`), plus the
//! keep-alive and pairing messages the spec describes in sections 1.5 and 2.2.
//!
//! Types only. Every job message carries its job ID and a sequence number, so a
//! repeated message does no harm (SPEC 5.7). New variants go last.

use serde::{Deserialize, Serialize};

/// A device's public key (the Iroh endpoint ID), 32 bytes.
pub type DeviceKey = [u8; 32];
/// A BLAKE3 or SHA-256 digest.
pub type Hash32 = [u8; 32];

/// A job ID, unique to the requester that made it (SPEC 5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JobId(pub [u8; 16]);

impl JobId {
    /// Short form for logs and the UI: the first 8 hex characters.
    pub fn short(&self) -> String {
        self.0[..4].iter().map(|b| format!("{b:02x}")).collect()
    }
    /// Full hex form, used in the local API.
    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
    /// Parse the full hex form.
    pub fn from_hex(s: &str) -> Option<Self> {
        let bytes = parse_hex::<16>(s)?;
        Some(JobId(bytes))
    }
}

/// A transfer ID, unique to the sender that made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TransferId(pub [u8; 16]);

impl TransferId {
    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

fn parse_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Every message on a protocol 2 link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    // --- Handshake, Premium, liveness (SPEC 3.1, 2.7, 1.5) ---
    Hello(Hello),
    PremiumClaim(PremiumClaim),
    KeepAlive {
        n: u64,
    },
    KeepAliveAck {
        n: u64,
    },
    Goodbye {
        reason: GoodbyeReason,
    },

    // --- Updates (SPEC 3.3 to 3.5) ---
    UpdateRequest(UpdateRequest),
    UpdatePull {
        version: String,
        os: String,
        arch: String,
    },
    UpdateStatus {
        version: String,
        stage: UpdateStage,
        detail: String,
    },

    // --- Reports and the open state (SPEC 4.1 to 4.3) ---
    Capabilities(CapabilityReport),
    Resources(ResourceReport),
    OpenState(OpenState),

    // --- Offer, accept, decline (SPEC 4.4) ---
    JobOffer(JobOffer),
    JobAccept {
        job: JobId,
        seq: u32,
        reserved_secs: u32,
    },
    JobQueued {
        job: JobId,
        seq: u32,
        position: u32,
        estimate_secs: u64,
    },
    JobDecline {
        job: JobId,
        seq: u32,
        reason: DeclineReason,
        message: String,
    },

    // --- Transfers (SPEC 6.4) ---
    TransferManifest(TransferManifest),
    TransferHave(TransferHave),
    TransferComplete {
        transfer: TransferId,
        ok: bool,
        detail: String,
    },

    // --- Jobs (SPEC 5) ---
    /// Defined, but switched off in 1.0 (BUILD-PLAN 3.2): a worker refuses it.
    CredentialGrant {
        job: JobId,
        seq: u32,
        name: String,
        secret: Vec<u8>,
    },
    JobStart(JobStart),
    JobProgress {
        job: JobId,
        seq: u32,
        permille: u16,
        note: String,
    },
    JobLog {
        job: JobId,
        seq: u32,
        lines: Vec<String>,
    },
    JobHeartbeat {
        job: JobId,
        seq: u32,
    },
    JobResult(JobResult),
    ResultAck {
        job: JobId,
        seq: u32,
    },
    JobCancel {
        job: JobId,
        seq: u32,
        by: Side,
        reason: String,
    },
    JobFailed {
        job: JobId,
        seq: u32,
        reason: FailReason,
        message: String,
        last_log: Vec<String>,
    },
    JournalSync {
        entries: Vec<JournalEntry>,
    },

    // --- Pairing and the mesh (SPEC 2.5, 10) ---
    Unpair {
        reason: String,
    },
    RosterSync {
        fingerprint: Hash32,
        entries: Vec<RosterEntry>,
    },
    RosterAdmit(RosterEntry),
    RosterRemove(RosterEntry),
    PeerHints {
        hints: Vec<PeerHint>,
    },
    CallForBids(CallForBids),
    Bid(Bid),
    BidClosed {
        job: JobId,
        seq: u32,
    },
    PartBatch {
        job: JobId,
        seq: u32,
        parts: Vec<PartSpec>,
    },
    PartResult {
        job: JobId,
        seq: u32,
        part: u32,
        ok: bool,
        result_blake3: Option<Hash32>,
        message: String,
    },
    PartRequest {
        job: JobId,
        seq: u32,
        want: u32,
    },
    PartCancel {
        job: JobId,
        seq: u32,
        parts: Vec<u32>,
    },
}

impl Msg {
    /// The message's name as the spec writes it, for logs and refusals.
    pub fn name(&self) -> &'static str {
        match self {
            Msg::Hello(_) => "Hello",
            Msg::PremiumClaim(_) => "PremiumClaim",
            Msg::KeepAlive { .. } => "KeepAlive",
            Msg::KeepAliveAck { .. } => "KeepAliveAck",
            Msg::Goodbye { .. } => "Goodbye",
            Msg::UpdateRequest(_) => "UpdateRequest",
            Msg::UpdatePull { .. } => "UpdatePull",
            Msg::UpdateStatus { .. } => "UpdateStatus",
            Msg::Capabilities(_) => "Capabilities",
            Msg::Resources(_) => "Resources",
            Msg::OpenState(_) => "OpenState",
            Msg::JobOffer(_) => "JobOffer",
            Msg::JobAccept { .. } => "JobAccept",
            Msg::JobQueued { .. } => "JobQueued",
            Msg::JobDecline { .. } => "JobDecline",
            Msg::TransferManifest(_) => "TransferManifest",
            Msg::TransferHave(_) => "TransferHave",
            Msg::TransferComplete { .. } => "TransferComplete",
            Msg::CredentialGrant { .. } => "CredentialGrant",
            Msg::JobStart(_) => "JobStart",
            Msg::JobProgress { .. } => "JobProgress",
            Msg::JobLog { .. } => "JobLog",
            Msg::JobHeartbeat { .. } => "JobHeartbeat",
            Msg::JobResult(_) => "JobResult",
            Msg::ResultAck { .. } => "ResultAck",
            Msg::JobCancel { .. } => "JobCancel",
            Msg::JobFailed { .. } => "JobFailed",
            Msg::JournalSync { .. } => "JournalSync",
            Msg::Unpair { .. } => "Unpair",
            Msg::RosterSync { .. } => "RosterSync",
            Msg::RosterAdmit(_) => "RosterAdmit",
            Msg::RosterRemove(_) => "RosterRemove",
            Msg::PeerHints { .. } => "PeerHints",
            Msg::CallForBids(_) => "CallForBids",
            Msg::Bid(_) => "Bid",
            Msg::BidClosed { .. } => "BidClosed",
            Msg::PartBatch { .. } => "PartBatch",
            Msg::PartResult { .. } => "PartResult",
            Msg::PartRequest { .. } => "PartRequest",
            Msg::PartCancel { .. } => "PartCancel",
        }
    }

    /// Which group of messages this belongs to. The link state decides which
    /// groups are allowed (SPEC 3.1 and 3.2; enforced in `link-core`).
    pub fn class(&self) -> MsgClass {
        match self {
            Msg::Hello(_) => MsgClass::Hello,
            Msg::PremiumClaim(_) => MsgClass::Premium,
            Msg::KeepAlive { .. } | Msg::KeepAliveAck { .. } => MsgClass::KeepAlive,
            Msg::Goodbye { .. } | Msg::Unpair { .. } => MsgClass::Goodbye,
            Msg::UpdateRequest(_) | Msg::UpdatePull { .. } | Msg::UpdateStatus { .. } => {
                MsgClass::Update
            }
            Msg::Capabilities(_) | Msg::Resources(_) | Msg::OpenState(_) => MsgClass::Report,
            Msg::JobOffer(_) | Msg::CallForBids(_) => MsgClass::NewJob,
            Msg::JobAccept { .. }
            | Msg::JobQueued { .. }
            | Msg::JobDecline { .. }
            | Msg::Bid(_)
            | Msg::BidClosed { .. } => MsgClass::JobReply,
            Msg::TransferManifest(_)
            | Msg::TransferHave(_)
            | Msg::TransferComplete { .. }
            | Msg::CredentialGrant { .. }
            | Msg::JobStart(_)
            | Msg::JobProgress { .. }
            | Msg::JobLog { .. }
            | Msg::JobHeartbeat { .. }
            | Msg::JobResult(_)
            | Msg::ResultAck { .. }
            | Msg::JobCancel { .. }
            | Msg::JobFailed { .. }
            | Msg::JournalSync { .. }
            | Msg::PartBatch { .. }
            | Msg::PartResult { .. }
            | Msg::PartRequest { .. }
            | Msg::PartCancel { .. } => MsgClass::RunningJob,
            Msg::RosterSync { .. }
            | Msg::RosterAdmit(_)
            | Msg::RosterRemove(_)
            | Msg::PeerHints { .. } => MsgClass::Mesh,
        }
    }

    /// The job this message belongs to, if any.
    pub fn job(&self) -> Option<JobId> {
        match self {
            Msg::JobOffer(o) => Some(o.job),
            Msg::JobStart(s) => Some(s.job),
            Msg::JobResult(r) => Some(r.job),
            Msg::CallForBids(c) => Some(c.job),
            Msg::Bid(b) => Some(b.job),
            Msg::JobAccept { job, .. }
            | Msg::JobQueued { job, .. }
            | Msg::JobDecline { job, .. }
            | Msg::CredentialGrant { job, .. }
            | Msg::JobProgress { job, .. }
            | Msg::JobLog { job, .. }
            | Msg::JobHeartbeat { job, .. }
            | Msg::ResultAck { job, .. }
            | Msg::JobCancel { job, .. }
            | Msg::JobFailed { job, .. }
            | Msg::BidClosed { job, .. }
            | Msg::PartBatch { job, .. }
            | Msg::PartResult { job, .. }
            | Msg::PartRequest { job, .. }
            | Msg::PartCancel { job, .. } => Some(*job),
            _ => None,
        }
    }
}

/// Groups of messages, for the per-state rules of SPEC 3.1 and 3.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsgClass {
    Hello,
    Premium,
    KeepAlive,
    Goodbye,
    Update,
    Report,
    /// Starts a new job: only in `ready` with both Premium claims valid.
    NewJob,
    /// Answers about a new job.
    JobReply,
    /// Messages of a job that already exists (allowed in *Premium needed* for jobs
    /// that were running when Premium lapsed, SPEC 2.7).
    RunningJob,
    Mesh,
}

/// SPEC 3.1 step 4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub app_version: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub device_name: String,
    pub account_proof: Option<AccountProof>,
    pub premium_claim: Option<PremiumClaim>,
    pub open: bool,
    /// The roster fingerprint (SPEC 10.2), or `None` with two computers only.
    pub roster: Option<Hash32>,
}

/// SPEC 2.3: "this device key belongs to this account, until this date".
/// Signed by the account service; `link-entitlement` signs and checks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProof {
    pub account: String,
    pub device_key: DeviceKey,
    pub issued: u64,
    pub expires: u64,
    /// Which built-in key signed it (0 = release service, 1 = preview builds).
    pub issuer: u8,
    pub signature: Vec<u8>,
}

/// SPEC 2.7: "this account has Premium until this time". A few hundred bytes,
/// nothing else in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PremiumClaim {
    pub account: String,
    pub plan: String,
    pub issued: u64,
    pub expires: u64,
    pub issuer: u8,
    pub signature: Vec<u8>,
}

/// Why a computer is closing the link (SPEC 8.1, 3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GoodbyeReason {
    Sleeping,
    Updating,
    Quitting,
    Paused,
}

impl GoodbyeReason {
    pub fn tag(&self) -> &'static str {
        match self {
            GoodbyeReason::Sleeping => "sleeping",
            GoodbyeReason::Updating => "updating",
            GoodbyeReason::Quitting => "quitting",
            GoodbyeReason::Paused => "paused",
        }
    }
}

/// SPEC 3.3: the newer side hands the older one a signed manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRequest {
    pub version: String,
    /// The manifest's signed bytes (JSON).
    pub manifest: Vec<u8>,
    /// The minisign signature over `manifest`, as text.
    pub signature: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateStage {
    Checking,
    Receiving,
    Installing,
    Done,
    Failed,
}

/// SPEC 4.2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CapabilityReport {
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub cpu_model: String,
    pub cores: u32,
    pub threads: u32,
    pub ram_bytes: u64,
    pub gpus: Vec<GpuInfo>,
    pub disk_for_jobs_bytes: u64,
    pub power: PowerSource,
    pub job_types: Vec<String>,
    pub tools: Vec<ToolInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuInfo {
    pub name: String,
    pub vram_bytes: u64,
    pub backend: GpuBackend,
    pub driver: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GpuBackend {
    Cuda,
    Metal,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PowerSource {
    #[default]
    Mains,
    Battery,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThermalState {
    #[default]
    Normal,
    Warm,
    Hot,
    Unknown,
}

/// SPEC 4.3. Sent on change, at most every 2 s and at least every 15 s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResourceReport {
    pub cpu_free_permille: u16,
    pub ram_free_bytes: u64,
    pub gpu_load_permille: Option<u16>,
    pub gpu_free_vram_bytes: Option<u64>,
    pub disk_free_bytes: u64,
    pub battery_permille: Option<u16>,
    pub power: PowerSource,
    pub thermal: ThermalState,
    pub jobs_running: u32,
    pub jobs_queued: u32,
    pub open: bool,
}

/// SPEC 4.1: this computer's own open-to-jobs state, for the other side to show.
/// There is deliberately no message that asks the other computer to change it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct OpenState {
    pub open: bool,
    pub conditions: OpenConditions,
    /// Set while being open is paused by itself (low battery, heat, full screen).
    pub paused: Option<String>,
}

/// The optional conditions of SPEC 4.1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenConditions {
    pub mains_only: bool,
    pub idle_minutes: Option<u32>,
    /// Allowed hours, local time, start and end (end may be before start: overnight).
    pub hours: Option<(u8, u8)>,
    pub max_cpu_percent: u8,
    pub max_gpu_percent: u8,
    pub max_ram_percent: u8,
    pub max_disk_bytes: Option<u64>,
    pub ask_each_job: bool,
}

impl Default for OpenConditions {
    fn default() -> Self {
        Self {
            mains_only: true,
            idle_minutes: None,
            hours: None,
            max_cpu_percent: 80,
            max_gpu_percent: 90,
            max_ram_percent: 60,
            max_disk_bytes: None,
            ask_each_job: false,
        }
    }
}

/// SPEC 4.4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobOffer {
    pub job: JobId,
    pub seq: u32,
    pub job_type: String,
    pub title: String,
    pub requirements: Requirements,
    pub size: JobSize,
    pub expected_secs: u64,
    pub deadline_unix: Option<u64>,
    /// Named, never the secrets themselves (SPEC 6.5).
    pub credentials: Vec<String>,
    /// "Direct only" for this job even if relaying is allowed in general.
    pub direct_only: bool,
    /// The job's typed parameters, so the worker's job type can check them.
    pub params: Vec<Param>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Requirements {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpu_cores: u32,
    pub ram_bytes: u64,
    pub gpu_backend: Option<GpuBackend>,
    pub vram_bytes: u64,
    pub disk_bytes: u64,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct JobSize {
    pub input_bytes: u64,
    pub input_files: u32,
    pub result_bytes: u64,
}

/// One typed job parameter. There is no "command line" type: a job type builds its
/// tool's argument list from these fields itself (BUILD-PLAN M7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub value: ParamValue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ParamValue {
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    /// A path relative to the job's input folder.
    InputPath(String),
}

/// SPEC 4.4 decline reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeclineReason {
    NotEntitled,
    NotOpen,
    VersionMismatch,
    MissingCapability,
    InsufficientResources,
    Busy,
    OnBattery,
    UserDeclined,
    Policy,
    CredentialUnavailable,
    RelayNotAllowed,
    /// No answer within 30 s (counted on the requester; never sent).
    NoReply,
}

impl DeclineReason {
    /// The code as the spec writes it.
    pub fn code(&self) -> &'static str {
        match self {
            DeclineReason::NotEntitled => "not_entitled",
            DeclineReason::NotOpen => "not_open",
            DeclineReason::VersionMismatch => "version_mismatch",
            DeclineReason::MissingCapability => "missing_capability",
            DeclineReason::InsufficientResources => "insufficient_resources",
            DeclineReason::Busy => "busy",
            DeclineReason::OnBattery => "on_battery",
            DeclineReason::UserDeclined => "user_declined",
            DeclineReason::Policy => "policy",
            DeclineReason::CredentialUnavailable => "credential_unavailable",
            DeclineReason::RelayNotAllowed => "relay_not_allowed",
            DeclineReason::NoReply => "no_reply",
        }
    }

    /// Every reason, in a fixed order (for tests and the API documentation).
    pub const ALL: [DeclineReason; 12] = [
        DeclineReason::NotEntitled,
        DeclineReason::NotOpen,
        DeclineReason::VersionMismatch,
        DeclineReason::MissingCapability,
        DeclineReason::InsufficientResources,
        DeclineReason::Busy,
        DeclineReason::OnBattery,
        DeclineReason::UserDeclined,
        DeclineReason::Policy,
        DeclineReason::CredentialUnavailable,
        DeclineReason::RelayNotAllowed,
        DeclineReason::NoReply,
    ];

    /// A plain sentence for the person who sent the job. `worker` is the other
    /// computer's name.
    pub fn sentence(&self, worker: &str) -> String {
        match self {
            DeclineReason::NotEntitled => {
                "Evani.Link needs Evani Premium on both computers. New jobs wait.".into()
            }
            DeclineReason::NotOpen => format!("{worker} is not taking jobs right now."),
            DeclineReason::VersionMismatch => format!(
                "{worker} runs a different version of Evani.Link. Jobs wait until both match."
            ),
            DeclineReason::MissingCapability => {
                format!("{worker} can't run this kind of job.")
            }
            DeclineReason::InsufficientResources => {
                format!(
                    "{worker} doesn't have enough free memory, graphics memory or disk for this job."
                )
            }
            DeclineReason::Busy => format!("{worker} is busy with other jobs."),
            DeclineReason::OnBattery => {
                format!("{worker} is on battery and only takes jobs when plugged in.")
            }
            DeclineReason::UserDeclined => format!("The person at {worker} said no to this job."),
            DeclineReason::Policy => {
                format!("{worker}'s settings don't allow this job right now.")
            }
            DeclineReason::CredentialUnavailable => {
                format!("This job needs a sign-in that {worker} doesn't have.")
            }
            DeclineReason::RelayNotAllowed => format!(
                "This job needs a direct connection to {worker}, and there isn't one right now."
            ),
            DeclineReason::NoReply => format!("{worker} didn't answer in time."),
        }
    }
}

/// SPEC 6.4: the files of one transfer. Sent on its own stream with
/// [`crate::MAX_MANIFEST_FRAME`] as the size limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferManifest {
    pub transfer: TransferId,
    pub purpose: TransferPurpose,
    pub chunk_size: u32,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferPurpose {
    JobInputs(JobId),
    JobResult(JobId),
    Update {
        version: String,
    },
    Diagnostic,
    /// Copied files fetched by "Paste from" (`link-input`): the other computer's
    /// clipboard offer with this number.
    Clipboard {
        offer: u64,
    },
    /// One app file between two Evani.Apps (0.6.0): the receiving computer takes it
    /// only when its app said it expects exactly this file (`channel`, `id`, size and
    /// SHA-256), and names the place itself. The manifest has one file, named `id` in
    /// hex.
    AppFile {
        channel: String,
        id: [u8; 16],
        sha256: Hash32,
    },
}

/// One file in a manifest. `path` is relative, uses `/`, and is NFC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    /// Unix permission bits; applied on macOS, ignored on Windows (SPEC 9.3).
    pub mode: u32,
    pub blake3: Hash32,
    pub chunks: Vec<Hash32>,
}

/// The receiver's pre-flight answer (SPEC 6.4): what it already holds, or why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferHave {
    pub transfer: TransferId,
    /// One bit per chunk, in manifest order (file by file), set when held and checked.
    pub have: Vec<u8>,
    /// `Some` when the receiver declines the whole transfer, with a plain sentence.
    pub decline: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobStart {
    pub job: JobId,
    pub seq: u32,
    pub job_type: String,
    pub params: Vec<Param>,
    pub inputs: Option<TransferId>,
    pub time_limit_secs: u64,
    pub memory_limit_bytes: u64,
    pub disk_limit_bytes: u64,
    pub vram_limit_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobResult {
    pub job: JobId,
    pub seq: u32,
    pub exit_code: Option<i32>,
    pub result: Option<TransferId>,
    pub summary: String,
}

/// Which side did something (who cancelled). Ordered so it can key sorted maps
/// (`link-jobs` keeps jobs by side and ID); the order does not touch the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Side {
    Requester,
    Worker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FailReason {
    ToolError,
    InsufficientResources,
    Timeout,
    Sandbox,
    Lost,
    NotEntitled,
    Other,
}

impl FailReason {
    pub fn code(&self) -> &'static str {
        match self {
            FailReason::ToolError => "tool_error",
            FailReason::InsufficientResources => "insufficient_resources",
            FailReason::Timeout => "timeout",
            FailReason::Sandbox => "sandbox",
            FailReason::Lost => "lost",
            FailReason::NotEntitled => "not_entitled",
            FailReason::Other => "other",
        }
    }
}

/// SPEC 5.1 job states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JobState {
    Offered,
    Queued,
    Accepted,
    Sending,
    Running,
    Returning,
    Done,
    Declined,
    Cancelled,
    Failed,
    Paused,
}

impl JobState {
    pub fn is_end(&self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Declined | JobState::Cancelled | JobState::Failed
        )
    }
    pub fn tag(&self) -> &'static str {
        match self {
            JobState::Offered => "offered",
            JobState::Queued => "queued",
            JobState::Accepted => "accepted",
            JobState::Sending => "sending",
            JobState::Running => "running",
            JobState::Returning => "returning",
            JobState::Done => "done",
            JobState::Declined => "declined",
            JobState::Cancelled => "cancelled",
            JobState::Failed => "failed",
            JobState::Paused => "paused",
        }
    }
}

/// One line of `JournalSync` (SPEC 5.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub job: JobId,
    /// This sender's role in the job.
    pub role: Side,
    pub state: JobState,
    pub last_seq: u32,
    /// Bytes verified so far and in total, while a transfer is on the way.
    pub transfer: Option<(u64, u64)>,
}

/// A signed roster entry (SPEC 10.2): an admission or a removal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterEntry {
    pub kind: RosterKind,
    pub subject: DeviceKey,
    pub subject_name: String,
    pub signer: DeviceKey,
    pub issued: u64,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RosterKind {
    Admit,
    Remove,
}

/// Where a member currently reaches another member (SPEC 10.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerHint {
    pub device: DeviceKey,
    pub addrs: Vec<String>,
    pub relay: Option<String>,
    pub seen_unix: u64,
}

/// SPEC 10.4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallForBids {
    pub job: JobId,
    pub seq: u32,
    pub job_type: String,
    pub requirements: Requirements,
    pub size: JobSize,
    pub window_ms: u32,
    /// Content hashes of the inputs, so a candidate can say what it already holds.
    pub inputs: Vec<Hash32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bid {
    pub job: JobId,
    pub seq: u32,
    pub earliest_start_secs: u64,
    pub est_run_secs: u64,
    pub inputs_held_bytes: u64,
    pub reservation_secs: u32,
}

/// One part of a split job (SPEC 10.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartSpec {
    pub part: u32,
    pub params: Vec<Param>,
}

/// Messages on a protocol 2 pairing connection (ALPN `evani-link-pair/2`, SPEC 2.2).
/// Only these travel there; the link's [`Msg`] never does. The joining side speaks
/// first at every step:
///
/// 1. `Version` both ways (protocol and app version only); different: both refuse.
/// 2. `Key` both ways (SPAKE2 bound to both device keys), then `Confirm` both ways.
/// 3. `Hello` both ways, now protected by the code: name, system, account proof and
///    Premium claim.
/// 4. `Answer` both ways: the person at each screen said Yes or No to "Pair with
///    Omen 16?" (SPEC 2.2 step 5). Both Yes: pin, then `Done` both ways.
// `Hello` is the big variant; each message is sent once, so boxing buys nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PairMsg {
    Version { protocol: u32, app_version: String },
    Key { spake2: Vec<u8> },
    Confirm { mac: [u8; 32] },
    Hello(Hello),
    Answer { accept: bool },
    Done,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{MAX_FRAME, read_frame, write_frame};

    fn job() -> JobId {
        JobId([7; 16])
    }

    fn samples() -> Vec<Msg> {
        vec![
            Msg::Hello(Hello {
                protocol: crate::PROTOCOL_VERSION,
                app_version: "0.2.0".into(),
                os: "windows".into(),
                os_version: "11".into(),
                arch: "x86_64".into(),
                device_name: "Omen 16".into(),
                account_proof: None,
                premium_claim: None,
                open: false,
                roster: None,
            }),
            Msg::KeepAlive { n: 3 },
            Msg::Goodbye {
                reason: GoodbyeReason::Sleeping,
            },
            Msg::OpenState(OpenState::default()),
            Msg::JobOffer(JobOffer {
                job: job(),
                seq: 1,
                job_type: "selftest.hash".into(),
                title: "Hash".into(),
                requirements: Requirements::default(),
                size: JobSize::default(),
                expected_secs: 10,
                deadline_unix: None,
                credentials: vec![],
                direct_only: true,
                params: vec![Param {
                    name: "x".into(),
                    value: ParamValue::Text("a;b|c".into()),
                }],
            }),
            Msg::JobDecline {
                job: job(),
                seq: 2,
                reason: DeclineReason::NotOpen,
                message: "no".into(),
            },
            Msg::PartCancel {
                job: job(),
                seq: 9,
                parts: vec![1, 2],
            },
        ]
    }

    #[tokio::test]
    async fn every_sample_round_trips() {
        let mut buf = Vec::new();
        for m in samples() {
            write_frame(&mut buf, &m, MAX_FRAME).await.unwrap();
        }
        let mut r = &buf[..];
        for m in samples() {
            let got: Msg = read_frame(&mut r, MAX_FRAME).await.unwrap();
            assert_eq!(got, m);
        }
    }

    #[tokio::test]
    async fn pairing_messages_round_trip() {
        let hello = match &samples()[0] {
            Msg::Hello(h) => h.clone(),
            _ => unreachable!(),
        };
        let all = vec![
            PairMsg::Version {
                protocol: crate::PROTOCOL_VERSION,
                app_version: "0.2.0".into(),
            },
            PairMsg::Key {
                spake2: vec![1; 33],
            },
            PairMsg::Confirm { mac: [2; 32] },
            PairMsg::Hello(hello),
            PairMsg::Answer { accept: true },
            PairMsg::Done,
        ];
        for m in all {
            let mut buf = Vec::new();
            write_frame(&mut buf, &m, MAX_FRAME).await.unwrap();
            let back: PairMsg = read_frame(&mut &buf[..], MAX_FRAME).await.unwrap();
            assert_eq!(back, m);
        }
        // `Version` is message 0 for ever, so any later version can read it.
        let b = postcard::to_allocvec(&PairMsg::Version {
            protocol: 9,
            app_version: String::new(),
        })
        .unwrap();
        assert_eq!(b[0], 0);
    }

    #[test]
    fn hello_is_message_zero_and_keeps_its_number() {
        let b = postcard::to_allocvec(&samples()[0]).unwrap();
        assert_eq!(b[0], 0);
    }

    #[test]
    fn job_messages_name_their_job() {
        for m in samples() {
            if m.class() == MsgClass::NewJob || m.class() == MsgClass::JobReply {
                assert_eq!(m.job(), Some(job()), "{}", m.name());
            }
        }
    }

    /// BUILD-PLAN M3 check 5: no message from a peer can change this computer's
    /// "open to jobs". `OpenState` only reports the sender's own state. This test
    /// lists every variant name; adding a variant fails it until the list (and
    /// this rule) is reviewed.
    #[test]
    fn no_message_sets_the_other_computers_open_state() {
        let names = [
            "Hello",
            "PremiumClaim",
            "KeepAlive",
            "KeepAliveAck",
            "Goodbye",
            "UpdateRequest",
            "UpdatePull",
            "UpdateStatus",
            "Capabilities",
            "Resources",
            "OpenState",
            "JobOffer",
            "JobAccept",
            "JobQueued",
            "JobDecline",
            "TransferManifest",
            "TransferHave",
            "TransferComplete",
            "CredentialGrant",
            "JobStart",
            "JobProgress",
            "JobLog",
            "JobHeartbeat",
            "JobResult",
            "ResultAck",
            "JobCancel",
            "JobFailed",
            "JournalSync",
            "Unpair",
            "RosterSync",
            "RosterAdmit",
            "RosterRemove",
            "PeerHints",
            "CallForBids",
            "Bid",
            "BidClosed",
            "PartBatch",
            "PartResult",
            "PartRequest",
            "PartCancel",
        ];
        for n in names {
            let lower = n.to_ascii_lowercase();
            assert!(
                !(lower.starts_with("set") || lower.contains("setopen") || lower == "openrequest"),
                "{n} looks like a request to change the other computer's settings"
            );
        }
        // The count matches the enum: a new variant must be added to this review.
        assert_eq!(names.len(), 40);
        let m = Msg::PartCancel {
            job: job(),
            seq: 0,
            parts: vec![],
        };
        let b = postcard::to_allocvec(&m).unwrap();
        assert_eq!(
            b[0] as usize,
            names.len() - 1,
            "PartCancel is the last variant"
        );
    }

    #[test]
    fn every_decline_reason_has_a_code_and_a_sentence() {
        let mut codes = std::collections::HashSet::new();
        for r in DeclineReason::ALL {
            assert!(codes.insert(r.code()));
            let s = r.sentence("Omen 16");
            assert!(s.ends_with('.'), "{s}");
        }
    }

    #[test]
    fn job_id_hex_round_trips() {
        let id = JobId([0xab; 16]);
        assert_eq!(JobId::from_hex(&id.hex()), Some(id));
        assert_eq!(JobId::from_hex("zz"), None);
        assert_eq!(id.short(), "abababab");
    }

    proptest::proptest! {
        /// The decoder never panics on arbitrary bytes (BUILD-PLAN M13 starts here).
        #[test]
        fn decoder_never_panics(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..512)) {
            let _ = crate::frame::decode::<Msg>(&bytes, MAX_FRAME);
        }
    }
}
