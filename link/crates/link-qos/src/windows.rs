//! The Windows side: power throttling (EcoQoS), priority classes, the child guard
//! and the watchdog's thread messages.

use std::collections::HashSet;
use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess,
    GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, GetExitCodeProcess,
    GetPriorityClass, GetProcessInformation, GetProcessTimes, HIGH_PRIORITY_CLASS,
    IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_ACCESS_RIGHTS,
    PROCESS_CREATION_FLAGS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, ProcessPowerThrottling,
    REALTIME_PRIORITY_CLASS, SetPriorityClass, SetProcessInformation, SetThreadInformation,
    SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
    ThreadPowerThrottling,
};
use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW};

use crate::{Class, Efficiency, Fixed, Role, Speed, Sweep};

/// A process handle, closed when dropped.
struct Proc(HANDLE);

impl Drop for Proc {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened and owns.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open(pid: u32, rights: PROCESS_ACCESS_RIGHTS) -> Option<Proc> {
    // SAFETY: plain call; the handle is owned by the returned `Proc`.
    unsafe { OpenProcess(rights, false, pid) }.ok().map(Proc)
}

fn class_of(h: HANDLE) -> Class {
    // SAFETY: a valid process handle with query rights.
    match unsafe { GetPriorityClass(h) } {
        0 => Class::Unknown,
        c if c == IDLE_PRIORITY_CLASS.0 => Class::Idle,
        c if c == BELOW_NORMAL_PRIORITY_CLASS.0 => Class::BelowNormal,
        c if c == NORMAL_PRIORITY_CLASS.0 => Class::Normal,
        c if c == ABOVE_NORMAL_PRIORITY_CLASS.0 => Class::AboveNormal,
        c if c == HIGH_PRIORITY_CLASS.0 => Class::High,
        c if c == REALTIME_PRIORITY_CLASS.0 => Class::Realtime,
        _ => Class::Unknown,
    }
}

fn flag_of(c: Class) -> PROCESS_CREATION_FLAGS {
    match c {
        Class::Idle => IDLE_PRIORITY_CLASS,
        Class::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        Class::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        Class::High => HIGH_PRIORITY_CLASS,
        Class::Realtime => REALTIME_PRIORITY_CLASS,
        Class::Normal | Class::Unknown => NORMAL_PRIORITY_CLASS,
    }
}

fn throttling_of(h: HANDLE) -> Option<PROCESS_POWER_THROTTLING_STATE> {
    let mut s = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ..Default::default()
    };
    // SAFETY: `s` is a valid, correctly sized out buffer for this class.
    unsafe {
        GetProcessInformation(
            h,
            ProcessPowerThrottling,
            (&mut s as *mut PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .ok()?;
    Some(s)
}

fn efficiency_of(s: &PROCESS_POWER_THROTTLING_STATE) -> Efficiency {
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    if s.StateMask & speed != 0 {
        Efficiency::On
    } else if s.ControlMask & speed != 0 {
        Efficiency::Off
    } else {
        Efficiency::Auto
    }
}

fn speed(h: HANDLE) -> Option<Speed> {
    let t = throttling_of(h)?;
    Some(Speed {
        class: class_of(h),
        efficiency: efficiency_of(&t),
    })
}

/// "Full speed, always": the execution-speed bit under our control and off. Any
/// other bit (Chromium sets the timer-resolution one) is kept as it was.
fn efficiency_off(h: HANDLE) -> Result<(), String> {
    let cur = throttling_of(h).unwrap_or_default();
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    let s = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: cur.ControlMask | speed,
        StateMask: cur.StateMask & !speed,
    };
    // SAFETY: `s` is a valid, correctly sized in buffer for this class.
    unsafe {
        SetProcessInformation(
            h,
            ProcessPowerThrottling,
            (&s as *const PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .map_err(|e| e.message())
}

/// Brings a process up to `floor` and out of efficiency mode. `Ok(None)`: it
/// already was; `Ok(Some((before, after)))`: it was corrected.
fn tune(h: HANDLE, floor: Class) -> Result<Option<(Speed, Speed)>, String> {
    let before = speed(h).ok_or_else(|| "its speed can't be read".to_string())?;
    if before.quick(floor) {
        return Ok(None);
    }
    if before.class.rank() < floor.rank() {
        // SAFETY: a valid process handle with set-information rights.
        unsafe { SetPriorityClass(h, flag_of(floor)) }.map_err(|e| e.message())?;
    }
    if before.efficiency != Efficiency::Off {
        efficiency_off(h)?;
    }
    Ok(Some((before, speed(h).unwrap_or(before))))
}

pub(crate) fn keep_process_quick() -> Result<Option<Speed>, String> {
    // SAFETY: the pseudo-handle of this process; never closed.
    let me = unsafe { GetCurrentProcess() };
    // Idle as the floor: this program's own class stays as its parent chose.
    Ok(tune(me, Class::Idle)?.map(|(before, _)| before))
}

pub(crate) fn keep_thread_quick(role: Role) -> bool {
    let priority = match role {
        Role::Input => THREAD_PRIORITY_TIME_CRITICAL,
        Role::Window | Role::Capture => THREAD_PRIORITY_HIGHEST,
        Role::Ui => THREAD_PRIORITY_ABOVE_NORMAL,
    };
    let s = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the calling thread's pseudo-handle; `s` is a valid, correctly sized
    // in buffer for this class.
    unsafe {
        let me = GetCurrentThread();
        let a = SetThreadPriority(me, priority).is_ok();
        let b = SetThreadInformation(
            me,
            ThreadPowerThrottling,
            (&s as *const THREAD_POWER_THROTTLING_STATE).cast::<c_void>(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        )
        .is_ok();
        a && b
    }
}

pub(crate) fn speed_of(pid: u32) -> Option<Speed> {
    let p = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    speed(p.0)
}

fn created_of(h: HANDLE) -> u64 {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: valid out pointers and a handle with query rights.
    if unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return 0;
    }
    (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime)
}

/// Every process now: (pid, parent pid, program name).
fn snapshot() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    // SAFETY: a snapshot handle owned by `Proc` (closed on drop); `e` has its size set.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let snap = Proc(snap);
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap.0, &mut e).is_err() {
            return out;
        }
        loop {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            out.push((
                e.th32ProcessID,
                e.th32ParentProcessID,
                String::from_utf16_lossy(&e.szExeFile[..len]),
            ));
            if Process32NextW(snap.0, &mut e).is_err() {
                break;
            }
        }
    }
    out
}

/// A process this program started, kept open between looks.
struct Kid {
    pid: u32,
    name: String,
    created: u64,
    proc: Proc,
}

pub(crate) struct Guard {
    me: u32,
    my_created: u64,
    /// The processes found by the last full look, still open.
    kids: Vec<Kid>,
    /// Processes whose failure was already said (each said once).
    said: HashSet<u32>,
}

fn alive(h: HANDLE) -> bool {
    let mut code = 0u32;
    // SAFETY: a valid process handle and out pointer. 259 is STILL_ACTIVE.
    unsafe { GetExitCodeProcess(h, &mut code) }.is_ok() && code == 259
}

impl Guard {
    pub(crate) fn new() -> Guard {
        // SAFETY: plain calls; the pseudo-handle is never closed.
        let (me, my_created) = unsafe { (GetCurrentProcessId(), created_of(GetCurrentProcess())) };
        Guard {
            me,
            my_created,
            kids: Vec::new(),
            said: HashSet::new(),
        }
    }

    /// This program's own class, at most normal: a child is never pushed above
    /// normal, and never above the program that started it.
    fn floor() -> Class {
        // SAFETY: the pseudo-handle of this process.
        class_of(unsafe { GetCurrentProcess() }).min(Class::Normal)
    }

    fn tune_kid(&mut self, i: usize, floor: Class, sweep: &mut Sweep) {
        let k = &self.kids[i];
        match tune(k.proc.0, floor) {
            Ok(Some((before, after))) => sweep.fixed.push(Fixed {
                pid: k.pid,
                name: k.name.clone(),
                before,
                after,
            }),
            Ok(None) => {}
            Err(why) => {
                if self.said.insert(k.pid) {
                    sweep.failed.push((k.pid, k.name.clone(), why));
                }
            }
        }
        let k = &self.kids[i];
        sweep
            .children
            .push((k.pid, k.name.clone(), speed(k.proc.0)));
    }

    /// A full look: finds every process descended from this one (new ones too).
    pub(crate) fn sweep(&mut self) -> Sweep {
        let mut sweep = Sweep::default();
        let floor = Guard::floor();
        let all = snapshot();
        let mut seen: HashSet<u32> = HashSet::new();
        let mut kids: Vec<Kid> = Vec::new();
        let mut old: Vec<Kid> = std::mem::take(&mut self.kids);
        let mut frontier = vec![(self.me, self.my_created)];
        while let Some((parent, parent_created)) = frontier.pop() {
            for (pid, ppid, name) in &all {
                if *ppid != parent || *pid == self.me || *pid == 0 || !seen.insert(*pid) {
                    continue;
                }
                // Known from the last look (same number, still the same process)?
                if let Some(i) = old.iter().position(|k| k.pid == *pid && alive(k.proc.0)) {
                    let k = old.swap_remove(i);
                    frontier.push((k.pid, k.created));
                    kids.push(k);
                    continue;
                }
                let full = open(
                    *pid,
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
                );
                let p = match full {
                    Some(p) => p,
                    None => {
                        if let Some(p) = open(*pid, PROCESS_QUERY_LIMITED_INFORMATION)
                            && created_of(p.0) >= parent_created
                            && self.said.insert(*pid)
                        {
                            sweep.failed.push((
                                *pid,
                                name.clone(),
                                "Windows didn't allow it to be adjusted".into(),
                            ));
                        }
                        continue;
                    }
                };
                let created = created_of(p.0);
                // An older process whose parent's number was reused by us or one of
                // ours isn't ours.
                if created < parent_created {
                    continue;
                }
                frontier.push((*pid, created));
                kids.push(Kid {
                    pid: *pid,
                    name: name.clone(),
                    created,
                    proc: p,
                });
            }
        }
        self.kids = kids;
        for i in 0..self.kids.len() {
            self.tune_kid(i, floor, &mut sweep);
        }
        // Forget failures of processes that are gone (their numbers get reused).
        self.said.retain(|pid| seen.contains(pid));
        sweep
    }

    /// A quick look at the processes the last full look found (a few calls each):
    /// cheap enough to run several times a second.
    pub(crate) fn recheck(&mut self) -> Sweep {
        let mut sweep = Sweep::default();
        let floor = Guard::floor();
        self.kids.retain(|k| alive(k.proc.0));
        for i in 0..self.kids.len() {
            self.tune_kid(i, floor, &mut sweep);
        }
        sweep
    }
}

/// The calling thread's ID, with a message queue made for it (so pings can be
/// posted before its loop first waits).
pub(crate) fn this_thread_with_queue() -> u32 {
    let mut msg = MSG::default();
    // SAFETY: plain calls; PM_NOREMOVE leaves any message where it is.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    }
}

pub(crate) fn this_thread_id() -> u32 {
    // SAFETY: plain call.
    unsafe { GetCurrentThreadId() }
}

pub(crate) fn post_ping(thread_id: u32, seq: u64) -> bool {
    // SAFETY: posting a plain message with numbers only.
    unsafe {
        PostThreadMessageW(
            thread_id,
            crate::pump::WM_PING,
            WPARAM(seq as usize),
            LPARAM(0),
        )
    }
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;

    /// Slows a process down the way WebView2 does for a hidden page.
    fn throttle(pid: u32) {
        let p = open(
            pid,
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
        )
        .unwrap();
        let s = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        };
        // SAFETY: valid handle and buffer.
        unsafe {
            SetPriorityClass(p.0, IDLE_PRIORITY_CLASS).unwrap();
            SetProcessInformation(
                p.0,
                ProcessPowerThrottling,
                (&s as *const PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
            .unwrap();
        }
    }

    #[test]
    fn this_process_and_thread_leave_efficiency_mode() {
        keep_process_quick().unwrap();
        // SAFETY: plain call.
        let me = speed_of(unsafe { GetCurrentProcessId() }).unwrap();
        assert_eq!(me.efficiency, Efficiency::Off, "{me}");
        assert!(keep_thread_quick(Role::Window));
    }

    #[test]
    fn the_guard_brings_a_throttled_child_back() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // A child that just waits a few seconds, out of sight.
        let mut child = std::process::Command::new("ping")
            .args(["-n", "6", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        throttle(child.id());
        let slowed = speed_of(child.id()).unwrap();
        assert_eq!(slowed.class, Class::Idle);
        assert_eq!(slowed.efficiency, Efficiency::On);
        let mut g = Guard::new();
        let s = g.sweep();
        // SAFETY: plain call.
        let floor = class_of(unsafe { GetCurrentProcess() }).min(Class::Normal);
        let fixed = s.fixed.iter().find(|f| f.pid == child.id());
        assert!(fixed.is_some(), "{s:?}");
        let now = speed_of(child.id()).unwrap();
        assert!(now.quick(floor), "{now} (floor {floor:?})");
        assert!(
            s.line()
                .unwrap()
                .contains("was at idle priority, efficiency mode on")
        );
        // A second look finds nothing to do.
        assert!(g.sweep().fixed.iter().all(|f| f.pid != child.id()));
        // Slowed again: the quick look (no process list) brings it back too.
        throttle(child.id());
        let quick = g.recheck();
        assert!(quick.fixed.iter().any(|f| f.pid == child.id()), "{quick:?}");
        assert!(speed_of(child.id()).unwrap().quick(floor));
        let _ = child.kill();
        let _ = child.wait();
    }
}
