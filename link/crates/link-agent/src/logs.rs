//! Log files, secret masking and the SPEC 7.4 record (BUILD-PLAN M3 "Logs", check 4;
//! BUILD-PLAN 3.2 "Logs"; SPEC 7.4 "Record keeping and privacy").
//!
//! - **Agent log.** `tracing` events as text lines in `logs/agent-YYYY-MM-DD.log`
//!   (UTC dates), a new file each day and whenever a file reaches its size limit
//!   (`agent-YYYY-MM-DD.1.log`, `.2.log`, ...). Files older than 7 days go, and the
//!   oldest go first whenever the total would pass the cap ([`RotationPolicy::LOGS`]).
//! - **Masking.** Every line passes through [`redact`] before it reaches a file or the
//!   console: any string given to [`register_secret`] (an API token, a sign-in) is
//!   replaced by [`MASK`]. Register a secret as soon as it is loaded or made.
//! - **The record.** The SPEC 7.4 local record (connections with their path type and
//!   whether signalling was used, jobs sent and run, updates, credential grants by
//!   name) as JSON lines in `logs/record-YYYY-MM-DD.jsonl`, written by the typed
//!   [`RecordWriter`] with its own budget ([`RotationPolicy::RECORD`]). It stays on
//!   this computer; nothing about jobs is sent to Evani.
//!
//! Together the two stay under 50 MB and 7 days, as the plan asks.

use std::{
    borrow::Cow,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock},
};

use serde::{Deserialize, Serialize};
use time::{Date, Month, OffsetDateTime, format_description::well_known::Rfc3339};
use tracing_subscriber::{EnvFilter, Registry, fmt::MakeWriter, layer::SubscriberExt, reload};

/// File name start of the agent log.
pub const LOG_PREFIX: &str = "agent";
/// File name end of the agent log.
pub const LOG_EXT: &str = "log";
/// File name start of the SPEC 7.4 record.
pub const RECORD_PREFIX: &str = "record";
/// File name end of the SPEC 7.4 record.
pub const RECORD_EXT: &str = "jsonl";
/// What a registered secret becomes in every log line.
pub const MASK: &str = "[redacted]";
/// Shorter strings are not registered: they would mask ordinary words.
pub const MIN_SECRET_LEN: usize = 4;
/// Environment variable with a `tracing` filter, for example `debug` or
/// `link_core=debug,info`. The default is `info`.
pub const LOG_FILTER_ENV: &str = "EVANI_LINK_LOG";

/// How long files are kept and how big they may grow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotationPolicy {
    /// Files dated this many days before today, or earlier, are deleted.
    pub max_age_days: u32,
    /// All files of one kind together stay at or under this many bytes.
    pub max_total_bytes: u64,
    /// A file that reaches this size is closed and a new one started.
    pub max_file_bytes: u64,
}

impl RotationPolicy {
    /// The agent log: 7 days, 40 MB in all, 8 MB per file.
    pub const LOGS: Self = RotationPolicy {
        max_age_days: 7,
        max_total_bytes: 40_000_000,
        max_file_bytes: 8_000_000,
    };
    /// The SPEC 7.4 record: 7 days, 10 MB in all, 2 MB per file.
    pub const RECORD: Self = RotationPolicy {
        max_age_days: 7,
        max_total_bytes: 10_000_000,
        max_file_bytes: 2_000_000,
    };
}

/// Problems with the logs. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("Evani.Link can't write its log files in {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("Evani.Link's logging was already started.")]
    AlreadyStarted,
    #[error("Evani.Link couldn't write a line of its record: {0}")]
    Encode(String),
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

fn secrets() -> &'static RwLock<Vec<String>> {
    static SECRETS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    SECRETS.get_or_init(Default::default)
}

/// Every registered secret (for masking the diagnostics text).
pub fn registered_secrets() -> Vec<String> {
    secrets().read().map(|v| v.clone()).unwrap_or_default()
}

