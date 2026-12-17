//! `evani-link-jobhost`: the fixed helper the built-in self-test job types run
//! inside the sandbox (BUILD-PLAN M7). It takes typed sub-commands, never a command
//! line or a script, and reports on standard output in the line protocol of
//! `link_jobs::runner::protocol` (`#evani progress|log|summary|pid|version ...`).
//!
//! ```text
//! evani-link-jobhost version
//! evani-link-jobhost hash --out FILE --base DIR --list FILE  BLAKE3 of each input (CPU);
//!                                                            the list holds NUL-ended paths
//!                                                            relative to DIR
//! evani-link-jobhost hash --out FILE --base DIR -- FILE...   the same for a few named files
//! evani-link-jobhost sleep --secs N                          N seconds, progress each second
//! evani-link-jobhost gpu-info --out FILE                     what the GPU back-end sees
//! ```
//!
//! Test-only behaviours, present only with the cargo feature `test-job-types` and
//! refused otherwise (exit code 64): `write-file --path P`, `alloc --mb N`,
//! `overrun [--quiet]`, `spawn-tree --depth D --secs N`, `echo-args --out FILE -- ARG...`,
//! `fill --mb N --dir DIR`.
//!
//! Exit codes: 0 done, 2 wrong use, 3 write denied (test), 4 input problem,
//! 5 out of memory (test), 64 test behaviour refused.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use link_jobs::runner::protocol;

const EXIT_USAGE: i32 = 2;
#[cfg_attr(not(feature = "test-job-types"), allow(dead_code))]
const EXIT_DENIED: i32 = 3;
const EXIT_INPUT: i32 = 4;
#[cfg_attr(not(feature = "test-job-types"), allow(dead_code))]
const EXIT_NO_MEMORY: i32 = 5;
#[cfg_attr(feature = "test-job-types", allow(dead_code))]
const EXIT_REFUSED: i32 = 64;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Parsed options: `--name value` pairs, flags, and everything after `--`.
struct Opts {
    named: HashMap<String, OsString>,
    flags: Vec<String>,
    rest: Vec<OsString>,
}

const FLAGS: &[&str] = &["--quiet"];

fn parse(args: &[OsString]) -> Result<Opts, String> {
    let mut o = Opts {
        named: HashMap::new(),
        flags: Vec::new(),
        rest: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            o.rest = args[i + 1..].to_vec();
            break;
        }
        let Some(name) = a.to_str().filter(|s| s.starts_with("--")) else {
            return Err(format!("Unexpected argument {a:?}."));
        };
        if FLAGS.contains(&name) {
            o.flags.push(name.to_string());
            i += 1;
            continue;
        }
        let Some(v) = args.get(i + 1) else {
            return Err(format!("The option {name} needs a value."));
        };
        o.named
            .insert(name.trim_start_matches("--").to_string(), v.clone());
        i += 2;
    }
    Ok(o)
}

impl Opts {
    fn path(&self, n: &str) -> Result<PathBuf, String> {
        self.named
            .get(n)
            .map(PathBuf::from)
            .ok_or_else(|| format!("The option --{n} is missing."))
    }
    fn num(&self, n: &str) -> Result<u64, String> {
        self.named
            .get(n)
            .and_then(|v| v.to_str())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| format!("The option --{n} needs a whole number."))
    }
    #[cfg_attr(not(feature = "test-job-types"), allow(dead_code))]
    fn flag(&self, n: &str) -> bool {
        self.flags.iter().any(|f| f == n)
    }
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(run(&args));
}

fn run(args: &[OsString]) -> i32 {
    let Some(cmd) = args.first().and_then(|a| a.to_str()) else {
        eprintln!("Usage: evani-link-jobhost <version|hash|sleep|gpu-info> [options]");
        return EXIT_USAGE;
    };
    let opts = match parse(&args[1..]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return EXIT_USAGE;
        }
    };
    let r = match cmd {
        "version" => {
            say(&protocol::version(VERSION));
            Ok(0)
        }
        "hash" => hash(&opts),
        "sleep" => sleep(&opts),
        "gpu-info" => gpu_info(&opts),
        "write-file" | "alloc" | "overrun" | "spawn-tree" | "echo-args" | "fill" => {
            test_behaviour(cmd, &opts)
        }
        other => Err(format!("Unknown command \"{other}\".")),
    };
    match r {
        Ok(code) => code,
        Err(e) => {
            say(&protocol::log(&e));
            eprintln!("{e}");
            EXIT_INPUT
        }
    }
}

