//! The on-disk store of app messages (0.6.0, `link/docs/API.md` section 9): one
//! outbox per (computer, channel), one inbox per channel, and the IDs remembered so
//! a message is never stored or sent twice.
//!
//! Layout, under `<settings folder>/app/<channel>/messages/`:
//! - `journal.jsonl`: one JSON line per change, appended and synced before the
//!   change is answered (the job journal's rule). Replayed at start; rewritten
//!   (compacted) to what is still live when it grows.
//! - `outbox/<computer key>/<seq>.body`: a body waiting to go.
//! - `inbox/<seq>.body`: a body waiting for the app.
//!
//! A body is written (and synced) before its journal line, so a crash leaves at
//! worst an orphan body, removed at the next start. Bodies are opaque: this code
//! never parses or logs them.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

use link_api::app::{
    MAX_APP_BODY, MAX_CHANNELS, MAX_INBOX_BYTES, MAX_INBOX_BYTES_TOTAL, MAX_INBOX_MESSAGES,
    MAX_MESSAGE_BYTES_TOTAL, MAX_OUTBOX_BYTES, MAX_OUTBOX_MESSAGES, MAX_PAGE_BYTES,
    MAX_PEER_OPENED_CHANNELS, MAX_REMEMBERED_IDS, MAX_UNREAD_BYTES, MAX_UNREAD_MESSAGES,
    NOT_READ_HERE, valid_channel,
};
use serde::{Deserialize, Serialize};

