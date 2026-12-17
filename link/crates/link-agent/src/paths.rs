//! Where the agent keeps its files (BUILD-PLAN M3 "Data folders", 3.2 "Data folder";
//! SPEC 7.3 "Data at rest").
//!
//! The settings folder follows the spike's rule (`spike/connection-test/src/trust.rs`):
//! `Evani.Link` inside the per-user *local* settings folder, so a roaming profile
//! never copies the device key to a second computer. `--config-dir` or
//! `$EVANI_LINK_CONFIG_DIR` point it somewhere else.
//!
//! | Folder | Windows | macOS |
//! |---|---|---|
//! | settings | `%LOCALAPPDATA%\Evani.Link` | `~/Library/Application Support/Evani.Link` |
//! | journals, jobs, run | inside the settings folder | inside the settings folder |
//! | cache | `%LOCALAPPDATA%\Evani.Link\cache` | `~/Library/Caches/Evani.Link` |
//! | logs | `%LOCALAPPDATA%\Evani.Link\logs` | `~/Library/Logs/Evani.Link` |
//!
//! With `--config-dir` (or the environment variable) every folder goes inside the
//! given one, so tests and a second agent never touch the real folders.

use std::{
    io,
    path::{Path, PathBuf},
};

/// Name of the app's folder inside the per-user folders.
pub const APP_DIR: &str = "Evani.Link";
/// Overrides the settings folder (the spike's variable, kept for tests and tools).
pub const CONFIG_DIR_ENV: &str = "EVANI_LINK_CONFIG_DIR";
/// A small file the agent writes into every folder it owns. `uninstall --purge`
/// only deletes folders that hold it, so a mistyped `--config-dir` can never make it
/// delete someone's own folder.
pub const MARKER_FILE: &str = ".evani-link-folder";
/// The heartbeat file, inside `run` (BUILD-PLAN M3 "Until M4 lands").
pub const HEARTBEAT_FILE: &str = "agent-heartbeat.json";
/// The lock file used for one-agent-only on macOS and other Unix systems.
pub const LOCK_FILE: &str = "agent.lock";

/// Errors finding or making the folders. Each reads as a plain sentence.
#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error(
        "Evani.Link can't find this user's settings folder. Start it with --config-dir and a folder."
    )]
    NoUserFolder,
    #[error("Evani.Link can't create the folder {path}: {source}")]
    Create { path: PathBuf, source: io::Error },
}

/// Every folder the agent uses. Made by [`AgentDirs::resolve`], created on disk by
/// [`AgentDirs::create_all`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDirs {
    /// Settings, device key, paired list, API token (owned by other crates too).
    pub settings: PathBuf,
    /// Job journals (SPEC 5.7), written by link-jobs and link-transfer.
    pub journals: PathBuf,
    /// One folder per job (SPEC 7.3).
    pub jobs: PathBuf,
    /// The transfer cache (SPEC 6.4).
    pub cache: PathBuf,
    /// Run-time files: heartbeat, lock file, the macOS API socket (M4).
    pub run: PathBuf,
    /// Log files and the SPEC 7.4 record.
    pub logs: PathBuf,
    /// True when the folders came from `--config-dir` or the environment variable.
    pub custom: bool,
}

impl AgentDirs {
    /// The folders to use: `explicit` (from `--config-dir`), else
    /// `$EVANI_LINK_CONFIG_DIR`, else this user's own folders.
    pub fn resolve(explicit: Option<&Path>) -> Result<Self, PathsError> {
        if let Some(p) = explicit {
            return Ok(Self::under(p));
        }
        if let Some(p) = std::env::var_os(CONFIG_DIR_ENV).filter(|v| !v.is_empty()) {
            return Ok(Self::under(Path::new(&p)));
        }
        Self::for_user()
    }

    /// Every folder inside `root` (used for `--config-dir` and in tests). A relative
    /// `root` is made absolute against the current folder.
    pub fn under(root: &Path) -> Self {
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        AgentDirs {
            journals: root.join("journals"),
            jobs: root.join("jobs"),
            cache: root.join("cache"),
            run: root.join("run"),
            logs: root.join("logs"),
            settings: root,
            custom: true,
        }
    }

    /// This user's own folders (the table in the module documentation).
    pub fn for_user() -> Result<Self, PathsError> {
        let settings = dirs::config_local_dir()
            .ok_or(PathsError::NoUserFolder)?
            .join(APP_DIR);
        let mut d = Self::under(&settings);
        d.custom = false;
        #[cfg(target_os = "macos")]
        {
            let home = dirs::home_dir().ok_or(PathsError::NoUserFolder)?;
            d.logs = home.join("Library").join("Logs").join(APP_DIR);
            d.cache = dirs::cache_dir()
                .unwrap_or_else(|| home.join("Library").join("Caches"))
                .join(APP_DIR);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(c) = dirs::cache_dir() {
                d.cache = c.join(APP_DIR);
            }
        }
        Ok(d)
    }

