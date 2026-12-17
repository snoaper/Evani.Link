//! Starting the agent at sign-in, and the developer commands
//! `evani-link agent install | uninstall | status` (BUILD-PLAN M3 check 1, 3.2
//! "Windows autostart" and "macOS autostart"; SPEC 9.1, 9.2 "Background").
//!
//! **Windows.** One value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`,
//! named [`RUN_VALUE_NAME`], holding `"<agent exe>" --autostart`. No administrator
//! rights; Task Manager's Startup apps can switch it off, which Windows records under
//! `...\Explorer\StartupApproved\Run` and [`status`] reports. The M12a installer
//! writes the same value; every function here takes the value's name so tests use a
//! unique one and remove it again.
//!
//! **macOS.** A LaunchAgent with `RunAtLoad` and `KeepAlive` ([`launch_agent_plist`]).
//! Developer builds: [`install`] writes `~/Library/LaunchAgents/<label>.plist` and
//! runs `launchctl bootstrap gui/<uid>`; [`uninstall`] runs `launchctl bootout`.
//! The installed app (M12a) instead ships the plist in
//! `Evani.Link.app/Contents/Library/LaunchAgents/<label>.plist`, made with
//! [`PlistProgram::InBundle`], and registers it on first launch with
//! `SMAppService.agent(plistName:).register()` (macOS 13+); it then shows in System
//! Settings, Login Items. That call lives in the app (Swift or objc2), not here.
//!
//! **Stopping.** [`uninstall`] can stop a running agent ([`crate::stop`]) and keeps
//! the data unless `purge` is set.

use std::{
    fmt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    heartbeat,
    paths::{AgentDirs, MARKER_FILE},
    process,
    single_instance::InstanceLock,
    stop::{self, StopError, StopRequest},
};

/// The Run value's name, and the name Task Manager shows (Windows).
pub const RUN_VALUE_NAME: &str = "Evani.Link";
/// The per-user Run key (Windows).
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Task Manager records Startup apps the user switched off (Windows).
pub const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// The LaunchAgent label (macOS). D2 (BUILD-PLAN section 7) fixes the real bundle
/// identifier; the label follows it then.
pub const MAC_LAUNCH_AGENT_LABEL: &str = "app.evani.link.agent";
/// The flag the start-up entry passes, so the agent knows it started at sign-in.
pub const AUTOSTART_FLAG: &str = "--autostart";
/// How long [`uninstall`] waits for the agent to stop by default.
pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// One start-up entry: its name (the Windows Run value, or the macOS label), the
/// agent program, and the arguments after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    pub name: String,
    pub agent_exe: PathBuf,
    pub args: Vec<String>,
}

impl AutostartEntry {
    /// The product's entry: [`RUN_VALUE_NAME`] on Windows, [`MAC_LAUNCH_AGENT_LABEL`]
    /// on macOS, with `--autostart`.
    pub fn product(agent_exe: PathBuf) -> Self {
        let name = if cfg!(target_os = "macos") {
            MAC_LAUNCH_AGENT_LABEL
        } else {
            RUN_VALUE_NAME
        };
        Self::named(name, agent_exe)
    }

    /// An entry with another name (tests use a unique one), with `--autostart`.
    pub fn named(name: &str, agent_exe: PathBuf) -> Self {
        AutostartEntry {
            name: name.to_string(),
            agent_exe,
            args: vec![AUTOSTART_FLAG.to_string()],
        }
    }

    /// Adds `--config-dir <dir>` (tests, and a second agent for development).
    pub fn with_config_dir(mut self, dir: &Path) -> Self {
        self.args.push("--config-dir".into());
        self.args.push(dir.to_string_lossy().into_owned());
        self
    }

    /// The Windows Run value: the program in quotes, then each argument quoted when
    /// it needs it (the rules `CommandLineToArgvW` reads back).
    pub fn windows_command_line(&self) -> String {
        let mut out = format!("\"{}\"", self.agent_exe.display());
        for a in &self.args {
            out.push(' ');
            out.push_str(&quote_windows_arg(a));
        }
        out
    }

    /// The developer LaunchAgent plist for this entry (absolute program path).
    pub fn launch_agent_plist(&self) -> String {
        launch_agent_plist(
            &self.name,
            &PlistProgram::Absolute(self.agent_exe.clone()),
            &self.args,
        )
    }
}

/// The agent program next to the running program (the CLI and the agent ship in
/// one folder: `%LOCALAPPDATA%\Programs\Evani.Link`, or the app bundle's
/// `Contents/MacOS`).
pub fn default_agent_exe() -> Result<PathBuf, AutostartError> {
    let me = std::env::current_exe().map_err(|e| AutostartError::Os(e.to_string()))?;
    let dir = me
        .parent()
        .ok_or_else(|| AutostartError::AgentMissing(me.clone()))?;
    Ok(dir.join(crate::AGENT_EXE_NAME))
}

