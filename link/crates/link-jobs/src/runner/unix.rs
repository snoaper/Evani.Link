//! The macOS sandbox, and a plainer fallback on other Unix systems (BUILD-PLAN M7
//! "Sandbox, macOS"; SPEC 9.2).
//!
//! macOS: the job starts under `/usr/bin/sandbox-exec` with the fixed profile of
//! [`super::macos_profile`] (writes only in the job's writable folders, no reads of
//! the person's files, no network, programs only from the tool's bundle and the
//! system). It runs in its own session and process group (`setsid`), so cancel
//! kills the whole tree; its memory is the sum of the process footprints
//! (`proc_pid_rusage`, which on Apple silicon includes graphics memory), checked on
//! every tick, and the job is stopped when it goes over.
//!
//! Other Unix systems (not a 1.0 target): the same process group, limits and folder,
//! without the write sandbox; memory from `/proc` on Linux.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::{SpawnError, SpawnRequest, Spawned, TreeSignals};

/// Folders are labelled by the sandbox profile on macOS; nothing to do here.
pub fn prepare_writable_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// The job's process tree: its own process group, plus any process that left the
/// group but descends from a known member.
pub struct Tree {
    child: Child,
    pgid: libc::pid_t,
    exit: Option<i32>,
    known: BTreeSet<libc::pid_t>,
    max_processes: u32,
}

#[cfg(target_os = "macos")]
fn command(req: &SpawnRequest<'_>) -> Result<Command, SpawnError> {
    use super::macos_profile::{PROFILE, ProfileDirs, SANDBOX_EXEC, params, tool_root};
    let canon = |p: &Path| {
        std::fs::canonicalize(p).map_err(|e| SpawnError::new("find the job's folders", e))
    };
    let dirs = ProfileDirs {
        job_root: canon(req.folder.root())?,
        inputs: canon(&req.folder.inputs())?,
        work: canon(&req.folder.work())?,
        out: canon(&req.folder.outputs())?,
        tmp: canon(&req.folder.temp())?,
        home: canon(&req.folder.home())?,
        tool_root: canon(&tool_root(req.program))?,
    };
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-p").arg(PROFILE);
    for (name, value) in params(&dirs) {
        let mut d = std::ffi::OsString::from(name);
        d.push("=");
        d.push(value.as_os_str());
        cmd.arg("-D").arg(d);
    }
    cmd.arg(req.program);
    Ok(cmd)
}

#[cfg(not(target_os = "macos"))]
fn command(req: &SpawnRequest<'_>) -> Result<Command, SpawnError> {
    tracing::warn!("this system has no job sandbox; the job runs with folder and limits only");
    Ok(Command::new(req.program))
}

