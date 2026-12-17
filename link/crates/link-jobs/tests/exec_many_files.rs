//! A folder job with tens of thousands of files and long nested paths starts and
//! finishes (the owner's 0.2.0 test failed with "The job's argument list is longer
//! than Windows allows" on a `target\release` folder). `selftest.hash` passes its
//! file list in a manifest in `work/`, so the command line stays a handful of
//! arguments; the job host checks every manifest entry stays inside `in/`.
//!
//! Run: `cargo test -p link-jobs --test exec_many_files`

mod exec_util;

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use exec_util::*;
use link_jobs::runner::RunOutcome;
use link_jobs::types::selftest::{HASH_MANIFEST, HASH_OUTPUT};

/// Writes `n` small files under `dir` in long nested folders and returns each
/// file's relative path (with `/`) and BLAKE3 hex.
fn make_tree(dir: &Path, n: usize) -> HashMap<String, String> {
    let long = "a-rather-long-folder-name-for-the-path-test";
    let mut want = HashMap::with_capacity(n);
    for i in 0..n {
        let rel = format!(
            "{long}-{}/{long}-{}/{long}-{}/nested level {}/file number {i:06} with a long name.txt",
            i / 1000,
            (i / 100) % 10,
            (i / 10) % 10,
            i % 3
        );
        let p = dir.join(&rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let body = format!("file {i}\n");
        std::fs::write(&p, &body).unwrap();
        want.insert(rel, blake3::hash(body.as_bytes()).to_hex().to_string());
    }
    want
}

/// The quick run's size: still about 25 times the Windows command-line limit.
#[tokio::test(flavor = "multi_thread")]
async fn hash_of_3000_files_with_long_paths_starts_and_is_intact() {
    hash_of_many_files(3_000, 32_767 * 10).await;
}

/// The size the fix was asked for (about 2 minutes here). `npm run test:full`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "slow: writes 20,000 files; runs in npm run test:full"]
async fn hash_of_20000_files_with_long_paths_starts_and_is_intact() {
    hash_of_many_files(20_000, 32_767 * 100).await;
}

async fn hash_of_many_files(n: usize, min_chars: usize) {
    #[allow(non_snake_case)]
    let N = n;
    let t = tmp("types-many-");
    let r = runner(t.path());
    let job = job_id();
    let folder = r.prepare(job).unwrap();
    let made = Instant::now();
    let want = make_tree(&folder.inputs(), N);
    let path_chars: usize = want
        .keys()
        .map(|k| folder.inputs().join(k).as_os_str().len() + 3)
        .sum();
    assert!(
        path_chars > min_chars,
        "the paths ({path_chars} chars) must be far past the Windows limit"
    );
    assert!(
        want.keys()
            .any(|k| folder.inputs().join(k).as_os_str().len() > 260),
        "some full paths must be longer than the old 260-character limit"
    );
    println!(
        "{N} files ({path_chars} characters of paths) written in {:.1} s",
        made.elapsed().as_secs_f64()
    );

    let ran = Instant::now();
    // A generous limit: this shared PC's virus scanner looks at every file opened.
    let mut s = start(job, "selftest.hash", vec![]);
    s.time_limit_secs = 900;
    let (o, events) = finish(r.start(&s).unwrap(), Duration::from_secs(900)).await;
    let out = match o {
        RunOutcome::Succeeded(out) => out,
        other => panic!("{other:?} {:?}", logs(&events)),
    };
    println!("hashed in {:.1} s", ran.elapsed().as_secs_f64());
    assert!(
        out.summary.starts_with(&format!("Hashed {N} files")),
        "{}",
        out.summary
    );
    assert!(folder.work().join(HASH_MANIFEST).is_file());
    let text = std::fs::read_to_string(folder.outputs().join(HASH_OUTPUT)).unwrap();
    let got: HashMap<String, String> = text
        .lines()
        .map(|l| (l[66..].to_string(), l[..64].to_string()))
        .collect();
    assert_eq!(got.len(), N);
    assert_eq!(got, want, "every file arrived with the right content");
}

/// Runs the job host's `hash` with a hand-made manifest; returns the exit code and
/// whether a result was written.
fn hash_with_manifest(t: &Path, entries: &[&str]) -> (Option<i32>, bool) {
    let base = t.join("in");
    let out = t.join("out").join(HASH_OUTPUT);
    let list = t.join("work").join(HASH_MANIFEST);
    let _ = std::fs::remove_file(&out);
    let mut m = String::new();
    for e in entries {
        m.push_str(e);
        m.push('\0');
    }
    std::fs::write(&list, m).unwrap();
    let o = std::process::Command::new(jobhost())
        .arg("hash")
        .arg("--out")
        .arg(&out)
        .arg("--base")
        .arg(&base)
        .arg("--list")
        .arg(&list)
        .output()
        .unwrap();
    (o.status.code(), out.is_file())
}

#[test]
fn a_manifest_entry_outside_the_input_folder_is_refused() {
    let t = tmp("types-manifest-");
    let t = t.path();
    for d in ["in/sub", "out", "work", "elsewhere"] {
        std::fs::create_dir_all(t.join(d)).unwrap();
    }
    std::fs::write(t.join("in/sub/ok.txt"), b"ok").unwrap();
    std::fs::write(t.join("elsewhere/secret.txt"), b"secret").unwrap();
    let secret_abs = t.join("elsewhere/secret.txt").display().to_string();

    assert_eq!(hash_with_manifest(t, &["sub/ok.txt"]), (Some(0), true));
    for bad in [
        "../elsewhere/secret.txt",
        "sub/../../elsewhere/secret.txt",
        secret_abs.as_str(),
        "/etc/hosts",
        "C:/Windows/win.ini",
        "sub\\..\\..\\elsewhere\\secret.txt",
        "sub/./ok.txt",
        "",
        "sub",
        "missing.txt",
    ] {
        assert_eq!(
            hash_with_manifest(t, &["sub/ok.txt", bad]),
            (Some(4), false),
            "{bad:?} must refuse the whole job"
        );
    }
    // A list that does not end with a NUL was cut short.
    let list = t.join("work").join(HASH_MANIFEST);
    std::fs::write(&list, "sub/ok.txt").unwrap();
    let o = std::process::Command::new(jobhost())
        .args(["hash", "--out"])
        .arg(t.join("out/x.txt"))
        .arg("--base")
        .arg(t.join("in"))
        .arg("--list")
        .arg(&list)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(4));
}

/// A link or junction inside the input folder that leads outside is refused even
/// when the entry itself looks plain.
#[test]
fn a_manifest_entry_through_a_link_outside_is_refused() {
    let keep = tmp("types-manifest-link-");
    // `mklink` wants a plain absolute path: no `..`, no `\\?\` prefix.
    let real = std::fs::canonicalize(keep.path()).unwrap();
    let plain = real
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let t = Path::new(&plain);
    for d in ["in", "out", "work", "elsewhere"] {
        std::fs::create_dir_all(t.join(d)).unwrap();
    }
    std::fs::write(t.join("elsewhere/secret.txt"), b"secret").unwrap();
    let link = t.join("in").join("j");
    #[cfg(windows)]
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(t.join("elsewhere"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(t.join("elsewhere"), &link).is_ok();
    if !made {
        println!("could not make a link here; skipped");
        return;
    }
    assert_eq!(
        hash_with_manifest(t, &["j/secret.txt"]),
        (Some(4), false),
        "a file reached through a link must be refused"
    );
}