/// Quotes one argument for a Windows command line (MSVC rules: backslashes are
/// literal unless they come before a quote).
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{0b}', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Where a LaunchAgent plist says the program is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlistProgram {
    /// A full path (developer builds in `~/Library/LaunchAgents`).
    Absolute(PathBuf),
    /// A path inside the app bundle, such as `Contents/MacOS/evani-link-agent`
    /// (the plist the M12a app registers with `SMAppService`).
    InBundle(String),
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// The LaunchAgent plist text (BUILD-PLAN 3.2): `RunAtLoad` starts it at sign-in,
/// `KeepAlive` restarts it if it ends (M3 check 8), `ThrottleInterval` spaces
/// restarts 30 s apart, and `LimitLoadToSessionType` `Aqua` keeps it to the
/// signed-in desktop session.
pub fn launch_agent_plist(label: &str, program: &PlistProgram, args: &[String]) -> String {
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
    s.push_str("<plist version=\"1.0\">\n<dict>\n");
    s.push_str(&format!(
        "\t<key>Label</key>\n\t<string>{}</string>\n",
        xml_escape(label)
    ));
    let first = match program {
        PlistProgram::Absolute(p) => p.to_string_lossy().into_owned(),
        PlistProgram::InBundle(rel) => {
            s.push_str(&format!(
                "\t<key>BundleProgram</key>\n\t<string>{}</string>\n",
                xml_escape(rel)
            ));
            rel.rsplit('/').next().unwrap_or(rel).to_string()
        }
    };
    s.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    s.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(&first)));
    for a in args {
        s.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(a)));
    }
    s.push_str("\t</array>\n");
    s.push_str("\t<key>RunAtLoad</key>\n\t<true/>\n");
    s.push_str("\t<key>KeepAlive</key>\n\t<true/>\n");
    s.push_str("\t<key>ThrottleInterval</key>\n\t<integer>30</integer>\n");
    s.push_str("\t<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>\n");
    s.push_str("</dict>\n</plist>\n");
    s
}

/// Problems with the start-up entry. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum AutostartError {
    #[error("Evani.Link can't find its agent program at {0}.")]
    AgentMissing(PathBuf),
    #[error("Evani.Link couldn't change its start-up entry: {0}")]
    Os(String),
    #[error("Starting Evani.Link at sign-in isn't supported on this system.")]
    Unsupported,
    #[error("Evani.Link is still running, so its data was kept. Stop it first, then try again.")]
    StillRunning,
    #[error("Evani.Link couldn't delete {path}: {source}")]
    Purge {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Stop(#[from] StopError),
}

/// Whether the agent starts at sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartState {
    /// The entry is there and points at this agent.
    On { command: String },
    /// The entry is there, but the user switched it off in Task Manager.
    TurnedOffByUser { command: String },
    /// The entry is there but starts another copy of the agent.
    OtherCopy { command: String },
    /// No entry.
    Off,
    /// This system has no start-up entry support here.
    Unsupported,
}

/// Whether the agent runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    Running {
        pid: u32,
        version: String,
        started_unix: u64,
    },
    /// It holds the lock but its heartbeat is old or missing (starting, or hung).
    NotResponding {
        pid: Option<u32>,
    },
    NotRunning,
    /// Not running, and the last one left its heartbeat behind (it crashed or was
    /// killed).
    StoppedUnexpectedly,
}

/// What `evani-link agent status` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStatus {
    pub autostart: AutostartState,
    pub run: RunState,
}

impl AgentStatus {
    /// True when the agent runs and answers.
    pub fn is_running(&self) -> bool {
        matches!(self.run, RunState::Running { .. })
    }
}

impl fmt::Display for AgentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.run {
            RunState::Running { pid, version, .. } => write!(
                f,
                "Evani.Link is running (version {version}, process {pid})."
            )?,
            RunState::NotResponding { pid: Some(pid) } => write!(
                f,
                "Evani.Link is running (process {pid}) but hasn't checked in for a while."
            )?,
            RunState::NotResponding { pid: None } => {
                write!(f, "Evani.Link is starting, or isn't answering.")?
            }
            RunState::NotRunning => write!(f, "Evani.Link is not running.")?,
            RunState::StoppedUnexpectedly => write!(
                f,
                "Evani.Link is not running. Last time it stopped without closing cleanly."
            )?,
        }
        match &self.autostart {
            AutostartState::On { .. } => write!(f, " It starts when you sign in."),
            AutostartState::TurnedOffByUser { .. } => write!(
                f,
                " Its start-up entry is switched off in Task Manager's Startup apps."
            ),
            AutostartState::OtherCopy { command } => {
                write!(f, " Its start-up entry starts a different copy: {command}")
            }
            AutostartState::Off => write!(f, " It doesn't start when you sign in."),
            AutostartState::Unsupported => Ok(()),
        }
    }
}