/// Registers a secret so it never appears in a log line or the record: every
/// occurrence becomes [`MASK`]. Its escaped forms (as `{:?}` and JSON write it) are
/// registered too. Returns false for strings shorter than [`MIN_SECRET_LEN`]
/// characters, which are not registered.
pub fn register_secret(secret: &str) -> bool {
    if secret.chars().count() < MIN_SECRET_LEN {
        return false;
    }
    let mut forms = vec![secret.to_string()];
    let debug = format!("{secret:?}");
    forms.push(debug[1..debug.len() - 1].to_string());
    if let Ok(json) = serde_json::to_string(secret) {
        forms.push(json[1..json.len() - 1].to_string());
    }
    let mut list = secrets().write().unwrap_or_else(|e| e.into_inner());
    for f in forms {
        if !list.contains(&f) {
            list.push(f);
        }
    }
    // Longest first, so a secret that contains another is masked whole.
    list.sort_by_key(|s| std::cmp::Reverse(s.len()));
    true
}

/// `text` with every registered secret replaced by [`MASK`].
pub fn redact(text: &str) -> Cow<'_, str> {
    let list = secrets().read().unwrap_or_else(|e| e.into_inner());
    let mut out: Option<String> = None;
    for s in list.iter() {
        let cur = out.as_deref().unwrap_or(text);
        if cur.contains(s.as_str()) {
            out = Some(cur.replace(s.as_str(), MASK));
        }
    }
    match out {
        Some(s) => Cow::Owned(s),
        None => Cow::Borrowed(text),
    }
}

// ---------------------------------------------------------------------------
// Rotating files
// ---------------------------------------------------------------------------

/// Gives today's date. Tests pass their own to move the calendar.
pub type Clock = Arc<dyn Fn() -> Date + Send + Sync>;

/// Today in UTC (file names use UTC dates, so a time-zone change never reorders them).
pub fn utc_today() -> Date {
    OffsetDateTime::now_utc().date()
}

/// Now as RFC 3339 text in UTC, as log lines and record lines carry it.
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| String::from("1970-01-01T00:00:00Z"))
}

/// One file of a rotating set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFile {
    pub path: PathBuf,
    pub date: Date,
    pub seq: u32,
    pub size: u64,
}

fn date_text(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}

fn file_name(prefix: &str, ext: &str, date: Date, seq: u32) -> String {
    if seq == 0 {
        format!("{prefix}-{}.{ext}", date_text(date))
    } else {
        format!("{prefix}-{}.{seq}.{ext}", date_text(date))
    }
}

/// Reads `prefix-YYYY-MM-DD[.N].ext`.
fn parse_name(name: &str, prefix: &str, ext: &str) -> Option<(Date, u32)> {
    let rest = name.strip_prefix(prefix)?.strip_prefix('-')?;
    let rest = rest.strip_suffix(ext)?.strip_suffix('.')?;
    let (date, seq) = match rest.split_once('.') {
        Some((d, n)) => (d, n.parse::<u32>().ok()?),
        None => (rest, 0),
    };
    let mut parts = date.splitn(3, '-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u8 = parts.next()?.parse().ok()?;
    let d: u8 = parts.next()?.parse().ok()?;
    if date.len() != 10 {
        return None;
    }
    let date = Date::from_calendar_date(y, Month::try_from(m).ok()?, d).ok()?;
    Some((date, seq))
}

/// Every file of one set in `dir`, oldest first.
pub fn list_files(dir: &Path, prefix: &str, ext: &str) -> Vec<LogFile> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((date, seq)) = parse_name(name, prefix, ext) else {
            continue;
        };
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        out.push(LogFile {
            path: e.path(),
            date,
            seq,
            size,
        });
    }
    out.sort_by_key(|f| (f.date, f.seq));
    out
}

struct Rot {
    dir: PathBuf,
    prefix: String,
    ext: String,
    policy: RotationPolicy,
    clock: Clock,
    file: Option<File>,
    date: Date,
    seq: u32,
    size: u64,
}

impl Rot {
    fn path_for(&self, date: Date, seq: u32) -> PathBuf {
        self.dir.join(file_name(&self.prefix, &self.ext, date, seq))
    }

    fn current(&self) -> PathBuf {
        self.path_for(self.date, self.seq)
    }

    fn io_err(&self, source: io::Error) -> LogError {
        LogError::Io {
            path: self.dir.clone(),
            source,
        }
    }