fn rel_name(base: &Path, p: &Path) -> String {
    let rel = p.strip_prefix(base).unwrap_or(p);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Largest manifest read (a million long paths fit with room to spare).
const MAX_MANIFEST_BYTES: u64 = 256 << 20;

/// The input files named in a manifest: NUL-ended paths relative to `base`. Each
/// entry must pass the same plain-relative-path check as an input parameter, be a
/// plain file (not a link), and, with every link and junction resolved, still lie
/// inside `base`. Anything else refuses the whole job.
fn read_manifest(list: &Path, base: &Path) -> Result<Vec<PathBuf>, String> {
    let size = std::fs::metadata(list)
        .map_err(|e| format!("The job's list of input files can't be read ({e})."))?
        .len();
    if size > MAX_MANIFEST_BYTES {
        return Err("The job's list of input files is too large.".into());
    }
    let bytes = std::fs::read(list)
        .map_err(|e| format!("The job's list of input files can't be read ({e})."))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| "The job's list of input files is not valid text.".to_string())?;
    let real_base = std::fs::canonicalize(base)
        .map_err(|e| format!("The input folder can't be opened ({e})."))?;
    let mut files = Vec::new();
    // Folders already resolved and found inside `base` (a link or junction can only
    // sit on a folder here: the file itself must be a plain file).
    let mut inside: HashMap<PathBuf, bool> = HashMap::new();
    let mut entries = text.split('\0').collect::<Vec<_>>();
    // Every entry is NUL-ended, so the last piece is empty (or the list is).
    if entries.pop().is_some_and(|tail| !tail.is_empty()) {
        return Err("The job's list of input files is cut short.".into());
    }
    for rel in entries {
        link_jobs::jobtype::check_input_path("file", rel).map_err(|_| {
            let shown: String = rel.chars().take(200).collect();
            format!("The job's list names a file outside its input folder ({shown:?}).")
        })?;
        let p = base.join(rel);
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_file() => {}
            Ok(_) => return Err(format!("The input \"{rel}\" is not a plain file.")),
            Err(e) => return Err(format!("The input \"{rel}\" can't be read ({e}).")),
        }
        let parent = p.parent().unwrap_or(base).to_path_buf();
        let ok = match inside.get(&parent) {
            Some(&ok) => ok,
            None => {
                let real = std::fs::canonicalize(&parent)
                    .map_err(|e| format!("The input \"{rel}\" can't be read ({e})."))?;
                let ok = real.starts_with(&real_base);
                inside.insert(parent, ok);
                ok
            }
        };
        if !ok {
            return Err(format!(
                "The input \"{rel}\" leads outside the job's input folder."
            ));
        }
        files.push(p);
    }
    Ok(files)
}

fn hash(o: &Opts) -> Result<i32, String> {
    let out = o.path("out")?;
    let base = o.path("base")?;
    let files: Vec<PathBuf> = match o.named.get("list") {
        Some(list) => {
            if !o.rest.is_empty() {
                return Err("Give the input files either in a list or after --, not both.".into());
            }
            read_manifest(Path::new(list), &base)?
        }
        None => o.rest.iter().map(PathBuf::from).collect(),
    };
    let mut total = 0u64;
    for f in &files {
        total += std::fs::metadata(f)
            .map_err(|e| format!("The input {} can't be read ({e}).", f.display()))?
            .len();
    }
    let mut lines = String::new();
    let mut done = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    let mut last = Instant::now();
    for f in &files {
        let mut file = std::fs::File::open(f)
            .map_err(|e| format!("The input {} can't be opened ({e}).", f.display()))?;
        let mut h = blake3::Hasher::new();
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("The input {} can't be read ({e}).", f.display()))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            done += n as u64;
            if last.elapsed() >= Duration::from_millis(250) {
                last = Instant::now();
                let permille = done.saturating_mul(1000).checked_div(total).unwrap_or(0);
                say(&protocol::progress(permille as u16, &rel_name(&base, f)));
            }
        }
        let name = rel_name(&base, f);
        lines.push_str(&format!("{}  {}\n", h.finalize().to_hex(), name));
    }
    std::fs::write(&out, &lines).map_err(|e| format!("The result can't be written ({e})."))?;
    say(&protocol::progress(1000, "done"));
    say(&protocol::summary(&format!(
        "Hashed {} file{} ({} bytes).",
        files.len(),
        if files.len() == 1 { "" } else { "s" },
        total
    )));
    Ok(0)
}

