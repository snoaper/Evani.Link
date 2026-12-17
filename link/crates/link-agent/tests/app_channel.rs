//! App messages and app files (0.6.0, `API.md` section 9) end to end: two real
//! `evani-link-agent` processes on this PC, each with its own settings folder, linked
//! over 127.0.0.1 and driven only through the local API, as Evani.App drives them.
//!
//! Nothing leaves this PC: introductions are off, the agents bind 127.0.0.1, local
//! discovery is off. Folders are temporary under `.evani/tmp/link-agent/`, and every
//! key-store entry an agent made is removed afterwards. No real input is touched.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use link_agent::{AgentDirs, product::forget_secrets, stop};
use link_api::{
    AppFileDirection, AppFileExpect, AppFileRequest, AppFileState, AppId, AppMessageRequest,
    AppMessageState, AppMessagesQuery, Client, DeviceId, JoinRequest, LinkState, PairingState,
    Sha256Hex,
};
use sha2::{Digest, Sha256};

const AGENT: &str = env!("CARGO_BIN_EXE_evani-link-agent");
/// A start limit on a busy shared PC, not a product timing (see product_loopback.rs).
const START_LIMIT: Duration = Duration::from_secs(180);
const CH: &str = "evani.sync";

macro_rules! wait_until {
    ($limit:expr, $what:expr, $cond:expr) => {{
        let started = Instant::now();
        loop {
            if $cond {
                break started.elapsed();
            }
            assert!(
                started.elapsed() < $limit,
                "timed out after {:?}: {}",
                $limit,
                $what
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }};
}

fn tmp_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-agent");
    std::fs::create_dir_all(&root).unwrap();
    root
}

struct Folder(tempfile::TempDir);

impl Folder {
    fn new(tag: &str) -> Self {
        Folder(
            tempfile::Builder::new()
                .prefix(&format!("{tag}-"))
                .tempdir_in(tmp_root())
                .unwrap(),
        )
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = forget_secrets(self.0.path());
    }
}

struct Agent {
    name: String,
    dir: PathBuf,
    child: Option<Child>,
    c: Client,
}

impl Agent {
    async fn start(name: &str, f: &Folder) -> Agent {
        let child = Command::new(AGENT)
            .arg("--config-dir")
            .arg(f.path())
            .env("EVANI_LINK_TEST_BIND", "127.0.0.1:0")
            .env("EVANI_LINK_INTRODUCTIONS", "off")
            .env("EVANI_LINK_DEVICE_NAME", name)
            .env("EVANI_LINK_TEST_FAST", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the agent");
        let c = Client::new(f.path().to_path_buf())
            .unwrap()
            .with_timeout(Duration::from_secs(40));
        let a = Agent {
            name: name.into(),
            dir: f.path().to_path_buf(),
            child: Some(child),
            c,
        };
        wait_until!(
            START_LIMIT,
            format!("{name} answers"),
            a.c.status().await.is_ok()
        );
        a
    }

    async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = self.c.quit().await;
            let end = Instant::now() + Duration::from_secs(20);
            while Instant::now() < end {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    async fn id(&self) -> DeviceId {
        self.c.status().await.unwrap().device.id
    }

    async fn link(&self, id: &DeviceId) -> Option<LinkState> {
        self.c
            .peers()
            .await
            .ok()?
            .into_iter()
            .find(|p| &p.id == id)
            .map(|p| p.link)
    }

    fn out_dir(&self) -> PathBuf {
        self.dir.join("app").join(CH).join("out")
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = stop::request_stop(&AgentDirs::under(&self.dir));
            let end = Instant::now() + Duration::from_secs(15);
            while Instant::now() < end {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn pair(a: &Agent, b: &Agent) {
    let offer = a.c.pairing_offer().await.unwrap();
    let join =
        b.c.pairing_join(&JoinRequest {
            code: offer.code.clone().unwrap(),
            ticket: offer.ticket.clone(),
        })
        .await
        .unwrap();
    wait_until!(
        Duration::from_secs(30),
        "both ask the question",
        a.c.pairing(&offer.id).await.unwrap().state == PairingState::ConfirmNeeded
            && b.c.pairing(&join.id).await.unwrap().state == PairingState::ConfirmNeeded
    );
    a.c.pairing_confirm(&offer.id).await.unwrap();
    b.c.pairing_confirm(&join.id).await.unwrap();
    wait_until!(
        Duration::from_secs(30),
        "paired",
        a.c.pairing(&offer.id).await.unwrap().state == PairingState::Paired
            && b.c.pairing(&join.id).await.unwrap().state == PairingState::Paired
    );
}

async fn both_ready(a: &Agent, b: &Agent) -> (DeviceId, DeviceId) {
    let (ia, ib) = (a.id().await, b.id().await);
    wait_until!(
        Duration::from_secs(60),
        format!("{} and {} are linked", a.name, b.name),
        a.link(&ib).await == Some(LinkState::Ready) && b.link(&ia).await == Some(LinkState::Ready)
    );
    (ia, ib)
}

fn mid(n: u32) -> AppId {
    let mut b = [0x5au8; 16];
    b[12..].copy_from_slice(&n.to_be_bytes());
    AppId::from_bytes(&b)
}

fn msg(to: &DeviceId, n: u32) -> AppMessageRequest {
    AppMessageRequest {
        to: to.clone(),
        channel: CH.into(),
        id: mid(n),
        body: format!("{{\"entry\":{n},\"text\":\"line \\\"{n}\\\"\\n\"}}"),
    }
}

/// Reads the inbox from `after` until `want` messages arrived (held GETs).
async fn read_all(b: &Agent, after: u64, want: usize) -> Vec<link_api::AppMessage> {
    let mut got = Vec::new();
    let mut cursor = after;
    let started = Instant::now();
    while got.len() < want {
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "only {} of {want} messages arrived",
            got.len()
        );
        let page =
            b.c.app_messages(&AppMessagesQuery {
                channel: CH.into(),
                after: cursor,
                limit: 500,
                wait_ms: 5_000,
            })
            .await
            .unwrap();
        cursor = page.next;
        got.extend(page.messages);
    }
    got
}

fn sha(bytes: &[u8]) -> Sha256Hex {
    Sha256Hex::from_bytes(&Sha256::digest(bytes).into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_messages_and_files_between_two_agents() {
    let (fa, fb) = (Folder::new("app-a"), Folder::new("app-b"));
    let a = Agent::start("Desk", &fa).await;
    let mut b = Agent::start("Omen", &fb).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // 1. In order, at least once, never twice; `from` is the link's key.
    let mut delivered = 0;
    for n in 1..=20 {
        let r = a.c.app_post_message(&msg(&ib, n)).await.unwrap();
        assert_eq!(r.to.id, ib);
        assert_eq!(r.to.name, "Omen");
        if r.state == AppMessageState::Delivered {
            delivered += 1;
        }
    }
    assert!(delivered > 0, "on a ready link messages arrive within 2 s");
    // A retry after a lost answer changes nothing.
    let again = a.c.app_post_message(&msg(&ib, 5)).await.unwrap();
    assert_eq!(again.id, mid(5));
    let got = read_all(&b, 0, 20).await;
    assert_eq!(
        got.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        (1..=20).map(mid).collect::<Vec<_>>(),
        "every message once, in the order posted"
    );
    for (i, m) in got.iter().enumerate() {
        assert_eq!(m.seq, i as u64 + 1);
        assert_eq!(m.from.id, ia, "from is the pinned key of the link");
        assert_eq!(m.from.name, "Desk");
        assert_eq!(
            m.body,
            msg(&ib, i as u32 + 1).body,
            "bodies arrive unchanged"
        );
        assert_eq!(m.channel, CH);
    }
    // Nothing more (the repeat did not arrive twice).
    let empty =
        b.c.app_messages(&AppMessagesQuery {
            channel: CH.into(),
            after: 20,
            limit: 100,
            wait_ms: 1_500,
        })
        .await
        .unwrap();
    assert!(empty.messages.is_empty());
    assert_eq!(empty.next, 20);
    b.c.app_ack(CH, 20).await.unwrap();

    // 2. Kept while the other PC is away, then delivered, still in order.
    b.stop().await;
    wait_until!(
        Duration::from_secs(30),
        "Desk sees Omen gone",
        a.link(&ib).await != Some(LinkState::Ready)
    );
    for n in 21..=30 {
        let r = a.c.app_post_message(&msg(&ib, n)).await.unwrap();
        assert_eq!(r.state, AppMessageState::Queued, "{}", r.text);
    }
    // A full restart of the sender's queue is on disk: nothing else needed.
    b = Agent::start("Omen", &fb).await;
    both_ready(&a, &b).await;
    let later = read_all(&b, 20, 10).await;
    assert_eq!(
        later.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        (21..=30).map(mid).collect::<Vec<_>>()
    );
    assert!(later.iter().all(|m| m.seq > 20), "numbers are never reused");
    let mut ids = HashSet::new();
    for m in got.iter().chain(later.iter()) {
        assert!(ids.insert(m.id.clone()), "no ID twice");
    }
    // Re-posting an old ID after the restart still changes nothing.
    let r = a.c.app_post_message(&msg(&ib, 3)).await.unwrap();
    assert_eq!(r.state, AppMessageState::Delivered);
    let none =
        b.c.app_messages(&AppMessagesQuery {
            channel: CH.into(),
            after: later.last().unwrap().seq,
            limit: 100,
            wait_ms: 1_500,
        })
        .await
        .unwrap();
    assert!(
        none.messages.is_empty(),
        "a repeat is never delivered again"
    );

    // 3. Ill-formed requests change nothing.
    let mut bad = msg(&ib, 99);
    bad.channel = "../evil".into();
    assert_eq!(
        a.c.app_post_message(&bad).await.unwrap_err().status(),
        Some(400)
    );
    let mut big = msg(&ib, 99);
    big.body = "x".repeat(262_145);
    assert_eq!(
        a.c.app_post_message(&big).await.unwrap_err().status(),
        Some(413)
    );
    let stranger = DeviceId::from_bytes(&[0x77; 32]);
    let e = a.c.app_post_message(&msg(&stranger, 99)).await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(404), "unknown_peer"));

    // 4. A file without an expectation is refused before any chunk.
    std::fs::create_dir_all(a.out_dir()).unwrap();
    let data: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(a.out_dir().join("snap.bundle"), &data).unwrap();
    let file = |id: AppId| AppFileRequest {
        to: ib.clone(),
        channel: CH.into(),
        id,
        file: "snap.bundle".into(),
        size: data.len() as u64,
        sha256: sha(&data),
    };
    let unexpected = mid(1000);
    a.c.app_send_file(&file(unexpected.clone())).await.unwrap();
    wait_until!(
        Duration::from_secs(60),
        "the unexpected file fails",
        a.c.app_file(&unexpected).await.unwrap().state == AppFileState::Failed
    );
    let f = a.c.app_file(&unexpected).await.unwrap();
    assert_eq!(f.failed.unwrap().code, link_api::AppFailCode::NotExpected);
    assert!(
        b.c.app_files(Some(CH)).await.unwrap().files.is_empty(),
        "the receiver holds no record of it"
    );
    assert!(
        !fb.path()
            .join("app")
            .join(CH)
            .join("in")
            .join(&ia.as_str()[..16])
            .join(unexpected.as_str())
            .exists()
    );

    // The wrong size is the same as no expectation.
    let wrong = mid(1001);
    b.c.app_expect_file(
        &wrong,
        &AppFileExpect {
            from: ia.clone(),
            channel: CH.into(),
            size: data.len() as u64 + 1,
            sha256: sha(&data),
        },
    )
    .await
    .unwrap();
    a.c.app_send_file(&file(wrong.clone())).await.unwrap();
    wait_until!(
        Duration::from_secs(60),
        "the wrong-size file fails",
        a.c.app_file(&wrong).await.unwrap().state == AppFileState::Failed
    );

    // 5. Expected: sent, checked and put where the receiving agent says.
    let good = mid(1002);
    let exp =
        b.c.app_expect_file(
            &good,
            &AppFileExpect {
                from: ia.clone(),
                channel: CH.into(),
                size: data.len() as u64,
                sha256: sha(&data),
            },
        )
        .await
        .unwrap();
    assert!(exp.ok && exp.expires_unix > 0);
    let sent = a.c.app_send_file(&file(good.clone())).await.unwrap();
    assert_eq!(sent.direction, AppFileDirection::Sent);
    wait_until!(
        Duration::from_secs(90),
        "the expected file arrives",
        b.c.app_file(&good)
            .await
            .is_ok_and(|f| f.state == AppFileState::Done)
    );
    let recv = b.c.app_file(&good).await.unwrap();
    assert_eq!(recv.direction, AppFileDirection::Received);
    assert_eq!(recv.peer.id, ia);
    let path = PathBuf::from(recv.path.clone().unwrap());
    // The agent names the place itself (the folder path here has `..` in it, the
    // agent's is absolute, so compare them resolved).
    let expected_place = fb
        .path()
        .join("app")
        .join(CH)
        .join("in")
        .join(&ia.as_str()[..16])
        .join(good.as_str());
    assert_eq!(
        std::fs::canonicalize(&path).unwrap(),
        std::fs::canonicalize(&expected_place).unwrap()
    );
    // Nothing else is left in the received folder (no partial folder).
    let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(left, vec![good.as_str().to_string()]);
    assert_eq!(std::fs::read(&path).unwrap(), data);
    wait_until!(
        Duration::from_secs(30),
        "the sender says done",
        a.c.app_file(&good).await.unwrap().state == AppFileState::Done
    );
    // The app's own file is never deleted by the agent.
    assert!(a.out_dir().join("snap.bundle").is_file());

    // 6. File names that leave the out folder are refused.
    let mut esc = file(mid(1003));
    esc.file = "..\\..\\api-token".into();
    assert_eq!(
        a.c.app_send_file(&esc).await.unwrap_err().status(),
        Some(400)
    );
    let mut changed = file(mid(1004));
    changed.size += 1;
    assert_eq!(
        a.c.app_send_file(&changed).await.unwrap_err().status(),
        Some(409)
    );

    // 7. The scope-app token may use the app routes and look, nothing else.
    let app_token = link_api::token::read_file(fb.path(), link_api::token::APP_TOKEN_FILE).unwrap();
    let full = link_api::token::read(fb.path()).unwrap();
    assert!(!app_token.matches(&full));
    let scoped = b.c.clone().with_token(app_token);
    scoped.status().await.unwrap();
    scoped.peers().await.unwrap();
    scoped.app_files(Some(CH)).await.unwrap();
    let e = scoped.settings().await.unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(403), "forbidden"));
    let e = scoped.remove_peer(&ia).await.unwrap_err();
    assert_eq!(e.status(), Some(403));

    // 8. Deleting a received file removes it; unpair deletes everything.
    b.c.app_delete_file(&good).await.unwrap();
    assert!(!path.exists());
    assert_eq!(b.c.app_file(&good).await.unwrap_err().status(), Some(404));
    a.c.app_post_message(&msg(&ib, 500)).await.unwrap();
    read_all(&b, later.last().unwrap().seq, 1).await;
    b.c.remove_peer(&ia).await.unwrap();
    let page =
        b.c.app_messages(&AppMessagesQuery {
            channel: CH.into(),
            after: 0,
            limit: 500,
            wait_ms: 0,
        })
        .await
        .unwrap();
    assert!(
        page.messages.is_empty(),
        "the unpaired PC's messages are gone"
    );
    assert!(b.c.app_files(None).await.unwrap().files.is_empty());
    assert!(
        !fb.path()
            .join("app")
            .join(CH)
            .join("in")
            .join(&ia.as_str()[..16])
            .exists()
    );
    wait_until!(
        Duration::from_secs(30),
        "the other side forgets the pairing too",
        a.c.peers().await.unwrap().iter().all(|p| p.id != ib)
    );
    // The paired list changes first, the app records a moment later.
    wait_until!(
        Duration::from_secs(10),
        "the other side forgets the app files too",
        a.c.app_files(None).await.unwrap().files.is_empty()
    );
    let e = a.c.app_post_message(&msg(&ib, 501)).await.unwrap_err();
    assert_eq!(e.code(), "unknown_peer");
}

/// The security review of 0.6.0 (`link/docs/SECURITY-REVIEW-0.6.0.md`), end to end:
/// M1 (an acknowledgement of the largest number), S1 (held reads are limited) and
/// M2 (a file swapped after it was posted never leaves).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_channel_security_review_fixes() {
    let (fa, fb) = (Folder::new("app-sec-a"), Folder::new("app-sec-b"));
    let a = Agent::start("Desk", &fa).await;
    let mut b = Agent::start("Omen", &fb).await;
    pair(&a, &b).await;
    let (ia, ib) = both_ready(&a, &b).await;

    // M1: `up_to` = u64::MAX acknowledges what is held and nothing that comes later,
    // now or after a restart.
    for n in 1..=3 {
        a.c.app_post_message(&msg(&ib, n)).await.unwrap();
    }
    read_all(&b, 0, 3).await;
    b.c.app_ack(CH, u64::MAX).await.unwrap();
    for n in 4..=5 {
        a.c.app_post_message(&msg(&ib, n)).await.unwrap();
    }
    let later = read_all(&b, 3, 2).await;
    assert_eq!(
        later.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![4, 5],
        "numbering goes on after the acknowledgement"
    );
    b.stop().await;
    b = Agent::start("Omen", &fb).await;
    both_ready(&a, &b).await;
    let kept = read_all(&b, 3, 2).await;
    assert_eq!(
        kept.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        vec![mid(4), mid(5)],
        "messages after an acknowledgement of u64::MAX survive a restart"
    );
    a.c.app_post_message(&msg(&ib, 6)).await.unwrap();
    let six = read_all(&b, 5, 1).await;
    assert_eq!(six[0].seq, 6);
    b.c.app_ack(CH, 6).await.unwrap();

    // S1: eight held reads at most; the ninth answers at once, the held ones still
    // get the next message.
    let mut held = Vec::new();
    for _ in 0..link_api::app::MAX_HELD_WAITS {
        let c = b.c.clone();
        held.push(tokio::spawn(async move {
            c.app_messages(&AppMessagesQuery {
                channel: CH.into(),
                after: 6,
                limit: 10,
                wait_ms: 20_000,
            })
            .await
            .unwrap()
        }));
    }
    // Let them all be held before the ninth.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let t = Instant::now();
    let ninth =
        b.c.app_messages(&AppMessagesQuery {
            channel: CH.into(),
            after: 6,
            limit: 10,
            wait_ms: 20_000,
        })
        .await
        .unwrap();
    assert!(ninth.messages.is_empty());
    assert!(
        t.elapsed() < Duration::from_secs(10),
        "the ninth held read answered at once ({:?})",
        t.elapsed()
    );
    a.c.app_post_message(&msg(&ib, 7)).await.unwrap();
    for h in held {
        let page = h.await.unwrap();
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, mid(7));
    }
    // Their places are free again.
    let t = Instant::now();
    let again =
        b.c.app_messages(&AppMessagesQuery {
            channel: CH.into(),
            after: 7,
            limit: 10,
            wait_ms: 1_500,
        })
        .await
        .unwrap();
    assert!(again.messages.is_empty());
    assert!(t.elapsed() >= Duration::from_millis(1_000), "held again");

    // M2: posted while Omen is away, then swapped for other content of the same
    // size: the sender refuses to send it and Omen gets nothing.
    std::fs::create_dir_all(a.out_dir()).unwrap();
    let data: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
    let other: Vec<u8> = data.iter().map(|b| b ^ 0x5a).collect();
    std::fs::write(a.out_dir().join("swap.bundle"), &data).unwrap();
    let fid = mid(2000);
    b.c.app_expect_file(
        &fid,
        &AppFileExpect {
            from: ia.clone(),
            channel: CH.into(),
            size: data.len() as u64,
            sha256: sha(&data),
        },
    )
    .await
    .unwrap();
    b.stop().await;
    wait_until!(
        Duration::from_secs(30),
        "Desk sees Omen gone",
        a.link(&ib).await != Some(LinkState::Ready)
    );
    let posted =
        a.c.app_send_file(&AppFileRequest {
            to: ib.clone(),
            channel: CH.into(),
            id: fid.clone(),
            file: "swap.bundle".into(),
            size: data.len() as u64,
            sha256: sha(&data),
        })
        .await
        .unwrap();
    assert_eq!(posted.state, AppFileState::Queued);
    std::fs::write(a.out_dir().join("swap.bundle"), &other).unwrap();
    b = Agent::start("Omen", &fb).await;
    both_ready(&a, &b).await;
    wait_until!(
        Duration::from_secs(60),
        "the swapped file fails on the sending side",
        a.c.app_file(&fid).await.unwrap().state == AppFileState::Failed
    );
    let f = a.c.app_file(&fid).await.unwrap();
    assert_eq!(f.failed.unwrap().code, link_api::AppFailCode::SourceChanged);
    assert!(
        b.c.app_file(&fid).await.is_err(),
        "Omen never saw a transfer start"
    );
    assert!(
        !fb.path()
            .join("app")
            .join(CH)
            .join("in")
            .join(&ia.as_str()[..16])
            .join(format!("{}.partial", fid.as_str()))
            .exists()
    );
}