/// Options for [`uninstall`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UninstallOptions {
    /// Stop a running agent.
    pub stop_agent: bool,
    /// Also delete the settings, logs and cache folders. Pairings live there (and,
    /// from M2, in the key store, which link-trust removes).
    pub purge: bool,
    /// How long to wait for the agent to stop.
    pub stop_timeout: Duration,
}

impl Default for UninstallOptions {
    fn default() -> Self {
        UninstallOptions {
            stop_agent: true,
            purge: false,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
        }
    }
}

/// What happened to a running agent during [`uninstall`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    NotAsked,
    WasNotRunning,
    Stopped,
    DidNotStop,
}

/// What [`uninstall`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallReport {
    pub entry_removed: bool,
    pub stop: StopOutcome,
    /// Folders deleted by `purge`.
    pub purged: Vec<PathBuf>,
    /// Folders kept (no purge asked, or not recognisably Evani.Link's).
    pub kept: Vec<PathBuf>,
    /// Another copy of Evani.Link (for example the one inside Evani.App) was running
    /// with these settings. It was not stopped and nothing was deleted.
    pub other_copy: Option<OtherCopy>,
}

impl fmt::Display for UninstallReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.entry_removed {
            write!(f, "Evani.Link no longer starts when you sign in.")?;
        } else {
            write!(f, "Evani.Link had no start-up entry.")?;
        }
        match self.stop {
            StopOutcome::NotAsked => {}
            StopOutcome::WasNotRunning => write!(f, " The agent wasn't running.")?,
            StopOutcome::Stopped => write!(f, " The agent was stopped.")?,
            StopOutcome::DidNotStop => write!(
                f,
                " The agent didn't stop in time. It stops when you sign out, or end it in Task Manager."
            )?,
        }
        if let Some(c) = &self.other_copy {
            write!(f, " {}", c.plain_sentence())?;
        }
        for p in &self.purged {
            write!(f, " Deleted {}.", p.display())?;
        }
        for p in &self.kept {
            write!(
                f,
                " Your pairings and settings were kept in {}.",
                p.display()
            )?;
        }
        Ok(())
    }
}

/// Adds the start-up entry (Windows Run value, or the developer LaunchAgent).
/// Returns the command it wrote. Doesn't start the agent on Windows; on macOS
/// `launchctl bootstrap` starts it at once because of `RunAtLoad`.
pub fn install(entry: &AutostartEntry) -> Result<String, AutostartError> {
    if !entry.agent_exe.is_file() {
        return Err(AutostartError::AgentMissing(entry.agent_exe.clone()));
    }
    imp::install(entry)
}

/// The command in the start-up entry with this name, or `None` when there is none.
pub fn installed_command(entry: &AutostartEntry) -> Result<Option<String>, AutostartError> {
    imp::installed_command(entry)
}

/// Removes the start-up entry only. True if there was one.
pub fn remove(entry: &AutostartEntry) -> Result<bool, AutostartError> {
    imp::remove(entry)
}

/// `evani-link agent uninstall [--purge]`: removes the start-up entry, stops the
/// agent if asked, and deletes the data folders only if `purge` (and only folders
/// that hold Evani.Link's marker file, [`MARKER_FILE`]).
pub fn uninstall(
    entry: &AutostartEntry,
    dirs: &AgentDirs,
    opts: UninstallOptions,
) -> Result<UninstallReport, AutostartError> {
    let entry_removed = remove(entry)?;
    // A copy of Evani.Link that is not this install's (Evani.App's own) uses the same
    // settings: leave it running and leave its folder alone, even with `purge`.
    if let Some(other) = other_copy_running(dirs, &entry.agent_exe) {
        return Ok(UninstallReport {
            entry_removed,
            stop: StopOutcome::NotAsked,
            purged: Vec::new(),
            kept: vec![dirs.settings.clone()],
            other_copy: Some(other),
        });
    }
    let stop = if opts.stop_agent {
        stop_and_wait(dirs, opts.stop_timeout)?
    } else {
        StopOutcome::NotAsked
    };
    let mut report = UninstallReport {
        entry_removed,
        stop,
        purged: Vec::new(),
        kept: Vec::new(),
        other_copy: None,
    };
    if !opts.purge {
        report.kept.push(dirs.settings.clone());
        return Ok(report);
    }
    // Still running, or its process not ended yet: nothing is purged (its keys
    // could be written again after the purge).
    if InstanceLock::is_held(dirs) || matches!(report.stop, StopOutcome::DidNotStop) {
        return Err(AutostartError::StillRunning);
    }
    for root in dirs.roots() {
        if !root.exists() {
            continue;
        }
        if !root.join(MARKER_FILE).is_file() {
            report.kept.push(root);
            continue;
        }
        std::fs::remove_dir_all(&root).map_err(|source| AutostartError::Purge {
            path: root.clone(),
            source,
        })?;
        report.purged.push(root);
    }
    Ok(report)
}