    fn open_current(&mut self) -> Result<(), LogError> {
        let p = self.current();
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .map_err(|e| self.io_err(e))?;
        self.size = f.metadata().map(|m| m.len()).unwrap_or(0);
        self.file = Some(f);
        Ok(())
    }

    fn roll_if_needed(&mut self, incoming: u64) -> Result<(), LogError> {
        let today = (self.clock)();
        let mut rolled = false;
        if today != self.date {
            self.date = today;
            self.seq = list_files(&self.dir, &self.prefix, &self.ext)
                .iter()
                .filter(|f| f.date == today)
                .map(|f| f.seq)
                .max()
                .unwrap_or(0);
            rolled = true;
        } else if self.size > 0 && self.size + incoming > self.policy.max_file_bytes {
            self.seq += 1;
            rolled = true;
        }
        if rolled || self.file.is_none() {
            self.file = None;
            self.open_current()?;
            if self.size > 0 && self.size + incoming > self.policy.max_file_bytes {
                self.seq += 1;
                self.open_current()?;
            }
            self.prune();
        }
        Ok(())
    }

    /// Deletes files past the age limit, then the oldest closed files while the
    /// closed ones use more than (total cap - one file), so the total stays under the
    /// cap even when the current file fills up.
    fn prune(&self) {
        let today = (self.clock)();
        let current = self.current();
        let mut files = list_files(&self.dir, &self.prefix, &self.ext);
        files.retain(|f| f.path != current);
        let max_age = i64::from(self.policy.max_age_days);
        files.retain(|f| {
            if (today - f.date).whole_days() >= max_age {
                // A file another process holds open stays until next time.
                fs::remove_file(&f.path).is_err()
            } else {
                true
            }
        });
        let budget = self
            .policy
            .max_total_bytes
            .saturating_sub(self.policy.max_file_bytes);
        let mut closed: u64 = files.iter().map(|f| f.size).sum();
        for f in &files {
            if closed <= budget {
                break;
            }
            if fs::remove_file(&f.path).is_ok() {
                closed = closed.saturating_sub(f.size);
            }
        }
    }
}

/// A set of daily files with a size cap and an age limit. Cheap to clone; all clones
/// write to the same file. Each [`RotatingFile::write_line`] lands whole in one file.
#[derive(Clone)]
pub struct RotatingFile {
    inner: Arc<Mutex<Rot>>,
}

impl std::fmt::Debug for RotatingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotatingFile")
            .field("current", &self.current_path())
            .finish()
    }
}

impl RotatingFile {
    /// Opens (or continues) today's file of the set `prefix-*.ext` in `dir`.
    pub fn open(
        dir: &Path,
        prefix: &str,
        ext: &str,
        policy: RotationPolicy,
    ) -> Result<Self, LogError> {
        Self::open_with_clock(dir, prefix, ext, policy, Arc::new(utc_today))
    }