/// Start the job's program in the sandbox.
pub fn spawn(req: &SpawnRequest<'_>) -> Result<Spawned, SpawnError> {
    let mut cmd = command(req)?;
    cmd.args(req.args)
        .env_clear()
        .envs(req.env.iter().map(|(k, v)| (k, v)))
        .current_dir(req.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: runs in the forked child before exec; `setsid` is async-signal-safe and
    // the closure neither allocates nor takes locks.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| SpawnError::new("start the job's program", e))?;
    let pid = child.id() as libc::pid_t;
    // Keep the job behind the person's own programs.
    // SAFETY: a plain system call on our child's process group.
    unsafe {
        libc::setpriority(libc::PRIO_PGRP, pid as libc::id_t, 10);
    }
    let stdout = child
        .stdout
        .take()
        .map(|s| File::from(OwnedFd::from(s)))
        .ok_or_else(|| SpawnError::new("read the job's output", io::Error::other("no pipe")))?;
    let stderr = child
        .stderr
        .take()
        .map(|s| File::from(OwnedFd::from(s)))
        .ok_or_else(|| SpawnError::new("read the job's errors", io::Error::other("no pipe")))?;
    let mut known = BTreeSet::new();
    known.insert(pid);
    Ok(Spawned {
        tree: Tree {
            child,
            pgid: pid,
            exit: None,
            known,
            max_processes: req.max_processes.max(1),
        },
        stdout,
        stderr,
    })
}

impl Tree {
    pub fn root_pid(&self) -> u32 {
        self.pgid as u32
    }

    /// Wait `wait`, then report a process count over the limit.
    pub fn poll(&mut self, wait: Duration) -> TreeSignals {
        std::thread::sleep(wait);
        TreeSignals {
            memory_limit: false,
            process_limit: self.members().len() > self.max_processes as usize,
        }
    }

    pub fn root_exit(&mut self) -> Option<i32> {
        if self.exit.is_none()
            && let Ok(Some(st)) = self.child.try_wait()
        {
            use std::os::unix::process::ExitStatusExt;
            self.exit = Some(st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)));
        }
        self.exit
    }

    pub fn process_ids(&mut self) -> Vec<u32> {
        self.members().into_iter().map(|p| p as u32).collect()
    }

    pub fn alive_count(&mut self) -> usize {
        self.members().len()
    }

    /// True once no process of the job is left.
    pub fn settled(&mut self) -> bool {
        self.members().is_empty()
    }

    /// The job's memory: the sum of its processes' footprints.
    pub fn memory_bytes(&mut self) -> Option<u64> {
        let m = self.members();
        if m.is_empty() {
            return Some(0);
        }
        let mut total = 0u64;
        for p in m {
            total = total.saturating_add(footprint(p)?);
        }
        Some(total)
    }

    fn signal_all(&mut self, sig: libc::c_int) {
        // SAFETY: signals to our own process group and its known members.
        unsafe {
            libc::killpg(self.pgid, sig);
        }
        for p in self.members() {
            // SAFETY: as above.
            unsafe {
                libc::kill(p, sig);
            }
        }
    }

    pub fn suspend(&mut self) -> io::Result<()> {
        self.signal_all(libc::SIGSTOP);
        Ok(())
    }

    pub fn resume(&mut self) -> io::Result<()> {
        self.signal_all(libc::SIGCONT);
        Ok(())
    }

    /// Kill the whole tree and wait (up to 10 s) until no process is left.
    pub fn kill(&mut self) -> io::Result<()> {
        self.signal_all(libc::SIGKILL);
        let _ = self.child.kill();
        if let Ok(st) = self.child.wait() {
            use std::os::unix::process::ExitStatusExt;
            self.exit
                .get_or_insert(st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = self.members();
            if left.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(
                    "Some of the job's programs did not end in time.",
                ));
            }
            for p in left {
                // SAFETY: a member of our own job.
                unsafe {
                    libc::kill(p, libc::SIGKILL);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Living members: the process group, and descendants of known members.
    fn members(&mut self) -> Vec<libc::pid_t> {
        let mut set: BTreeSet<libc::pid_t> = group_members(self.pgid).into_iter().collect();
        let mut frontier: Vec<libc::pid_t> = set.iter().chain(self.known.iter()).copied().collect();
        let mut steps = 0;
        while let Some(p) = frontier.pop() {
            steps += 1;
            if steps > 4096 {
                break;
            }
            for c in children_of(p) {
                if set.insert(c) {
                    frontier.push(c);
                }
            }
        }
        set.retain(|&p| alive(p));
        self.known = set.clone();
        set.into_iter().collect()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if self.exit.is_none() || self.alive_count() > 0 {
            let _ = self.kill();
        }
    }
}

#[cfg(target_os = "macos")]
fn list(f: impl Fn(*mut libc::c_void, libc::c_int) -> libc::c_int) -> Vec<libc::pid_t> {
    let mut buf = vec![0 as libc::pid_t; 2048];
    let bytes = (buf.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
    let n = f(buf.as_mut_ptr().cast(), bytes);
    if n <= 0 {
        return Vec::new();
    }
    buf.truncate((n as usize).min(2048));
    buf.retain(|&p| p > 0);
    buf
}

#[cfg(target_os = "macos")]
fn group_members(pgid: libc::pid_t) -> Vec<libc::pid_t> {
    // SAFETY: the buffer and its byte size are passed together.
    list(|b, n| unsafe { libc::proc_listpgrppids(pgid, b, n) })
}

#[cfg(target_os = "macos")]
fn children_of(pid: libc::pid_t) -> Vec<libc::pid_t> {
    // SAFETY: as above.
    list(|b, n| unsafe { libc::proc_listchildpids(pid, b, n) })
}

#[cfg(target_os = "macos")]
fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: `info` is a plain C struct of the size passed.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: as above.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n == size {
        return info.pbi_status != libc::SZOMB;
    }
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(target_os = "macos")]
fn footprint(pid: libc::pid_t) -> Option<u64> {
    // SAFETY: `info` is a plain C struct of the flavour asked for.
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: as above; the cast matches the C prototype (`rusage_info_t *`).
    let r = unsafe {
        libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast(),
        )
    };
    // A process that ended between listing and reading counts as nothing.
    Some(if r == 0 { info.ri_phys_footprint } else { 0 })
}

#[cfg(target_os = "linux")]
fn proc_stat(pid: libc::pid_t) -> Option<(char, libc::pid_t, libc::pid_t)> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 2..];
    let mut it = rest.split_whitespace();
    let state = it.next()?.chars().next()?;
    let ppid = it.next()?.parse().ok()?;
    let pgrp = it.next()?.parse().ok()?;
    Some((state, ppid, pgrp))
}

#[cfg(target_os = "linux")]
fn all_pids() -> Vec<libc::pid_t> {
    std::fs::read_dir("/proc")
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn group_members(pgid: libc::pid_t) -> Vec<libc::pid_t> {
    all_pids()
        .into_iter()
        .filter(|&p| proc_stat(p).is_some_and(|s| s.2 == pgid))
        .collect()
}

#[cfg(target_os = "linux")]
fn children_of(pid: libc::pid_t) -> Vec<libc::pid_t> {
    all_pids()
        .into_iter()
        .filter(|&p| proc_stat(p).is_some_and(|s| s.1 == pid))
        .collect()
}

#[cfg(target_os = "linux")]
fn alive(pid: libc::pid_t) -> bool {
    proc_stat(pid).is_some_and(|s| s.0 != 'Z')
}

#[cfg(target_os = "linux")]
fn footprint(pid: libc::pid_t) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/statm")).unwrap_or_default();
    let pages: u64 = s
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    Some(pages.saturating_mul(4096))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn group_members(pgid: libc::pid_t) -> Vec<libc::pid_t> {
    if alive(pgid) { vec![pgid] } else { Vec::new() }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn children_of(_pid: libc::pid_t) -> Vec<libc::pid_t> {
    Vec::new()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn footprint(_pid: libc::pid_t) -> Option<u64> {
    None
}

/// True while a process with this ID is running (not a zombie).
pub fn process_alive(pid: u32) -> bool {
    match libc::pid_t::try_from(pid) {
        Ok(p) if p > 0 => alive(p),
        _ => false,
    }
}
