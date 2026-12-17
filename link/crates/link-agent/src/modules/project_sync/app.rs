//! App messages and app files between two Evani.Apps (0.6.0; `link/docs/API.md`
//! section 9, Evani.App's "Sync with…").
//!
//! Evani.Link only carries them: it never reads, runs or logs a body or a file.
//! Rules, each enforced here:
//! - Paired computers on a `ready` link only, on a direct path or the owner's own
//!   relay ([`link_core::node::Node::connection`] on the sending side; the node's
//!   stream routing and [`Product::app_link_ok`] on the receiving side).
//! - `from` is the pinned key of the link the data came in on, never anything the
//!   sender wrote.
//! - Messages: written to the outbox on disk before the answer
//!   ([`super::app_store`]), delivered in order per (computer, channel), at least
//!   once; the receiver drops an ID it holds or held. Quotas on both sides, the disk
//!   headroom and a rate limit per computer; when the receiver can't take a message
//!   it says "later" and the sender keeps it.
//! - Files: on the transfer engine. The receiving app must expect a file (same
//!   computer, channel, ID, size and SHA-256) or it is refused before any chunk
//!   moves; the receiving agent names the place itself, checks the whole-file
//!   SHA-256, then renames it into place. App files never enter the shared cache.
//! - Unpair deletes everything of that computer; `retention_days` applies.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream, VarInt},
};
use link_api::{
    self as api, ApiError, ApiResult, Event,
    app::{
        APP_HEADROOM_BYTES, AppFailCode, AppFileDirection as Dir, AppFileState as St,
        EXPECTATION_SECS, INCOMING_BURST, INCOMING_PER_SEC, MAX_CHANNEL_FILE_BYTES,
        MAX_EXPECTATIONS, MAX_HELD_WAITS, valid_channel,
    },
};
use link_entitlement::unix_now;
use link_proto::{
    StreamKind, TransferId, TransferManifest, TransferPurpose,
    app::{AppAck, AppFrame, MAX_APP_FRAME},
    read_frame, write_frame,
};
use link_transfer::{
    ExpectedTransfers, HubEvent, Outgoing, Reason, ReceivePlan, ReceivePolicy, TransferError,
    Words, to_wire,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, broadcast, watch};
use tracing::{info, warn};

use super::app_store::{self, MsgId, PeerKey, Posted, Received, Store, hex, unhex};
use crate::logs::{AppChange, RecordEvent};
use crate::product::{Product, convert};

/// How long a sender waits for the other computer's answer to one message.
const ACK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a receiving stream may sit idle.
const STREAM_IDLE: Duration = Duration::from_secs(120);
/// `POST /v1/app/messages` answers `delivered` if the other computer stored it
/// within this long.
const DELIVERED_WAIT: Duration = Duration::from_secs(2);
/// Progress of a file is published at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
/// Name of the files record in `<settings>/app`.
const FILES_FILE: &str = "files.json";
/// A transfer that claimed an expectation keeps it this long even before its
/// record shows it receiving (S3).
const CLAIM_GRACE_SECS: u64 = 120;
/// Anything in an `in` folder with no live record is removed once it is this old
/// (S4): a partial folder whose transfer was refused, crashed or was lost.
const ORPHAN_AGE: Duration = Duration::from_secs(3600);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The first 16 hex characters of a key: the folder of that computer's files.
fn short(k: &PeerKey) -> String {
    hex(&k[..8])
}

// ---------------------------------------------------------------------------
// The file records and expectations (`<settings>/app/files.json`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileRec {
    id: String,
    channel: String,
    direction: Dir,
    peer: String,
    size: u64,
    sha256: String,
    bytes_done: u64,
    state: St,
    state_text: String,
    path: Option<String>,
    failed: Option<api::AppFileFailed>,
    created: u64,
    updated: u64,
    transfer: String,
    /// Sent files: the file in the `out` folder.
    source: Option<String>,
    /// Sent files: the BLAKE3 of the content whose SHA-256 was checked, read in the
    /// same pass. The transfer's manifest must have it, so only the checked content
    /// can leave (security review 0.6.0, M2).
    #[serde(default)]
    blake3: Option<String>,
}

impl FileRec {
    fn key(&self) -> String {
        rec_key(self.direction, &self.peer, &self.channel, &self.id)
    }
}