    /// As [`RotatingFile::open`], with a clock of the caller's (tests).
    pub fn open_with_clock(
        dir: &Path,
        prefix: &str,
        ext: &str,
        policy: RotationPolicy,
        clock: Clock,
    ) -> Result<Self, LogError> {
        fs::create_dir_all(dir).map_err(|source| LogError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let today = clock();
        let seq = list_files(dir, prefix, ext)
            .iter()
            .filter(|f| f.date == today)
            .map(|f| f.seq)
            .max()
            .unwrap_or(0);
        let mut rot = Rot {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            ext: ext.to_string(),
            policy,
            clock,
            file: None,
            date: today,
            seq,
            size: 0,
        };
        rot.roll_if_needed(0)?;
        Ok(RotatingFile {
            inner: Arc::new(Mutex::new(rot)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Rot> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Appends `bytes` (one or more whole lines), starting a new file first if the
    /// day changed or the current file would pass its size limit.
    pub fn write_line(&self, bytes: &[u8]) -> Result<(), LogError> {
        let mut r = self.lock();
        r.roll_if_needed(bytes.len() as u64)?;
        let res = match r.file.as_mut() {
            Some(f) => f.write_all(bytes),
            None => Err(io::Error::other("no log file is open")),
        };
        match res {
            Ok(()) => {
                r.size += bytes.len() as u64;
                Ok(())
            }
            Err(e) => {
                // Try a fresh handle next time (the file may have been deleted).
                r.file = None;
                Err(r.io_err(e))
            }
        }
    }

    /// The file being written now.
    pub fn current_path(&self) -> PathBuf {
        self.lock().current()
    }

    /// Every file of this set, oldest first.
    pub fn files(&self) -> Vec<LogFile> {
        let r = self.lock();
        list_files(&r.dir, &r.prefix, &r.ext)
    }
}

// ---------------------------------------------------------------------------
// tracing
// ---------------------------------------------------------------------------

/// The `tracing` writer: collects one event, masks secrets, then writes it whole to
/// the log file (and to standard error with `--foreground`).
#[derive(Clone, Debug)]
pub struct LogWriter {
    file: RotatingFile,
    to_stderr: bool,
}

/// One event on its way to the file. Written when dropped.
pub struct EventWriter<'a> {
    target: &'a LogWriter,
    buf: Vec<u8>,
}

impl Write for EventWriter<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for EventWriter<'_> {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buf);
        let clean = redact(&text);
        // Nowhere to report a failed log write; the next one tries a fresh file.
        let _ = self.target.file.write_line(clean.as_bytes());
        if self.target.to_stderr {
            let _ = io::stderr().write_all(clean.as_bytes());
        }
    }
}

impl<'a> MakeWriter<'a> for LogWriter {
    type Writer = EventWriter<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        EventWriter {
            target: self,
            buf: Vec::with_capacity(256),
        }
    }
}

/// How to start logging.
#[derive(Debug, Clone)]
pub struct LogOptions {
    /// The logs folder ([`crate::AgentDirs::logs`]).
    pub dir: PathBuf,
    /// Also write to standard error (`--foreground`).
    pub to_stderr: bool,
    pub policy: RotationPolicy,
    /// A `tracing` filter; `None` reads [`LOG_FILTER_ENV`], else `info`.
    pub filter: Option<String>,
}

impl LogOptions {
    /// The product's settings for a logs folder.
    pub fn new(dir: &Path) -> Self {
        LogOptions {
            dir: dir.to_path_buf(),
            to_stderr: false,
            policy: RotationPolicy::LOGS,
            filter: None,
        }
    }
}

/// Keeps the log file set alive; hold it until the agent ends.
#[derive(Debug, Clone)]
pub struct LogGuard {
    pub file: RotatingFile,
}

/// The subscriber the agent installs, for tests that use it with
/// `tracing::subscriber::with_default`.
pub fn subscriber(
    opts: &LogOptions,
) -> Result<
    (
        impl tracing::Subscriber + Send + Sync + 'static,
        RotatingFile,
    ),
    LogError,
> {
    let (sub, file, control) = subscriber_with_level(opts)?;
    *level_slot() = Some(control);
    Ok((sub, file))
}

/// Like [`subscriber`], also giving the level switch of this subscriber (tests
/// use it so parallel tests don't share the process-wide switch).
pub fn subscriber_with_level(
    opts: &LogOptions,
) -> Result<
    (
        impl tracing::Subscriber + Send + Sync + 'static,
        RotatingFile,
        LevelControl,
    ),
    LogError,
> {
    let file = RotatingFile::open(&opts.dir, LOG_PREFIX, LOG_EXT, opts.policy)?;
    let wanted = opts
        .filter
        .clone()
        .or_else(|| std::env::var(LOG_FILTER_ENV).ok())
        .unwrap_or_else(|| "info".into());
    let filter = EnvFilter::try_new(&wanted).unwrap_or_else(|_| EnvFilter::new("info"));
    // Robustness 9: the level can be raised to debug and back while running.
    let (filter, handle) = reload::Layer::new(filter);
    let control = LevelControl {
        handle,
        normal: wanted,
        debug: false,
    };
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .with_writer(LogWriter {
            file: file.clone(),
            to_stderr: opts.to_stderr,
        });
    let sub = tracing_subscriber::registry().with(filter).with(layer);
    Ok((sub, file, control))
}

/// The detailed filter for "Detailed log for 1 hour": our crates at debug, the
/// network library's chatter kept at info.
pub const DEBUG_FILTER: &str = "info,link_core=debug,link_agent=debug,link_api=debug,\
                                link_transfer=debug,link_jobs=debug,link_update=debug,\
                                link_screen=debug,link_input=debug,evani_link_agent=debug";

/// Switches one subscriber's level between normal and detailed.
pub struct LevelControl {
    handle: reload::Handle<EnvFilter, Registry>,
    normal: String,
    debug: bool,
}

impl std::fmt::Debug for LevelControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LevelControl")
            .field("debug", &self.debug)
            .finish()
    }
}

