//! `evani-link-tray`: the tray icon (Windows) or menu-bar icon (macOS) and the
//! Evani.Link window (BUILD-PLAN M10). Tauri 2; the window is the plain HTML,
//! CSS and JavaScript in `ui/`. Everything goes through the agent's local API
//! (`link-api`); this program never links `link-core`.
//!
//! ```text
//! evani-link-tray [--config-dir <folder>] [--show] [--no-agent-restart]
//! ```
//!
//! The agent starts this program at sign-in and restarts it if it closes
//! unexpectedly; this program restarts the agent if it dies, with the same guard
//! (at once, then after 1 s, then it stops and says so).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod mac_input;
#[cfg(target_os = "macos")]
mod mac_setup;
mod media;
mod screen_audio;
mod updates;

#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_api::{
    Client, ClientError, DeviceId, Event, RawAuth, ScreenRecord, StreamQuery, json_record,
    picture_record,
};
#[cfg(windows)]
use link_tray::second_launch_shows_window;
use link_tray::{
    InputMenu, RestartGuard, TrayLog, TrayView, allowed_request, tray_icon_rgba, webview_args,
    webview_folder,
};
use serde::Serialize;
use tauri::image::Image;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};
use tokio::sync::Notify;

const TRAY_ID: &str = "evani-link";

#[derive(Debug, Clone, Default)]
struct Options {
    config_dir: Option<PathBuf>,
    show: bool,
    no_agent_restart: bool,
}

impl Options {
    fn from_args() -> Options {
        let mut o = Options::default();
        let mut it = std::env::args().skip(1);
        while let Some(a) = it.next() {
            match a.as_str() {
                "--config-dir" => o.config_dir = it.next().map(PathBuf::from),
                "--show" => o.show = true,
                "--no-agent-restart" => o.no_agent_restart = true,
                _ => {}
            }
        }
        o
    }
}

#[derive(Clone)]
struct Shared {
    #[cfg(target_os = "macos")]
    launch: Arc<Mutex<mac_setup::Launch>>,
    #[cfg(target_os = "macos")]
    repair: Arc<mac_setup::Repair>,
    #[cfg(target_os = "macos")]
    mac_input: Arc<mac_input::Choice>,
    media: Arc<Mutex<media::Sessions>>,
    lending: Arc<Mutex<media::Lending>>,
    opts: Options,
    client: Option<Client>,
    view: Arc<Mutex<TrayView>>,
    guard: Arc<Mutex<RestartGuard>>,
    /// The owner chose Restart after the guard gave up.
    restart: Arc<Notify>,
    /// Screens being watched in the window, by the number `screen_watch` gave.
    watches: Arc<Mutex<WatchList>>,
    monitors: Arc<screen_audio::Monitors>,
    /// The computer shown full screen now (while this PC's mouse and keyboard
    /// work on it, at home or over the internet): its ID, name and monitor here.
    remote: Arc<Mutex<Option<RemoteTarget>>>,
    /// The on-screen notice shown last (its number and words).
    alert: Arc<Mutex<Option<(u64, String)>>>,
    /// `logs/tray.log`: the watchdog's lines only (see `watch`).
    log: Option<Arc<TrayLog>>,
}

/// The computer the full-screen window shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct RemoteTarget {
    id: String,
    name: String,
    /// Every way back ("Alt+Shift+1 or Ctrl+Alt+Esc"), for the window's hint.
    back: String,
    /// The picture stream's query (the agent's `remote_view.stream`).
    query: String,
    /// `home` or `internet`.
    place: String,
    /// The monitor here to cover: x, y, width, height in physical pixels.
    #[serde(skip)]
    monitor: (i32, i32, u32, u32),
}

#[derive(Default)]
struct WatchList {
    next: u64,
    running: std::collections::HashMap<u64, tauri::async_runtime::JoinHandle<()>>,
}

impl Shared {
    fn new(opts: Options) -> Shared {
        let client = match &opts.config_dir {
            Some(d) => Client::new(d.clone()),
            None => Client::for_this_user(),
        }
        .ok()
        .map(|c| c.with_timeout(Duration::from_secs(20)));
        let log = client
            .as_ref()
            .map(|c| Arc::new(TrayLog::new(c.endpoint().settings_dir())));
        Shared {
            #[cfg(target_os = "macos")]
            launch: Default::default(),
            #[cfg(target_os = "macos")]
            repair: Default::default(),
            #[cfg(target_os = "macos")]
            mac_input: Default::default(),
            media: Default::default(),
            lending: Default::default(),
            opts,
            client,
            view: Arc::new(Mutex::new(TrayView::agent_down("starting"))),
            guard: Arc::new(Mutex::new(RestartGuard::new(Duration::from_secs(60)))),
            restart: Arc::new(Notify::new()),
            watches: Arc::new(Mutex::new(WatchList::default())),
            monitors: Default::default(),
            remote: Arc::new(Mutex::new(None)),
            alert: Arc::new(Mutex::new(None)),
            log,
        }
    }

    fn client(&self) -> Result<&Client, String> {
        self.client.as_ref().ok_or_else(|| {
            "Evani.Link can't find its settings folder on this computer.".to_string()
        })
    }
}

#[derive(Serialize)]
struct ApiAnswer {
    status: u16,
    body: serde_json::Value,
}

