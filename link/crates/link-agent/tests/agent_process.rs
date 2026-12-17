//! BUILD-PLAN M3 checks 1, 2, 3 and 5 with the built `evani-link-agent` running as
//! its own process. Each test uses a fresh settings folder under the project's
//! `.evani/tmp/link-agent/` (deleted afterwards), a unique Run value name, and stops
//! every agent it started. Nothing here signs out, sleeps or changes this PC.

use std::{
    io::Read,
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use link_agent::{
    autostart::{self, RunState},
    logs,
    paths::AgentDirs,
    settings::{OpenRequest, SETTINGS_FILE, SettingsStore},
    stop::{self, StopRequest},
};

const AGENT: &str = env!("CARGO_BIN_EXE_evani-link-agent");
const START_LIMIT: Duration = Duration::from_secs(30);
const STOP_LIMIT: Duration = Duration::from_secs(15);
/// Loopback only, no introductions server, no local discovery: the agent's link
/// layer never leaves this PC in these tests.
/// No tray either: with `--autostart` the agent starts the tray program when it sits
/// next to it, as it does after a workspace build, and a tray starts a stopped agent
/// again.
const TEST_ENV: [(&str, &str); 3] = [
    ("EVANI_LINK_TEST_BIND", "127.0.0.1:0"),
    ("EVANI_LINK_INTRODUCTIONS", "off"),
    ("EVANI_LINK_TEST_NO_TRAY", "1"),
];

fn test_dir() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join(".evani")
        .join("tmp")
        .join("link-agent");
    std::fs::create_dir_all(&root).expect("create the test folder");
    tempfile::Builder::new()
        .prefix("proc-")
        .tempdir_in(root)
        .expect("create a temporary test folder")
}

fn wait_for(limit: Duration, mut ok: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if ok() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let mut status = None;
    wait_for(limit, || {
        status = child.try_wait().ok().flatten();
        status.is_some()
    });
    status
}

/// An agent this test started. Stopped (and only if that fails, killed) on drop.
struct AgentProc {
    child: Child,
    dirs: AgentDirs,
}

impl AgentProc {
    fn start(dirs: &AgentDirs, extra: &[&str]) -> Self {
        let child = Command::new(AGENT)
            .envs(TEST_ENV)
            .arg("--config-dir")
            .arg(&dirs.settings)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the agent");
        AgentProc {
            child,
            dirs: dirs.clone(),
        }
    }

    fn wait_running(&self) {
        let pid = self.child.id();
        assert!(
            wait_for(START_LIMIT, || matches!(
                autostart::run_state(&self.dirs),
                RunState::Running { pid: p, .. } if p == pid
            )),
            "the agent should report itself running within {START_LIMIT:?}"
        );
    }

    fn stop(&mut self) -> ExitStatus {
        assert_eq!(stop::request_stop(&self.dirs).unwrap(), StopRequest::Sent);
        wait_exit(&mut self.child, STOP_LIMIT).expect("the agent stops when asked")
    }
}

impl Drop for AgentProc {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = stop::request_stop(&self.dirs);
            if wait_exit(&mut self.child, STOP_LIMIT).is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        // The agent's device key and seal live in the key store, scoped to this
        // test folder: remove them so no test leaves anything behind.
        let _ = link_agent::product::forget_secrets(&self.dirs.settings);
    }
}

fn all_logs(dirs: &AgentDirs) -> String {
    let mut out = String::new();
    for f in logs::list_files(&dirs.logs, logs::LOG_PREFIX, logs::LOG_EXT) {
        out.push_str(&std::fs::read_to_string(&f.path).unwrap_or_default());
    }
    out
}

