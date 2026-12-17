//! Mac setup runs in the responsible application. Only macOS can grant access.
use core_foundation::{
    base::TCFType,
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::{CFString, CFStringRef},
};
use std::process::{Child, Command};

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
    Starting(Child),
    Stopped,
}

impl Launch {
    pub fn message(&mut self) -> Option<(&'static str, &'static str)> {
        if let Self::Starting(child) = self {
            match child.try_wait() {
                Ok(None) => return Some(("mac_starting", "Starting Evani.Link on this Mac…")),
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
        if let Self::Starting(mut child) = std::mem::take(self) {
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

fn trusted() -> bool {
    // SAFETY: this is a read-only system query with no arguments.
    unsafe { AXIsProcessTrusted() }
}

const BUNDLE: &str = "app.evani.link";
const TRAY: &str = "/Applications/Evani.Link.app/Contents/MacOS/evani-link-tray";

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
    if !repair_eligible(&path, trusted(), enabled, agent) {
        return Err("Repair requires the copy in Applications, sharing on and Accessibility still missing. Check the current status.".into());
    }
    let status = Command::new("/usr/bin/tccutil")
        .args(["reset", "Accessibility", BUNDLE])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("macOS couldn't clear Evani.Link’s old Accessibility entry. No other permissions were requested.".into());
    }
    // Register the current signature with macOS again. This is asynchronous.
    // Success is reported only from the agent's real listener state.
    // SAFETY: this immutable CFString belongs to ApplicationServices.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options =
        CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    // SAFETY: the dictionary and its entries are live through this call.
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut launch = Launch::Starting(child);
        assert_eq!(launch.message().unwrap().0, "mac_start_stopped");
        assert_eq!(launch.message().unwrap().0, "mac_start_stopped");
        launch.retry();
        assert!(launch.message().is_none());
    }
}
