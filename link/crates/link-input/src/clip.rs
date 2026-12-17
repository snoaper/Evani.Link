//! What was copied: this computer's latest copy (with its content, to hand out on
//! request) and each paired computer's latest offer (metadata only).
//!
//! One order for every copy: each copy gets a number from a clock both computers
//! keep in step (the largest number either has seen, and never behind the time), so
//! "the newest copy" means the same on both, whatever their own clocks say. A
//! computer takes another's copy only when its number is above what is on its own
//! clipboard now.
//!
//! Anti-echo: content this computer wrote itself (fetched from another computer)
//! is remembered by its hash and never announced back; the clipboard change its own
//! write causes is not looked at as a copy; and a computer that already holds the
//! same content (same hash) does not fetch it again.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iroh::EndpointId;

use crate::platform::ClipContent;
use crate::proto::{ClipItem, ClipKind, ClipOffer, MAX_LISTED_ITEMS};

/// How often the clipboard's change number is read, where the system can't tell
/// of a copy itself.
pub const POLL: Duration = Duration::from_millis(250);
/// Where the system tells of every copy, the change number is still looked at
/// this often, should a call ever be missed.
pub const LISTEN_SAFETY: Duration = Duration::from_secs(2);
/// A paste waits this long for the names and sizes of files copied on the other
/// computer (the files themselves are read as they are pasted).
pub const PROMISE_WAIT: Duration = Duration::from_secs(2);
/// A folder of files brought here for an earlier copy is removed once it is this
/// old and a newer copy of that computer is brought here.
pub const STAGING_KEPT: Duration = Duration::from_secs(10 * 60);
/// Files are brought here in the background only while this much stays free on
/// the drive afterwards.
pub const STAGING_SPARE: u64 = 1024 * 1024 * 1024;
/// After "I copied" from another computer, a paste there waits this long for the
/// offer that follows it.
pub const NOTE_WAIT: Duration = Duration::from_secs(1);
/// A paste waits this long for text or a picture copied on the other computer.
pub const PASTE_WAIT: Duration = Duration::from_secs(5);
/// An "I copied" note is forgotten after this long without its offer.
pub const NOTE_KEPT: Duration = Duration::from_secs(5);
/// Over the internet, a copy is taken as it arrives only up to this size; a bigger
/// one comes with the switch hotkey or Ctrl+V, as before.
pub const EAGER_INTERNET_BYTES: u64 = 1024 * 1024;

/// Largest text handed out or taken (16 MiB).
pub const MAX_TEXT: u64 = 16 * 1024 * 1024;
/// Largest HTML, and largest RTF, carried with formatted text (16 MiB each). A
/// bigger one is left behind; the text still goes.
pub const MAX_RICH_PART: u64 = 16 * 1024 * 1024;
/// Copied files a program hands out one by one (a mail's attachment, files inside
/// a zip folder) are first saved here, up to this much and this long.
pub const MAX_SPOOL_BYTES: u64 = 512 * 1024 * 1024;
pub const SPOOL_WAIT: Duration = Duration::from_secs(30);
/// The same for such files dragged to the edge (the drag waits for it).
pub const MAX_DRAG_SPOOL_BYTES: u64 = 256 * 1024 * 1024;
pub const DRAG_SPOOL_WAIT: Duration = Duration::from_secs(10);
/// Largest picture handed out or taken (64 MiB of PNG).
pub const MAX_PNG: u64 = 64 * 1024 * 1024;
/// Most items in one file paste.
pub const MAX_FILES: u64 = 10_000;
/// Largest file paste into a folder ("Paste from" in Explorer or Finder).
pub const MAX_FOLDER_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// Largest file paste onto the clipboard (the tray's Paste from).
pub const MAX_CLIPBOARD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Largest file paste fetched while pressing Ctrl+V (or Command+V) on a computer
/// being controlled: the keys wait for it, so it must be quick.
pub const MAX_KEYPASTE_BYTES: u64 = 512 * 1024 * 1024;

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sizes as people read them.
pub fn size_text(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b < K {
        format!("{bytes} bytes")
    } else if b < K * K {
        format!("{:.0} KB", b / K)
    } else if b < K * K * K {
        format!("{:.1} MB", b / K / K)
    } else {
        format!("{:.1} GB", b / K / K / K)
    }
}

