//! Where the API lives for one settings folder, and how a client decides the
//! program answering there really is this user's agent (BUILD-PLAN M4).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ClientError;
use crate::sys;

/// Name of the settings folder inside the per-user folder (as `link-trust`).
pub const APP_DIR: &str = "Evani.Link";
/// Overrides the settings folder (as `link-trust`'s `config_dir`; the tests use it).
pub const CONFIG_DIR_ENV: &str = "EVANI_LINK_CONFIG_DIR";
/// The agent's program name, without `.exe` (BUILD-PLAN M3).
pub const AGENT_PROGRAM: &str = "evani-link-agent";
/// File in the settings folder describing the running API, for Evani.App (Node)
/// and other clients that can't compute the pipe name themselves.
pub const ENDPOINT_FILE: &str = "api-endpoint.json";

/// The per-user settings folder: `%LOCALAPPDATA%\Evani.Link` on Windows,
/// `~/Library/Application Support/Evani.Link` on macOS. The same folder
/// `link_trust::config_dir(None)` uses.
pub fn default_settings_dir() -> Option<PathBuf> {
    dirs::config_local_dir().map(|d| d.join(APP_DIR))
}

/// `explicit` if given, else `$EVANI_LINK_CONFIG_DIR`, else the per-user folder.
pub fn settings_dir(explicit: Option<&Path>) -> Result<PathBuf, ClientError> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os(CONFIG_DIR_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    default_settings_dir().ok_or_else(|| ClientError::Settings {
        detail: "this user has no local settings folder".into(),
    })
}

/// The API's address for one settings folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    settings_dir: PathBuf,
    address: String,
}

impl Endpoint {
    /// Windows: `\\.\pipe\evani-link-<16 hex>` (see `sys::windows`).
    /// macOS: `<settings folder>/run/api.sock`.
    pub fn for_settings_dir(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let settings_dir = dir.into();
        #[cfg(windows)]
        let address = sys::pipe_name(&settings_dir)?;
        #[cfg(unix)]
        let address = sys::socket_path(&settings_dir)
            .to_string_lossy()
            .into_owned();
        Ok(Endpoint {
            settings_dir,
            address,
        })
    }

    pub fn settings_dir(&self) -> &Path {
        &self.settings_dir
    }

    /// The pipe name (Windows) or socket path (macOS). Node: `socketPath`.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// `<settings folder>/api-token`.
    pub fn token_path(&self) -> PathBuf {
        self.settings_dir.join(crate::token::TOKEN_FILE)
    }

    /// `<settings folder>/api-endpoint.json`.
    pub fn info_path(&self) -> PathBuf {
        self.settings_dir.join(ENDPOINT_FILE)
    }
}

/// `api-endpoint.json`: written by the server when it starts (user-only, like
/// the token), removed when it stops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointInfo {
    pub api_version: u32,
    pub agent_version: String,
    /// The pipe name or socket path.
    pub address: String,
    /// The agent's process ID (a Node client can compare it with its own checks).
    pub pid: u32,
    pub token_file: String,
}

/// Which program a client accepts at the other end of the pipe or socket.
///
/// Rule (BUILD-PLAN M4, "a squatter cannot pose as it"): before sending a
/// single byte, the client finds the server's process (`GetNamedPipeServerProcessId`
/// on Windows, the socket's peer on macOS) and requires both of:
/// 1. it runs as **this user** (same SID on Windows, same user ID by
///    `getpeereid` on macOS), and
/// 2. it is the expected program: by default the agent, i.e. a program file
///    named `evani-link-agent` (`.exe` on Windows); or exactly the process or
///    program file the caller names.
///
/// Anything else gives [`ClientError::NotOurAgent`] and nothing is sent, not
/// even the token.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ExpectedServer {
    /// The agent program `evani-link-agent(.exe)`, run by this user.
    #[default]
    Agent,
    /// Exactly this process ID, run by this user (tests; a parent that started
    /// the agent itself).
    Process(u32),
    /// Exactly this program file, run by this user.
    Program(PathBuf),
}

fn same_file_name(path: &Path, want: &str) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if cfg!(windows) {
        name.eq_ignore_ascii_case(&format!("{want}.exe"))
    } else {
        name == want
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (a, b) = (canon(a), canon(b));
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

impl ExpectedServer {
    /// Checks rule 2 for the server process `pid` (rule 1 is checked by the
    /// platform code before this).
    pub(crate) fn check_process(&self, pid: Option<u32>) -> Result<(), ClientError> {
        let refuse = |detail: String| Err(ClientError::NotOurAgent { detail });
        let Some(pid) = pid else {
            return refuse("the system doesn't say which program it is".into());
        };
        match self {
            ExpectedServer::Process(want) if *want == pid => Ok(()),
            ExpectedServer::Process(want) => {
                refuse(format!("process {pid} answered, not process {want}"))
            }
            ExpectedServer::Agent => match sys::process_image(pid) {
                Ok(img) if same_file_name(&img, AGENT_PROGRAM) => Ok(()),
                Ok(img) => refuse(format!("the program answering is {}", img.display())),
                Err(e) => refuse(format!("can't tell which program process {pid} is: {e}")),
            },
            ExpectedServer::Program(want) => match sys::process_image(pid) {
                Ok(img) if same_path(&img, want) => Ok(()),
                Ok(img) => refuse(format!("the program answering is {}", img.display())),
                Err(e) => refuse(format!("can't tell which program process {pid} is: {e}")),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_name_rule() {
        if cfg!(windows) {
            assert!(same_file_name(
                Path::new(r"C:\Program Files\Evani.Link\Evani-Link-Agent.exe"),
                AGENT_PROGRAM
            ));
            assert!(!same_file_name(
                Path::new(r"C:\x\evani-link-agent.exe.bak"),
                AGENT_PROGRAM
            ));
        } else {
            assert!(same_file_name(
                Path::new("/Applications/x/evani-link-agent"),
                AGENT_PROGRAM
            ));
        }
        assert!(!same_file_name(Path::new("powershell.exe"), AGENT_PROGRAM));
    }

    #[test]
    fn this_process_is_not_the_agent() {
        let me = std::process::id();
        assert!(ExpectedServer::Process(me).check_process(Some(me)).is_ok());
        assert!(
            ExpectedServer::Process(me + 1)
                .check_process(Some(me))
                .is_err()
        );
        assert!(ExpectedServer::Agent.check_process(Some(me)).is_err());
        assert!(ExpectedServer::Agent.check_process(None).is_err());
        let exe = std::env::current_exe().unwrap();
        assert!(ExpectedServer::Program(exe).check_process(Some(me)).is_ok());
    }

    #[test]
    fn endpoint_lives_in_the_settings_folder() {
        let e = Endpoint::for_settings_dir("some/folder").unwrap();
        assert!(e.token_path().ends_with("api-token"));
        if cfg!(windows) {
            assert!(e.address().starts_with(r"\\.\pipe\evani-link-"));
        } else {
            assert!(e.address().ends_with("run/api.sock"));
        }
    }
}