impl LevelControl {
    /// Detailed logging on or off, with no restart.
    pub fn set(&mut self, on: bool) -> bool {
        let spec = if on {
            DEBUG_FILTER
        } else {
            self.normal.as_str()
        };
        let filter = EnvFilter::try_new(spec).unwrap_or_else(|_| EnvFilter::new("info"));
        if self.handle.modify(|f| *f = filter).is_err() {
            return false;
        }
        self.debug = on;
        true
    }
}

fn level_slot() -> std::sync::MutexGuard<'static, Option<LevelControl>> {
    static SLOT: std::sync::Mutex<Option<LevelControl>> = std::sync::Mutex::new(None);
    SLOT.lock().unwrap_or_else(|p| p.into_inner())
}

/// Switches detailed (debug) logging on or off while the agent runs, with no
/// restart (robustness 9). Secrets stay masked at every level (the writer masks
/// them). Returns false if logging was not started.
pub fn set_debug(on: bool) -> bool {
    level_slot().as_mut().is_some_and(|c| c.set(on))
}

/// Whether detailed logging is on.
pub fn debug_on() -> bool {
    level_slot().as_ref().is_some_and(|c| c.debug)
}

/// Starts logging for the whole process, and logs panics as errors before the
/// usual panic message.
pub fn init(opts: &LogOptions) -> Result<LogGuard, LogError> {
    let (sub, file) = subscriber(opts)?;
    tracing::subscriber::set_global_default(sub).map_err(|_| LogError::AlreadyStarted)?;
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("Evani.Link hit an internal error: {info}");
        previous(info);
    }));
    Ok(LogGuard { file })
}

/// Appends one line to today's agent log without starting logging or rotating
/// (a second agent uses it to note that it exits; it must not prune the first
/// agent's files).
pub fn note_line(dir: &Path, level: &str, message: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let today = utc_today();
    let seq = list_files(dir, LOG_PREFIX, LOG_EXT)
        .iter()
        .filter(|f| f.date == today)
        .map(|f| f.seq)
        .max()
        .unwrap_or(0);
    let path = dir.join(file_name(LOG_PREFIX, LOG_EXT, today, seq));
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let line = format!(
        "{} {level:>5} link_agent: {}\n",
        now_rfc3339(),
        redact(message)
    );
    f.write_all(line.as_bytes())
}

// ---------------------------------------------------------------------------
// The SPEC 7.4 record
// ---------------------------------------------------------------------------

/// How a link reached the other computer (SPEC 6.3, BUILD-PLAN M4 path names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathType {
    DirectSameNetwork,
    DirectInternet,
    Relayed,
    /// No path was made (a failed attempt).
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionChange {
    Connected,
    Disconnected,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutcome {
    Done,
    Failed,
    Cancelled,
    Declined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateOutcome {
    Offered,
    Installed,
    Failed,
    RolledBack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Sent,
    Received,
}

/// One entry of the SPEC 7.4 record. Credential grants carry the name only: the type
/// has no field a secret could go in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordEvent {
    Connection {
        /// The other computer's short fingerprint.
        peer: String,
        peer_name: String,
        change: ConnectionChange,
        path: PathType,
        /// True if the signalling (introductions) service helped find the path.
        signalling: bool,
    },
    JobSent {
        job: String,
        peer: String,
        job_type: String,
        outcome: Option<JobOutcome>,
    },
    JobRun {
        job: String,
        peer: String,
        job_type: String,
        outcome: Option<JobOutcome>,
    },
    Update {
        from_version: String,
        to_version: String,
        /// The peer's fingerprint, or `release` for the release source.
        source: String,
        outcome: UpdateOutcome,
    },
    CredentialGrant {
        name: String,
        job: String,
        peer: String,
        direction: Direction,
    },
    /// App messages or files carried for Evani.App (0.6.0): counts only, never a
    /// body, a file name or what is in it.
    App {
        peer_name: String,
        channel: String,
        change: AppChange,
        messages: u32,
        files: u32,
    },
}

/// What happened to app messages or files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppChange {
    Sent,
    Received,
    /// Removed after the retention period.
    Expired,
}

