//! BUILD-PLAN M6 acceptance check 3 [PC]: kill the receiver at about 50 %, start
//! it again, and only the missing chunks are sent (under 55 % of the total).
//!
//! The receiver runs in a child process (this test binary started again with only
//! the `child_receiver` test selected), so it is really killed: its journal must
//! survive a process that dies without warning (SPEC 5.7, 6.4 "Resume").

mod common;

use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use common::*;
use iroh::{EndpointAddr, SecretKey};
use link_transfer::{
    HubEvent, Outgoing, Peer, TestHooks, TransferError, TransferHub, TransferPurpose,
    new_transfer_id, serve_incoming,
};

/// Set in the child's environment: the folder of the receiver's hub.
const CHILD_DIR: &str = "LINK_TRANSFER_TEST_CHILD_DIR";
/// Set in the child's environment: the receiver's secret key in hex.
const CHILD_KEY: &str = "LINK_TRANSFER_TEST_CHILD_KEY";
const WAIT: Duration = Duration::from_secs(120);
/// Both ends notice a killed peer after this long without packets.
const IDLE: Duration = Duration::from_secs(4);

/// Prints "WRITTEN <bytes> <file> <chunk>" after every chunk the disk thread wrote
/// and journaled: from that moment the chunk counts as acknowledged (what a resume
/// reports as held).
struct ReportWrites(AtomicU64);

impl TestHooks for ReportWrites {
    fn after_chunk_written(&self, path: &str, chunk: u32, _part: &Path, _offset: u64, len: u64) {
        let n = self.0.fetch_add(len, Ordering::SeqCst) + len;
        println!("WRITTEN {n} {path} {chunk}");
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex32(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).expect("hex key");
    }
    out
}

/// The receiver, when started as a child by the test below. In a normal test run
/// (no environment set) it returns at once.
#[test]
fn child_receiver() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let key = unhex32(&std::env::var(CHILD_KEY).expect("the key"));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async move {
        let ep = endpoint_with_idle(Some(SecretKey::from_bytes(&key)), IDLE).await;
        let mut cfg = hub_config("Laptop B", &dir);
        cfg.test_hooks = Some(Arc::new(ReportWrites(AtomicU64::new(0))));
        let hub = TransferHub::new(cfg).expect("hub");
        let mut events = hub.subscribe();
        tokio::spawn(async move {
            while let Ok(ev) = events.recv().await {
                match ev {
                    HubEvent::IncomingStarted { progress, .. } => {
                        println!("STARTED held {}", progress.borrow().done_bytes);
                    }
                    HubEvent::IncomingEnded { result, .. } => match result {
                        Ok(r) => println!(
                            "ENDED ok moved {} resumed {}",
                            r.moved_bytes, r.resumed_bytes
                        ),
                        Err(e) => println!("ENDED err {e}"),
                    },
                }
            }
        });
        println!("PORT {}", ep.bound_sockets()[0].port());
        // A safety net: the child never outlives the test by long.
        let deadline = tokio::time::sleep(Duration::from_secs(300));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                inc = ep.accept() => {
                    let Some(inc) = inc else { break };
                    let Ok(conn) = inc.await else { continue };
                    let peer = Peer::new(conn.remote_id(), "Laptop A");
                    tokio::spawn(serve_incoming(conn, hub.clone(), peer));
                }
            }
        }
    });
}

