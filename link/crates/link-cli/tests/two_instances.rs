//! Runs real `evani-link` processes on this computer (bound to 127.0.0.1 so no
//! firewall prompt appears) and checks the whole flow: pair once with a code,
//! dial by key, pin check, path check, handshake, transfer, checksum, and that
//! unknown or removed computers are refused.
//!
//! Every test computer gets its own settings folder (`--config-dir`), so the
//! real per-user folder is never touched.
//!
//! Temporary files go to `$EVANI_LINK_TEST_DIR` if set, otherwise to Cargo's
//! per-project test folder (`target/tmp`).

use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

const EXE: &str = env!("CARGO_BIN_EXE_evani-link");
const WAIT: Duration = Duration::from_secs(90);

fn test_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
    let dir = base.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A started process whose output lines arrive on a channel.
struct Proc {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    stderr: Option<thread::JoinHandle<String>>,
}

impl Proc {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(EXE)
            .arg("diag")
            .args(args)
            // Safety net: a process started without --config-dir still stays
            // out of the real per-user settings folder.
            .env(
                "EVANI_LINK_CONFIG_DIR",
                Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-config-given"),
            )
            // These tests never contact a server: no introductions server at
            // all, unless a test names a local one with --introductions.
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start evani-link");
        let out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        Proc {
            child,
            lines,
            seen: Vec::new(),
            stderr: Some(stderr),
        }
    }

    /// Waits for a line starting with `prefix` and returns the rest of it.
    fn wait_for(&mut self, prefix: &str) -> String {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if let Some(rest) = line.strip_prefix(prefix) {
                        return rest.to_string();
                    }
                }
                Err(_) => {
                    let _ = self.child.kill();
                    panic!(
                        "no line starting with {prefix:?}; saw:\n{}",
                        self.seen.join("\n")
                    );
                }
            }
        }
    }

    /// Waits for the process to end. Returns (exit code, all stdout, stderr).
    fn finish(mut self) -> (i32, String, String) {
        let deadline = std::time::Instant::now() + WAIT;
        let code = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status.code().unwrap_or(-1);
            }
            if std::time::Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("process did not finish; saw:\n{}", self.seen.join("\n"));
            }
            thread::sleep(Duration::from_millis(50));
        };
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(2)) {
            self.seen.push(line);
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        (code, self.seen.join("\n"), stderr)
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // Only ever our own child, by its handle.
        let _ = self.child.kill();
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn result_field<'a>(out: &'a str, key: &str) -> &'a str {
    let line = out
        .lines()
        .find(|l| l.starts_with("RESULT "))
        .unwrap_or_else(|| panic!("no RESULT line in:\n{out}"));
    line.split_whitespace()
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no {key}= in {line}"))
}

/// The rest of the first line starting with `prefix`.
fn line_after<'a>(out: &'a str, prefix: &str) -> &'a str {
    out.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in:\n{out}"))
}

/// One test computer's settings folder (its key and paired list).
fn cfg(dir: &Path, who: &str) -> PathBuf {
    dir.join(format!("config-{who}"))
}

/// Pairs computer A (shows the code) with computer B (types it) through the
/// real program. Returns both outputs.
fn pair(a_cfg: &Path, a_name: &str, b_cfg: &Path, b_name: &str) -> (String, String) {
    let mut a = Proc::start(&[
        "pair",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        a_name,
        "--config-dir",
        s(a_cfg),
    ]);
    let ticket = a.wait_for("TICKET ");
    let code = a.wait_for("PAIR CODE ");
    let b = Proc::start(&[
        "join",
        &ticket,
        &code,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        b_name,
        "--config-dir",
        s(b_cfg),
    ]);
    let (bcode, bout, berr) = b.finish();
    let (acode, aout, aerr) = a.finish();
    println!("--- pair (shows code) ---\n{aout}\n{aerr}\n--- join ---\n{bout}\n{berr}");
    assert_eq!(acode, 0, "pair failed");
    assert_eq!(bcode, 0, "join failed");
    (aout, bout)
}

/// Runs `devices` for one computer and returns its output.
fn devices(c: &Path) -> String {
    let (code, out, err) = Proc::start(&["devices", "--config-dir", s(c)]).finish();
    assert_eq!(code, 0, "devices failed: {err}");
    out
}