impl RecordEvent {
    /// A job this computer sent to `peer`.
    pub fn job_sent(job: &link_proto::JobId, peer: &str, job_type: &str) -> Self {
        RecordEvent::JobSent {
            job: job.hex(),
            peer: peer.into(),
            job_type: job_type.into(),
            outcome: None,
        }
    }

    /// A job this computer ran for `peer`, and how it ended.
    pub fn job_run(
        job: &link_proto::JobId,
        peer: &str,
        job_type: &str,
        outcome: JobOutcome,
    ) -> Self {
        RecordEvent::JobRun {
            job: job.hex(),
            peer: peer.into(),
            job_type: job_type.into(),
            outcome: Some(outcome),
        }
    }
}

/// One line of the record file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordLine {
    /// RFC 3339, UTC.
    pub time: String,
    #[serde(flatten)]
    pub event: RecordEvent,
}

/// Writes the SPEC 7.4 record. Cheap to clone.
#[derive(Debug, Clone)]
pub struct RecordWriter {
    file: RotatingFile,
}

impl RecordWriter {
    /// Opens the record in the logs folder.
    pub fn open(dir: &Path) -> Result<Self, LogError> {
        Self::open_with(dir, RotationPolicy::RECORD)
    }

    /// As [`RecordWriter::open`] with another policy (tests).
    pub fn open_with(dir: &Path, policy: RotationPolicy) -> Result<Self, LogError> {
        Ok(RecordWriter {
            file: RotatingFile::open(dir, RECORD_PREFIX, RECORD_EXT, policy)?,
        })
    }

    /// Appends one entry, stamped with the time now. Secrets are masked.
    pub fn write(&self, event: &RecordEvent) -> Result<(), LogError> {
        let line = RecordLine {
            time: now_rfc3339(),
            event: event.clone(),
        };
        let json = serde_json::to_string(&line).map_err(|e| LogError::Encode(e.to_string()))?;
        let mut text = redact(&json).into_owned();
        text.push('\n');
        self.file.write_line(text.as_bytes())
    }

