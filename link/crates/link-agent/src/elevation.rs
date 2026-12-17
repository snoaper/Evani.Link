//! Refusing jobs when the agent runs with administrator rights (BUILD-PLAN M3
//! "Refuses to run jobs if its own process is elevated", check 6; SPEC 9.1, 9.2:
//! jobs never get administrator rights).
//!
//! The agent still links, pairs and sends jobs; it only refuses to *run* them. The
//! decision is a pure function, [`jobs_allowed`], so it is tested with an injected
//! state; [`current`] reads the real one (Windows `TokenElevation`, macOS and other
//! Unix systems `geteuid() == 0`).
//!
//! How the owner checks it for real (this shared PC can't be elevated by a test):
//! on Windows, right-click a terminal, "Run as administrator", start
//! `evani-link-agent --foreground --config-dir <a test folder>`: the log shows the
//! refusal sentence at start-up and `GET /v1/status` (M4) reports it. On a Mac,
//! `sudo evani-link-agent --foreground --config-dir /tmp/el` shows the same.

use link_proto::DeclineReason;

/// What the agent says when it is elevated.
pub const ELEVATED_REFUSAL: &str =
    "Evani.Link won't run jobs while it runs as administrator. Start it normally.";
/// What it says when it can't tell.
pub const UNKNOWN_REFUSAL: &str = "Evani.Link couldn't check whether it runs as administrator, so it won't run jobs. Start it normally.";

/// The process's rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevation {
    /// Normal user rights.
    Normal,
    /// Administrator (Windows, elevated token) or root (macOS).
    Elevated,
    /// The system wouldn't say. Treated as elevated: jobs are refused.
    Unknown,
}

/// Why jobs are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JobsRefused {
    #[error("{ELEVATED_REFUSAL}")]
    Elevated,
    #[error("{UNKNOWN_REFUSAL}")]
    Unknown,
}

impl JobsRefused {
    /// The SPEC 4.4 reason sent to the requester when an offer arrives.
    pub fn decline_reason(&self) -> DeclineReason {
        DeclineReason::Policy
    }
}

/// May this process run jobs for peers? Only with normal rights.
pub fn jobs_allowed(state: Elevation) -> Result<(), JobsRefused> {
    match state {
        Elevation::Normal => Ok(()),
        Elevation::Elevated => Err(JobsRefused::Elevated),
        Elevation::Unknown => Err(JobsRefused::Unknown),
    }
}

/// This process's rights.
pub fn current() -> Elevation {
    imp::current()
}

#[cfg(windows)]
mod imp {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use super::Elevation;

    pub(super) fn current() -> Elevation {
        let mut token = HANDLE::default();
        // SAFETY: the pseudo-handle of this process; the token is closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return Elevation::Unknown;
        }
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        // SAFETY: `info` is a TOKEN_ELEVATION of the size passed.
        let r = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut info).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        // SAFETY: closes the token opened above.
        unsafe {
            let _ = CloseHandle(token);
        }
        match r {
            Ok(()) if info.TokenIsElevated != 0 => Elevation::Elevated,
            Ok(()) => Elevation::Normal,
            Err(_) => Elevation::Unknown,
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::Elevation;

    pub(super) fn current() -> Elevation {
        // SAFETY: geteuid has no failure mode.
        if unsafe { libc::geteuid() } == 0 {
            Elevation::Elevated
        } else {
            Elevation::Normal
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::Elevation;

    pub(super) fn current() -> Elevation {
        Elevation::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BUILD-PLAN M3 check 6 with an injected state: elevated (or unknown) refuses
    /// jobs with the plain sentence; normal rights allow them.
    #[test]
    fn check6_elevated_agent_refuses_jobs_and_says_why() {
        assert_eq!(jobs_allowed(Elevation::Normal), Ok(()));
        let e = jobs_allowed(Elevation::Elevated).unwrap_err();
        assert_eq!(
            e.to_string(),
            "Evani.Link won't run jobs while it runs as administrator. Start it normally."
        );
        assert_eq!(e.decline_reason(), DeclineReason::Policy);
        let u = jobs_allowed(Elevation::Unknown).unwrap_err();
        assert!(u.to_string().ends_with("Start it normally."));
    }

    /// The real reading works on this computer (the tests never run elevated here).
    #[test]
    fn current_rights_can_be_read() {
        assert_ne!(current(), Elevation::Unknown);
    }
}