/// A paired computer's device key.
pub type PeerKey = [u8; 32];
/// A message ID.
pub type MsgId = [u8; 16];

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// One journal line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
enum Line {
    /// The numbers that must survive compaction.
    Base {
        next_in: u64,
        acked: u64,
        out_next: BTreeMap<String, u64>,
    },
    /// Posted, waiting to go.
    Out {
        peer: String,
        seq: u64,
        id: String,
        at: u64,
        size: u64,
    },
    /// The other computer stored it (or already had it).
    Sent {
        peer: String,
        seq: u64,
    },
    /// Removed from the outbox without delivery (expired, refused).
    Dropped {
        peer: String,
        seq: u64,
    },
    /// A posted ID still remembered (written by compaction).
    Sid {
        peer: String,
        id: String,
        seq: u64,
        at: u64,
        delivered: bool,
    },
    /// Stored in the inbox.
    In {
        q: u64,
        peer: String,
        id: String,
        sent: u64,
        at: u64,
        size: u64,
    },
    /// A received ID still remembered (written by compaction).
    Seen {
        peer: String,
        id: String,
        at: u64,
    },
    Ack {
        up_to: u64,
    },
    DropIn {
        q: u64,
    },
    /// Unpaired: everything of that computer is gone.
    Forget {
        peer: String,
    },
    /// This computer's own app read (or wrote) this channel (0.6.2): from then on
    /// its inbox takes the full limits, not only [`MAX_UNREAD_MESSAGES`]. Older
    /// versions skip the line.
    Claim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutMsg {
    pub seq: u64,
    pub id: MsgId,
    pub at: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SentId {
    seq: u64,
    at: u64,
    delivered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InMsg {
    pub peer: PeerKey,
    pub id: MsgId,
    pub sent: u64,
    pub at: u64,
    pub size: u64,
}

#[derive(Debug, Default)]
struct PeerChan {
    out_next: u64,
    outbox: BTreeMap<u64, OutMsg>,
    out_bytes: u64,
    sent_ids: HashMap<MsgId, SentId>,
    sent_order: VecDeque<MsgId>,
    seen: HashMap<MsgId, u64>,
    seen_order: VecDeque<MsgId>,
}

impl PeerChan {
    fn remember_sent(&mut self, id: MsgId, s: SentId) {
        if self.sent_ids.insert(id, s).is_none() {
            self.sent_order.push_back(id);
        }
        while self.sent_ids.len() > MAX_REMEMBERED_IDS {
            let Some(old) = self.sent_order.pop_front() else {
                break;
            };
            // An ID still in the outbox is never forgotten.
            if let Some(s) = self.sent_ids.get(&old)
                && !self.outbox.contains_key(&s.seq)
            {
                self.sent_ids.remove(&old);
            } else {
                self.sent_order.push_back(old);
                break;
            }
        }
    }

    fn remember_seen(&mut self, id: MsgId, at: u64) {
        if self.seen.insert(id, at).is_none() {
            self.seen_order.push_back(id);
        }
        while self.seen.len() > MAX_REMEMBERED_IDS {
            let Some(old) = self.seen_order.pop_front() else {
                break;
            };
            self.seen.remove(&old);
        }
    }
}

struct Chan {
    dir: PathBuf,
    journal: File,
    lines: u64,
    next_in: u64,
    acked: u64,
    inbox: BTreeMap<u64, InMsg>,
    in_bytes: u64,
    peers: HashMap<PeerKey, PeerChan>,
    /// This computer's own app has read or written this channel (0.6.2, S3).
    claimed: bool,
    /// The not-read refusal was logged since the last start (once per channel).
    told_unread: bool,
}

impl Chan {
    fn journal_path(dir: &Path) -> PathBuf {
        dir.join("journal.jsonl")
    }
    fn out_dir(&self, peer: &PeerKey) -> PathBuf {
        self.dir.join("outbox").join(hex(peer))
    }
    fn out_body(&self, peer: &PeerKey, seq: u64) -> PathBuf {
        self.out_dir(peer).join(format!("{seq:020}.body"))
    }
    fn in_body(&self, q: u64) -> PathBuf {
        self.dir.join("inbox").join(format!("{q:020}.body"))
    }

    fn append(&mut self, line: &Line) -> io::Result<()> {
        let mut text = serde_json::to_string(line).map_err(io::Error::other)?;
        text.push('\n');
        self.journal.write_all(text.as_bytes())?;
        self.journal.sync_data()?;
        self.lines += 1;
        Ok(())
    }

    fn peer(&mut self, p: &PeerKey) -> &mut PeerChan {
        self.peers.entry(*p).or_insert_with(|| PeerChan {
            out_next: 1,
            ..Default::default()
        })
    }

    fn live(&self) -> u64 {
        let mut n = self.inbox.len() as u64 + 1;
        for pc in self.peers.values() {
            n += (pc.sent_ids.len() + pc.seen.len()) as u64;
        }
        n
    }

    fn apply(&mut self, line: Line) {
        let is_sent = matches!(line, Line::Sent { .. });
        match line {
            Line::Base {
                next_in,
                acked,
                out_next,
            } => {
                self.next_in = self.next_in.max(next_in);
                self.acked = self.acked.max(acked.min(self.next_in.saturating_sub(1)));
                // A channel this computer's app acknowledged before 0.6.2 was read.
                self.claimed |= self.acked > 0;
                for (p, n) in out_next {
                    if let Some(k) = unhex::<32>(&p) {
                        let pc = self.peer(&k);
                        pc.out_next = pc.out_next.max(n);
                    }
                }
            }
            Line::Out {
                peer,
                seq,
                id,
                at,
                size,
            } => {
                let (Some(k), Some(id)) = (unhex::<32>(&peer), unhex::<16>(&id)) else {
                    return;
                };
                let pc = self.peer(&k);
                pc.out_next = pc.out_next.max(seq + 1);
                pc.outbox.insert(seq, OutMsg { seq, id, at, size });
                pc.out_bytes += size;
                // Only this computer's own app posts.
                self.claimed = true;
                let pc = self.peer(&k);
                pc.remember_sent(
                    id,
                    SentId {
                        seq,
                        at,
                        delivered: false,
                    },
                );
            }
            Line::Sent { peer, seq } | Line::Dropped { peer, seq } => {
                let delivered = is_sent;
                let Some(k) = unhex::<32>(&peer) else { return };
                let pc = self.peer(&k);
                if let Some(m) = pc.outbox.remove(&seq) {
                    pc.out_bytes = pc.out_bytes.saturating_sub(m.size);
                    if let Some(s) = pc.sent_ids.get_mut(&m.id) {
                        s.delivered = delivered;
                    }
                }
            }
            Line::Sid {
                peer,
                id,
                seq,
                at,
                delivered,
            } => {
                let (Some(k), Some(id)) = (unhex::<32>(&peer), unhex::<16>(&id)) else {
                    return;
                };
                let pc = self.peer(&k);
                pc.out_next = pc.out_next.max(seq + 1);
                pc.remember_sent(id, SentId { seq, at, delivered });
                self.claimed = true;
            }
            Line::In {
                q,
                peer,
                id,
                sent,
                at,
                size,
            } => {
                let (Some(k), Some(id)) = (unhex::<32>(&peer), unhex::<16>(&id)) else {
                    return;
                };
                self.next_in = self.next_in.max(q + 1);
                if q > self.acked {
                    self.inbox.insert(
                        q,
                        InMsg {
                            peer: k,
                            id,
                            sent,
                            at,
                            size,
                        },
                    );
                    self.in_bytes += size;
                }
                self.peer(&k).remember_seen(id, at);
            }
            Line::Seen { peer, id, at } => {
                if let (Some(k), Some(id)) = (unhex::<32>(&peer), unhex::<16>(&id)) {
                    self.peer(&k).remember_seen(id, at);
                }
            }
            Line::Ack { up_to } => {
                // Never past the newest number given out: an acknowledgement of
                // u64::MAX must not mark future messages as read (and `+ 1` must
                // not wrap). Security review 0.6.0, M1.
                let up_to = up_to.min(self.next_in.saturating_sub(1));
                self.acked = self.acked.max(up_to);
                self.claimed = true;
                let keep = self.inbox.split_off(&(up_to.saturating_add(1)));
                for m in self.inbox.values() {
                    self.in_bytes = self.in_bytes.saturating_sub(m.size);
                }
                self.inbox = keep;
            }
            Line::DropIn { q } => {
                if let Some(m) = self.inbox.remove(&q) {
                    self.in_bytes = self.in_bytes.saturating_sub(m.size);
                }
            }
            Line::Claim => self.claimed = true,
            Line::Forget { peer } => {
                if let Some(k) = unhex::<32>(&peer) {
                    self.forget_in_memory(&k);
                }
            }
        }
    }

    fn forget_in_memory(&mut self, k: &PeerKey) {
        // The outbox numbering of a computer that is paired again later starts
        // afresh on both sides (its inbox state here is gone too).
        self.peers.remove(k);
        let gone: Vec<u64> = self
            .inbox
            .iter()
            .filter(|(_, m)| &m.peer == k)
            .map(|(q, _)| *q)
            .collect();
        for q in gone {
            if let Some(m) = self.inbox.remove(&q) {
                self.in_bytes = self.in_bytes.saturating_sub(m.size);
            }
        }
    }

    /// Rewrites the journal to what is live, then removes bodies nothing refers to.
    fn compact(&mut self) -> io::Result<()> {
        let path = Self::journal_path(&self.dir);
        let tmp = path.with_extension("jsonl.tmp");
        let mut lines = Vec::new();
        lines.push(Line::Base {
            next_in: self.next_in,
            acked: self.acked,
            out_next: self
                .peers
                .iter()
                .map(|(k, pc)| (hex(k), pc.out_next))
                .collect(),
        });
        for (k, pc) in &self.peers {
            for id in &pc.sent_order {
                if let Some(s) = pc.sent_ids.get(id)
                    && !pc.outbox.contains_key(&s.seq)
                {
                    lines.push(Line::Sid {
                        peer: hex(k),
                        id: hex(id),
                        seq: s.seq,
                        at: s.at,
                        delivered: s.delivered,
                    });
                }
            }
            for m in pc.outbox.values() {
                lines.push(Line::Out {
                    peer: hex(k),
                    seq: m.seq,
                    id: hex(&m.id),
                    at: m.at,
                    size: m.size,
                });
            }
            for id in &pc.seen_order {
                if let Some(at) = pc.seen.get(id) {
                    lines.push(Line::Seen {
                        peer: hex(k),
                        id: hex(id),
                        at: *at,
                    });
                }
            }
        }
        if self.claimed {
            lines.push(Line::Claim);
        }
        for (q, m) in &self.inbox {
            lines.push(Line::In {
                q: *q,
                peer: hex(&m.peer),
                id: hex(&m.id),
                sent: m.sent,
                at: m.at,
                size: m.size,
            });
        }
        // In lines after Seen lines would count twice; Seen of an inbox message is
        // the same ID, so the set stays the same.
        {
            let mut f = File::create(&tmp)?;
            let mut buf = String::new();
            for l in &lines {
                buf.push_str(&serde_json::to_string(l).map_err(io::Error::other)?);
                buf.push('\n');
            }
            f.write_all(buf.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &path)?;
        self.journal = OpenOptions::new().append(true).open(&path)?;
        self.lines = lines.len() as u64;
        self.remove_orphans();
        Ok(())
    }

    fn remove_orphans(&self) {
        if let Ok(rd) = fs::read_dir(self.dir.join("inbox")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let q = name
                    .strip_suffix(".body")
                    .and_then(|n| n.parse::<u64>().ok());
                if q.is_none_or(|q| !self.inbox.contains_key(&q)) {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        if let Ok(rd) = fs::read_dir(self.dir.join("outbox")) {
            for e in rd.flatten() {
                let peer = unhex::<32>(&e.file_name().to_string_lossy());
                let pc = peer.and_then(|k| self.peers.get(&k));
                let Some(pc) = pc else {
                    let _ = fs::remove_dir_all(e.path());
                    continue;
                };
                if let Ok(files) = fs::read_dir(e.path()) {
                    for f in files.flatten() {
                        let name = f.file_name().to_string_lossy().to_string();
                        let seq = name
                            .strip_suffix(".body")
                            .and_then(|n| n.parse::<u64>().ok());
                        if seq.is_none_or(|s| !pc.outbox.contains_key(&s)) {
                            let _ = fs::remove_file(f.path());
                        }
                    }
                }
            }
        }
    }

    fn compact_if_big(&mut self) {
        if self.lines > 4 * self.live() + 10_000
            && let Err(e) = self.compact()
        {
            tracing::warn!("The app message journal could not be tidied: {e}");
        }
    }

    fn open(dir: PathBuf) -> io::Result<Chan> {
        fs::create_dir_all(dir.join("inbox"))?;
        fs::create_dir_all(dir.join("outbox"))?;
        let path = Self::journal_path(&dir);
        let mut chan = Chan {
            journal: OpenOptions::new().create(true).append(true).open(&path)?,
            dir,
            lines: 0,
            next_in: 1,
            acked: 0,
            inbox: BTreeMap::new(),
            in_bytes: 0,
            peers: HashMap::new(),
            claimed: false,
            told_unread: false,
        };
        let file = File::open(&path)?;
        for line in io::BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            // A torn last line (power cut while appending) is skipped.
            if let Ok(l) = serde_json::from_str::<Line>(&line) {
                chan.apply(l);
            }
        }
        // A body whose file is gone can't be sent or read: drop it.
        let missing_in: Vec<u64> = chan
            .inbox
            .keys()
            .copied()
            .filter(|q| !chan.in_body(*q).is_file())
            .collect();
        for q in missing_in {
            chan.apply(Line::DropIn { q });
        }
        let mut missing_out = Vec::new();
        for (k, pc) in &chan.peers {
            for seq in pc.outbox.keys() {
                if !chan.out_body(k, *seq).is_file() {
                    missing_out.push((*k, *seq));
                }
            }
        }
        for (k, seq) in missing_out {
            chan.apply(Line::Dropped { peer: hex(&k), seq });
        }
        chan.compact()?;
        Ok(chan)
    }
}

/// Why a message can't be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// That computer's outbox for this channel is full.
    OutboxFull {
        messages: usize,
        bytes: u64,
    },
    /// All app messages on this computer together reached their limit.
    TotalFull,
    /// This computer already has the most channels it keeps.
    TooManyChannels,
    Io(String),
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e.to_string())
    }
}

/// What became of a posted message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Posted {
    New {
        seq: u64,
    },
    /// The same ID was posted before: nothing changed.
    Again {
        delivered: bool,
    },
}

/// What became of an arriving message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    Stored {
        q: u64,
    },
    Duplicate,
    /// Can't take it now (inbox, quota or channel limit): the sender keeps it.
    Later,
    /// No app on this computer has read this channel and its inbox holds
    /// [`MAX_UNREAD_MESSAGES`] or [`MAX_UNREAD_BYTES`] already (0.6.2, S3): refused
    /// with [`NOT_READ_HERE`]; the sender keeps it (it is told `Later`).
    NotReadHere,
    /// Never takes it (a bad channel or body).
    Refused,
}