    /// Creates every folder and its marker file. On macOS and other Unix systems the
    /// settings and run folders are made readable by this user only (BUILD-PLAN M4
    /// asks for mode 0700 on the folder that holds the API socket).
    pub fn create_all(&self) -> Result<(), PathsError> {
        for dir in [
            &self.settings,
            &self.journals,
            &self.jobs,
            &self.cache,
            &self.run,
            &self.logs,
        ] {
            std::fs::create_dir_all(dir).map_err(|source| PathsError::Create {
                path: dir.clone(),
                source,
            })?;
        }
        for root in self.roots() {
            let marker = root.join(MARKER_FILE);
            if !marker.exists() {
                let text = "This folder belongs to Evani.Link. `evani-link agent uninstall --purge` deletes it.\n";
                std::fs::write(&marker, text).map_err(|source| PathsError::Create {
                    path: marker.clone(),
                    source,
                })?;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [&self.settings, &self.run] {
                let perms = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(dir, perms).map_err(|source| PathsError::Create {
                    path: dir.clone(),
                    source,
                })?;
            }
        }
        Ok(())
    }

    /// The top folders the agent owns: the settings folder, plus the logs and cache
    /// folders when they live elsewhere (macOS). `uninstall --purge` deletes these.
    pub fn roots(&self) -> Vec<PathBuf> {
        let mut out = vec![self.settings.clone()];
        for extra in [&self.logs, &self.cache] {
            if !extra.starts_with(&self.settings) && !out.contains(extra) {
                out.push(extra.clone());
            }
        }
        out
    }

    /// The heartbeat file `run/agent-heartbeat.json`.
    pub fn heartbeat_file(&self) -> PathBuf {
        self.run.join(HEARTBEAT_FILE)
    }

    /// The lock file `run/agent.lock` (macOS and other Unix systems).
    pub fn lock_file(&self) -> PathBuf {
        self.run.join(LOCK_FILE)
    }

    /// A short ID for this settings folder: 16 hex characters of a BLAKE3 hash of its
    /// full path. It names the one-agent mutex and the stop event on Windows, so two
    /// agents with two settings folders (tests) never meet.
    pub fn instance_id(&self) -> String {
        instance_id_of(&self.settings)
    }
}

/// See [`AgentDirs::instance_id`]. The path is made absolute and canonical when it
/// exists; on Windows it is compared without regard to case, as the file system does.
pub fn instance_id_of(settings: &Path) -> String {
    let full = std::fs::canonicalize(settings)
        .or_else(|_| std::path::absolute(settings))
        .unwrap_or_else(|_| settings.to_path_buf());
    let mut text = full.to_string_lossy().into_owned();
    if cfg!(windows) {
        text = text.replace('/', "\\").to_lowercase();
    }
    while text.len() > 1 && (text.ends_with('/') || text.ends_with('\\')) {
        text.pop();
    }
    let hash = blake3::hash(text.as_bytes());
    hash.as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::test_dir;

    #[test]
    fn explicit_folder_wins_and_holds_everything() {
        let t = test_dir();
        let d = AgentDirs::resolve(Some(t.path())).unwrap();
        assert!(d.custom);
        for p in [&d.journals, &d.jobs, &d.cache, &d.run, &d.logs] {
            assert!(p.starts_with(&d.settings), "{}", p.display());
        }
        assert_eq!(d.roots(), vec![d.settings.clone()]);
        assert_eq!(
            d.heartbeat_file(),
            d.settings.join("run").join(HEARTBEAT_FILE)
        );
    }

    #[test]
    fn user_folders_follow_the_spike_rule() {
        if let Ok(d) = AgentDirs::for_user() {
            assert!(!d.custom);
            assert!(d.settings.ends_with(APP_DIR));
            assert_eq!(
                d.settings,
                dirs::config_local_dir().unwrap().join(APP_DIR),
                "same folder as the spike's trust.rs"
            );
            #[cfg(windows)]
            assert!(d.logs.starts_with(&d.settings) && d.cache.starts_with(&d.settings));
        }
    }

    #[test]
    fn create_all_makes_every_folder_and_marker() {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        for p in [&d.settings, &d.journals, &d.jobs, &d.cache, &d.run, &d.logs] {
            assert!(p.is_dir(), "{}", p.display());
        }
        assert!(d.settings.join(MARKER_FILE).is_file());
        // A second call is harmless.
        d.create_all().unwrap();
    }

    #[test]
    fn instance_id_is_stable_and_differs_per_folder() {
        let a = test_dir();
        let b = test_dir();
        let da = AgentDirs::under(a.path());
        let db = AgentDirs::under(b.path());
        assert_eq!(da.instance_id().len(), 16);
        assert_eq!(da.instance_id(), AgentDirs::under(a.path()).instance_id());
        assert_ne!(da.instance_id(), db.instance_id());
        #[cfg(windows)]
        {
            let upper = PathBuf::from(a.path().to_string_lossy().to_uppercase());
            assert_eq!(
                instance_id_of(&upper),
                da.instance_id(),
                "case-insensitive on Windows"
            );
        }
    }
}
