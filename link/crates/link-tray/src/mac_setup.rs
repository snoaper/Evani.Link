//! Mac setup runs in the responsible application. Only macOS can grant access.
use core_foundation::{
    base::TCFType,
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::{CFString, CFStringRef},
};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// One child can be waiting in Security.framework long before its API appears.
/// In particular, a cancelled login prompt is not a crash to retry.
#[derive(Default)]
pub(super) enum Launch {
    #[default]
    Idle,
    Accessibility,
    Starting(Child, Arc<AtomicU8>),
    Stopped,
}

impl Launch {
    /// Only a previously enabled listener can need help before the agent
    /// starts. Ordinary opens and fresh installs don't gain a setup gate.
    pub fn initial(dir: &Path) -> Self {
        if installed_at_default(dir) && sharing_enabled(dir) && !trusted() {
            Self::Accessibility
        } else {
            Self::Idle
        }
    }

    pub fn waiting_for_access(&self) -> bool {
        matches!(self, Self::Accessibility)
    }

    /// A check, skip or late focus event cannot clear a child or retry a denial.
    pub fn finish_access_check(&mut self, proceed: bool) {
        if proceed && self.waiting_for_access() {
            *self = Self::Idle;
        }
    }

    pub fn start(cmd: &mut Command) -> std::io::Result<Self> {
        let mut child = cmd
            .env("EVANI_LINK_MAC_SETUP", "1")
            .stdout(Stdio::piped())
            .spawn()?;
        let step = Arc::new(AtomicU8::new(0));
        if let Some(mut out) = child.stdout.take() {
            let progress = step.clone();
            std::thread::spawn(move || {
                // Only K3 (single), K123 (legacy) and 123 (isolated) are
                // valid. Never display arbitrary output from a child process.
                let mut byte = [0];
                let mut last = 0;
                for _ in 0..4 {
                    if out.read_exact(&mut byte).is_err()
                        || !matches!(
                            (last, byte[0]),
                            (0, b'K' | b'1') | (b'K', b'1' | b'3') | (b'1', b'2') | (b'2', b'3')
                        )
                    {
                        break;
                    }
                    last = byte[0];
                    progress.store(last, Ordering::Relaxed);
                    if last == b'3' {
                        break;
                    }
                }
            });
        }
        Ok(Self::Starting(child, step))
    }

    pub fn message(&mut self) -> Option<(&'static str, &'static str)> {
        if self.waiting_for_access() {
            return Some((
                "mac_setup_access",
                "Check Accessibility before opening your saved connections.",
            ));
        }
        if let Self::Starting(child, step) = self {
            match child.try_wait() {
                Ok(None) => {
                    return Some(match step.load(Ordering::Relaxed) {
                        b'K' => ("mac_single", "Opening this Mac’s saved connections…"),
                        b'1' => ("mac_identity", "Reading this Mac’s identity from Keychain…"),
                        b'2' => (
                            "mac_pairings",
                            "Checking the saved list of paired computers…",
                        ),
                        b'3' => ("mac_connecting", "Starting your local connection…"),
                        _ => ("mac_starting", "Starting Evani.Link on this Mac…"),
                    });
                }
                // Another agent owns the settings folder. Let the usual guard
                // find it. Never start multiple copies while a child is alive.
                Ok(Some(exit)) if exit.code() == Some(3) => *self = Self::Idle,
                _ => *self = Self::Stopped,
            }
        }
        matches!(self, Self::Stopped).then_some((
            "mac_start_stopped",
            "The agent stopped before setup finished. Check Keychain access and try again.",
        ))
    }

