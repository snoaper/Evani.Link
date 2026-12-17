//! The agent's own settings: "Open to jobs", its conditions, and keep-awake
//! (BUILD-PLAN M3 "Open to jobs", check 5; SPEC 4.1).
//!
//! Rules from SPEC 4.1:
//! - **Off by default.** A first start, a missing file and a damaged file all mean
//!   closed to jobs.
//! - **Only this computer's user can change it**: the only way in is
//!   [`SettingsStore::set_open`], which the local API (M4) calls. No message from a
//!   peer can change it: `link_proto` has no such message, checked by
//!   `link_proto::msg::tests::no_message_sets_the_other_computers_open_state`.
//! - **Needs Premium.** Turning it on is refused without a valid Premium claim
//!   ([`NEEDS_PREMIUM`]); [`SettingsStore::premium_lapsed`] turns it off again.
//! - The optional conditions are stored here as `link_proto::OpenConditions` and
//!   enforced by link-jobs (M7).
//!
//! The file is `agent-settings.json` in the settings folder, written in one step
//! (temporary file, then rename).

use std::{
    io,
    path::{Path, PathBuf},
};

use link_proto::{OpenConditions, OpenState};
use serde::{Deserialize, Serialize};

use crate::paths::AgentDirs;

/// The settings file's name in the settings folder.
pub const SETTINGS_FILE: &str = "agent-settings.json";
/// The file format version.
const FORMAT: u32 = 1;
/// Largest settings file read.
const MAX_FILE: u64 = 1024 * 1024;

/// What turning on "Open to jobs" without Premium says.
pub const NEEDS_PREMIUM: &str = "Evani.Link needs Evani Premium to take jobs.";

/// The saved settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    pub format: u32,
    /// SPEC 4.1 "Open to jobs". Off by default.
    pub open_to_jobs: bool,
    /// SPEC 4.1 optional conditions.
    pub conditions: OpenConditions,
    /// SPEC 8.1 "Staying awake for a job": on by default, a setting turns it off.
    pub keep_awake_for_jobs: bool,
}

impl Default for AgentSettings {
    fn default() -> Self {
        AgentSettings {
            format: FORMAT,
            open_to_jobs: false,
            conditions: OpenConditions::default(),
            keep_awake_for_jobs: true,
        }
    }
}

/// How the settings were found at start-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadNote {
    /// No file yet: first start.
    FirstStart,
    Loaded,
    /// The file was damaged; it was moved aside to this path and defaults are used
    /// (closed to jobs).
    ReplacedDamaged(PathBuf),
}

/// Problems reading or saving the settings. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("Evani.Link can't read its settings file {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("Evani.Link can't save its settings file {path}: {source}")]
    Save { path: PathBuf, source: io::Error },
}

/// Why "Open to jobs" can't change.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("{NEEDS_PREMIUM}")]
    NeedsPremium,
    #[error("{0}")]
    BadConditions(String),
    #[error(transparent)]
    Save(#[from] SettingsError),
}

/// A request from this computer's user (through the local API).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    pub open: bool,
    /// New conditions, or `None` to keep the saved ones.
    pub conditions: Option<OpenConditions>,
}

/// Checks the SPEC 4.1 conditions and says what is wrong in a plain sentence.
pub fn check_conditions(c: &OpenConditions) -> Result<(), String> {
    for (v, what) in [
        (c.max_cpu_percent, "processor"),
        (c.max_gpu_percent, "graphics card"),
        (c.max_ram_percent, "memory"),
    ] {
        if v == 0 || v > 100 {
            return Err(format!(
                "The {what} limit must be between 1 and 100 percent."
            ));
        }
    }
    if let Some((start, end)) = c.hours
        && (start > 23 || end > 23 || start == end)
    {
        return Err(
            "The hours must be whole hours from 0 to 23, and the start and end must differ.".into(),
        );
    }
    if let Some(m) = c.idle_minutes
        && m > 24 * 60
    {
        return Err("The idle time can be at most 24 hours (1440 minutes).".into());
    }
    if c.max_disk_bytes == Some(0) {
        return Err("The disk space for jobs must be more than zero.".into());
    }
    Ok(())
}

/// The settings file and what it holds. The agent keeps one behind a mutex and
/// hands the API a way to call [`SettingsStore::set_open`].
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    current: AgentSettings,
}

impl SettingsStore {
    /// Reads the settings for `dirs`, or starts from defaults.
    pub fn load(dirs: &AgentDirs) -> Result<(Self, LoadNote), SettingsError> {
        Self::load_from(&dirs.settings.join(SETTINGS_FILE))
    }