/// The window's one way to the agent: a request to the local API.
#[tauri::command]
async fn api(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<ApiAnswer, String> {
    if window.label() != "main" && (method != "GET" || window.label() != REMOTE_WINDOW) {
        return Err("Use the main Evani.Link window.".into());
    }
    allowed_request(&method, &path)?;
    let client = state.client()?;
    // Only the explicit local grant may have to wait for a macOS privacy sheet.
    let extended;
    let client = if cfg!(target_os = "macos") && method == "PUT" && path == "/v1/peripherals/media"
    {
        extended = client.clone().with_timeout(Duration::from_secs(100));
        &extended
    } else {
        client
    };
    let bytes = match body {
        Some(v) if !v.is_null() => Some(serde_json::to_vec(&v).map_err(|e| e.to_string())?),
        _ => None,
    };
    match client.raw(&method, &path, RawAuth::Token, bytes).await {
        Ok(r) => Ok(ApiAnswer {
            status: r.status,
            body: serde_json::from_slice(&r.body).unwrap_or(serde_json::Value::Null),
        }),
        Err(e) => {
            #[cfg(target_os = "macos")]
            if matches!(e, ClientError::NotRunning)
                && let Some((code, message)) = state
                    .launch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .message()
            {
                return Ok(ApiAnswer {
                    status: 503,
                    body: serde_json::json!({ "error": { "code": code, "message": message } }),
                });
            }
            Ok(ApiAnswer {
                status: 503,
                body: serde_json::json!({ "error": { "code": e.code(), "message": e.to_string() } }),
            })
        }
    }
}

/// "Fix firewall": runs the firewall helper next to this program with
/// administrator rights (one Windows Yes).
/// Starts watching another computer's screen: each record of the picture stream
/// (API.md section 6) goes to the window as raw bytes on `on_record`. Returns a
/// number for `screen_unwatch`.
#[tauri::command]
async fn screen_watch(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    id: String,
    query: String,
    muted: Option<bool>,
    output: Option<String>,
    on_record: Channel<InvokeResponseBody>,
) -> Result<u64, String> {
    if !matches!(window.label(), "main" | REMOTE_WINDOW) {
        return Err("Use Screens in Evani.Link.".into());
    }
    let client = state.client()?.clone();
    let id = DeviceId::parse(&id).map_err(|e| e.message.clone())?;
    let query = StreamQuery::parse(Some(&query)).map_err(|e| e.message.clone())?;
    let mut stream = client
        .screen_stream(&id, &query)
        .await
        .map_err(|e| e.to_string())?;
    let audio = screen_audio::attach(window.app_handle().clone(), id, muted, output);
    let task = tauri::async_runtime::spawn(async move {
        let _audio = audio;
        while let Some(item) = stream.next().await {
            let bytes = match item {
                Ok(ScreenRecord::Json(v)) => json_record(&v),
                Ok(ScreenRecord::Picture(h, data)) => picture_record(&h, &data),
                Err(e) => json_record(&serde_json::json!({
                    "type": "ended", "reason": "error", "message": e.to_string(),
                })),
            };
            if on_record.send(InvokeResponseBody::Raw(bytes)).is_err() {
                break;
            }
        }
    });
    let mut w = state.watches.lock().unwrap_or_else(|p| p.into_inner());
    w.next += 1;
    let n = w.next;
    w.running.insert(n, task);
    Ok(n)
}

/// What the full-screen window shows now (`None`: nothing; it hides).
#[tauri::command]
fn remote_target(state: tauri::State<'_, Shared>) -> Option<RemoteTarget> {
    state
        .remote
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// The words of the on-screen notice.
#[tauri::command]
fn notice_text(state: tauri::State<'_, Shared>) -> String {
    state
        .alert
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|(_, t)| t.clone())
        .unwrap_or_default()
}

/// The window label of the small on-screen notice (bottom right, 7 seconds).
const NOTICE_WINDOW: &str = "notice";

/// Pops up the agent's on-screen notice (a file drag refused over the
/// internet) in a small window that doesn't take the focus, once per number.
fn sync_alert(app: &AppHandle, input: &link_api::InputState) {
    let Some(text) = input.alert.clone() else {
        return;
    };
    let seq = input.alert_seq;
    let shared = app.state::<Shared>();
    {
        let mut cur = shared.alert.lock().unwrap_or_else(|p| p.into_inner());
        if cur.as_ref().is_some_and(|(n, _)| *n >= seq) {
            return;
        }
        *cur = Some((seq, text.clone()));
    }
    if let Some(w) = app.get_webview_window(NOTICE_WINDOW) {
        let _ = app.emit("notice-text", text);
        reveal(&w);
    } else {
        let (w, h) = (460.0, 104.0);
        let mut b = page_window(app, NOTICE_WINDOW, "notice.html")
            .title("Evani.Link")
            .inner_size(w, h)
            .decorations(false)
            .resizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false);
        if let Ok(Some(m)) = app.primary_monitor() {
            let scale = m.scale_factor();
            let size = m.size().to_logical::<f64>(scale);
            let pos = m.position().to_logical::<f64>(scale);
            b = b.position(
                pos.x + size.width - w - 24.0,
                pos.y + size.height - h - 72.0,
            );
        }
        if let Err(e) = b.build() {
            tracing_free_log(&format!("the notice couldn't open: {e}"));
        }
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(7)).await;
        let shared = app.state::<Shared>();
        let still = shared
            .alert
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|(n, _)| *n == seq);
        if still && let Some(w) = app.get_webview_window(NOTICE_WINDOW) {
            conceal(&w);
        }
    });
}