fn sleep(o: &Opts) -> Result<i32, String> {
    let secs = o.num("secs")?;
    for i in 0..secs {
        say(&protocol::progress(
            (i * 1000 / secs.max(1)) as u16,
            &format!("Second {} of {secs}", i + 1),
        ));
        std::thread::sleep(Duration::from_secs(1));
    }
    say(&protocol::progress(1000, "done"));
    say(&protocol::summary(&format!("Waited {secs} seconds.")));
    Ok(0)
}

fn gpu_info(o: &Opts) -> Result<i32, String> {
    let out = o.path("out")?;
    let report = gpu::report();
    let text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
    std::fs::write(&out, text).map_err(|e| format!("The result can't be written ({e})."))?;
    let backend = report
        .get("backend")
        .and_then(|b| b.as_str())
        .unwrap_or("none")
        .to_string();
    let first = report
        .get("devices")
        .and_then(|d| d.get(0))
        .and_then(|d| d.get("name"))
        .and_then(|n| n.as_str())
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    say(&protocol::summary(&format!(
        "Graphics back-end: {backend}{first}."
    )));
    Ok(0)
}

#[cfg(windows)]
mod gpu {
    use serde_json::{Value, json};

    pub fn report() -> Value {
        let nvml = match nvml_wrapper::Nvml::init() {
            Ok(n) => n,
            Err(e) => {
                return json!({ "backend": "none", "reason": format!("NVIDIA's driver library is not available ({e}).") });
            }
        };
        let driver = nvml.sys_driver_version().unwrap_or_default();
        let cuda = nvml
            .sys_cuda_driver_version()
            .map(|v| format!("{}.{}", v / 1000, (v % 1000) / 10))
            .unwrap_or_default();
        let mut devices = Vec::new();
        for i in 0..nvml.device_count().unwrap_or(0) {
            let Ok(d) = nvml.device_by_index(i) else {
                continue;
            };
            let mem = d.memory_info().ok();
            devices.push(json!({
                "name": d.name().unwrap_or_default(),
                "vram_bytes": mem.as_ref().map(|m| m.total).unwrap_or(0),
                "free_bytes": mem.as_ref().map(|m| m.free).unwrap_or(0),
            }));
        }
        let backend = if devices.is_empty() { "none" } else { "CUDA" };
        json!({ "backend": backend, "driver": driver, "cuda": cuda, "devices": devices })
    }
}

#[cfg(target_os = "macos")]
mod gpu {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;
    use serde_json::{Value, json};

    #[link(name = "Metal", kind = "framework")]
    unsafe extern "C" {
        fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
    }
    // A command-line program only gets a Metal device when CoreGraphics is linked.
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {}

