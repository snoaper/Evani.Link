//! BUILD-PLAN M6 plan 1.1 robustness checks 10, 13 and 14 [PC] (robustness 8,
//! section 8.3), over two real Iroh endpoints on 127.0.0.1:
//!
//! - check 10: each typed failure reason is triggered once and both sides end with
//!   that reason and its plain sentence (`no_space`, `source_changed`,
//!   `write_failed`, `timed_out`, `busy`);
//! - check 13: the item-count and path-length limits, one over and exactly at each;
//! - check 14: the spare-space reserve at pre-flight, and a disk that fills up in the
//!   middle of a transfer.
//!
//! No real disk is ever filled: free space comes from a synthetic quota
//! ([`TestHooks::free_space`]), so the owner's disk is never touched beyond a few
//! megabytes of test files under `.evani/tmp/link-transfer`.

mod common;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use common::*;
use link_transfer::{
    FileEntry, Limits, Outgoing, Reason, TestHooks, TransferError, TransferManifest,
    TransferPurpose, format_bytes, format_bytes_up, names, new_transfer_id,
};

/// One at a time: the timing of several transfers at once would blur each other.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const MIB: u64 = 1024 * 1024;

async fn outgoing(src: &Path) -> Arc<Outgoing> {
    Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, src)
            .await
            .expect("build the manifest"),
    )
}

/// Bytes of every partial file (`.part`) under `d`. The journal (10 bytes per chunk)
/// is not counted: it lives inside the reserve.
fn part_bytes_under(d: &Path) -> u64 {
    let mut n = 0;
    let mut stack = vec![d.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "part")
                // Through a handle: Windows' folder listing can show an old size
                // for a file another handle is writing.
                && let Ok(m) = std::fs::File::open(&p).and_then(|f| f.metadata())
            {
                n += m.len();
            }
        }
    }
    n
}

/// Bytes of every file under `d`.
fn bytes_under(d: &Path) -> u64 {
    let mut n = 0;
    let mut stack = vec![d.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(m) = e.metadata() {
                n += m.len();
            }
        }
    }
    n
}

/// Asserts both ends of a failed transfer give `reason` and the same sentence,
/// and that the sentence is the plain one (no code word in it).
fn assert_both_say(sender: &TransferError, receiver: &TransferError, reason: Reason) {
    assert_eq!(sender.reason(), reason, "sender: {sender:?}");
    assert_eq!(receiver.reason(), reason, "receiver: {receiver:?}");
    assert_eq!(sender.to_string(), receiver.to_string());
    for r in Reason::ALL {
        assert!(
            !sender.to_string().contains(r.code()),
            "a code word in {sender}"
        );
    }
}

// ---------------------------------------------------------------------------
// A synthetic disk: free space is a quota minus what the receiver wrote, minus
// whatever a test says another program "filled".
// ---------------------------------------------------------------------------

struct Quota {
    /// Free space before the transfer wrote anything.
    base: AtomicU64,
    /// Space taken by "another program" (the fill-the-disk hook).
    filled: AtomicU64,
    /// After this many chunks written, "another program" takes all but `leave`
    /// bytes of the free space.
    fill_after_chunks: AtomicU64,
    leave: u64,
    chunks: AtomicU64,
    /// Partial-file bytes on disk at the moment of the fill.
    parts_at_fill: AtomicU64,
    /// The receiver's staging folder: what it wrote counts against the quota.
    staging: PathBuf,
}

impl Quota {
    fn new(base: u64, staging: PathBuf) -> Arc<Quota> {
        Arc::new(Quota {
            base: AtomicU64::new(base),
            filled: AtomicU64::new(0),
            fill_after_chunks: AtomicU64::new(u64::MAX),
            leave: 0,
            chunks: AtomicU64::new(0),
            parts_at_fill: AtomicU64::new(0),
            staging,
        })
    }

    fn free_now(&self) -> u64 {
        self.base
            .load(Ordering::SeqCst)
            .saturating_sub(part_bytes_under(&self.staging))
            .saturating_sub(self.filled.load(Ordering::SeqCst))
    }
}