/// A running agent that is not this install's program, using the same settings
/// folder. Typical case: Evani.App's built-in Evani.Link on a PC that also has the
/// stand-alone one. Two copies must never share one identity, so the second one
/// stays out of the way, and nothing here may stop or delete the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherCopy {
    pub pid: u32,
    pub version: String,
    pub exe: String,
}

impl OtherCopy {
    /// One plain sentence for the person (no codes).
    pub fn plain_sentence(&self) -> String {
        format!(
            "Another copy of Evani.Link (version {}, from {}) is running with your settings, so it was left alone. If it is the one inside Evani.App, there is nothing to do: Evani.App already includes Evani.Link.",
            self.version, self.exe
        )
    }
}

/// True when both paths name the same file (compared without regard to case on
/// Windows, after resolving links when the files exist).
fn same_exe(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let full = std::fs::canonicalize(p)
            .or_else(|_| std::path::absolute(p))
            .unwrap_or_else(|_| p.to_path_buf());
        let text = full.to_string_lossy().into_owned();
        if cfg!(windows) {
            text.replace('/', "\\").to_lowercase()
        } else {
            text
        }
    };
    norm(a) == norm(b)
}

/// The agent holding `dirs`'s lock, when its program file is not `my_agent_exe`.
/// `None` when nobody holds the lock, the holder is this install's own agent, or
/// the holder has not written its heartbeat yet.
pub fn other_copy_running(dirs: &AgentDirs, my_agent_exe: &Path) -> Option<OtherCopy> {
    if !InstanceLock::is_held(dirs) {
        return None;
    }
    let hb = heartbeat::read(&dirs.heartbeat_file()).ok().flatten()?;
    if !process::pid_alive(hb.pid) || same_exe(Path::new(&hb.exe), my_agent_exe) {
        return None;
    }
    Some(OtherCopy {
        pid: hb.pid,
        version: hb.version,
        exe: hb.exe,
    })
}

