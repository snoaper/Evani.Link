//! The job's own folder on the worker (SPEC 5.3 "Each job runs in its own folder",
//! SPEC 7.1, 7.3; BUILD-PLAN M7 sandbox).
//!
//! ```text
//! <jobs root>/<job id hex>/
//!   in/     inputs, written by the transfer engine; read-only for the job
//!   work/   the job's working folder                 (writable by the job)
//!   out/    the result, collected after the job       (writable by the job)
//!   tmp/    TEMP, TMP, TMPDIR                         (writable by the job)
//!   home/   HOME, USERPROFILE, APPDATA, LOCALAPPDATA  (writable by the job)
//! ```
//!
//! On Windows the four writable folders carry a Low integrity label (mandatory label
//! ACE, object and container inherit), so a job started at Low integrity can write
//! there and nowhere else. On macOS the sandbox profile allows writes in the same
//! four folders only.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use link_proto::JobId;

/// Most files a result may hold.
pub const MAX_OUTPUT_FILES: usize = 100_000;
/// Deepest folder nesting walked.
const MAX_DEPTH: usize = 64;

/// The folder of one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFolder {
    root: PathBuf,
    inputs: PathBuf,
    work: PathBuf,
    outputs: PathBuf,
    temp: PathBuf,
    home: PathBuf,
    /// The whole `root` belongs to this job (deleted as one).
    owns_root: bool,
}

/// One file of a job's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFile {
    /// Relative to `out/`, with `/` between parts.
    pub rel_path: String,
    /// Full path on this computer.
    pub path: PathBuf,
    pub size: u64,
}

impl JobFolder {
    /// The folder of `job` under `jobs_root`. Nothing is created yet.
    pub fn new(jobs_root: &Path, job: JobId) -> Self {
        Self::at(jobs_root.join(job.hex()))
    }

    /// A job folder at an exact path, with the standard layout inside.
    pub fn at(root: PathBuf) -> Self {
        Self {
            inputs: root.join("in"),
            work: root.join("work"),
            outputs: root.join("out"),
            temp: root.join("tmp"),
            home: root.join("home"),
            root,
            owns_root: true,
        }
    }

    /// A job folder whose input, working and result folders were chosen by the
    /// dispatch side (`crate::engine::ExecSpec`). When the three share one parent,
    /// that parent is the job's folder and `tmp/` and `home/` go beside them;
    /// otherwise they go inside the working folder and only these folders are
    /// deleted on cancel.
    pub fn with_paths(inputs: PathBuf, work: PathBuf, outputs: PathBuf) -> Self {
        let parent = work.parent().map(Path::to_path_buf);
        let shared = parent.as_ref().is_some_and(|p| {
            inputs.parent() == Some(p.as_path()) && outputs.parent() == Some(p.as_path())
        });
        match parent {
            Some(root) if shared => Self {
                temp: root.join("tmp"),
                home: root.join("home"),
                root,
                inputs,
                work,
                outputs,
                owns_root: true,
            },
            _ => Self {
                temp: work.join(".evani-tmp"),
                home: work.join(".evani-home"),
                root: work.clone(),
                inputs,
                work,
                outputs,
                owns_root: false,
            },
        }
    }

    /// The job's folder (or its working folder, see [`JobFolder::with_paths`]).
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// Where the transfer engine writes the job's inputs.
    pub fn inputs(&self) -> PathBuf {
        self.inputs.clone()
    }
    /// The job's working folder.
    pub fn work(&self) -> PathBuf {
        self.work.clone()
    }
    /// Where the job writes its result.
    pub fn outputs(&self) -> PathBuf {
        self.outputs.clone()
    }
    /// The job's temporary folder.
    pub fn temp(&self) -> PathBuf {
        self.temp.clone()
    }
    /// The job's home folder (settings and caches of its tool).
    pub fn home(&self) -> PathBuf {
        self.home.clone()
    }
    /// The folders the job may write to.
    pub fn writable(&self) -> [PathBuf; 4] {
        [self.work(), self.outputs(), self.temp(), self.home()]
    }

    /// Create the layout and label the writable folders (idempotent).
    pub fn create(&self) -> io::Result<()> {
        std::fs::create_dir_all(self.inputs())?;
        for d in self.writable() {
            std::fs::create_dir_all(&d)?;
        }
        let home = self.home();
        std::fs::create_dir_all(home.join("AppData").join("Roaming"))?;
        std::fs::create_dir_all(home.join("AppData").join("Local"))?;
        for d in self.writable() {
            super::platform::prepare_writable_dir(&d)?;
        }
        Ok(())
    }

    /// Bytes used by every file in the folder, inputs included. Links are counted as
    /// themselves and never followed.
    pub fn size_bytes(&self) -> u64 {
        if self.owns_root {
            dir_size(&self.root, 0)
        } else {
            [&self.inputs, &self.work, &self.outputs]
                .iter()
                .map(|d| dir_size(d, 0))
                .fold(0u64, u64::saturating_add)
        }
    }

    /// Delete the whole folder. Retries for a few seconds, because Windows may keep a
    /// file of a process that just ended busy for a moment.
    pub fn remove(&self) -> io::Result<()> {
        if self.owns_root {
            return remove_dir_retrying(&self.root, Duration::from_secs(5));
        }
        for d in [&self.work, &self.outputs, &self.inputs] {
            remove_dir_retrying(d, Duration::from_secs(5))?;
        }
        Ok(())
    }