fn open_to_jobs_on_disk(dirs: &AgentDirs) -> bool {
    let text = std::fs::read_to_string(dirs.settings.join(SETTINGS_FILE)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["open_to_jobs"].as_bool().unwrap()
}

/// BUILD-PLAN M3 check 2: a second agent with the same settings folder exits with
/// the plain message (exit code 3) and logs it; the first keeps running.
#[test]
fn check2_second_instance_exits_with_plain_message_first_keeps_running() {
    let t = test_dir();
    let dirs = AgentDirs::under(t.path());
    let mut first = AgentProc::start(&dirs, &[]);
    first.wait_running();

    let mut second = Command::new(AGENT)
        .envs(TEST_ENV)
        .arg("--config-dir")
        .arg(t.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_exit(&mut second, STOP_LIMIT).expect("the second agent exits by itself");
    let mut err = String::new();
    second
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert_eq!(status.code(), Some(3));
    assert_eq!(err.trim(), "Evani.Link is already running.");

    assert!(
        first.child.try_wait().unwrap().is_none(),
        "the first keeps running"
    );
    assert!(matches!(
        autostart::run_state(&dirs),
        RunState::Running { pid, .. } if pid == first.child.id()
    ));
    assert!(
        all_logs(&dirs).contains("Evani.Link is already running. This second start"),
        "the second start is noted in the log"
    );
    assert!(first.stop().success());
}

/// The settings folder's own files (not `run` and `logs`, which change by the second),
/// by name, with their bytes: what "one identity" is made of.
fn identity_files(dirs: &AgentDirs) -> std::collections::BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(&dirs.settings)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

/// A second agent that names the same settings folder another way (another letter case
/// on Windows, a `.` in the path, or the environment variable instead of `--config-dir`)
/// is still refused, and it leaves the first one's identity files exactly as they were.
#[test]
fn second_agent_on_same_folder_spelled_another_way_is_refused_and_changes_nothing() {
    let t = test_dir();
    let dirs = AgentDirs::under(t.path());
    let mut first = AgentProc::start(&dirs, &[]);
    first.wait_running();
    // The API files are written a moment after the heartbeat: wait for them, so the
    // snapshot is of a settled folder.
    assert!(
        wait_for(START_LIMIT, || {
            dirs.settings.join("api-endpoint.json").is_file()
                && dirs.settings.join("api-token").is_file()
        }),
        "the first agent wrote its API files"
    );
    let before = identity_files(&dirs);
    assert!(!before.is_empty(), "the first agent wrote its settings");

    let dotted = t.path().join(".");
    let spellings: Vec<(&str, std::path::PathBuf, bool)> = vec![
        ("a dot in the path", dotted, false),
        ("the environment variable", t.path().to_path_buf(), true),
        #[cfg(windows)]
        (
            "another letter case",
            std::path::PathBuf::from(t.path().to_string_lossy().to_uppercase()),
            false,
        ),
    ];
    for (what, path, by_env) in spellings {
        let mut cmd = Command::new(AGENT);
        cmd.envs(TEST_ENV);
        if by_env {
            cmd.env("EVANI_LINK_CONFIG_DIR", &path);
        } else {
            cmd.arg("--config-dir").arg(&path);
        }
        let mut second = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let status = wait_exit(&mut second, STOP_LIMIT).expect("the second agent exits by itself");
        let mut err = String::new();
        second
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert_eq!(status.code(), Some(3), "{what}");
        assert_eq!(err.trim(), "Evani.Link is already running.", "{what}");
    }

    assert_eq!(identity_files(&dirs), before, "one identity, untouched");
    assert!(
        first.child.try_wait().unwrap().is_none(),
        "the first keeps running"
    );
    assert!(first.stop().success());
}

/// BUILD-PLAN M3 check 3 (agent-process half): `--simulate-sleep 1` runs the sleep
/// and wake paths through the platform callback, and the agent's event loop logs
/// Suspend and then Resume. The loopback peer that sees `Goodbye (sleeping)` is added
/// by the lead after M2.
#[test]
fn check3_simulate_sleep_flag_runs_sleep_then_wake() {
    let t = test_dir();
    let dirs = AgentDirs::under(t.path());
    let mut agent = AgentProc::start(&dirs, &["--simulate-sleep", "1"]);
    agent.wait_running();
    let woke = wait_for(START_LIMIT, || {
        all_logs(&dirs).contains("The computer woke up.")
    });
    assert!(woke, "the wake is logged: {}", all_logs(&dirs));
    let log = all_logs(&dirs);
    let hook = log
        .find("Test hook: simulating a sleep of 1 s.")
        .expect("hook line");
    let slept = log
        .find("The computer is going to sleep.")
        .expect("sleep line");
    let woke = log.find("The computer woke up.").expect("wake line");
    assert!(
        hook < slept && slept < woke,
        "order: hook, sleep, wake\n{log}"
    );
    assert!(
        log.contains("event=\"suspend\"") || log.contains("event=suspend"),
        "{log}"
    );
    assert!(agent.stop().success());
    assert!(all_logs(&dirs).contains("Evani.Link agent stopped."));
}

/// BUILD-PLAN M3 check 5 (agent-process half): "Open to jobs" is off after the first
/// start; turned on through the local function, it survives an agent restart. The
/// "no message from a peer can change it" half is link-proto's test
/// `msg::tests::no_message_sets_the_other_computers_open_state`.
#[test]
fn check5_open_to_jobs_off_at_first_start_and_survives_restart() {
    let t = test_dir();
    let dirs = AgentDirs::under(t.path());

    let mut a = AgentProc::start(&dirs, &[]);
    a.wait_running();
    assert!(!open_to_jobs_on_disk(&dirs), "off after the first start");
    assert!(a.stop().success());
    drop(a);
    assert!(all_logs(&dirs).contains("First start: Open to jobs is off."));

    // The local function the API (M4) calls; Premium checked by the caller.
    let (mut s, _) = SettingsStore::load(&dirs).unwrap();
    s.set_open(
        OpenRequest {
            open: true,
            conditions: None,
        },
        true,
    )
    .unwrap();
    drop(s);

    let mut b = AgentProc::start(&dirs, &[]);
    b.wait_running();
    assert!(b.stop().success());
    assert!(open_to_jobs_on_disk(&dirs), "still on after a restart");
    assert!(all_logs(&dirs).contains("open_to_jobs=true"));
}

#[test]
fn bad_option_exits_with_code_2_and_a_sentence() {
    let out = Command::new(AGENT)
        .arg("--no-such-option")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "The agent doesn't know the option --no-such-option. Use --help to see the options."
    );
    let out = Command::new(AGENT).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("evani-link-agent {}", link_agent::VERSION)
    );
}

