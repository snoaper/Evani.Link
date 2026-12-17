//! The heartbeat file `run/agent-heartbeat.json` (BUILD-PLAN M3: "Until M4 lands,
//! `agent status` reads a heartbeat file").
//!
//! The running agent rewrites it every [`BEAT_INTERVAL`] and deletes it when it
//! stops cleanly. `status` and `stop` read it to learn the agent's process ID and
//! version. A file whose last beat is older than [`STALE_AFTER`] belongs to an agent
//! that is hung or stopped without closing.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// How often the agent rewrites the file.
pub const BEAT_INTERVAL: Duration = Duration::from_secs(5);
/// A beat older than this means the agent is not responding.
pub const STALE_AFTER: Duration = Duration::from_secs(20);
/// Largest heartbeat file read (it is a few hundred bytes).
const MAX_FILE: u64 = 64 * 1024;

/// What the file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// The agent's process ID.
    pub pid: u32,
    /// The agent's version.
    pub version: String,
    /// When it started, Unix seconds.
    pub started_unix: u64,
    /// The latest beat, Unix seconds.
    pub last_beat_unix: u64,
    /// The agent's program path.
    pub exe: String,
    /// The settings folder it uses.
    pub settings_dir: String,
}

impl Heartbeat {
    /// True when the latest beat is recent, judged at `now_unix`.
    pub fn is_fresh(&self, now_unix: u64) -> bool {
        now_unix.saturating_sub(self.last_beat_unix) <= STALE_AFTER.as_secs()
    }
}

/// Problems reading the file. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum HeartbeatError {
    #[error("Evani.Link can't read its heartbeat file {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("Evani.Link's heartbeat file {path} is damaged.")]
    Damaged { path: PathBuf },
}

/// Seconds since 1970, or 0 if the clock is before that.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Writes the file in one step (a temporary file, then a rename), so a reader
/// never sees half of it.
pub fn write(path: &Path, beat: &Heartbeat) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(beat).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &text)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            // A reader may hold the old file open for a moment on Windows: try once more.
            std::thread::yield_now();
            std::fs::rename(&tmp, path)
        }
    }
}

/// Reads the file, or `None` when there is none.
pub fn read(path: &Path) -> Result<Option<Heartbeat>, HeartbeatError> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(HeartbeatError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if meta.len() > MAX_FILE {
        return Err(HeartbeatError::Damaged {
            path: path.to_path_buf(),
        });
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(HeartbeatError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| HeartbeatError::Damaged {
            path: path.to_path_buf(),
        })
}

/// Deletes the file (the agent's clean shutdown). A missing file is fine.
pub fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The beat for this process.
pub fn for_this_process(settings_dir: &Path, started_unix: u64) -> Heartbeat {
    Heartbeat {
        pid: std::process::id(),
        version: crate::VERSION.to_string(),
        started_unix,
        last_beat_unix: now_unix(),
        exe: std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        settings_dir: settings_dir.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::test_dir;

    #[test]
    fn write_read_remove_round_trip() {
        let t = test_dir();
        let p = t.path().join("hb.json");
        assert!(read(&p).unwrap().is_none());
        let hb = for_this_process(t.path(), 100);
        write(&p, &hb).unwrap();
        assert_eq!(read(&p).unwrap(), Some(hb.clone()));
        assert!(hb.is_fresh(hb.last_beat_unix + 5));
        assert!(!hb.is_fresh(hb.last_beat_unix + 60));
        remove(&p).unwrap();
        remove(&p).unwrap();
        assert!(read(&p).unwrap().is_none());
    }

    #[test]
    fn damaged_file_is_reported_not_panicked() {
        let t = test_dir();
        let p = t.path().join("hb.json");
        std::fs::write(&p, b"{not json").unwrap();
        let e = read(&p).unwrap_err();
        assert!(e.to_string().ends_with("is damaged."), "{e}");
    }
}