/// What a log line may say about a copy: its kind and size, never a file's name
/// or anything of the content itself.
pub fn describe_for_log(kind: &ClipKind) -> String {
    match kind {
        ClipKind::Files {
            count, total_bytes, ..
        } => format!("{count} file item(s), {total_bytes} bytes"),
        ClipKind::Text { chars, .. } => format!("text, {chars} characters"),
        ClipKind::Rich {
            chars,
            html_bytes,
            rtf_bytes,
            ..
        } => format!(
            "formatted text, {chars} characters, {html_bytes} bytes of HTML, {rtf_bytes} of RTF"
        ),
        ClipKind::Image {
            width,
            height,
            png_bytes,
        } => format!("a picture, {width}x{height}, {png_bytes} bytes"),
    }
}

/// "a picture (1920 × 1080)", "3 files (12.0 MB)", "some text (120 characters)".
pub fn describe(kind: &ClipKind) -> String {
    match kind {
        ClipKind::Text { chars, .. } => {
            if *chars == 1 {
                "some text (1 character)".into()
            } else {
                format!("some text ({chars} characters)")
            }
        }
        ClipKind::Rich { chars, .. } => {
            if *chars == 0 {
                "some formatted text".into()
            } else if *chars == 1 {
                "some formatted text (1 character)".into()
            } else {
                format!("some formatted text ({chars} characters)")
            }
        }
        ClipKind::Image { width, height, .. } => {
            format!("a picture ({width} \u{d7} {height})")
        }
        ClipKind::Files {
            items,
            count,
            total_bytes,
        } => {
            let folders = items.iter().filter(|i| i.folder).count() as u64;
            let what = if *count == 1 {
                match items.first() {
                    Some(i) if i.folder => format!("the folder \"{}\"", i.name),
                    Some(i) => format!("the file \"{}\"", i.name),
                    None => "1 file".into(),
                }
            } else if folders == *count {
                format!("{count} folders")
            } else {
                format!("{count} files")
            };
            format!("{what} ({})", size_text(*total_bytes))
        }
    }
}

/// Builds the offer for a copy. File sizes are counted here (bounded: at most
/// [`MAX_FILES`] entries are looked at, the rest count as more than the limit).
pub fn offer_for(id: u64, content: &ClipContent) -> ClipOffer {
    let kind = match content {
        ClipContent::Text(t) => ClipKind::Text {
            chars: t.chars().count() as u64,
            bytes: t.len() as u64,
        },
        ClipContent::Png { width, height, png } => ClipKind::Image {
            width: *width,
            height: *height,
            png_bytes: png.len() as u64,
        },
        ClipContent::Rich { text, html, rtf } => ClipKind::Rich {
            chars: text.chars().count() as u64,
            bytes: text.len() as u64,
            html_bytes: html.as_ref().map_or(0, |h| h.len() as u64),
            rtf_bytes: rtf.as_ref().map_or(0, |r| r.len() as u64),
        },
        ClipContent::Files(paths) => {
            let mut items = Vec::new();
            let mut count = 0u64;
            let mut total = 0u64;
            let mut budget = MAX_FILES + 1;
            for p in paths {
                let folder = p.is_dir();
                let bytes = if folder {
                    folder_bytes(p, &mut budget)
                } else {
                    p.metadata().map(|m| m.len()).unwrap_or(0)
                };
                count += 1;
                total = total.saturating_add(bytes);
                if items.len() < MAX_LISTED_ITEMS {
                    items.push(ClipItem {
                        name: p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string()),
                        bytes,
                        folder,
                    });
                }
            }
            ClipKind::Files {
                items,
                count,
                total_bytes: total,
            }
        }
    };
    ClipOffer {
        id,
        copied_unix_ms: unix_ms(),
        kind,
        hash: content.hash(),
    }
}

