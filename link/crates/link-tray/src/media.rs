//! Local receive controls. The main window chooses a paired source and an
//! explicit playback endpoint. The clean camera window can only pull the
//! latest JPEG for the selected session. Closing the window drops its stream.

use super::{Shared, page_window};
use link_api::{Client, DeviceId, ScreenRecord, mic::MicRecord};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, ipc::Response};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Camera,
    Mic,
}

type Frames = Arc<AsyncMutex<watch::Receiver<Vec<u8>>>>;

struct Session {
    token: u64,
    peer: String,
    // Removing the session interrupts a pending connect, too.
    _cancel: oneshot::Sender<()>,
    frames: Option<Frames>,
}

#[derive(Default)]
pub(super) struct Sessions {
    next: u64,
    camera: Option<Session>,
    mic: Option<Session>,
}

impl Sessions {
    fn slot(&mut self, kind: Kind) -> &mut Option<Session> {
        match kind {
            Kind::Camera => &mut self.camera,
            Kind::Mic => &mut self.mic,
        }
    }

    fn remove(&mut self, kind: Kind, token: Option<u64>) -> bool {
        let slot = self.slot(kind);
        if slot
            .as_ref()
            .is_some_and(|s| token.is_none_or(|t| t == s.token))
        {
            *slot = None;
            true
        } else {
            false
        }
    }
}

fn require_main(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Use the main Evani.Link window.".into());
    }
    Ok(())
}

#[tauri::command]
pub(super) fn receiving(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
) -> Result<serde_json::Value, String> {
    require_main(&window)?;
    let m = state.media.lock().unwrap_or_else(|p| p.into_inner());
    Ok(serde_json::json!({
        "camera": m.camera.as_ref().map(|s| &s.peer),
        "mic": m.mic.as_ref().map(|s| &s.peer),
    }))
}

fn preview_token(label: &str) -> Option<u64> {
    let id = label.strip_prefix("camera-")?.parse::<u64>().ok()?;
    (label == format!("camera-{id}")).then_some(id)
}

fn finish(app: &AppHandle, kind: Kind, token: Option<u64>, close: bool, message: Option<String>) {
    let removed = {
        let state = app.state::<Shared>();
        let mut m = state.media.lock().unwrap_or_else(|p| p.into_inner());
        let Some(id) = m.slot(kind).as_ref().map(|session| session.token) else {
            return;
        };
        if !m.remove(kind, token) {
            return;
        }
        id
    };
    if kind == Kind::Camera
        && close
        && let Some(w) = app.get_webview_window(&format!("camera-{removed}"))
    {
        let _ = w.destroy();
    }
    let _ = app.emit_to(
        "main",
        "media-changed",
        serde_json::json!({"kind":kind,"message":message}),
    );
}

pub(super) fn closing(app: &AppHandle, label: &str) {
    match label {
        "main" => {
            finish(app, Kind::Camera, None, true, None);
            finish(app, Kind::Mic, None, false, None);
        }
        label => {
            if let Some(token) = preview_token(label) {
                finish(app, Kind::Camera, Some(token), false, None);
            }
        }
    }
}

#[tauri::command]
pub(super) async fn stop_media(
    app: AppHandle,
    window: WebviewWindow,
    kind: Kind,
) -> Result<(), String> {
    require_main(&window)?;
    finish(&app, kind, None, true, None);
    Ok(())
}