/// This program has no log of its own; a failed notice only goes to stderr in
/// debug builds.
fn tracing_free_log(line: &str) {
    if cfg!(debug_assertions) {
        eprintln!("evani-link-tray: {line}");
    }
}

/// The window label of the full-screen view of another computer.
const REMOTE_WINDOW: &str = "remote";

/// Opens the full-screen view of the computer this PC's mouse and keyboard work
/// on (0.5.0 over the internet; 0.5.3 at home too), on the monitor the agent
/// names (the one the pointer was on), or hides it when they come back. The
/// other monitors keep showing this PC. The window is made the first time and
/// kept hidden after.
fn sync_remote_view(app: &AppHandle, input: &link_api::InputState) {
    let want = input.remote_view.as_ref().map(|r| RemoteTarget {
        id: r.id.to_string(),
        name: r.name.clone(),
        back: if r.back.is_empty() {
            input.hotkey.clone()
        } else {
            r.back.clone()
        },
        query: r
            .stream
            .split_once('?')
            .map(|(_, q)| q.to_string())
            .unwrap_or_default(),
        place: r.place.clone(),
        monitor: link_tray::view_window_rect(&r.monitor),
    });
    let shared = app.state::<Shared>();
    {
        let mut cur = shared.remote.lock().unwrap_or_else(|p| p.into_inner());
        if *cur == want {
            return;
        }
        *cur = want.clone();
    }
    let existing = app.get_webview_window(REMOTE_WINDOW);
    match (&want, existing) {
        (Some(t), Some(w)) => {
            let _ = w.set_title(&format!("{} - Evani.Link", t.name));
            let _ = app.emit("remote-target", t.clone());
            place_on_monitor(&w, t.monitor);
            reveal(&w);
            let _ = w.set_focus();
        }
        (Some(t), None) => {
            let made = page_window(app, REMOTE_WINDOW, "remote.html")
                .title(format!("{} - Evani.Link", t.name))
                .visible(false)
                .decorations(false)
                .always_on_top(true)
                .focused(true)
                .build();
            match made {
                Ok(w) => {
                    place_on_monitor(&w, t.monitor);
                    reveal(&w);
                    let _ = w.set_focus();
                }
                Err(e) => {
                    let _ = app.emit("toast", format!("The full-screen view couldn't open: {e}"));
                }
            }
        }
        (None, Some(w)) => {
            let _ = app.emit("remote-target", Option::<RemoteTarget>::None);
            let _ = w.set_fullscreen(false);
            conceal(&w);
        }
        (None, None) => {}
    }
}

/// Puts the full-screen window on one monitor: moved there first, then made
/// full screen, which covers the monitor the window is on (and only that one).
fn place_on_monitor(w: &WebviewWindow, m: (i32, i32, u32, u32)) {
    let _ = w.set_fullscreen(false);
    let _ = w.set_position(tauri::PhysicalPosition::new(m.0, m.1));
    let _ = w.set_size(tauri::PhysicalSize::new(m.2, m.3));
    let _ = w.set_fullscreen(true);
}

/// Releases this view. The last local reader releases the remote capture.
#[tauri::command]
fn screen_unwatch(state: tauri::State<'_, Shared>, watch: u64) {
    let task = state
        .watches
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .running
        .remove(&watch);
    if let Some(t) = task {
        t.abort();
    }
}

#[tauri::command]
async fn fix_firewall(window: WebviewWindow) -> Result<String, String> {
    if window.label() != "main" {
        return Err("Use the main Evani.Link window.".into());
    }
    #[cfg(windows)]
    {
        let helper = next_to_me("evani-link-firewall.exe")?;
        let agent = next_to_me("evani-link-agent.exe")?;
        let status = tokio::task::spawn_blocking(move || run_elevated(&helper, &agent))
            .await
            .map_err(|e| e.to_string())??;
        if status == 0 {
            Ok("The firewall now lets your other computers reach Evani.Link.".into())
        } else {
            Err("The firewall wasn't changed (the administrator question was answered No, or the helper failed).".into())
        }
    }
    #[cfg(not(windows))]
    {
        Err("On this computer the system asks by itself when Evani.Link first needs it.".into())
    }
}

#[cfg(windows)]
fn run_elevated(helper: &Path, agent: &Path) -> Result<i32, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Start-Process -Verb RunAs shows Windows' own administrator question.
    let script = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList @('add','--agent','\"{}\"') -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode",
        helper.display().to_string().replace('\'', "''"),
        agent.display().to_string().replace('\'', "''"),
    );
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't start the firewall helper: {e}"))?;
    Ok(out.status.code().unwrap_or(1))
}