    /// Every plain file in `out/`. A link, a junction or a file with several hard
    /// links is refused: it could point at a file outside the job (SPEC 7.1).
    pub fn collect_outputs(&self) -> io::Result<Vec<OutputFile>> {
        let base = self.outputs();
        let mut out = Vec::new();
        collect(&base, &base, 0, &mut out)?;
        out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(out)
    }
}

fn is_link(m: &std::fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn has_extra_hard_links(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.is_file() && m.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        // Windows: a Low integrity process cannot make a hard link to a file it
        // cannot write (the system checks write access to the target).
        let _ = m;
        false
    }
}

fn collect(base: &Path, dir: &Path, depth: usize, out: &mut Vec<OutputFile>) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(io::Error::other(
            "The job's result has folders nested too deeply.",
        ));
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let m = std::fs::symlink_metadata(&path)?;
        if is_link(&m) {
            return Err(io::Error::other(
                "The job's result contains a link to another place, which is not allowed.",
            ));
        }
        if m.is_dir() {
            collect(base, &path, depth + 1, out)?;
        } else if m.is_file() {
            if has_extra_hard_links(&m) {
                return Err(io::Error::other(
                    "The job's result contains a file linked to another place, which is not allowed.",
                ));
            }
            if out.len() >= MAX_OUTPUT_FILES {
                return Err(io::Error::other("The job's result has too many files."));
            }
            let rel = path
                .strip_prefix(base)
                .map_err(|_| io::Error::other("A result file is outside the result folder."))?;
            let mut parts = Vec::new();
            for c in rel.components() {
                let s = c.as_os_str().to_str().ok_or_else(|| {
                    io::Error::other("The job's result has a file name that isn't valid text.")
                })?;
                parts.push(s.to_string());
            }
            out.push(OutputFile {
                rel_path: parts.join("/"),
                path,
                size: m.len(),
            });
        }
        // Anything else (sockets, devices) is left out.
    }
    Ok(())
}

fn dir_size(dir: &Path, depth: usize) -> u64 {
    if depth > MAX_DEPTH {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(m) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if m.is_dir() && !is_link(&m) {
            total = total.saturating_add(dir_size(&entry.path(), depth + 1));
        } else {
            total = total.saturating_add(m.len());
        }
    }
    total
}

/// Delete `dir` and everything in it, retrying until `patience` runs out.
pub fn remove_dir_retrying(dir: &Path, patience: Duration) -> io::Result<()> {
    let start = std::time::Instant::now();
    let mut cleared = false;
    loop {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                if !cleared && e.kind() == io::ErrorKind::PermissionDenied {
                    clear_read_only(dir, 0);
                    cleared = true;
                    continue;
                }
                if start.elapsed() >= patience {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn clear_read_only(dir: &Path, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if m.is_dir() && !is_link(&m) {
            clear_read_only(&p, depth + 1);
        }
        let mut perms = m.permissions();
        if perms.readonly() && !is_link(&m) {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&p, perms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new()
            .prefix("folder-")
            .tempdir_in(base)
            .unwrap()
    }

    #[test]
    fn layout_is_created_and_removed() {
        let t = tmp();
        let f = JobFolder::new(t.path(), JobId([1; 16]));
        f.create().unwrap();
        for d in [f.inputs(), f.work(), f.outputs(), f.temp(), f.home()] {
            assert!(d.is_dir(), "{}", d.display());
        }
        std::fs::write(f.outputs().join("a.txt"), b"hello").unwrap();
        std::fs::create_dir_all(f.outputs().join("sub")).unwrap();
        std::fs::write(f.outputs().join("sub").join("b.txt"), b"hi").unwrap();
        let outs = f.collect_outputs().unwrap();
        let names: Vec<_> = outs.iter().map(|o| o.rel_path.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "sub/b.txt"]);
        assert!(f.size_bytes() >= 7);
        f.remove().unwrap();
        assert!(!f.root().exists());
        // Removing again is fine.
        f.remove().unwrap();
    }

    #[test]
    fn chosen_paths_keep_temp_and_home_beside_them() {
        let f = JobFolder::with_paths(
            "/j/1/inputs".into(),
            "/j/1/work".into(),
            "/j/1/result".into(),
        );
        assert_eq!(f.root(), Path::new("/j/1"));
        assert_eq!(f.temp(), PathBuf::from("/j/1/tmp"));
        assert_eq!(f.outputs(), PathBuf::from("/j/1/result"));
        let g = JobFolder::with_paths("/a/in".into(), "/b/work".into(), "/c/out".into());
        assert_eq!(g.root(), Path::new("/b/work"));
        assert!(g.temp().starts_with("/b/work"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_result_is_refused() {
        let t = tmp();
        let f = JobFolder::new(t.path(), JobId([2; 16]));
        f.create().unwrap();
        std::os::unix::fs::symlink("/etc/hosts", f.outputs().join("x")).unwrap();
        assert!(f.collect_outputs().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_in_the_result_is_refused() {
        let t = tmp();
        let f = JobFolder::new(t.path(), JobId([2; 16]));
        f.create().unwrap();
        let target = t.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("secret.txt"), b"x").unwrap();
        let link = f.outputs().join("j");
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            assert!(f.collect_outputs().is_err());
        }
    }
}