#[tauri::command]
pub(super) async fn start_media(
    app: AppHandle,
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    kind: Kind,
    id: String,
    output: Option<String>,
) -> Result<(), String> {
    require_main(&window)?;
    if !window.is_visible().unwrap_or(false) {
        return Err("Open Evani.Link to start sharing.".into());
    }
    let client = state.client()?.clone();
    let peer = DeviceId::parse(&id).map_err(|e| e.message)?;
    if kind == Kind::Mic && output.as_deref().is_none_or(|v| v.is_empty()) {
        return Err("Choose an audio output first.".into());
    }
    let (cancel, stopped) = oneshot::channel();
    let (send, receive) = watch::channel(Vec::new());
    let token = {
        let mut m = state.media.lock().unwrap_or_else(|p| p.into_inner());
        if m.slot(kind).is_some() {
            return Err("Stop the current connection first.".into());
        }
        m.next += 1;
        let token = m.next;
        *m.slot(kind) = Some(Session {
            token,
            peer: id,
            _cancel: cancel,
            frames: (kind == Kind::Camera).then(|| Arc::new(AsyncMutex::new(receive))),
        });
        token
    };
    if kind == Kind::Camera {
        let w = match page_window(&app, &format!("camera-{token}"), "camera.html")
            .title("Evani.Link Camera")
            .inner_size(800.0, 450.0)
            .min_inner_size(320.0, 180.0)
            .center()
            .build()
        {
            Ok(w) => w,
            Err(e) => {
                finish(&app, kind, Some(token), false, None);
                return Err(format!("Couldn’t open the camera window. {e}"));
            }
        };
        let current = state
            .media
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .camera
            .as_ref()
            .map(|s| s.token);
        if current != Some(token) {
            let _ = w.destroy();
            return Ok(());
        }
    }
    tauri::async_runtime::spawn(async move {
        let message = tokio::select! {
            biased;
            _ = stopped => return,
            result = stream(client, peer, kind, output, send) => result.err(),
        };
        finish(&app, kind, Some(token), true, message);
    });
    Ok(())
}

async fn stream(
    client: Client,
    peer: DeviceId,
    kind: Kind,
    output: Option<String>,
    send: watch::Sender<Vec<u8>>,
) -> Result<(), String> {
    match kind {
        Kind::Camera => {
            let mut feed = client
                .camera_stream(&peer)
                .await
                .map_err(|e| e.to_string())?;
            while let Some(record) = feed.next().await {
                match record.map_err(|e| e.to_string())? {
                    ScreenRecord::Picture(_, bytes) => {
                        if send.send(bytes).is_err() {
                            break;
                        }
                    }
                    ScreenRecord::Json(v) if v["type"] == "ended" => return Err(reason(&v)),
                    _ => {}
                }
            }
        }
        Kind::Mic => {
            let mut feed = client
                .listen_mic(&peer, output.unwrap_or_default())
                .await
                .map_err(|e| e.to_string())?;
            while let Some(record) = feed.next().await {
                if let MicRecord::Json(v) = record.map_err(|e| e.to_string())?
                    && v["type"] == "ended"
                {
                    return Err(reason(&v));
                }
            }
        }
    }
    Err("The connection ended.".into())
}

fn reason(v: &serde_json::Value) -> String {
    v["message"]
        .as_str()
        .unwrap_or("The other computer stopped sharing.")
        .into()
}

#[tauri::command]
pub(super) async fn camera_frame(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
) -> Result<Response, String> {
    let token = preview_token(window.label()).ok_or("Open the camera window.")?;
    let frames = state
        .media
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .camera
        .as_ref()
        .filter(|s| s.token == token)
        .and_then(|s| s.frames.clone())
        .ok_or("Camera closed.")?;
    // Pulling keeps at most one frame buffered even if the WebView slows down.
    let mut rx = frames.lock().await;
    rx.changed().await.map_err(|_| "Camera stopped.")?;
    let jpeg = rx.borrow_and_update().clone();
    Ok(Response::new(jpeg))
}

/// Drop capture immediately if decoding fails, including while the source
/// can still send. A delayed error from an old window cannot stop a new one.
#[tauri::command]
pub(super) async fn preview_failed(window: WebviewWindow) -> Result<(), String> {
    let token = preview_token(window.label()).ok_or("Open the camera window.")?;
    finish(
        window.app_handle(),
        Kind::Camera,
        Some(token),
        true,
        Some("Camera stopped because a picture could not be displayed.".into()),
    );
    Ok(())
}