/// One inbox message with its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxItem {
    pub q: u64,
    pub msg: InMsg,
    pub body: String,
}

/// What retention removed in one channel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expired {
    pub channel: String,
    pub outbox: usize,
    pub inbox: usize,
}

/// All channels' messages.
pub struct Store {
    root: PathBuf,
    chans: BTreeMap<String, Chan>,
}

impl Store {
    /// Opens (and tidies) every channel under `root` (`<settings>/app`).
    pub fn open(root: &Path) -> io::Result<Store> {
        fs::create_dir_all(root)?;
        let mut chans = BTreeMap::new();
        for e in fs::read_dir(root)?.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let dir = e.path().join("messages");
            if !valid_channel(&name) || !dir.join("journal.jsonl").is_file() {
                continue;
            }
            match Chan::open(dir) {
                Ok(c) => {
                    chans.insert(name, c);
                }
                Err(e) => tracing::warn!("The app messages of channel {name} can't be read: {e}"),
            }
        }
        Ok(Store {
            root: root.to_path_buf(),
            chans,
        })
    }

    fn chan(&mut self, channel: &str) -> Result<&mut Chan, StoreError> {
        if !self.chans.contains_key(channel) {
            if !valid_channel(channel) {
                return Err(StoreError::Io("bad channel".into()));
            }
            if self.chans.len() >= MAX_CHANNELS {
                return Err(StoreError::TooManyChannels);
            }
            let c = Chan::open(self.root.join(channel).join("messages"))?;
            self.chans.insert(channel.to_string(), c);
        }
        self.chans
            .get_mut(channel)
            .ok_or_else(|| StoreError::Io("channel".into()))
    }

    /// Bytes of bodies held, all channels, both ways.
    pub fn total_bytes(&self) -> u64 {
        self.chans
            .values()
            .map(|c| c.in_bytes + c.peers.values().map(|p| p.out_bytes).sum::<u64>())
            .sum()
    }

    /// Bytes of bodies waiting in inboxes, all channels.
    pub fn inbox_bytes(&self) -> u64 {
        self.chans.values().map(|c| c.in_bytes).sum()
    }

    /// `POST /v1/app/messages`: on disk before this returns.
    pub fn post(
        &mut self,
        peer: &PeerKey,
        channel: &str,
        id: &MsgId,
        body: &str,
        now_ms: u64,
    ) -> Result<Posted, StoreError> {
        if let Some(c) = self.chans.get(channel)
            && let Some(s) = c.peers.get(peer).and_then(|pc| pc.sent_ids.get(id))
        {
            return Ok(Posted::Again {
                delivered: s.delivered,
            });
        }
        let size = body.len() as u64;
        if self.total_bytes() + size > MAX_MESSAGE_BYTES_TOTAL {
            return Err(StoreError::TotalFull);
        }
        let c = self.chan(channel)?;
        let pc = c.peer(peer);
        if pc.outbox.len() >= MAX_OUTBOX_MESSAGES || pc.out_bytes + size > MAX_OUTBOX_BYTES {
            return Err(StoreError::OutboxFull {
                messages: MAX_OUTBOX_MESSAGES,
                bytes: MAX_OUTBOX_BYTES,
            });
        }
        let seq = pc.out_next;
        fs::create_dir_all(c.out_dir(peer))?;
        write_synced(&c.out_body(peer, seq), body.as_bytes())?;
        c.append(&Line::Out {
            peer: hex(peer),
            seq,
            id: hex(id),
            at: now_ms,
            size,
        })?;
        c.apply(Line::Out {
            peer: hex(peer),
            seq,
            id: hex(id),
            at: now_ms,
            size,
        });
        Ok(Posted::New { seq })
    }

    /// Whether a posted ID was delivered (`None`: never posted, or forgotten).
    pub fn delivered(&self, peer: &PeerKey, channel: &str, id: &MsgId) -> Option<bool> {
        let pc = self.chans.get(channel)?.peers.get(peer)?;
        Some(pc.sent_ids.get(id)?.delivered)
    }

    /// Channels with something waiting for `peer`.
    pub fn pending_channels(&self, peer: &PeerKey) -> Vec<String> {
        self.chans
            .iter()
            .filter(|(_, c)| c.peers.get(peer).is_some_and(|p| !p.outbox.is_empty()))
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// The oldest message waiting for `peer` on `channel`, with its body.
    pub fn next_out(&self, peer: &PeerKey, channel: &str) -> Option<(OutMsg, String)> {
        let c = self.chans.get(channel)?;
        let m = *c.peers.get(peer)?.outbox.values().next()?;
        let body = fs::read(c.out_body(peer, m.seq)).ok()?;
        Some((m, String::from_utf8(body).ok()?))
    }

    /// The other computer stored it (`delivered`), or it can never go (not).
    pub fn sent(&mut self, peer: &PeerKey, channel: &str, seq: u64, delivered: bool) {
        let Some(c) = self.chans.get_mut(channel) else {
            return;
        };
        let line = if delivered {
            Line::Sent {
                peer: hex(peer),
                seq,
            }
        } else {
            Line::Dropped {
                peer: hex(peer),
                seq,
            }
        };
        if let Err(e) = c.append(&line) {
            tracing::warn!("The app message journal can't be written: {e}");
            return;
        }
        let id = c
            .peers
            .get(peer)
            .and_then(|p| p.outbox.get(&seq))
            .map(|m| m.id);
        c.apply(line);
        if let (Some(id), Some(pc)) = (id, c.peers.get_mut(peer))
            && let Some(s) = pc.sent_ids.get_mut(&id)
        {
            s.delivered = delivered;
        }
        let _ = fs::remove_file(c.out_body(peer, seq));
        c.compact_if_big();
    }

    /// An arriving message from `peer` (the pinned key of its link). On disk before
    /// [`Received::Stored`] is returned.
    pub fn receive(
        &mut self,
        peer: &PeerKey,
        channel: &str,
        id: &MsgId,
        sent_ms: u64,
        body: &str,
        now_ms: u64,
    ) -> Received {
        if !valid_channel(channel) || body.len() > MAX_APP_BODY {
            return Received::Refused;
        }
        if let Some(c) = self.chans.get(channel)
            && c.peers.get(peer).is_some_and(|p| p.seen.contains_key(id))
        {
            return Received::Duplicate;
        }
        let size = body.len() as u64;
        if self.total_bytes() + size > MAX_MESSAGE_BYTES_TOTAL
            || self.inbox_bytes() + size > MAX_INBOX_BYTES_TOTAL
        {
            return Received::Later;
        }
        // A paired computer may open new channels here only up to half the
        // limit, so it can never use up the channels this computer's own app
        // needs (security review 0.6.0, S2).
        if !self.chans.contains_key(channel) && self.chans.len() >= MAX_PEER_OPENED_CHANNELS {
            return Received::Later;
        }
        let c = match self.chan(channel) {
            Ok(c) => c,
            Err(StoreError::TooManyChannels) => return Received::Later,
            Err(e) => {
                tracing::warn!("An app message can't be stored: {e:?}");
                return Received::Later;
            }
        };
        if c.inbox.len() >= MAX_INBOX_MESSAGES || c.in_bytes + size > MAX_INBOX_BYTES {
            return Received::Later;
        }
        // 0.6.2 (S3): a channel no app here has read takes only a little.
        if !c.claimed
            && (c.inbox.len() >= MAX_UNREAD_MESSAGES || c.in_bytes + size > MAX_UNREAD_BYTES)
        {
            if !c.told_unread {
                c.told_unread = true;
                tracing::warn!(
                    "A paired PC sent app messages on {channel}, which no app on this PC has \
                     read; more wait on that PC until one does ({NOT_READ_HERE})."
                );
            }
            return Received::NotReadHere;
        }
        let q = c.next_in;
        let line = Line::In {
            q,
            peer: hex(peer),
            id: hex(id),
            sent: sent_ms,
            at: now_ms,
            size,
        };
        let stored = write_synced(&c.in_body(q), body.as_bytes()).and_then(|_| c.append(&line));
        if let Err(e) = stored {
            tracing::warn!("An app message can't be stored: {e}");
            let _ = fs::remove_file(c.in_body(q));
            return Received::Later;
        }
        c.apply(line);
        Received::Stored { q }
    }

    /// Inbox messages after `after`, oldest first, bodies under the page budget
    /// (at least one). The bool: more are waiting.
    pub fn page(&self, channel: &str, after: u64, limit: u32) -> (Vec<InboxItem>, bool) {
        let Some(c) = self.chans.get(channel) else {
            return (Vec::new(), false);
        };
        let mut out = Vec::new();
        let mut used = 0usize;
        let mut more = false;
        for (q, m) in c.inbox.range(after + 1..) {
            if out.len() >= limit as usize {
                more = true;
                break;
            }
            let Some(body) = fs::read(c.in_body(*q))
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
            else {
                continue;
            };
            let cost = serde_json::to_string(&body).map(|s| s.len()).unwrap_or(0) + 512;
            if !out.is_empty() && used + cost > MAX_PAGE_BYTES {
                more = true;
                break;
            }
            used += cost;
            out.push(InboxItem {
                q: *q,
                msg: *m,
                body,
            });
        }
        (out, more)
    }

    /// This computer's own app reads `channel` (0.6.2, S3): its inbox takes the full
    /// limits from now on. Opens the channel if needed (an app's own channel).
    pub fn claim(&mut self, channel: &str) -> Result<(), StoreError> {
        let c = self.chan(channel)?;
        if !c.claimed {
            c.append(&Line::Claim)?;
            c.apply(Line::Claim);
            c.told_unread = false;
        }
        Ok(())
    }

    /// Whether this computer's own app has read `channel`.
    pub fn claimed(&self, channel: &str) -> bool {
        self.chans.get(channel).is_some_and(|c| c.claimed)
    }

    /// The app saved everything up to `up_to` on `channel`.
    pub fn ack(&mut self, channel: &str, up_to: u64) -> io::Result<()> {
        let Some(c) = self.chans.get_mut(channel) else {
            return Ok(());
        };
        // "Past the newest acknowledges everything held": the newest number given
        // out, never more (M1).
        let up_to = up_to.min(c.next_in.saturating_sub(1));
        let gone: Vec<u64> = c.inbox.range(..=up_to).map(|(q, _)| *q).collect();
        c.append(&Line::Ack { up_to })?;
        c.apply(Line::Ack { up_to });
        for q in gone {
            let _ = fs::remove_file(c.in_body(q));
        }
        c.compact_if_big();
        Ok(())
    }

    /// Unpair: that computer's outboxes, inbox messages and remembered IDs go.
    pub fn forget_peer(&mut self, peer: &PeerKey) {
        for c in self.chans.values_mut() {
            if !c.peers.contains_key(peer) && !c.inbox.values().any(|m| &m.peer == peer) {
                continue;
            }
            let gone: Vec<u64> = c
                .inbox
                .iter()
                .filter(|(_, m)| &m.peer == peer)
                .map(|(q, _)| *q)
                .collect();
            let _ = c.append(&Line::Forget { peer: hex(peer) });
            c.forget_in_memory(peer);
            for q in gone {
                let _ = fs::remove_file(c.in_body(q));
            }
            let _ = fs::remove_dir_all(c.out_dir(peer));
            if let Err(e) = c.compact() {
                tracing::warn!("The app message journal could not be tidied: {e}");
            }
        }
    }

    /// Retention: messages and IDs older than `cutoff_ms` go.
    pub fn prune(&mut self, cutoff_ms: u64) -> Vec<Expired> {
        let mut out = Vec::new();
        for (name, c) in self.chans.iter_mut() {
            let mut ex = Expired {
                channel: name.clone(),
                ..Default::default()
            };
            let old_in: Vec<u64> = c
                .inbox
                .iter()
                .filter(|(_, m)| m.at < cutoff_ms)
                .map(|(q, _)| *q)
                .collect();
            for q in old_in {
                c.apply(Line::DropIn { q });
                let _ = fs::remove_file(c.in_body(q));
                ex.inbox += 1;
            }
            let mut changed = ex.inbox > 0;
            let keys: Vec<PeerKey> = c.peers.keys().copied().collect();
            for k in keys {
                let old_out: Vec<u64> = c.peers[&k]
                    .outbox
                    .values()
                    .filter(|m| m.at < cutoff_ms)
                    .map(|m| m.seq)
                    .collect();
                for seq in old_out {
                    c.apply(Line::Dropped { peer: hex(&k), seq });
                    let _ = fs::remove_file(c.out_body(&k, seq));
                    ex.outbox += 1;
                }
                let Some(pc) = c.peers.get_mut(&k) else {
                    continue;
                };
                let (s0, n0) = (pc.sent_ids.len(), pc.seen.len());
                let outbox = &pc.outbox;
                pc.sent_ids
                    .retain(|_, s| s.at >= cutoff_ms || outbox.contains_key(&s.seq));
                pc.seen.retain(|_, at| *at >= cutoff_ms);
                let (ids, seen) = (&pc.sent_ids, &pc.seen);
                pc.sent_order.retain(|i| ids.contains_key(i));
                pc.seen_order.retain(|i| seen.contains_key(i));
                changed |= ex.outbox > 0 || s0 != pc.sent_ids.len() || n0 != pc.seen.len();
            }
            if changed && let Err(e) = c.compact() {
                tracing::warn!("The app message journal could not be tidied: {e}");
            }
            if ex.inbox + ex.outbox > 0 {
                out.push(ex);
            }
        }
        out
    }

    /// Messages waiting for the app on `channel` (tests and status).
    pub fn inbox_len(&self, channel: &str) -> usize {
        self.chans.get(channel).map(|c| c.inbox.len()).unwrap_or(0)
    }

    /// Messages waiting to go to `peer` on `channel`.
    pub fn outbox_len(&self, peer: &PeerKey, channel: &str) -> usize {
        self.chans
            .get(channel)
            .and_then(|c| c.peers.get(peer))
            .map(|p| p.outbox.len())
            .unwrap_or(0)
    }
}

