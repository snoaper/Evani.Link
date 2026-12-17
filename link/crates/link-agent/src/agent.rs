//! The agent's life: start-up order, the event loop, and a clean shutdown
//! (BUILD-PLAN M3; SPEC 8.1, 9.1, 9.2).
//!
//! Start-up order:
//! 1. folders ([`AgentDirs`]);
//! 2. one agent per settings folder ([`InstanceLock`]); a second start notes
//!    [`ALREADY_RUNNING`] in the log and exits with [`AgentExit::AlreadyRunning`];
//! 3. logs ([`logs::init`]) and the SPEC 7.4 record;
//! 4. settings ("Open to jobs", off by default) and the elevation check;
//! 5. operating-system notices ([`OsEvents`]) and the stop listener;
//! 6. the heartbeat file;
//! 7. [`AgentHooks::on_started`], where the lead starts link-core's sessions and the
//!    M4 API server;
//! 8. the event loop, until a stop request, the end of the session, Ctrl+C (with
//!    `--foreground`) or [`Agent::request_shutdown`];
//! 9. [`AgentHooks::on_shutdown`], the heartbeat file removed, then exit.
//!
//! The lead plugs the rest of the product in through [`AgentHooks`] (sessions:
//! `Goodbye (sleeping)` on [`OsEvent::Suspend`], rediscover on
//! [`OsEvent::Resume`] and [`OsEvent::NetworkChanged`]) and the [`Agent`] handle (the
//! API calls [`Agent::set_open`] and friends).

use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use link_proto::OpenState;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::{
    args::AgentArgs,
    elevation::{self, Elevation, JobsRefused},
    heartbeat::{self, BEAT_INTERVAL},
    keep_awake::{self, KeepAwake, KeepAwakeError},
    logs::{self, LogError, LogOptions, RecordEvent, RecordWriter},
    os_events::{OsEvent, OsEvents, SUSPEND_GRACE},
    paths::AgentDirs,
    settings::{AgentSettings, LoadNote, OpenError, OpenRequest, SettingsError, SettingsStore},
    single_instance::{ALREADY_RUNNING, InstanceError, InstanceLock},
    stop::StopListener,
};

/// How long [`AgentHooks::on_shutdown`] may take.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(10);
/// How long it may take when the session ends (Windows gives about 5 s in all).
pub const SESSION_END_SHUTDOWN_LIMIT: Duration = Duration::from_secs(3);
/// How soon after start `--simulate-sleep` begins.
const SIMULATE_DELAY: Duration = Duration::from_millis(500);

/// How to start the agent (from the command line, [`AgentArgs`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentOptions {
    pub config_dir: Option<PathBuf>,
    /// Started at sign-in by the start-up entry.
    pub autostart: bool,
    /// Also log to standard error, and stop on Ctrl+C.
    pub foreground: bool,
    /// Test hook: a simulated sleep of this length shortly after start.
    pub simulate_sleep: Option<Duration>,
    /// TEST ONLY: the wake-signal merge window ([`crate::wake::WAKE_MERGE`] if
    /// `None`), shortened so M3 check 10 runs in seconds.
    pub wake_merge: Option<Duration>,
    /// TEST ONLY: notices to inject through the simulator after start, each after
    /// its delay (M3 check 10).
    pub test_signals: Vec<(Duration, OsEvent)>,
}

impl From<&AgentArgs> for AgentOptions {
    fn from(a: &AgentArgs) -> Self {
        AgentOptions {
            config_dir: a.config_dir.clone(),
            autostart: a.autostart,
            foreground: a.foreground,
            simulate_sleep: a.simulate_sleep,
            wake_merge: None,
            test_signals: Vec::new(),
        }
    }
}

/// Why the agent is stopping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// `evani-link agent uninstall`, the updater, or the installer asked.
    StopRequested,
    /// Sign-out, shutdown, launchd, or the Restart Manager.
    SessionEnding,
    /// Ctrl+C in `--foreground`.
    Interrupted,
    /// [`Agent::request_shutdown`] (for example the API's quit route).
    Requested,
}