    /// Every entry still kept, oldest first. Damaged lines are skipped.
    pub fn read_all(&self) -> Vec<RecordLine> {
        let mut out = Vec::new();
        for f in self.file.files() {
            let Ok(text) = fs::read_to_string(&f.path) else {
                continue;
            };
            out.extend(
                text.lines()
                    .filter_map(|l| serde_json::from_str::<RecordLine>(l).ok()),
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;
    use crate::testutil::test_dir;

    fn total(files: &[LogFile]) -> u64 {
        files.iter().map(|f| f.size).sum()
    }

    #[test]
    fn file_names_round_trip() {
        let d = Date::from_calendar_date(2026, Month::November, 5).unwrap();
        assert_eq!(file_name("agent", "log", d, 0), "agent-2026-11-05.log");
        assert_eq!(file_name("agent", "log", d, 3), "agent-2026-11-05.3.log");
        assert_eq!(
            parse_name("agent-2026-11-05.log", "agent", "log"),
            Some((d, 0))
        );
        assert_eq!(
            parse_name("agent-2026-11-05.3.log", "agent", "log"),
            Some((d, 3))
        );
        assert_eq!(parse_name("agent-2026-11-05.log.tmp", "agent", "log"), None);
        assert_eq!(parse_name("record-2026-11-05.jsonl", "agent", "log"), None);
        assert_eq!(parse_name("agent-2026-13-05.log", "agent", "log"), None);
        assert_eq!(parse_name("agent-26-11-05.log", "agent", "log"), None);
    }

    /// BUILD-PLAN M3 check 4, first half: the log rotates at the size cap. 300 kB of
    /// log lines through the real `tracing` subscriber with a 64 kB total cap and
    /// 16 kB files: several files, never more than the cap, newest line kept.
    #[test]
    fn check4_logs_rotate_at_the_size_cap() {
        let t = test_dir();
        let policy = RotationPolicy {
            max_age_days: 7,
            max_total_bytes: 64_000,
            max_file_bytes: 16_000,
        };
        let opts = LogOptions {
            dir: t.path().to_path_buf(),
            to_stderr: false,
            policy,
            filter: Some("info".into()),
        };
        let (sub, file) = subscriber(&opts).unwrap();
        let mut max_seen = 0;
        tracing::subscriber::with_default(sub, || {
            for i in 0..3000 {
                tracing::info!(i, "line {}", "x".repeat(60));
                if i % 100 == 0 {
                    max_seen = max_seen.max(total(&file.files()));
                }
            }
        });
        let files = file.files();
        assert!(files.len() >= 3, "rotated into several files: {files:?}");
        assert!(files.len() <= 5, "old files were deleted: {}", files.len());
        assert!(total(&files) <= policy.max_total_bytes, "{}", total(&files));
        assert!(max_seen <= policy.max_total_bytes, "{max_seen}");
        for f in &files {
            assert!(f.size <= policy.max_file_bytes, "{f:?}");
        }
        let newest = fs::read_to_string(&files.last().unwrap().path).unwrap();
        assert!(newest.contains("i=2999"), "the newest line is kept");
        let oldest = fs::read_to_string(&files[0].path).unwrap();
        assert!(
            !oldest.lines().any(|l| l.ends_with(" i=0")),
            "the oldest lines were dropped"
        );
    }

    /// A new file each day, and files 7 days old or more are deleted.
    #[test]
    fn daily_files_and_seven_day_limit() {
        let t = test_dir();
        let day = Arc::new(AtomicI64::new(0));
        let start = Date::from_calendar_date(2026, Month::November, 1).unwrap();
        let d2 = day.clone();
        let clock: Clock =
            Arc::new(move || start + time::Duration::days(d2.load(Ordering::SeqCst)));
        let f =
            RotatingFile::open_with_clock(t.path(), "agent", "log", RotationPolicy::LOGS, clock)
                .unwrap();
        f.write_line(b"day zero\n").unwrap();
        day.store(1, Ordering::SeqCst);
        f.write_line(b"day one\n").unwrap();
        let names: Vec<String> = f
            .files()
            .iter()
            .map(|x| x.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["agent-2026-11-01.log", "agent-2026-11-02.log"]);
        day.store(7, Ordering::SeqCst);
        f.write_line(b"day seven\n").unwrap();
        let dates: Vec<Date> = f.files().iter().map(|x| x.date).collect();
        assert_eq!(
            dates,
            vec![
                start + time::Duration::days(1),
                start + time::Duration::days(7)
            ],
            "the file from 7 days ago is gone"
        );
    }

    /// BUILD-PLAN M3 check 4, second half: a test logs a registered secret (in the
    /// message, as a field and in debug form) and the file holds only the masked form.
    #[test]
    fn check4_registered_secret_appears_only_masked() {
        let t = test_dir();
        let secret = format!("tok-{}-Zq9\"x", std::process::id());
        assert!(register_secret(&secret));
        assert!(!register_secret("abc"), "too short to register");
        let opts = LogOptions {
            dir: t.path().to_path_buf(),
            to_stderr: false,
            policy: RotationPolicy::LOGS,
            filter: Some("info".into()),
        };
        let (sub, file) = subscriber(&opts).unwrap();
        tracing::subscriber::with_default(sub, || {
            tracing::info!("the token is {secret}");
            tracing::info!(token = %secret, "field");
            tracing::info!(token = ?secret, "debug field");
            tracing::warn!("{}", format!("prefix{secret}suffix"));
        });
        let text = fs::read_to_string(file.current_path()).unwrap();
        assert!(!text.contains(&secret), "{text}");
        assert!(
            !text.contains(&format!("tok-{}-Zq9", std::process::id())),
            "{text}"
        );
        assert_eq!(text.matches(MASK).count(), 4, "{text}");
        assert!(text.contains(&format!("prefix{MASK}suffix")));
        // The record masks it too.
        let rec = RecordWriter::open(t.path()).unwrap();
        rec.write(&RecordEvent::CredentialGrant {
            name: format!("api key {secret}"),
            job: "j".into(),
            peer: "p".into(),
            direction: Direction::Sent,
        })
        .unwrap();
        let rtext = fs::read_to_string(rec.file.current_path()).unwrap();
        assert!(
            !rtext.contains(&format!("tok-{}-Zq9", std::process::id())),
            "{rtext}"
        );
        assert!(rtext.contains(MASK));
    }

    /// BUILD-PLAN M3 check 12 (robustness 9): detailed logging switches on and
    /// off while running, with no restart, and a registered secret is masked at
    /// both levels.
    #[test]
    fn m3_check12_log_level_switches_while_running_and_secrets_stay_masked() {
        let t = test_dir();
        let secret = format!("lvl-{}-Kq7secret", std::process::id());
        assert!(register_secret(&secret));
        let opts = LogOptions {
            dir: t.path().to_path_buf(),
            to_stderr: false,
            policy: RotationPolicy::LOGS,
            filter: Some("info".into()),
        };
        let (sub, file, mut level) = subscriber_with_level(&opts).unwrap();
        tracing::subscriber::with_default(sub, || {
            tracing::debug!(target: "link_core::node", "debug-before {secret}");
            tracing::info!(target: "link_core::node", "info-before {secret}");
            assert!(level.set(true));
            tracing::debug!(target: "link_core::node", "debug-during {secret}");
            tracing::debug!(target: "noq_proto", "library-chatter");
            assert!(level.set(false));
            tracing::debug!(target: "link_core::node", "debug-after {secret}");
            tracing::info!(target: "link_core::node", "info-after {secret}");
        });
        let text = fs::read_to_string(file.current_path()).unwrap();
        assert!(!text.contains("debug-before"), "{text}");
        assert!(text.contains("debug-during"), "{text}");
        assert!(!text.contains("library-chatter"), "{text}");
        assert!(!text.contains("debug-after"), "{text}");
        assert!(text.contains("info-before") && text.contains("info-after"));
        assert!(!text.contains(&secret), "{text}");
        assert_eq!(text.matches(MASK).count(), 3, "{text}");
    }

    #[test]
    fn record_is_json_lines_with_time_and_kind() {
        let t = test_dir();
        let rec = RecordWriter::open(t.path()).unwrap();
        let job = link_proto::JobId([0xab; 16]);
        let events = vec![
            RecordEvent::Connection {
                peer: "1a2b3c4d".into(),
                peer_name: "Omen 16".into(),
                change: ConnectionChange::Connected,
                path: PathType::DirectSameNetwork,
                signalling: false,
            },
            RecordEvent::job_sent(&job, "1a2b3c4d", "selftest.hash"),
            RecordEvent::job_run(&job, "1a2b3c4d", "selftest.hash", JobOutcome::Done),
            RecordEvent::Update {
                from_version: "0.2.0".into(),
                to_version: "0.2.1".into(),
                source: "release".into(),
                outcome: UpdateOutcome::Installed,
            },
        ];
        for e in &events {
            rec.write(e).unwrap();
        }
        let back: Vec<RecordEvent> = rec.read_all().into_iter().map(|l| l.event).collect();
        assert_eq!(back, events);
        let text = fs::read_to_string(rec.file.current_path()).unwrap();
        let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["kind"], "connection");
        assert_eq!(first["path"], "direct_same_network");
        assert_eq!(first["signalling"], false);
        assert!(first["time"].as_str().unwrap().ends_with('Z'));
        assert!(text.contains(&"ab".repeat(16)), "job ID in hex");
    }

    #[test]
    fn note_line_appends_to_todays_log() {
        let t = test_dir();
        note_line(t.path(), "WARN", "Evani.Link is already running.").unwrap();
        note_line(t.path(), "INFO", "second").unwrap();
        let files = list_files(t.path(), LOG_PREFIX, LOG_EXT);
        assert_eq!(files.len(), 1);
        let text = fs::read_to_string(&files[0].path).unwrap();
        assert!(text.contains(" WARN link_agent: Evani.Link is already running.\n"));
        assert_eq!(text.lines().count(), 2);
    }
}
