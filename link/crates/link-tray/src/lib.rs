//! The parts of the tray app that don't need a window: what the tray shows for
//! a given agent state, the restart guard, and the checks on requests the window
//! passes to the local API. `main.rs` holds the Tauri app itself.
//!
//! Depends on `link-api` only, never on `link-core` (BUILD-PLAN 3.3, M10 check 1).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use link_api::{JobLists, JobState, LinkState, Peer, Status};

/// The tray icon's four states (BUILD-PLAN M10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayLook {
    /// Every paired computer is linked.
    Linked,
    /// At least one paired computer isn't linked yet.
    Waiting,
    /// A job runs here or for this computer.
    Running,
    /// Not running, paused, or nothing paired.
    Off,
}

impl TrayLook {
    /// The dot's colour (RGBA).
    pub fn colour(self) -> [u8; 4] {
        match self {
            TrayLook::Linked => [31, 157, 85, 255],
            TrayLook::Waiting => [217, 138, 0, 255],
            TrayLook::Running => [47, 111, 222, 255],
            TrayLook::Off => [138, 147, 163, 255],
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            TrayLook::Linked => "linked",
            TrayLook::Waiting => "waiting",
            TrayLook::Running => "running",
            TrayLook::Off => "off",
        }
    }
}

/// Everything the tray shows, worked out from the API's answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    pub look: TrayLook,
    /// The first menu line: "Open to jobs", "Running a job for Laptop A" ...
    pub status_line: String,
    /// The hover text.
    pub tooltip: String,
    pub open: bool,
    pub paused: bool,
    /// One line per paired computer: "Omen 16: Linked".
    pub computers: Vec<String>,
    /// Shared keyboard and mouse (Premium): what the tray offers for it.
    pub input: InputMenu,
    /// "Detailed log for 1 hour" is on: a small marker in the tray (robustness 9).
    pub detailed_log: bool,
}

/// The tray's part of shared keyboard and mouse and "Paste from".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputMenu {
    /// Show the "Paste from…" submenu (Premium is on here).
    pub paste_menu: bool,
    /// One entry per paired computer with something copied: (its ID, the line).
    pub paste_from: Vec<(String, String)>,
    /// "Bring my mouse and keyboard back" / "Stop Omen 16 using this PC", only
    /// while one PC controls the other.
    pub release: Option<String>,
    /// While one PC controls the other: the tray's status line and tooltip say so
    /// (and how to stop it). There is no on-screen banner: the owner decided the
    /// pointer moving across is notice enough (SPEC 16).
    pub state_line: Option<String>,
}