/// Only the visible main window can request the installed app's own
/// permission. Home and the keyboard page use the same guarded repair.
#[tauri::command]
async fn open_accessibility(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    repair: bool,
) -> Result<bool, String> {
    if window.label() != "main"
        || !window.is_visible().unwrap_or(false)
        || state.opts.config_dir.is_some()
    {
        return Err("Use the main Evani.Link window in Applications.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let client = state.client()?;
        if !mac_setup::installed_at_default(client.endpoint().settings_dir()) {
            return Err("Quit Evani.Link, move the app to Applications and open that copy.".into());
        }
        let input = client
            .input()
            .await
            .map_err(|_| "Wait for Evani.Link to connect and try again.")?;
        if repair {
            if input.mode != "waiting_permission" || !input.premium || input.capture_ready {
                return Err("The listener status changed. Check again before repairing.".into());
            }
            state
                .repair
                .run(input.enabled, input.accessibility_trusted)?;
        }
        if input.enabled && input.accessibility_trusted == Some(false) && !mac_setup::trusted() {
            mac_setup::request_access();
        }
        // Report a successful reset separately from opening Settings. If the
        // panel fails to open, guide the user there without offering a second reset.
        Ok(std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .status()
            .is_ok_and(|s| s.success()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = repair;
        Err("Accessibility setup is for macOS.".into())
    }
}

/// Read-only. Never start, retry or stop an agent on a focus change.
#[tauri::command]
async fn check_mac_accessibility(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
) -> Result<bool, String> {
    if window.label() != "main" || state.opts.config_dir.is_some() {
        return Err("Use the main Evani.Link window in Applications.".into());
    }
    #[cfg(target_os = "macos")]
    {
        if !mac_setup::installed_at_default(state.client()?.endpoint().settings_dir()) {
            return Err("Open the copy of Evani.Link in Applications.".into());
        }
        mac_setup::fresh_trust()
    }
    #[cfg(not(target_os = "macos"))]
    Ok(false)
}

#[tauri::command]
fn retry_mac_startup(window: WebviewWindow, state: tauri::State<'_, Shared>) {
    if window.label() == "main" {
        #[cfg(target_os = "macos")]
        state
            .launch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retry();
        state
            .guard
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reset();
    }
}

/// "Open the result": shows a job's result folder.
#[tauri::command]
async fn open_folder(window: WebviewWindow, path: String) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Use the main Evani.Link window.".into());
    }
    let p = PathBuf::from(&path);
    if !p.is_dir() {
        return Err("That folder isn't there any more.".into());
    }
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(&p)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open the folder: {e}"))
}

#[cfg(windows)]
fn next_to_me(name: &str) -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let p = me.with_file_name(name);
    if p.exists() {
        Ok(p)
    } else {
        Err(format!(
            "{name} is missing next to Evani.Link. Reinstall Evani.Link."
        ))
    }
}

fn show_window(app: &AppHandle, screen: Option<&str>) {
    if let Some(w) = app.get_webview_window("main") {
        reveal(&w);
        let _ = w.unminimize();
        let _ = w.set_focus();
        if let Some(s) = screen {
            let _ = app.emit("show-screen", s);
        }
    }
}

// ------------------------------------------------- windows that stay out of the way

/// Every window is built here: the same WebView2 switches and data folder for all
/// of them (they share one browser process; `link_tray::WEBVIEW_ARGS` says why
/// the switches matter on a busy PC).
fn page_window<'a>(
    app: &'a AppHandle,
    label: &str,
    page: &str,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    let mut b = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .additional_browser_args(webview_args(link_qos::off()));
    let opts = &app.state::<Shared>().opts;
    let app_local = app.path().app_local_data_dir().ok();
    if let Some(dir) = webview_folder(opts.config_dir.as_deref(), app_local.as_deref()) {
        b = b.data_directory(dir);
    }
    b
}

/// Shows a window and tells its page it can be seen.
fn reveal(w: &WebviewWindow) {
    let _ = w.show();
    page_seen(w, true);
}

/// Hides a window and tells its page it can't be seen: WebView2 then stops
/// drawing it and slows its timers, so a hidden page does next to nothing.
fn conceal(w: &WebviewWindow) {
    page_seen(w, false);
    let _ = w.hide();
}

fn page_seen(w: &WebviewWindow, seen: bool) {
    #[cfg(windows)]
    {
        let _ = w.with_webview(move |pw| {
            // SAFETY: this window's own WebView2 controller, used on the main thread.
            let _ = unsafe { pw.controller().SetIsVisible(seen) };
        });
    }
    #[cfg(not(windows))]
    let _ = (w, seen);
}

/// Keeps the tray quick on a busy PC (`link_qos`; docs/FREEZE-2026-11.md): its
/// WebView2 processes never sink to idle priority or efficiency mode, and a line
/// goes to `logs/tray.log` when its window thread or one of its pages answers
/// more than 250 ms late. Only delays are measured, never content.
mod watch {
    use std::io::Write as _;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use link_qos::{LATE, Pinger};
    use tauri::{AppHandle, Manager};

    use super::{NOTICE_WINDOW, REMOTE_WINDOW, TrayLog};

    /// How often the window thread and each page are pinged
    /// (`EVANI_LINK_WATCH_MS` sets it for the stress test; at least 20 ms).
    fn every() -> Duration {
        std::env::var("EVANI_LINK_WATCH_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| *ms >= 20)
            .map_or(Duration::from_secs(2), Duration::from_millis)
    }

    /// Each measured delay as a line, for the stress test (`EVANI_LINK_WATCH_FILE`).
    struct Samples(Option<Mutex<std::fs::File>>);

    impl Samples {
        fn open() -> Samples {
            Samples(
                std::env::var_os("EVANI_LINK_WATCH_FILE")
                    .and_then(|p| {
                        std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(p)
                            .ok()
                    })
                    .map(Mutex::new),
            )
        }

        fn put(&self, what: &str, d: Duration) {
            if let Some(f) = &self.0 {
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |t| t.as_millis());
                let mut f = f.lock().unwrap_or_else(|p| p.into_inner());
                let _ = writeln!(f, "{ms} {what} {:.3}", d.as_secs_f64() * 1000.0);
            }
        }
    }