impl ShutdownReason {
    pub fn tag(&self) -> &'static str {
        match self {
            ShutdownReason::StopRequested => "stop_requested",
            ShutdownReason::SessionEnding => "session_ending",
            ShutdownReason::Interrupted => "interrupted",
            ShutdownReason::Requested => "requested",
        }
    }

    pub fn sentence(&self) -> &'static str {
        match self {
            ShutdownReason::StopRequested => "Evani.Link was asked to stop.",
            ShutdownReason::SessionEnding => {
                "Evani.Link is stopping because the session is ending."
            }
            ShutdownReason::Interrupted => "Evani.Link was interrupted from the console.",
            ShutdownReason::Requested => "Evani.Link is stopping.",
        }
    }
}

/// How the agent ended; `main` turns it into the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentExit {
    /// Stopped cleanly (exit code 0).
    Clean,
    /// Another agent already runs with this settings folder (exit code 3).
    AlreadyRunning,
    /// Couldn't start; the plain sentence says why (exit code 1).
    Failed(String),
}

impl AgentExit {
    /// The process exit code.
    pub fn code(&self) -> u8 {
        match self {
            AgentExit::Clean => 0,
            AgentExit::Failed(_) => 1,
            AgentExit::AlreadyRunning => 3,
        }
    }

    /// The sentence to show, if any.
    pub fn message(&self) -> Option<String> {
        match self {
            AgentExit::Clean => None,
            AgentExit::AlreadyRunning => Some(ALREADY_RUNNING.to_string()),
            AgentExit::Failed(m) => Some(m.clone()),
        }
    }
}

/// Where the lead plugs in link-core's sessions and the M4 API server. Every method
/// has an empty default; [`NoHooks`] uses them all.
pub trait AgentHooks: Send + 'static {
    /// After start-up, before the event loop: start the link sessions, discovery and
    /// the API server (spawn them; return promptly). Keep `agent` for the API.
    fn on_started(&mut self, agent: &Agent) -> impl Future<Output = ()> + Send {
        let _ = agent;
        async {}
    }

    /// One operating-system notice (SPEC 8.1):
    /// - [`OsEvent::Suspend`]: send `Goodbye (sleeping)` to every peer, stop
    ///   transfers at a chunk boundary, save journals. Return within
    ///   [`SUSPEND_GRACE`]; the system sleeps after that either way.
    /// - [`OsEvent::Resume`]: treat every connection as dead, re-gather addresses,
    ///   rediscover every peer, handshake again, compare journals.
    /// - [`OsEvent::NetworkChanged`]: rediscover (M2 hook).
    /// - [`OsEvent::DisplayOff`] / [`OsEvent::DisplayOn`]: on Modern Standby laptops
    ///   the network may drop soon after the screen goes off (SPEC 9.1).
    ///
    /// [`OsEvent::SessionEnding`] never arrives here: it goes to
    /// [`AgentHooks::on_shutdown`].
    fn on_os_event(&mut self, agent: &Agent, event: OsEvent) -> impl Future<Output = ()> + Send {
        let _ = (agent, event);
        async {}
    }

    /// [`Agent::request_relink`] was called: stop the link sessions, the API server
    /// and everything bound to the network, then start them again from the saved
    /// settings (0.6.2: "Same network only" chosen while running binds again with no
    /// relay, no router port mapping and no introductions). Runs on the event loop,
    /// so no OS notice is handled meanwhile.
    fn on_relink(&mut self, agent: &Agent) -> impl Future<Output = ()> + Send {
        let _ = agent;
        async {}
    }

    /// Before the agent exits: `Goodbye (quitting)`, save journals, stop the API
    /// server. Limited to [`SHUTDOWN_LIMIT`] ([`SESSION_END_SHUTDOWN_LIMIT`] when the
    /// session ends).
    fn on_shutdown(
        &mut self,
        agent: &Agent,
        reason: ShutdownReason,
    ) -> impl Future<Output = ()> + Send {
        let _ = (agent, reason);
        async {}
    }
}