/// Writes a file and syncs it to disk.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: PeerKey = [0xa1; 32];
    const B: PeerKey = [0xb2; 32];

    fn id(n: u8) -> MsgId {
        [n; 16]
    }

    #[test]
    fn post_is_idempotent_and_ordered_and_survives_a_restart() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(
            s.post(&A, "evani.sync", &id(1), "one", 10).unwrap(),
            Posted::New { seq: 1 }
        );
        assert_eq!(
            s.post(&A, "evani.sync", &id(2), "two", 11).unwrap(),
            Posted::New { seq: 2 }
        );
        // The same ID again changes nothing.
        assert_eq!(
            s.post(&A, "evani.sync", &id(1), "one again", 12).unwrap(),
            Posted::Again { delivered: false }
        );
        assert_eq!(s.outbox_len(&A, "evani.sync"), 2);
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        let (m, body) = s.next_out(&A, "evani.sync").unwrap();
        assert_eq!((m.seq, m.id, body.as_str()), (1, id(1), "one"));
        s.sent(&A, "evani.sync", 1, true);
        assert_eq!(s.delivered(&A, "evani.sync", &id(1)), Some(true));
        assert_eq!(
            s.post(&A, "evani.sync", &id(1), "one", 13).unwrap(),
            Posted::Again { delivered: true }
        );
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        let (m, _) = s.next_out(&A, "evani.sync").unwrap();
        assert_eq!(m.seq, 2);
        // Numbers are never reused after a restart.
        assert_eq!(
            s.post(&A, "evani.sync", &id(3), "three", 14).unwrap(),
            Posted::New { seq: 3 }
        );
        assert_eq!(
            s.post(&A, "evani.sync", &id(1), "x", 15).unwrap(),
            Posted::Again { delivered: true }
        );
    }

    #[test]
    fn inbox_drops_repeats_numbers_survive_acks_and_restarts() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(
            s.receive(&A, "evani.sync", &id(1), 1, "a", 5),
            Received::Stored { q: 1 }
        );
        assert_eq!(
            s.receive(&A, "evani.sync", &id(1), 1, "a", 6),
            Received::Duplicate
        );
        // The same ID from another computer is another message.
        assert_eq!(
            s.receive(&B, "evani.sync", &id(1), 1, "b", 7),
            Received::Stored { q: 2 }
        );
        let (page, more) = s.page("evani.sync", 0, 100);
        assert!(!more);
        assert_eq!(
            page.iter()
                .map(|i| (i.q, i.msg.peer, i.body.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, A, "a"), (2, B, "b")]
        );
        s.ack("evani.sync", 1).unwrap();
        assert_eq!(s.inbox_len("evani.sync"), 1);
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.inbox_len("evani.sync"), 1);
        // Acknowledged and restarted: still a repeat, and the next number is 3.
        assert_eq!(
            s.receive(&A, "evani.sync", &id(1), 1, "a", 8),
            Received::Duplicate
        );
        assert_eq!(
            s.receive(&A, "evani.sync", &id(2), 1, "c", 9),
            Received::Stored { q: 3 }
        );
        s.ack("evani.sync", 999).unwrap();
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.inbox_len("evani.sync"), 0);
        assert_eq!(
            s.receive(&A, "evani.sync", &id(9), 1, "d", 10),
            Received::Stored { q: 4 }
        );
    }

    #[test]
    fn bad_channels_and_bodies_are_refused_and_channels_are_limited() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        for bad in ["..", "../x", "a\\b", "C:", "con", ""] {
            assert_eq!(
                s.receive(&A, bad, &id(1), 0, "x", 0),
                Received::Refused,
                "{bad}"
            );
        }
        let big = "x".repeat(MAX_APP_BODY + 1);
        assert_eq!(s.receive(&A, "a", &id(1), 0, &big, 0), Received::Refused);
        // A paired computer may open half the channels (S2) ...
        for n in 0..MAX_PEER_OPENED_CHANNELS {
            assert!(matches!(
                s.receive(&A, &format!("c{n}"), &id(1), 0, "x", 0),
                Received::Stored { .. }
            ));
        }
        assert_eq!(
            s.receive(&A, "peer-more", &id(1), 0, "x", 0),
            Received::Later
        );
        // ... and this computer's own app still opens the rest.
        for n in MAX_PEER_OPENED_CHANNELS..MAX_CHANNELS {
            s.post(&A, &format!("c{n}"), &id(1), "x", 0).unwrap();
        }
        // A channel this computer opened takes arriving messages.
        assert!(matches!(
            s.receive(&A, &format!("c{}", MAX_CHANNELS - 1), &id(1), 0, "x", 0),
            Received::Stored { .. }
        ));
        // One channel too many: kept by the sender, not stored here.
        assert_eq!(
            s.receive(&A, "one-more", &id(1), 0, "x", 0),
            Received::Later
        );
        assert!(matches!(
            s.post(&A, "one-more", &id(2), "x", 0),
            Err(StoreError::TooManyChannels)
        ));
        // Nothing outside the app folder was made.
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), MAX_CHANNELS);
        assert!(names.iter().all(|n| valid_channel(n)));
    }

    #[test]
    fn outbox_quota_and_inbox_quota() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        for n in 0..MAX_OUTBOX_MESSAGES {
            let mut i = [0u8; 16];
            i[..8].copy_from_slice(&(n as u64).to_be_bytes());
            s.post(&A, "q", &i, "", 0).unwrap();
        }
        assert!(matches!(
            s.post(&A, "q", &[0xff; 16], "", 0),
            Err(StoreError::OutboxFull { .. })
        ));
        // Another computer's outbox is its own.
        s.post(&B, "q", &[0xff; 16], "", 0).unwrap();
        // Bytes: 64 MiB of 256 KiB bodies is 256 messages.
        let body = "y".repeat(MAX_APP_BODY);
        let mut posted = 0;
        loop {
            let mut i = [0x11u8; 16];
            i[..8].copy_from_slice(&(posted as u64).to_be_bytes());
            match s.post(&B, "bytes", &i, &body, 0) {
                Ok(_) => posted += 1,
                Err(StoreError::OutboxFull { .. }) => break,
                Err(e) => panic!("{e:?}"),
            }
        }
        assert_eq!(posted, (MAX_OUTBOX_BYTES / MAX_APP_BODY as u64) as usize);
        // Inbox: 256 MiB of 256 KiB bodies is 1,024 messages, then "later" (on a
        // channel this computer's app reads: S3 caps the others far lower).
        s.claim("in").unwrap();
        let mut stored = 0;
        loop {
            let mut i = [0x22u8; 16];
            i[..8].copy_from_slice(&(stored as u64).to_be_bytes());
            match s.receive(&A, "in", &i, 0, &body, 0) {
                Received::Stored { .. } => stored += 1,
                Received::Later => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(stored, (MAX_INBOX_BYTES / MAX_APP_BODY as u64) as usize);
        s.ack("in", u64::MAX - 1).unwrap();
        assert!(matches!(
            s.receive(&A, "in", &[0x33; 16], 0, &body, 0),
            Received::Stored { .. }
        ));
    }

    #[test]
    fn unpair_forgets_everything_and_retention_expires() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        s.post(&A, "evani.sync", &id(1), "to a", 100).unwrap();
        s.post(&B, "evani.sync", &id(1), "to b", 100).unwrap();
        s.receive(&A, "evani.sync", &id(5), 0, "from a", 100);
        s.receive(&B, "evani.sync", &id(5), 0, "from b", 100);
        s.forget_peer(&A);
        assert_eq!(s.outbox_len(&A, "evani.sync"), 0);
        assert_eq!(s.outbox_len(&B, "evani.sync"), 1);
        let (page, _) = s.page("evani.sync", 0, 100);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].msg.peer, B);
        assert!(
            !dir.path()
                .join("evani.sync/messages/outbox")
                .join(hex(&A))
                .exists()
        );
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.outbox_len(&A, "evani.sync"), 0);
        // A forgotten ID is new again (a fresh pairing starts afresh).
        assert_eq!(
            s.receive(&A, "evani.sync", &id(5), 0, "again", 200),
            Received::Stored { q: 3 }
        );
        // Retention: everything before 150 goes, the later one stays.
        let ex = s.prune(150);
        assert_eq!(
            ex,
            vec![Expired {
                channel: "evani.sync".into(),
                outbox: 1,
                inbox: 1,
            }]
        );
        assert_eq!(s.outbox_len(&B, "evani.sync"), 0);
        assert_eq!(s.inbox_len("evani.sync"), 1);
        let inbox_files = fs::read_dir(dir.path().join("evani.sync/messages/inbox"))
            .unwrap()
            .count();
        assert_eq!(inbox_files, 1);
    }

    #[test]
    fn a_torn_journal_line_and_orphan_bodies_are_tidied() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        s.receive(&A, "evani.sync", &id(1), 0, "kept", 1);
        drop(s);
        let chan = dir.path().join("evani.sync/messages");
        let mut j = OpenOptions::new()
            .append(true)
            .open(chan.join("journal.jsonl"))
            .unwrap();
        j.write_all(b"{\"k\":\"in\",\"q\":2,\"pe").unwrap();
        fs::write(chan.join("inbox").join(format!("{:020}.body", 7)), "orphan").unwrap();
        drop(j);
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.inbox_len("evani.sync"), 1);
        assert!(!chan.join("inbox").join(format!("{:020}.body", 7)).exists());
        assert_eq!(
            s.receive(&A, "evani.sync", &id(2), 0, "next", 2),
            Received::Stored { q: 2 }
        );
    }

    /// Security review 0.6.0, M1: an acknowledgement of the largest number deletes
    /// what is held, keeps the numbering sane, and never hides later messages (not
    /// now, not after a restart).
    #[test]
    fn an_ack_of_u64_max_acknowledges_only_what_is_held() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        s.receive(&A, "evani.sync", &id(1), 0, "one", 1);
        s.receive(&A, "evani.sync", &id(2), 0, "two", 2);
        s.ack("evani.sync", u64::MAX).unwrap();
        assert_eq!(s.inbox_len("evani.sync"), 0);
        assert_eq!(s.inbox_bytes(), 0);
        assert_eq!(
            s.receive(&A, "evani.sync", &id(3), 0, "three", 3),
            Received::Stored { q: 3 }
        );
        let (page, _) = s.page("evani.sync", 2, 100);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].body, "three");
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.inbox_len("evani.sync"), 1, "kept across a restart");
        assert_eq!(
            s.receive(&A, "evani.sync", &id(4), 0, "four", 4),
            Received::Stored { q: 4 }
        );
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        let (page, _) = s.page("evani.sync", 0, 100);
        assert_eq!(
            page.iter().map(|i| i.body.as_str()).collect::<Vec<_>>(),
            vec!["three", "four"]
        );
    }

    /// S2: what paired computers send fills at most 768 MiB of inboxes, so this
    /// computer can still post.
    #[test]
    fn arriving_messages_leave_room_to_post() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        s.receive(&A, "f0", &id(1), 0, "x", 0);
        s.receive(&A, "f1", &id(1), 0, "x", 0);
        // Stand in for 768 MiB already held (writing it would be slow).
        s.chans.get_mut("f0").unwrap().in_bytes = MAX_INBOX_BYTES / 2;
        s.chans.get_mut("f1").unwrap().in_bytes = MAX_INBOX_BYTES_TOTAL - MAX_INBOX_BYTES / 2;
        assert_eq!(s.inbox_bytes(), MAX_INBOX_BYTES_TOTAL);
        // Every arriving message waits now, on any channel ...
        assert_eq!(s.receive(&A, "f0", &id(2), 0, "y", 0), Received::Later);
        assert_eq!(s.receive(&B, "f2", &id(2), 0, "y", 0), Received::Later);
        // ... while this computer can still post (the 1 GiB in and out is not reached).
        s.post(&B, "evani.sync", &id(1), &"z".repeat(MAX_APP_BODY), 0)
            .unwrap();
    }

    #[test]
    fn pages_stay_under_the_budget() {
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        let body = "\"".repeat(MAX_APP_BODY);
        for n in 0..4u8 {
            s.receive(&A, "p", &id(n), 0, &body, 0);
        }
        let (page, more) = s.page("p", 0, 500);
        // Each escapes to 512 KiB: one per answer.
        assert_eq!(page.len(), 1);
        assert!(more);
        let (page, more) = s.page("p", 3, 500);
        assert_eq!((page.len(), more), (1, false));
        let (page, more) = s.page("p", 0, 2);
        assert_eq!((page.len(), more), (1, true));
        let (none, more) = s.page("nothing", 0, 10);
        assert!(none.is_empty() && !more);
    }

    fn mid(n: usize) -> MsgId {
        let mut i = [0x44u8; 16];
        i[..8].copy_from_slice(&(n as u64).to_be_bytes());
        i
    }

    /// 0.6.2 (security review S3): while no app on this computer has read a
    /// channel, a paired computer can queue only MAX_UNREAD_MESSAGES (or
    /// MAX_UNREAD_BYTES) there; more are refused as not read here (the sender keeps
    /// them). Once this computer's app reads the channel, the full limits apply, and
    /// that is remembered across a restart.
    #[test]
    fn a_channel_nothing_here_reads_takes_only_a_little() {
        assert_eq!(NOT_READ_HERE, "not_read_here");
        let dir = crate::testutil::test_dir();
        let mut s = Store::open(dir.path()).unwrap();
        for n in 0..MAX_UNREAD_MESSAGES {
            assert!(
                matches!(
                    s.receive(&A, "unread", &mid(n), 0, "x", 0),
                    Received::Stored { .. }
                ),
                "{n}"
            );
        }
        assert_eq!(
            s.receive(&A, "unread", &mid(MAX_UNREAD_MESSAGES), 0, "x", 0),
            Received::NotReadHere
        );
        // Another computer can't add to it either: the cap is the channel's.
        assert_eq!(
            s.receive(&B, "unread", &mid(1), 0, "x", 0),
            Received::NotReadHere
        );
        assert_eq!(s.inbox_len("unread"), MAX_UNREAD_MESSAGES);
        assert!(!s.claimed("unread"));
        // Bytes: 1 MiB of 256 KiB bodies is 4 messages.
        let body = "y".repeat(MAX_APP_BODY);
        let mut stored = 0;
        loop {
            match s.receive(&A, "big", &mid(stored), 0, &body, 0) {
                Received::Stored { .. } => stored += 1,
                Received::NotReadHere => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(stored, (MAX_UNREAD_BYTES / MAX_APP_BODY as u64) as usize);
        // The refusal survives a restart (nothing was claimed) ...
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        assert!(!s.claimed("unread"));
        assert_eq!(
            s.receive(&A, "unread", &mid(MAX_UNREAD_MESSAGES), 0, "x", 0),
            Received::NotReadHere
        );
        // ... until this computer's app reads the channel: then it takes more, and
        // keeps taking more after a restart.
        s.claim("unread").unwrap();
        assert!(s.claimed("unread"));
        assert!(matches!(
            s.receive(&A, "unread", &mid(MAX_UNREAD_MESSAGES), 0, "x", 0),
            Received::Stored { .. }
        ));
        drop(s);
        let mut s = Store::open(dir.path()).unwrap();
        assert!(s.claimed("unread"), "remembered in the journal");
        assert!(matches!(
            s.receive(&A, "unread", &mid(MAX_UNREAD_MESSAGES + 1), 0, "x", 0),
            Received::Stored { .. }
        ));
        // A channel this computer's app posted on, or acknowledged (also before
        // 0.6.2), is read here.
        s.post(&A, "mine", &id(1), "hello", 0).unwrap();
        assert!(s.claimed("mine"));
        s.receive(&A, "acked", &id(1), 0, "x", 0);
        assert!(!s.claimed("acked"));
        s.ack("acked", 1).unwrap();
        assert!(s.claimed("acked"));
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        assert!(s.claimed("mine") && s.claimed("acked"));
        assert!(!s.claimed("big"));
    }
}
