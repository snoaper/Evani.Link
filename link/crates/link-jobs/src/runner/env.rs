//! The job's cleaned environment (BUILD-PLAN M7: "a cleaned environment (no
//! secrets)"; SPEC 7.1 "Credentials leak").
//!
//! Nothing is inherited by default. A short allow-list of system variables is
//! copied; `PATH` is rebuilt from system folders and the tool's own folder; the
//! temporary and settings folders point into the job folder. A job type may add
//! variables its own code builds (never values from the peer).

use std::ffi::{OsStr, OsString};
use std::path::Path;

use link_proto::JobId;

use super::folder::JobFolder;

/// System variables copied as they are when present (Windows; names compared
/// without regard to case).
#[cfg(windows)]
const COPY: &[&str] = &[
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_IDENTIFIER",
    "PROCESSOR_LEVEL",
    "PROCESSOR_REVISION",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "ProgramData",
    "ALLUSERSPROFILE",
    "DriverData",
];

/// System variables copied as they are when present (macOS and other systems).
#[cfg(not(windows))]
const COPY: &[&str] = &["LANG", "LC_ALL", "LC_CTYPE", "TZ"];

/// Names the runner sets itself; a job type cannot override them.
const RESERVED: &[&str] = &[
    "PATH",
    "TEMP",
    "TMP",
    "TMPDIR",
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "EVANI_LINK_JOB",
];

/// Why a job type's extra variable was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("The job type asked for an environment variable \"{0}\" that is not allowed.")]
pub struct EnvError(pub String);

fn name_ok(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !n.as_bytes()[0].is_ascii_digit()
        && !RESERVED.iter().any(|r| r.eq_ignore_ascii_case(n))
}

/// Build the job's environment from `source` (normally `std::env::vars_os()`).
pub fn build(
    source: impl IntoIterator<Item = (OsString, OsString)>,
    folder: &JobFolder,
    tool_dir: &Path,
    job: JobId,
    extra: &[(String, OsString)],
) -> Result<Vec<(OsString, OsString)>, EnvError> {
    let mut out: Vec<(OsString, OsString)> = Vec::new();
    let mut system_root: Option<OsString> = None;
    for (k, v) in source {
        let Some(name) = k.to_str() else { continue };
        if let Some(keep) = COPY.iter().find(|c| c.eq_ignore_ascii_case(name)) {
            if keep.eq_ignore_ascii_case("SystemRoot") {
                system_root = Some(v.clone());
            }
            if !out.iter().any(|(n, _)| eq_name(n, keep)) {
                out.push(((*keep).into(), v));
            }
        }
    }

    let home = folder.home();
    let tmp = folder.temp();
    let mut path = OsString::new();
    #[cfg(windows)]
    {
        let root = system_root.unwrap_or_else(|| "C:\\Windows".into());
        let root = Path::new(&root);
        for p in [
            root.join("System32"),
            root.to_path_buf(),
            root.join("System32").join("Wbem"),
        ] {
            path.push(p.as_os_str());
            path.push(";");
        }
        path.push(tool_dir.as_os_str());
        out.push(("TEMP".into(), tmp.clone().into()));
        out.push(("TMP".into(), tmp.into()));
        out.push(("USERPROFILE".into(), home.clone().into()));
        out.push((
            "APPDATA".into(),
            home.join("AppData").join("Roaming").into(),
        ));
        out.push((
            "LOCALAPPDATA".into(),
            home.join("AppData").join("Local").into(),
        ));
    }
    #[cfg(not(windows))]
    {
        let _ = system_root;
        path.push("/usr/bin:/bin:/usr/sbin:/sbin:");
        path.push(tool_dir.as_os_str());
        let mut t = tmp.into_os_string();
        t.push("/");
        out.push(("TMPDIR".into(), t));
        if !out.iter().any(|(n, _)| eq_name(n, "LANG")) {
            out.push(("LANG".into(), "en_US.UTF-8".into()));
        }
    }
    out.push(("PATH".into(), path));
    out.push(("HOME".into(), home.into()));
    out.push(("EVANI_LINK_JOB".into(), job.hex().into()));

    for (k, v) in extra {
        if !name_ok(k) {
            return Err(EnvError(k.chars().take(64).collect()));
        }
        out.retain(|(n, _)| !eq_name(n, k));
        out.push((k.into(), v.clone()));
    }
    // Windows wants the block sorted by name without regard to case.
    out.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    Ok(out)
}

fn eq_name(a: &OsStr, b: &str) -> bool {
    a.to_str().is_some_and(|a| a.eq_ignore_ascii_case(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src() -> Vec<(OsString, OsString)> {
        [
            ("SYSTEMROOT", "C:\\Windows"),
            ("windir", "C:\\Windows"),
            ("PATH", "C:\\Users\\me\\bin;C:\\Windows"),
            ("USERNAME", "me"),
            ("GITHUB_TOKEN", "ghp_secret"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
            ("OPENAI_API_KEY", "sk-secret"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("LANG", "fr_FR.UTF-8"),
            ("HOME", "/Users/me"),
            ("TEMP", "C:\\Users\\me\\AppData\\Local\\Temp"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
    }

    #[test]
    fn secrets_and_user_paths_are_not_passed() {
        let f = JobFolder::at("/jobs/abc".into());
        let env = build(src(), &f, Path::new("/tools/x"), JobId([3; 16]), &[]).unwrap();
        let all: String = env
            .iter()
            .map(|(k, v)| format!("{}={}\n", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        for bad in ["secret", "USERNAME", "Users\\me", "/Users/me"] {
            assert!(!all.contains(bad), "{bad} leaked:\n{all}");
        }
        assert!(all.contains("EVANI_LINK_JOB=0303"));
        let get = |n: &str| {
            env.iter()
                .find(|(k, _)| eq_name(k, n))
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };
        assert!(get("HOME").unwrap().contains("abc"));
        assert!(get("PATH").unwrap().contains("tools"));
        #[cfg(windows)]
        {
            assert!(get("TEMP").unwrap().contains("abc"));
            assert!(get("APPDATA").unwrap().contains("abc"));
            assert!(get("LOCALAPPDATA").unwrap().contains("abc"));
            assert_eq!(get("SystemRoot").as_deref(), Some("C:\\Windows"));
            assert!(get("PATH").unwrap().starts_with("C:\\Windows\\System32;"));
        }
        #[cfg(not(windows))]
        {
            assert!(get("TMPDIR").unwrap().contains("abc"));
            assert_eq!(get("LANG").as_deref(), Some("fr_FR.UTF-8"));
        }
    }

    #[test]
    fn extra_variables_are_checked() {
        let f = JobFolder::at("/jobs/abc".into());
        let ok = build(
            src(),
            &f,
            Path::new("/t"),
            JobId([0; 16]),
            &[("BLENDER_USER_CONFIG".into(), "/jobs/abc/home/cfg".into())],
        )
        .unwrap();
        assert!(ok.iter().any(|(k, _)| eq_name(k, "BLENDER_USER_CONFIG")));
        for bad in ["PATH", "path", "HOME", "a b", "1X", "", "X=Y", "lower"] {
            assert!(
                build(
                    src(),
                    &f,
                    Path::new("/t"),
                    JobId([0; 16]),
                    &[(bad.into(), "v".into())]
                )
                .is_err(),
                "{bad:?} should be refused"
            );
        }
    }
}