/// Only a visible Home window can launch the fixed, embedded component.
/// The installer handles elevation. Link never sees an administrator password.
/// Default audio settings belong to an explicit action in the installed
/// app. The agent and its local API have no command to change the default.
#[tauri::command]
pub(super) async fn mac_input_choice(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    action: String,
    id: Option<String>,
    expected: Option<u32>,
) -> Result<serde_json::Value, String> {
    require_main(&window)?;
    #[cfg(target_os = "macos")]
    {
        let client = state.client()?;
        if state.opts.config_dir.is_some()
            || !super::mac_setup::installed_at_default(client.endpoint().settings_dir())
        {
            return Err("Use the copy in Applications.".into());
        }
        let request = match action.as_str() {
            "status" if id.is_none() && expected.is_none() => None,
            "restore" if id.is_none() => {
                Some((expected.ok_or("Check the Mac input first.")?, true))
            }
            "use" => {
                let peer = DeviceId::parse(&id.ok_or("Choose a computer first.")?)
                    .map_err(|e| e.message)?;
                let setup = client.mic_setup().await.map_err(|e| e.to_string())?;
                if !setup.installed
                    || setup.preferences.receive.as_ref() != Some(&peer)
                    || !client
                        .mic()
                        .await
                        .map_err(|e| e.to_string())?
                        .sources
                        .iter()
                        .any(|s| s.id == peer)
                {
                    return Err("Connect this computer’s shared mic first.".into());
                }
                Some((expected.ok_or("Check the Mac input first.")?, false))
            }
            _ => return Err("Unknown Mac input choice.".into()),
        };
        if request.is_some() && !window.is_visible().unwrap_or(false) {
            return Err("Open Evani.Link to change the Mac input.".into());
        }
        let choice = state.mac_input.clone();
        let status = tokio::task::spawn_blocking(move || match request {
            Some((expected, restore)) => choice.change(expected, restore),
            None => choice.status(),
        })
        .await
        .map_err(|e| e.to_string())??;
        serde_json::to_value(status).map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, action, id, expected);
        Err("Only available on Mac.".into())
    }
}