impl TestHooks for Quota {
    fn after_chunk_written(&self, _path: &str, _chunk: u32, _part: &Path, _offset: u64, _len: u64) {
        let n = self.chunks.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.fill_after_chunks.load(Ordering::SeqCst) {
            let parts = part_bytes_under(&self.staging);
            self.parts_at_fill.store(parts, Ordering::SeqCst);
            let free = self.base.load(Ordering::SeqCst).saturating_sub(parts);
            self.filled
                .store(free.saturating_sub(self.leave), Ordering::SeqCst);
        }
    }

    fn free_space(&self, _path: &Path) -> Option<Option<u64>> {
        Some(Some(self.free_now()))
    }
}

// ---------------------------------------------------------------------------
// Check 10: failure vocabulary.
// ---------------------------------------------------------------------------

/// `no_space`: a receiver whose disk (a synthetic quota) is too small declines
/// before any chunk moves, with "needs X, has Y".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check10_no_space() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r10-no-space");
    let src = dir.join("src");
    make_file(&src.join("big.bin"), 24 * MIB, "big");
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    let free = 40 * MIB; // under 24 MiB + the 64 MiB reserve
    cfg_b.test_hooks = Some(Quota::new(free, dir.join("b/staging")));
    let reserve = cfg_b.headroom_bytes;
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    let out = outgoing(&src).await;
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let progress = task.progress();
    let err = task.wait().await.expect_err("declined");
    let on_b = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect_err("declined on B");
    assert_both_say(&err, &on_b, Reason::NoSpace);
    assert!(matches!(err, TransferError::Declined(..)), "{err:?}");
    assert_eq!(
        err.to_string(),
        format!(
            "Laptop B needs {} free. It has {}.",
            format_bytes_up(24 * MIB + reserve),
            format_bytes(free)
        )
    );
    assert_eq!(progress.borrow().moved_bytes, 0, "no chunk moved");
    eprintln!("check 10 no_space: {err}");
    pair.close().await;
    remove_dir(&dir);
}

/// Holds one chunk on the sender for a while.
struct HoldChunk(u32, Duration);

impl TestHooks for HoldChunk {
    fn delay_before_sending(&self, _path: &str, chunk: u32) -> Option<Duration> {
        (chunk == self.0).then_some(self.1)
    }
}

/// `source_changed`: the file grows while it is sent (during a held chunk, so
/// the change always lands mid-transfer).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check10_source_changed() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r10-source-changed");
    let src = dir.join("src");
    let file = src.join("big.bin");
    make_file(&file, 64 * MIB, "big");
    let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
    cfg_a.streams = 1;
    cfg_a.test_hooks = Some(Arc::new(HoldChunk(4, Duration::from_secs(2))));
    let pair = Pair::new(&dir, cfg_a, hub_config("Laptop B", &dir.join("b"))).await;
    let out = outgoing(&src).await;
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let mut progress = task.progress();
    while progress.borrow().moved_bytes < 8 * MIB {
        progress.changed().await.unwrap();
    }
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        f.write_all(b"one more line\n").unwrap();
    }
    let err = task.wait().await.expect_err("stops");
    let on_b = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect_err("stopped on B");
    assert_both_say(&err, &on_b, Reason::SourceChanged);
    assert!(matches!(err, TransferError::Failed(..)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "\"big.bin\" changed on Laptop A while it was being sent, so the transfer stopped. \
         Send it again to send the new version."
    );
    eprintln!("check 10 source_changed: {err}");
    pair.close().await;
    remove_dir(&dir);
}

/// Makes a folder that can't be written to, and gives the rights back on drop.
struct ReadOnlyFolder(PathBuf);

