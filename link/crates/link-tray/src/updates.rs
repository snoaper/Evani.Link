//! Release downloads are opt-in per installation. Only the local main
//! window can change the preference. No remote API runs the updater.
use super::Shared;
use std::{path::PathBuf, process::Command, time::Duration};
use tauri::{Manager, WebviewWindow};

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
    Ok(serde_json::json!({"automatic":file.is_file(),"message":message}))
}

pub fn start(app: &tauri::AppHandle) {
    let Ok(flag) = preference(&app.state::<Shared>()) else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            if flag.is_file() {
                let _ = call("--check").await;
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