fn rec_key(d: Dir, peer: &str, channel: &str, id: &str) -> String {
    let d = match d {
        Dir::Sent => "s",
        Dir::Received => "r",
    };
    format!("{d}:{peer}:{channel}:{id}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Expect {
    id: String,
    from: String,
    channel: String,
    size: u64,
    sha256: String,
    expires: u64,
    /// The one transfer taking this file (S3): another transfer for the same
    /// expectation is turned away while it runs.
    #[serde(default)]
    transfer: Option<String>,
    /// When `transfer` claimed it (Unix seconds).
    #[serde(default)]
    claimed: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Files {
    records: Vec<FileRec>,
    expected: Vec<Expect>,
}

impl Files {
    fn load(root: &Path) -> Files {
        std::fs::read(root.join(FILES_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, root: &Path) {
        let path = root.join(FILES_FILE);
        let tmp = path.with_extension("json.tmp");
        let r = serde_json::to_vec_pretty(self)
            .map_err(std::io::Error::other)
            .and_then(|b| app_store::write_synced(&tmp, &b))
            .and_then(|_| std::fs::rename(&tmp, &path));
        if let Err(e) = r {
            warn!("The app files record can't be saved: {e}");
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut FileRec> {
        self.records.iter_mut().find(|r| r.key() == key)
    }

    /// Bytes expected or held (received, not yet deleted) on a channel.
    fn channel_bytes(&self, channel: &str, now: u64) -> u64 {
        let e: u64 = self
            .expected
            .iter()
            .filter(|e| e.channel == channel && e.expires > now)
            .map(|e| e.size)
            .sum();
        let r: u64 = self
            .records
            .iter()
            .filter(|r| {
                r.channel == channel
                    && r.direction == Dir::Received
                    && matches!(r.state, St::Receiving | St::Done)
            })
            .map(|r| r.size)
            .sum();
        e + r
    }
}

// ---------------------------------------------------------------------------
// The receive policy: jobs as before, app files only when expected
// ---------------------------------------------------------------------------

struct Policy {
    jobs: Arc<ExpectedTransfers>,
    files: Arc<Mutex<Files>>,
    root: PathBuf,
    device_name: String,
}

impl Policy {
    fn refusal(&self, sender: &str) -> String {
        let w = Words {
            receiver: self.device_name.clone(),
            sender: sender.to_string(),
            file: "this file".into(),
            ..Default::default()
        };
        to_wire(Reason::NotExpected, &Reason::NotExpected.sentence(&w))
    }
}

impl ReceivePolicy for Policy {
    fn plan(
        &self,
        peer: &link_transfer::Peer,
        m: &TransferManifest,
    ) -> Result<ReceivePlan, String> {
        let TransferPurpose::AppFile {
            channel,
            id,
            sha256,
        } = &m.purpose
        else {
            return self.jobs.plan(peer, m);
        };
        if !valid_channel(channel) {
            return Err(self.refusal(&peer.name));
        }
        let (idh, shah, from) = (hex(id), hex(sha256), hex(peer.id.as_bytes()));
        let now = unix_now();
        let tid = m.transfer.hex();
        let mut f = self.files.lock().unwrap_or_else(|p| p.into_inner());
        let Files { records, expected } = &mut *f;
        let Some(e) = expected.iter_mut().find(|e| {
            e.from == from
                && &e.channel == channel
                && e.id == idh
                && e.sha256 == shah
                && e.expires > now
        }) else {
            return Err(self.refusal(&peer.name));
        };
        // One file, named by its ID, exactly the expected size: nothing from the
        // sender names a place here.
        let size = e.size;
        if m.files.len() != 1 || m.files[0].path != idh || m.files[0].size != size {
            return Err(self.refusal(&peer.name));
        }
        // S3: one transfer per expectation. Another transfer ID for the same file
        // waits while the first runs (it would write the same partial file).
        if let Some(other) = e.transfer.as_ref().filter(|t| **t != tid) {
            let running = records.iter().any(|r| {
                r.direction == Dir::Received && r.transfer == *other && r.state == St::Receiving
            });
            if running || now < e.claimed.saturating_add(CLAIM_GRACE_SECS) {
                let w = Words {
                    receiver: self.device_name.clone(),
                    ..Default::default()
                };
                return Err(to_wire(Reason::Busy, &Reason::Busy.sentence(&w)));
            }
        }
        e.transfer = Some(tid);
        e.claimed = now;
        drop(f);
        let dest = self
            .root
            .join(channel)
            .join("in")
            .join(short(peer.id.as_bytes()))
            .join(format!("{idh}.partial"));
        std::fs::create_dir_all(&dest).map_err(|e| {
            to_wire(
                Reason::WriteFailed,
                &format!("{} can't save app files ({e}).", self.device_name),
            )
        })?;
        Ok(ReceivePlan {
            dest,
            allowed_bytes: Some(size),
        })
    }

    fn grace(&self) -> Duration {
        self.jobs.grace()
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// A token bucket: messages a second one computer may deliver here.
struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Bucket {
    /// How long to wait before the next message may be taken (zero: take it now).
    fn take(&mut self) -> Duration {
        let now = Instant::now();
        let rate = f64::from(INCOMING_PER_SEC);
        self.tokens = (self.tokens + now.duration_since(self.last).as_secs_f64() * rate)
            .min(f64::from(INCOMING_BURST));
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Duration::ZERO
        } else {
            let wait = Duration::from_secs_f64((1.0 - self.tokens) / rate);
            self.tokens = 0.0;
            wait
        }
    }
}

type Canceller = Box<dyn Fn(&str) + Send + Sync>;

/// The app channel's state in the product.
pub(crate) struct AppState {
    pub(crate) root: PathBuf,
    store: Arc<Mutex<Store>>,
    files: Arc<Mutex<Files>>,
    /// Per computer: wakes its delivery loop.
    kicks: Mutex<HashMap<EndpointId, Arc<Notify>>>,
    /// Per computer: woken when its link becomes ready (waiting file sends).
    ready: Mutex<HashMap<EndpointId, Arc<Notify>>>,
    delivered: broadcast::Sender<(EndpointId, String, MsgId)>,
    arrived: watch::Sender<u64>,
    rates: Mutex<HashMap<EndpointId, Bucket>>,
    cancels: Mutex<HashMap<String, Canceller>>,
    sending: Mutex<HashSet<String>>,
    /// `GET /v1/app/messages` requests held open now (S1).
    held: Arc<AtomicUsize>,
}

/// One held `GET /v1/app/messages` (S1): at most [`MAX_HELD_WAITS`] at once, so held
/// requests never take the pipe connections the tray and the full-token client need.
struct HeldWait(Arc<AtomicUsize>);

impl HeldWait {
    fn take(n: &Arc<AtomicUsize>) -> Option<HeldWait> {
        let mut h = n.load(Ordering::SeqCst);
        loop {
            if h >= MAX_HELD_WAITS {
                return None;
            }
            match n.compare_exchange_weak(h, h + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(HeldWait(n.clone())),
                Err(now) => h = now,
            }
        }
    }
}

impl Drop for HeldWait {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl AppState {
    /// Opens `<settings>/app` (made if needed).
    pub(crate) fn open(settings: &Path) -> anyhow::Result<AppState> {
        let root = settings.join("app");
        let store = Store::open(&root).map_err(|e| {
            anyhow::anyhow!(
                "Evani.Link can't use its app folder {}: {e}",
                root.display()
            )
        })?;
        let files = Files::load(&root);
        Ok(AppState {
            store: Arc::new(Mutex::new(store)),
            files: Arc::new(Mutex::new(files)),
            root,
            kicks: Mutex::new(HashMap::new()),
            ready: Mutex::new(HashMap::new()),
            delivered: broadcast::channel(256).0,
            arrived: watch::channel(0).0,
            rates: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
            sending: Mutex::new(HashSet::new()),
            held: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// The transfer hub's policy: job transfers as before, app files only when
    /// expected.
    pub(crate) fn policy(
        &self,
        jobs: Arc<ExpectedTransfers>,
        device_name: &str,
    ) -> Arc<dyn ReceivePolicy> {
        Arc::new(Policy {
            jobs,
            files: self.files.clone(),
            root: self.root.clone(),
            device_name: device_name.to_string(),
        })
    }

    fn files(&self) -> std::sync::MutexGuard<'_, Files> {
        self.files.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn with_store<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> R + Send + 'static,
    ) -> ApiResult<R> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut s)
        })
        .await
        .map_err(|e| ApiError::internal(format!("Evani.Link's app store stopped: {e}.")))
    }

    fn notify(map: &Mutex<HashMap<EndpointId, Arc<Notify>>>, key: EndpointId) -> Arc<Notify> {
        map.lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(key)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }
}

/// A folder (or file) that is a link elsewhere: refused.
fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// `<root>/<channel>/out/<file>`, only when every part is a plain folder and the
/// file a plain file (no links, no junctions).
fn out_file(root: &Path, channel: &str, file: &str) -> Result<PathBuf, ApiError> {
    let refuse = || {
        ApiError::conflict(
            "conflict",
            format!(
                "{file} isn't a plain file in the channel's out folder, so it wasn't sent. Put \
                 the file itself (not a link) in app\\{channel}\\out\\ first."
            ),
        )
    };
    let chan = root.join(channel);
    let out = chan.join("out");
    for dir in [root, chan.as_path(), out.as_path()] {
        let m = std::fs::symlink_metadata(dir).map_err(|_| refuse())?;
        if !m.is_dir() || is_link(&m) {
            return Err(refuse());
        }
    }
    let path = out.join(file);
    let m = std::fs::symlink_metadata(&path).map_err(|_| refuse())?;
    if !m.is_file() || is_link(&m) {
        return Err(refuse());
    }
    Ok(path)
}

/// SHA-256 and size of a file.
fn sha256_file(path: &Path) -> std::io::Result<([u8; 32], u64)> {
    hash_file(path).map(|h| (h.sha256, h.size))
}

/// A file's SHA-256 and BLAKE3, read in one pass.
struct FileHashes {
    sha256: [u8; 32],
    blake3: [u8; 32],
    size: u64,
}

fn hash_file(path: &Path) -> std::io::Result<FileHashes> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut b = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let r = f.read(&mut buf)?;
        if r == 0 {
            break;
        }
        h.update(&buf[..r]);
        b.update(&buf[..r]);
        n += r as u64;
    }
    Ok(FileHashes {
        sha256: h.finalize().into(),
        blake3: *b.finalize().as_bytes(),
        size: n,
    })
}

/// Security review 0.6.0, M2: the content a transfer will send (its manifest, whose
/// chunks are checked again as they are read) is the content whose SHA-256 the app
/// gave. `checked_blake3` is the BLAKE3 read in the same pass as that SHA-256 when
/// the file was posted; without it (an older record) the file is read again for
/// both. A file swapped, changed or linked elsewhere after the post never leaves.
fn content_is_the_checked_one(
    out: &Outgoing,
    source: &Path,
    want_sha256: &[u8; 32],
    checked_blake3: Option<[u8; 32]>,
) -> bool {
    let [entry] = out.manifest.files.as_slice() else {
        return false;
    };
    match checked_blake3 {
        Some(b) => entry.blake3 == b,
        None => hash_file(source).is_ok_and(|h| {
            &h.sha256 == want_sha256 && h.blake3 == entry.blake3 && h.size == entry.size
        }),
    }
}

/// The transfer ID of an app file: the same for the same (to, channel, id), so a
/// send after a restart resumes on the other computer.
fn transfer_id(to: &PeerKey, channel: &str, id: &MsgId) -> TransferId {
    let mut h = blake3::Hasher::new();
    h.update(b"evani-link app file\0");
    h.update(to);
    h.update(channel.as_bytes());
    h.update(&[0]);
    h.update(id);
    let mut t = [0u8; 16];
    t.copy_from_slice(&h.finalize().as_bytes()[..16]);
    TransferId(t)
}

fn fail_code(e: &TransferError) -> AppFailCode {
    match e.reason() {
        Reason::NotExpected => AppFailCode::NotExpected,
        Reason::NoSpace => AppFailCode::NoSpace,
        Reason::SourceChanged | Reason::ReadFailed => AppFailCode::SourceChanged,
        Reason::HashFailed => AppFailCode::Checksum,
        Reason::ConnectionLost | Reason::TimedOut => AppFailCode::Lost,
        _ => AppFailCode::Other,
    }
}

// ---------------------------------------------------------------------------
// The product's side
// ---------------------------------------------------------------------------

impl Product {
    fn app_name(&self, key: &EndpointId) -> Option<String> {
        self.paired_list().get(key).map(|d| d.name.clone())
    }

    fn app_peer_ref(&self, key: &EndpointId) -> api::AppPeer {
        api::AppPeer {
            id: convert::device_id(key),
            name: self.app_name(key).unwrap_or_default(),
        }
    }

    /// The paired computer an API request names, with its name.
    fn app_target(&self, id: &api::DeviceId) -> ApiResult<(EndpointId, String)> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        let name = self.app_name(&key).ok_or_else(ApiError::unknown_peer)?;
        Ok((key, name))
    }

    fn app_premium(&self) -> ApiResult<()> {
        if self.own_claim().is_none() {
            return Err(ApiError::premium_needed(
                "App messages and files need Evani Premium on both computers.",
            ));
        }
        Ok(())
    }

    fn app_room(&self, need: u64) -> ApiResult<()> {
        if let Some(free) = link_transfer::free_space(&self.app.root)
            && free < need.saturating_add(APP_HEADROOM_BYTES)
        {
            return Err(ApiError::conflict(
                "conflict",
                format!(
                    "This computer needs {} free for that and has {}. Free some disk space, then \
                     try again.",
                    link_transfer::format_bytes_up(need.saturating_add(APP_HEADROOM_BYTES)),
                    link_transfer::format_bytes(free)
                ),
            ));
        }
        Ok(())
    }

    /// Retention, as the jobs use it (`EVANI_LINK_TEST_RETENTION_SECS` in tests).
    fn app_retention(&self) -> Duration {
        if let Some(s) = std::env::var_os("EVANI_LINK_TEST_RETENTION_SECS")
            .and_then(|v| v.to_string_lossy().parse::<u64>().ok())
        {
            return Duration::from_secs(s.max(1));
        }
        Duration::from_secs(u64::from(self.settings().retention_days.max(1)) * 24 * 3600)
    }

    /// Starts the app channel's background work: delivery to every paired computer,
    /// sends that were under way, received files, retention.
    pub(crate) fn app_start(self: &Arc<Self>) {
        let keys = self.paired_list().keys();
        for k in keys {
            self.app_kick(k);
        }
        let unfinished: Vec<String> = self
            .app
            .files()
            .records
            .iter()
            .filter(|r| r.direction == Dir::Sent && !r.state.is_end())
            .map(FileRec::key)
            .collect();
        for k in unfinished {
            self.app_spawn_send(k);
        }
        tokio::spawn(app_hub_events(self.me.clone(), self.hub.subscribe()));
        tokio::spawn(app_retention_loop(self.me.clone()));
    }

    /// A paired computer's link changed: a ready link sends what waits.
    pub(crate) fn app_on_peer(&self, st: &link_core::node::PeerStatus) {
        if st.state == link_core::handshake::LinkState::Ready {
            self.app_kick(st.key);
            AppState::notify(&self.app.ready, st.key).notify_waiters();
        }
    }

    /// Wakes (or starts) the delivery loop of one computer.
    fn app_kick(&self, key: EndpointId) {
        let new = !self
            .app
            .kicks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&key);
        let n = AppState::notify(&self.app.kicks, key);
        if new {
            tokio::spawn(app_deliver_loop(self.me.clone(), key, n.clone()));
        }
        n.notify_one();
    }

    /// Unpair (here or on the other computer): everything of that computer goes,
    /// both ways (messages, IDs, expectations, records, received files).
    pub(crate) fn app_forget_peer(&self, key: &EndpointId) {
        let k = *key.as_bytes();
        let peer = hex(&k);
        let gone: Vec<FileRec> = {
            let mut f = self.app.files();
            let gone = f
                .records
                .iter()
                .filter(|r| r.peer == peer)
                .cloned()
                .collect();
            f.records.retain(|r| r.peer != peer);
            f.expected.retain(|e| e.from != peer);
            f.save(&self.app.root);
            gone
        };
        for r in gone {
            self.app_stop_transfer(&r);
        }
        // The message store last: it rewrites its journals (slow on a busy disk), and
        // the records above are gone the moment the computer is (S7).
        {
            let store = self.app.store.clone();
            let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
            s.forget_peer(&k);
        }
        if let Ok(rd) = std::fs::read_dir(&self.app.root) {
            for e in rd.flatten() {
                let dir = e.path().join("in").join(short(&k));
                if dir.exists()
                    && let Err(e) = std::fs::remove_dir_all(&dir)
                {
                    warn!("Couldn't remove app files of an unpaired computer: {e}");
                }
            }
        }
        self.app
            .kicks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
        self.app
            .rates
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
    }

    /// Cancels a transfer under way for a record that is going.
    fn app_stop_transfer(&self, r: &FileRec) {
        if r.state.is_end() {
            return;
        }
        match r.direction {
            Dir::Sent => {
                if let Some(c) = self
                    .app
                    .cancels
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&r.key())
                {
                    c("cancelled");
                }
            }
            Dir::Received => {
                if let (Some(k), Some(t)) = (unhex::<32>(&r.peer), unhex::<16>(&r.transfer))
                    && let Ok(key) = EndpointId::from_bytes(&k)
                {
                    self.hub
                        .cancel_incoming(&key, &TransferId(t), "it is no longer wanted");
                }
            }
        }
    }

    fn app_file_view(&self, r: &FileRec) -> api::AppFile {
        let peer = unhex::<32>(&r.peer)
            .and_then(|k| EndpointId::from_bytes(&k).ok())
            .map(|k| self.app_peer_ref(&k))
            .unwrap_or_else(|| api::AppPeer {
                id: api::DeviceId::from_bytes(&[0; 32]),
                name: String::new(),
            });
        api::AppFile {
            id: api::AppId::parse(&r.id).unwrap_or_else(|_| api::AppId::from_bytes(&[0; 16])),
            channel: r.channel.clone(),
            direction: r.direction,
            peer,
            size: r.size,
            sha256: api::Sha256Hex::parse(&r.sha256)
                .unwrap_or_else(|_| api::Sha256Hex::from_bytes(&[0; 32])),
            bytes_done: r.bytes_done,
            state: r.state,
            state_text: r.state_text.clone(),
            path: if r.state == St::Done && r.direction == Dir::Received {
                r.path.clone()
            } else {
                None
            },
            failed: r.failed.clone(),
            created_unix: r.created,
            updated_unix: r.updated,
        }
    }

    /// Changes a record, saves, and publishes `app_file` (unless `quiet`).
    fn app_update(&self, key: &str, quiet: bool, f: impl FnOnce(&mut FileRec)) -> Option<FileRec> {
        let rec = {
            let mut files = self.app.files();
            let r = files.get_mut(key)?;
            f(r);
            r.updated = unix_now();
            let r = r.clone();
            if !quiet || r.state.is_end() {
                files.save(&self.app.root);
            }
            r
        };
        self.bus.publish(Event::AppFile {
            file: Box::new(self.app_file_view(&rec)),
        });
        Some(rec)
    }

    fn app_record(
        &self,
        peer_name: &str,
        channel: &str,
        change: AppChange,
        messages: u32,
        files: u32,
    ) {
        self.agent.record(&RecordEvent::App {
            peer_name: peer_name.to_string(),
            channel: channel.to_string(),
            change,
            messages,
            files,
        });
    }

    // ----- API: messages -----

    pub(crate) async fn app_post_message(
        &self,
        req: api::AppMessageRequest,
    ) -> ApiResult<api::AppMessagePosted> {
        let (key, name) = self.app_target(&req.to)?;
        self.app_premium()?;
        let k = *key.as_bytes();
        let id: MsgId = req.id.to_bytes();
        // Subscribe first, so a delivery right after the store is not missed.
        let mut delivered_rx = self.app.delivered.subscribe();
        let known = {
            let (channel, store) = (req.channel.clone(), self.app.store.clone());
            tokio::task::spawn_blocking(move || {
                store
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .delivered(&k, &channel, &id)
            })
            .await
            .ok()
            .flatten()
        };
        if known.is_none() {
            self.app_room(req.body.len() as u64)?;
        }
        let (channel, body) = (req.channel.clone(), req.body);
        let posted = self
            .app
            .with_store(move |s| s.post(&k, &channel, &id, &body, now_ms()))
            .await?;
        let delivered = match posted {
            Ok(Posted::Again { delivered }) => delivered,
            Ok(Posted::New { .. }) => {
                self.app_kick(key);
                if self.node.connection(&key).is_some() {
                    let wait = async {
                        loop {
                            match delivered_rx.recv().await {
                                Ok((p, c, i)) if p == key && c == req.channel && i == id => {
                                    return true;
                                }
                                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                                Err(_) => return false,
                            }
                        }
                    };
                    tokio::time::timeout(DELIVERED_WAIT, wait)
                        .await
                        .unwrap_or(false)
                } else {
                    false
                }
            }
            Err(app_store::StoreError::OutboxFull { messages, bytes }) => {
                return Err(ApiError::conflict(
                    "conflict",
                    format!(
                        "{name} has {messages} messages (or {}) waiting on this channel already, \
                         the most kept for one computer. Wait until {name} is back.",
                        link_transfer::format_bytes(bytes)
                    ),
                ));
            }
            Err(app_store::StoreError::TotalFull) => {
                return Err(ApiError::conflict(
                    "conflict",
                    "App messages on this computer have reached their limit. Wait until the \
                     other computers collect theirs.",
                ));
            }
            Err(app_store::StoreError::TooManyChannels) => {
                return Err(ApiError::conflict(
                    "conflict",
                    "This computer already keeps the most app channels it takes (16).",
                ));
            }
            Err(app_store::StoreError::Io(e)) => {
                return Err(ApiError::internal(format!(
                    "The message couldn't be saved on this computer: {e}."
                )));
            }
        };
        let (state, text) = if delivered {
            (
                api::AppMessageState::Delivered,
                format!("Delivered to {name}."),
            )
        } else if self.node.connection(&key).is_some() {
            (
                api::AppMessageState::Queued,
                format!("On its way to {name}."),
            )
        } else {
            (
                api::AppMessageState::Queued,
                format!("Waiting for {name} to come back."),
            )
        };
        Ok(api::AppMessagePosted {
            id: req.id,
            to: api::AppPeer { id: req.to, name },
            state,
            text,
        })
    }

    pub(crate) async fn app_messages(
        &self,
        q: api::AppMessagesQuery,
    ) -> ApiResult<api::AppMessagePage> {
        // Past the limit of held requests this one answers at once (S1).
        let held = (q.wait_ms > 0)
            .then(|| HeldWait::take(&self.app.held))
            .flatten();
        let wait_ms = if held.is_some() { q.wait_ms } else { 0 };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        // 0.6.2 (S3): this computer's own app reads this channel, so its inbox takes
        // the full limits from now on.
        {
            let channel = q.channel.clone();
            if let Err(e) = self.app.with_store(move |s| s.claim(&channel)).await? {
                tracing::debug!("Channel {} not marked as read here: {e:?}", q.channel);
            }
        }
        let mut arrived = self.app.arrived.subscribe();
        loop {
            arrived.borrow_and_update();
            let (channel, after, limit) = (q.channel.clone(), q.after, q.limit);
            let (items, more) = self
                .app
                .with_store(move |s| s.page(&channel, after, limit))
                .await?;
            if !items.is_empty() || tokio::time::Instant::now() >= deadline {
                let next = items.last().map(|i| i.q).unwrap_or(q.after);
                let messages = items
                    .into_iter()
                    .map(|i| {
                        let from = EndpointId::from_bytes(&i.msg.peer)
                            .map(|k| self.app_peer_ref(&k))
                            .unwrap_or_else(|_| api::AppPeer {
                                id: api::DeviceId::from_bytes(&i.msg.peer),
                                name: String::new(),
                            });
                        api::AppMessage {
                            seq: i.q,
                            from,
                            channel: q.channel.clone(),
                            id: api::AppId::from_bytes(&i.msg.id),
                            body: i.body,
                            sent_unix_ms: i.msg.sent,
                            received_unix_ms: i.msg.at,
                        }
                    })
                    .collect();
                return Ok(api::AppMessagePage {
                    messages,
                    next,
                    more,
                });
            }
            let _ = tokio::time::timeout_at(deadline, arrived.changed()).await;
        }
    }

    pub(crate) async fn app_ack(&self, req: api::AppAckRequest) -> ApiResult<api::Ack> {
        let (channel, up_to) = (req.channel.clone(), req.up_to);
        self.app
            .with_store(move |s| s.ack(&channel, up_to))
            .await?
            .map_err(|e| {
                ApiError::internal(format!("The acknowledgement couldn't be saved: {e}."))
            })?;
        Ok(api::Ack {
            ok: true,
            text: format!("Messages up to {} on {} are done.", req.up_to, req.channel),
        })
    }

    // ----- API: files -----

    pub(crate) async fn app_expect_file(
        &self,
        id: &api::AppId,
        req: api::AppFileExpect,
    ) -> ApiResult<api::AppExpected> {
        let (key, _name) = self.app_target(&req.from)?;
        let now = unix_now();
        let from = hex(key.as_bytes());
        // The channel's folders count against the channel limit too.
        let known_channel = self.app.root.join(&req.channel).is_dir();
        if !known_channel {
            let channels = std::fs::read_dir(&self.app.root)
                .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).count())
                .unwrap_or(0);
            if channels >= api::app::MAX_CHANNELS {
                return Err(ApiError::conflict(
                    "conflict",
                    "This computer already keeps the most app channels it takes (16).",
                ));
            }
        }
        {
            let f = self.app.files();
            let open = f
                .expected
                .iter()
                .filter(|e| {
                    e.channel == req.channel
                        && e.expires > now
                        && !(e.id == id.as_str() && e.from == from)
                })
                .count();
            if open >= MAX_EXPECTATIONS {
                return Err(ApiError::conflict(
                    "conflict",
                    format!(
                        "This channel already expects {MAX_EXPECTATIONS} files, the most at once. \
                         Wait for some to arrive, or remove an expectation."
                    ),
                ));
            }
            if f.channel_bytes(&req.channel, now) + req.size > MAX_CHANNEL_FILE_BYTES {
                return Err(ApiError::conflict(
                    "conflict",
                    "This channel's expected and received files would pass 16 GiB. Remove \
                     received files the app has taken in first.",
                ));
            }
        }
        self.app_room(req.size)?;
        std::fs::create_dir_all(self.app.root.join(&req.channel))
            .map_err(|e| ApiError::internal(format!("The app folder can't be made: {e}.")))?;
        let expires = now + EXPECTATION_SECS;
        {
            let mut f = self.app.files();
            f.expected
                .retain(|e| !(e.id == id.as_str() && e.from == from && e.channel == req.channel));
            f.expected.push(Expect {
                id: id.to_string(),
                from,
                channel: req.channel,
                size: req.size,
                sha256: req.sha256.to_string(),
                expires,
                transfer: None,
                claimed: 0,
            });
            f.save(&self.app.root);
        }
        Ok(api::AppExpected {
            ok: true,
            expires_unix: expires,
        })
    }

    pub(crate) async fn app_forget_expected(&self, id: &api::AppId) -> ApiResult<api::Ack> {
        // S6: a file already arriving for it stops too, and what arrived goes.
        let arriving: Vec<FileRec> = {
            let mut f = self.app.files();
            f.expected.retain(|e| e.id != id.as_str());
            let arriving = f
                .records
                .iter()
                .filter(|r| {
                    r.id == id.as_str() && r.direction == Dir::Received && !r.state.is_end()
                })
                .cloned()
                .collect();
            f.save(&self.app.root);
            arriving
        };
        for r in arriving {
            self.app_stop_transfer(&r);
            self.app_update(&r.key(), false, |r| {
                r.state = St::Cancelled;
                r.state_text = "Cancelled: this computer no longer expects it".into();
            });
            self.app_remove_received(&r);
        }
        Ok(api::Ack {
            ok: true,
            text: "That file is no longer expected.".into(),
        })
    }

    pub(crate) async fn app_send_file(&self, req: api::AppFileRequest) -> ApiResult<api::AppFile> {
        let (key, name) = self.app_target(&req.to)?;
        self.app_premium()?;
        let peer = hex(key.as_bytes());
        let rkey = rec_key(Dir::Sent, &peer, &req.channel, req.id.as_str());
        if let Some(r) = self.app.files().records.iter().find(|r| r.key() == rkey)
            && !matches!(r.state, St::Failed | St::Cancelled)
        {
            return Ok(self.app_file_view(r));
        }
        let path = out_file(&self.app.root, &req.channel, &req.file)?;
        let (size, sha) = (req.size, req.sha256.to_bytes());
        let p2 = path.clone();
        let hashed = tokio::task::spawn_blocking(move || hash_file(&p2))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(|_| {
                ApiError::conflict(
                    "conflict",
                    format!("{} can't be read, so it wasn't sent.", req.file),
                )
            })?;
        if hashed.size != size || hashed.sha256 != sha {
            return Err(ApiError::conflict(
                "conflict",
                format!(
                    "{} isn't the file described (its size or SHA-256 differs), so it wasn't sent.",
                    req.file
                ),
            ));
        }
        let now = unix_now();
        let rec = FileRec {
            id: req.id.to_string(),
            channel: req.channel.clone(),
            direction: Dir::Sent,
            peer,
            size,
            sha256: req.sha256.to_string(),
            bytes_done: 0,
            state: St::Queued,
            state_text: format!("Waiting for {name} to come back"),
            path: None,
            failed: None,
            created: now,
            updated: now,
            transfer: transfer_id(key.as_bytes(), &req.channel, &req.id.to_bytes()).hex(),
            source: Some(path.to_string_lossy().to_string()),
            blake3: Some(hex(&hashed.blake3)),
        };
        {
            let mut f = self.app.files();
            f.records.retain(|r| r.key() != rkey);
            f.records.push(rec.clone());
            f.save(&self.app.root);
        }
        self.bus.publish(Event::AppFile {
            file: Box::new(self.app_file_view(&rec)),
        });
        self.app_spawn_send(rkey);
        Ok(self.app_file_view(&rec))
    }

    fn app_spawn_send(&self, rkey: String) {
        if self
            .app
            .sending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(rkey.clone())
        {
            tokio::spawn(app_send_loop(self.me.clone(), rkey));
        }
    }

    pub(crate) async fn app_files(&self, channel: Option<String>) -> ApiResult<api::AppFileList> {
        let recs: Vec<FileRec> = self
            .app
            .files()
            .records
            .iter()
            .filter(|r| channel.as_ref().is_none_or(|c| &r.channel == c))
            .cloned()
            .collect();
        let mut files: Vec<api::AppFile> = recs.iter().map(|r| self.app_file_view(r)).collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.created_unix));
        Ok(api::AppFileList { files })
    }

    pub(crate) async fn app_file(&self, id: &api::AppId) -> ApiResult<api::AppFile> {
        let rec = self
            .app
            .files()
            .records
            .iter()
            .filter(|r| r.id == id.as_str())
            .max_by_key(|r| r.created)
            .cloned();
        rec.map(|r| self.app_file_view(&r)).ok_or_else(|| {
            ApiError::not_found("There is no app file with that ID on this computer.")
        })
    }

    pub(crate) async fn app_delete_file(&self, id: &api::AppId) -> ApiResult<api::Ack> {
        let gone: Vec<FileRec> = {
            let mut f = self.app.files();
            let gone: Vec<FileRec> = f
                .records
                .iter()
                .filter(|r| r.id == id.as_str())
                .cloned()
                .collect();
            f.records.retain(|r| r.id != id.as_str());
            f.save(&self.app.root);
            gone
        };
        if gone.is_empty() {
            return Err(ApiError::not_found(
                "There is no app file with that ID on this computer.",
            ));
        }
        for r in &gone {
            self.app_stop_transfer(r);
            if r.direction == Dir::Received {
                self.app_remove_received(r);
            }
        }
        Ok(api::Ack {
            ok: true,
            text: "The file and its record were removed.".into(),
        })
    }

    /// Deletes a received file (and what is left of its partial folder).
    fn app_remove_received(&self, r: &FileRec) {
        let Some(k) = unhex::<32>(&r.peer) else {
            return;
        };
        let dir = self.app.root.join(&r.channel).join("in").join(short(&k));
        let _ = std::fs::remove_file(dir.join(&r.id));
        let _ = std::fs::remove_dir_all(dir.join(format!("{}.partial", r.id)));
    }

    /// Deletes only the partial folder of a received file.
    fn app_remove_partial(&self, r: &FileRec) {
        let Some(k) = unhex::<32>(&r.peer) else {
            return;
        };
        let dir = self.app.root.join(&r.channel).join("in").join(short(&k));
        let _ = std::fs::remove_dir_all(dir.join(format!("{}.partial", r.id)));
    }

    // ----- receiving files -----

    fn app_incoming_started(
        &self,
        peer: EndpointId,
        transfer: TransferId,
        channel: String,
        id: [u8; 16],
        mut progress: watch::Receiver<link_transfer::Progress>,
    ) {
        let Some(name) = self.app_name(&peer) else {
            return;
        };
        let (ph, idh) = (hex(peer.as_bytes()), hex(&id));
        let rkey = rec_key(Dir::Received, &ph, &channel, &idh);
        let (size, sha) = {
            let f = self.app.files();
            f.expected
                .iter()
                .find(|e| e.from == ph && e.channel == channel && e.id == idh)
                .map(|e| (e.size, e.sha256.clone()))
                .unwrap_or((progress.borrow().total_bytes, String::new()))
        };
        let now = unix_now();
        {
            let mut f = self.app.files();
            let created = f.get_mut(&rkey).map(|r| r.created).unwrap_or(now);
            f.records.retain(|r| r.key() != rkey);
            f.records.push(FileRec {
                id: idh,
                channel,
                direction: Dir::Received,
                peer: ph,
                size,
                sha256: sha,
                bytes_done: progress.borrow().done_bytes,
                state: St::Receiving,
                state_text: format!("Receiving from {name}"),
                path: None,
                failed: None,
                created,
                updated: now,
                transfer: transfer.hex(),
                source: None,
                blake3: None,
            });
            f.save(&self.app.root);
        }
        self.app_update(&rkey, true, |_| {});
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut last = Instant::now() - PROGRESS_EVERY;
            while progress.changed().await.is_ok() {
                let done = progress.borrow_and_update().done_bytes;
                if last.elapsed() < PROGRESS_EVERY {
                    continue;
                }
                last = Instant::now();
                let Some(p) = me.upgrade() else { return };
                let going = p
                    .app
                    .files()
                    .records
                    .iter()
                    .any(|r| r.key() == rkey && r.state == St::Receiving);
                if !going {
                    return;
                }
                p.app_update(&rkey, true, |r| r.bytes_done = done);
            }
        });
    }

    async fn app_incoming_ended(
        &self,
        peer: EndpointId,
        transfer: TransferId,
        result: Result<Arc<link_transfer::Received>, TransferError>,
    ) {
        let (ph, th) = (hex(peer.as_bytes()), transfer.hex());
        let rec = self
            .app
            .files()
            .records
            .iter()
            .find(|r| r.direction == Dir::Received && r.peer == ph && r.transfer == th)
            .cloned();
        let Some(rec) = rec else { return };
        let rkey = rec.key();
        // Ended here already (its expectation was withdrawn): whatever arrived goes.
        if rec.state.is_end() {
            self.app_remove_partial(&rec);
            return;
        }
        let name = self.app_name(&peer).unwrap_or_default();
        // A transfer that did not end whole gives up its claim on the expectation,
        // so a fresh send may take it (S3).
        if !matches!(result, Ok(_) | Err(TransferError::Interrupted(..))) {
            let mut f = self.app.files();
            for e in f.expected.iter_mut() {
                if e.transfer.as_deref() == Some(th.as_str()) {
                    e.transfer = None;
                    e.claimed = 0;
                }
            }
        }
        match result {
            Ok(received) => {
                let in_dir = self
                    .app
                    .root
                    .join(&rec.channel)
                    .join("in")
                    .join(short(peer.as_bytes()));
                let partial_dir = in_dir.join(format!("{}.partial", rec.id));
                let arrived = received
                    .files
                    .first()
                    .cloned()
                    .unwrap_or_else(|| partial_dir.join(&rec.id));
                let fin = in_dir.join(&rec.id);
                let want = rec.sha256.clone();
                let (pd, fin2) = (partial_dir.clone(), fin.clone());
                let checked = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
                    let (got, _) = sha256_file(&arrived)?;
                    if hex(&got) != want {
                        let _ = std::fs::remove_dir_all(&pd);
                        return Ok(false);
                    }
                    let _ = std::fs::remove_file(&fin2);
                    std::fs::rename(&arrived, &fin2)?;
                    let _ = std::fs::remove_dir_all(&pd);
                    Ok(true)
                })
                .await;
                {
                    let mut f = self.app.files();
                    f.expected
                        .retain(|e| !(e.from == ph && e.channel == rec.channel && e.id == rec.id));
                }
                match checked {
                    Ok(Ok(true)) => {
                        self.app_update(&rkey, false, |r| {
                            r.state = St::Done;
                            r.bytes_done = r.size;
                            r.state_text = format!("Received from {name}");
                            r.path = Some(fin.to_string_lossy().to_string());
                        });
                        self.app_record(&name, &rec.channel, AppChange::Received, 0, 1);
                    }
                    Ok(Ok(false)) => {
                        self.app_update(&rkey, false, |r| {
                            r.state = St::Failed;
                            r.state_text =
                                format!("Failed: the file from {name} didn't match its SHA-256");
                            r.failed = Some(api::AppFileFailed {
                                code: AppFailCode::Checksum,
                                message: format!(
                                    "The file from {name} didn't match the SHA-256 this computer \
                                     expected, so it was deleted."
                                ),
                            });
                        });
                    }
                    Ok(Err(e)) => {
                        let _ = std::fs::remove_dir_all(&partial_dir);
                        self.app_update(&rkey, false, |r| {
                            r.state = St::Failed;
                            r.state_text = "Failed: it couldn't be saved".into();
                            r.failed = Some(api::AppFileFailed {
                                code: AppFailCode::Other,
                                message: format!(
                                    "The file couldn't be saved on this computer: {e}."
                                ),
                            });
                        });
                    }
                    Err(_) => {}
                }
            }
            Err(TransferError::Interrupted(..)) => {
                self.app_update(&rkey, false, |r| {
                    r.state_text = format!("Waiting for {name} to come back");
                });
            }
            Err(e) => {
                self.app_remove_received(&rec);
                let cancelled = matches!(e, TransferError::Cancelled(..));
                self.app_update(&rkey, false, |r| {
                    if cancelled {
                        r.state = St::Cancelled;
                        r.state_text = "Cancelled".into();
                    } else {
                        r.state = St::Failed;
                        r.state_text = format!("Failed: {}", e.sentence());
                        r.failed = Some(api::AppFileFailed {
                            code: fail_code(&e),
                            message: e.sentence().to_string(),
                        });
                    }
                });
            }
        }
    }

    /// True while data from `peer` may be taken: paired, and the link is ready on
    /// an allowed path.
    fn app_link_ok(&self, peer: &EndpointId) -> bool {
        self.paired_list().get(peer).is_some() && self.node.connection(peer).is_some()
    }
}

