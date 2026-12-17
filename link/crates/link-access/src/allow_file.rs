//! The allow file: device keys let in while the account service cannot answer yet
//! (BUILD-PLAN M11a "Stub rule", D8).
//!
//! Format, one entry per line:
//!
//! ```text
//! # Preview computers (comments start with #)
//! 6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b   # Chris's desk PC
//! d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35
//! ```
//!
//! Blank lines and `#` comments are ignored. Keys are the 64-character hex form the
//! relay sends. The file is read again when it changes, at most every
//! [`AllowFile::RECHECK`]. A file that becomes unreadable or broken keeps the last
//! good list (and says so in the log), so a half-written file never locks everyone
//! out; an empty file turns everyone away.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use crate::key::{DeviceKey, KeyError};

/// Largest allow file read, so a wrong path (a disk image, a log) fails clearly.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Why an allow file could not be used. Plain sentences for the operator.
#[derive(Debug, thiserror::Error)]
pub enum AllowFileError {
    #[error("The allow file {path} could not be read: {source}.")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("The allow file {path} is larger than 16 MB, so it is probably the wrong file.")]
    TooLarge { path: PathBuf },
    #[error("The allow file {path} is not plain text (UTF-8).")]
    NotText { path: PathBuf },
    #[error("Line {line} of the allow file {path} is not a device key. {source}")]
    BadLine {
        path: PathBuf,
        line: usize,
        #[source]
        source: KeyError,
    },
}

/// Parses allow-file text into a set of keys. `path` is only used in messages.
pub fn parse_allow_list(text: &str, path: &Path) -> Result<HashSet<DeviceKey>, AllowFileError> {
    let mut keys = HashSet::new();
    for (index, raw) in text.lines().enumerate() {
        let entry = match raw.find('#') {
            Some(at) => &raw[..at],
            None => raw,
        };
        let entry = entry.trim().trim_start_matches('\u{feff}');
        if entry.is_empty() {
            continue;
        }
        let key = DeviceKey::parse(entry).map_err(|source| AllowFileError::BadLine {
            path: path.to_path_buf(),
            line: index + 1,
            source,
        })?;
        keys.insert(key);
    }
    Ok(keys)
}

/// Reads and parses an allow file.
pub fn read_allow_file(path: &Path) -> Result<HashSet<DeviceKey>, AllowFileError> {
    let read_err = |source| AllowFileError::Read {
        path: path.to_path_buf(),
        source,
    };
    let meta = std::fs::metadata(path).map_err(read_err)?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(AllowFileError::TooLarge {
            path: path.to_path_buf(),
        });
    }
    let bytes = std::fs::read(path).map_err(read_err)?;
    let text = String::from_utf8(bytes).map_err(|_| AllowFileError::NotText {
        path: path.to_path_buf(),
    })?;
    parse_allow_list(&text, path)
}

#[derive(Debug)]
struct Loaded {
    keys: HashSet<DeviceKey>,
    /// Modification time and size of the file the keys came from.
    stamp: Option<(SystemTime, u64)>,
    checked_at: Instant,
    /// The last reload failed; logged once until the file is good again.
    reported_failure: bool,
}

/// An allow file kept in memory and reloaded when it changes.
#[derive(Debug)]
pub struct AllowFile {
    path: PathBuf,
    state: Mutex<Loaded>,
}

impl AllowFile {
    /// How often the file's modification time is looked at.
    pub const RECHECK: Duration = Duration::from_secs(2);

    /// Loads the file. Fails if it cannot be read or has a bad line: a broken file at
    /// start-up is a configuration error, not something to run with.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, AllowFileError> {
        let path = path.into();
        let stamp = file_stamp(&path);
        let keys = read_allow_file(&path)?;
        Ok(AllowFile {
            path,
            state: Mutex::new(Loaded {
                keys,
                stamp,
                checked_at: Instant::now(),
                reported_failure: false,
            }),
        })
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// How many keys are on the current list.
    pub fn len(&self) -> usize {
        self.lock().keys.len()
    }