#[tauri::command]
pub(super) async fn setup_microphone(
    window: WebviewWindow,
    _state: tauri::State<'_, Shared>,
) -> Result<(), String> {
    require_main(&window)?;
    if !window.is_visible().unwrap_or(false) {
        return Err("Open Evani.Link to set up a microphone.".into());
    }
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(|| {
            let path = std::env::current_exe().map_err(|e| e.to_string())?;
            let app = path
                .ancestors()
                .nth(3)
                .ok_or("Open Evani.Link from Applications.")?;
            let pkg = app.join("Contents/Resources/Evani.Link Microphone.pkg");
            if !pkg.is_file()
                || pkg.is_symlink()
                || !std::process::Command::new("/usr/bin/codesign")
                    .args(["--verify", "--deep", "--strict"])
                    .arg(app)
                    .status()
                    .is_ok_and(|s| s.success())
            {
                return Err(
                    "The microphone installer is missing or damaged. Reinstall Evani.Link."
                        .to_string(),
                );
            }
            if std::process::Command::new("/usr/bin/open")
                .arg(pkg)
                .status()
                .is_ok_and(|s| s.success())
            {
                Ok(())
            } else {
                Err("macOS couldn’t open the Evani.Link Microphone installer.".into())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(windows)]
    {
        if !_state
            .client()?
            .mic_setup()
            .await
            .map_err(|e| e.to_string())?
            .can_install
        {
            return Err(
                "Update Evani.Link to a release with a Microsoft-signed microphone driver.".into(),
            );
        }
        let helper = super::next_to_me("evani-link-microphone-setup.exe")?;
        let code = tokio::task::spawn_blocking(move || {
            use std::os::windows::process::CommandExt;
            let script = format!(
                "$p = Start-Process -FilePath '{}' -ArgumentList 'install' -Verb RunAs -Wait -PassThru -ErrorAction Stop; exit $p.ExitCode",
                helper.display().to_string().replace('\'', "''")
            );
            std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .creation_flags(0x0800_0000)
                .stdin(std::process::Stdio::null())
                .status()
        }).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        match code.code() {
            Some(0) => Ok(()),
            Some(3010) => {
                Err("Microphone installed. Restart Windows when convenient to finish setup.".into())
            }
            _ => Err("Windows cancelled or couldn’t finish microphone setup.".into()),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Err("Evani.Link Microphone is unavailable on this system.".into())
}

#[tauri::command]
pub(super) async fn setup_camera(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
) -> Result<&'static str, String> {
    require_main(&window)?;
    if !window.is_visible().unwrap_or(false) {
        return Err("Open Evani.Link to set up a camera.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = state;
        let helper = super::next_to_me("evani-link-camera-setup.exe")?;
        let script = format!(
            "$p = Start-Process -FilePath '{}' -ArgumentList 'install' -Verb RunAs -Wait -PassThru -ErrorAction Stop; exit $p.ExitCode",
            helper.display().to_string().replace('\'', "''")
        );
        let status = tokio::task::spawn_blocking(move || {
            std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .creation_flags(0x0800_0000)
                .stdin(std::process::Stdio::null())
                .status()
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        if status.success() {
            Ok("ready")
        } else {
            Err("Windows cancelled or couldn’t finish camera setup.".into())
        }
    }
    #[cfg(target_os = "macos")]
    {
        let client = state.client()?;
        if state.opts.config_dir.is_some()
            || !super::mac_setup::installed_at_default(client.endpoint().settings_dir())
        {
            return Err("Use the signed app in Applications to set up Evani.Link Camera.".into());
        }
        let camera = client.camera().await.map_err(|e| e.to_string())?;
        if camera.setup != link_api::CameraSetup::NotSetUp || camera.sources.is_empty() {
            return Err("Check the offered camera and this Mac’s setup again.".into());
        }
        unsafe extern "C" {
            fn el_camera_activate() -> i32;
        }
        let result = tokio::task::spawn_blocking(|| {
            // SAFETY: native code submits only the embedded extension's
            // identifier and returns a status. No pointers cross this call.
            unsafe { el_camera_activate() }
        })
        .await
        .map_err(|e| e.to_string())?;
        match result {
            0=>Ok("ready"),
            1=>Ok("approval"),
            2=>Ok("restart"),
            -2=>Err("Camera setup was cancelled.".into()),
            -3=>Err("Open the signed copy of Evani.Link in Applications.".into()),
            _=>Err("macOS couldn’t enable Evani.Link Camera. Check camera extensions in System Settings.".into())
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = state;
        Err("Use Open camera to preview a camera on this computer.".into())
    }
}

const PRIVACY: &str = "privacy";

/// Active captures, not merely saved permissions. The main window may be
/// hidden when a remote call application opens its virtual camera.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Lending {
    camera: Option<link_api::ScreenPeer>,
    mic: Option<link_api::ScreenPeer>,
}

impl Lending {
    fn source(&self, kind: Kind) -> &Option<link_api::ScreenPeer> {
        match kind {
            Kind::Camera => &self.camera,
            Kind::Mic => &self.mic,
        }
    }

    fn count(&self) -> usize {
        usize::from(self.camera.is_some()) + usize::from(self.mic.is_some())
    }
}

fn update_lending(app: &AppHandle, change: impl FnOnce(&mut Lending)) {
    let shared = app.state::<Shared>();
    let active = {
        let mut cur = shared.lending.lock().unwrap_or_else(|p| p.into_inner());
        let before = cur.clone();
        change(&mut cur);
        if *cur == before {
            return;
        }
        cur.clone()
    };
    let notice = app.get_webview_window(PRIVACY);
    if active.count() == 0 {
        if let Some(w) = notice {
            super::conceal(&w);
        }
        return;
    }
    let width = 380.0;
    let height = 56.0 * active.count() as f64;
    if let Some(w) = notice {
        let _ = w.set_size(tauri::LogicalSize::new(width, height));
        let _ = w.emit_to(PRIVACY, "capture-update", &active);
        super::reveal(&w);
    } else {
        let mut builder = page_window(app, PRIVACY, "privacy.html")
            .title("Evani.Link sharing")
            .decorations(false)
            .inner_size(width, height)
            .resizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false);
        if let Ok(Some(m)) = app.primary_monitor() {
            let pos = m.position().to_logical::<f64>(m.scale_factor());
            let size = m.size().to_logical::<f64>(m.scale_factor());
            builder = builder.position(pos.x + size.width - width - 24., pos.y + 54.);
        }
        if builder.build().is_err() {
            super::show_window(app, Some("home"));
        }
    }
}

pub(super) async fn refresh_lending(app: &AppHandle, client: &Client) {
    let (camera, mic) = tokio::join!(client.camera(), client.mic());
    update_lending(app, |cur| {
        if let Ok(c) = camera {
            cur.camera = c.in_use_by;
        }
        if let Ok(m) = mic {
            cur.mic = m.in_use_by;
        }
    });
}

pub(super) fn observe(app: &AppHandle, event: &link_api::Event) {
    match event {
        link_api::Event::Mic { mic } => update_lending(app, |cur| cur.mic = mic.in_use_by.clone()),
        link_api::Event::Camera { camera } => {
            update_lending(app, |cur| cur.camera = camera.in_use_by.clone())
        }
        _ => {}
    }
}

#[tauri::command]
pub(super) fn active_captures(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
) -> Result<Lending, String> {
    if window.label() != PRIVACY {
        return Err("Use the sharing notice.".into());
    }
    Ok(state
        .lending
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone())
}

/// Only revoke the named current peer's grant. A stale Stop cannot apply to
/// a different peer. A disk write failure must still stop current capture.
#[tauri::command]
pub(super) async fn stop_sharing(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    kind: Kind,
    id: String,
) -> Result<(), String> {
    if !matches!(window.label(), PRIVACY | "main") {
        return Err("Use the sharing notice.".into());
    }
    let id = DeviceId::parse(&id).map_err(|e| e.message)?;
    let client = state.client()?;
    if window.label() == PRIVACY
        && state
            .lending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .source(kind)
            .as_ref()
            .is_none_or(|s| s.id != id)
    {
        return Err("This computer has stopped using that device.".into());
    }
    let device = match kind {
        Kind::Camera => link_api::MediaDevice::Camera,
        Kind::Mic => link_api::MediaDevice::Mic,
    };
    if client
        .set_media(&link_api::MediaRequest {
            id,
            device,
            allowed: false,
        })
        .await
        .is_err()
    {
        let stopped = match kind {
            Kind::Camera => client.set_camera(false).await.is_ok(),
            Kind::Mic => client.set_mic(false).await.is_ok(),
        };
        super::show_window(window.app_handle(), Some("home"));
        let error = if stopped {
            "Stopped this device for now. Couldn’t save the change. Check sharing before restarting."
        } else {
            "Couldn’t confirm that sharing stopped. Check Evani.Link on this computer."
        };
        let _ = window.app_handle().emit_to("main", "toast", error);
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_specific_preview_can_read_or_stop_its_own_stream() {
        for other in [
            "main",
            "privacy",
            "camera",
            "camera-+4",
            "camera-04",
            "camera-3/x",
        ] {
            assert_eq!(preview_token(other), None);
        }
        assert_eq!(preview_token("camera-4"), Some(4));
    }
    #[test]
    fn closing_one_session_stops_only_its_stream_and_stale_tasks_cannot_stop_a_new_one() {
        let mut m = Sessions::default();
        let (camera, mut a) = oneshot::channel();
        let (mic, mut b) = oneshot::channel();
        m.camera = Some(Session {
            token: 3,
            peer: "a".into(),
            _cancel: camera,
            frames: None,
        });
        m.mic = Some(Session {
            token: 4,
            peer: "b".into(),
            _cancel: mic,
            frames: None,
        });
        assert!(!m.remove(Kind::Camera, Some(1)));
        assert!(m.remove(Kind::Camera, Some(3)));
        assert_eq!(a.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert_eq!(b.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert!(m.remove(Kind::Mic, None));
        assert_eq!(b.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }
}
