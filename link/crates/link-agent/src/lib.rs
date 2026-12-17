//! Evani.Link background agent, `evani-link-agent` (BUILD-PLAN M3, section 3.1).
//!
//! One per-user process that starts at sign-in (BUILD-PLAN 3.2 "Agent model"; SPEC
//! 9.1 and 9.2). This crate is its operating-system side:
//!
//! | Module | What it does | Plan |
//! |---|---|---|
//! | [`paths`] | settings, journals, jobs, cache, run and logs folders | M3, 3.2 "Data folder" |
//! | [`single_instance`] | one agent per settings folder | M3 check 2 |
//! | [`autostart`] | the Run entry (Windows) and the LaunchAgent (macOS); `install`, `uninstall`, `status` | M3 check 1, 3.2 |
//! | [`stop`], [`heartbeat`] | stop a running agent and see that it runs, before the local API exists | M3 "Until M4 lands" |
//! | [`logs`] | daily log files with a size cap, secret masking, and the SPEC 7.4 record | M3 check 4, SPEC 7.4 |
//! | [`settings`] | "Open to jobs" and its conditions | M3 check 5, SPEC 4.1 |
//! | [`os_events`] | sleep, wake, display, network and session-end notices | M3 check 3, SPEC 8.1 |
//! | [`keep_awake`] | keeps the computer awake while a job runs | SPEC 8.1 "Staying awake" |
//! | [`elevation`] | refuses jobs when started as administrator or root | M3 check 6 |
//! | [`product`] | the link sessions, pairing, transfers, job engines and the local API, plugged in as [`product::ProductHooks`] | M2, M4 to M7 |
//! | [`modules`] | one folder per feature (input, files, screen, camera-mic, clipboard, jobs, project-sync), each run by `link-modules` as one fault-contained instance per transport | 20 Nov 2026 |
//! | [`agent`] | start-up order, the event loop, clean shutdown, and the [`AgentHooks`] the lead plugs link-core and the API into | M3 |
//!
//! `main.rs` only parses the command line ([`args`]) and calls [`agent::run`].

pub mod agent;
pub mod args;
pub mod autostart;
pub mod elevation;
pub mod heartbeat;
pub mod keep_awake;
pub mod logs;
pub mod modules;
pub mod os_events;
pub mod paths;
pub mod process;
pub mod product;
pub mod settings;
pub mod single_instance;
pub mod stop;
pub mod tray;
pub mod wake;

#[cfg(target_os = "macos")]
mod sys_macos;
#[cfg(test)]
pub(crate) mod testutil;

pub use agent::{
    Agent, AgentExit, AgentHooks, AgentOptions, NoHooks, ShutdownReason, run, run_async,
};
pub use os_events::OsEvent;
pub use paths::AgentDirs;

/// This build's version, the workspace version (BUILD-PLAN 3.2 "Version").
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// File name of the agent program, as the CLI and the installers look for it.
#[cfg(windows)]
pub const AGENT_EXE_NAME: &str = "evani-link-agent.exe";
/// File name of the agent program, as the CLI and the installers look for it.
#[cfg(not(windows))]
pub const AGENT_EXE_NAME: &str = "evani-link-agent";

/// The agent is a Windows GUI-subsystem program (no console window). With
/// `--foreground`, `--help` or `--version` it attaches to the console it was started
/// from, if any, so its output shows there. Does nothing elsewhere, or when standard
/// error already goes somewhere (a pipe or a file).
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
        };
        // SAFETY: plain Win32 calls; failure only means there is no console to use.
        unsafe {
            let has_stderr =
                GetStdHandle(STD_ERROR_HANDLE).is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
            if !has_stderr {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}
