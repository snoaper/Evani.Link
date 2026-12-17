//! The macOS sandbox profile for jobs (BUILD-PLAN M7 "Sandbox, macOS": the job
//! starts under `sandbox-exec` with a generated profile; writes only in the job
//! folder and its temp, reads of the tool's bundle and the system).
//!
//! The profile text is fixed. Paths reach it only as `-D NAME=value` parameters,
//! read in the profile with `(param "NAME")`, so no path or peer-supplied text is
//! ever spliced into the profile. `sandbox-exec` is deprecated by Apple but still
//! works (BUILD-PLAN 8.2 risk); isolation also comes from the folder, the process
//! group and the limits.
//!
//! Kept free of macOS-only code so its unit tests run on every system.

use std::path::{Path, PathBuf};

/// Apple's sandbox launcher.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The profile. Later rules win over earlier ones in Apple's sandbox language.
pub const PROFILE: &str = r#"(version 1)
(allow default)

; Writes: only the job's writable folders, plus the null device.
(deny file-write*)
(allow file-write*
    (subpath (param "JOB_WORK"))
    (subpath (param "JOB_OUT"))
    (subpath (param "JOB_TMP"))
    (subpath (param "JOB_HOME"))
    (literal "/dev/null")
    (literal "/dev/zero")
    (literal "/dev/dtracehelper"))

; Reads: not the person's files, other volumes or other programs' temporary files.
; The system, the tool's bundle and the job's own folder stay readable.
(deny file-read*
    (subpath "/Users")
    (subpath "/Volumes")
    (subpath "/private/var/folders")
    (subpath "/private/tmp")
    (subpath "/private/var/root")
    (subpath "/Library/Keychains")
    (subpath "/Network"))
(allow file-read*
    (subpath (param "JOB_ROOT"))
    (subpath (param "JOB_IN"))
    (subpath (param "TOOL_ROOT")))
(allow file-read-metadata)

; Programs: only the tool's own and the system's.
(deny process-exec)
(allow process-exec
    (subpath (param "TOOL_ROOT"))
    (subpath "/usr/bin")
    (subpath "/bin")
    (subpath "/usr/libexec")
    (subpath "/System"))

; No network: a job works on its inputs only.
(deny network*)

; Signals only to the job's own processes.
(deny signal)
(allow signal (target same-sandbox))
"#;

/// The folders the profile's parameters name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDirs {
    pub job_root: PathBuf,
    pub inputs: PathBuf,
    pub work: PathBuf,
    pub out: PathBuf,
    pub tmp: PathBuf,
    pub home: PathBuf,
    pub tool_root: PathBuf,
}

/// The `-D NAME=value` pairs for `sandbox-exec`.
pub fn params(d: &ProfileDirs) -> Vec<(&'static str, &Path)> {
    vec![
        ("JOB_ROOT", d.job_root.as_path()),
        ("JOB_IN", d.inputs.as_path()),
        ("JOB_WORK", d.work.as_path()),
        ("JOB_OUT", d.out.as_path()),
        ("JOB_TMP", d.tmp.as_path()),
        ("JOB_HOME", d.home.as_path()),
        ("TOOL_ROOT", d.tool_root.as_path()),
    ]
}

/// The folder the profile lets the job read and run programs from: the nearest
/// `.app` bundle around the tool, else the tool's own folder.
pub fn tool_root(tool: &Path) -> PathBuf {
    for a in tool.ancestors().skip(1) {
        if a.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) {
            return a.to_path_buf();
        }
    }
    tool.parent().map(Path::to_path_buf).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_is_balanced_and_uses_every_parameter() {
        let mut depth = 0i32;
        let mut in_str = false;
        for c in PROFILE.chars() {
            match c {
                '"' => in_str = !in_str,
                '(' if !in_str => depth += 1,
                ')' if !in_str => {
                    depth -= 1;
                    assert!(depth >= 0);
                }
                _ => {}
            }
        }
        assert_eq!(depth, 0);
        assert!(!in_str);
        let d = ProfileDirs {
            job_root: "/j".into(),
            inputs: "/j/in".into(),
            work: "/j/work".into(),
            out: "/j/out".into(),
            tmp: "/j/tmp".into(),
            home: "/j/home".into(),
            tool_root: "/Applications/Blender.app".into(),
        };
        for (name, _) in params(&d) {
            assert!(PROFILE.contains(&format!("(param \"{name}\")")), "{name}");
        }
        // The only write rules name the job's folders and devices.
        assert!(PROFILE.contains("(deny file-write*)"));
        assert!(PROFILE.contains("(deny network*)"));
    }

    #[test]
    fn tool_root_is_the_app_bundle() {
        assert_eq!(
            tool_root(Path::new(
                "/Applications/Blender.app/Contents/MacOS/Blender"
            )),
            PathBuf::from("/Applications/Blender.app")
        );
        assert_eq!(
            tool_root(Path::new("/opt/evani/evani-link-jobhost")),
            PathBuf::from("/opt/evani")
        );
    }
}