/// Hooks that do nothing: the M3 agent on its own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;

impl AgentHooks for NoHooks {}

struct Inner {
    dirs: AgentDirs,
    settings: Mutex<SettingsStore>,
    record: Option<RecordWriter>,
    elevation: Elevation,
    started_unix: u64,
    autostarted: bool,
    shutdown: CancellationToken,
    relink: tokio::sync::Notify,
}

/// A handle to the running agent, cheap to clone. The API server (M4) and the link
/// sessions (M2, M7) use it.
#[derive(Clone)]
pub struct Agent {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("settings_dir", &self.inner.dirs.settings)
            .finish()
    }
}

impl Agent {
    fn settings_lock(&self) -> std::sync::MutexGuard<'_, SettingsStore> {
        self.inner
            .settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The folders in use.
    pub fn dirs(&self) -> &AgentDirs {
        &self.inner.dirs
    }

    /// A copy of the current settings.
    pub fn settings(&self) -> AgentSettings {
        self.settings_lock().get().clone()
    }

    /// True when "Open to jobs" is on.
    pub fn open_to_jobs(&self) -> bool {
        self.settings_lock().open_to_jobs()
    }

    /// The `OpenState` to report to peers.
    pub fn open_state(&self, paused: Option<String>) -> OpenState {
        self.settings_lock().open_state(paused)
    }

    /// Turns "Open to jobs" on or off (only this computer's user, through the local
    /// API; SPEC 4.1). `premium_ok`: a valid Premium claim (link-entitlement, M5).
    pub fn set_open(&self, req: OpenRequest, premium_ok: bool) -> Result<OpenState, OpenError> {
        let r = self.settings_lock().set_open(req, premium_ok);
        match &r {
            Ok(s) if s.open => info!("Open to jobs is on."),
            Ok(_) => info!("Open to jobs is off."),
            Err(e) => info!("Open to jobs was not changed: {e}"),
        }
        r
    }

    /// Premium lapsed: "Open to jobs" turns off (SPEC 2.7). True if it was on.
    pub fn premium_lapsed(&self) -> Result<bool, SettingsError> {
        let r = self.settings_lock().premium_lapsed();
        if matches!(r, Ok(true)) {
            info!("Evani Premium has ended, so Open to jobs is off.");
        }
        r
    }

    /// Turns keep-awake during jobs on or off (SPEC 8.1).
    pub fn set_keep_awake_for_jobs(&self, on: bool) -> Result<(), SettingsError> {
        self.settings_lock().set_keep_awake(on)
    }

    /// Asks the computer to stay awake while a job runs for `peer_name`, unless the
    /// setting is off (then `None`). M7 holds the value while the job runs on mains.
    pub fn keep_awake_for_job(&self, peer_name: &str) -> Result<Option<KeepAwake>, KeepAwakeError> {
        let on = self.settings_lock().get().keep_awake_for_jobs;
        KeepAwake::acquire_if(on, &keep_awake::job_reason(peer_name))
    }

    /// May this process run jobs? Refused when elevated (BUILD-PLAN M3 check 6).
    pub fn jobs_allowed(&self) -> Result<(), JobsRefused> {
        elevation::jobs_allowed(self.inner.elevation)
    }

    /// The process's rights, read at start-up.
    pub fn elevation(&self) -> Elevation {
        self.inner.elevation
    }

    /// Adds an entry to the SPEC 7.4 record. A failure is logged, never fatal.
    pub fn record(&self, event: &RecordEvent) {
        if let Some(r) = &self.inner.record
            && let Err(e) = r.write(event)
        {
            warn!("{e}");
        }
    }

    /// The SPEC 7.4 record writer, for the API's log route.
    pub fn record_writer(&self) -> Option<&RecordWriter> {
        self.inner.record.as_ref()
    }

    /// When the agent started, Unix seconds.
    pub fn started_unix(&self) -> u64 {
        self.inner.started_unix
    }

