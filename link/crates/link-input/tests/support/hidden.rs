//! Real-Windows tests that never touch the owner's desktop, mouse, keyboard or
//! clipboard.
//!
//! OLE drag and drop and the clipboard need a real Windows session, but a test must
//! not use the owner's. Windows keeps one clipboard per *window station*, and
//! windows live on a *desktop* of a station; the owner's are `WinSta0` and
//! `WinSta0\Default`. So each of these tests runs in a process of its own that is
//! started on another station and desktop from its first instruction:
//!
//! 1. The test, run normally (the parent), starts this same test program again as a
//!    **launcher**.
//! 2. The launcher makes this logon's own extra window station (Windows names it
//!    `Service-0x…$`; it is created on first use and is not visible), moves itself
//!    there, makes a desktop in it, and starts the test program a third time as the
//!    **worker**, with that station and desktop in its start-up information.
//! 3. The worker checks that its station is not `WinSta0` and only then runs the
//!    test's body. Its output goes to a file the parent prints.
//!
//! Nothing there is ever shown, no input is sent (`SendInput` does not work off the
//! input desktop, so tests call the objects directly), and a watchdog ends a worker
//! that hangs.
//!
//! Tests on that station share its clipboard, so they take [`clipboard_turn`]
//! first.

#![allow(dead_code)]

use std::{os::windows::process::CommandExt, time::Duration};

use windows::Win32::{
    Foundation::{CloseHandle, GENERIC_ALL, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS,
    },
    System::{
        StationsAndDesktops::{
            CloseDesktop, CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS,
            GetProcessWindowStation, GetUserObjectInformationW, SetProcessWindowStation, UOI_NAME,
        },
        Threading::{
            CREATE_NO_WINDOW, CreateMutexW, CreateProcessW, DETACHED_PROCESS, GetExitCodeProcess,
            INFINITE, PROCESS_INFORMATION, ReleaseMutex, STARTF_USESTDHANDLES, STARTUPINFOW,
            TerminateProcess, WaitForSingleObject,
        },
    },
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

const ROLE: &str = "EVANI_LINK_HIDDEN_ROLE";
const LOG: &str = "EVANI_LINK_HIDDEN_LOG";
/// Every right on a window station (`WINSTA_ALL_ACCESS`).
const STATION_ALL: u32 = 0x37F;

/// Runs `body` on a hidden desktop of another window station, in a process of its
/// own. `test` is the test's full path (`concat!(module_path!(), "::name")`);
/// `limit` is how long the body may take.
pub fn run(test: &str, limit: Duration, body: impl FnOnce()) {
    // The test program knows its tests without the crate's name in front.
    let name = test.split_once("::").map_or(test, |(_, rest)| rest);
    match std::env::var(ROLE).as_deref() {
        Ok("worker") => {
            assert_hidden();
            watchdog(limit);
            body();
        }
        Ok("launcher") => launcher(name, limit),
        _ => parent(name, limit),
    }
}

/// The name of the window station this process is on.
pub fn station_name() -> String {
    // SAFETY: plain calls; the buffer holds what is asked for.
    unsafe {
        let Ok(station) = GetProcessWindowStation() else {
            return String::new();
        };
        let mut buf = [0u16; 256];
        let mut need = 0u32;
        if GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut need),
        )
        .is_err()
        {
            return String::new();
        }
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }
}

/// Stops the test unless this process is off the owner's window station. Call it
/// before anything that touches a clipboard, a window or OLE.
pub fn assert_hidden() {
    let name = station_name();
    assert!(
        !name.is_empty() && !name.eq_ignore_ascii_case("WinSta0"),
        "this test must never run on the owner's own desktop (window station {name:?})"
    );
}

