//! One agent per settings folder (BUILD-PLAN M3 "One instance per user", check 2).
//!
//! - Windows: a named mutex `Local\evani-link-agent-<instance id>` in this sign-in
//!   session's namespace (older agents, such as the copy inside Evani.App, take only
//!   this one), and also `run/agent.lock` opened with no sharing at all. A mutex in the
//!   `Local` namespace is per session, so two sessions of one user (the console and
//!   Remote Desktop) could each start an agent on the same folder; the file is the same
//!   for every session. The ID is a hash of the settings folder
//!   ([`AgentDirs::instance_id`]), so tests can run two agents with two folders.
//! - macOS and other Unix systems: an exclusive `flock` on `run/agent.lock`. The lock
//!   goes away with the process, even after a crash.
//!
//! A second start gets [`InstanceError::AlreadyRunning`], whose message is the plain
//! sentence [`ALREADY_RUNNING`].

use crate::paths::AgentDirs;

/// What a second agent says before it exits.
pub const ALREADY_RUNNING: &str = "Evani.Link is already running.";

/// Why the agent can't take the one-instance lock.
#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("{ALREADY_RUNNING}")]
    AlreadyRunning,
    #[error("Evani.Link couldn't check whether it is already running: {0}")]
    Os(String),
}

/// Held for the agent's whole life; released on drop or when the process ends.
#[derive(Debug)]
pub struct InstanceLock {
    _inner: imp::Lock,
}

impl InstanceLock {
    /// Takes the lock for this settings folder, or says another agent holds it.
    /// The run folder must exist ([`AgentDirs::create_all`]).
    pub fn acquire(dirs: &AgentDirs) -> Result<Self, InstanceError> {
        Ok(InstanceLock {
            _inner: imp::acquire(dirs)?,
        })
    }

    /// True while some agent holds the lock for this settings folder. Used by
    /// `status` and `stop` (it never takes the lock itself for longer than a check).
    pub fn is_held(dirs: &AgentDirs) -> bool {
        imp::is_held(dirs)
    }
}

/// The Windows mutex name for a settings folder.
pub fn mutex_name(dirs: &AgentDirs) -> String {
    format!("Local\\evani-link-agent-{}", dirs.instance_id())
}

#[cfg(windows)]
mod imp {
    use std::{fs::File, os::windows::fs::OpenOptionsExt, time::Duration};

    use windows::{
        Win32::{
            Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
            System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
        },
        core::HSTRING,
    };

    use super::{InstanceError, mutex_name};
    use crate::paths::AgentDirs;

    #[derive(Debug)]
    pub(super) struct Lock {
        handle: HANDLE,
        _file: File,
    }

    /// `ERROR_SHARING_VIOLATION`: somebody else has the file open with no sharing.
    const SHARING_VIOLATION: i32 = 32;

    /// Opens `run/agent.lock` with no sharing, which only one process can do at a
    /// time, in any sign-in session. A scanner may hold the file for a moment, so a
    /// refusal is tried a few times before it counts as "already running".
    pub(super) fn lock_file(dirs: &AgentDirs) -> Result<File, InstanceError> {
        let path = dirs.lock_file();
        let mut tries = 0;
        loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
            {
                Ok(f) => return Ok(f),
                Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => {
                    tries += 1;
                    if tries >= 5 {
                        return Err(InstanceError::AlreadyRunning);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(InstanceError::Os(format!("{}: {e}", path.display()))),
            }
        }
    }
    // SAFETY: a mutex handle is a kernel object reference; it may be used and closed
    // from any thread.
    unsafe impl Send for Lock {}
    // SAFETY: as above; the handle is never mutated after creation.
    unsafe impl Sync for Lock {}

    impl Drop for Lock {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateMutexW and is closed once.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    pub(super) fn acquire(dirs: &AgentDirs) -> Result<Lock, InstanceError> {
        let name = HSTRING::from(mutex_name(dirs));
        // SAFETY: plain Win32 call with a valid name; GetLastError is read straight
        // after it, before anything else can change it.
        let (handle, last) = unsafe {
            let h = CreateMutexW(None, false, &name);
            (h, GetLastError())
        };
        let handle = handle.map_err(|e| InstanceError::Os(e.message()))?;
        if last == ERROR_ALREADY_EXISTS {
            // SAFETY: we own this handle and close it once.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(InstanceError::AlreadyRunning);
        }
        // The mutex is ours; now the file, which also catches another session.
        match lock_file(dirs) {
            Ok(file) => Ok(Lock {
                handle,
                _file: file,
            }),
            Err(e) => {
                // SAFETY: we own this handle and close it once.
                unsafe {
                    let _ = CloseHandle(handle);
                }
                Err(e)
            }
        }
    }

    pub(super) fn is_held(dirs: &AgentDirs) -> bool {
        let name = HSTRING::from(mutex_name(dirs));
        // SAFETY: plain Win32 call; the handle is closed straight away.
        let mutex = unsafe {
            match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) {
                Ok(h) => {
                    let _ = CloseHandle(h);
                    true
                }
                Err(_) => false,
            }
        };
        // An agent in another sign-in session of this user holds only the file.
        mutex
            || matches!(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(7)
                    .open(dirs.lock_file()),
                Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION)
            )
    }
}

