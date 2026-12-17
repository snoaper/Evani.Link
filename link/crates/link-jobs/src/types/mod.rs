//! Built-in job types: the allow-list compiled into each release (BUILD-PLAN M7).
//!
//! - `selftest.hash`, `selftest.sleep`, `selftest.gpu-info`: for tests and demos,
//!   run by the job host `evani-link-jobhost` (a fixed helper shipped with the app).
//! - `blender.render`: the first real type (D7 default, a Blender frame-range
//!   render). Present in every build; reported unavailable when Blender is missing.
//! - With the cargo feature `test-job-types` only: the misbehaving types the
//!   sandbox tests need (`test.*`). Never in a release build.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use crate::jobtype::{FoundTool, JobType, ToolLocations, ToolStatus, file_stamp, run_for_version};
use crate::runner::protocol::{self, HostLine};

pub mod blender;
pub mod selftest;
#[cfg(feature = "test-job-types")]
pub mod testonly;

/// The job host's tool name in the capability report.
pub const JOBHOST_TOOL: &str = "evani-link-jobhost";
/// The job host must report exactly this version (the app's own; SPEC 3.2).
pub const JOBHOST_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The type IDs every release build carries, sorted.
pub const RELEASE_TYPES: [&str; 4] = [
    blender::ID,
    selftest::GPU_INFO_ID,
    selftest::HASH_ID,
    selftest::SLEEP_ID,
];

/// The allow-list for this build.
pub fn builtin() -> Vec<Arc<dyn JobType>> {
    #[allow(unused_mut)]
    let mut v: Vec<Arc<dyn JobType>> = vec![
        Arc::new(selftest::Hash),
        Arc::new(selftest::Sleep),
        Arc::new(selftest::GpuInfo),
        Arc::new(blender::BlenderRender),
    ];
    #[cfg(feature = "test-job-types")]
    v.extend(testonly::all());
    v
}

type StampKey = (PathBuf, Option<(u64, SystemTime)>);

/// Find the job host and check its version (cached per file and modification time,
/// so several self-test types do not start it several times).
pub(crate) fn find_jobhost(locations: &ToolLocations) -> ToolStatus {
    static CACHE: OnceLock<Mutex<HashMap<StampKey, ToolStatus>>> = OnceLock::new();
    let Some(path) = locations.jobhost_path() else {
        return ToolStatus::Unavailable("The Evani.Link job helper could not be found.".into());
    };
    if !path.is_file() {
        return ToolStatus::Unavailable(
            "The Evani.Link job helper is missing from this installation.".into(),
        );
    }
    let key = (path.clone(), file_stamp(&path));
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(c) = cache.lock()
        && let Some(st) = c.get(&key)
    {
        return st.clone();
    }
    let st = check_jobhost(&path, key.1);
    if let Ok(mut c) = cache.lock() {
        c.insert(key, st.clone());
    }
    st
}

fn check_jobhost(path: &Path, stamp: Option<(u64, SystemTime)>) -> ToolStatus {
    let Some(out) = run_for_version(path, &["version"], Duration::from_secs(20)) else {
        return ToolStatus::Unavailable("The Evani.Link job helper did not start.".into());
    };
    let version = out.lines().find_map(|l| match protocol::parse(l) {
        Some(HostLine::Version(v)) => Some(v.to_string()),
        _ => None,
    });
    match version {
        Some(v) if v == JOBHOST_VERSION => ToolStatus::Ready(FoundTool {
            name: JOBHOST_TOOL.into(),
            version: v,
            path: path.to_path_buf(),
            blake3: None,
            stamp,
        }),
        Some(v) => ToolStatus::Unavailable(format!(
            "The Evani.Link job helper is version {v}, but this app is version {JOBHOST_VERSION}."
        )),
        None => ToolStatus::Unavailable(
            "The Evani.Link job helper did not say which version it is.".into(),
        ),
    }
}

/// Every plain file under `dir`, as `/`-separated paths relative to it, sorted.
pub(crate) fn list_inputs(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, d: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 64 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_dir() {
                walk(base, &p, depth + 1, out);
            } else if m.is_file()
                && let Ok(rel) = p.strip_prefix(base)
            {
                let parts: Option<Vec<&str>> =
                    rel.components().map(|c| c.as_os_str().to_str()).collect();
                if let Some(parts) = parts {
                    out.push(parts.join("/"));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, 0, &mut out);
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_types_are_exactly_the_built_in_ones() {
        let ids: Vec<&str> = builtin().iter().map(|t| t.id()).collect();
        for id in RELEASE_TYPES {
            assert!(ids.contains(&id), "{id} missing");
        }
        #[cfg(not(feature = "test-job-types"))]
        {
            let mut sorted = ids.clone();
            sorted.sort();
            assert_eq!(sorted, RELEASE_TYPES.to_vec());
            assert!(ids.iter().all(|i| !i.starts_with("test.")));
        }
    }

    #[test]
    fn no_type_takes_a_command_line_or_script() {
        use crate::jobtype::ParamKind;
        for t in builtin() {
            for p in t.params() {
                let n = p.name.to_ascii_lowercase();
                if t.id().starts_with("test.") {
                    continue;
                }
                assert!(
                    !(n.contains("command")
                        || n.contains("script")
                        || n.contains("shell")
                        || n == "args"),
                    "{}: parameter {} looks like a command line",
                    t.id(),
                    p.name
                );
                if let ParamKind::Text { max_len } = p.kind {
                    assert!(max_len <= 4096);
                }
            }
        }
    }
}