    pub fn report() -> Value {
        // SAFETY: returns a +1 retained MTLDevice, or nil (the "Create" rule).
        let Some(dev) =
            (unsafe { Retained::<AnyObject>::from_raw(MTLCreateSystemDefaultDevice()) })
        else {
            return json!({ "backend": "none", "reason": "No Metal device is available." });
        };
        // SAFETY: `name`, `recommendedMaxWorkingSetSize` and `hasUnifiedMemory` are
        // MTLDevice properties with these return types.
        let name: Retained<NSString> = unsafe { msg_send![&*dev, name] };
        let working_set: usize = unsafe { msg_send![&*dev, recommendedMaxWorkingSetSize] };
        let unified: bool = unsafe { msg_send![&*dev, hasUnifiedMemory] };
        json!({
            "backend": "Metal",
            "devices": [{
                "name": name.to_string(),
                "vram_bytes": working_set as u64,
                "unified_memory": unified,
            }],
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod gpu {
    use serde_json::{Value, json};
    pub fn report() -> Value {
        json!({ "backend": "none", "reason": "This system has no supported graphics back-end." })
    }
}

#[cfg(not(feature = "test-job-types"))]
fn test_behaviour(cmd: &str, _o: &Opts) -> Result<i32, String> {
    let msg = format!("This helper was built without test behaviours, so it refused \"{cmd}\".");
    say(&protocol::log(&msg));
    eprintln!("{msg}");
    Ok(EXIT_REFUSED)
}

#[cfg(feature = "test-job-types")]
fn test_behaviour(cmd: &str, o: &Opts) -> Result<i32, String> {
    match cmd {
        "write-file" => {
            let p = o.path("path")?;
            let r = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&p)
                .and_then(|mut f| f.write_all(b"evani sandbox test\n"));
            match r {
                Ok(()) => {
                    say(&protocol::summary(&format!("written {}", p.display())));
                    Ok(0)
                }
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    say(&protocol::summary(&format!("denied {}: {e}", p.display())));
                    Ok(EXIT_DENIED)
                }
                Err(e) => {
                    say(&protocol::summary(&format!("failed {}: {e}", p.display())));
                    Ok(EXIT_INPUT)
                }
            }
        }
        "alloc" => {
            let mb = o.num("mb")? as usize;
            let step = 16usize;
            let mut held: Vec<Vec<u8>> = Vec::new();
            let mut got = 0usize;
            while got < mb {
                let mut v: Vec<u8> = Vec::new();
                if v.try_reserve_exact(step << 20).is_err() {
                    say(&protocol::log(&format!("allocation failed after {got} MB")));
                    return Ok(EXIT_NO_MEMORY);
                }
                v.extend(std::iter::repeat_n(1u8, step << 20));
                held.push(v);
                got += step;
                say(&protocol::progress(
                    (got * 1000 / mb.max(1)).min(1000) as u16,
                    &format!("{got} MB"),
                ));
                std::thread::sleep(Duration::from_millis(20));
            }
            say(&protocol::log(&format!("holding {got} MB")));
            std::thread::sleep(Duration::from_secs(30));
            drop(held);
            Ok(0)
        }
        "overrun" => {
            let quiet = o.flag("--quiet");
            loop {
                if !quiet {
                    say(&protocol::log("still running"));
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        "spawn-tree" => {
            let depth = o.num("depth")?;
            let secs = o.num("secs")?;
            let role = match depth {
                0 => "grandchild",
                1 => "child",
                _ => "root",
            };
            say(&protocol::pid(std::process::id(), role));
            if depth == 0 {
                std::thread::sleep(Duration::from_secs(secs));
                return Ok(0);
            }
            let exe = std::env::current_exe().map_err(|e| format!("Can't find myself ({e})."))?;
            let mut child = std::process::Command::new(exe)
                .args([
                    "spawn-tree",
                    "--depth",
                    &(depth - 1).to_string(),
                    "--secs",
                    &secs.to_string(),
                ])
                .spawn()
                .map_err(|e| format!("Can't start a child ({e})."))?;
            let st = child.wait().map_err(|e| format!("Lost the child ({e})."))?;
            Ok(st.code().unwrap_or(1))
        }
        "echo-args" => {
            let out = o.path("out")?;
            let rest: Vec<String> = o
                .rest
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let raw: Vec<String> = std::env::args_os()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let v = serde_json::json!({ "rest": rest, "raw": raw });
            std::fs::write(&out, v.to_string())
                .map_err(|e| format!("The result can't be written ({e})."))?;
            say(&protocol::summary(&format!(
                "received {} arguments",
                rest.len()
            )));
            Ok(0)
        }
        "fill" => {
            let mb = o.num("mb")?;
            let dir = o.path("dir")?;
            let mut f = std::fs::File::create(dir.join("fill.bin"))
                .map_err(|e| format!("Can't create the file ({e})."))?;
            let block = vec![7u8; 1 << 20];
            for i in 0..mb {
                f.write_all(&block)
                    .map_err(|e| format!("Can't write ({e})."))?;
                let _ = f.flush();
                say(&protocol::progress(((i + 1) * 1000 / mb.max(1)) as u16, ""));
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_secs(30));
            Ok(0)
        }
        _ => Err(format!("Unknown command \"{cmd}\".")),
    }
}
