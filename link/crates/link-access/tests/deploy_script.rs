//! BUILD-PLAN M11a check 5: `link/hints/deploy.sh --dry-run` prints every step and
//! changes nothing, and both scripts pass shellcheck.
//!
//! Needs bash (Git for Windows' bash on Windows). shellcheck is taken from PATH or
//! from the project's tools folder (`python -m pip install --target
//! .evani/tmp/tools/shellcheck shellcheck-py`); without it that test prints SKIPPED.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn hints() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../hints")
}

fn bash() -> Option<PathBuf> {
    if cfg!(windows) {
        // Not plain "bash": on Windows that can be WSL's launcher.
        [
            "C:/Program Files/Git/bin/bash.exe",
            "C:/Program Files/Git/usr/bin/bash.exe",
        ]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
    } else {
        Some(PathBuf::from("bash"))
    }
}

fn dry_run(args: &[&str]) -> Option<(i32, String)> {
    let bash = bash()?;
    let out = Command::new(bash)
        .arg("deploy.sh")
        .args(args)
        .current_dir(hints())
        .output()
        .expect("run bash");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Some((out.status.code().unwrap_or(-1), text))
}

#[test]
fn deploy_dry_run_prints_every_step_and_changes_nothing() {
    let Some((code, text)) = dry_run(&[
        "--dry-run",
        "--hostname",
        "hints.example.com",
        "--contact",
        "ops@example.com",
    ]) else {
        println!("SKIPPED: no bash on this computer");
        return;
    };
    assert_eq!(code, 0, "{text}");
    for step in [
        "Check this machine",
        "Work out the settings",
        "Install Docker, the firewall tools and curl",
        "Open the firewall: TCP 80 and 443, UDP 7842; keep SSH open",
        "Limit new connections per address",
        "Write the configuration to /etc/evani-link-hints",
        "Build or find the images",
        "Keep the services' logs in memory for one hour only",
        "Install the health check",
        "Write the systemd services",
        "Start or restart the services",
        "Check the server",
        "Done",
    ] {
        assert!(
            text.contains(step),
            "step \"{step}\" missing from the dry run:\n{text}"
        );
    }
    // Every action is announced as "would", none is carried out.
    for line in text.lines() {
        let l = line.trim_start();
        assert!(!l.starts_with("run:"), "a dry run ran something: {line}");
        assert!(
            !l.starts_with("wrote:"),
            "a dry run wrote something: {line}"
        );
    }
    assert!(text.contains("would run: ufw allow 7842/udp"), "{text}");
    assert!(text.contains("would run: ufw allow 443/tcp"), "{text}");
    assert!(text.contains("would run: ufw allow 80/tcp"), "{text}");
    assert!(
        text.contains("would write: /etc/evani-link-hints/relay.toml"),
        "{text}"
    );
    assert!(
        text.contains("Dry run finished: nothing was changed."),
        "{text}"
    );
    // The secret token is never printed.
    assert!(!text.contains("EVANI_LINK_ACCESS_TOKEN="), "{text}");
}

#[test]
fn deploy_refuses_mistakes_in_one_sentence() {
    let Some((code, text)) = dry_run(&["--dry-run", "--mode", "everyone"]) else {
        println!("SKIPPED: no bash on this computer");
        return;
    };
    assert_eq!(code, 1);
    assert!(
        text.contains("--mode everyone lets every computer in; it needs --test-mode"),
        "{text}"
    );

    let (code, text) = dry_run(&["--bogus"]).expect("bash");
    assert_eq!(code, 1);
    assert!(text.contains("Unknown option --bogus."), "{text}");

    let (code, text) = dry_run(&["--dry-run", "--hostname", "not a host"]).expect("bash");
    assert_eq!(code, 1);
    assert!(
        text.contains("is not a DNS name like hints.example.com."),
        "{text}"
    );
}

fn shellcheck() -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        "shellcheck.exe"
    } else {
        "shellcheck"
    };
    let local = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.evani/tmp/tools/shellcheck/bin")
        .join(exe);
    if local.exists() {
        return Some(local);
    }
    Command::new(exe)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| PathBuf::from(exe))
}

#[test]
fn deploy_and_health_scripts_pass_shellcheck() {
    let Some(sc) = shellcheck() else {
        println!("SKIPPED: shellcheck is not installed");
        return;
    };
    let out = Command::new(&sc)
        .args(["--severity=style", "deploy.sh", "health.sh"])
        .current_dir(hints())
        .output()
        .expect("run shellcheck");
    assert!(
        out.status.success(),
        "shellcheck {}:\n{}",
        Path::new(&sc).display(),
        String::from_utf8_lossy(&out.stdout)
    );
}