// ---------------------------------------------------------------------------
// Background tasks
// ---------------------------------------------------------------------------

/// Hub events → app file records.
async fn app_hub_events(me: Weak<Product>, mut rx: broadcast::Receiver<HubEvent>) {
    loop {
        let ev = match rx.recv().await {
            Ok(e) => e,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        let Some(p) = me.upgrade() else { return };
        match ev {
            HubEvent::IncomingStarted {
                peer,
                transfer,
                purpose: TransferPurpose::AppFile { channel, id, .. },
                progress,
            } => p.app_incoming_started(peer, transfer, channel, id, progress),
            // Checking a file of up to 4 GiB takes a while: never on this loop, or
            // the hub's events back up and an ended file is missed (S5).
            HubEvent::IncomingEnded {
                peer,
                transfer,
                result,
            } => {
                tokio::spawn(async move { p.app_incoming_ended(peer, transfer, result).await });
            }
            _ => {}
        }
    }
}

/// Retention: old messages, IDs, records and received files go (and the record
/// says so).
async fn app_retention_loop(me: Weak<Product>) {
    loop {
        let every = {
            let Some(p) = me.upgrade() else { return };
            let retention = p.app_retention();
            app_prune(&p, retention).await;
            (retention / 4).clamp(Duration::from_secs(1), Duration::from_secs(3600))
        };
        tokio::time::sleep(every).await;
    }
}

async fn app_prune(p: &Arc<Product>, retention: Duration) {
    let cutoff_ms = now_ms().saturating_sub(retention.as_millis() as u64);
    let cutoff = cutoff_ms / 1000;
    let expired = p
        .app
        .with_store(move |s| s.prune(cutoff_ms))
        .await
        .unwrap_or_default();
    let now = unix_now();
    let old: Vec<FileRec> = {
        let mut f = p.app.files();
        let before = (f.records.len(), f.expected.len());
        let old: Vec<FileRec> = f
            .records
            .iter()
            .filter(|r| r.updated < cutoff)
            .cloned()
            .collect();
        f.records.retain(|r| r.updated >= cutoff);
        f.expected.retain(|e| e.expires > now);
        if before != (f.records.len(), f.expected.len()) {
            f.save(&p.app.root);
        }
        old
    };
    let mut files_by_channel: HashMap<String, u32> = HashMap::new();
    for r in &old {
        p.app_stop_transfer(r);
        if r.direction == Dir::Received {
            p.app_remove_received(r);
        }
        *files_by_channel.entry(r.channel.clone()).or_default() += 1;
    }
    for e in &expired {
        let n = (e.inbox + e.outbox) as u32;
        let f = files_by_channel.remove(&e.channel).unwrap_or(0);
        info!(
            "{n} app message(s) and {f} app file(s) on {} were removed after the retention period.",
            e.channel
        );
        p.app_record("", &e.channel, AppChange::Expired, n, f);
    }
    for (c, f) in files_by_channel {
        info!("{f} app file(s) on {c} were removed after the retention period.");
        p.app_record("", &c, AppChange::Expired, 0, f);
    }
    // S4: partial folders and files nothing refers to any more (a transfer refused
    // after its folder was made, a crash, a lost event) go too.
    let live = live_received(&p.app.files());
    let root = p.app.root.clone();
    let removed = tokio::task::spawn_blocking(move || sweep_in_folders(&root, &live, ORPHAN_AGE))
        .await
        .unwrap_or(0);
    if removed > 0 {
        info!("{removed} leftover partial app file(s) were removed.");
    }
}

/// What may stay in the `in` folders: `(channel, sender's 16 hex, name)` for every
/// received file still under way (`<id>.partial`) or done (`<id>`).
fn live_received(f: &Files) -> HashSet<(String, String, String)> {
    let mut live = HashSet::new();
    for r in f.records.iter().filter(|r| r.direction == Dir::Received) {
        let Some(k) = unhex::<32>(&r.peer) else {
            continue;
        };
        let name = match r.state {
            St::Done => r.id.clone(),
            St::Receiving | St::Queued | St::Sending => format!("{}.partial", r.id),
            St::Failed | St::Cancelled => continue,
        };
        live.insert((r.channel.clone(), short(&k), name));
    }
    live
}

/// Removes everything under `<root>/<channel>/in/<sender>/` that is not `live` and
/// was last changed more than `min_age` ago. Returns how many entries went. Never
/// follows a link: a link found there is removed as itself.
fn sweep_in_folders(
    root: &Path,
    live: &HashSet<(String, String, String)>,
    min_age: Duration,
) -> usize {
    let old = |m: &std::fs::Metadata| {
        m.modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= min_age)
    };
    let mut removed = 0;
    let Ok(chans) = std::fs::read_dir(root) else {
        return 0;
    };
    for c in chans.flatten() {
        let channel = c.file_name().to_string_lossy().to_string();
        if !valid_channel(&channel) {
            continue;
        }
        let in_dir = c.path().join("in");
        match std::fs::symlink_metadata(&in_dir) {
            Ok(m) if m.is_dir() && !is_link(&m) => {}
            _ => continue,
        }
        let Ok(senders) = std::fs::read_dir(&in_dir) else {
            continue;
        };
        for sd in senders.flatten() {
            let sender = sd.file_name().to_string_lossy().to_string();
            match std::fs::symlink_metadata(sd.path()) {
                Ok(m) if m.is_dir() && !is_link(&m) => {}
                _ => continue,
            }
            let Ok(entries) = std::fs::read_dir(sd.path()) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if live.contains(&(channel.clone(), sender.clone(), name)) {
                    continue;
                }
                let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                    continue;
                };
                if !old(&m) {
                    continue;
                }
                let gone = if m.is_dir() && !is_link(&m) {
                    std::fs::remove_dir_all(e.path())
                } else if m.is_dir() {
                    std::fs::remove_dir(e.path())
                } else {
                    std::fs::remove_file(e.path())
                };
                if gone.is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// One computer's delivery loop: sends what waits, oldest first, whenever its link
/// is ready; backs off while the other computer says "later".
async fn app_deliver_loop(me: Weak<Product>, key: EndpointId, kick: Arc<Notify>) {
    let mut wait = Duration::from_secs(60);
    loop {
        let _ = tokio::time::timeout(wait, kick.notified()).await;
        let Some(p) = me.upgrade() else { return };
        if p.app_name(&key).is_none() {
            p.app
                .kicks
                .lock()
                .unwrap_or_else(|x| x.into_inner())
                .remove(&key);
            return;
        }
        let Some(conn) = p.node.connection(&key) else {
            wait = Duration::from_secs(60);
            continue;
        };
        match app_deliver_round(&p, key, conn).await {
            Ok(Round::Done) => wait = Duration::from_secs(60),
            Ok(Round::More) => wait = Duration::ZERO,
            Ok(Round::Later) => {
                wait = if wait.is_zero() || wait >= Duration::from_secs(60) {
                    Duration::from_secs(2)
                } else {
                    (wait * 2).min(Duration::from_secs(30))
                }
            }
            Err(e) => {
                tracing::debug!("app delivery round ended: {e}");
                wait = Duration::from_secs(3);
            }
        }
    }
}

enum Round {
    Done,
    More,
    Later,
}

async fn app_deliver_round(
    p: &Arc<Product>,
    key: EndpointId,
    conn: iroh::endpoint::Connection,
) -> anyhow::Result<Round> {
    let k = *key.as_bytes();
    let channels = {
        let s = p.app.store.lock().unwrap_or_else(|x| x.into_inner());
        s.pending_channels(&k)
    };
    if channels.is_empty() {
        return Ok(Round::Done);
    }
    let (mut send, mut recv) = conn.open_bi().await?;
    let _ = send.set_priority(StreamKind::App.priority());
    tokio::io::AsyncWriteExt::write_all(&mut send, &[StreamKind::App as u8]).await?;
    let name = p.app_name(&key).unwrap_or_default();
    let mut later = false;
    for channel in channels {
        let mut sent = 0u32;
        loop {
            let next = {
                let (store, c) = (p.app.store.clone(), channel.clone());
                tokio::task::spawn_blocking(move || {
                    store
                        .lock()
                        .unwrap_or_else(|x| x.into_inner())
                        .next_out(&k, &c)
                })
                .await?
            };
            let Some((m, body)) = next else { break };
            write_frame(
                &mut send,
                &AppFrame::Msg {
                    channel: channel.clone(),
                    id: m.id,
                    seq: m.seq,
                    sent_unix_ms: m.at,
                    body,
                },
                MAX_APP_FRAME,
            )
            .await?;
            let ack: AppFrame = tokio::time::timeout(ACK_TIMEOUT, read_frame(&mut recv, 1024))
                .await
                .map_err(|_| anyhow::anyhow!("no answer in time"))??;
            let AppFrame::Ack { seq, outcome } = ack else {
                anyhow::bail!("an app stream answered out of turn");
            };
            anyhow::ensure!(seq == m.seq, "an app stream answered the wrong message");
            match outcome {
                AppAck::Stored | AppAck::Duplicate | AppAck::Refused => {
                    let delivered = outcome != AppAck::Refused;
                    if !delivered {
                        warn!("{name} refused an app message on {channel}; it was dropped.");
                    }
                    let (store, c) = (p.app.store.clone(), channel.clone());
                    tokio::task::spawn_blocking(move || {
                        store
                            .lock()
                            .unwrap_or_else(|x| x.into_inner())
                            .sent(&k, &c, m.seq, delivered)
                    })
                    .await?;
                    if delivered {
                        sent += 1;
                        let _ = p.app.delivered.send((key, channel.clone(), m.id));
                    }
                }
                AppAck::Later => {
                    later = true;
                    break;
                }
            }
        }
        if sent > 0 {
            p.app_record(&name, &channel, AppChange::Sent, sent, 0);
        }
    }
    let _ = send.finish();
    if later {
        return Ok(Round::Later);
    }
    let more = !p
        .app
        .store
        .lock()
        .unwrap_or_else(|x| x.into_inner())
        .pending_channels(&k)
        .is_empty();
    Ok(if more { Round::More } else { Round::Done })
}

/// What one incoming app stream stored, by channel. It goes into the record when the
/// stream ends, also when its task is ended from outside (project sync stopped or
/// failed on that transport, or the agent stops) or by a fault.
struct ReceivedTally {
    me: Weak<Product>,
    name: String,
    counts: HashMap<String, u32>,
}

impl Drop for ReceivedTally {
    fn drop(&mut self) {
        if self.counts.is_empty() {
            return;
        }
        let me = self.me.clone();
        let name = std::mem::take(&mut self.name);
        let counts = std::mem::take(&mut self.counts);
        // A fault in the record can't become a second one while a fault unwinds.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            if let Some(p) = me.upgrade() {
                for (c, n) in counts {
                    p.app_record(&name, &c, AppChange::Received, n, 0);
                }
            }
        }));
    }
}

