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
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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
    Starting(Child, Arc<AtomicU8>),
    Stopped,
}

impl Launch {
    // Accessibility affects only physical input. Never gate the agent, its
    // Keychain startup or Home on a decision about keyboard and mouse.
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

/// One completed reset per running copy. A second window, a double click
/// or a late focus notification must never erase a subsequent approval.
#[derive(Default)]
pub(super) struct Repair(AtomicBool);

impl Repair {
    fn perform(
        &self,
        eligible: bool,
        probe: impl FnOnce() -> Result<bool, String>,
        reset: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if !eligible {
            return Err(
                "Repair requires the installed copy, sharing on and access still missing.".into(),
            );
        }
        if self.0.swap(true, Ordering::SeqCst) {
            return Err("Repair already started. Turn on Evani.Link in Accessibility.".into());
        }
        // Check the installed executable once more, as close as possible
        // to the reset. A failed or inconclusive check never clears access.
        let result = match probe() {
            Ok(false) => reset(),
            Ok(true) => {
                Err("macOS already allows this copy. Wait for the listener to start.".into())
            }
            Err(e) => Err(e),
        };
        if result.is_err() {
            self.0.store(false, Ordering::SeqCst);
        }
        result
    }

    /// The caller also checks the running agent, window and settings folder.
    /// No executable, identifier or service is supplied by the webview.
    pub fn run(&self, enabled: bool, agent: Option<bool>) -> Result<(), String> {
        let path = std::env::current_exe().map_err(|e| e.to_string())?;
        self.perform(repair_eligible(&path, trusted(), enabled, agent), fresh_trust, || {
            let status = Command::new("/usr/bin/tccutil")
                .args(["reset", "Accessibility", BUNDLE])
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("macOS could not clear the old Evani.Link entry. In Accessibility, remove only Evani.Link and add it from Applications.".into());
            }
            Ok(())
        })
    }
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
    fn accessibility_never_intercepts_keychain_startup() {
        let mut launch = Launch::default();
        assert!(launch.message().is_none());
        let repair = Repair::default();
        let mut launch = Launch::Stopped;
        assert!(repair.perform(false, || panic!(), || panic!()).is_err());
        assert_eq!(launch.message().unwrap().0, "mac_start_stopped");
    }

    #[test]
    fn never_reset_a_late_approval_or_an_unknown_state() {
        let repair = Repair::default();
        assert!(repair.perform(true, || Ok(true), || panic!()).is_err());
        assert!(
            repair
                .perform(true, || Err("unknown".into()), || panic!())
                .is_err()
        );
        assert!(
            repair
                .perform(true, || Ok(false), || Err("denied".into()))
                .is_err()
        );
        assert!(repair.perform(true, || Ok(false), || Ok(())).is_ok());
        assert!(repair.perform(true, || panic!(), || panic!()).is_err());
    }

    #[test]
    fn overlapping_repairs_cannot_clear_a_new_approval() {
        let repair = Repair::default();
        assert!(
            repair
                .perform(
                    true,
                    || Ok(false),
                    || {
                        assert!(repair.perform(true, || panic!(), || panic!()).is_err());
                        Ok(())
                    }
                )
                .is_ok()
        );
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