    /// The guard (not with `EVANI_LINK_QOS=off`) and the watchdog (always: it only
    /// measures, so the stress test's "before" run has numbers too).
    pub fn start(app: AppHandle, log: Option<Arc<TrayLog>>) {
        let say: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line: &str| {
            if let Some(l) = &log {
                l.line(line);
            }
        });
        let samples = Arc::new(Samples::open());
        if !link_qos::off() {
            let (say, samples) = (say.clone(), samples.clone());
            link_qos::start_child_guard(move |sweep| {
                if let Some(line) = sweep.line() {
                    say(&line);
                }
                for f in &sweep.fixed {
                    samples.put(&format!("fixed-{}", f.pid), Duration::ZERO);
                }
            });
        }
        let every = every();
        let _ = std::thread::Builder::new()
            .name("evani-tray-watchdog".into())
            .spawn(move || {
                link_qos::keep_thread_quick(link_qos::Role::Window);
                let main = Arc::new(Pinger::new("The tray's window thread", LATE));
                let pages: Vec<(&'static str, Arc<Pinger>)> = [
                    ("main", "The Evani.Link window's page"),
                    (REMOTE_WINDOW, "The full-screen view's page"),
                    (NOTICE_WINDOW, "The on-screen notice's page"),
                ]
                .into_iter()
                .map(|(label, what)| (label, Arc::new(Pinger::new(what, LATE))))
                .collect();
                loop {
                    std::thread::sleep(every);
                    for p in std::iter::once(&main).chain(pages.iter().map(|(_, p)| p)) {
                        if let Some(line) = p.check() {
                            say(&line);
                        }
                        // A page being closed never answers: go on pinging.
                        p.give_up_after(Duration::from_secs(60));
                    }
                    if let Some(seq) = main.send() {
                        let (p, s) = (main.clone(), samples.clone());
                        let sent = app.run_on_main_thread(move || {
                            if let Some(d) = p.answered(seq) {
                                s.put("main-thread", d);
                            }
                        });
                        if sent.is_err() {
                            main.cancel(seq);
                        }
                    }
                    for (label, p) in &pages {
                        let Some(w) = app.get_webview_window(label) else {
                            continue;
                        };
                        let Some(seq) = p.send() else { continue };
                        let (p2, s) = (p.clone(), samples.clone());
                        let tag = format!("page-{label}");
                        let sent = w.eval_with_callback("0", move |_| {
                            if let Some(d) = p2.answered(seq) {
                                s.put(&tag, d);
                            }
                        });
                        if sent.is_err() {
                            p.cancel(seq);
                        }
                    }
                }
            });
    }
}

// ----------------------------------------------------------------- the tray

fn build_menu(app: &AppHandle, v: &TrayView) -> tauri::Result<Menu<Wry>> {
    let status = MenuItem::with_id(app, "status", &v.status_line, false, None::<&str>)?;
    let open =
        CheckMenuItem::with_id(app, "open", "Open to jobs", !v.paused, v.open, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let mut computer_items = Vec::new();
    for (i, line) in v.computers.iter().enumerate() {
        computer_items.push(MenuItem::with_id(
            app,
            format!("peer-{i}"),
            line,
            false,
            None::<&str>,
        )?);
    }
    if computer_items.is_empty() {
        computer_items.push(MenuItem::with_id(
            app,
            "peer-none",
            "No computers paired yet",
            false,
            None::<&str>,
        )?);
    }
    let refs: Vec<&dyn IsMenuItem<Wry>> = computer_items
        .iter()
        .map(|m| m as &dyn IsMenuItem<Wry>)
        .collect();
    let computers = Submenu::with_id_and_items(app, "computers", "My computers", true, &refs)?;
    // Shared keyboard and mouse (Premium): "Paste from…" and, while one PC
    // controls the other, a way to stop it.
    let mut paste_items = Vec::new();
    for (id, line) in &v.input.paste_from {
        paste_items.push(MenuItem::with_id(
            app,
            format!("paste-{id}"),
            line,
            true,
            None::<&str>,
        )?);
    }
    if paste_items.is_empty() {
        paste_items.push(MenuItem::with_id(
            app,
            "paste-none",
            "Nothing copied on your other PCs yet",
            false,
            None::<&str>,
        )?);
    }
    let paste_refs: Vec<&dyn IsMenuItem<Wry>> = paste_items
        .iter()
        .map(|m| m as &dyn IsMenuItem<Wry>)
        .collect();
    let paste = Submenu::with_id_and_items(app, "paste", "Paste from…", true, &paste_refs)?;
    let release = v
        .input
        .release
        .as_deref()
        .map(|t| MenuItem::with_id(app, "release", t, true, None::<&str>))
        .transpose()?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let show = MenuItem::with_id(app, "show", "Open Evani.Link", true, None::<&str>)?;
    let pause = MenuItem::with_id(
        app,
        "pause",
        if v.paused {
            "Resume Evani.Link"
        } else {
            "Pause Evani.Link"
        },
        true,
        None::<&str>,
    )?;
    let restart = MenuItem::with_id(app, "restart", "Restart Evani.Link", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let mut items: Vec<&dyn IsMenuItem<Wry>> = vec![&status, &open, &sep1, &computers];
    if v.input.paste_menu {
        items.push(&paste);
    }
    if let Some(r) = &release {
        items.push(r);
    }
    items.extend([
        &sep2 as &dyn IsMenuItem<Wry>,
        &show,
        &pause,
        &restart,
        &quit,
    ]);
    Menu::with_items(app, &items)
}

fn icon(v: &TrayView) -> Image<'static> {
    let (px, w, h) = tray_icon_rgba(v.look);
    Image::new_owned(px, w, h)
}

fn apply_view(app: &AppHandle, v: TrayView) {
    let shared = app.state::<Shared>();
    {
        let mut cur = shared.view.lock().unwrap_or_else(|p| p.into_inner());
        if *cur == v {
            return;
        }
        *cur = v.clone();
    }
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(icon(&v)));
        let _ = tray.set_tooltip(Some(&v.tooltip));
        if let Ok(menu) = build_menu(app, &v) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}