/// An app stream from a paired computer: store each message, answer each.
pub(crate) async fn app_serve(
    me: Weak<Product>,
    peer: EndpointId,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let refuse = |mut recv: RecvStream| {
        let _ = recv.stop(VarInt::from_u32(link_proto::close_code::PROTOCOL_VIOLATION));
    };
    let Some(p) = me.upgrade() else {
        return refuse(recv);
    };
    if !p.app_link_ok(&peer) {
        return refuse(recv);
    }
    let _ = send.set_priority(StreamKind::App.priority());
    let mut tally = ReceivedTally {
        me: me.clone(),
        name: p.app_name(&peer).unwrap_or_default(),
        counts: HashMap::new(),
    };
    let k = *peer.as_bytes();
    drop(p);
    loop {
        let frame = match tokio::time::timeout(
            STREAM_IDLE,
            read_frame::<_, AppFrame>(&mut recv, MAX_APP_FRAME),
        )
        .await
        {
            Ok(Ok(f)) => f,
            _ => break,
        };
        let AppFrame::Msg {
            channel,
            id,
            seq,
            sent_unix_ms,
            body,
        } = frame
        else {
            break;
        };
        let Some(p) = me.upgrade() else { break };
        // Still paired, still on an allowed path, for every message.
        if !p.app_link_ok(&peer) {
            break;
        }
        // Rate limit: a computer sending too fast is slowed down, not dropped.
        let wait = p
            .app
            .rates
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .entry(peer)
            .or_insert_with(|| Bucket {
                tokens: f64::from(INCOMING_BURST),
                last: Instant::now(),
            })
            .take();
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let room = link_transfer::free_space(&p.app.root)
            .is_none_or(|f| f >= APP_HEADROOM_BYTES + body.len() as u64);
        let outcome = if !room {
            Some(Received::Later)
        } else {
            let (c, p2) = (channel.clone(), p.clone());
            // Checked again under the store's lock (S7): unpairing takes the lock
            // after the computer left the paired list, so nothing from it is stored
            // after its messages were deleted.
            p.app
                .with_store(move |s| {
                    if !p2.app_link_ok(&peer) {
                        return None;
                    }
                    Some(s.receive(&k, &c, &id, sent_unix_ms, &body, now_ms()))
                })
                .await
                .unwrap_or(Some(Received::Later))
        };
        let Some(outcome) = outcome else { break };
        let ack = match outcome {
            Received::Stored { q } => {
                p.app.arrived.send_modify(|n| *n += 1);
                p.bus.publish(Event::AppMessage {
                    channel: channel.clone(),
                    seq: q,
                    from: p.app_peer_ref(&peer),
                });
                *tally.counts.entry(channel.clone()).or_default() += 1;
                AppAck::Stored
            }
            Received::Duplicate => AppAck::Duplicate,
            // Not read here (S3): the sender keeps it and tries again later; the wire
            // answer stays one 0.6.1 understands.
            Received::Later | Received::NotReadHere => AppAck::Later,
            Received::Refused => AppAck::Refused,
        };
        if write_frame(&mut send, &AppFrame::Ack { seq, outcome: ack }, 1024)
            .await
            .is_err()
        {
            break;
        }
    }
    let _ = send.finish();
    // What arrived goes into the record as `tally` goes.
    drop(tally);
}