    /// Reads the settings from a file path.
    pub fn load_from(path: &Path) -> Result<(Self, LoadNote), SettingsError> {
        let read_err = |source| SettingsError::Read {
            path: path.to_path_buf(),
            source,
        };
        let meta = match std::fs::metadata(path) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(read_err(e)),
        };
        let Some(meta) = meta else {
            let store = SettingsStore {
                path: path.to_path_buf(),
                current: AgentSettings::default(),
            };
            store.save()?;
            return Ok((store, LoadNote::FirstStart));
        };
        let parsed = if meta.len() > MAX_FILE {
            None
        } else {
            let bytes = std::fs::read(path).map_err(read_err)?;
            serde_json::from_slice::<AgentSettings>(&bytes).ok()
        };
        match parsed {
            Some(mut s) => {
                // A file from a newer version keeps its fields we know; ours is v1.
                s.format = FORMAT;
                let mut note = LoadNote::Loaded;
                if check_conditions(&s.conditions).is_err() {
                    // Never run with conditions the API would refuse.
                    s.conditions = OpenConditions::default();
                    s.open_to_jobs = false;
                    note = LoadNote::ReplacedDamaged(path.to_path_buf());
                }
                let store = SettingsStore {
                    path: path.to_path_buf(),
                    current: s,
                };
                if note != LoadNote::Loaded {
                    store.save()?;
                }
                Ok((store, note))
            }
            None => {
                let aside =
                    path.with_extension(format!("json.damaged-{}", crate::heartbeat::now_unix()));
                std::fs::rename(path, &aside).map_err(read_err)?;
                let store = SettingsStore {
                    path: path.to_path_buf(),
                    current: AgentSettings::default(),
                };
                store.save()?;
                Ok((store, LoadNote::ReplacedDamaged(aside)))
            }
        }
    }

    /// The current settings.
    pub fn get(&self) -> &AgentSettings {
        &self.current
    }

    /// True when this computer takes jobs (before the M7 checks of conditions,
    /// Premium on both sides and elevation).
    pub fn open_to_jobs(&self) -> bool {
        self.current.open_to_jobs
    }

    /// The `OpenState` message body this computer reports to its peers (SPEC 4.1:
    /// they show it; they can't change it).
    pub fn open_state(&self, paused: Option<String>) -> OpenState {
        OpenState {
            open: self.current.open_to_jobs,
            conditions: self.current.conditions.clone(),
            paused,
        }
    }

    /// Turns "Open to jobs" on or off, and optionally sets new conditions. Turning
    /// it on needs `premium_ok` (a valid Premium claim, from link-entitlement);
    /// turning it off never does. Saved before it returns.
    pub fn set_open(&mut self, req: OpenRequest, premium_ok: bool) -> Result<OpenState, OpenError> {
        if req.open && !premium_ok {
            return Err(OpenError::NeedsPremium);
        }
        let mut next = self.current.clone();
        if let Some(c) = req.conditions {
            check_conditions(&c).map_err(OpenError::BadConditions)?;
            next.conditions = c;
        }
        next.open_to_jobs = req.open;
        self.replace(next)?;
        Ok(self.open_state(None))
    }

    /// Premium lapsed (SPEC 2.7, 8 "Premium lapses mid-job"): "Open to jobs" turns
    /// off. True if it was on.
    pub fn premium_lapsed(&mut self) -> Result<bool, SettingsError> {
        if !self.current.open_to_jobs {
            return Ok(false);
        }
        let mut next = self.current.clone();
        next.open_to_jobs = false;
        self.replace(next)?;
        Ok(true)
    }

    /// Turns keep-awake during jobs on or off (SPEC 8.1).
    pub fn set_keep_awake(&mut self, on: bool) -> Result<(), SettingsError> {
        let mut next = self.current.clone();
        next.keep_awake_for_jobs = on;
        self.replace(next)
    }

    fn replace(&mut self, next: AgentSettings) -> Result<(), SettingsError> {
        let old = std::mem::replace(&mut self.current, next);
        if let Err(e) = self.save() {
            self.current = old;
            return Err(e);
        }
        Ok(())
    }

    fn save(&self) -> Result<(), SettingsError> {
        let save_err = |source| SettingsError::Save {
            path: self.path.clone(),
            source,
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(save_err)?;
        }
        let text =
            serde_json::to_vec_pretty(&self.current).map_err(|e| save_err(io::Error::other(e)))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(save_err)?;
        std::fs::rename(&tmp, &self.path).map_err(save_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::test_dir;

    fn dirs() -> (tempfile::TempDir, AgentDirs) {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        (t, d)
    }

    /// BUILD-PLAN M3 check 5: off after the first start, and the saved value survives
    /// a restart (a fresh load). The "no message can change it" half is link-proto's
    /// `msg::tests::no_message_sets_the_other_computers_open_state`.
    #[test]
    fn check5_open_to_jobs_is_off_at_first_start_and_survives_a_restart() {
        let (_t, d) = dirs();
        let (s, note) = SettingsStore::load(&d).unwrap();
        assert_eq!(note, LoadNote::FirstStart);
        assert!(!s.open_to_jobs());
        assert!(
            d.settings.join(SETTINGS_FILE).is_file(),
            "saved at first start"
        );
        drop(s);

        let (s, note) = SettingsStore::load(&d).unwrap();
        assert_eq!(note, LoadNote::Loaded);
        assert!(!s.open_to_jobs(), "still off after a restart");
        let mut s = s;
        s.set_open(
            OpenRequest {
                open: true,
                conditions: None,
            },
            true,
        )
        .unwrap();
        drop(s);

        let (s, _) = SettingsStore::load(&d).unwrap();
        assert!(s.open_to_jobs(), "on survives a restart");
    }

    #[test]
    fn check5_turning_on_without_premium_is_refused_with_the_plain_sentence() {
        let (_t, d) = dirs();
        let (mut s, _) = SettingsStore::load(&d).unwrap();
        let e = s
            .set_open(
                OpenRequest {
                    open: true,
                    conditions: None,
                },
                false,
            )
            .unwrap_err();
        assert!(matches!(e, OpenError::NeedsPremium));
        assert_eq!(
            e.to_string(),
            "Evani.Link needs Evani Premium to take jobs."
        );
        assert!(!s.open_to_jobs());
        // Turning off never needs Premium.
        s.set_open(
            OpenRequest {
                open: false,
                conditions: None,
            },
            false,
        )
        .unwrap();
    }

    #[test]
    fn premium_lapse_turns_it_off() {
        let (_t, d) = dirs();
        let (mut s, _) = SettingsStore::load(&d).unwrap();
        s.set_open(
            OpenRequest {
                open: true,
                conditions: None,
            },
            true,
        )
        .unwrap();
        assert!(s.premium_lapsed().unwrap());
        assert!(!s.premium_lapsed().unwrap());
        let (s, _) = SettingsStore::load(&d).unwrap();
        assert!(!s.open_to_jobs());
    }

    #[test]
    fn conditions_are_checked_and_saved() {
        let (_t, d) = dirs();
        let (mut s, _) = SettingsStore::load(&d).unwrap();
        let bad = OpenConditions {
            max_cpu_percent: 0,
            ..Default::default()
        };
        let e = s
            .set_open(
                OpenRequest {
                    open: true,
                    conditions: Some(bad),
                },
                true,
            )
            .unwrap_err();
        assert_eq!(
            e.to_string(),
            "The processor limit must be between 1 and 100 percent."
        );
        assert!(!s.open_to_jobs(), "nothing changed");
        for (c, msg) in [
            (
                OpenConditions {
                    hours: Some((22, 22)),
                    ..Default::default()
                },
                "The hours must",
            ),
            (
                OpenConditions {
                    idle_minutes: Some(5000),
                    ..Default::default()
                },
                "The idle time",
            ),
            (
                OpenConditions {
                    max_disk_bytes: Some(0),
                    ..Default::default()
                },
                "The disk space",
            ),
        ] {
            assert!(check_conditions(&c).unwrap_err().starts_with(msg));
        }
        let good = OpenConditions {
            mains_only: false,
            hours: Some((22, 6)),
            idle_minutes: Some(10),
            ..Default::default()
        };
        s.set_open(
            OpenRequest {
                open: true,
                conditions: Some(good.clone()),
            },
            true,
        )
        .unwrap();
        let (s, _) = SettingsStore::load(&d).unwrap();
        assert_eq!(s.get().conditions, good);
        assert_eq!(s.open_state(None).conditions, good);
    }

    #[test]
    fn a_damaged_file_means_closed_to_jobs() {
        let (_t, d) = dirs();
        let p = d.settings.join(SETTINGS_FILE);
        std::fs::write(&p, b"{\"open_to_jobs\": tru").unwrap();
        let (s, note) = SettingsStore::load(&d).unwrap();
        assert!(!s.open_to_jobs());
        let LoadNote::ReplacedDamaged(aside) = note else {
            panic!("expected the damaged file to be moved aside")
        };
        assert!(aside.is_file());
        // Unknown fields from a newer version are ignored, known ones kept.
        std::fs::write(&p, b"{\"open_to_jobs\": true, \"future\": 1}").unwrap();
        let (s, note) = SettingsStore::load(&d).unwrap();
        assert_eq!(note, LoadNote::Loaded);
        assert!(s.open_to_jobs());
        assert!(s.get().keep_awake_for_jobs, "missing fields take defaults");
    }

    #[test]
    fn keep_awake_setting_is_saved() {
        let (_t, d) = dirs();
        let (mut s, _) = SettingsStore::load(&d).unwrap();
        assert!(s.get().keep_awake_for_jobs);
        s.set_keep_awake(false).unwrap();
        let (s, _) = SettingsStore::load(&d).unwrap();
        assert!(!s.get().keep_awake_for_jobs);
    }
}
