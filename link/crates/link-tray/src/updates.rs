//! Only the local main window changes update preferences. A paired agent can
//! request the same signed release check if the receiver has opted in.
use super::Shared;
use link_api::{AppId, AssistRequest, Client, ReleaseReport, ReleaseState, SoundStatus};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

static RESTART: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn preference(s: &Shared) -> Result<PathBuf, String> {
    if s.opts.config_dir.is_some() {
        return Err("Updates are disabled in a test instance.".into());
    }
    Ok(s.client()?
        .endpoint()
        .settings_dir()
        .join("auto-update.enabled"))
}

fn helper(arg: &str) -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = exe.with_file_name(if cfg!(windows) {
        "evani-link-updater.exe"
    } else {
        "evani-link-updater"
    });
    if !path.is_file() {
        return Err("The update helper is missing. Install the complete package.".into());
    }
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.arg(arg);
    Ok(cmd)
}

async fn call(arg: &'static str) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let r = helper(arg)?.output().map_err(|e| e.to_string())?;
        if !r.status.success() {
            let message = String::from_utf8_lossy(&r.stderr).trim().to_string();
            return Err(if message.is_empty() {
                "Unable to update Link.".into()
            } else {
                message
            });
        }
        Ok(String::from_utf8_lossy(&r.stdout).trim().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn release_updates(
    window: WebviewWindow,
    state: tauri::State<'_, Shared>,
    action: String,
) -> Result<serde_json::Value, String> {
    if window.label() != "main" {
        return Err("Use Link settings.".into());
    }
    let file = preference(&state)?;
    let message = match action.as_str() {
        "status" => call("--status").await?,
        "check" => call("--check").await?,
        "install" => {
            let message = call("--check").await?;
            if !call("--ready").await?.is_empty() {
                schedule(window.app_handle().clone(), Trigger::Local);
                "Update ready. Link will reopen when idle.".into()
            } else {
                message
            }
        }
        "restart-on" | "restart-off" => {
            if !file.is_file() {
                return Err("Turn on signed downloads first.".into());
            }
            std::fs::write(&file, if action == "restart-on" { b"2" } else { b"1" })
                .map_err(|e| e.to_string())?;
            if action == "restart-on" {
                schedule(window.app_handle().clone(), Trigger::Automatic);
                "Link will install signed releases and reopen when idle.".into()
            } else {
                "Downloaded updates will wait for Quit.".into()
            }
        }
        "enable" => {
            std::fs::write(&file, b"1").map_err(|e| e.to_string())?;
            call("--check")
                .await
                .unwrap_or_else(|e| format!("Automatic updates are on. {e}"))
        }
        "disable" => {
            if file.exists() {
                std::fs::remove_file(&file).map_err(|e| e.to_string())?;
            }
            call("--cancel").await?
        }
        _ => return Err("Unknown update action.".into()),
    };
    Ok(
        serde_json::json!({"automatic":file.is_file(),"restart":automatic_restart(&file),"message":message}),
    )
}

fn automatic_restart(flag: &std::path::Path) -> bool {
    std::fs::read(flag).is_ok_and(|v| v == b"2")
}

#[cfg(target_os = "macos")]
pub fn finish_recovery() {
    // The previous helper may still hold its install lock when Launch
    // Services returns. Cleanup belongs to the first healthy connection,
    // even if macOS needed time to approve Keychain access.
    tauri::async_runtime::spawn(async move {
        for delay in [5, 20, 60] {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            if call("--finish-recovery").await.is_ok() {
                return;
            }
        }
    });
}

pub fn start(app: &tauri::AppHandle) {
    let Ok(flag) = preference(&app.state::<Shared>()) else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            if automatic_restart(&flag) {
                schedule(app.clone(), Trigger::Automatic);
            } else if flag.is_file() {
                let _ = call("--check-automatic").await;
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

pub fn on_quit(s: &Shared) {
    if s.opts.config_dir.is_none()
        && let Ok(mut cmd) = helper("--apply")
    {
        let _ = cmd.spawn();
    }
}

enum Trigger {
    Local,
    Automatic,
    Paired(AppId),
}

impl Trigger {
    fn permitted(&self, flag: &std::path::Path) -> bool {
        match self {
            Self::Local => true,
            Self::Automatic => automatic_restart(flag),
            Self::Paired(_) => flag.is_file(),
        }
    }

    async fn report(&self, c: &Client, state: ReleaseState) -> Result<(), String> {
        if let Self::Paired(ticket) = self {
            c.report_release(&ReleaseReport {
                ticket: ticket.clone(),
                state,
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

pub fn requested(app: AppHandle, ticket: AppId) {
    schedule(app, Trigger::Paired(ticket));
}

fn schedule(app: AppHandle, trigger: Trigger) {
    tauri::async_runtime::spawn(async move {
        let s = app.state::<Shared>().inner().clone();
        let Ok(c) = s.client().cloned() else { return };
        let outcome = async {
            let _slot = RESTART
                .try_lock()
                .map_err(|_| "Another update is already pending.".to_string())?;
            let flag = preference(&s)?;
            if !trigger.permitted(&flag) {
                return Err("Update cancelled.".into());
            }
            trigger.report(&c, ReleaseState::Checking).await?;
            if !matches!(trigger, Trigger::Local) {
                call("--check-automatic").await?;
            }
            if call("--ready").await?.is_empty() {
                trigger.report(&c, ReleaseState::Current).await?;
                return Ok(());
            }
            trigger.report(&c, ReleaseState::Waiting).await?;
            let _ = app.emit_to(
                "main",
                "toast",
                "A signed update is ready. Link will restart when idle.",
            );
            let start = Instant::now();
            let mut quiet = 0;
            while start.elapsed() < Duration::from_secs(540) {
                if !trigger.permitted(&flag) {
                    return Err("Update cancelled.".into());
                }
                if idle(&s, &c).await {
                    quiet += 1;
                } else {
                    quiet = 0;
                }
                if quiet >= 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            if quiet < 3 {
                return Err("Link is busy. The signed update is still staged.".into());
            }
            let mut child = tauri::async_runtime::spawn_blocking(prepare_restart)
                .await
                .map_err(|e| e.to_string())??;
            if !idle(&s, &c).await || !trigger.permitted(&flag) {
                return Err("Activity resumed or the update was cancelled.".into());
            }
            // The agent checks the requesting peer's pairing, permission and
            // live path one last time, even if the download took minutes.
            trigger.report(&c, ReleaseState::Installing).await?;
            c.quit().await.map_err(|e| e.to_string())?;
            child
                .stdin
                .take()
                .ok_or("Update helper closed.")?
                .write_all(b"APPLY\n")
                .map_err(|e| e.to_string())?;
            app.exit(0);
            Ok::<(), String>(())
        }
        .await;
        if let Err(message) = outcome {
            let _ = trigger.report(&c, ReleaseState::Failed).await;
            let _ = app.emit_to("main", "toast", message);
        }
    });
}

fn prepare_restart() -> Result<Child, String> {
    let mut child = helper("--apply-restart")?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut ack = String::new();
    BufReader::new(child.stdout.take().ok_or("No update helper response.")?)
        .read_line(&mut ack)
        .map_err(|e| e.to_string())?;
    if ack.trim() != "READY" {
        let _ = child.wait();
        return Err("Unable to prepare the update. Link will keep running.".into());
    }
    Ok(child)
}

async fn idle(s: &Shared, c: &Client) -> bool {
    if !s
        .watches
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .running
        .is_empty()
        || s.media.lock().unwrap_or_else(|e| e.into_inner()).busy()
        || s.monitors.playing()
    {
        return false;
    }
    let (status, input, jobs, files, share, assist, camera, mic) = tokio::join!(
        c.status(),
        c.input(),
        c.jobs(),
        c.app_files(None),
        c.screen_share(),
        c.assist(&AssistRequest::Status),
        c.camera(),
        c.mic()
    );
    status.is_ok_and(|v| {
        !v.paused && !v.update_busy && v.pairings_refused.is_none() && v.settings_refused.is_none()
    }) && input.is_ok_and(|i| {
        matches!(
            i.mode.as_str(),
            "off" | "ready" | "capture_error" | "waiting_permission"
        ) && i.other.is_none()
    }) && jobs.is_ok_and(|j| {
        j.sent
            .iter()
            .chain(&j.running_for_others)
            .all(|job| job.state.is_end())
    }) && files.is_ok_and(|f| f.files.iter().all(|file| file.state.is_end()))
        && share.is_ok_and(|v| {
            v.watchers.is_empty()
                && !v
                    .sound_status
                    .values()
                    .any(|x| matches!(x, SoundStatus::Sending | SoundStatus::Opening))
        })
        && assist.is_ok_and(|v| v["active"] == false)
        && camera.is_ok_and(|v| {
            v.in_use_by.is_none() && v.virtual_camera.state != link_api::VirtualCameraState::InUse
        })
        && mic.is_ok_and(|v| v.in_use_by.is_none())
}