/// Sends one app file until it is done, failed or cancelled; waits while the link
/// is down and resumes after a drop.
async fn app_send_loop(me: Weak<Product>, rkey: String) {
    struct Running(Weak<Product>, String);
    impl Drop for Running {
        fn drop(&mut self) {
            if let Some(p) = self.0.upgrade() {
                p.app
                    .sending
                    .lock()
                    .unwrap_or_else(|x| x.into_inner())
                    .remove(&self.1);
                p.app
                    .cancels
                    .lock()
                    .unwrap_or_else(|x| x.into_inner())
                    .remove(&self.1);
            }
        }
    }
    let _running = Running(me.clone(), rkey.clone());
    let mut outgoing: Option<Arc<Outgoing>> = None;
    loop {
        let Some(p) = me.upgrade() else { return };
        let Some(rec) = p
            .app
            .files()
            .records
            .iter()
            .find(|r| r.key() == rkey)
            .cloned()
        else {
            return;
        };
        if rec.state.is_end() {
            return;
        }
        let Some(key) = unhex::<32>(&rec.peer).and_then(|k| EndpointId::from_bytes(&k).ok()) else {
            return;
        };
        let Some(name) = p.app_name(&key) else { return };
        let Some(conn) = p.node.connection(&key) else {
            if rec.state != St::Queued {
                p.app_update(&rkey, false, |r| {
                    r.state = St::Queued;
                    r.state_text = format!("Waiting for {name} to come back");
                });
            }
            let ready = AppState::notify(&p.app.ready, key);
            drop(p);
            let _ = tokio::time::timeout(Duration::from_secs(10), ready.notified()).await;
            continue;
        };
        let fail = |p: &Product, code: AppFailCode, message: String| {
            p.app_update(&rkey, false, |r| {
                r.state = St::Failed;
                r.state_text = format!("Failed: {message}");
                r.failed = Some(api::AppFileFailed { code, message });
            });
        };
        if outgoing.is_none() {
            let (Some(id), Some(sha), Some(src)) = (
                unhex::<16>(&rec.id),
                unhex::<32>(&rec.sha256),
                rec.source.clone(),
            ) else {
                return;
            };
            let purpose = TransferPurpose::AppFile {
                channel: rec.channel.clone(),
                id,
                sha256: sha,
            };
            let tid = transfer_id(key.as_bytes(), &rec.channel, &id);
            let changed = || {
                fail(
                    &p,
                    AppFailCode::SourceChanged,
                    "the file in the out folder changed or went before it was sent.".into(),
                )
            };
            // M2: still a plain file in the channel's out folder (no link or junction
            // put there since it was posted) ...
            let src = PathBuf::from(src);
            let Some(file_name) = src.file_name().and_then(|n| n.to_str()) else {
                return changed();
            };
            if out_file(&p.app.root, &rec.channel, file_name).ok().as_ref() != Some(&src) {
                return changed();
            }
            let checked_blake3 = rec.blake3.as_deref().and_then(unhex::<32>);
            let built =
                Outgoing::from_files(tid, purpose, vec![(rec.id.clone(), src.clone())]).await;
            // ... and the content the transfer will carry is the content checked.
            let built = match built {
                Ok(o) if o.total_bytes() == rec.size => {
                    let (o, s2) = (Arc::new(o), src.clone());
                    let o2 = o.clone();
                    let same = tokio::task::spawn_blocking(move || {
                        content_is_the_checked_one(&o2, &s2, &sha, checked_blake3)
                    })
                    .await
                    .unwrap_or(false);
                    same.then_some(o)
                }
                _ => None,
            };
            match built {
                Some(o) => outgoing = Some(o),
                None => return changed(),
            }
        }
        let Some(out) = outgoing.clone() else { return };
        p.app_update(&rkey, false, |r| {
            r.state = St::Sending;
            r.state_text = format!("Sending to {name}");
        });
        let peer = link_transfer::Peer::new(key, name.clone()).with_gate(
            crate::product::peerlink::gate(p.node.clone(), key, name.clone()),
        );
        let task = p.hub.send(conn, peer, out);
        p.app
            .cancels
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .insert(rkey.clone(), Box::new(task.canceller()));
        let mut progress = task.progress();
        drop(p);
        let wait = task.wait();
        tokio::pin!(wait);
        let mut last = Instant::now();
        let result = loop {
            tokio::select! {
                r = &mut wait => break r,
                changed = progress.changed() => {
                    if changed.is_err() { continue; }
                    let done = progress.borrow_and_update().done_bytes;
                    if last.elapsed() >= PROGRESS_EVERY {
                        last = Instant::now();
                        if let Some(p) = me.upgrade() {
                            p.app_update(&rkey, true, |r| r.bytes_done = done);
                        }
                    }
                }
            }
        };
        let Some(p) = me.upgrade() else { return };
        p.app
            .cancels
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .remove(&rkey);
        // Deleted meanwhile (DELETE, unpair): nothing more to say.
        if !p.app.files().records.iter().any(|r| r.key() == rkey) {
            return;
        }
        match result {
            Ok(_) => {
                p.app_update(&rkey, false, |r| {
                    r.state = St::Done;
                    r.bytes_done = r.size;
                    r.state_text = format!("Sent to {name}");
                });
                p.app_record(&name, &rec.channel, AppChange::Sent, 0, 1);
                return;
            }
            Err(TransferError::Interrupted(..)) => {
                drop(p);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(TransferError::Declined(Reason::Busy, _)) => {
                drop(p);
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            Err(TransferError::Cancelled(..)) => {
                p.app_update(&rkey, false, |r| {
                    r.state = St::Cancelled;
                    r.state_text = "Cancelled".into();
                });
                return;
            }
            Err(e) => return fail(&p, fail_code(&e), e.sentence().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_ids_are_stable_and_distinct() {
        let a = transfer_id(&[1; 32], "evani.sync", &[2; 16]);
        assert_eq!(a, transfer_id(&[1; 32], "evani.sync", &[2; 16]));
        assert_ne!(a, transfer_id(&[1; 32], "evani.syncx", &[2; 16]));
        assert_ne!(a, transfer_id(&[3; 32], "evani.sync", &[2; 16]));
    }

    /// Security review 0.6.0, S4: leftovers in the `in` folders go once old enough;
    /// files a record still needs stay.
    #[test]
    fn the_sweep_removes_only_old_leftovers() {
        let dir = crate::testutil::test_dir();
        let root = dir.path().join("app");
        let sender = "a1a1a1a1a1a1a1a1";
        let inbox = root.join("evani.sync").join("in").join(sender);
        std::fs::create_dir_all(inbox.join("01.partial")).unwrap();
        std::fs::write(inbox.join("01.partial").join("01"), b"half").unwrap();
        std::fs::create_dir_all(inbox.join("02.partial")).unwrap();
        std::fs::write(inbox.join("03"), b"done").unwrap();
        std::fs::write(inbox.join("04"), b"no record").unwrap();
        let live: HashSet<(String, String, String)> = [
            ("evani.sync", sender, "02.partial"),
            ("evani.sync", sender, "03"),
        ]
        .into_iter()
        .map(|(c, s, n)| (c.to_string(), s.to_string(), n.to_string()))
        .collect();
        // Too new: nothing goes.
        assert_eq!(sweep_in_folders(&root, &live, Duration::from_secs(3600)), 0);
        assert_eq!(sweep_in_folders(&root, &live, Duration::ZERO), 2);
        assert!(!inbox.join("01.partial").exists());
        assert!(!inbox.join("04").exists());
        assert!(inbox.join("02.partial").is_dir());
        assert!(inbox.join("03").is_file());
    }

    /// The `live` set: done files by name, files under way by their partial folder,
    /// ended ones not at all.
    #[test]
    fn live_received_names() {
        let rec = |id: &str, state: St, direction: Dir| FileRec {
            id: id.into(),
            channel: "evani.sync".into(),
            direction,
            peer: hex(&[0xa1; 32]),
            size: 1,
            sha256: String::new(),
            bytes_done: 0,
            state,
            state_text: String::new(),
            path: None,
            failed: None,
            created: 0,
            updated: 0,
            transfer: String::new(),
            source: None,
            blake3: None,
        };
        let f = Files {
            records: vec![
                rec("aa", St::Done, Dir::Received),
                rec("bb", St::Receiving, Dir::Received),
                rec("cc", St::Failed, Dir::Received),
                rec("dd", St::Done, Dir::Sent),
            ],
            expected: vec![],
        };
        let live = live_received(&f);
        let s = "a1a1a1a1a1a1a1a1".to_string();
        let c = "evani.sync".to_string();
        assert_eq!(live.len(), 2);
        assert!(live.contains(&(c.clone(), s.clone(), "aa".into())));
        assert!(live.contains(&(c, s, "bb.partial".into())));
    }

    /// M2: only the content whose SHA-256 was checked when the file was posted
    /// may leave, even if the file is swapped for another of the same size later.
    #[tokio::test]
    async fn only_the_checked_content_is_sent() {
        let dir = crate::testutil::test_dir();
        let f = dir.path().join("a.bundle");
        std::fs::write(&f, b"the checked content").unwrap();
        let checked = hash_file(&f).unwrap();
        let build = || async {
            Outgoing::from_files(
                TransferId([1; 16]),
                TransferPurpose::Diagnostic,
                vec![("x".into(), f.clone())],
            )
            .await
            .unwrap()
        };
        let o = build().await;
        assert!(content_is_the_checked_one(
            &o,
            &f,
            &checked.sha256,
            Some(checked.blake3)
        ));
        assert!(content_is_the_checked_one(&o, &f, &checked.sha256, None));
        // Swapped after the post, same size: refused.
        std::fs::write(&f, b"some other content!").unwrap();
        let o = build().await;
        assert_eq!(o.total_bytes(), checked.size);
        assert!(!content_is_the_checked_one(
            &o,
            &f,
            &checked.sha256,
            Some(checked.blake3)
        ));
        assert!(!content_is_the_checked_one(&o, &f, &checked.sha256, None));
    }

    fn manifest(id: [u8; 16], sha: [u8; 32], size: u64, transfer: u8) -> TransferManifest {
        TransferManifest {
            transfer: TransferId([transfer; 16]),
            purpose: TransferPurpose::AppFile {
                channel: "evani.sync".into(),
                id,
                sha256: sha,
            },
            chunk_size: 4 << 20,
            files: vec![link_proto::FileEntry {
                path: hex(&id),
                size,
                mode: 0,
                blake3: [0; 32],
                chunks: vec![],
            }],
        }
    }

    /// The receive policy: an expectation matches on everything, and one transfer
    /// at a time takes it (S3).
    #[test]
    fn one_transfer_takes_an_expectation() {
        let dir = crate::testutil::test_dir();
        let key = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let peer = link_transfer::Peer::new(key, "Omen");
        let (id, sha) = ([3u8; 16], [9u8; 32]);
        let files = Arc::new(Mutex::new(Files {
            records: vec![],
            expected: vec![Expect {
                id: hex(&id),
                from: hex(key.as_bytes()),
                channel: "evani.sync".into(),
                size: 10,
                sha256: hex(&sha),
                expires: unix_now() + 60,
                transfer: None,
                claimed: 0,
            }],
        }));
        let policy = Policy {
            jobs: ExpectedTransfers::new(),
            files: files.clone(),
            root: dir.path().to_path_buf(),
            device_name: "Desk".into(),
        };
        // Wrong size, wrong checksum, wrong ID: not expected.
        for m in [
            manifest(id, sha, 11, 1),
            manifest(id, [8; 32], 10, 1),
            manifest([4; 16], sha, 10, 1),
        ] {
            let e = policy.plan(&peer, &m).unwrap_err();
            assert!(e.contains("not_expected"), "{e}");
        }
        let plan = policy.plan(&peer, &manifest(id, sha, 10, 1)).unwrap();
        assert_eq!(plan.allowed_bytes, Some(10));
        assert!(plan.dest.starts_with(dir.path()));
        // The same transfer again (a resume) is fine; another one waits.
        policy.plan(&peer, &manifest(id, sha, 10, 1)).unwrap();
        let e = policy.plan(&peer, &manifest(id, sha, 10, 2)).unwrap_err();
        assert!(e.contains("busy"), "{e}");
        // Once the first gave up its claim (and the grace is over), another may.
        {
            let mut f = files.lock().unwrap();
            f.expected[0].transfer = None;
        }
        policy.plan(&peer, &manifest(id, sha, 10, 2)).unwrap();
    }

    /// S1: at most `MAX_HELD_WAITS` held reads at once; a finished one frees its
    /// place.
    #[test]
    fn held_reads_are_limited() {
        let n = Arc::new(AtomicUsize::new(0));
        let held: Vec<HeldWait> = (0..MAX_HELD_WAITS)
            .map(|_| HeldWait::take(&n).unwrap())
            .collect();
        assert!(HeldWait::take(&n).is_none());
        drop(held);
        assert_eq!(n.load(Ordering::SeqCst), 0);
        assert!(HeldWait::take(&n).is_some());
    }

    #[test]
    fn the_rate_limit_slows_a_flood() {
        let mut b = Bucket {
            tokens: f64::from(INCOMING_BURST),
            last: Instant::now(),
        };
        for _ in 0..INCOMING_BURST {
            assert!(b.take().is_zero());
        }
        let w = b.take();
        assert!(
            w > Duration::ZERO && w <= Duration::from_millis(20),
            "{w:?}"
        );
    }

    #[test]
    fn out_files_must_be_plain_files_in_the_out_folder() {
        let dir = crate::testutil::test_dir();
        let root = dir.path().join("app");
        let out = root.join("evani.sync").join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.bundle"), b"x").unwrap();
        std::fs::create_dir_all(out.join("folder")).unwrap();
        assert_eq!(
            out_file(&root, "evani.sync", "a.bundle").unwrap(),
            out.join("a.bundle")
        );
        for bad in ["missing", "folder"] {
            assert_eq!(
                out_file(&root, "evani.sync", bad).unwrap_err().code,
                "conflict"
            );
        }
        assert!(out_file(&root, "other", "a.bundle").is_err());
        // A link inside the out folder is refused (where the system lets us make one).
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path(), out.join("link")).unwrap();
            assert!(out_file(&root, "evani.sync", "link").is_err());
        }
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(out.join("a.bundle"), out.join("link")).is_ok() {
            assert!(out_file(&root, "evani.sync", "link").is_err());
        }
        let (h, n) = sha256_file(&out.join("a.bundle")).unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            hex(&h),
            "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"
        );
    }
}