/// A started receiver whose output lines arrive on a channel.
struct Receiver {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl Receiver {
    fn start(dir: &Path, key_hex: &str) -> Receiver {
        let exe = std::env::current_exe().expect("this test binary");
        let mut child = Command::new(exe)
            .args([
                "child_receiver",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_DIR, dir)
            .env(CHILD_KEY, key_hex)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the receiver");
        let out = child.stdout.take().expect("stdout");
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Receiver {
            child,
            lines,
            seen: Vec::new(),
        }
    }

    /// Waits for a line starting with `prefix`; returns the rest.
    fn wait_for(&mut self, prefix: &str) -> String {
        loop {
            match self.lines.recv_timeout(WAIT) {
                Ok(line) => {
                    // The test harness may print "test child_receiver ... " on the
                    // same line just before.
                    let rest = line
                        .find(prefix)
                        .map(|at| line[at + prefix.len()..].to_string());
                    self.seen.push(line);
                    if let Some(rest) = rest {
                        return rest;
                    }
                }
                Err(_) => {
                    let _ = self.child.kill();
                    panic!("no line with {prefix:?}; saw:\n{}", self.tail());
                }
            }
        }
    }

    /// Waits until the receiver has written and journaled at least `bytes`.
    fn wait_written(&mut self, bytes: u64) -> u64 {
        loop {
            let rest = self.wait_for("WRITTEN ");
            let n: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .expect("a number");
            if n >= bytes {
                return n;
            }
        }
    }

    /// Every chunk number reported written (acknowledged) so far, including lines
    /// already waiting in the pipe (read after the process is gone, so nothing it
    /// printed is missed).
    fn acknowledged(&mut self) -> Vec<u32> {
        while let Ok(line) = self.lines.recv_timeout(Duration::from_millis(200)) {
            self.seen.push(line);
        }
        self.seen
            .iter()
            .filter_map(|l| {
                let at = l.find("WRITTEN ")?;
                l[at..].split_whitespace().nth(3)?.parse().ok()
            })
            .collect()
    }

    fn tail(&self) -> String {
        let from = self.seen.len().saturating_sub(20);
        self.seen[from..].join("\n")
    }

    /// Kills the process (no goodbye, no flushing) and waits for it to be gone.
    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Kills the process and returns every chunk it acknowledged.
    fn kill_and_collect(mut self) -> Vec<u32> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.acknowledged()
    }
}

/// A small random number source (xorshift), seeded so a failing run can be
/// repeated with `LINK_TRANSFER_KILL_SEED`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

/// The partial file of the only file of a transfer, wherever its staging folder is.
fn find_part(staging: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(staging).ok()?;
    for e in rd.flatten() {
        let p = e.path().join("f0.part");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// BUILD-PLAN M6 check 11 (robustness 8): the receiver is killed hard at `kills`
/// random points of one transfer. After every kill each chunk it had
/// acknowledged is on disk and undamaged (hashed against the manifest); after every
/// restart the receiver holds at least everything acknowledged so far, so only
/// later chunks travel again; the end is byte-identical.
async fn kill_durability(name: &str, size: u64, kills: usize) {
    let dir = fresh_dir(name);
    let src = dir.join("src");
    let hash = make_file(&src.join("big.bin"), size, "big");
    let key = SecretKey::from_bytes(&[43u8; 32]);
    let b_id = key.public();
    let key_hex = hex(&key.to_bytes());
    let b_dir = dir.join("b");
    let seed = std::env::var("LINK_TRANSFER_KILL_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(1)
                | 1
        });
    let mut rng = Rng(seed);
    eprintln!("check 11: {kills} kills of a {size}-byte transfer, seed {seed}");

    let a = endpoint_with_idle(None, IDLE).await;
    let hub_a = TransferHub::new(hub_config("Laptop A", &dir.join("a"))).expect("hub A");
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .expect("manifest"),
    );
    let entry = out.manifest.files[0].clone();
    let cs = u64::from(out.manifest.chunk_size);
    let chunk_bytes = |c: u32| (size - u64::from(c) * cs).min(cs);
    let peer_b = Peer::new(b_id, "Laptop B");
    let dial =
        |port: u16| EndpointAddr::new(b_id).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));

    // Kill points: random byte counts over the transfer, in order, each with a
    // random extra wait of 0 to 40 ms so a kill also lands mid-write and
    // mid-journal, not only just after a chunk.
    let mut points: Vec<u64> = (0..kills).map(|_| rng.below(size)).collect();
    points.sort_unstable();
    let mut acked: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    let mut held_log: Vec<(u64, u64)> = Vec::new();
    let t0 = std::time::Instant::now();
    for (k, &point) in points.iter().enumerate() {
        let mut rx = Receiver::start(&b_dir, &key_hex);
        let port: u16 = rx.wait_for("PORT ").trim().parse().expect("port");
        let conn = a.connect(dial(port), ALPN).await.expect("connect");
        let task = hub_a.send(conn.clone(), peer_b.clone(), out.clone());
        let held: u64 = tokio::task::block_in_place(|| rx.wait_for("STARTED held "))
            .trim()
            .parse()
            .expect("held");
        let acked_bytes: u64 = acked.iter().map(|&c| chunk_bytes(c)).sum();
        // Nothing acknowledged is lost: the resume starts from at least there.
        assert!(
            held >= acked_bytes,
            "kill {k}: the receiver holds {held} bytes but {acked_bytes} were acknowledged"
        );
        held_log.push((acked_bytes, held));
        if point > held {
            tokio::task::block_in_place(|| rx.wait_written(point - held));
        }
        let extra = rng.below(40);
        std::thread::sleep(Duration::from_millis(extra));
        let now_acked = rx.kill_and_collect();
        conn.close(0u32.into(), b"killed");
        let first = task.wait().await;
        assert!(
            matches!(first, Err(TransferError::Interrupted(..)) | Ok(_)),
            "kill {k}: interrupted, not failed: {first:?}"
        );
        acked.extend(now_acked);
        // Every acknowledged chunk is on disk, whole and right.
        if let Some(part) = find_part(&b_dir.join("staging")) {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = std::fs::File::open(&part).expect("open the partial file");
            let mut buf = vec![0u8; cs as usize];
            for &c in &acked {
                let len = chunk_bytes(c) as usize;
                f.seek(SeekFrom::Start(u64::from(c) * cs)).unwrap();
                f.read_exact(&mut buf[..len])
                    .unwrap_or_else(|e| panic!("kill {k}: chunk {c} missing on disk: {e}"));
                assert_eq!(
                    blake3::hash(&buf[..len]).as_bytes(),
                    &entry.chunks[c as usize],
                    "kill {k}: chunk {c} damaged on disk"
                );
            }
        } else {
            // The whole file was already moved into place: check it there.
            let dest = b_dir.join("dest").join(out.id().hex()).join("big.bin");
            assert_eq!(hash_file(&dest), hash, "kill {k}: the finished file");
        }
        if (k + 1) % 10 == 0 {
            eprintln!(
                "check 11: {} kills, {} chunks acknowledged, {:?}",
                k + 1,
                acked.len(),
                t0.elapsed()
            );
        }
    }

    // A last start finishes the transfer from the journal.
    let mut rx = Receiver::start(&b_dir, &key_hex);
    let port: u16 = rx.wait_for("PORT ").trim().parse().expect("port");
    let conn = a.connect(dial(port), ALPN).await.expect("connect");
    let report = hub_a
        .send(conn.clone(), peer_b.clone(), out.clone())
        .wait()
        .await
        .expect("the last attempt succeeds");
    let acked_bytes: u64 = acked.iter().map(|&c| chunk_bytes(c)).sum();
    assert!(report.held_at_start_bytes >= acked_bytes, "{report:?}");
    assert!(
        report.bytes_sent <= size - acked_bytes,
        "only chunks after the acknowledged ones travel: {report:?}"
    );
    let ended = tokio::task::block_in_place(|| rx.wait_for("ENDED "));
    assert!(ended.starts_with("ok"), "{ended}");
    let dest = b_dir.join("dest").join(out.id().hex()).join("big.bin");
    assert_eq!(hash_file(&dest), hash, "byte-identical after {kills} kills");
    let resumed_short = held_log.iter().filter(|(a, h)| h < a).count();
    eprintln!(
        "check 11 RESULT: seed {seed}; {kills} kills of {size} bytes in {:?}; {} chunks \
         acknowledged before the last start, held at the last start {} bytes, sent after it \
         {} bytes; resumes holding less than acknowledged: {resumed_short}; damaged \
         acknowledged chunks: 0; final file byte-identical",
        t0.elapsed(),
        acked.len(),
        report.held_at_start_bytes,
        report.bytes_sent
    );
    rx.kill();
    conn.close(0u32.into(), b"done");
    a.close().await;
    remove_dir(&dir);
}

