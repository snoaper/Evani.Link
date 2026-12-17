//! Small questions about other processes, used by `status` and `stop` before the
//! local API exists (BUILD-PLAN M3 "Until M4 lands, `agent status` reads a heartbeat
//! file").

use std::path::PathBuf;

/// True while a process with this ID exists.
pub fn pid_alive(pid: u32) -> bool {
    imp::pid_alive(pid)
}

/// The full path of a running process's program, when the system tells us.
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    imp::process_exe(pid)
}

/// This process's ID.
pub fn current_pid() -> u32 {
    std::process::id()
}

#[cfg(windows)]
mod imp {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        core::PWSTR,
    };

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from OpenProcess and is closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn open(pid: u32) -> Option<Handle> {
        if pid == 0 {
            return None;
        }
        // SAFETY: plain Win32 call; the handle is owned by `Handle`.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .ok()
            .map(Handle)
    }

    pub(super) fn pid_alive(pid: u32) -> bool {
        let Some(h) = open(pid) else { return false };
        let mut code = 0u32;
        // SAFETY: `h` is a valid process handle with query rights.
        let ok = unsafe { GetExitCodeProcess(h.0, &mut code) }.is_ok();
        ok && code == STILL_ACTIVE.0 as u32
    }

    pub(super) fn process_exe(pid: u32) -> Option<PathBuf> {
        let h = open(pid)?;
        let mut buf = vec![0u16; 32 * 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units; the call writes at most that many.
        unsafe {
            QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
        }
        .ok()?;
        buf.truncate(len as usize);
        Some(PathBuf::from(OsString::from_wide(&buf)))
    }
}

#[cfg(unix)]
mod imp {
    use std::path::PathBuf;

    pub(super) fn pid_alive(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: signal 0 only checks that the process exists.
        let r = unsafe { libc::kill(pid, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn process_exe(pid: u32) -> Option<PathBuf> {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let pid = libc::c_int::try_from(pid).ok()?;
        // PROC_PIDPATHINFO_MAXSIZE is 4 * MAXPATHLEN.
        let mut buf = vec![0u8; 4 * 1024];
        // SAFETY: `buf` is writable for its whole length.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(PathBuf::from(OsStr::from_bytes(&buf)))
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn process_exe(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use std::path::PathBuf;
    pub(super) fn pid_alive(_pid: u32) -> bool {
        false
    }
    pub(super) fn process_exe(_pid: u32) -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_has_a_program() {
        assert!(pid_alive(current_pid()));
        let exe = process_exe(current_pid()).expect("own program path");
        assert_eq!(
            std::fs::canonicalize(exe).unwrap(),
            std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap()
        );
    }

    #[test]
    fn a_made_up_process_is_not_alive() {
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX - 7));
    }
}
