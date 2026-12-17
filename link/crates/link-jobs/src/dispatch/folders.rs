//! Where job files live, and how they are measured, copied and deleted (SPEC 5.3
//! "Each job runs in its own folder on the worker"; SPEC 5.5 partial files deleted
//! on both sides).
//!
//! ```text
//! <data_dir>/jobs/journal/<peer id>/      the journal (crate::journal)
//! <data_dir>/jobs/sent/<peer id>/<job>/   requester: result.partial/, result/, no-inputs/
//! <data_dir>/jobs/work/<peer id>/<job>/   worker: inputs/, work/, result/
//! ```
//!
//! The requester's own input folder is never inside these and is never deleted.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use link_proto::JobId;

/// The folders of one peer pair.
#[derive(Debug, Clone)]
pub struct Layout {
    pub journal: PathBuf,
    pub sent: PathBuf,
    pub work: PathBuf,
}

impl Layout {
    pub fn new(data_dir: &Path, peer_id: &str) -> Self {
        let jobs = data_dir.join("jobs");
        Layout {
            journal: jobs.join("journal").join(peer_id),
            sent: jobs.join("sent").join(peer_id),
            work: jobs.join("work").join(peer_id),
        }
    }

    /// The requester's folder for a job it sent.
    pub fn sent_job(&self, job: JobId) -> PathBuf {
        self.sent.join(job.hex())
    }

    /// The worker's folder for a job it runs.
    pub fn work_job(&self, job: JobId) -> PathBuf {
        self.work.join(job.hex())
    }
}

/// Total bytes and file count under `dir` (symbolic links are not followed).
pub fn measure(dir: &Path) -> io::Result<(u64, u32)> {
    let meta = std::fs::metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a folder", dir.display()),
        ));
    }
    let mut bytes = 0u64;
    let mut files = 0u32;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                stack.push(e.path());
            } else if t.is_file() {
                bytes = bytes.saturating_add(e.metadata()?.len());
                files = files.saturating_add(1);
            }
        }
    }
    Ok((bytes, files))
}

/// Relative paths (with `/`) and sizes of every file under `dir`, sorted.
pub fn list_files(dir: &Path) -> io::Result<Vec<(String, u64)>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            let t = e.file_type()?;
            let p = e.path();
            if t.is_dir() {
                stack.push(p);
            } else if t.is_file() {
                let rel = p
                    .strip_prefix(dir)
                    .map_err(|_| io::Error::other("a file outside its folder"))?
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel, e.metadata()?.len()));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Delete a folder and everything in it, trying again for a moment if a file is
/// still held open (Windows keeps a file busy until its last handle closes).
/// A folder that is already gone counts as deleted.
pub async fn remove_dir(path: PathBuf) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..20u32 {
        match tokio::fs::remove_dir_all(&path).await {
            Ok(()) => {
                // A write still in flight from a stopped transfer can bring a file
                // back; check once more after a moment.
                tokio::time::sleep(Duration::from_millis(50)).await;
                if !path.exists() {
                    return Ok(());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => last = e.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(50 * u64::from(attempt + 1).min(10))).await;
    }
    Err(last)
}

/// Move `from` to `to`, replacing `to` (the checked result into place).
pub fn replace_dir(from: &Path, to: &Path) -> io::Result<()> {
    if to.exists() {
        std::fs::remove_dir_all(to)?;
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new()
            .prefix("folders-")
            .tempdir_in(base)
            .unwrap()
    }

    #[test]
    fn layout_separates_peers_and_roles() {
        let l = Layout::new(Path::new("/d"), "peer1");
        let j = JobId([0xab; 16]);
        assert!(
            l.sent_job(j)
                .ends_with(format!("jobs/sent/peer1/{}", j.hex()))
        );
        assert!(
            l.work_job(j)
                .ends_with(format!("jobs/work/peer1/{}", j.hex()))
        );
    }

    #[test]
    fn measure_and_list() {
        let d = tmp();
        std::fs::create_dir_all(d.path().join("a/b")).unwrap();
        std::fs::write(d.path().join("x.txt"), b"12345").unwrap();
        std::fs::write(d.path().join("a/b/y.bin"), b"123").unwrap();
        assert_eq!(measure(d.path()).unwrap(), (8, 2));
        let l = list_files(d.path()).unwrap();
        assert_eq!(l, vec![("a/b/y.bin".into(), 3), ("x.txt".into(), 5)]);
        assert!(measure(&d.path().join("x.txt")).is_err());
    }

    #[tokio::test]
    async fn remove_dir_is_quiet_about_missing_folders() {
        let d = tmp();
        let p = d.path().join("job");
        std::fs::create_dir_all(p.join("inputs")).unwrap();
        std::fs::write(p.join("inputs/f"), b"x").unwrap();
        remove_dir(p.clone()).await.unwrap();
        assert!(!p.exists());
        remove_dir(p).await.unwrap();
    }
}