impl InputMenu {
    /// What the tray shows for the agent's `GET /v1/input` and `GET /v1/clipboard`
    /// (either may be missing: an older agent, or a moment's error).
    pub fn from_api(
        input: Option<&link_api::InputState>,
        clip: Option<&link_api::ClipboardState>,
    ) -> InputMenu {
        let Some(i) = input else {
            return InputMenu::default();
        };
        let other = i.other.as_ref().map(|o| o.name.as_str()).unwrap_or("");
        let (release, state_line) = match i.mode.as_str() {
            "controlling" => (
                Some("Bring my mouse and keyboard back".to_string()),
                Some(format!(
                    "This PC's mouse and keyboard are on {other} ({} brings them back)",
                    i.hotkey
                )),
            ),
            "controlled" => (
                Some(format!("Stop {other} using this PC")),
                Some(format!("{other} is using this PC ({} stops it)", i.hotkey)),
            ),
            // An administrator prompt sent the mouse and keyboard home: the tray
            // says where it must be answered (the agent's notice says
            // "administrator prompt" for exactly that, and drops it once the
            // prompt on this PC is gone or the pointer crosses again).
            _ => (
                None,
                i.notice
                    .as_ref()
                    .filter(|n| n.contains("administrator prompt"))
                    .cloned(),
            ),
        };
        let paste_from = clip
            .map(|c| {
                c.peers
                    .iter()
                    .map(|o| {
                        (
                            o.peer.id.to_string(),
                            format!("Paste from {} ({})", o.peer.name, o.text),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        InputMenu {
            paste_menu: i.premium,
            paste_from,
            release,
            state_line,
        }
    }
}

impl TrayView {
    /// The tray when the agent can't be reached.
    pub fn agent_down(sentence: &str) -> TrayView {
        TrayView {
            look: TrayLook::Off,
            status_line: "Evani.Link isn't running".into(),
            tooltip: format!("Evani.Link: {sentence}"),
            open: false,
            paused: false,
            computers: Vec::new(),
            input: InputMenu::default(),
            detailed_log: false,
        }
    }

    pub fn from_api(status: &Status, peers: &[Peer], jobs: Option<&JobLists>) -> TrayView {
        let running = jobs.is_some_and(|j| {
            j.sent
                .iter()
                .chain(j.running_for_others.iter())
                .any(|x| x.state == JobState::Running)
        });
        let linked = peers.iter().filter(|p| p.link == LinkState::Ready).count();
        let look = if status.paused || peers.is_empty() {
            TrayLook::Off
        } else if running || !status.open.running_for.is_empty() {
            TrayLook::Running
        } else if linked == peers.len() {
            TrayLook::Linked
        } else {
            TrayLook::Waiting
        };
        let status_line = if status.paused {
            "Paused".to_string()
        } else {
            status.open.text.clone()
        };
        let links = match peers.len() {
            0 => "no computers paired yet".to_string(),
            n if linked == n => format!("{n} of {n} linked"),
            n => format!("{linked} of {n} linked"),
        };
        TrayView {
            look,
            tooltip: format!("Evani.Link: {status_line}, {links}"),
            status_line,
            open: status.open.open,
            paused: status.paused,
            computers: peers.iter().map(computer_line).collect(),
            input: InputMenu::default(),
            detailed_log: false,
        }
    }

    /// Adds shared keyboard and mouse (from `GET /v1/input`): while one PC controls
    /// the other, the status line and tooltip say so.
    pub fn with_input(mut self, input: InputMenu) -> TrayView {
        if let Some(line) = &input.state_line {
            self.tooltip = format!("Evani.Link: {line}");
            self.status_line = line.clone();
        }
        self.input = input;
        self
    }

    /// Adds the detailed-log marker (from `GET /v1/settings`).
    pub fn with_detailed_log(mut self, on: bool) -> TrayView {
        self.detailed_log = on;
        if on {
            self.tooltip.push_str(" · Detailed log on");
        }
        self
    }
}

/// One tray menu line per computer, with "trying again in N s" while it is not
/// linked (robustness 2) and "Asleep or off" while it sleeps.
/// "Home network" or "Internet" for a link on a direct path (0.5.0: over the
/// internet the other PC is used full screen with its hotkey, and files aren't
/// dragged across).
pub fn place_words(p: &Peer) -> Option<&'static str> {
    match p.path.kind {
        link_api::PathKind::DirectSameNetwork | link_api::PathKind::DirectThisComputer => {
            Some("Home network")
        }
        link_api::PathKind::DirectInternet => Some("Internet"),
        _ => None,
    }
}

pub fn computer_line(p: &Peer) -> String {
    match (p.link, p.retry_in_secs) {
        (LinkState::Ready, _) => match place_words(p) {
            Some(w) => format!("{}: {} · {w}", p.name, p.link_text),
            None => format!("{}: {}", p.name, p.link_text),
        },
        (LinkState::Asleep, _) => format!("{}: Asleep or off", p.name),
        (_, Some(0)) => format!("{}: {}, trying again now", p.name, p.link_text),
        (_, Some(n)) => format!("{}: {}, trying again in {n} s", p.name, p.link_text),
        (_, None) => format!("{}: {}", p.name, p.link_text),
    }
}

/// A 32 x 32 RGBA picture of the tray dot for a state.
pub fn tray_icon_rgba(look: TrayLook) -> (Vec<u8>, u32, u32) {
    const N: u32 = 32;
    let [r, g, b, _] = look.colour();
    let mut px = vec![0u8; (N * N * 4) as usize];
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            // Outer ring of the brand blue, then the state colour inside.
            let (col, a) = if d <= 9.5 {
                ([r, g, b], 1.0)
            } else if d <= 14.5 {
                ([47, 111, 222], 1.0)
            } else if d <= 15.5 {
                ([47, 111, 222], 15.5 - d)
            } else {
                ([0, 0, 0], 0.0)
            };
            let i = ((y * N + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&[col[0], col[1], col[2], (a * 255.0) as u8]);
        }
    }
    (px, N, N)
}

/// The restart guard (BUILD-PLAN M3 check 9, M10 check 12): restart a program
/// that died at once, then once more after 1 s; a third quick death stops the
/// restarts and the window says so. A run of `reset_after` resets the count.
#[derive(Debug, Clone)]
pub struct RestartGuard {
    reset_after: Duration,
    restarts: u32,
    last_start: Option<Instant>,
}

/// What to do after the watched program died.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartStep {
    Now,
    After(Duration),
    GiveUp,
}

/// The sentence when the guard gave up.
pub const STOPPED_ITSELF: &str =
    "Evani.Link stopped itself after crashing several times. Choose Restart to start it again.";

impl RestartGuard {
    pub fn new(reset_after: Duration) -> Self {
        RestartGuard {
            reset_after,
            restarts: 0,
            last_start: None,
        }
    }

    /// The program was started (by us or anyone).
    pub fn started(&mut self, at: Instant) {
        self.last_start = Some(at);
    }

    /// The program died at `at`: what next.
    pub fn died(&mut self, at: Instant) -> RestartStep {
        if self
            .last_start
            .is_some_and(|s| at.saturating_duration_since(s) >= self.reset_after)
        {
            self.restarts = 0;
        }
        self.restarts += 1;
        match self.restarts {
            1 => RestartStep::Now,
            2 => RestartStep::After(Duration::from_secs(1)),
            _ => RestartStep::GiveUp,
        }
    }

    /// The owner chose Restart: start again with a fresh count.
    pub fn reset(&mut self) {
        self.restarts = 0;
    }
}

/// What the tray does when it finds the agent dead (M10 check 12): start it again
/// by the guard's numbers (at once, then after 1 s); when the guard gives up, show
/// [`STOPPED_ITSELF`] and wait for the owner's Restart (the menu action resets the
/// guard and starts the agent itself). Returns the step taken.
pub async fn after_agent_died(
    guard: &std::sync::Mutex<RestartGuard>,
    restart: &tokio::sync::Notify,
    mut start: impl FnMut() -> bool,
    mut show: impl FnMut(&str),
) -> RestartStep {
    let step = guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .died(Instant::now());
    match step {
        RestartStep::Now => {
            start();
        }
        RestartStep::After(d) => {
            tokio::time::sleep(d).await;
            start();
        }
        RestartStep::GiveUp => {
            show(STOPPED_ITSELF);
            restart.notified().await;
        }
    }
    step
}

/// The window may only call the local API's own routes with the usual methods.
/// The full-screen view's window on monitor `m` (from the agent's
/// `remote_view.monitor`): x, y, width and height in physical pixels, at least
/// 200x150 so a bad size never makes an invisible window.
pub fn view_window_rect(m: &link_api::MonitorBox) -> (i32, i32, u32, u32) {
    (m.x, m.y, m.w.max(200) as u32, m.h.max(150) as u32)
}

pub fn allowed_request(method: &str, path: &str) -> Result<(), String> {
    if !matches!(method, "GET" | "POST" | "PUT" | "DELETE") {
        return Err(format!(
            "The window asked for an unknown method ({method})."
        ));
    }
    if !path.starts_with("/v1/") || path.contains("..") || path.contains('\\') {
        return Err("The window asked for something outside Evani.Link's API.".into());
    }
    if path.starts_with("/v1/events") {
        return Err("Events reach the window through the tray app.".into());
    }
    if (path.starts_with("/v1/mic/sources/") || path.starts_with("/v1/camera/sources/"))
        && path.split('?').next().is_some_and(|p| {
            matches!(
                p.trim_end_matches('/').rsplit('/').next(),
                Some("stream" | "listen")
            )
        })
    {
        return Err("Use the dedicated camera and microphone controls for media streams.".into());
    }
    if is_screen_stream(path) {
        return Err("Pictures reach the window through the tray app's screen_watch.".into());
    }
    Ok(())
}

/// Only one tray app runs per settings folder. When it is started again, the
/// new copy asks the running one to show its window if it was itself asked to
/// (`--show`: the Start menu entry or the installer's last step), then exits
/// with code 0 (so the agent's tray guard does not restart it). The agent
/// starting its tray while one already runs (no `--show`) shows nothing.
pub fn second_launch_shows_window(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|a| a == "--show")
}

/// The names of the "one tray app" lock and of its "show your window" signal,
/// made from the agent's API address, which is already unique per user and
/// settings folder (`\\.\pipe\evani-link-<hash>`, or a socket path). So a test
/// agent with its own settings folder gets its own tray beside the real one.
pub fn one_copy_names(api_address: &str) -> (String, String) {
    let tail = api_address
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(api_address)
        .trim_end_matches(".sock");
    let tail: String = tail
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    (
        format!("Local\\{tail}-tray"),
        format!("Local\\{tail}-tray-show"),
    )
}

/// `GET /v1/screen/sources/{id}/stream`: a picture stream, not one answer.
pub fn is_screen_stream(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    path.starts_with("/v1/screen/sources/")
        && matches!(
            path.trim_end_matches('/').rsplit('/').next(),
            Some("stream" | "sound")
        )
}

// ------------------------------------------------ the windows' web view (WebView2)

/// Tauri's own WebView2 switches (no mini menu, no SmartScreen, autoplay).
pub const WEBVIEW_ARGS_OLD: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

/// The switches every window's WebView2 starts with. All the windows share one
/// browser process, so they must all use the same ones. Tauri's own, plus
/// `--disable-renderer-backgrounding`: WebView2 drops the page process of a hidden
/// window to the idle priority class with efficiency mode on, and on a fully busy
/// PC such a page process is what the screen compositor (DWM) waited on for
/// 10-151 s (the 16 Nov 2026 freezes, docs/FREEZE-2026-11.md).
pub const WEBVIEW_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --disable-renderer-backgrounding";

/// The switches to use: the old ones only when the fix is turned off
/// (`EVANI_LINK_QOS=off`, the stress test's "before" run).
pub fn webview_args(qos_off: bool) -> &'static str {
    if qos_off {
        WEBVIEW_ARGS_OLD
    } else {
        WEBVIEW_ARGS
    }
}