    /// True when the start-up entry started it (`--autostart`).
    pub fn started_at_sign_in(&self) -> bool {
        self.inner.autostarted
    }

    /// Asks the agent to start its links again ([`AgentHooks::on_relink`]).
    pub fn request_relink(&self) {
        self.inner.relink.notify_one();
    }

    /// Asks the agent to stop cleanly.
    pub fn request_shutdown(&self) {
        self.inner.shutdown.cancel();
    }

    /// Cancelled when the agent begins to stop; long-running tasks watch it.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.inner.shutdown.clone()
    }
}

/// Runs the agent on a new Tokio runtime until it stops. `main` calls this.
pub fn run<H: AgentHooks>(opts: AgentOptions, hooks: H) -> AgentExit {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("evani-agent")
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return AgentExit::Failed(format!("Evani.Link couldn't start: {e}")),
    };
    let exit = rt.block_on(run_async(opts, hooks));
    // Blocking helpers (the API's pipe listener waiting for a client, a firewall
    // check) can't be cancelled; don't let them hold the exit up.
    rt.shutdown_timeout(Duration::from_secs(3));
    exit
}

fn failed(dirs: Option<&AgentDirs>, message: String) -> AgentExit {
    error!("{message}");
    if let Some(d) = dirs {
        let _ = logs::note_line(&d.logs, "ERROR", &message);
    }
    AgentExit::Failed(message)
}