/// Asks the agent to stop and waits up to `timeout`, for its lock to be let go and
/// then for its process to end: a key-store call still running in it could
/// otherwise land after a purge that follows.
pub fn stop_and_wait(dirs: &AgentDirs, timeout: Duration) -> Result<StopOutcome, AutostartError> {
    let end = Instant::now() + timeout;
    loop {
        // Read before asking: the agent removes its heartbeat before it lets go.
        let pid = heartbeat::read(&dirs.heartbeat_file())
            .ok()
            .flatten()
            .map(|h| h.pid);
        match stop::request_stop(dirs) {
            Ok(StopRequest::NotRunning) => return Ok(StopOutcome::WasNotRunning),
            Ok(StopRequest::Sent) => {
                let left = end.saturating_duration_since(Instant::now());
                if !stop::wait_for_exit(dirs, left) {
                    return Ok(StopOutcome::DidNotStop);
                }
                while pid.is_some_and(process::pid_alive) {
                    if Instant::now() >= end {
                        return Ok(StopOutcome::DidNotStop);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                return Ok(StopOutcome::Stopped);
            }
            // Still starting: it has the lock but not yet its stop event or heartbeat.
            Err(StopError::NoHeartbeat) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(StopError::NoHeartbeat) => return Ok(StopOutcome::DidNotStop),
            Err(e) => return Err(e.into()),
        }
    }
}

/// `evani-link agent status`: the start-up entry and whether the agent runs.
pub fn status(entry: &AutostartEntry, dirs: &AgentDirs) -> Result<AgentStatus, AutostartError> {
    let autostart = imp::autostart_state(entry)?;
    Ok(AgentStatus {
        autostart,
        run: run_state(dirs),
    })
}

/// Whether the agent for `dirs` runs, from the lock and the heartbeat file.
pub fn run_state(dirs: &AgentDirs) -> RunState {
    let held = InstanceLock::is_held(dirs);
    let hb = heartbeat::read(&dirs.heartbeat_file()).ok().flatten();
    let now = heartbeat::now_unix();
    match (held, hb) {
        (true, Some(hb)) if hb.is_fresh(now) && process::pid_alive(hb.pid) => RunState::Running {
            pid: hb.pid,
            version: hb.version,
            started_unix: hb.started_unix,
        },
        (true, Some(hb)) => RunState::NotResponding { pid: Some(hb.pid) },
        (true, None) => RunState::NotResponding { pid: None },
        (false, Some(_)) => RunState::StoppedUnexpectedly,
        (false, None) => RunState::NotRunning,
    }
}

/// True when two start-up commands start the same program (compared without regard
/// to case on Windows).
fn same_program(installed: &str, entry: &AutostartEntry) -> bool {
    let exe = entry.agent_exe.to_string_lossy();
    if cfg!(windows) {
        installed.to_lowercase().contains(&exe.to_lowercase())
    } else {
        installed.contains(exe.as_ref()) || installed.contains(&xml_escape(&exe))
    }
}

#[cfg(windows)]
mod imp {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR},
            System::Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
                RegGetValueW, RegSetKeyValueW,
            },
        },
        core::HSTRING,
    };

    use super::{
        AutostartEntry, AutostartError, AutostartState, RUN_KEY, STARTUP_APPROVED_KEY, same_program,
    };

    fn os_err(e: WIN32_ERROR) -> AutostartError {
        AutostartError::Os(std::io::Error::from_raw_os_error(e.0 as i32).to_string())
    }

    /// Writes a REG_SZ value under HKCU.
    fn set_string(key: &str, name: &str, value: &str) -> Result<(), AutostartError> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = u32::try_from(wide.len() * 2)
            .map_err(|_| AutostartError::Os("the command is too long".into()))?;
        // SAFETY: `wide` is a NUL-terminated UTF-16 buffer of `bytes` bytes.
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(wide.as_ptr().cast()),
                bytes,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(os_err(r))
        }
    }

    /// Reads a value's raw bytes under HKCU, or `None` when it doesn't exist.
    fn get_raw(
        key: &str,
        name: &str,
        flags: windows::Win32::System::Registry::REG_ROUTINE_FLAGS,
    ) -> Result<Option<Vec<u8>>, AutostartError> {
        let (k, n) = (HSTRING::from(key), HSTRING::from(name));
        for _ in 0..3 {
            let mut size = 0u32;
            // SAFETY: a size query; no buffer is written.
            let r = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &k,
                    &n,
                    flags,
                    None,
                    None,
                    Some(&mut size),
                )
            };
            if r == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if r != ERROR_SUCCESS {
                return Err(os_err(r));
            }
            let mut buf = vec![0u8; size as usize + 2];
            let mut len = buf.len() as u32;
            // SAFETY: `buf` holds `len` writable bytes.
            let r = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &k,
                    &n,
                    flags,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut len),
                )
            };
            if r == ERROR_MORE_DATA {
                continue; // It grew between the two calls.
            }
            if r == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if r != ERROR_SUCCESS {
                return Err(os_err(r));
            }
            buf.truncate(len as usize);
            return Ok(Some(buf));
        }
        Err(AutostartError::Os(
            "the start-up entry kept changing while it was read".into(),
        ))
    }

    /// Reads a REG_SZ value under HKCU.
    pub(super) fn get_string(key: &str, name: &str) -> Result<Option<String>, AutostartError> {
        let Some(bytes) = get_raw(key, name, RRF_RT_REG_SZ)? else {
            return Ok(None);
        };
        let wide: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        Ok(Some(String::from_utf16_lossy(&wide)))
    }

    /// Deletes a value under HKCU. True if it was there.
    pub(super) fn delete(key: &str, name: &str) -> Result<bool, AutostartError> {
        // SAFETY: plain registry call with valid strings.
        let r = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name))
        };
        if r == ERROR_SUCCESS {
            Ok(true)
        } else if r == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(os_err(r))
        }
    }

    pub(super) fn install(entry: &AutostartEntry) -> Result<String, AutostartError> {
        let command = entry.windows_command_line();
        set_string(RUN_KEY, &entry.name, &command)?;
        Ok(command)
    }

    pub(super) fn installed_command(
        entry: &AutostartEntry,
    ) -> Result<Option<String>, AutostartError> {
        get_string(RUN_KEY, &entry.name)
    }

    pub(super) fn remove(entry: &AutostartEntry) -> Result<bool, AutostartError> {
        let removed = delete(RUN_KEY, &entry.name)?;
        // Task Manager's on/off note for the entry; harmless if missing.
        let _ = delete(STARTUP_APPROVED_KEY, &entry.name);
        Ok(removed)
    }

    /// Task Manager writes 12 bytes; an odd first byte means "switched off".
    fn turned_off_by_user(name: &str) -> bool {
        matches!(
            get_raw(STARTUP_APPROVED_KEY, name, RRF_RT_REG_BINARY),
            Ok(Some(b)) if b.first().is_some_and(|x| x & 1 == 1)
        )
    }

    pub(super) fn autostart_state(
        entry: &AutostartEntry,
    ) -> Result<AutostartState, AutostartError> {
        let Some(command) = installed_command(entry)? else {
            return Ok(AutostartState::Off);
        };
        if !same_program(&command, entry) {
            return Ok(AutostartState::OtherCopy { command });
        }
        if turned_off_by_user(&entry.name) {
            return Ok(AutostartState::TurnedOffByUser { command });
        }
        Ok(AutostartState::On { command })
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::{path::PathBuf, process::Command};

    use super::{AutostartEntry, AutostartError, AutostartState, same_program};

    fn launch_agents_dir() -> Result<PathBuf, AutostartError> {
        dirs::home_dir()
            .map(|h| h.join("Library").join("LaunchAgents"))
            .ok_or_else(|| AutostartError::Os("this user's home folder can't be found".into()))
    }

    fn plist_path(entry: &AutostartEntry) -> Result<PathBuf, AutostartError> {
        Ok(launch_agents_dir()?.join(format!("{}.plist", entry.name)))
    }

    fn domain() -> String {
        // SAFETY: getuid has no failure mode.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn launchctl(args: &[&str]) -> Result<std::process::Output, AutostartError> {
        Command::new("/bin/launchctl")
            .args(args)
            .output()
            .map_err(|e| AutostartError::Os(format!("launchctl can't be started: {e}")))
    }

    fn is_loaded(entry: &AutostartEntry) -> bool {
        let target = format!("{}/{}", domain(), entry.name);
        launchctl(&["print", &target]).is_ok_and(|o| o.status.success())
    }

    pub(super) fn install(entry: &AutostartEntry) -> Result<String, AutostartError> {
        let dir = launch_agents_dir()?;
        std::fs::create_dir_all(&dir).map_err(|e| AutostartError::Os(e.to_string()))?;
        let path = plist_path(entry)?;
        let text = entry.launch_agent_plist();
        std::fs::write(&path, &text).map_err(|e| AutostartError::Os(e.to_string()))?;
        if is_loaded(entry) {
            let target = format!("{}/{}", domain(), entry.name);
            let _ = launchctl(&["bootout", &target]);
        }
        let p = path.to_string_lossy().into_owned();
        let out = launchctl(&["bootstrap", &domain(), &p])?;
        if !out.status.success() {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(AutostartError::Os(format!(
                "launchctl bootstrap failed: {msg}"
            )));
        }
        Ok(text)
    }

    pub(super) fn installed_command(
        entry: &AutostartEntry,
    ) -> Result<Option<String>, AutostartError> {
        match std::fs::read_to_string(plist_path(entry)?) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AutostartError::Os(e.to_string())),
        }
    }

    pub(super) fn remove(entry: &AutostartEntry) -> Result<bool, AutostartError> {
        let mut removed = false;
        if is_loaded(entry) {
            // bootout also stops the agent launchd started (it sends SIGTERM).
            let target = format!("{}/{}", domain(), entry.name);
            let _ = launchctl(&["bootout", &target]);
            removed = true;
        }
        match std::fs::remove_file(plist_path(entry)?) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(AutostartError::Os(e.to_string())),
        }
        Ok(removed)
    }

    pub(super) fn autostart_state(
        entry: &AutostartEntry,
    ) -> Result<AutostartState, AutostartError> {
        let Some(text) = installed_command(entry)? else {
            return Ok(AutostartState::Off);
        };
        let command = plist_path(entry)?.to_string_lossy().into_owned();
        if !same_program(&text, entry) {
            return Ok(AutostartState::OtherCopy { command });
        }
        if !is_loaded(entry) {
            return Ok(AutostartState::TurnedOffByUser { command });
        }
        Ok(AutostartState::On { command })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::{AutostartEntry, AutostartError, AutostartState};

    pub(super) fn install(_entry: &AutostartEntry) -> Result<String, AutostartError> {
        Err(AutostartError::Unsupported)
    }

    pub(super) fn installed_command(
        _entry: &AutostartEntry,
    ) -> Result<Option<String>, AutostartError> {
        Ok(None)
    }

    pub(super) fn remove(_entry: &AutostartEntry) -> Result<bool, AutostartError> {
        Ok(false)
    }

    pub(super) fn autostart_state(
        _entry: &AutostartEntry,
    ) -> Result<AutostartState, AutostartError> {
        Ok(AutostartState::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::test_dir;

    /// Writes the heartbeat of a made-up agent (this test process stands in for it) and
    /// takes the one-agent lock, as the running agent would.
    fn pretend_agent_runs(dirs: &AgentDirs, exe: &Path) -> InstanceLock {
        dirs.create_all().unwrap();
        let lock = InstanceLock::acquire(dirs).unwrap();
        let mut hb = heartbeat::for_this_process(&dirs.settings, heartbeat::now_unix());
        hb.exe = exe.to_string_lossy().into_owned();
        hb.version = "0.4.1".into();
        heartbeat::write(&dirs.heartbeat_file(), &hb).unwrap();
        lock
    }

    /// Evani.App's built-in copy and a stand-alone install share one settings folder:
    /// the stand-alone side must see it, must not stop it, and must not delete its folder.
    #[test]
    fn another_copy_is_seen_left_running_and_its_folder_kept() {
        let t = test_dir();
        let dirs = AgentDirs::under(t.path());
        let theirs = t.path().join("Evani.App").join("evani-link-agent.exe");
        let mine = t.path().join("Programs").join("evani-link-agent.exe");
        assert!(
            other_copy_running(&dirs, &mine).is_none(),
            "nothing runs yet"
        );
        let lock = pretend_agent_runs(&dirs, &theirs);

        let seen = other_copy_running(&dirs, &mine).expect("the other copy is seen");
        assert_eq!(seen.version, "0.4.1");
        assert!(
            seen.plain_sentence()
                .contains("Evani.App already includes Evani.Link")
        );
        assert!(
            other_copy_running(&dirs, &theirs).is_none(),
            "the running copy itself is not 'another' copy"
        );

        let name = format!("Evani.Link.guard-test.{}", std::process::id());
        let entry = AutostartEntry::named(&name, mine.clone()).with_config_dir(t.path());
        std::fs::write(dirs.settings.join("device.key"), b"identity").unwrap();
        let report = uninstall(
            &entry,
            &dirs,
            UninstallOptions {
                purge: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            report.stop,
            StopOutcome::NotAsked,
            "it was not asked to stop"
        );
        assert!(report.purged.is_empty(), "nothing deleted");
        assert_eq!(report.other_copy.as_ref(), Some(&seen));
        assert!(report.to_string().contains("was left alone"));
        assert!(dirs.settings.join("device.key").is_file(), "identity kept");
        assert!(InstanceLock::is_held(&dirs), "the other copy still runs");
        assert!(dirs.heartbeat_file().is_file(), "and still reports");
        drop(lock);
    }

    #[test]
    fn product_entry_is_the_quoted_exe_then_autostart() {
        let e = AutostartEntry::product(PathBuf::from(
            r"C:\Users\A B\AppData\Local\Programs\Evani.Link\evani-link-agent.exe",
        ));
        assert_eq!(
            e.windows_command_line(),
            r#""C:\Users\A B\AppData\Local\Programs\Evani.Link\evani-link-agent.exe" --autostart"#
        );
        #[cfg(windows)]
        assert_eq!(e.name, "Evani.Link");
    }

    #[test]
    fn arguments_are_quoted_the_way_windows_reads_them() {
        assert_eq!(quote_windows_arg("plain"), "plain");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(quote_windows_arg(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quote_windows_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
    }

    /// Round trip through the real Windows parser.
    #[cfg(windows)]
    #[test]
    fn command_line_parses_back_with_command_line_to_argv() {
        use windows::{
            Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW},
            core::HSTRING,
        };
        let e = AutostartEntry::named("x", PathBuf::from(r"C:\Program Files\E L\agent.exe"))
            .with_config_dir(Path::new(r"C:\tmp\with space\"));
        let line = e.windows_command_line();
        let mut n = 0i32;
        // SAFETY: valid string; the result is freed with LocalFree below.
        let argv = unsafe { CommandLineToArgvW(&HSTRING::from(line.as_str()), &mut n) };
        assert!(!argv.is_null());
        let mut got = Vec::new();
        for i in 0..n as usize {
            // SAFETY: argv has n valid entries.
            got.push(unsafe { (*argv.add(i)).to_string().unwrap() });
        }
        // SAFETY: argv came from CommandLineToArgvW.
        unsafe {
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(argv.cast())));
        }
        assert_eq!(
            got,
            vec![
                r"C:\Program Files\E L\agent.exe".to_string(),
                "--autostart".into(),
                "--config-dir".into(),
                r"C:\tmp\with space\".into()
            ]
        );
    }

    #[test]
    fn launch_agent_plist_has_run_at_load_keep_alive_and_escaped_args() {
        let e = AutostartEntry::named(
            MAC_LAUNCH_AGENT_LABEL,
            PathBuf::from("/Applications/Evani.Link.app/Contents/MacOS/evani-link-agent"),
        )
        .with_config_dir(Path::new("/tmp/a&b"));
        let p = e.launch_agent_plist();
        assert!(p.contains("<key>Label</key>\n\t<string>app.evani.link.agent</string>"));
        assert!(p.contains("<key>RunAtLoad</key>\n\t<true/>"));
        assert!(p.contains("<key>KeepAlive</key>\n\t<true/>"));
        assert!(p.contains(
            "<string>/Applications/Evani.Link.app/Contents/MacOS/evani-link-agent</string>"
        ));
        assert!(p.contains("<string>--autostart</string>"));
        assert!(p.contains("<string>/tmp/a&amp;b</string>"));
        assert!(!p.contains("BundleProgram"));
        let b = launch_agent_plist(
            MAC_LAUNCH_AGENT_LABEL,
            &PlistProgram::InBundle("Contents/MacOS/evani-link-agent".into()),
            &[AUTOSTART_FLAG.into()],
        );
        assert!(b.contains(
            "<key>BundleProgram</key>\n\t<string>Contents/MacOS/evani-link-agent</string>"
        ));
        assert!(b.contains("<string>evani-link-agent</string>"));
    }

    #[test]
    fn install_refuses_a_missing_agent_program() {
        let e = AutostartEntry::named("Evani.Link.test-missing", PathBuf::from("no/such/agent"));
        assert!(matches!(install(&e), Err(AutostartError::AgentMissing(_))));
    }

    #[test]
    fn status_sentences_are_plain() {
        let s = AgentStatus {
            autostart: AutostartState::Off,
            run: RunState::NotRunning,
        };
        assert_eq!(
            s.to_string(),
            "Evani.Link is not running. It doesn't start when you sign in."
        );
        let s = AgentStatus {
            autostart: AutostartState::On {
                command: "x".into(),
            },
            run: RunState::Running {
                pid: 42,
                version: "0.2.0".into(),
                started_unix: 1,
            },
        };
        assert_eq!(
            s.to_string(),
            "Evani.Link is running (version 0.2.0, process 42). It starts when you sign in."
        );
    }

    #[test]
    fn uninstall_purge_only_deletes_marked_folders() {
        let t = test_dir();
        let d = AgentDirs::under(&t.path().join("data"));
        d.create_all().unwrap();
        std::fs::write(d.settings.join("agent-settings.json"), "{}").unwrap();
        let entry = AutostartEntry::named(
            &format!("Evani.Link.test-purge-{}", std::process::id()),
            std::env::current_exe().unwrap(),
        );
        // Without purge: kept.
        let r = uninstall(&entry, &d, UninstallOptions::default()).unwrap();
        assert!(!r.entry_removed);
        assert_eq!(r.stop, StopOutcome::WasNotRunning);
        assert!(d.settings.is_dir());
        assert!(r.to_string().contains("were kept"), "{r}");
        // A folder without the marker is never deleted.
        let plain = AgentDirs::under(&t.path().join("not-ours"));
        std::fs::create_dir_all(&plain.settings).unwrap();
        let opts = UninstallOptions {
            purge: true,
            ..Default::default()
        };
        let r = uninstall(&entry, &plain, opts).unwrap();
        assert!(r.purged.is_empty());
        assert!(plain.settings.is_dir());
        // With purge and the marker: deleted.
        let r = uninstall(&entry, &d, opts).unwrap();
        assert_eq!(r.purged, vec![d.settings.clone()]);
        assert!(!d.settings.exists());
    }

    /// BUILD-PLAN M3 check 1, registry half: `install` writes the Run value under the
    /// name given (a unique test name), the test reads it back from the registry
    /// itself, `status` sees it, and `uninstall` removes it. The process half (start
    /// the entry's command, no window, stop) is `tests/agent_process.rs`.
    #[cfg(windows)]
    #[test]
    fn check1_install_writes_run_value_and_uninstall_removes_it() {
        let name = format!("Evani.Link.test-unit-{}", std::process::id());
        let exe = std::env::current_exe().unwrap();
        let entry = AutostartEntry::named(&name, exe.clone());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = imp::delete(RUN_KEY, &self.0);
            }
        }
        let _cleanup = Cleanup(name.clone());

        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();

        let written = install(&entry).unwrap();
        let read_back = imp::get_string(RUN_KEY, &name).unwrap();
        assert_eq!(read_back.as_deref(), Some(written.as_str()));
        assert_eq!(written, format!("\"{}\" --autostart", exe.display()));
        let st = status(&entry, &d).unwrap();
        assert!(matches!(st.autostart, AutostartState::On { .. }), "{st:?}");
        assert_eq!(st.run, RunState::NotRunning);

        let other = AutostartEntry::named(&name, PathBuf::from(r"C:\other\agent.exe"));
        assert!(matches!(
            status(&other, &d).unwrap().autostart,
            AutostartState::OtherCopy { .. }
        ));

        let r = uninstall(&entry, &d, UninstallOptions::default()).unwrap();
        assert!(r.entry_removed);
        assert_eq!(imp::get_string(RUN_KEY, &name).unwrap(), None);
        assert_eq!(status(&entry, &d).unwrap().autostart, AutostartState::Off);
    }
}