#[cfg(unix)]
mod imp {
    use std::{
        fs::{File, OpenOptions},
        io::Write,
        os::fd::AsRawFd,
    };

    use super::InstanceError;
    use crate::paths::AgentDirs;

    #[derive(Debug)]
    pub(super) struct Lock {
        _file: File,
    }

    fn try_lock(file: &File, op: libc::c_int) -> std::io::Result<bool> {
        // SAFETY: flock on a file descriptor we own.
        let r = unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) };
        if r == 0 {
            return Ok(true);
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(false)
        } else {
            Err(e)
        }
    }

    pub(super) fn acquire(dirs: &AgentDirs) -> Result<Lock, InstanceError> {
        let path = dirs.lock_file();
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| InstanceError::Os(format!("{}: {e}", path.display())))?;
        match try_lock(&file, libc::LOCK_EX) {
            Ok(true) => {}
            Ok(false) => return Err(InstanceError::AlreadyRunning),
            Err(e) => return Err(InstanceError::Os(e.to_string())),
        }
        // The process ID, for people looking at the folder. Nothing relies on it.
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        Ok(Lock { _file: file })
    }

    pub(super) fn is_held(dirs: &AgentDirs) -> bool {
        let Ok(file) = File::open(dirs.lock_file()) else {
            return false;
        };
        match try_lock(&file, libc::LOCK_SH) {
            Ok(true) => {
                // SAFETY: releases the shared lock we just took on our own descriptor.
                unsafe {
                    libc::flock(file.as_raw_fd(), libc::LOCK_UN);
                }
                false
            }
            Ok(false) => true,
            Err(_) => false,
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::InstanceError;
    use crate::paths::AgentDirs;

    #[derive(Debug)]
    pub(super) struct Lock;

    pub(super) fn acquire(_dirs: &AgentDirs) -> Result<Lock, InstanceError> {
        Ok(Lock)
    }

    pub(super) fn is_held(_dirs: &AgentDirs) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use std::path::Path;

    use super::*;
    use crate::testutil::test_dir;

    /// BUILD-PLAN M3 check 2, in-process half: a second lock on the same settings
    /// folder is refused with the plain sentence; the first stays held. The
    /// two-process half is `tests/agent_process.rs`.
    #[test]
    fn check2_second_lock_on_same_folder_is_refused_with_plain_message() {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        assert!(!InstanceLock::is_held(&d));
        let first = InstanceLock::acquire(&d).unwrap();
        assert!(InstanceLock::is_held(&d));
        let second = InstanceLock::acquire(&d).unwrap_err();
        assert!(matches!(second, InstanceError::AlreadyRunning));
        assert_eq!(second.to_string(), "Evani.Link is already running.");
        assert!(InstanceLock::is_held(&d), "the first lock is still held");
        drop(first);
        assert!(!InstanceLock::is_held(&d));
        let _again = InstanceLock::acquire(&d).unwrap();
    }

    /// The same folder spelled another way (other case, a `.` in the path) is still the
    /// same folder: one lock, so two agents can never share one identity.
    #[test]
    fn same_folder_spelled_two_ways_is_one_lock() {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        let other = AgentDirs::under(
            &t.path()
                .join(".")
                .join("..")
                .join(t.path().file_name().unwrap()),
        );
        let _first = InstanceLock::acquire(&d).unwrap();
        assert!(matches!(
            InstanceLock::acquire(&other).unwrap_err(),
            InstanceError::AlreadyRunning
        ));
        #[cfg(windows)]
        {
            let upper = AgentDirs::under(Path::new(&t.path().to_string_lossy().to_uppercase()));
            assert!(matches!(
                InstanceLock::acquire(&upper).unwrap_err(),
                InstanceError::AlreadyRunning
            ));
        }
    }

    /// Windows: the mutex is per sign-in session, so the file must refuse a second
    /// agent on its own (simulated by taking only the file).
    #[cfg(windows)]
    #[test]
    fn lock_file_alone_refuses_a_second_agent_and_shows_as_held() {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        let file_only = imp::lock_file(&d).unwrap();
        assert!(InstanceLock::is_held(&d), "held through the file alone");
        assert!(matches!(
            InstanceLock::acquire(&d).unwrap_err(),
            InstanceError::AlreadyRunning
        ));
        drop(file_only);
        assert!(!InstanceLock::is_held(&d));
        let _ok = InstanceLock::acquire(&d).unwrap();
    }

    #[test]
    fn two_settings_folders_get_two_locks() {
        let a = test_dir();
        let b = test_dir();
        let da = AgentDirs::under(a.path());
        let db = AgentDirs::under(b.path());
        da.create_all().unwrap();
        db.create_all().unwrap();
        let _la = InstanceLock::acquire(&da).unwrap();
        let _lb = InstanceLock::acquire(&db).unwrap();
        assert_ne!(mutex_name(&da), mutex_name(&db));
    }
}