/// test:quick: a few kills of a small transfer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_check11_killed_receiver_keeps_every_acknowledged_chunk() {
    kill_durability("check11-quick", 24 * 1024 * 1024, 4).await;
}

/// The scripted run of check 11: 100 kills during a 1 GB transfer (about 10 to 15
/// minutes; results in `link/docs/milestones/M6.md`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: the scripted kill run"]
async fn m6_check11_hundred_kills_during_1gb() {
    let size = std::env::var("LINK_TRANSFER_KILL_BYTES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1024 * 1024 * 1024);
    let kills = std::env::var("LINK_TRANSFER_KILLS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);
    kill_durability("check11-1gb", size, kills).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check3_killed_receiver_resumes_and_only_missing_chunks_are_sent() {
    kill_and_resume("check3-quick", 64 * 1024 * 1024).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: test:full"]
async fn check3_1gb_killed_receiver_resumes_and_only_missing_chunks_are_sent() {
    kill_and_resume("check3-1gb", 1024 * 1024 * 1024).await;
}

async fn kill_and_resume(name: &str, size: u64) {
    let dir = fresh_dir(name);
    let src = dir.join("src");
    let hash = make_file(&src.join("big.bin"), size, "big");
    let key = SecretKey::from_bytes(&[42u8; 32]);
    let b_id = key.public();
    let key_hex = hex(&key.to_bytes());
    let b_dir = dir.join("b");

    let a = endpoint_with_idle(None, IDLE).await;
    let mut cfg_a = hub_config("Laptop A", &dir.join("a"));
    // Paced, so "about half" is about half and not most of it.
    cfg_a.speed_limit = Some(64_000_000);
    let hub_a = TransferHub::new(cfg_a).expect("hub A");
    let out = Arc::new(
        Outgoing::from_dir(new_transfer_id(), TransferPurpose::Diagnostic, &src)
            .await
            .expect("manifest"),
    );
    let peer_b = Peer::new(b_id, "Laptop B");
    let dial =
        |port: u16| EndpointAddr::new(b_id).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));

    // First attempt: kill the receiver at about 50 %.
    let mut first_rx = Receiver::start(&b_dir, &key_hex);
    let port: u16 = first_rx.wait_for("PORT ").trim().parse().expect("port");
    let conn = a.connect(dial(port), ALPN).await.expect("connect");
    let task = hub_a.send(conn.clone(), peer_b.clone(), out.clone());
    let written = tokio::task::block_in_place(|| first_rx.wait_written(size / 2));
    first_rx.kill();
    let first = task.wait().await;
    assert!(
        matches!(first, Err(TransferError::Interrupted(..))),
        "the first attempt is interrupted, not failed: {first:?}"
    );
    eprintln!(
        "check 3: receiver killed after it had written {written} of {size} bytes ({:.1} %)",
        written as f64 * 100.0 / size as f64
    );

    // Second attempt: a new receiver process with the same folders.
    let mut second_rx = Receiver::start(&b_dir, &key_hex);
    let port: u16 = second_rx.wait_for("PORT ").trim().parse().expect("port");
    hub_a.set_speed_limit(None);
    let conn = a.connect(dial(port), ALPN).await.expect("connect again");
    let report = hub_a
        .send(conn.clone(), peer_b.clone(), out.clone())
        .wait()
        .await
        .expect("the resumed transfer succeeds");
    let share = report.bytes_sent as f64 / size as f64;
    eprintln!(
        "check 3: after the restart {} of {} bytes were sent ({:.1} %); the receiver already \
         held {} bytes",
        report.bytes_sent,
        size,
        share * 100.0,
        report.held_at_start_bytes
    );
    assert!(
        share < 0.55,
        "only missing chunks are sent ({:.1} %)",
        share * 100.0
    );
    assert!(report.held_at_start_bytes >= written.saturating_sub(4 * 1024 * 1024));
    let ended = tokio::task::block_in_place(|| second_rx.wait_for("ENDED "));
    assert!(ended.starts_with("ok"), "{ended}");
    let dest = b_dir.join("dest").join(out.id().hex()).join("big.bin");
    assert_eq!(hash_file(&dest), hash, "byte-identical after the resume");
    second_rx.kill();
    conn.close(0u32.into(), b"done");
    a.close().await;
    remove_dir(&dir);
}