#[test]
fn two_instances_connect_directly_and_transfer_a_checked_file() {
    let dir = test_dir("transfer");
    let recv = dir.join("received");
    let send = dir.join("sent");
    let (lcfg, dcfg) = (cfg(&dir, "listener"), cfg(&dir, "dialler"));
    pair(&lcfg, "Listener", &dcfg, "Dialler");

    let mut listener = Proc::start(&[
        "listen",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Listener",
        "--out-dir",
        s(&recv),
        "--config-dir",
        s(&lcfg),
    ]);
    let ticket = listener.wait_for("TICKET ");
    assert!(ticket.starts_with("evlink1:"), "{ticket}");

    let dialler = Proc::start(&[
        "connect",
        &ticket,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Dialler",
        "--size-mb",
        "8",
        "--work-dir",
        s(&send),
        "--config-dir",
        s(&dcfg),
    ]);
    let (dcode, dout, derr) = dialler.finish();
    let (lcode, lout, lerr) = listener.finish();
    println!("--- dialler ---\n{dout}\n{derr}\n--- listener ---\n{lout}\n{lerr}");
    assert_eq!(dcode, 0, "dialler failed");
    assert_eq!(lcode, 0, "listener failed");

    // Both ends report a direct path, no relay, and the same size and checksum.
    for out in [&dout, &lout] {
        assert_eq!(result_field(out, "status"), "ok");
        assert_eq!(result_field(out, "path"), "direct");
        assert_eq!(result_field(out, "relay_used"), "no");
        assert_eq!(result_field(out, "bytes"), "8388608");
        // Speed figures for the speed tests: elapsed seconds and MB/s on both ends.
        let secs: f64 = result_field(out, "seconds").parse().unwrap();
        let mbps: f64 = result_field(out, "mb_per_s").parse().unwrap();
        assert!(secs > 0.0 && mbps > 0.0, "seconds={secs} mb_per_s={mbps}");
        assert!(out.contains("Speed: 8.39 MB (8388608 bytes) in "), "{out}");
    }
    let hash = result_field(&dout, "blake3");
    assert_eq!(result_field(&lout, "blake3"), hash);
    assert!(
        dout.contains("Path at start: Direct, this computer (loopback)"),
        "{dout}"
    );

    // Independent check of the files on disk, outside the program under test.
    let (sent_size, sent_hash) =
        link_core::diag::testdata::hash_file(&send.join("evani-link-test-8MiB.bin")).unwrap();
    let (got_size, got_hash) =
        link_core::diag::testdata::hash_file(&recv.join("evani-link-test-8MiB.bin")).unwrap();
    assert_eq!((sent_size, got_size), (8 << 20, 8 << 20));
    assert_eq!(sent_hash, got_hash);
    assert_eq!(sent_hash.to_hex().as_str(), hash);
    assert!(!recv.join("evani-link-test-8MiB.bin.partial").exists());

    // Both saw the other's key: the dialler dialled exactly the listener's key.
    let listener_key = ticket["evlink1:".len()..].split('@').next().unwrap();
    assert!(lout.contains(&format!("This computer's key: {listener_key}")));
    assert!(dout.contains(&format!("Dialling key {listener_key}")));
    assert!(dout.contains(&format!("Other computer's key: {listener_key}")));
}