fn folder_bytes(dir: &Path, budget: &mut u64) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            if *budget == 0 {
                return total;
            }
            *budget -= 1;
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                total = total.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    total
}

/// Every plain file of a copy, with its path in the transfer (a copied folder
/// keeps its name and inside structure). Links are skipped. What goes wrong is
/// said without the file's name or path: the sentence travels to the other
/// computer and into both logs.
pub fn files_of(paths: &[PathBuf]) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for p in paths {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| "A drive or a special place can't be copied across.".to_string())?;
        let meta = std::fs::symlink_metadata(p)
            .map_err(|e| format!("One of the copied items can't be read: {e}."))?;
        if meta.is_file() {
            out.push((name, p.clone()));
        } else if meta.is_dir() {
            let mut stack = vec![(name, p.clone())];
            while let Some((rel, dir)) = stack.pop() {
                let rd = std::fs::read_dir(&dir)
                    .map_err(|e| format!("One of the copied folders can't be read: {e}."))?;
                for e in rd.flatten() {
                    let Ok(ft) = e.file_type() else { continue };
                    let child = format!("{rel}/{}", e.file_name().to_string_lossy());
                    if ft.is_dir() {
                        stack.push((child, e.path()));
                    } else if ft.is_file() {
                        out.push((child, e.path()));
                    }
                }
                if out.len() as u64 > MAX_FILES {
                    return Err(format!(
                        "That's more than {MAX_FILES} files. Send it with Send files instead."
                    ));
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// A free name in `dir`: "photo.png", else "photo (2).png", "photo (3).png" ...
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 2..10_000 {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem} ({}){ext}", unix_ms()))
}

/// Keeps a file name safe on Windows and macOS.
pub fn safe_name(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let t = t.trim().trim_end_matches('.').to_string();
    if t.is_empty() { "Copied".into() } else { t }
}

/// This computer's copy and the others' offers.
pub struct ClipBook {
    own: Mutex<Option<(ClipOffer, ClipContent)>>,
    peers: Mutex<HashMap<EndpointId, ClipOffer>>,
    /// Hashes of content this computer wrote itself (newest last).
    written: Mutex<VecDeque<[u8; 32]>>,
    /// The shared order of copies: the largest number seen, here or from a paired
    /// computer.
    clock: AtomicU64,
    /// What is on this computer's clipboard now, in that order: its number and hash
    /// (this computer's own copy, or the offer it took).
    applied: Mutex<Option<(u64, [u8; 32])>>,
    /// The change number right after this computer's own write: that change is not
    /// a copy.
    own_write: Mutex<Option<u64>>,
    /// "I copied; the offer follows", per computer: its clock then, and when it said so.
    copying: Mutex<HashMap<EndpointId, (u64, Instant)>>,
    /// The change number last looked at.
    seen: Mutex<Option<u64>>,
}

impl Default for ClipBook {
    fn default() -> Self {
        ClipBook {
            own: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            written: Mutex::new(VecDeque::new()),
            clock: AtomicU64::new(0),
            applied: Mutex::new(None),
            own_write: Mutex::new(None),
            copying: Mutex::new(HashMap::new()),
            seen: Mutex::new(None),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the watcher should do after one look at the clipboard.
#[derive(Debug, PartialEq, Eq)]
pub enum Look {
    /// Nothing changed (or the change was this computer's own write).
    Nothing,
    /// It changed: read it now.
    Read,
}

impl ClipBook {
    /// One look at the change number. A change is read at once (no waiting for the
    /// clipboard to go still: a second change is simply read again).
    pub fn look(&self, count: u64) -> Look {
        let mut s = lock(&self.seen);
        match *s {
            None => {
                // The first look: whatever is there was copied before; don't offer it.
                *s = Some(count);
                Look::Nothing
            }
            Some(c) if c == count => Look::Nothing,
            Some(_) => {
                *s = Some(count);
                if *lock(&self.own_write) == Some(count) {
                    // What this computer just put there itself.
                    Look::Nothing
                } else {
                    Look::Read
                }
            }
        }
    }

    /// Forget the change number (the watcher stopped), so a restart doesn't offer
    /// an old copy.
    pub fn reset_watch(&self) {
        *lock(&self.seen) = None;
    }

    /// The clock now (what an "I copied" note carries).
    pub fn clock(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    /// A number from another computer: this clock never falls behind it.
    pub fn saw(&self, n: u64) {
        self.clock.fetch_max(n, Ordering::SeqCst);
    }

    /// The number for a copy made here now: above every number seen, and never
    /// behind the time (so numbers keep growing across restarts).
    fn stamp(&self) -> u64 {
        let floor = unix_ms().saturating_sub(1);
        let mut seen = self.clock.load(Ordering::SeqCst);
        loop {
            let next = seen.max(floor).saturating_add(1);
            match self
                .clock
                .compare_exchange(seen, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return next,
                Err(now) => seen = now,
            }
        }
    }

    /// Another computer's note: its clock, and whether it is copying right now
    /// (`false` also takes back an "I copied" that came to nothing).
    pub fn noted(&self, peer: EndpointId, clock: u64, copying: bool, now: Instant) {
        self.saw(clock);
        let mut c = lock(&self.copying);
        c.retain(|_, (_, at)| now.duration_since(*at) < NOTE_KEPT);
        if copying {
            c.insert(peer, (clock, now));
        } else {
            c.remove(&peer);
        }
    }

    /// `peer` said "I copied" and the offer that follows hasn't arrived yet.
    pub fn awaiting(&self, peer: &EndpointId, now: Instant) -> bool {
        let Some((clock, at)) = lock(&self.copying).get(peer).copied() else {
            return false;
        };
        now.duration_since(at) < NOTE_KEPT && self.offer_of(peer).is_none_or(|o| o.id <= clock)
    }

    /// The content was read after a change. Returns the new offer to announce, or
    /// `None` when it is an echo (written here) or the same as the last copy.
    pub fn copied(&self, content: ClipContent) -> Option<ClipOffer> {
        let hash = content.hash();
        if lock(&self.written).contains(&hash) {
            return None;
        }
        if lock(&self.own)
            .as_ref()
            .is_some_and(|(o, _)| o.hash == hash)
        {
            return None;
        }
        let id = self.stamp();
        let offer = offer_for(id, &content);
        *lock(&self.applied) = Some((id, hash));
        *lock(&self.own) = Some((offer.clone(), content));
        Some(offer)
    }

    /// This computer took `offer` onto its clipboard: `content_hash` is what the
    /// clipboard holds now (a file list's paths differ from the other computer's)
    /// and `count` the change number right after the write.
    pub fn took(&self, offer: &ClipOffer, content_hash: [u8; 32], count: u64) {
        self.wrote(offer.hash);
        self.wrote(content_hash);
        self.saw(offer.id);
        *lock(&self.applied) = Some((offer.id, offer.hash));
        *lock(&self.own_write) = Some(count);
    }

    /// This computer wrote this content itself (fetched from another computer).
    pub fn wrote(&self, hash: [u8; 32]) {
        let mut w = lock(&self.written);
        if !w.contains(&hash) {
            w.push_back(hash);
        }
        while w.len() > 16 {
            w.pop_front();
        }
    }

    pub fn holds_written(&self, hash: &[u8; 32]) -> bool {
        lock(&self.written).contains(hash)
    }

    pub fn own(&self) -> Option<(ClipOffer, ClipContent)> {
        lock(&self.own).clone()
    }

    pub fn own_offer(&self) -> Option<ClipOffer> {
        lock(&self.own).as_ref().map(|(o, _)| o.clone())
    }

    pub fn clear_own(&self) {
        *lock(&self.own) = None;
    }

    /// Another computer's offer. False when it is older than the one held.
    pub fn offered(&self, peer: EndpointId, offer: ClipOffer) -> bool {
        self.saw(offer.id);
        {
            // The offer its "I copied" note promised is here.
            let mut c = lock(&self.copying);
            if c.get(&peer).is_some_and(|(clock, _)| offer.id > *clock) {
                c.remove(&peer);
            }
        }
        let mut p = lock(&self.peers);
        if p.get(&peer).is_some_and(|o| o.id >= offer.id) {
            return false;
        }
        p.insert(peer, offer);
        true
    }

    pub fn offer_of(&self, peer: &EndpointId) -> Option<ClipOffer> {
        lock(&self.peers).get(peer).cloned()
    }

    pub fn offers(&self) -> Vec<(EndpointId, ClipOffer)> {
        let mut v: Vec<_> = lock(&self.peers)
            .iter()
            .map(|(k, o)| (*k, o.clone()))
            .collect();
        v.sort_by_key(|(_, o)| std::cmp::Reverse(o.copied_unix_ms));
        v
    }

    pub fn forget_peer(&self, peer: &EndpointId) -> bool {
        lock(&self.peers).remove(peer).is_some()
    }

    /// Whether `peer`'s offer is something this computer should take: newer (in
    /// the shared order) than what is on this clipboard now, and not what it
    /// already holds. Two copies with the very same number take nothing (no loop).
    pub fn should_take(&self, peer: &EndpointId) -> Option<ClipOffer> {
        let offer = self.offer_of(peer)?;
        if self.holds_written(&offer.hash) {
            return None;
        }
        if let Some((id, hash)) = *lock(&self.applied)
            && (hash == offer.hash || id >= offer.id)
        {
            return None;
        }
        if self.own_offer().is_some_and(|own| own.hash == offer.hash) {
            return None;
        }
        Some(offer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> ClipContent {
        ClipContent::Text(s.into())
    }

    #[test]
    fn a_copy_is_read_at_once_and_offered_once() {
        let b = ClipBook::default();
        assert_eq!(b.look(5), Look::Nothing); // first look: old content
        assert_eq!(b.look(5), Look::Nothing);
        assert_eq!(b.look(6), Look::Read); // changed: read now, no waiting
        assert_eq!(b.look(6), Look::Nothing);
        assert_eq!(b.look(7), Look::Read); // changed again: read again
        let o = b.copied(text("hello")).unwrap();
        assert_eq!(o.kind, ClipKind::Text { chars: 5, bytes: 5 });
        // The same content again is not a new offer.
        assert!(b.copied(text("hello")).is_none());
        let o2 = b.copied(text("world")).unwrap();
        assert!(o2.id > o.id);
    }

    #[test]
    fn content_written_here_is_never_offered_back() {
        let b = ClipBook::default();
        let fetched = text("from the other computer");
        b.wrote(fetched.hash());
        assert!(b.copied(fetched).is_none());
        assert!(b.copied(text("typed here")).is_some());
    }

    #[test]
    fn offers_keep_the_newest_and_same_content_is_not_taken() {
        let b = ClipBook::default();
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let mut o = offer_for(10, &text("x"));
        assert!(b.offered(peer, o.clone()));
        o.id = 9;
        assert!(!b.offered(peer, o.clone()));
        assert_eq!(b.offer_of(&peer).unwrap().id, 10);
        assert!(b.should_take(&peer).is_some());
        // This computer copied the same thing itself: nothing to take.
        b.copied(text("x"));
        assert!(b.should_take(&peer).is_none());
        // A newer copy here wins over an older one there.
        let mut other = offer_for(11, &text("y"));
        other.copied_unix_ms = 1;
        b.offered(peer, other);
        assert!(b.should_take(&peer).is_none());
    }

    #[test]
    fn one_order_for_both_computers_whatever_their_clocks_say() {
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        // The other computer's clock runs an hour ahead of this one's.
        let ahead = unix_ms() + 3_600_000;
        let b = ClipBook::default();
        let theirs = offer_for(ahead, &text("theirs"));
        assert!(b.offered(peer, theirs.clone()));
        assert_eq!(b.should_take(&peer).unwrap().id, ahead);
        // Taken: nothing more to take, and the change it made is not a copy.
        b.look(1);
        b.took(&theirs, text("theirs").hash(), 2);
        assert!(b.should_take(&peer).is_none());
        assert_eq!(b.look(2), Look::Nothing);
        // A copy here afterwards is newer in the shared order, though this
        // computer's own time is behind that number.
        assert_eq!(b.look(3), Look::Read);
        let mine = b.copied(text("mine")).unwrap();
        assert!(mine.id > ahead);
        // After a restart the clock comes back with the first note, so a copy made
        // then is still newer than everything the other computer has seen.
        let again = ClipBook::default();
        again.noted(peer, mine.id + 5, false, Instant::now());
        assert!(again.copied(text("after restart")).unwrap().id > mine.id + 5);
    }

    #[test]
    fn i_copied_is_waited_for_until_its_offer_comes() {
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let b = ClipBook::default();
        let t = Instant::now();
        assert!(!b.awaiting(&peer, t));
        b.noted(peer, 100, true, t);
        assert!(b.awaiting(&peer, t));
        // An older offer doesn't answer it; the one it promised does.
        b.offered(peer, offer_for(90, &text("old")));
        assert!(b.awaiting(&peer, t));
        b.offered(peer, offer_for(101, &text("new")));
        assert!(!b.awaiting(&peer, t));
        // A note whose offer never comes is forgotten, or taken back.
        b.noted(peer, 200, true, t);
        assert!(!b.awaiting(&peer, t + NOTE_KEPT));
        b.noted(peer, 300, true, t);
        b.noted(peer, 300, false, t);
        assert!(!b.awaiting(&peer, t));
    }

    #[test]
    fn descriptions_are_plain() {
        assert_eq!(
            describe(&offer_for(1, &text("hi")).kind),
            "some text (2 characters)"
        );
        let img = ClipKind::Image {
            width: 1920,
            height: 1080,
            png_bytes: 10,
        };
        assert_eq!(describe(&img), "a picture (1920 \u{d7} 1080)");
        let files = ClipKind::Files {
            items: vec![ClipItem {
                name: "a.txt".into(),
                bytes: 3 * 1024 * 1024,
                folder: false,
            }],
            count: 1,
            total_bytes: 3 * 1024 * 1024,
        };
        assert_eq!(describe(&files), "the file \"a.txt\" (3.0 MB)");
    }

    #[test]
    fn copied_files_and_folders_are_listed_with_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("one.txt");
        std::fs::write(&f, b"12345").unwrap();
        let sub = dir.path().join("pics");
        std::fs::create_dir_all(sub.join("inner")).unwrap();
        std::fs::write(sub.join("a.png"), b"abc").unwrap();
        std::fs::write(sub.join("inner").join("b.png"), b"de").unwrap();
        let c = ClipContent::Files(vec![f.clone(), sub.clone()]);
        let o = offer_for(1, &c);
        let ClipKind::Files {
            items,
            count,
            total_bytes,
        } = o.kind
        else {
            panic!()
        };
        assert_eq!((count, total_bytes), (2, 10));
        assert!(items[1].folder);
        let files = files_of(&[f, sub]).unwrap();
        let names: Vec<&str> = files.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(names, ["one.txt", "pics/a.png", "pics/inner/b.png"]);
    }

    #[test]
    fn free_and_safe_names() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_name(dir.path(), "a.png"), dir.path().join("a.png"));
        std::fs::write(dir.path().join("a.png"), b"").unwrap();
        assert_eq!(free_name(dir.path(), "a.png"), dir.path().join("a (2).png"));
        assert_eq!(safe_name("Omen 16: \"copy\"?"), "Omen 16_ _copy__");
        assert_eq!(safe_name("..."), "Copied");
    }
}