/// One test at a time on the hidden station's clipboard (it is shared by every
/// worker of this logon). Held until the returned guard is dropped.
pub fn clipboard_turn() -> ClipboardTurn {
    assert_hidden();
    // SAFETY: a named mutex, waited for and released by this thread.
    unsafe {
        let h = CreateMutexW(None, false, w!("Local\\EvaniLinkHiddenClipboardTest"))
            .expect("the clipboard test lock");
        let _ = WaitForSingleObject(h, 120_000);
        ClipboardTurn(h)
    }
}

pub struct ClipboardTurn(HANDLE);

impl Drop for ClipboardTurn {
    fn drop(&mut self) {
        // SAFETY: the mutex made in `clipboard_turn`, owned by this thread.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn watchdog(limit: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        eprintln!("hidden-desktop test: no result after {limit:?}; giving up");
        std::process::exit(98);
    });
}

fn parent(name: &str, limit: Duration) {
    let exe = std::env::current_exe().expect("the test program's path");
    let dir = tempfile::tempdir().expect("a folder for the log");
    let log = dir.path().join("worker.log");
    let mut child = std::process::Command::new(exe)
        // `--include-ignored`: a test marked `#[ignore]` that was asked for by
        // name must really run here, not pass by being skipped.
        .args([
            name,
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ROLE, "launcher")
        .env(LOG, &log)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .expect("the launcher starts");
    let end = std::time::Instant::now() + limit + Duration::from_secs(30);
    let status = loop {
        match child.try_wait().expect("the launcher can be waited for") {
            Some(s) => break Some(s),
            None if std::time::Instant::now() >= end => {
                let _ = child.kill();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let out = std::fs::read_to_string(&log).unwrap_or_default();
    if !out.trim().is_empty() {
        println!("--- on the hidden desktop ---\n{out}--- end ---");
    }
    match status {
        Some(s) if s.success() => {}
        Some(s) => panic!("the test failed on the hidden desktop ({s})"),
        None => panic!("the test on the hidden desktop didn't finish in time"),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn launcher(name: &str, limit: Duration) {
    let exe = std::env::current_exe().expect("the test program's path");
    let log = std::env::var(LOG).expect("the log's path");
    // SAFETY: Windows calls with valid, living arguments; every handle made here is
    // closed, and this process ends right after.
    let code = unsafe {
        // No name: Windows makes (or opens) this logon's own extra station. A
        // name of our own would need administrator rights.
        let station = CreateWindowStationW(PCWSTR::null(), 0, STATION_ALL, None)
            .expect("the hidden window station");
        SetProcessWindowStation(station).expect("moving to the hidden window station");
        let station_name = station_name();
        assert_hidden();
        let desk_name = format!("evani-link-test-{}", std::process::id());
        let desk = CreateDesktopW(
            &HSTRING::from(desk_name.as_str()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            GENERIC_ALL.0,
            None,
        )
        .expect("the hidden desktop");
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        let out = CreateFileW(
            &HSTRING::from(log.as_str()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(&sa),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .expect("the worker's log");
        let mut cmd = wide(&format!(
            "\"{}\" {name} --exact --include-ignored --nocapture --test-threads=1",
            exe.display()
        ));
        let mut desktop = wide(&format!("{station_name}\\{desk_name}"));
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdOutput: out,
            hStdError: out,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // The worker inherits this process's variables, with its role changed.
        std::env::set_var(ROLE, "worker");
        CreateProcessW(
            None,
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            DETACHED_PROCESS,
            None,
            None,
            &si,
            &mut pi,
        )
        .expect("the worker starts on the hidden desktop");
        let ms = (limit + Duration::from_secs(15))
            .as_millis()
            .min(u128::from(INFINITE - 1));
        let waited = WaitForSingleObject(pi.hProcess, ms as u32);
        if waited == WAIT_TIMEOUT || waited != WAIT_OBJECT_0 {
            let _ = TerminateProcess(pi.hProcess, 97);
            let _ = WaitForSingleObject(pi.hProcess, 5_000);
        }
        let mut code = 96u32;
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(out);
        let _ = CloseDesktop(desk);
        code
    };
    std::process::exit(code as i32);
}