/// The windows' browser data folder: `webview` in the test copy's own folder
/// (`--config-dir`), else in the app's local data folder
/// (`%LOCALAPPDATA%\app.evani.link\webview`, removed with the uninstaller's /PURGE).
/// A new folder since 0.5.2, because WebView2 refuses to open a folder whose
/// browser process still runs with other switches (an older tray's, for a few
/// seconds after an update).
pub fn webview_folder(config_dir: Option<&Path>, app_local: Option<&Path>) -> Option<PathBuf> {
    config_dir.or(app_local).map(|d| d.join("webview"))
}

/// UTC date and time for a log line, from Unix seconds.
pub fn utc_stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// The tray's own small log, `logs/tray.log` in the settings folder: only the
/// watchdog's lines (a late window thread or page, a helper process that had to be
/// brought back to full speed). Never what anyone typed or copied. Kept small: past
/// `max` bytes the file becomes `tray.old.log` and a new one starts.
pub struct TrayLog {
    path: PathBuf,
    max: u64,
    lock: Mutex<()>,
}

impl TrayLog {
    pub fn new(settings_dir: &Path) -> TrayLog {
        TrayLog::with_limit(settings_dir, 512 * 1024)
    }

    pub fn with_limit(settings_dir: &Path, max: u64) -> TrayLog {
        TrayLog {
            path: settings_dir.join("logs").join("tray.log"),
            max,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Adds one line (with the time); errors are ignored (a log must never stop
    /// the tray).
    pub fn line(&self, text: &str) {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > self.max) {
            let _ = std::fs::rename(&self.path, self.path.with_file_name("tray.old.log"));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let one_line = text.replace(['\r', '\n'], " ");
            let _ = writeln!(f, "{} {one_line}", utc_stamp(now));
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn every_window_keeps_its_page_at_full_speed() {
        assert!(WEBVIEW_ARGS.starts_with(WEBVIEW_ARGS_OLD));
        assert!(WEBVIEW_ARGS.contains("--disable-renderer-backgrounding"));
        assert_eq!(webview_args(false), WEBVIEW_ARGS);
        assert_eq!(webview_args(true), WEBVIEW_ARGS_OLD);
        // The config makes no window of its own (every window is built in code,
        // with the same switches and folder).
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert!(
            conf["app"]["windows"]
                .as_array()
                .is_none_or(|w| w.is_empty()),
            "windows in tauri.conf.json would start without the switches"
        );
    }

    #[test]
    fn webview_folder_is_next_to_a_test_copys_settings() {
        let t = Path::new("/test-copy");
        let a = Path::new("/app-data");
        assert_eq!(webview_folder(Some(t), Some(a)), Some(t.join("webview")));
        assert_eq!(webview_folder(None, Some(a)), Some(a.join("webview")));
        assert_eq!(webview_folder(None, None), None);
    }

    #[test]
    fn utc_stamps() {
        assert_eq!(utc_stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_stamp(1_795_211_472), "2026-11-20T21:51:12Z");
        assert_eq!(utc_stamp(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn tray_log_appends_and_rolls_over() {
        let dir = tempfile::tempdir().unwrap();
        let log = TrayLog::with_limit(dir.path(), 64);
        log.line("first\nline");
        let text = std::fs::read_to_string(log.path()).unwrap();
        assert!(text.ends_with(" first line\n"), "{text:?}");
        for _ in 0..4 {
            log.line("a line long enough to pass the limit soon");
        }
        assert!(dir.path().join("logs").join("tray.old.log").exists());
        assert!(std::fs::metadata(log.path()).unwrap().len() < 200);
    }
    use super::*;
    use link_api::FakeCore;
    use link_api::fake::{FakeState, fake_peer};
    use link_api::{OpenStatus, PathKind, PathStatus};

    fn demo() -> FakeState {
        FakeCore::demo().snapshot()
    }

    #[test]
    fn a_second_launch_shows_the_window_only_when_asked() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // The Start menu entry and the installer's last step.
        assert!(second_launch_shows_window(&argv(&[
            "evani-link-tray.exe",
            "--show"
        ])));
        assert!(second_launch_shows_window(&argv(&[
            "evani-link-tray.exe",
            "--config-dir",
            "C:\\x",
            "--show"
        ])));
        // The agent starting its tray while one already runs: stay quiet.
        assert!(!second_launch_shows_window(&argv(&["evani-link-tray.exe"])));
        // The program's own path never counts, even if it were called --show.
        assert!(!second_launch_shows_window(&argv(&["--show"])));
    }

    #[test]
    fn one_tray_per_settings_folder() {
        let (lock, show) = one_copy_names(r"\\.\pipe\evani-link-5c60d57c87227dd7");
        assert_eq!(lock, r"Local\evani-link-5c60d57c87227dd7-tray");
        assert_eq!(show, r"Local\evani-link-5c60d57c87227dd7-tray-show");
        // Another settings folder (the install test's agent) gets its own.
        let (other, _) = one_copy_names(r"\\.\pipe\evani-link-0123456789abcdef");
        assert_ne!(lock, other);
        // Kernel object names can't hold backslashes past the namespace.
        let (unix, _) = one_copy_names("/home/a/.config/evani-link/api.sock");
        assert_eq!(unix, r"Local\api-tray");
        assert!(!unix["Local\\".len()..].contains('\\'));
    }

    #[test]
    fn tray_offers_paste_from_and_release_for_shared_input() {
        use link_api::{ClipboardOffer, ClipboardState, DeviceId, InputPeerRef, InputState};
        let omen = InputPeerRef {
            id: DeviceId::from_bytes(&[0xa1; 32]),
            name: "Omen 16".into(),
        };
        let mut i = InputState {
            enabled: false,
            clipboard: false,
            hotkey: "Ctrl+Alt+Esc".into(),
            swap_ctrl_cmd: true,
            premium: true,
            mode: "off".into(),
            other: None,
            peers: Vec::new(),
            text: String::new(),
            problem: None,
            notice: None,
            limits: Vec::new(),
            own_switch_hotkey: "Ctrl+Shift+1".into(),
            network: "auto".into(),
            remote_view: None,
            alert: None,
            alert_seq: 0,
            screen: Vec::new(),
            last_saved: None,
            sharing_copies: false,
            capture_ready: true,
            accessibility_trusted: None,
        };
        let clip = ClipboardState {
            sharing: false,
            why: None,
            own: None,
            peers: vec![ClipboardOffer {
                peer: omen.clone(),
                kind: "files".into(),
                copied_unix_ms: 1,
                text: "3 files (12.0 MB)".into(),
                count: Some(3),
                bytes: Some(12_000_000),
            }],
        };
        // An older agent (no answer): nothing extra in the menu.
        assert_eq!(InputMenu::from_api(None, None), InputMenu::default());
        // Off: Paste from is there (Premium), but no release and no state line.
        let m = InputMenu::from_api(Some(&i), Some(&clip));
        assert!(m.paste_menu && m.release.is_none() && m.state_line.is_none());
        assert_eq!(m.paste_from[0].0, omen.id.to_string());
        assert_eq!(m.paste_from[0].1, "Paste from Omen 16 (3 files (12.0 MB))");
        // Another PC uses this one: no banner (the owner's decision), but a Stop
        // item, and the tray's status line and tooltip say so with the hotkey.
        i.mode = "controlled".into();
        i.other = Some(omen.clone());
        let m = InputMenu::from_api(Some(&i), Some(&clip));
        assert_eq!(m.release.as_deref(), Some("Stop Omen 16 using this PC"));
        assert_eq!(
            m.state_line.as_deref(),
            Some("Omen 16 is using this PC (Ctrl+Alt+Esc stops it)")
        );
        let v = TrayView::agent_down("x").with_input(m);
        assert!(
            v.tooltip.contains("Omen 16 is using this PC"),
            "{}",
            v.tooltip
        );
        assert!(v.status_line.contains("Ctrl+Alt+Esc"));
        i.mode = "controlling".into();
        let m = InputMenu::from_api(Some(&i), None);
        assert_eq!(
            m.release.as_deref(),
            Some("Bring my mouse and keyboard back")
        );
        assert!(m.state_line.unwrap().contains("are on Omen 16"));
        assert!(InputMenu::from_api(Some(&i), None).paste_from.is_empty());
        // Without Premium there's no Paste from menu.
        i.premium = false;
        assert!(!InputMenu::from_api(Some(&i), Some(&clip)).paste_menu);
        // An administrator prompt sent the mouse home: the tray says where to
        // answer it; other notices stay in the window only.
        i.mode = "ready".into();
        i.other = None;
        i.notice = Some(
            "Desk is showing an administrator prompt. Answer it with Desk's own mouse and keyboard."
                .into(),
        );
        let m = InputMenu::from_api(Some(&i), None);
        assert!(m.release.is_none());
        let v = TrayView::agent_down("x").with_input(m);
        assert!(
            v.status_line.contains("Answer it with Desk's own"),
            "{}",
            v.status_line
        );
        assert!(v.tooltip.contains("administrator prompt"), "{}", v.tooltip);
        i.notice =
            Some("The link to Omen 16 dropped, so the mouse and keyboard came back here.".into());
        assert!(InputMenu::from_api(Some(&i), None).state_line.is_none());
    }

    #[test]
    fn tray_follows_links_jobs_and_pause() {
        let s = demo();
        // The demo: one computer linked, one waiting, a job running.
        let v = TrayView::from_api(&s.status, &s.peers, Some(&s.jobs));
        assert_eq!(v.look, TrayLook::Running);
        assert_eq!(v.computers.len(), 2);
        assert!(v.computers[0].starts_with("Omen 16: "), "{:?}", v.computers);
        assert!(v.tooltip.contains("1 of 2 linked"), "{}", v.tooltip);

        let v = TrayView::from_api(&s.status, &s.peers, None);
        assert_eq!(v.look, TrayLook::Waiting);

        let linked = vec![fake_peer(
            1,
            "Omen 16",
            LinkState::Ready,
            PathStatus::new(PathKind::DirectSameNetwork),
        )];
        let v = TrayView::from_api(&s.status, &linked, None);
        assert_eq!(v.look, TrayLook::Linked);
        assert!(v.tooltip.contains("1 of 1 linked"));

        let mut paused = s.status.clone();
        paused.paused = true;
        let v = TrayView::from_api(&paused, &linked, None);
        assert_eq!((v.look, v.status_line.as_str()), (TrayLook::Off, "Paused"));

        let v = TrayView::from_api(&s.status, &[], None);
        assert_eq!(v.look, TrayLook::Off);
        assert!(v.tooltip.contains("no computers paired yet"));
    }

    /// BUILD-PLAN M10 checks 7 and 9, the tray's half: the countdown and the
    /// detailed-log marker.
    #[test]
    fn tray_lines_say_when_it_tries_again_and_mark_detailed_logging() {
        let mut p = link_api::fake::fake_peer(
            3,
            "Omen 16",
            LinkState::Reconnecting,
            link_api::PathStatus::new(link_api::PathKind::AsleepOffline),
        );
        p.retry_in_secs = Some(12);
        assert_eq!(
            computer_line(&p),
            format!("Omen 16: {}, trying again in 12 s", p.link_text)
        );
        p.retry_in_secs = Some(0);
        assert!(computer_line(&p).ends_with("trying again now"));
        p.link = LinkState::Asleep;
        assert_eq!(computer_line(&p), "Omen 16: Asleep or off");
        let v = TrayView::agent_down("x").with_detailed_log(true);
        assert!(v.detailed_log && v.tooltip.ends_with("Detailed log on"));
    }

    #[test]
    fn status_line_is_the_apis_open_text() {
        let s = demo();
        let mut st = s.status.clone();
        st.open = OpenStatus {
            open: true,
            text: "Running a job for Laptop A".into(),
            running_for: vec!["Laptop A".into()],
            ..st.open.clone()
        };
        let v = TrayView::from_api(&st, &s.peers, None);
        assert_eq!(v.status_line, "Running a job for Laptop A");
        assert_eq!(v.look, TrayLook::Running);
        assert!(v.open);
    }

    #[test]
    fn icon_is_a_dot_in_the_state_colour() {
        for look in [
            TrayLook::Linked,
            TrayLook::Waiting,
            TrayLook::Running,
            TrayLook::Off,
        ] {
            let (px, w, h) = tray_icon_rgba(look);
            assert_eq!((w, h, px.len()), (32, 32, 32 * 32 * 4));
            let centre = ((16 * 32 + 16) * 4) as usize;
            assert_eq!(&px[centre..centre + 4], &look.colour(), "{}", look.tag());
            assert_eq!(px[3], 0, "corners are transparent");
        }
    }

    #[test]
    fn restart_guard_now_then_one_second_then_gives_up() {
        let t0 = Instant::now();
        let mut g = RestartGuard::new(Duration::from_secs(60));
        g.started(t0);
        assert_eq!(g.died(t0 + Duration::from_millis(100)), RestartStep::Now);
        g.started(t0 + Duration::from_millis(100));
        assert_eq!(
            g.died(t0 + Duration::from_millis(200)),
            RestartStep::After(Duration::from_secs(1))
        );
        g.started(t0 + Duration::from_millis(1300));
        assert_eq!(
            g.died(t0 + Duration::from_millis(1400)),
            RestartStep::GiveUp
        );
        // Restart from the window: a fresh count.
        g.reset();
        g.started(t0 + Duration::from_secs(5));
        assert_eq!(g.died(t0 + Duration::from_secs(6)), RestartStep::Now);
    }

    #[test]
    fn restart_guard_resets_after_a_long_run() {
        let t0 = Instant::now();
        let mut g = RestartGuard::new(Duration::from_secs(60));
        g.started(t0);
        assert_eq!(g.died(t0), RestartStep::Now);
        g.started(t0);
        assert_eq!(g.died(t0), RestartStep::After(Duration::from_secs(1)));
        // Then it ran for a minute before dying: counted as a first death again.
        g.started(t0 + Duration::from_secs(2));
        assert_eq!(g.died(t0 + Duration::from_secs(62)), RestartStep::Now);
    }

    #[test]
    fn window_requests_stay_inside_the_api() {
        assert!(allowed_request("GET", "/v1/status").is_ok());
        assert!(allowed_request("DELETE", "/v1/peers/abcd").is_ok());
        assert!(allowed_request("PATCH", "/v1/status").is_err());
        assert!(allowed_request("GET", "/v2/status").is_err());
        assert!(allowed_request("GET", "/v1/../secret").is_err());
        assert!(allowed_request("GET", "/v1/events").is_err());
        assert!(allowed_request("GET", "http://example.com/v1/status").is_err());
        assert!(allowed_request("GET", "/v1/screen/sources").is_ok());
        assert!(allowed_request("PUT", "/v1/screen/share").is_ok());
        assert!(allowed_request("GET", "/v1/screen/sources/abcd/stream?codec=jpeg").is_err());
        assert!(allowed_request("GET", "/v1/screen/sources/abcd/sound").is_err());
        assert!(allowed_request("GET", "/v1/camera/sources/abcd/stream").is_err());
        assert!(allowed_request("GET", "/v1/mic/sources/abcd/stream?foo").is_err());
        assert!(allowed_request("POST", "/v1/mic/sources/abcd/listen").is_err());
        assert!(allowed_request("PUT", "/v1/camera/source").is_ok());
    }

    /// A stand-in agent that ends at once with a crash code, started hidden.
    fn stand_in_agent() -> std::process::Child {
        #[cfg(windows)]
        let mut c = {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", "exit 3"]);
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            c
        };
        #[cfg(not(windows))]
        let mut c = {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", "exit 3"]);
            c
        };
        c.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the stand-in")
    }

    /// M10 check 12: a stand-in agent that exits at once is restarted at once,
    /// then after 1 s, then not again; the tray shows "stopped itself"; Restart
    /// (reset + start) starts it with a fresh count.
    #[tokio::test]
    async fn m10_check12_stand_in_agent_restarted_now_then_after_1s_then_stopped_itself() {
        let guard = std::sync::Mutex::new(RestartGuard::new(Duration::from_secs(60)));
        let restart = tokio::sync::Notify::new();
        let children = std::cell::RefCell::new(vec![stand_in_agent()]);
        let starts = std::cell::RefCell::new(vec![Instant::now()]);
        let start = || {
            children.borrow_mut().push(stand_in_agent());
            starts.borrow_mut().push(Instant::now());
            true
        };
        let mut shown = Vec::new();
        let mut steps = Vec::new();
        for _ in 0..3 {
            // The newest stand-in dies.
            let code = children.borrow_mut().last_mut().unwrap().wait().unwrap();
            assert_eq!(code.code(), Some(3));
            if steps.len() == 2 {
                // The owner will choose Restart (a stored permit: no race).
                restart.notify_one();
            }
            steps.push(
                after_agent_died(&guard, &restart, start, |s| shown.push(s.to_string())).await,
            );
        }
        assert_eq!(
            steps,
            vec![
                RestartStep::Now,
                RestartStep::After(Duration::from_secs(1)),
                RestartStep::GiveUp
            ]
        );
        assert_eq!(
            starts.borrow().len(),
            3,
            "first start and two restarts, no third"
        );
        let gap = starts.borrow()[2] - starts.borrow()[1];
        assert!(
            gap >= Duration::from_secs(1),
            "second restart after {gap:?}"
        );
        assert_eq!(shown, vec![STOPPED_ITSELF.to_string()]);
        assert!(
            TrayView::agent_down(STOPPED_ITSELF)
                .tooltip
                .contains("stopped itself")
        );
        // Restart from the menu: a fresh count, so the next death restarts at once.
        guard.lock().unwrap().reset();
        start();
        children.borrow_mut().last_mut().unwrap().wait().unwrap();
        let step = after_agent_died(&guard, &restart, start, |s| shown.push(s.to_string())).await;
        assert_eq!(step, RestartStep::Now);
        for c in children.borrow_mut().iter_mut() {
            let _ = c.wait();
        }
    }
}