impl ReadOnlyFolder {
    fn new(dir: &Path) -> ReadOnlyFolder {
        std::fs::create_dir_all(dir).unwrap();
        #[cfg(windows)]
        {
            // Everyone (S-1-1-0) may not add files or folders here or below.
            let out = std::process::Command::new("icacls")
                .arg(dir)
                .args(["/deny", "*S-1-1-0:(OI)(CI)(W)"])
                .output()
                .expect("icacls");
            assert!(out.status.success(), "icacls /deny failed: {out:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        ReadOnlyFolder(dir.to_path_buf())
    }
}

impl Drop for ReadOnlyFolder {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
}

/// `write_failed`: the receiver's destination folder can't be written to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check10_write_failed() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r10-write-failed");
    let src = dir.join("src");
    make_file(&src.join("big.bin"), 6 * MIB, "big");
    let pair = Pair::new(
        &dir,
        hub_config("Laptop A", &dir.join("a")),
        hub_config("Laptop B", &dir.join("b")),
    )
    .await;
    let locked = ReadOnlyFolder::new(&dir.join("b/dest"));
    let out = outgoing(&src).await;
    let err = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .expect_err("fails");
    let on_b = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect_err("failed on B");
    drop(locked);
    assert_both_say(&err, &on_b, Reason::WriteFailed);
    let text = err.to_string();
    assert!(
        text.starts_with("Laptop B could not save \"big.bin\" ("),
        "{text}"
    );
    assert!(
        text.ends_with(
            "Check that the folder there can be written to and the disk is working, then \
             send it again."
        ),
        "{text}"
    );
    assert_eq!(count_files(&dir.join("b/staging")), 0, "partial files gone");
    eprintln!("check 10 write_failed: {text}");
    pair.close().await;
    remove_dir(&dir);
}

/// While on, holds every chunk from number 2 on for an hour: a sender that stalls.
struct Stall(AtomicBool);

impl TestHooks for Stall {
    fn delay_before_sending(&self, _path: &str, chunk: u32) -> Option<Duration> {
        (self.0.load(Ordering::SeqCst) && chunk >= 2).then_some(Duration::from_secs(3600))
    }
}

/// `timed_out`: the sender stalls; the receiver asks again twice, then stops,
/// keeping what it has; sending again later finishes the transfer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check10_timed_out() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r10-timed-out");
    let src = dir.join("src");
    let hash = make_file(&src.join("big.bin"), 24 * MIB, "big");
    let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
    let stall = Arc::new(Stall(AtomicBool::new(true)));
    cfg_a.test_hooks = Some(stall.clone());
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.limits = Limits {
        stall_timeout: Duration::from_secs(1),
        stall_retries: 2,
        ..Limits::default()
    };
    let pair = Pair::new(&dir, cfg_a, cfg_b).await;
    let out = outgoing(&src).await;
    let t0 = std::time::Instant::now();
    let err = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .expect_err("times out");
    let on_b = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect_err("timed out on B");
    assert_both_say(&err, &on_b, Reason::TimedOut);
    assert!(err.is_resumable(), "{err:?}");
    assert_eq!(
        err.to_string(),
        "Nothing arrived from Laptop A for 3 seconds, so Laptop B stopped waiting. Send it \
         again to carry on from where it stopped."
    );
    eprintln!("check 10 timed_out after {:?}: {err}", t0.elapsed());

    // The journal stayed: a sender that no longer stalls finishes from there.
    stall.0.store(false, Ordering::SeqCst);
    let report = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .expect("finishes when sent again");
    assert!(
        report.held_at_start_bytes >= 2 * 4 * MIB,
        "kept what arrived: {report:?}"
    );
    let dest = dir.join("b/dest").join(out.id().hex()).join("big.bin");
    assert_eq!(hash_file(&dest), hash, "byte-identical");
    pair.close().await;
    remove_dir(&dir);
}