    /// True if the current list is empty (everyone is turned away).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `key` is on the list, reloading the file first if it changed.
    pub fn contains(&self, key: &DeviceKey) -> bool {
        self.refresh_if_due(false);
        self.lock().keys.contains(key)
    }

    /// Reloads now if the file changed, ignoring [`Self::RECHECK`]. Returns the key
    /// count afterwards.
    pub fn refresh_now(&self) -> usize {
        self.refresh_if_due(true);
        self.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Loaded> {
        // A poisoned lock only means another request panicked mid-read; the set
        // itself is still whole, so keep serving it.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn refresh_if_due(&self, force: bool) {
        {
            let mut st = self.lock();
            if !force && st.checked_at.elapsed() < Self::RECHECK {
                return;
            }
            st.checked_at = Instant::now();
            if file_stamp(&self.path) == st.stamp && st.stamp.is_some() {
                return;
            }
        }
        // Read outside the lock so requests keep being answered from the old list.
        let stamp = file_stamp(&self.path);
        let result = read_allow_file(&self.path);
        let mut st = self.lock();
        match result {
            Ok(keys) => {
                tracing::info!(keys = keys.len(), "The allow file was read again.");
                st.keys = keys;
                st.stamp = stamp;
                st.reported_failure = false;
            }
            Err(err) => {
                if !st.reported_failure {
                    tracing::warn!(
                        "{err} Still using the last good list ({} device keys).",
                        st.keys.len()
                    );
                    st.reported_failure = true;
                }
                // Remember the stamp so a broken file is not re-read every request;
                // the next real change is picked up.
                st.stamp = stamp;
            }
        }
    }
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b";
    const B: &str = "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35";

    #[test]
    fn parses_keys_comments_and_blank_lines() {
        let text = format!("\u{feff}# preview computers\n\n{A}   # desk PC\n  {B}\n{A}\n");
        let keys = parse_allow_list(&text, Path::new("allow.txt")).unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&DeviceKey::parse(A).unwrap()));
        assert!(keys.contains(&DeviceKey::parse(B).unwrap()));
    }

    #[test]
    fn a_bad_line_names_the_line_number() {
        let text = format!("{A}\n\nnot-a-key\n");
        let err = parse_allow_list(&text, Path::new("allow.txt")).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.starts_with("Line 3 of the allow file allow.txt is not a device key."),
            "{msg}"
        );
    }

    #[test]
    fn missing_file_is_a_plain_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = AllowFile::open(dir.path().join("nope.txt")).unwrap_err();
        assert!(err.to_string().starts_with("The allow file "), "{err}");
        assert!(err.to_string().contains("could not be read"), "{err}");
    }

    #[test]
    fn reloads_when_the_file_changes_and_keeps_the_last_good_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("allow.txt");
        std::fs::write(&path, format!("{A}\n")).unwrap();
        let file = AllowFile::open(&path).unwrap();
        let a = DeviceKey::parse(A).unwrap();
        let b = DeviceKey::parse(B).unwrap();
        assert!(file.contains(&a));
        assert!(!file.contains(&b));

        // A change (different size, so it is seen even within one timestamp tick).
        std::fs::write(&path, format!("{A}\n{B}\n")).unwrap();
        assert_eq!(file.refresh_now(), 2);
        assert!(file.contains(&b));

        // A broken file keeps the last good list.
        std::fs::write(&path, "garbage that is not a key\n").unwrap();
        assert_eq!(file.refresh_now(), 2);
        assert!(file.contains(&a));

        // An empty file is a real change: everyone is turned away.
        std::fs::write(&path, "").unwrap();
        assert_eq!(file.refresh_now(), 0);
        assert!(file.is_empty());
        assert!(!file.contains(&a));
    }
}
