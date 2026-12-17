//! BUILD-PLAN M6 acceptance checks 2, 4, 5, 6 and 7 [PC], plus cancel, the gate
//! pause and the receiver's name checks, over two real Iroh endpoints on
//! 127.0.0.1. Check 3 (kill the receiver) is in `resume.rs`; check 1 is in the
//! crate's unit and property tests (`src/names.rs`).
//!
//! Test files go to `.evani/tmp/link-transfer/<test>` and are deleted after.

mod common;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use common::*;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use link_transfer::{
    Cache, FileEntry, FolderPolicy, Outgoing, Peer, Phase, Reason, StreamKind, TestHooks,
    TransferError, TransferManifest, TransferPurpose, format_bytes, format_bytes_up, free_space,
    new_transfer_id,
};

/// The loopback tests run one at a time: several transfers at once in one process
/// would only measure each other (speeds, check 7's round trips).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn rt_check_free(dir: &Path, need: u64) -> bool {
    match free_space(dir) {
        Some(f) if f >= need => true,
        Some(f) => {
            eprintln!(
                "SKIPPED: needs {} MB free in {}, has {} MB",
                need / 1_000_000,
                dir.display(),
                f / 1_000_000
            );
            false
        }
        None => true,
    }
}

/// `count` small files (0 to `max_small` bytes, some nested) and the given large files.
fn make_tree(root: &Path, count: usize, max_small: u64, large: &[u64]) -> u64 {
    let mut total = 0;
    for i in 0..count {
        // Sizes spread over the range, including 0 and 1.
        let size = if i == 0 {
            0
        } else {
            (i as u64 * 7919) % (max_small + 1)
        };
        let rel = format!("small/d{}/f{i:04}.bin", i % 17);
        make_file(&root.join(rel), size, &format!("small-{i}"));
        total += size;
    }
    for (i, &size) in large.iter().enumerate() {
        make_file(
            &root.join(format!("large-{i}.bin")),
            size,
            &format!("large-{i}"),
        );
        total += size;
    }
    total
}

async fn send_dir(
    pair: &Pair,
    src: &Path,
) -> (
    Arc<Outgoing>,
    Result<link_transfer::SendReport, TransferError>,
) {
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, src)
            .await
            .expect("build the manifest"),
    );
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    (out, task.wait().await)
}

// ---------------------------------------------------------------------------
// Check 2: many small files and a few large ones arrive byte-identical.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check2_quick_small_and_large_files_arrive_identical() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("check2-quick");
    let src = dir.join("src");
    let cs = 4 * 1024 * 1024u64;
    // An empty file, a chunk-sized file, one a byte over, and an odd size.
    let total = make_tree(&src, 200, 64 * 1024, &[cs, cs + 1, 9 * 1024 * 1024 + 7]);
    let pair = Pair::new(
        &dir,
        hub_config("Laptop A", &dir.join("a")),
        hub_config("Laptop B", &dir.join("b")),
    )
    .await;
    let (out, report) = send_dir(&pair, &src).await;
    let report = report.expect("the transfer succeeds");
    assert_eq!(report.total_bytes, total);
    assert_eq!(report.bytes_sent, total, "every byte sent once");
    let received = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect("received");
    assert_eq!(received.files.len(), 203);
    let n = assert_same_tree(&src, &received.dest);
    assert_eq!(n, 203);
    // Only the small journal stays in the staging folder.
    let staging = dir.join("b/staging");
    assert!(count_files(&staging) <= 1, "partial files were cleaned up");
    eprintln!(
        "check 2 (quick): {} files, {} bytes, {:.0} MB/s",
        n,
        total,
        mb_per_s(report.bytes_sent, report.elapsed)
    );
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: test:full"]
async fn check2_two_gigabytes_thousand_small_three_large_identical() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("check2-2gb");
    // Source, destination and some room.
    if !rt_check_free(&dir, 5_000_000_000) {
        remove_dir(&dir);
        return;
    }
    let src = dir.join("src");
    let t0 = Instant::now();
    // 1,000 small files (up to 200 KiB, about 100 MB together) and three large
    // ones: about 2.0 GB in all.
    let large = 640 * 1024 * 1024u64;
    let total = make_tree(&src, 1000, 200 * 1024, &[large, large, large + 12345]);
    eprintln!("made {} bytes of test files in {:?}", total, t0.elapsed());
    assert!(total >= 2_000_000_000, "at least 2 GB ({total})");
    let pair = Pair::new(
        &dir,
        hub_config("Laptop A", &dir.join("a")),
        hub_config("Laptop B", &dir.join("b")),
    )
    .await;
    let t1 = Instant::now();
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .expect("manifest"),
    );
    let hashing = t1.elapsed();
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let report = task.wait().await.expect("the transfer succeeds");
    let received = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect("received");
    let n = assert_same_tree(&src, &received.dest);
    assert_eq!(n, 1003);
    eprintln!(
        "check 2 (2 GB): {n} files, {total} bytes; manifest hashing {:?}; transfer {:?} = {:.0} MB/s \
         (sent {} bytes in {} chunks, {} round(s))",
        hashing,
        report.elapsed,
        mb_per_s(report.bytes_sent, report.elapsed),
        report.bytes_sent,
        report.chunks_sent,
        report.rounds
    );
    pair.close().await;
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// Check 4: a damaged chunk on disk is fetched again; three damages fail.
// ---------------------------------------------------------------------------

