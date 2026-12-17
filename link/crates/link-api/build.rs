//! Records which build this is: the short git commit and the build date and time (UTC).
//!
//! Every Evani.Link program shows them next to the version (About tab, `evani-link
//! status`), so two builds can never look the same. `EVANI_BUILD_DATE` and
//! `EVANI_BUILD_COMMIT` can be set by the installer script to pin them.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `YYYY-MM-DD HH:MM UTC` from seconds since 1970 (no date crate needed).
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3_600,
        (rem % 3_600) / 60
    )
}

fn main() {
    println!("cargo:rerun-if-env-changed=EVANI_BUILD_DATE");
    println!("cargo:rerun-if-env-changed=EVANI_BUILD_COMMIT");
    // Re-run when the checked-out commit changes (also inside a git worktree).
    for p in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", p]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    let pinned = std::env::var("EVANI_BUILD_COMMIT")
        .ok()
        .filter(|s| !s.is_empty());
    let mut commit = pinned
        .clone()
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    if pinned.is_none()
        && git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty())
    {
        commit.push_str("+changes");
    }
    let date = std::env::var("EVANI_BUILD_DATE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            utc_stamp(secs)
        });
    println!("cargo:rustc-env=EVANI_BUILD_COMMIT_SHORT={commit}");
    println!("cargo:rustc-env=EVANI_BUILD_DATE_UTC={date}");
}