/// `busy`: a receiver that takes one transfer at a time declines a second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check10_busy() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r10-busy");
    let src1 = dir.join("src1");
    let src2 = dir.join("src2");
    make_file(&src1.join("one.bin"), 64 * MIB, "one");
    make_file(&src2.join("two.bin"), 4 * MIB, "two");
    let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
    cfg_a.speed_limit = Some(8 * MIB);
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.limits = Limits {
        max_incoming: 1,
        ..Limits::default()
    };
    let pair = Pair::new(&dir, cfg_a, cfg_b).await;
    let first = pair.hub_a.send(
        pair.conn_a.clone(),
        pair.peer_b.clone(),
        outgoing(&src1).await,
    );
    let mut progress = first.progress();
    while progress.borrow().moved_bytes == 0 {
        progress.changed().await.unwrap();
    }
    assert_eq!(pair.hub_b.active_incoming().len(), 1);
    let second = outgoing(&src2).await;
    let err = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), second)
        .wait()
        .await
        .expect_err("busy");
    assert_eq!(err.reason(), Reason::Busy, "{err:?}");
    assert!(matches!(err, TransferError::Declined(..)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "Laptop B is already receiving the most transfers it takes at once. Try again in a \
         minute."
    );
    eprintln!("check 10 busy: {err}");
    first.cancel("the test is over");
    let _ = first.wait().await;
    pair.close().await;
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// Check 13: item-count and path-length limits.
// ---------------------------------------------------------------------------

/// Sends a hand-made manifest (as an older or broken sender would, skipping its
/// own checks) whose files all point at one small source file.
async fn send_paths(
    pair: &Pair,
    small: &Path,
    paths: &[String],
) -> Result<Arc<Outgoing>, TransferError> {
    let one = Outgoing::from_files(
        new_transfer_id(),
        TransferPurpose::Diagnostic,
        vec![("x.bin".into(), small.to_path_buf())],
    )
    .await
    .expect("one file");
    let entry = one.manifest.files[0].clone();
    let manifest = TransferManifest {
        transfer: new_transfer_id(),
        files: paths
            .iter()
            .map(|p| FileEntry {
                path: p.clone(),
                ..entry.clone()
            })
            .collect(),
        ..one.manifest.clone()
    };
    let sources = vec![small.to_path_buf(); paths.len()];
    let out = Arc::new(Outgoing::from_parts(manifest, sources).expect("parts"));
    pair.hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .map(|_| out)
}

/// A path of exactly `bytes` bytes: parts of at most 255 bytes, `/` between them.
fn path_of_len(bytes: usize, last: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut left = bytes - last.len();
    while left > 0 {
        // Each part takes its length plus one `/`.
        let take = (left - 1).min(names::MAX_NAME_BYTES);
        parts.push("p".repeat(take));
        left -= take + 1;
        if left == 1 {
            // A lone `/` can't be a part: borrow one byte from this one.
            let p = parts.pop().unwrap();
            parts.push("p".repeat(p.len() - 1));
            left += 1;
        }
    }
    parts.push(last.to_string());
    let s = parts.join("/");
    assert_eq!(s.len(), bytes, "{s}");
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check13_limits_decline_one_over_and_take_exactly_at() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r13-limits");
    let small = dir.join("small.bin");
    make_file(&small, 1000, "small");
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    // The count limit lowered through the test setting (no 100,001 files made).
    cfg_b.limits = Limits {
        max_items: 3,
        ..Limits::default()
    };
    // Long paths as if switched on, so the 1,024-byte rule is what is tested here;
    // the Windows full-path rule is tested below with its own receiver.
    cfg_b.name_rules = names::NameRules {
        case_insensitive: true,
        max_full_path: None,
    };
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    let moved_before = || count_files(&dir.join("b"));

    // Items: one over is declined, exactly at the limit arrives.
    let four: Vec<String> = (0..4).map(|i| format!("f{i}.bin")).collect();
    let err = send_paths(&pair, &small, &four).await.expect_err("4 > 3");
    assert!(
        matches!(err, TransferError::Declined(Reason::TooManyItems, _)),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        "This transfer has 4 files, more than the 3 Laptop B takes at once. Send them in \
         smaller groups."
    );
    assert_eq!(moved_before(), 0, "declined before any chunk moved");
    send_paths(&pair, &small, &four[..3])
        .await
        .expect("exactly 3 are taken");

    // A path 1 byte over 1,024 bytes, then exactly 1,024.
    let over = path_of_len(names::MAX_PATH_BYTES + 1, "a.bin");
    let err = send_paths(&pair, &small, std::slice::from_ref(&over))
        .await
        .expect_err("1,025 bytes");
    assert!(
        matches!(err, TransferError::Declined(Reason::PathTooLong, _)),
        "{err:?}"
    );
    assert!(err.to_string().contains("longer than 1024 bytes"), "{err}");
    let at = path_of_len(names::MAX_PATH_BYTES, "a.bin");
    let out = send_paths(&pair, &small, std::slice::from_ref(&at))
        .await
        .expect("exactly 1,024 bytes is taken");
    assert!(
        dir.join("b/dest")
            .join(out.id().hex())
            .join(at.replace('/', std::path::MAIN_SEPARATOR_STR))
            .is_file()
    );

    // A part 1 byte over 255, then exactly 255.
    let part_over = format!("d/{}", "n".repeat(names::MAX_NAME_BYTES + 1));
    let err = send_paths(&pair, &small, std::slice::from_ref(&part_over))
        .await
        .expect_err("256-byte part");
    assert!(
        matches!(err, TransferError::Declined(Reason::PathTooLong, _)),
        "{err:?}"
    );
    assert!(err.to_string().contains("longer than 255 bytes"), "{err}");
    let part_at = format!("d/{}", "n".repeat(names::MAX_NAME_BYTES));
    send_paths(&pair, &small, std::slice::from_ref(&part_at))
        .await
        .expect("a 255-byte part is taken");

    // The sender refuses the same before hashing, with the same reasons.
    let refused = Outgoing::from_files(
        new_transfer_id(),
        TransferPurpose::Diagnostic,
        vec![(over.clone(), small.clone())],
    )
    .await
    .expect_err("the sender refuses 1,025 bytes");
    assert_eq!(refused.reason(), Reason::PathTooLong);
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check13_windows_full_path_limit() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r13-full-path");
    let small = dir.join("small.bin");
    make_file(&small, 1000, "small");
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    // A Windows receiver without long paths (the 259-character rule), whatever
    // this PC's own setting is.
    cfg_b.name_rules = names::NameRules {
        case_insensitive: true,
        max_full_path: Some(names::WINDOWS_MAX_PATH),
    };
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    // The destination folder is <b/dest>/<transfer ID>: 32 hex characters.
    let dest_units = names::path_units(&dir.join("b/dest").join("0".repeat(32)).to_string_lossy());
    let room = names::WINDOWS_MAX_PATH - dest_units - 1;
    assert!(
        (10..=names::MAX_NAME_BYTES).contains(&room),
        "the test folder leaves room for one name ({room})"
    );
    let at = format!("{}.bin", "w".repeat(room - 4));
    let over = format!("{}.bin", "w".repeat(room - 3));
    let err = send_paths(&pair, &small, std::slice::from_ref(&over))
        .await
        .expect_err("one character over");
    assert!(
        matches!(err, TransferError::Declined(Reason::PathTooLong, _)),
        "{err:?}"
    );
    assert!(err.to_string().contains("long paths"), "{err}");
    assert_eq!(count_files(&dir.join("b")), 0, "declined before any chunk");
    send_paths(&pair, &small, std::slice::from_ref(&at))
        .await
        .expect("exactly at the limit is taken");
    pair.close().await;
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// Check 14: the spare-space reserve, and a disk that fills up mid-transfer.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check14_reserve_at_preflight_boundary() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r14-preflight");
    let src = dir.join("src");
    let need = 16 * MIB;
    make_file(&src.join("data.bin"), need, "data");
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    // The product's reserve, on a synthetic disk.
    cfg_b.headroom_bytes = link_transfer::DEFAULT_HEADROOM_BYTES;
    let reserve = cfg_b.headroom_bytes;
    let quota = Quota::new(need + reserve - MIB, dir.join("b/staging"));
    cfg_b.test_hooks = Some(quota.clone());
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;

    // Need + reserve - 1 MiB: declined, "needs X, has Y", nothing moves.
    let out = outgoing(&src).await;
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let progress = task.progress();
    let err = task.wait().await.expect_err("declined at pre-flight");
    assert!(
        matches!(err, TransferError::Declined(Reason::NoSpace, _)),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        format!(
            "Laptop B needs {} free. It has {}.",
            format_bytes_up(need + reserve),
            format_bytes(need + reserve - MIB)
        )
    );
    assert_eq!(progress.borrow().moved_bytes, 0);
    assert_eq!(count_files(&dir.join("b/dest")), 0);
    eprintln!("check 14 pre-flight: {err}");

    // Need + reserve exactly: taken, and the reserve is never crossed.
    quota.base.store(need + reserve, Ordering::SeqCst);
    let out = outgoing(&src).await;
    pair.hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .expect("need plus reserve exactly is enough");
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check14_disk_fills_mid_transfer_then_resumes_identical() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("r14-fill");
    let src = dir.join("src");
    let size = 48 * MIB;
    let hash = make_file(&src.join("data.bin"), size, "data");
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.headroom_bytes = link_transfer::DEFAULT_HEADROOM_BYTES;
    let reserve = cfg_b.headroom_bytes;
    // Room for the whole transfer at the start; after 4 chunks another program
    // takes all but the reserve and 2 MiB, so the next chunk would cross the reserve.
    let base = size + reserve;
    let quota = Arc::new(Quota {
        base: AtomicU64::new(base),
        filled: AtomicU64::new(0),
        fill_after_chunks: AtomicU64::new(4),
        leave: reserve + 2 * MIB,
        chunks: AtomicU64::new(0),
        parts_at_fill: AtomicU64::new(0),
        staging: dir.join("b/staging"),
    });
    cfg_b.test_hooks = Some(quota.clone());
    let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
    cfg_a.streams = 1;
    let pair = Pair::new(&dir, cfg_a, cfg_b).await;
    let out = outgoing(&src).await;
    let err = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .expect_err("the disk fills");
    let on_b = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect_err("stopped on B");
    assert_both_say(&err, &on_b, Reason::NoSpace);
    assert!(err.is_resumable(), "{err:?}");
    eprintln!("check 14 mid-transfer: {err}");
    // Stopped at a chunk boundary, above the reserve, with its journal kept.
    let staging = dir.join("b/staging");
    let kept = bytes_under(&staging);
    assert!(kept > 0, "the partial file and journal are kept");
    assert_eq!(
        part_bytes_under(&staging),
        quota.parts_at_fill.load(Ordering::SeqCst),
        "nothing was written after the disk filled"
    );
    assert!(
        quota.free_now() >= reserve,
        "the reserve was kept: {} free",
        quota.free_now()
    );
    assert_eq!(
        count_files(&dir.join("b/dest")),
        0,
        "nothing half-written in place"
    );

    // Space is freed: the same transfer resumes and arrives byte-identical.
    quota.filled.store(0, Ordering::SeqCst);
    quota.base.store(base + MIB, Ordering::SeqCst);
    quota.fill_after_chunks.store(u64::MAX, Ordering::SeqCst);
    let report = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone())
        .wait()
        .await
        .expect("resumes once space is freed");
    assert!(
        report.held_at_start_bytes >= 4 * 4 * MIB,
        "only the missing chunks moved: {report:?}"
    );
    assert!(report.bytes_sent <= size - 4 * 4 * MIB, "{report:?}");
    let dest = dir.join("b/dest").join(out.id().hex()).join("data.bin");
    assert_eq!(hash_file(&dest), hash, "byte-identical after the resume");
    eprintln!(
        "check 14 resumed: held {} at the start, sent {} of {}",
        report.held_at_start_bytes, report.bytes_sent, size
    );
    pair.close().await;
    remove_dir(&dir);
}