    pub fn connected(&mut self) {
        if let Self::Starting(mut child, _) = std::mem::take(self) {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    pub fn retry(&mut self) {
        if matches!(self, Self::Stopped) {
            *self = Self::Idle;
        }
    }
}

pub fn trusted() -> bool {
    // SAFETY: this is a read-only system query with no arguments.
    unsafe { AXIsProcessTrusted() }
}

const BUNDLE: &str = "app.evani.link";
const TRAY: &str = "/Applications/Evani.Link.app/Contents/MacOS/evani-link-tray";
pub const CHECK: &str = "--check-mac-accessibility";
pub const MISSING: i32 = 42;

pub fn installed_at_default(dir: &Path) -> bool {
    std::env::current_exe().ok().as_deref() == Some(Path::new(TRAY))
        && link_api::default_settings_dir().as_deref() == Some(dir)
}

/// Read only the saved switch, without loading keys, pairings or the agent.
pub fn sharing_enabled(dir: &Path) -> bool {
    #[derive(serde::Deserialize)]
    struct Switch {
        enabled: bool,
    }
    std::fs::read(dir.join("shared-input.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Switch>(&bytes).ok())
        .is_some_and(|s| s.enabled)
}

/// A process running since before approval can have an outdated AX result.
/// Only an explicit check (including a return from Settings) or repair needs
/// a fresh process. It exits before starting Tauri or touching Keychain.
pub fn fresh_trust() -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let status = Command::new(exe)
        .arg(CHECK)
        .status()
        .map_err(|e| e.to_string())?;
    match status.code() {
        Some(0) => Ok(true),
        Some(MISSING) => Ok(false),
        _ => Err("The Accessibility check did not finish. Please check again.".into()),
    }
}

fn repair_eligible(
    path: &std::path::Path,
    trusted: bool,
    enabled: bool,
    agent: Option<bool>,
) -> bool {
    path == std::path::Path::new(TRAY) && !trusted && enabled && agent == Some(false)
}

/// Called only by the explicit repair button. Never accept a service name,
/// bundle identifier, path or command from the webview.
pub fn repair(enabled: bool, agent: Option<bool>) -> Result<(), String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?;
    if !repair_eligible(&path, trusted(), enabled, agent) || fresh_trust()? {
        return Err("Repair requires the copy in Applications, sharing on and Accessibility still missing. Check the current status.".into());
    }
    let status = Command::new("/usr/bin/tccutil")
        .args(["reset", "Accessibility", BUNDLE])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("macOS couldn't clear Evani.Link’s old Accessibility entry. No other permissions were requested.".into());
    }
    Ok(())
}

pub fn request_access() {
    // Register the current signature with macOS. This is asynchronous.
    // Success is reported only from the agent's real listener state.
    // SAFETY: this immutable CFString belongs to ApplicationServices.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options =
        CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    // SAFETY: the dictionary and its entries are live through this call.
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_reads_only_an_explicit_true_switch() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shared-input.json");
        assert!(!sharing_enabled(dir.path()));
        for text in [r#"{"enabled":false}"#, r#"{"enabled":"yes"}"#, "{}", "{"] {
            std::fs::write(&file, text).unwrap();
            assert!(!sharing_enabled(dir.path()));
        }
        std::fs::write(&file, r#"{"enabled":true,"peers":[]}"#).unwrap();
        assert!(sharing_enabled(dir.path()));
        // A test directory can never initiate a repair.
        assert!(!Launch::initial(dir.path()).waiting_for_access());
    }

    #[test]
    fn an_access_check_never_retries_a_stopped_agent() {
        let mut launch = Launch::Accessibility;
        launch.retry();
        launch.finish_access_check(false);
        assert_eq!(launch.message().unwrap().0, "mac_setup_access");
        launch.finish_access_check(true);
        assert!(launch.message().is_none());
        launch = Launch::Stopped;
        launch.finish_access_check(true);
        assert_eq!(launch.message().unwrap().0, "mac_start_stopped");
    }

    #[test]
    fn startup_reports_each_item_and_keeps_the_same_child() {
        use std::io::Write;
        use std::time::{Duration, Instant};
        let mut launch = Launch::start(Command::new("/bin/cat").stdin(Stdio::piped())).unwrap();
        let Launch::Starting(child, _) = &mut launch else {
            unreachable!()
        };
        let mut input = child.stdin.take().unwrap();
        assert_eq!(launch.message().unwrap().0, "mac_starting");
        for (byte, code) in [
            (b'K', "mac_single"),
            (b'1', "mac_identity"),
            (b'2', "mac_pairings"),
            (b'3', "mac_connecting"),
        ] {
            input.write_all(&[byte]).unwrap();
            let end = Instant::now() + Duration::from_secs(3);
            while launch.message().unwrap().0 != code {
                assert!(Instant::now() < end, "{code}");
                std::thread::sleep(Duration::from_millis(5));
            }
            launch.retry();
            assert_eq!(launch.message().unwrap().0, code);
        }
        drop(input);
        launch.connected();
        assert!(launch.message().is_none());
    }

    #[test]
    fn only_a_missing_grant_for_the_installed_app_can_be_repaired() {
        let path = std::path::Path::new(TRAY);
        assert!(repair_eligible(path, false, true, Some(false)));
        assert!(!repair_eligible(path, true, true, Some(false)));
        assert!(!repair_eligible(path, false, true, Some(true)));
        assert!(!repair_eligible(path, false, true, None));
        assert!(!repair_eligible(path, false, false, Some(false)));
        assert!(!repair_eligible(
            std::path::Path::new("/tmp/evani-link-tray"),
            false,
            true,
            Some(false)
        ));
        assert_eq!(
            BUNDLE,
            include_str!("../../../installer/macos/bundle-id.txt").trim()
        );
    }

    #[test]
    fn startup_waits_for_an_explicit_retry_after_an_early_exit() {
        let mut child = Command::new("/usr/bin/false").spawn().unwrap();
        child.wait().unwrap();
        let mut launch = Launch::Starting(child, Default::default());
        assert_eq!(launch.message().unwrap().0, "mac_start_stopped");
        assert_eq!(launch.message().unwrap().0, "mac_start_stopped");
        launch.retry();
        assert!(launch.message().is_none());
    }
}
