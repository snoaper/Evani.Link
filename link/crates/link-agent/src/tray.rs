//! The agent starts the tray app at sign-in and restarts it if it closes
//! unexpectedly (BUILD-PLAN 3.2 "Windows autostart"), with the restart guard of
//! M3 check 9: at once, then after 1 s, then no more (the tray restarts the agent
//! the same way). A tray that ends with exit code 0 was quit on purpose.
//!
//! Only when the start-up entry started the agent (`--autostart`) and the tray
//! program sits next to the agent, so tests and developer runs never start one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// The tray program next to the agent, if installed.
pub fn tray_exe(agent: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "evani-link-tray.exe"
    } else {
        "evani-link-tray"
    };
    let p = agent.with_file_name(name);
    p.exists().then_some(p)
}

/// The marker the installer (and later the updater) leaves next to the programs
/// while it replaces them: nobody restarts anybody then (BUILD-PLAN M12a
/// "No reboot on upgrade"). Ignored once it is older than 5 minutes.
pub const UPDATING_MARKER: &str = "updating.lock";

/// True while an install or update of the programs next to `exe` runs.
pub fn updating(exe: &Path) -> bool {
    std::fs::metadata(exe.with_file_name(UPDATING_MARKER))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(300))
}

/// What to do after the tray ended (the same numbers as the tray's own guard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Stop,
    Now,
    After(Duration),
    GiveUp,
}

/// Restart guard: a run of `reset_after` or longer resets the count.
#[derive(Debug, Clone)]
pub struct Guard {
    pub reset_after: Duration,
    deaths: u32,
}

impl Guard {
    pub fn new(reset_after: Duration) -> Self {
        Guard {
            reset_after,
            deaths: 0,
        }
    }

    pub fn ended(&mut self, exit_code: Option<i32>, ran_for: Duration) -> Next {
        if exit_code == Some(0) {
            return Next::Stop;
        }
        if ran_for >= self.reset_after {
            self.deaths = 0;
        }
        self.deaths += 1;
        match self.deaths {
            1 => Next::Now,
            2 => Next::After(Duration::from_secs(1)),
            _ => Next::GiveUp,
        }
    }
}

/// Starts the tray and keeps it running until `stop`.
pub fn keep_tray(tray: PathBuf, config_dir: Option<PathBuf>, stop: CancellationToken) {
    tokio::spawn(async move {
        let t = tray.clone();
        let spawn = move || {
            let mut cmd = tokio::process::Command::new(&t);
            if let Some(d) = &config_dir {
                cmd.arg("--config-dir").arg(d);
            }
            cmd
        };
        let check = tray.clone();
        supervise(
            spawn,
            Guard::new(Duration::from_secs(60)),
            stop,
            move || updating(&check),
            |_| {},
        )
        .await;
    });
}

/// How a supervised program's run ended (for the log and the tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Supervised {
    /// Quit on purpose (exit code 0), closed for an update, or `stop`.
    Stopped,
    /// It couldn't be started at all.
    CannotStart(String),
    /// It crashed again and again: not restarted (the "stopped itself" case).
    GaveUp,
}