#[test]
fn mismatched_app_versions_refuse_with_a_plain_message() {
    let dir = test_dir("version-mismatch");
    let recv = dir.join("received");
    let (lcfg, dcfg) = (cfg(&dir, "listener"), cfg(&dir, "dialler"));
    // Paired while both ran the same version; one has "updated" since.
    pair(&lcfg, "Listener", &dcfg, "Dialler");

    let mut listener = Proc::start(&[
        "listen",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Listener",
        "--out-dir",
        s(&recv),
        "--app-version",
        "2.1.0",
        "--config-dir",
        s(&lcfg),
    ]);
    let ticket = listener.wait_for("TICKET ");
    let dialler = Proc::start(&[
        "connect",
        &ticket,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Dialler",
        "--size-mb",
        "1",
        "--work-dir",
        s(&dir.join("sent")),
        "--app-version",
        "2.0.0",
        "--config-dir",
        s(&dcfg),
    ]);
    let (dcode, dout, derr) = dialler.finish();
    let (lcode, lout, lerr) = listener.finish();
    println!("--- dialler ---\n{dout}\n{derr}\n--- listener ---\n{lout}\n{lerr}");

    assert_eq!(dcode, 2, "dialler should refuse with exit code 2");
    assert_eq!(lcode, 2, "listener should refuse with exit code 2");
    assert!(
        dout.contains(
            "REFUSED: Not connected: this computer runs Evani.Link 2.0.0 and the other computer (Listener"
        ),
        "{dout}"
    );
    assert!(
        dout.contains("runs 2.1.0. Both computers must run the same version."),
        "{dout}"
    );
    assert!(
        lout.contains(
            "REFUSED: Not connected: this computer runs Evani.Link 2.1.0 and the other computer (Dialler"
        ),
        "{lout}"
    );
    // Nothing was transferred.
    assert!(!recv.exists() || std::fs::read_dir(&recv).unwrap().next().is_none());
}

#[test]
fn a_ticket_with_the_wrong_key_does_not_connect() {
    let dir = test_dir("wrong-key");
    let recv = dir.join("received");

    let mut listener = Proc::start(&[
        "listen",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--out-dir",
        s(&recv),
        "--config-dir",
        s(&cfg(&dir, "listener")),
    ]);
    let ticket = listener.wait_for("TICKET ");
    // Same address, but somebody else's key.
    let addrs = ticket.split_once('@').unwrap().1;
    let other_key = iroh::SecretKey::from_bytes(&[42u8; 32]).public();
    let forged = format!("evlink1:{other_key}@{addrs}");

    // The dialler is paired with that other key, so it does dial; the computer
    // at the address must then prove it holds the key, and cannot.
    let dcfg = cfg(&dir, "dialler");
    let mut list = link_core::diag::trust::TrustList::new();
    list.pin(link_core::diag::trust::TrustedDevice {
        key: other_key,
        name: "Someone else".into(),
        os: "windows".into(),
        arch: "x86_64".into(),
        paired_at: 0,
    });
    list.save(&dcfg.join(link_core::diag::trust::TRUST_FILE))
        .unwrap();

    let dialler = Proc::start(&[
        "connect",
        &forged,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--size-mb",
        "1",
        "--work-dir",
        s(&dir.join("sent")),
        "--config-dir",
        s(&dcfg),
    ]);
    let (dcode, dout, derr) = dialler.finish();
    println!("--- dialler ---\n{dout}\n{derr}");
    assert_eq!(dcode, 1, "a wrong key must not connect");
    assert!(!dout.contains("status=ok"));
    assert!(
        derr.contains("could not prove it holds the key in the ticket"),
        "{derr}"
    );
    drop(listener);
    assert!(!recv.exists() || std::fs::read_dir(&recv).unwrap().next().is_none());
}

/// Sends a 1 MiB file from `send_cfg`'s computer to `listen_cfg`'s, with only
/// a ticket (no code). Returns (listener code, listener out, dialler code, dialler out).
fn transfer(
    dir: &Path,
    tag: &str,
    listen_cfg: &Path,
    send_cfg: &Path,
) -> (i32, String, i32, String) {
    let mut listener = Proc::start(&[
        "listen",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--out-dir",
        s(&dir.join(format!("received-{tag}"))),
        "--config-dir",
        s(listen_cfg),
    ]);
    let ticket = listener.wait_for("TICKET ");
    let dialler = Proc::start(&[
        "connect",
        &ticket,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--size-mb",
        "1",
        "--work-dir",
        s(&dir.join(format!("sent-{tag}"))),
        "--config-dir",
        s(send_cfg),
    ]);
    let (dcode, dout, derr) = dialler.finish();
    let (lcode, lout, lerr) = listener.finish();
    println!("--- {tag}: dialler ---\n{dout}\n{derr}\n--- {tag}: listener ---\n{lout}\n{lerr}");
    (lcode, lout, dcode, dout)
}