/// Runs the agent inside an existing Tokio runtime (the lead may prefer this).
pub async fn run_async<H: AgentHooks>(opts: AgentOptions, mut hooks: H) -> AgentExit {
    // 1. Folders.
    let dirs = match AgentDirs::resolve(opts.config_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => return failed(None, e.to_string()),
    };
    if let Err(e) = dirs.create_all() {
        return failed(None, e.to_string());
    }

    // 2. One agent per settings folder.
    // Held until the function returns; locals drop in reverse order, so the OS
    // watchers and the stop listener go first and the lock is released last.
    let _lock = match InstanceLock::acquire(&dirs) {
        Ok(l) => l,
        Err(InstanceError::AlreadyRunning) => {
            // Who holds the folder, when it says (a different program file or version
            // is worth knowing: Evani.App's built-in copy, say).
            let holder = match heartbeat::read(&dirs.heartbeat_file()).ok().flatten() {
                Some(hb) => format!(" It is version {} from {}.", hb.version, hb.exe),
                None => String::new(),
            };
            let _ = logs::note_line(
                &dirs.logs,
                "INFO",
                &format!(
                    "{ALREADY_RUNNING} This second start (process {}) exits and never shares its settings.{holder}",
                    std::process::id()
                ),
            );
            return AgentExit::AlreadyRunning;
        }
        Err(e) => return failed(Some(&dirs), e.to_string()),
    };

    // 3. Logs and the record.
    let mut log_opts = LogOptions::new(&dirs.logs);
    log_opts.to_stderr = opts.foreground;
    let _log_guard = match logs::init(&log_opts) {
        Ok(g) => Some(g),
        // Someone already set up logging in this process (an embedding): keep theirs.
        Err(LogError::AlreadyStarted) => None,
        Err(e) => return failed(Some(&dirs), e.to_string()),
    };
    let started_unix = heartbeat::now_unix();
    info!(
        version = crate::VERSION,
        pid = std::process::id(),
        autostart = opts.autostart,
        settings = %dirs.settings.display(),
        "Evani.Link agent started."
    );
    // Never in efficiency mode: Windows slows windowless programs it thinks are in
    // the background, and a starved agent makes input and windows wait on a busy PC
    // (link-qos; the 16 Nov 2026 screen freezes).
    match link_qos::keep_process_quick() {
        Ok(Some(was)) => info!("Kept the agent out of efficiency mode (it was at {was})."),
        Ok(None) => {}
        Err(e) => warn!("The agent couldn't leave efficiency mode: {e}"),
    }
    let record = match RecordWriter::open(&dirs.logs) {
        Ok(r) => Some(r),
        Err(e) => {
            warn!("{e}");
            None
        }
    };

    // 4. Settings and rights.
    let settings = match SettingsStore::load(&dirs) {
        Ok((s, note)) => {
            match note {
                LoadNote::FirstStart => info!("First start: Open to jobs is off."),
                LoadNote::Loaded => {}
                LoadNote::ReplacedDamaged(p) => warn!(
                    "The settings file was damaged, so Open to jobs is off. The old file is {}.",
                    p.display()
                ),
            }
            info!(open_to_jobs = s.open_to_jobs(), "Settings loaded.");
            s
        }
        Err(e) => return failed(Some(&dirs), e.to_string()),
    };
    let elevation = elevation::current();
    if let Err(r) = elevation::jobs_allowed(elevation) {
        warn!("{r}");
    }

    // 5. Operating-system notices and the stop listener.
    let mut os = match OsEvents::start() {
        Ok(o) => Some(o),
        Err(e) => {
            warn!("{e}");
            None
        }
    };
    let mut stop = match StopListener::start(&dirs) {
        Ok(s) => Some(s),
        Err(e) => {
            warn!("{e}");
            None
        }
    };

    let agent = Agent {
        inner: Arc::new(Inner {
            dirs: dirs.clone(),
            settings: Mutex::new(settings),
            record,
            elevation,
            started_unix,
            autostarted: opts.autostart,
            shutdown: CancellationToken::new(),
            relink: tokio::sync::Notify::new(),
        }),
    };

    // 6. Heartbeat: the first beat is written before anything else runs, so
    // `status` reports the agent as soon as the hooks start.
    let first = heartbeat::for_this_process(&dirs.settings, started_unix);
    if let Err(e) = heartbeat::write(&dirs.heartbeat_file(), &first) {
        warn!("Evani.Link can't write its heartbeat file: {e}");
    }
    let beat = spawn_heartbeat(agent.clone());

    // 7. The lead's hooks.
    hooks.on_started(&agent).await;

    // At sign-in, the agent starts the tray app and keeps it running (3.2).
    // `EVANI_LINK_TEST_NO_TRAY` is a test hook: a workspace build leaves the tray program
    // next to the agent, and a tray would start the agent again after a test stopped it.
    if opts.autostart
        && std::env::var_os("EVANI_LINK_TEST_NO_TRAY").is_none()
        && let Some(tray) = std::env::current_exe()
            .ok()
            .and_then(|me| crate::tray::tray_exe(&me))
    {
        crate::tray::keep_tray(tray, opts.config_dir.clone(), agent.shutdown_token());
    }

    if let (Some(d), Some(o)) = (opts.simulate_sleep, os.as_ref()) {
        let sim = o.simulator();
        // Test hook: start the simulated sleep later, once the links are up.
        let delay = std::env::var("EVANI_LINK_TEST_SIMULATE_AFTER_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(SIMULATE_DELAY);
        // Or, when a test names a file, once that file exists (the test creates it
        // when both sides show the link ready, so a slow start can't race it).
        let when_file = std::env::var_os("EVANI_LINK_TEST_SIMULATE_WHEN_FILE").map(PathBuf::from);
        tokio::spawn(async move {
            match when_file {
                Some(f) => {
                    while !f.exists() {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                None => tokio::time::sleep(delay).await,
            }
            info!(
                "Test hook: simulating a sleep of {} s. The computer stays awake.",
                d.as_secs()
            );
            sim.simulate_sleep(d).await;
            info!("Test hook: the simulated sleep is over.");
        });
    }

    if !opts.test_signals.is_empty()
        && let Some(o) = os.as_ref()
    {
        let sim = o.simulator();
        let script = opts.test_signals.clone();
        tokio::spawn(async move {
            for (after, ev) in script {
                tokio::time::sleep(after).await;
                let s = sim.clone();
                let _ = tokio::task::spawn_blocking(move || match ev {
                    OsEvent::Suspend => s.inject_suspend(),
                    OsEvent::Resume => s.inject_resume(),
                    OsEvent::NetworkChanged => s.inject_network_change(),
                    OsEvent::ClockJump => s.inject_clock_jump(),
                    OsEvent::LateTick => s.inject_late_tick(),
                    OsEvent::SessionEnding => s.inject_session_end(),
                    OsEvent::DisplayOff | OsEvent::DisplayOn => {}
                })
                .await;
            }
        });
    }

    // 8. The event loop. Wake signals (resume notices, a network change, a clock
    // jump, a late tick) within the merge window give one reconnect pass
    // (robustness 3, M3 check 10).
    let mut merger =
        crate::wake::WakeMerger::new(opts.wake_merge.unwrap_or(crate::wake::WAKE_MERGE));
    let token = agent.shutdown_token();
    let reason = loop {
        enum Step {
            Os(OsEvent),
            Relink,
            Stop(ShutdownReason),
        }
        let step = tokio::select! {
            ev = next_os_event(&mut os) => Step::Os(ev),
            _ = agent.inner.relink.notified() => Step::Relink,
            _ = next_stop(&mut stop) => Step::Stop(ShutdownReason::StopRequested),
            _ = token.cancelled() => Step::Stop(ShutdownReason::Requested),
            _ = interrupted(opts.foreground) => Step::Stop(ShutdownReason::Interrupted),
        };
        match step {
            Step::Stop(r) => break r,
            Step::Relink => hooks.on_relink(&agent).await,
            Step::Os(OsEvent::SessionEnding) => {
                info!(
                    event = OsEvent::SessionEnding.tag(),
                    "{}",
                    OsEvent::SessionEnding.sentence()
                );
                break ShutdownReason::SessionEnding;
            }
            Step::Os(ev) => {
                info!(event = ev.tag(), "{}", ev.sentence());
                if crate::wake::is_wake_signal(ev) {
                    if !merger.signal(std::time::Instant::now()) {
                        info!(event = ev.tag(), "Joins the reconnect pass that just ran.");
                        continue;
                    }
                    let (n, _) = merger.counts();
                    info!(
                        event = ev.tag(),
                        pass = n,
                        "Reconnect pass: checking every link again."
                    );
                }
                if ev == OsEvent::Suspend {
                    merger.suspended();
                    let _ =
                        tokio::time::timeout(SUSPEND_GRACE, hooks.on_os_event(&agent, ev)).await;
                    if let Some(o) = os.as_ref() {
                        o.suspend_handled();
                    }
                } else {
                    hooks.on_os_event(&agent, ev).await;
                }
            }
        }
    };

    // 9. Clean shutdown.
    info!(reason = reason.tag(), "{}", reason.sentence());
    token.cancel();
    let limit = if reason == ShutdownReason::SessionEnding {
        SESSION_END_SHUTDOWN_LIMIT
    } else {
        SHUTDOWN_LIMIT
    };
    if tokio::time::timeout(limit, hooks.on_shutdown(&agent, reason))
        .await
        .is_err()
    {
        warn!("Evani.Link's parts took too long to stop; stopping anyway.");
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), beat).await;
    let _ = heartbeat::remove(&dirs.heartbeat_file());
    info!("Evani.Link agent stopped.");
    if reason == ShutdownReason::SessionEnding
        && let Some(o) = os.as_ref()
    {
        o.session_end_handled();
    }
    AgentExit::Clean
}

async fn next_os_event(os: &mut Option<OsEvents>) -> OsEvent {
    if let Some(o) = os.as_mut()
        && let Some(ev) = o.recv().await
    {
        return ev;
    }
    std::future::pending().await
}

async fn next_stop(stop: &mut Option<StopListener>) {
    match stop.as_mut() {
        Some(s) => s.requested().await,
        None => std::future::pending().await,
    }
}

async fn interrupted(enabled: bool) {
    if enabled && tokio::signal::ctrl_c().await.is_ok() {
        return;
    }
    std::future::pending().await
}

/// Rewrites the heartbeat file every [`BEAT_INTERVAL`] until shutdown, then deletes it.
fn spawn_heartbeat(agent: Agent) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let path = agent.dirs().heartbeat_file();
        let token = agent.shutdown_token();
        let mut tick = tokio::time::interval(BEAT_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut warned = false;
        loop {
            tokio::select! {
                _ = token.cancelled() => break,
                _ = tick.tick() => {}
            }
            let beat = heartbeat::for_this_process(&agent.dirs().settings, agent.started_unix());
            let p = path.clone();
            match tokio::task::spawn_blocking(move || heartbeat::write(&p, &beat)).await {
                Ok(Ok(())) => warned = false,
                Ok(Err(e)) if !warned => {
                    warn!("Evani.Link can't write its heartbeat file: {e}");
                    warned = true;
                }
                _ => {}
            }
        }
        let _ = heartbeat::remove(&path);
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::testutil::test_dir;

    #[test]
    fn exit_codes_and_messages() {
        assert_eq!(AgentExit::Clean.code(), 0);
        assert_eq!(AgentExit::AlreadyRunning.code(), 3);
        assert_eq!(
            AgentExit::AlreadyRunning.message().as_deref(),
            Some("Evani.Link is already running.")
        );
        assert_eq!(AgentExit::Failed("x".into()).code(), 1);
    }

    struct Counting {
        started: Arc<AtomicUsize>,
        events: Arc<Mutex<Vec<OsEvent>>>,
        stopped: Arc<Mutex<Option<ShutdownReason>>>,
    }

    impl AgentHooks for Counting {
        fn on_started(&mut self, agent: &Agent) -> impl Future<Output = ()> + Send {
            self.started.fetch_add(1, Ordering::SeqCst);
            let a = agent.clone();
            async move {
                assert!(!a.open_to_jobs(), "off at first start");
                assert!(a.dirs().heartbeat_file().is_file(), "heartbeat written");
            }
        }

        fn on_os_event(
            &mut self,
            agent: &Agent,
            event: OsEvent,
        ) -> impl Future<Output = ()> + Send {
            let events = self.events.clone();
            let a = agent.clone();
            async move {
                let done = {
                    let mut e = events.lock().unwrap();
                    e.push(event);
                    e.contains(&OsEvent::Suspend) && e.contains(&OsEvent::Resume)
                };
                if done {
                    a.request_shutdown();
                }
            }
        }

        fn on_shutdown(
            &mut self,
            _agent: &Agent,
            reason: ShutdownReason,
        ) -> impl Future<Output = ()> + Send {
            *self.stopped.lock().unwrap() = Some(reason);
            async {}
        }
    }

    /// The whole agent in this process with test hooks: start-up order, the
    /// simulated sleep reaching `on_os_event` as Suspend then Resume (M3 check 3),
    /// a clean stop through `request_shutdown`, and the heartbeat removed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hooks_see_start_sleep_wake_and_shutdown() {
        let t = test_dir();
        // Keep the agent from installing its file logger in this test process: a
        // global logger would hold a file in the test folder open after the test.
        let _ =
            tracing::subscriber::set_global_default(tracing::subscriber::NoSubscriber::default());
        let started = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(Mutex::new(None));
        let hooks = Counting {
            started: started.clone(),
            events: events.clone(),
            stopped: stopped.clone(),
        };
        let opts = AgentOptions {
            config_dir: Some(t.path().to_path_buf()),
            simulate_sleep: Some(Duration::from_secs(1)),
            ..Default::default()
        };
        let exit = tokio::time::timeout(Duration::from_secs(30), run_async(opts, hooks))
            .await
            .expect("the agent stops by itself after the simulated wake");
        assert_eq!(exit, AgentExit::Clean);
        assert_eq!(started.load(Ordering::SeqCst), 1);
        let seen: Vec<OsEvent> = events
            .lock()
            .unwrap()
            .iter()
            .copied()
            .filter(|e| matches!(e, OsEvent::Suspend | OsEvent::Resume))
            .collect();
        assert_eq!(seen, vec![OsEvent::Suspend, OsEvent::Resume]);
        assert_eq!(*stopped.lock().unwrap(), Some(ShutdownReason::Requested));
        let d = AgentDirs::under(t.path());
        assert!(
            !d.heartbeat_file().exists(),
            "heartbeat removed on a clean stop"
        );
        assert!(!InstanceLock::is_held(&d), "lock released");
    }

    struct WakeCounting {
        agent: Arc<Mutex<Option<Agent>>>,
        passes: Arc<Mutex<Vec<OsEvent>>>,
    }

    impl AgentHooks for WakeCounting {
        fn on_started(&mut self, agent: &Agent) -> impl Future<Output = ()> + Send {
            *self.agent.lock().unwrap() = Some(agent.clone());
            async {}
        }

        fn on_os_event(
            &mut self,
            _agent: &Agent,
            event: OsEvent,
        ) -> impl Future<Output = ()> + Send {
            self.passes.lock().unwrap().push(event);
            async {}
        }
    }

    /// M3 check 10: an automatic-resume notice alone, a clock jump, a late tick, a
    /// network change and a suspend-resume each give exactly one reconnect pass;
    /// all five wake signals within the merge window give one pass. (The merge
    /// window is shortened from 10 s to 3 s; the signals go through the same
    /// simulator the sleep test uses. That the peer is ready again after a pass is
    /// `product_loopback::simulated_sleep_shows_asleep_then_ready`.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn m3_check10_each_wake_signal_gives_one_pass_and_a_burst_gives_one() {
        let t = test_dir();
        let _ =
            tracing::subscriber::set_global_default(tracing::subscriber::NoSubscriber::default());
        let s = Duration::from_millis;
        let script = vec![
            (s(500), OsEvent::Resume),
            (s(4000), OsEvent::ClockJump),
            (s(4000), OsEvent::LateTick),
            (s(4000), OsEvent::NetworkChanged),
            (s(5000), OsEvent::Suspend),
            (s(500), OsEvent::Resume),
            // The burst: both resume notices, a clock jump, a late tick and a
            // network change (reported 1.5 s later, after it settles).
            (s(6000), OsEvent::Resume),
            (s(100), OsEvent::Resume),
            (s(100), OsEvent::ClockJump),
            (s(100), OsEvent::LateTick),
            (s(100), OsEvent::NetworkChanged),
        ];
        let total: Duration = script.iter().map(|(d, _)| *d).sum();
        let agent = Arc::new(Mutex::new(None));
        let passes = Arc::new(Mutex::new(Vec::new()));
        let hooks = WakeCounting {
            agent: agent.clone(),
            passes: passes.clone(),
        };
        let opts = AgentOptions {
            config_dir: Some(t.path().to_path_buf()),
            wake_merge: Some(Duration::from_secs(3)),
            test_signals: script,
            ..Default::default()
        };
        let run = tokio::spawn(run_async(opts, hooks));
        // Every signal sent, the network change settled, and the window over.
        tokio::time::sleep(total + Duration::from_secs(4)).await;
        let a = agent.lock().unwrap().clone().expect("the agent started");
        a.request_shutdown();
        let exit = tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("the agent stops")
            .unwrap();
        assert_eq!(exit, AgentExit::Clean);
        let seen = passes.lock().unwrap().clone();
        let wake: Vec<OsEvent> = seen
            .iter()
            .copied()
            .filter(|e| crate::wake::is_wake_signal(*e))
            .collect();
        assert_eq!(
            wake,
            vec![
                OsEvent::Resume,
                OsEvent::ClockJump,
                OsEvent::LateTick,
                OsEvent::NetworkChanged,
                OsEvent::Resume,
                OsEvent::Resume,
            ],
            "one pass per lone signal, one for the burst (all seen: {seen:?})"
        );
        assert_eq!(
            seen.iter().filter(|e| **e == OsEvent::Suspend).count(),
            1,
            "the suspend reached the hooks: {seen:?}"
        );
    }
}