/// Starts the program `spawn` builds and restarts it by the guard's numbers
/// (M3 check 9): at once, then after 1 s, then no more; a run of the guard's
/// `reset_after` or longer resets the count. `on_step` sees each decision.
pub async fn supervise(
    mut spawn: impl FnMut() -> tokio::process::Command,
    mut guard: Guard,
    stop: CancellationToken,
    updating: impl Fn() -> bool,
    mut on_step: impl FnMut(Next),
) -> Supervised {
    loop {
        let mut cmd = spawn();
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(false);
        #[cfg(windows)]
        {
            // Never a console window (SAFE: nothing visible starts).
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                warn!("Evani.Link couldn't start its tray app: {e}");
                return Supervised::CannotStart(e.to_string());
            }
        };
        let code = tokio::select! {
            r = child.wait() => r.ok().and_then(|s| s.code()),
            _ = stop.cancelled() => return Supervised::Stopped,
        };
        if updating() {
            info!("The tray app was closed for an update.");
            return Supervised::Stopped;
        }
        let next = guard.ended(code, started.elapsed());
        on_step(next);
        match next {
            Next::Stop => {
                info!("The tray app was closed.");
                return Supervised::Stopped;
            }
            Next::Now => info!("The tray app closed unexpectedly; starting it again."),
            Next::After(d) => {
                info!("The tray app closed unexpectedly again; starting it in {d:?}.");
                tokio::select! {
                    _ = tokio::time::sleep(d) => {}
                    _ = stop.cancelled() => return Supervised::Stopped,
                }
            }
            Next::GiveUp => {
                warn!(
                    "The tray app stopped itself after crashing several times; not starting it again."
                );
                return Supervised::GaveUp;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_restarts_now_then_after_a_second_then_gives_up() {
        let mut g = Guard::new(Duration::from_secs(60));
        let quick = Duration::from_millis(50);
        assert_eq!(g.ended(Some(1), quick), Next::Now);
        assert_eq!(g.ended(None, quick), Next::After(Duration::from_secs(1)));
        assert_eq!(g.ended(Some(3), quick), Next::GiveUp);
    }

    #[test]
    fn a_long_run_resets_and_a_clean_quit_stops() {
        let mut g = Guard::new(Duration::from_millis(200));
        assert_eq!(g.ended(Some(1), Duration::ZERO), Next::Now);
        assert_eq!(
            g.ended(Some(1), Duration::ZERO),
            Next::After(Duration::from_secs(1))
        );
        assert_eq!(g.ended(Some(1), Duration::from_millis(250)), Next::Now);
        assert_eq!(g.ended(Some(0), Duration::ZERO), Next::Stop);
    }

    #[test]
    fn no_tray_next_to_a_program_that_has_none() {
        let here = std::env::temp_dir()
            .join("evani-link-no-tray-here")
            .join("evani-link-agent");
        assert!(tray_exe(&here).is_none());
    }

    /// A stand-in program that ends at once with `code`, or after `secs` seconds.
    fn stand_in(code: i32, secs: u32) -> tokio::process::Command {
        #[cfg(windows)]
        {
            let mut c = tokio::process::Command::new("cmd");
            if secs > 0 {
                c.args([
                    "/C",
                    &format!("ping -n {} 127.0.0.1 >NUL & exit {code}", secs + 1),
                ]);
            } else {
                c.args(["/C", &format!("exit {code}")]);
            }
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = tokio::process::Command::new("sh");
            c.args(["-c", &format!("sleep {secs}; exit {code}")]);
            c
        }
    }

    /// M3 check 9 with a real stand-in process that crashes at once: started, then
    /// restarted at once, then after about 1 s, then not again ("stopped itself").
    #[tokio::test]
    async fn m3_check9_crashing_stand_in_restarted_now_then_after_1s_then_not() {
        let mut starts = Vec::new();
        let mut steps = Vec::new();
        let t0 = Instant::now();
        let out = {
            let starts = &mut starts;
            supervise(
                || {
                    starts.push(t0.elapsed());
                    stand_in(3, 0)
                },
                Guard::new(Duration::from_secs(60)),
                CancellationToken::new(),
                || false,
                |n| steps.push(n),
            )
            .await
        };
        assert_eq!(out, Supervised::GaveUp);
        assert_eq!(starts.len(), 3, "first start and two restarts: {starts:?}");
        assert_eq!(
            steps,
            vec![Next::Now, Next::After(Duration::from_secs(1)), Next::GiveUp]
        );
        let gap = starts[2] - starts[1];
        assert!(
            gap >= Duration::from_secs(1),
            "second restart after {gap:?}"
        );
    }

    /// M3 check 9: a stand-in that runs longer than the reset time (shortened from
    /// 60 s to 500 ms) before crashing is always restarted at once; one that quits
    /// cleanly (code 0) is not restarted.
    #[tokio::test]
    async fn m3_check9_a_long_run_resets_the_count_and_a_clean_quit_stops() {
        let stop = CancellationToken::new();
        let mut steps = Vec::new();
        let mut n = 0;
        let s2 = stop.clone();
        let out = supervise(
            || {
                n += 1;
                if n == 4 {
                    stand_in(0, 0)
                } else {
                    stand_in(5, 1)
                }
            },
            Guard::new(Duration::from_millis(500)),
            stop,
            || false,
            |x| {
                steps.push(x);
                if steps.len() > 6 {
                    s2.cancel();
                }
            },
        )
        .await;
        assert_eq!(out, Supervised::Stopped);
        assert_eq!(steps, vec![Next::Now, Next::Now, Next::Now, Next::Stop]);
    }
}