#[test]
fn pair_once_then_reconnect_without_the_code_both_ways() {
    let dir = test_dir("pair-reconnect");
    let (a, b) = (cfg(&dir, "a"), cfg(&dir, "b"));
    let (aout, bout) = pair(&a, "Omen", &b, "Desk PC");

    // Each pinned exactly the other's key, and says so in plain words.
    let a_key = line_after(&aout, "This computer's key: ");
    let b_key = line_after(&bout, "This computer's key: ");
    assert_ne!(a_key, b_key);
    assert_eq!(result_field(&aout, "status"), "paired");
    assert_eq!(result_field(&aout, "peer_key"), b_key);
    assert_eq!(result_field(&bout, "peer_key"), a_key);
    assert!(aout.contains("PAIRED with Desk PC ("), "{aout}");
    assert!(bout.contains("PAIRED with Omen ("), "{bout}");
    assert!(
        aout.contains("Path: Direct, this computer (loopback)"),
        "{aout}"
    );
    let code = line_after(&aout, "PAIR CODE ");
    assert!(
        link_core::diag::code::PairCode::parse(code).is_ok(),
        "{code}"
    );

    // The list is in each computer's settings folder.
    let a_list = devices(&a);
    assert!(
        a_list.contains("Desk PC (") && a_list.contains("count=1"),
        "{a_list}"
    );
    let b_list = devices(&b);
    assert!(
        b_list.contains("Omen (") && b_list.contains("count=1"),
        "{b_list}"
    );

    // Later, new processes, no code: B sends to A, then A sends to B.
    for (tag, listen_cfg, send_cfg, sender_key) in
        [("b-to-a", &a, &b, b_key), ("a-to-b", &b, &a, a_key)]
    {
        let (lcode, lout, dcode, dout) = transfer(&dir, tag, listen_cfg, send_cfg);
        assert_eq!((lcode, dcode), (0, 0), "{tag} failed");
        assert_eq!(result_field(&lout, "status"), "ok");
        assert_eq!(result_field(&dout, "status"), "ok");
        assert_eq!(result_field(&lout, "blake3"), result_field(&dout, "blake3"));
        assert!(lout.contains("It is a paired computer: "), "{lout}");
        assert_eq!(line_after(&lout, "Other computer's key: "), sender_key);
    }
}

#[test]
fn a_wrong_code_pairs_nothing_and_uses_the_code_up() {
    let dir = test_dir("wrong-code");
    let (a, b) = (cfg(&dir, "a"), cfg(&dir, "b"));
    let mut shows = Proc::start(&[
        "pair",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Omen",
        "--config-dir",
        s(&a),
    ]);
    let ticket = shows.wait_for("TICKET ");
    let code = shows.wait_for("PAIR CODE ");
    let wrong = link_core::diag::code::PairCode::parse(&code)
        .unwrap()
        .a_different_code()
        .to_string();
    let joins = Proc::start(&[
        "join",
        &ticket,
        &wrong,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Desk PC",
        "--config-dir",
        s(&b),
    ]);
    let (jcode, jout, jerr) = joins.finish();
    // The showing side ends after this one attempt: the code is used up.
    let (scode, sout, serr) = shows.finish();
    println!("--- shows ---\n{sout}\n{serr}\n--- joins ---\n{jout}\n{jerr}");

    assert_eq!(scode, 6, "pair should fail with exit code 6");
    assert_eq!(jcode, 6, "join should fail with exit code 6");
    assert!(
        sout.contains("This code is now used up, whatever happens."),
        "{sout}"
    );
    assert!(
        sout.contains("REFUSED: Pairing failed: the other computer did not have the right code."),
        "{sout}"
    );
    assert!(jout.contains("REFUSED: Pairing failed:"), "{jout}");
    assert!(jout.contains("Nothing was paired"), "{jout}");
    assert!(devices(&a).contains("count=0"));
    assert!(devices(&b).contains("count=0"));

    // A typo is caught before anything goes on the network.
    let (tcode, _, terr) =
        Proc::start(&["join", &ticket, "4-ambr-kite", "--config-dir", s(&b)]).finish();
    assert_eq!(tcode, 1);
    assert!(
        terr.contains("\"ambr\" is not one of the pairing code words"),
        "{terr}"
    );
}