async fn refresh_tray(app: &AppHandle, client: &Client) {
    let (status, peers, jobs, input, clip, settings) = tokio::join!(
        client.status(),
        client.peers(),
        client.jobs(),
        client.input(),
        client.clipboard(),
        client.settings()
    );
    match (status, peers) {
        (Ok(s), Ok(p)) => {
            let debug = settings
                .as_ref()
                .is_ok_and(|x| x.log_level == link_api::LogLevel::Debug);
            let v = TrayView::from_api(&s, &p, jobs.ok().as_ref())
                .with_input(InputMenu::from_api(input.ok().as_ref(), clip.ok().as_ref()))
                .with_detailed_log(debug);
            apply_view(app, v)
        }
        (Err(e), _) | (_, Err(e)) => apply_view(app, TrayView::agent_down(&e.to_string())),
    }
}

/// "Paste from Omen 16": that PC's latest copy onto this clipboard (files may
/// take a while, so a long timeout). The window says how it went.
async fn paste_from_tray(app: &AppHandle, client: &Client, id: &str) {
    let Ok(id) = DeviceId::parse(id) else {
        return;
    };
    let long = client.clone().with_timeout(Duration::from_secs(3600));
    match long.paste_from(&id, None).await {
        Ok(r) => {
            let _ = app.emit("toast", r.text);
        }
        Err(e) => {
            show_window(app, Some("input"));
            let _ = app.emit("toast", e.to_string());
        }
    }
}

async fn on_menu(app: AppHandle, id: String) {
    let shared = app.state::<Shared>().inner().clone();
    let Ok(client) = shared.client() else { return };
    let view = shared
        .view
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    match id.as_str() {
        "show" => show_window(&app, None),
        "open" => {
            let req = link_api::OpenRequest {
                open: !view.open,
                conditions: None,
            };
            if let Err(e) = client.set_open(&req).await {
                notify_window(&app, &e.to_string());
            }
            refresh_tray(&app, client).await;
        }
        "pause" => {
            if let Err(e) = client.set_paused(!view.paused).await {
                notify_window(&app, &e.to_string());
            }
            refresh_tray(&app, client).await;
        }
        "restart" => {
            shared
                .guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .reset();
            shared.restart.notify_one();
            #[cfg(target_os = "macos")]
            shared
                .launch
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retry();
            if client.status().await.is_err() {
                start_agent(&shared);
            }
        }
        "quit" => {
            if client.quit().await.is_ok() {
                updates::on_quit(&shared);
            }
            app.exit(0);
        }
        "release" => {
            if let Err(e) = client.release_input().await {
                notify_window(&app, &e.to_string());
            }
            refresh_tray(&app, client).await;
        }
        p if p.starts_with("paste-") && p != "paste-none" => {
            paste_from_tray(&app, client, &p["paste-".len()..]).await;
        }
        _ => {}
    }
}

fn notify_window(app: &AppHandle, sentence: &str) {
    let _ = app.emit("agent-down", sentence);
}

// ------------------------------------------------------- events and restarts

fn agent_exe() -> Option<PathBuf> {
    let me = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "evani-link-agent.exe"
    } else {
        "evani-link-agent"
    };
    let p = me.with_file_name(name);
    p.exists().then_some(p)
}

/// True while the installer or updater replaces the programs (its marker next
/// to them is under 5 minutes old): the agent is not restarted then.
fn updating() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|me| std::fs::metadata(me.with_file_name("updating.lock")).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(300))
}

fn start_agent(shared: &Shared) -> bool {
    let opts = &shared.opts;
    #[cfg(target_os = "macos")]
    let mut launch = shared.launch.lock().unwrap_or_else(|p| p.into_inner());
    #[cfg(target_os = "macos")]
    if launch.message().is_some() {
        return false;
    }
    let Some(exe) = agent_exe() else { return false };
    let mut cmd = std::process::Command::new(exe);
    if let Some(d) = &opts.config_dir {
        cmd.arg("--config-dir").arg(d);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(starting) = mac_setup::Launch::start(&mut cmd) else {
            *launch = mac_setup::Launch::Stopped;
            return false;
        };
        *launch = starting;
        true
    }
    #[cfg(not(target_os = "macos"))]
    cmd.spawn().is_ok()
}