/// Flips one byte of `victim`'s chunk 1 on disk right after it was written, at
/// most `times` times.
struct Damage {
    victim: String,
    times: u32,
    done: AtomicU32,
}

impl TestHooks for Damage {
    fn after_chunk_written(&self, path: &str, chunk: u32, part: &Path, offset: u64, _len: u64) {
        if path != self.victim || chunk != 1 {
            return;
        }
        if self.done.fetch_add(1, Ordering::SeqCst) >= self.times {
            return;
        }
        use std::io::{Read, Seek, SeekFrom, Write};
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(part)
            .expect("open the partial file");
        f.seek(SeekFrom::Start(offset + 100)).unwrap();
        let mut b = [0u8; 1];
        f.read_exact(&mut b).unwrap();
        f.seek(SeekFrom::Start(offset + 100)).unwrap();
        f.write_all(&[b[0] ^ 0xff]).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check4_a_damaged_chunk_is_fetched_again_and_the_transfer_succeeds() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("check4-once");
    let src = dir.join("src");
    make_file(&src.join("victim.bin"), 10 * 1024 * 1024, "victim");
    make_file(&src.join("other.bin"), 5 * 1024 * 1024, "other");
    let hook = Arc::new(Damage {
        victim: "victim.bin".into(),
        times: 1,
        done: AtomicU32::new(0),
    });
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.test_hooks = Some(hook.clone());
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    let (out, report) = send_dir(&pair, &src).await;
    let report = report.expect("the transfer still succeeds");
    assert!(
        hook.done.load(Ordering::SeqCst) >= 1,
        "the hook damaged the chunk"
    );
    let chunks_total: u64 = out
        .manifest
        .files
        .iter()
        .map(|f| f.chunks.len() as u64)
        .sum();
    assert_eq!(
        report.chunks_sent,
        chunks_total + 1,
        "exactly one chunk was sent again"
    );
    assert_eq!(report.rounds, 2);
    let received = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect("received");
    assert_same_tree(&src, &received.dest);
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check4_a_file_damaged_three_times_fails_with_a_plain_message() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("check4-thrice");
    let src = dir.join("src");
    make_file(&src.join("victim.bin"), 10 * 1024 * 1024, "victim");
    let hook = Arc::new(Damage {
        victim: "victim.bin".into(),
        times: u32::MAX,
        done: AtomicU32::new(0),
    });
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.test_hooks = Some(hook.clone());
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    let (out, result) = send_dir(&pair, &src).await;
    let err = result.expect_err("the transfer fails");
    let text = err.to_string();
    assert!(
        matches!(err, TransferError::Failed(Reason::HashFailed, _)),
        "{err:?}"
    );
    assert_eq!(
        text,
        "The file \"victim.bin\" failed its checks three times on Laptop B, so the transfer \
         stopped. The disk on Laptop B may be failing, or the file changed on Laptop A."
    );
    assert_eq!(hook.done.load(Ordering::SeqCst), 3, "fetched three times");
    let on_b = pair.hub_b.wait_received(&pair.a.id(), &out.id()).await;
    assert_eq!(on_b.expect_err("failed on B too").to_string(), text);
    // Nothing half-written is left behind.
    assert_eq!(count_files(&dir.join("b/staging")), 0);
    assert!(
        !dir.join("b/dest")
            .join(out.id().hex())
            .join("victim.bin")
            .exists()
    );
    pair.close().await;
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// Check 5: too little allowed space declines before any chunk moves.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check5_too_little_space_declines_before_any_chunk_moves() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("check5");
    let src = dir.join("src");
    make_file(&src.join("big.bin"), 12 * 1024 * 1024, "big");
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.policy = Arc::new(FolderPolicy {
        root: dir.join("b/dest"),
        allowed_bytes: Some(3 * 1024 * 1024),
    });
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .unwrap(),
    );
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let progress = task.progress();
    let err = task.wait().await.expect_err("declined");
    assert!(
        matches!(err, TransferError::Declined(Reason::NoSpace, _)),
        "{err:?}"
    );
    let text = err.to_string();
    assert_eq!(
        text,
        format!(
            "Laptop B needs {} free. It has {}.",
            format_bytes_up(12 * 1024 * 1024),
            format_bytes(3 * 1024 * 1024)
        )
    );
    if cfg!(windows) {
        assert_eq!(text, "Laptop B needs 12 MB free. It has 3 MB.");
    }
    assert_eq!(progress.borrow().moved_bytes, 0, "no chunk moved");
    assert_eq!(count_files(&dir.join("b")), 0, "nothing was written on B");
    pair.close().await;
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// Check 6: the same file a second time moves no chunks (the cache).
// ---------------------------------------------------------------------------

async fn same_file_twice(name: &str, size: u64) {
    let dir = fresh_dir(name);
    if !rt_check_free(&dir, size * 4 + 200_000_000) {
        remove_dir(&dir);
        return;
    }
    let src = dir.join("src");
    let hash = make_file(&src.join("model.bin"), size, "model");
    let cache = Cache::open(&dir.join("b/cache"), 4 * size).unwrap();
    let mut cfg_b = hub_config("Laptop B", &dir.join("b"));
    cfg_b.cache = Some(cache.clone());
    let pair = Pair::new(&dir, hub_config("Laptop A", &dir.join("a")), cfg_b).await;
    let files = vec![("model.bin".to_string(), src.join("model.bin"))];

    let first = Arc::new(
        Outgoing::from_files(
            new_transfer_id(),
            TransferPurpose::Diagnostic,
            files.clone(),
        )
        .await
        .unwrap(),
    );
    let r1 = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), first.clone())
        .wait()
        .await
        .expect("first transfer");
    assert_eq!(r1.bytes_sent, size);
    assert_eq!(cache.usage().files, 1, "the file is in the cache");

    // A new transfer (a new ID, a new destination) with the same file.
    let second = Arc::new(
        Outgoing::from_files(new_transfer_id(), TransferPurpose::Diagnostic, files)
            .await
            .unwrap(),
    );
    let r2 = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), second.clone())
        .wait()
        .await
        .expect("second transfer");
    assert_eq!(r2.chunks_sent, 0, "no chunk moved the second time");
    assert_eq!(r2.bytes_sent, 0);
    assert_eq!(r2.held_at_start_bytes, size);
    let received = pair
        .hub_b
        .wait_received(&pair.a.id(), &second.id())
        .await
        .unwrap();
    assert_eq!(received.cached_bytes, size);
    assert_eq!(hash_file(&received.files[0]), hash);
    eprintln!(
        "check 6 ({} MB): first {:?} ({:.0} MB/s), second {:?} with {} chunks sent",
        size / 1_000_000,
        r1.elapsed,
        mb_per_s(r1.bytes_sent, r1.elapsed),
        r2.elapsed,
        r2.chunks_sent
    );
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check6_quick_the_same_file_again_moves_no_chunks() {
    let _serial = SERIAL.lock().await;
    same_file_twice("check6-quick", 64 * 1024 * 1024).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: test:full"]
async fn check6_the_same_1gb_file_again_moves_no_chunks() {
    let _serial = SERIAL.lock().await;
    same_file_twice("check6-1gb", 1024 * 1024 * 1024).await;
}

// ---------------------------------------------------------------------------
// Check 7: control round trips stay fast during a bulk transfer.
// ---------------------------------------------------------------------------

/// B's accept loop as the agent will run it: control streams answered here (an
/// echo), transfer streams handed to the hub.
async fn accept_with_echo(conn: Connection, hub: link_transfer::TransferHub, peer: Peer) {
    loop {
        tokio::select! {
            bi = conn.accept_bi() => {
                let Ok((send, mut recv)) = bi else { return };
                let hub = hub.clone();
                let peer = peer.clone();
                tokio::spawn(async move {
                    let mut kind = [0u8; 1];
                    if recv.read_exact(&mut kind).await.is_err() {
                        return;
                    }
                    match StreamKind::from_byte(kind[0]) {
                        Some(StreamKind::Control) => echo(send, recv).await,
                        Some(StreamKind::TransferControl) => hub.incoming_control(peer, send, recv),
                        _ => {}
                    }
                });
            }
            uni = conn.accept_uni() => {
                let Ok(mut recv) = uni else { return };
                let hub = hub.clone();
                let id = peer.id;
                tokio::spawn(async move {
                    let mut kind = [0u8; 1];
                    if recv.read_exact(&mut kind).await.is_ok()
                        && StreamKind::from_byte(kind[0]) == Some(StreamKind::TransferChunks)
                    {
                        hub.incoming_chunks(id, recv);
                    }
                });
            }
        }
    }
}

async fn echo(mut send: SendStream, mut recv: RecvStream) {
    let _ = send.set_priority(StreamKind::Control.priority());
    let mut b = [0u8; 8];
    while recv.read_exact(&mut b).await.is_ok() {
        if send.write_all(&b).await.is_err() {
            return;
        }
    }
}

/// Round trips on the high-priority stream, every 10 ms, while `busy` says so.
async fn ping_while(
    send: &mut SendStream,
    recv: &mut RecvStream,
    mut busy: impl FnMut(usize) -> bool,
) -> Vec<Duration> {
    let mut rtts = Vec::new();
    let mut n = 0u64;
    while busy(rtts.len()) {
        let t = Instant::now();
        send.write_all(&n.to_be_bytes()).await.unwrap();
        let mut b = [0u8; 8];
        recv.read_exact(&mut b).await.unwrap();
        assert_eq!(u64::from_be_bytes(b), n);
        rtts.push(t.elapsed());
        n += 1;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rtts.sort();
    rtts
}

fn p95(rtts: &[Duration]) -> Duration {
    rtts[(rtts.len() * 95).div_ceil(100).min(rtts.len()) - 1]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: test:full"]
async fn check7_control_round_trips_stay_under_200ms_during_bulk_transfer() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("check7");
    let src = dir.join("src");
    make_file(&src.join("bulk.bin"), 384 * 1024 * 1024, "bulk");
    let pair = Pair::with_accept(
        &dir,
        hub_config("Laptop A", &dir.join("a")),
        hub_config("Laptop B", &dir.join("b")),
        false,
    )
    .await;
    tokio::spawn(accept_with_echo(
        pair.conn_b.clone(),
        pair.hub_b.clone(),
        pair.peer_a.clone(),
    ));
    // The high-priority stream, opened before the bulk data starts.
    let (mut ping_send, mut ping_recv) = pair.conn_a.open_bi().await.unwrap();
    ping_send
        .set_priority(StreamKind::Control.priority())
        .unwrap();
    ping_send
        .write_all(&[StreamKind::Control as u8])
        .await
        .unwrap();
    // The same pings with no bulk data, to show this computer's own noise.
    let baseline = ping_while(&mut ping_send, &mut ping_recv, |n| n < 200).await;

    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .unwrap(),
    );
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let progress = task.progress();
    let done = Arc::new(AtomicBool::new(false));
    let done2 = done.clone();
    let transfer = tokio::spawn(async move {
        let r = task.wait().await;
        done2.store(true, Ordering::SeqCst);
        r
    });
    // Wait until bulk data is flowing, then ping until the transfer ends.
    while progress.borrow().moved_bytes == 0 && !done.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let rtts = ping_while(&mut ping_send, &mut ping_recv, |_| {
        !done.load(Ordering::SeqCst)
    })
    .await;
    let report = transfer.await.unwrap().expect("bulk transfer");
    assert!(
        rtts.len() >= 20,
        "enough samples during the transfer ({})",
        rtts.len()
    );
    let (p50, p95_bulk, max) = (rtts[rtts.len() / 2], p95(&rtts), rtts[rtts.len() - 1]);
    eprintln!(
        "check 7: baseline without bulk data: p50 {:?}, p95 {:?}, max {:?} ({} round trips)",
        baseline[baseline.len() / 2],
        p95(&baseline),
        baseline[baseline.len() - 1],
        baseline.len()
    );
    eprintln!(
        "check 7: {} round trips during {:.0} MB/s bulk ({} bytes): p50 {:?}, p95 {:?}, max {:?}",
        rtts.len(),
        mb_per_s(report.bytes_sent, report.elapsed),
        report.bytes_sent,
        p50,
        p95_bulk,
        max
    );
    assert!(p95_bulk < Duration::from_millis(200), "p95 {p95_bulk:?}");
    pair.close().await;
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// More: cancel, the gate, names refused by the receiver.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_by_the_sender_deletes_the_receivers_partial_files() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("cancel");
    let src = dir.join("src");
    make_file(&src.join("big.bin"), 64 * 1024 * 1024, "big");
    let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
    cfg_a.speed_limit = Some(16 * 1024 * 1024);
    let pair = Pair::new(&dir, cfg_a, hub_config("Laptop B", &dir.join("b"))).await;
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .unwrap(),
    );
    let task = pair
        .hub_a
        .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
    let mut progress = task.progress();
    while progress.borrow().moved_bytes < 8 * 1024 * 1024 {
        progress.changed().await.unwrap();
    }
    task.cancel("the job was cancelled");
    let err = task.wait().await.expect_err("cancelled");
    assert_eq!(
        err,
        TransferError::Cancelled(
            Reason::CancelledByUser,
            "Laptop A cancelled the transfer: the job was cancelled.".into()
        )
    );
    let on_b = pair
        .hub_b
        .wait_received(&pair.a.id(), &out.id())
        .await
        .expect_err("cancelled on B");
    assert_eq!(on_b.to_string(), err.to_string());
    assert_eq!(
        count_files(&dir.join("b/staging")),
        0,
        "partial files deleted"
    );
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusing_gate_pauses_at_a_chunk_boundary_and_resumes() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("gate");
    let src = dir.join("src");
    make_file(&src.join("data.bin"), 32 * 1024 * 1024, "data");
    let pair = Pair::new(
        &dir,
        hub_config("Laptop A", &dir.join("a")),
        hub_config("Laptop B", &dir.join("b")),
    )
    .await;
    let open = Arc::new(AtomicBool::new(false));
    let o = open.clone();
    let gate = move || {
        if o.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("Waiting for a direct path to Laptop B.".to_string())
        }
    };
    let peer = pair.peer_b.clone().with_gate(Arc::new(gate));
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .unwrap(),
    );
    let task = pair.hub_a.send(pair.conn_a.clone(), peer, out.clone());
    let mut progress = task.progress();
    // Paused, with the gate's sentence, and nothing moves.
    loop {
        if let Phase::Paused(why) = &progress.borrow().phase {
            assert_eq!(why, "Waiting for a direct path to Laptop B.");
            break;
        }
        progress.changed().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(progress.borrow().moved_bytes, 0);
    open.store(true, Ordering::SeqCst);
    let report = task.wait().await.expect("goes on once allowed");
    assert_eq!(report.bytes_sent, 32 * 1024 * 1024);
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_receiver_declines_names_it_cannot_hold() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("names");
    let src = dir.join("src");
    make_file(&src.join("x.bin"), 1000, "x");
    let pair = Pair::new(
        &dir,
        hub_config("Laptop A", &dir.join("a")),
        hub_config("Laptop B", &dir.join("b")),
    )
    .await;
    // A sender that skips its own checks (an older or broken one): built by hand.
    let good = Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
        .await
        .unwrap();
    for (bad, expect) in [
        ("../escape.bin", "outside the transfer's folder"),
        ("aux.txt", "\"aux\" is a name Windows keeps for itself"),
        ("C:/x.bin", "full path"),
    ] {
        let entry = FileEntry {
            path: bad.to_string(),
            ..good.manifest.files[0].clone()
        };
        let manifest = TransferManifest {
            transfer: new_transfer_id(),
            files: vec![entry],
            ..good.manifest.clone()
        };
        let out = Arc::new(Outgoing::from_parts(manifest, good.sources.clone()).unwrap());
        let err = pair
            .hub_a
            .send(pair.conn_a.clone(), pair.peer_b.clone(), out)
            .wait()
            .await
            .expect_err("declined");
        assert!(
            matches!(err, TransferError::Declined(Reason::InvalidName, _)),
            "{err:?}"
        );
        let text = err.to_string();
        assert!(
            text.starts_with("Laptop B can't hold the name of the file"),
            "{text}"
        );
        assert!(text.contains(expect), "{text}");
    }
    assert_eq!(count_files(&dir.join("b/dest")), 0);
    pair.close().await;
    remove_dir(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sender_refuses_names_before_hashing() {
    let _serial = SERIAL.lock().await;
    let dir = fresh_dir("sender-names");
    let src = dir.join("src");
    make_file(&src.join("a.bin"), 10, "a");
    let files: Vec<(String, PathBuf)> = vec![
        ("Readme.md".into(), src.join("a.bin")),
        ("README.md".into(), src.join("a.bin")),
    ];
    let err = Outgoing::from_files(new_transfer_id(), TransferPurpose::Diagnostic, files)
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("only in capital letters"), "{err}");
    assert_eq!(err.reason(), Reason::InvalidName);
    remove_dir(&dir);
}

// ---------------------------------------------------------------------------
// M6 check 12 (robustness 8): a file appended to or truncated while it is sent.
// ---------------------------------------------------------------------------

fn hash_of(p: &Path) -> blake3::Hash {
    blake3::hash(&std::fs::read(p).expect("read the file"))
}

/// Every file called `name` under `dir`, at any depth.
fn find_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(find_named(&p, name));
            } else if e.file_name().to_string_lossy() == name {
                out.push(p);
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check12_a_source_changed_while_sent_stops_and_sending_again_succeeds() {
    let _serial = SERIAL.lock().await;
    for how in ["appended", "truncated"] {
        let dir = fresh_dir(&format!("check12-{how}"));
        let src = dir.join("src");
        let file = src.join("big.bin");
        make_file(&file, 96 * 1024 * 1024, how);
        let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
        // Slow enough that the change lands mid-transfer (6 s for 96 MiB).
        cfg_a.speed_limit = Some(16 * 1024 * 1024);
        let pair = Pair::new(&dir, cfg_a, hub_config("Laptop B", &dir.join("b"))).await;
        let out = Arc::new(
            Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
                .await
                .unwrap(),
        );
        let task = pair
            .hub_a
            .send(pair.conn_a.clone(), pair.peer_b.clone(), out.clone());
        tokio::time::sleep(Duration::from_millis(1500)).await;
        {
            use std::io::Write;
            // Shortening needs a handle open for writing, not appending (Windows).
            let f = std::fs::OpenOptions::new()
                .append(how == "appended")
                .write(how != "appended")
                .open(&file)
                .unwrap();
            if how == "appended" {
                (&f).write_all(b"one more line\n").unwrap();
            } else {
                f.set_len(10 * 1024 * 1024).unwrap();
            }
        }
        let err = task.wait().await.expect_err("the transfer stops");
        assert!(
            matches!(err, TransferError::Failed(Reason::SourceChanged, _)),
            "{how}: {err:?}"
        );
        assert!(
            err.to_string().contains("changed on Laptop A"),
            "{how}: {err}"
        );
        let dest_dir = dir.join("b/dest");
        // The receiver keeps no half-written file in the destination.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            find_named(&dest_dir, "big.bin").is_empty(),
            "{how}: no half-written file in the destination"
        );
        // Sending it again sends the new version, byte-identical.
        let again = Arc::new(
            Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
                .await
                .unwrap(),
        );
        pair.hub_a
            .send(pair.conn_a.clone(), pair.peer_b.clone(), again)
            .wait()
            .await
            .expect("sending again succeeds");
        let got = find_named(&dest_dir, "big.bin");
        assert_eq!(got.len(), 1, "{how}: one copy arrived: {got:?}");
        assert_eq!(hash_of(&got[0]), hash_of(&file), "{how}: byte-identical");
        pair.close().await;
        remove_dir(&dir);
    }
}