#[test]
fn an_unknown_or_removed_computer_is_refused_before_anything_is_sent() {
    let dir = test_dir("refused");
    let recv = dir.join("received");
    let (a, b, stranger) = (cfg(&dir, "a"), cfg(&dir, "b"), cfg(&dir, "stranger"));
    let (_, bout) = pair(&a, "Omen", &b, "Old laptop");
    let b_key = line_after(&bout, "This computer's key: ").to_string();

    // A removes B from its list (a name with a space, typed as two words).
    let (fcode, fout, ferr) =
        Proc::start(&["forget", "Old", "laptop", "--config-dir", s(&a)]).finish();
    assert_eq!(fcode, 0, "{fout}\n{ferr}");
    assert!(fout.contains("Removed Old laptop (key "), "{fout}");
    assert_eq!(result_field(&fout, "peer_key"), b_key);
    assert!(devices(&a).contains("count=0"));
    let (ucode, _, uerr) = Proc::start(&["forget", "Nobody", "--config-dir", s(&a)]).finish();
    assert_eq!(ucode, 1);
    assert!(
        uerr.contains("No paired computer is called \"Nobody\""),
        "{uerr}"
    );

    let mut listener = Proc::start(&[
        "listen",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--name",
        "Omen",
        "--out-dir",
        s(&recv),
        "--config-dir",
        s(&a),
    ]);
    let ticket = listener.wait_for("TICKET ");

    // A stranger that never paired: it does not even dial.
    let (ccode, cout, cerr) = Proc::start(&[
        "connect",
        &ticket,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--size-mb",
        "1",
        "--work-dir",
        s(&dir.join("sent-stranger")),
        "--config-dir",
        s(&stranger),
    ])
    .finish();
    println!("--- stranger ---\n{cout}\n{cerr}");
    assert_eq!(ccode, 5, "the stranger should refuse with exit code 5");
    assert!(
        cout.contains(
            "REFUSED: Not connected: this computer is not paired with the computer in that ticket"
        ),
        "{cout}"
    );
    assert!(cout.contains("nothing was sent"), "{cout}");

    // B still lists A, but A removed B: A cuts it off right after the key check.
    let (bcode, bout2, berr) = Proc::start(&[
        "connect",
        &ticket,
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--size-mb",
        "1",
        "--work-dir",
        s(&dir.join("sent-removed")),
        "--config-dir",
        s(&b),
    ])
    .finish();
    println!("--- removed computer ---\n{bout2}\n{berr}");
    assert_eq!(
        bcode, 5,
        "the removed computer should be refused with exit code 5"
    );
    assert!(
        bout2.contains("REFUSED: Not connected: the other computer (key ")
            && bout2.contains("is not on its list of paired computers"),
        "{bout2}"
    );
    assert!(!bout2.contains("status=ok"));

    let refusal = listener.wait_for("REFUSED: ");
    let b_fp = link_core::diag::trust::fingerprint(&b_key.parse::<iroh::EndpointId>().unwrap());
    assert_eq!(b_fp.replace('-', ""), b_key[..16]);
    assert!(
        refusal.starts_with(&format!(
            "Refused a connection from an unknown computer (key {b_fp})"
        )),
        "{refusal}"
    );
    assert!(
        refusal.contains("nothing was sent to it and nothing it sent was read"),
        "{refusal}"
    );
    // The listener keeps waiting for its paired computer.
    listener.wait_for("Still waiting for a paired computer");

    // Someone tries to pair with it while it waits for a file: told in plain
    // words, and the listener does not stop waiting.
    let (jcode, _, jerr) = Proc::start(&[
        "join",
        &ticket,
        "4-amber-kite",
        "--bind",
        "127.0.0.1:0",
        "--no-portmap",
        "--config-dir",
        s(&stranger),
    ])
    .finish();
    assert_eq!(jcode, 1);
    assert!(
        jerr.contains("the other computer is not waiting to pair"),
        "{jerr}"
    );
    assert!(
        listener.child.try_wait().unwrap().is_none(),
        "the listener stopped waiting"
    );

    let seen = listener.seen.join("\n");
    assert!(!seen.contains("Connection from key"), "{seen}");
    assert!(!seen.contains("It is a paired computer"), "{seen}");
    drop(listener);
    // Nothing arrived.
    assert!(!recv.exists() || std::fs::read_dir(&recv).unwrap().next().is_none());
}