#[cfg(windows)]
mod windows_only {
    use std::{
        ffi::{OsStr, c_void},
        path::Path,
    };

    use link_agent::autostart::{
        AutostartEntry, AutostartState, RUN_KEY, StopOutcome, UninstallOptions,
    };
    use windows::{
        Win32::{
            Foundation::{ERROR_SUCCESS, HLOCAL, HWND, LPARAM, LocalFree},
            System::Registry::{
                HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
            },
            UI::{
                Shell::CommandLineToArgvW,
                WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible},
            },
        },
        core::{BOOL, HSTRING},
    };

    use super::*;

    /// Reads a Run value straight from the registry (not through the crate).
    fn read_run_value(name: &str) -> Option<String> {
        let (k, n) = (HSTRING::from(RUN_KEY), HSTRING::from(name));
        let mut buf = vec![0u16; 4096];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `len` writable bytes.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &k,
                &n,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let units = (len as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..units]))
    }

    /// Removes the test's Run value even if the test fails half-way.
    struct RunValueCleanup(String);
    impl Drop for RunValueCleanup {
        fn drop(&mut self) {
            // SAFETY: plain registry call.
            unsafe {
                let _ = RegDeleteKeyValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(RUN_KEY),
                    &HSTRING::from(self.0.as_str()),
                );
            }
        }
    }

    /// Splits a command line the way Windows does when it starts the Run entry.
    fn split_command_line(line: &str) -> Vec<String> {
        let mut n = 0i32;
        // SAFETY: valid string; the result is freed below.
        let argv = unsafe { CommandLineToArgvW(&HSTRING::from(line), &mut n) };
        assert!(!argv.is_null());
        let mut out = Vec::new();
        for i in 0..n as usize {
            // SAFETY: argv has n entries.
            out.push(unsafe { (*argv.add(i)).to_string() }.unwrap());
        }
        // SAFETY: argv came from CommandLineToArgvW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(argv.cast())));
        }
        out
    }

    /// The PE header's subsystem field: 2 is a GUI program (no console window),
    /// 3 a console program.
    fn pe_subsystem(exe: &str) -> u16 {
        let b = std::fs::read(exe).unwrap();
        let pe = u32::from_le_bytes(b[0x3c..0x40].try_into().unwrap()) as usize;
        assert_eq!(&b[pe..pe + 4], b"PE\0\0");
        let off = pe + 24 + 68;
        u16::from_le_bytes([b[off], b[off + 1]])
    }

    /// Visible top-level windows owned by a process.
    fn visible_windows_of(pid: u32) -> usize {
        struct Find {
            pid: u32,
            count: usize,
        }
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: lparam is the &mut Find passed below, alive for EnumWindows.
            let f = unsafe { &mut *(lparam.0 as *mut Find) };
            let mut owner = 0u32;
            // SAFETY: plain queries on a window handle Windows gave us.
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut owner));
                if owner == f.pid && IsWindowVisible(hwnd).as_bool() {
                    f.count += 1;
                }
            }
            BOOL(1)
        }
        let mut f = Find { pid, count: 0 };
        // SAFETY: the callback only touches `f` during the call.
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM((&raw mut f) as *mut c_void as isize));
        }
        f.count
    }

    /// BUILD-PLAN M3 check 1: `install` writes the Run entry (a unique test name,
    /// read back from the registry by this test); starting that entry's command by
    /// hand runs the agent with no window; `status` reports it; `uninstall` removes
    /// the entry and stops the agent. Nobody signs out of this shared PC.
    #[test]
    fn check1_install_run_entry_start_hidden_status_uninstall() {
        let t = test_dir();
        let dirs = AgentDirs::under(t.path());
        let name = format!(
            "Evani.Link.test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let _cleanup = RunValueCleanup(name.clone());
        let entry = AutostartEntry::named(&name, PathBuf::from(AGENT)).with_config_dir(t.path());

        // Install: the Run value is there, as the test reads it from the registry.
        let written = autostart::install(&entry).unwrap();
        let in_registry = read_run_value(&name).expect("the Run value exists");
        assert_eq!(in_registry, written);
        assert!(in_registry.starts_with(&format!("\"{AGENT}\" --autostart --config-dir ")));

        // Start the entry's command by hand, as Windows would at sign-in.
        let argv = split_command_line(&in_registry);
        assert_eq!(Path::new(&argv[0]), Path::new(AGENT));
        let child = Command::new(&argv[0])
            .envs(TEST_ENV)
            .args(argv[1..].iter().map(OsStr::new))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut agent = AgentProc {
            child,
            dirs: dirs.clone(),
        };
        agent.wait_running();

        // No window: a GUI-subsystem program (never gets a console) with no visible
        // window of its own.
        assert_eq!(pe_subsystem(AGENT), 2, "IMAGE_SUBSYSTEM_WINDOWS_GUI");
        assert_eq!(visible_windows_of(agent.child.id()), 0);

        // Status reports it.
        let st = autostart::status(&entry, &dirs).unwrap();
        assert!(matches!(st.autostart, AutostartState::On { .. }), "{st:?}");
        match &st.run {
            RunState::Running { pid, version, .. } => {
                assert_eq!(*pid, agent.child.id());
                assert_eq!(version, link_agent::VERSION);
            }
            other => panic!("expected running, got {other:?}"),
        }
        assert!(
            st.to_string()
                .starts_with("Evani.Link is running (version ")
        );
        assert!(st.to_string().ends_with("It starts when you sign in."));

        // Uninstall: the entry goes and the agent stops; data is kept.
        let report = autostart::uninstall(&entry, &dirs, UninstallOptions::default()).unwrap();
        assert!(report.entry_removed);
        assert_eq!(report.stop, StopOutcome::Stopped);
        assert_eq!(read_run_value(&name), None, "the Run value is gone");
        let status = wait_exit(&mut agent.child, STOP_LIMIT).expect("the agent exited");
        assert!(status.success(), "{status:?}");
        assert!(dirs.settings.join(SETTINGS_FILE).is_file(), "data kept");
        assert!(!dirs.heartbeat_file().exists(), "heartbeat removed");
        let after = autostart::status(&entry, &dirs).unwrap();
        assert_eq!(after.run, RunState::NotRunning);
        assert_eq!(after.autostart, AutostartState::Off);
    }
}