fn matters_for_tray(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Status { .. }
            | Event::LinkState { .. }
            | Event::PeerRemoved { .. }
            | Event::Job { .. }
            | Event::Open { .. }
            | Event::Connected { .. }
            | Event::Lagged { .. }
            | Event::Input { .. }
            | Event::Clipboard { .. }
            | Event::Settings { .. }
    )
}

/// Follows the agent's events for as long as this program runs: forwards each
/// one to the window, keeps the tray up to date, and restarts a dead agent.
async fn follow(app: AppHandle) {
    let shared = app.state::<Shared>().inner().clone();
    let Ok(client) = shared.client().cloned() else {
        apply_view(&app, TrayView::agent_down("no settings folder"));
        return;
    };
    #[cfg(target_os = "macos")]
    let mut last_step = None;
    #[cfg(target_os = "macos")]
    let mut finish_recovery = shared.opts.config_dir.is_none();
    loop {
        match client.events().await {
            Ok(mut stream) => {
                #[cfg(target_os = "macos")]
                {
                    last_step = None;
                    if std::mem::take(&mut finish_recovery) {
                        updates::finish_recovery();
                    }
                }
                #[cfg(target_os = "macos")]
                shared
                    .launch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .connected();
                shared
                    .guard
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .started(Instant::now());
                refresh_tray(&app, &client).await;
                media::refresh_lending(&app, &client).await;
                #[cfg(windows)]
                if let Ok(share) = client.screen_share().await {
                    screen_audio::sending(&app, &share);
                }
                while let Some(item) = stream.next().await {
                    let Ok(ev) = item else { break };
                    if let Event::SignedUpdate { ticket, .. } = &ev {
                        updates::requested(app.clone(), ticket.clone());
                        continue;
                    }
                    if let Event::PeerRemoved { peer_id } = &ev {
                        shared.monitors.forget(peer_id);
                    }
                    if let Event::Status { status } = &ev {
                        shared.monitors.suspend(&app, status.paused);
                    }
                    if let Ok(v) = serde_json::to_value(&ev) {
                        let _ = app.emit_to("main", "link-event", v);
                    }
                    media::observe(&app, &ev);
                    #[cfg(windows)]
                    if let Event::ScreenShare { share } = &ev {
                        screen_audio::sending(&app, share);
                    }
                    if matches!(ev, Event::Lagged { .. }) {
                        media::refresh_lending(&app, &client).await;
                    }
                    if let Event::Input { input } = &ev {
                        sync_remote_view(&app, input);
                        sync_alert(&app, input);
                    }
                    if matters_for_tray(&ev) {
                        refresh_tray(&app, &client).await;
                    }
                }
            }
            Err(e) => {
                #[cfg(target_os = "macos")]
                if matches!(e, ClientError::NotRunning) {
                    let pending = shared
                        .launch
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .message();
                    if let Some((code, message)) = pending {
                        if last_step != Some(code) {
                            last_step = Some(code);
                            apply_view(&app, TrayView::agent_down(message));
                            let _ = app.emit("mac-startup", (code, message));
                        }
                        let wait =
                            if matches!(code, "mac_identity" | "mac_pairings" | "mac_starting") {
                                Duration::from_millis(250)
                            } else {
                                Duration::from_secs(1)
                            };
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    last_step = None;
                }
                let dead = matches!(e, ClientError::NotRunning);
                let restarting =
                    dead && !shared.opts.no_agent_restart && agent_exe().is_some() && !updating();
                if restarting && cfg!(target_os = "macos") {
                    let _ = app.emit(
                        "mac-startup",
                        ("mac_starting", "Starting Evani.Link on this Mac…"),
                    );
                } else {
                    let sentence = e.to_string();
                    apply_view(&app, TrayView::agent_down(&sentence));
                    notify_window(&app, &sentence);
                }
                if restarting {
                    link_tray::after_agent_died(
                        &shared.guard,
                        &shared.restart,
                        || start_agent(&shared),
                        |sentence| {
                            apply_view(&app, TrayView::agent_down(sentence));
                            notify_window(&app, sentence);
                        },
                    )
                    .await;
                    // Give a fresh agent a moment to open its API.
                    let delay = if cfg!(target_os = "macos") {
                        Duration::from_millis(150)
                    } else {
                        Duration::from_secs(2)
                    };
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
        }
        // The stream ended (agent stopped or restarting): try again shortly.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// One tray app per settings folder: a named mutex says one runs, a named
/// auto-reset event asks it to show its window. Names: `one_copy_names`.
#[cfg(windows)]
mod one_copy {
    use link_tray::one_copy_names;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    /// The "show your window" event. Kept open for the life of the program.
    pub struct Signal(isize);

    impl Signal {
        fn handle(&self) -> HANDLE {
            HANDLE(self.0 as *mut _)
        }

        /// Second copy: wake the running one.
        pub fn raise(&self) {
            // SAFETY: the handle is a valid event handle owned by this program.
            let _ = unsafe { SetEvent(self.handle()) };
        }
    }

    pub enum Claim {
        First(Signal),
        Second(Signal),
        Unknown,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn claim(api_address: &str) -> Claim {
        let (lock, show) = one_copy_names(api_address);
        let (lock, show) = (wide(&lock), wide(&show));
        // The event first (it opens the running copy's if there is one), so the
        // second copy always has something to raise.
        // SAFETY: the names are NUL-terminated and live across the calls.
        let Ok(event) = (unsafe { CreateEventW(None, false, false, PCWSTR(show.as_ptr())) }) else {
            return Claim::Unknown;
        };
        let signal = Signal(event.0 as isize);
        // SAFETY: as above. The mutex handle is left open on purpose: it is the
        // lock, and Windows lets go of it when this program ends.
        match unsafe { CreateMutexW(None, false, PCWSTR(lock.as_ptr())) } {
            Ok(_) if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS => Claim::Second(signal),
            Ok(_) => Claim::First(signal),
            Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => Claim::Second(signal),
            Err(_) => Claim::Unknown,
        }
    }

    /// First copy: runs `show` each time a later copy asks.
    pub fn on_show(signal: Signal, show: impl Fn() + Send + 'static) {
        std::thread::spawn(move || {
            loop {
                // SAFETY: the handle stays open for the life of the program.
                let r = unsafe { WaitForSingleObject(signal.handle(), INFINITE) };
                if r != WAIT_OBJECT_0 {
                    return;
                }
                show();
            }
        });
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|v| v == mac_setup::CHECK)
    {
        std::process::exit(if mac_setup::trusted() {
            0
        } else {
            mac_setup::MISSING
        });
    }
    // Never in efficiency mode, and this window thread above normal: on a fully
    // busy PC the screen must never wait on Evani.Link (link-qos; the 16 Nov 2026
    // freezes, docs/FREEZE-2026-11.md).
    let quick = link_qos::keep_process_quick();
    link_qos::keep_thread_quick(link_qos::Role::Ui);
    let opts = Options::from_args();
    // Finder launches the menu bar app without --show.
    let show =
        opts.show || (cfg!(target_os = "macos") && !std::env::args_os().any(|a| a == "--updated"));
    let shared = Shared::new(opts);
    // Before anything else starts: a second copy (the installer's last step,
    // the Start menu, or the agent starting its tray again) asks the running
    // one to show its window if it was started with --show, then exits with
    // code 0, instead of opening a second tray icon and window.
    #[cfg(windows)]
    let show_signal = match &shared.client {
        Some(c) => match one_copy::claim(c.endpoint().address()) {
            one_copy::Claim::First(signal) => Some(signal),
            one_copy::Claim::Second(signal) => {
                if second_launch_shows_window(&std::env::args().collect::<Vec<_>>()) {
                    signal.raise();
                }
                std::process::exit(0);
            }
            // The lock can't be made: carry on as before rather than not start.
            one_copy::Claim::Unknown => None,
        },
        None => None,
    };
    let app = tauri::Builder::default()
        .manage(shared)
        .invoke_handler(tauri::generate_handler![
            api,
            updates::release_updates,
            media::start_media,
            media::stop_media,
            media::active_captures,
            media::stop_sharing,
            media::receiving,
            media::camera_frame,
            media::preview_failed,
            media::setup_camera,
            media::setup_microphone,
            media::mac_input_choice,
            open_accessibility,
            check_mac_accessibility,
            retry_mac_startup,
            fix_firewall,
            open_folder,
            screen_watch,
            screen_audio::screen_audio,
            screen_unwatch,
            remote_target,
            notice_text
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            // The window, hidden until asked for; its page knows it can't be seen.
            let main_window = page_window(&handle, "main", "index.html")
                .title("Evani.Link")
                .inner_size(1000.0, 740.0)
                .min_inner_size(600.0, 480.0)
                .visible(false)
                .center()
                .build()?;
            page_seen(&main_window, false);
            let log = handle.state::<Shared>().log.clone();
            if let (Some(l), Ok(Some(was))) = (&log, &quick) {
                l.line(&format!(
                    "Kept the tray out of efficiency mode (it was at {was})."
                ));
            }
            watch::start(handle.clone(), log);
            updates::start(&handle);
            let start = TrayView::agent_down("starting");
            let menu = build_menu(&handle, &start)?;
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(icon(&start))
                .tooltip("Evani.Link")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let app = app.clone();
                    let id = event.id().as_ref().to_string();
                    tauri::async_runtime::spawn(on_menu(app, id));
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_window(tray.app_handle(), None);
                    }
                })
                .build(app)?;
            tauri::async_runtime::spawn(follow(handle.clone()));
            #[cfg(windows)]
            if let Some(signal) = show_signal {
                let h = handle.clone();
                one_copy::on_show(signal, move || show_window(&h, None));
            }
            if show {
                show_window(&handle, None);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(
                event,
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
            ) {
                media::closing(window.app_handle(), window.label());
            }
            // The capture indicator stays visible until capture ends.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "privacy"
            {
                api.prevent_close();
                show_window(window.app_handle(), Some("home"));
            }
            // Closing the window keeps Evani.Link in the tray.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && (window.label() == "main"
                    || window.label() == REMOTE_WINDOW
                    || window.label() == NOTICE_WINDOW)
            {
                api.prevent_close();
                if window.label() == "main" {
                    let _ = window.emit("close-screen-view", ());
                }
                match window.app_handle().get_webview_window(window.label()) {
                    Some(w) => conceal(&w),
                    None => {
                        let _ = window.hide();
                    }
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("the Evani.Link window could not start");
    app.run(|_app, event| {
        #[cfg(target_os = "macos")]
        if matches!(&event, tauri::RunEvent::Reopen { .. }) {
            show_window(_app, None);
        }
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            // Only Quit ends the program, never the last window closing.
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}
