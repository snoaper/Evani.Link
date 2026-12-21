//! Dragging files across the shared edge, and keeping the edge shut while a window
//! is being moved or resized (so Windows Snap works at the edge).
//!
//! How a file drag travels (Evani.Link's own design, written from Microsoft's
//! documented drag-and-drop and shell data-transfer APIs):
//!
//! 1. **The computer the files come from.** A left-button drag reaches the edge.
//!    Before the pointer crosses, a small window under the pointer asks the drag
//!    what it carries (the "catcher"). Files: their paths are kept here, the drag
//!    here is called off (Esc, then the button let go), and the pointer crosses
//!    with the left button still counted as held. [`build_list`] turns the paths
//!    into a [`DragList`]: names below each dragged item and sizes, never paths.
//! 2. **The computer they go to.** `Ctl::DragStart` starts a real drag there,
//!    with the list as *virtual files* (a file group descriptor and one content
//!    stream per file), so the program they are dropped on (File Explorer, a mail,
//!    a chat) copies them with its own progress and its own "replace or skip"
//!    questions. Copy only.
//! 3. **The bytes** are read on demand over the paired link while the program
//!    copies: one stream per file (`Open::DragFile`), a small read-ahead
//!    ([`Pipe`]), a hard time limit on every wait, and a cancel that wakes every
//!    waiting reader. Nothing is written on either computer except by the program
//!    the files were dropped on.
//!
//! Esc, moving back across the edge, or a stop from the other computer ends the
//! drag before the drop ([`query_continue`]). Dropping where files can't go copies
//! nothing.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use crate::proto::{DragItem, DragList, DragOutcome};

/// How long the catcher waits for a drag to show what it carries.
pub const CATCH_WAIT: Duration = Duration::from_millis(400);
/// A read waits at most this long for the next bytes.
pub const READ_IDLE: Duration = Duration::from_secs(30);
/// One read call never takes longer than this in all.
pub const READ_HARD: Duration = Duration::from_secs(120);
/// Bytes read ahead of the copying program, per file.
pub const READ_AHEAD: usize = 1024 * 1024;
/// Most files and folders in one drag.
pub const MAX_ITEMS: usize = 10_000;
/// Longest name of one item below the drop folder, in UTF-16 units (the file
/// descriptor holds 260 with its end mark).
pub const MAX_NAME_UNITS: usize = 259;
/// Most folder levels in one drag.
pub const MAX_DEPTH: usize = 64;
/// After the drop, a copy that hasn't read anything for this long is given up.
pub const COPY_IDLE: Duration = Duration::from_secs(90);
/// The computer the files come from forgets a drag nobody read for this long.
pub const SERVE_IDLE: Duration = Duration::from_secs(10 * 60);

// ------------------------------------------------------------------ the list

/// The dragged paths as a list. Folders are walked (links and junctions inside
/// them are skipped, so a loop can't run forever). Returns the list and, for each
/// item, the local file to read (`None` for folders).
pub fn build_list(
    drag: u64,
    paths: &[PathBuf],
) -> Result<(DragList, Vec<Option<PathBuf>>), String> {
    let mut items = Vec::new();
    let mut local = Vec::new();
    let mut total: u64 = 0;
    for p in paths {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| "A drive or a special place can't be dragged across.".to_string())?;
        walk(p, vec![name], 0, &mut items, &mut local, &mut total)?;
    }
    if items.is_empty() {
        return Err("Nothing that can be copied was dragged.".into());
    }
    let mut list = DragList {
        drag,
        items,
        total_bytes: total,
        icon_png: None,
    };
    // Two dragged items with the same name (from different folders) both go.
    clean_list(&mut list);
    for it in &list.items {
        check_name(&it.path)?;
    }
    Ok((list, local))
}

fn too_many() -> String {
    format!(
        "That's more than {MAX_ITEMS} files and folders at once. Send them with Send files instead."
    )
}

fn walk(
    p: &Path,
    rel: Vec<String>,
    depth: usize,
    items: &mut Vec<DragItem>,
    local: &mut Vec<Option<PathBuf>>,
    total: &mut u64,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(
            "Those folders go too deep to drag across. Send them with Send files instead.".into(),
        );
    }
    let md =
        std::fs::symlink_metadata(p).map_err(|e| format!("A dragged item can't be read: {e}."))?;
    if md.file_type().is_symlink() && depth > 0 {
        return Ok(());
    }
    // The top-level item itself may be a link: follow it once.
    let md = if md.file_type().is_symlink() {
        std::fs::metadata(p).map_err(|e| format!("A dragged item can't be read: {e}."))?
    } else {
        md
    };
    if items.len() >= MAX_ITEMS {
        return Err(too_many());
    }
    let modified_unix_ms = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    check_name(&rel)?;
    if md.is_dir() {
        items.push(DragItem {
            path: rel.clone(),
            bytes: 0,
            folder: true,
            modified_unix_ms,
        });
        local.push(None);
        let mut kids: Vec<_> = std::fs::read_dir(p)
            .map_err(|e| format!("A dragged folder can't be read: {e}."))?
            .flatten()
            .collect();
        kids.sort_by_key(|e| e.file_name());
        for k in kids {
            let mut r = rel.clone();
            r.push(k.file_name().to_string_lossy().into_owned());
            walk(&k.path(), r, depth + 1, items, local, total)?;
        }
    } else if md.is_file() {
        *total = total.saturating_add(md.len());
        items.push(DragItem {
            path: rel,
            bytes: md.len(),
            folder: false,
            modified_unix_ms,
        });
        local.push(Some(p.to_path_buf()));
    }
    Ok(())
}

fn check_name(path: &[String]) -> Result<(), String> {
    let units: usize =
        path.iter().map(|c| c.encode_utf16().count()).sum::<usize>() + path.len().saturating_sub(1);
    if units > MAX_NAME_UNITS {
        return Err(
            "A file name in there is too long to drag across. Send it with Send files instead."
                .into(),
        );
    }
    Ok(())
}

/// One part of a name is safe to create below the drop folder.
fn safe_part(c: &str) -> bool {
    !c.is_empty()
        && c != "."
        && c != ".."
        && !c.ends_with(' ')
        && !c.ends_with('.')
        && !c.chars().any(|ch| {
            ch < ' ' || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
}

/// Checks a list that came from the other computer before anything is shown or
/// read: counts, sizes, names (no `..`, drives, streams or separators inside a
/// part), and that every item sits in a folder listed before it.
pub fn check_list(list: &DragList) -> Result<(), String> {
    let bad = |why: &str| -> Result<(), String> {
        Err(format!(
            "The other computer sent a drag that can't be used ({why})."
        ))
    };
    if list.items.is_empty() {
        return bad("it is empty");
    }
    if list.items.len() > MAX_ITEMS {
        return Err(too_many());
    }
    let mut sum: u64 = 0;
    let mut folders: std::collections::HashSet<&[String]> = Default::default();
    for it in &list.items {
        if it.path.is_empty() || it.path.len() > MAX_DEPTH + 1 {
            return bad("a name has no parts or too many");
        }
        if !it.path.iter().all(|c| safe_part(c)) {
            return bad("a name isn't allowed");
        }
        if check_name(&it.path).is_err() {
            return bad("a name is too long");
        }
        if it.folder && it.bytes != 0 {
            return bad("a folder has a size");
        }
        if it.path.len() > 1 && !folders.contains(&it.path[..it.path.len() - 1]) {
            return bad("an item comes before its folder");
        }
        if it.folder {
            folders.insert(&it.path[..]);
        }
        sum = match sum.checked_add(it.bytes) {
            Some(s) => s,
            None => return bad("the sizes don't add up"),
        };
    }
    if sum != list.total_bytes {
        return bad("the sizes don't add up");
    }
    if let Some(p) = &list.icon_png
        && p.len() > 256 * 1024
    {
        return bad("the picture is too big");
    }
    Ok(())
}

/// One part of a name made safe to create on Windows and macOS: characters a
/// file name can't hold become `_`, spaces and dots at the end go, and a name
/// Windows keeps for a device (`CON`, `NUL`, `COM1` ...) gets a `_` in front.
pub fn clean_part(c: &str) -> String {
    let mut t: String = c
        .chars()
        .map(|ch| {
            if ch < ' ' || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    while t.ends_with(' ') || t.ends_with('.') {
        t.pop();
    }
    if t.is_empty() {
        return "_".into();
    }
    let stem = t.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if device {
        t.insert(0, '_');
    }
    t
}

/// "photo.png" as "photo (2).png", "photo (3).png" ...
fn numbered(name: &str, n: usize) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

/// Makes every name in a list usable instead of refusing the whole list (0.6.5):
/// each part is cleaned ([`clean_part`]), and two items that would land on the
/// same name in the same folder (two dragged files called the same, from
/// different folders; or names that differ only in what was cleaned away, or in
/// capitals) get "name (2)", "name (3)" ... A folder's new name carries to
/// everything inside it. The order, sizes and count stay; [`check_list`] still
/// has the last word.
pub fn clean_list(list: &mut DragList) {
    use std::collections::{HashMap, HashSet};
    // A folder's path as it came, to its path as it will be made.
    let mut renamed: HashMap<Vec<String>, Vec<String>> = HashMap::new();
    // The names taken in each folder (by its new path), without capitals.
    let mut taken: HashMap<Vec<String>, HashSet<String>> = HashMap::new();
    for it in &mut list.items {
        let Some((name, parent)) = it.path.split_last() else {
            continue;
        };
        let new_parent = if parent.is_empty() {
            Vec::new()
        } else {
            match renamed.get(parent) {
                Some(p) => p.clone(),
                // Its folder isn't listed before it: left for `check_list` to refuse.
                None => continue,
            }
        };
        let used = taken.entry(new_parent.clone()).or_default();
        let clean = clean_part(name);
        let mut pick = clean.clone();
        let mut n = 2;
        while !used.insert(pick.to_lowercase()) {
            pick = numbered(&clean, n);
            n += 1;
        }
        let mut new_path = new_parent;
        new_path.push(pick);
        if it.folder {
            renamed.insert(it.path.clone(), new_path.clone());
        }
        it.path = new_path;
    }
}

/// One entry of the file group descriptor, ready for the system: the name with
/// `\` between parts, as UTF-16 with its end mark, at most 260 units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub name: Vec<u16>,
    pub bytes: u64,
    pub folder: bool,
    pub modified_unix_ms: Option<u64>,
}

impl Descriptor {
    /// The size split the way the descriptor holds it (high, low).
    pub fn size_parts(&self) -> (u32, u32) {
        ((self.bytes >> 32) as u32, self.bytes as u32)
    }
}

/// The descriptor entries of a checked list, in its order.
pub fn descriptors(list: &DragList) -> Vec<Descriptor> {
    list.items
        .iter()
        .map(|it| {
            let mut name: Vec<u16> = it.path.join("\\").encode_utf16().collect();
            name.truncate(MAX_NAME_UNITS);
            name.push(0);
            Descriptor {
                name,
                bytes: it.bytes,
                folder: it.folder,
                modified_unix_ms: it.modified_unix_ms,
            }
        })
        .collect()
}

/// Milliseconds since 1970 as a Windows file time (100 ns since 1601).
pub fn unix_ms_to_filetime(ms: u64) -> u64 {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    ms.saturating_mul(10_000).saturating_add(EPOCH_DIFF_100NS)
}

// ------------------------------------------------------------------ the drag loop

/// What the drag on this computer should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continue {
    Go,
    Drop,
    Cancel,
}

/// The drag loop's question, answered: a stop from the other computer (or the
/// pointer going back across the edge), Esc and the right button cancel; letting
/// go of the left button drops.
pub fn query_continue(
    escape: bool,
    left_down: bool,
    right_down: bool,
    cancelled: bool,
) -> Continue {
    if cancelled || escape || right_down {
        Continue::Cancel
    } else if !left_down {
        Continue::Drop
    } else {
        Continue::Go
    }
}

// ------------------------------------------------------------------ move/size gate

/// The edge's answer while a window may be being moved or resized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gate {
    /// Don't cross now.
    pub block: bool,
    /// The "moving" mark is stale (its end was missed): clear it.
    pub clear_stale: bool,
}

/// `hook`: the system said a move or resize started (and not yet that it ended).
/// `in_move_size`: the foreground window's thread says it is in a move or resize.
/// `left_down`: the left button is down. Only a move or resize keeps the pointer
/// here; other drags cross as before. With the button up nothing can be moving.
pub fn gate(hook: bool, in_move_size: bool, left_down: bool) -> Gate {
    if !left_down {
        return Gate {
            block: false,
            clear_stale: hook,
        };
    }
    Gate {
        block: hook || in_move_size,
        clear_stale: false,
    }
}

// ------------------------------------------------------------------ cancel

const PHASE_STARTING: u8 = 0;
const PHASE_DRAGGING: u8 = 1;
const PHASE_DROPPED: u8 = 2;
const PHASE_DONE: u8 = 3;

type Nudge = Box<dyn Fn() + Send + Sync>;

/// Shared by everything of one drag on the computer it was dragged onto: the drag
/// loop, every open file stream and the service.
pub struct DragToken {
    cancelled: AtomicBool,
    preview_visible: AtomicBool,
    phase: AtomicU8,
    pipes: Mutex<Vec<Weak<Pipe>>>,
    nudge: Mutex<Option<Nudge>>,
    // A Mac preview has no local mouse-down. Only a genuine button-up
    // can commit it, never silence, cancellation or a synthetic release.
    release: Mutex<Option<(i32, i32)>>,
    changed: Condvar,
}

impl std::fmt::Debug for DragToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragToken")
            .field("cancelled", &self.cancelled())
            .field("phase", &self.phase.load(Ordering::SeqCst))
            .finish()
    }
}

impl Default for DragToken {
    fn default() -> Self {
        DragToken {
            cancelled: AtomicBool::new(false),
            preview_visible: AtomicBool::new(false),
            phase: AtomicU8::new(PHASE_STARTING),
            pipes: Mutex::new(Vec::new()),
            nudge: Mutex::new(None),
            release: Mutex::new(None),
            changed: Condvar::new(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl DragToken {
    pub fn new() -> Arc<DragToken> {
        Arc::new(DragToken::default())
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// The native drag code actually presented a preview.
    pub fn set_preview_visible(&self, shown: bool) {
        self.preview_visible.store(shown, Ordering::Release);
    }

    pub fn preview_visible(&self) -> bool {
        self.preview_visible.load(Ordering::Acquire)
    }

    /// The drag loop runs (the button is held on this computer).
    pub fn set_dragging(&self) {
        let _ = self.phase.compare_exchange(
            PHASE_STARTING,
            PHASE_DRAGGING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    /// Dropped: from now on only the copying program (or [`DragToken::cancel_all`])
    /// ends it.
    pub fn set_dropped(&self) {
        self.phase.store(PHASE_DROPPED, Ordering::SeqCst);
    }

    /// Over: every stream still open is closed.
    pub fn set_done(&self) {
        {
            let _slot = lock(&self.release);
            self.phase.store(PHASE_DONE, Ordering::SeqCst);
            self.changed.notify_all();
        }
        self.cancel_pipes();
    }

    pub fn dragging(&self) -> bool {
        self.phase.load(Ordering::SeqCst) >= PHASE_DRAGGING
    }

    pub fn dropped(&self) -> bool {
        self.phase.load(Ordering::SeqCst) >= PHASE_DROPPED
    }

    pub fn done(&self) -> bool {
        self.phase.load(Ordering::SeqCst) == PHASE_DONE
    }

    /// The drag loop's wake-up call (it only asks again when something happens).
    pub fn set_nudge(&self, f: Option<Nudge>) {
        *lock(&self.nudge) = f;
    }

    fn nudge(&self) {
        if let Some(f) = lock(&self.nudge).as_ref() {
            f();
        }
    }

    /// One release, on the receiver's desktop, after its preview is visible.
    pub fn release_at(&self, point: (i32, i32)) -> bool {
        self.record_release(point, false)
    }

    /// An identified file has crossed. Its genuine button-up may race
    /// AppKit drawing the first frame. Keep that point for the worker. A
    /// cancellation, timeout or repeated release can never commit it.
    pub(crate) fn release_identified_file(&self, point: (i32, i32)) -> bool {
        self.record_release(point, true)
    }

    fn record_release(&self, point: (i32, i32), allow_starting: bool) -> bool {
        let mut pending = lock(&self.release);
        if self.cancelled() {
            return false;
        }
        let accept = |from| {
            self.phase
                .compare_exchange(from, PHASE_DROPPED, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        };
        // Check the earlier phase first in case the preview starts during
        // this call. No phase can move back to Starting.
        if !(allow_starting && accept(PHASE_STARTING) || accept(PHASE_DRAGGING)) {
            return false;
        }
        *pending = Some(point);
        self.changed.notify_all();
        true
    }

    /// Wait off the UI thread, with no polling of the physical mouse.
    pub fn wait_release(&self, timeout: Duration) -> Option<(i32, i32)> {
        let (mut slot, _) = self
            .changed
            .wait_timeout_while(lock(&self.release), timeout, |v| {
                v.is_none() && !self.cancelled() && !self.done()
            })
            .unwrap_or_else(|e| e.into_inner());
        if self.cancelled() || self.done() {
            return None;
        }
        if slot.is_none() {
            self.cancelled.store(true, Ordering::SeqCst);
        }
        slot.take()
    }

    /// Esc or crossing back cancels an uncommitted drag. Serialize the
    /// decision with release_at so an accepted drop can finish copying.
    pub fn cancel_drag(&self) -> bool {
        {
            let _slot = lock(&self.release);
            if self.dropped() {
                return false;
            }
            self.cancelled.store(true, Ordering::SeqCst);
            self.changed.notify_all();
        }
        self.nudge();
        true
    }

    /// A disconnected peer stops the copy too.
    pub fn cancel_all(&self) {
        {
            let _slot = lock(&self.release);
            self.cancelled.store(true, Ordering::SeqCst);
            self.changed.notify_all();
        }
        self.cancel_pipes();
        self.nudge();
    }

    fn cancel_pipes(&self) {
        let pipes: Vec<_> = lock(&self.pipes).drain(..).collect();
        for p in pipes.iter().filter_map(Weak::upgrade) {
            p.cancel();
        }
    }

    /// Ties a file stream to this drag, so cancelling wakes it.
    pub fn adopt(&self, p: &Arc<Pipe>) {
        if self.cancelled() || self.done() {
            p.cancel();
            return;
        }
        let mut v = lock(&self.pipes);
        v.retain(|w| w.strong_count() > 0);
        v.push(Arc::downgrade(p));
    }
}

// ------------------------------------------------------------------ the pipe

/// Why a read failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("the drag was cancelled")]
    Cancelled,
    #[error("the other computer didn't send the file in time")]
    TimedOut,
    #[error("{0}")]
    Failed(String),
}

/// The reader is gone (cancelled or failed): stop sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipeClosed;

#[derive(Default)]
struct PipeState {
    q: VecDeque<Vec<u8>>,
    /// Bytes of the front chunk already read.
    front: usize,
    buffered: usize,
    received: u64,
    end: Option<Result<(), String>>,
    cancelled: bool,
}

/// One file's bytes on their way from the link (an async task pushes) to the
/// copying program (a blocking reader). Holds at most its read-ahead, never more
/// than the file's announced length, and every wait has a time limit.
pub struct Pipe {
    st: Mutex<PipeState>,
    cv: Condvar,
    space: tokio::sync::Notify,
    cap: usize,
    /// Bytes this pipe carries in all.
    expected: u64,
}

impl std::fmt::Debug for Pipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipe")
            .field("expected", &self.expected)
            .finish()
    }
}

impl Pipe {
    pub fn new(expected: u64, cap: usize) -> Arc<Pipe> {
        Arc::new(Pipe {
            st: Mutex::new(PipeState::default()),
            cv: Condvar::new(),
            space: tokio::sync::Notify::new(),
            cap: cap.max(1),
            expected,
        })
    }

    pub fn expected(&self) -> u64 {
        self.expected
    }

    /// Adds bytes from the link; waits while the read-ahead is full. `Err` when
    /// the reader is gone (cancelled or failed): stop sending.
    pub async fn push(&self, data: &[u8]) -> Result<(), PipeClosed> {
        if data.is_empty() {
            return Ok(());
        }
        loop {
            let notified = self.space.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut s = lock(&self.st);
                if s.cancelled || s.end.is_some() {
                    return Err(PipeClosed);
                }
                if s.received + data.len() as u64 > self.expected {
                    s.end = Some(Err(
                        "the other computer sent more than the file holds".into()
                    ));
                    self.cv.notify_all();
                    return Err(PipeClosed);
                }
                if s.buffered < self.cap {
                    s.received += data.len() as u64;
                    s.buffered += data.len();
                    s.q.push_back(data.to_vec());
                    self.cv.notify_all();
                    return Ok(());
                }
            }
            notified.await;
        }
    }

    /// The link side is finished (or failed). A finish before every announced
    /// byte arrived is a failure.
    pub fn finish(&self, r: Result<(), String>) {
        let mut s = lock(&self.st);
        if s.end.is_none() {
            s.end = Some(match r {
                Ok(()) if s.received != self.expected => {
                    Err("the file stopped before its end".to_string())
                }
                other => other,
            });
        }
        self.cv.notify_all();
        drop(s);
        self.space.notify_waiters();
    }

    /// Wakes everyone; every read from now on fails with [`ReadError::Cancelled`].
    pub fn cancel(&self) {
        let mut s = lock(&self.st);
        s.cancelled = true;
        s.q.clear();
        s.buffered = 0;
        self.cv.notify_all();
        drop(s);
        self.space.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        lock(&self.st).cancelled
    }

    /// Reads at least one byte, waiting at most `idle`. `Ok(0)` at the end.
    pub fn read(&self, buf: &mut [u8], idle: Duration) -> Result<usize, ReadError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let deadline = Instant::now() + idle;
        let mut s = lock(&self.st);
        loop {
            if s.cancelled {
                return Err(ReadError::Cancelled);
            }
            if s.buffered > 0 {
                let mut n = 0;
                while n < buf.len() && s.buffered > 0 {
                    let front = s.front;
                    let Some(chunk) = s.q.front() else { break };
                    let take = (chunk.len() - front).min(buf.len() - n);
                    buf[n..n + take].copy_from_slice(&chunk[front..front + take]);
                    let whole = front + take == chunk.len();
                    n += take;
                    s.buffered -= take;
                    if whole {
                        s.q.pop_front();
                        s.front = 0;
                    } else {
                        s.front = front + take;
                    }
                }
                drop(s);
                self.space.notify_waiters();
                return Ok(n);
            }
            match &s.end {
                Some(Ok(())) => return Ok(0),
                Some(Err(e)) => return Err(ReadError::Failed(e.clone())),
                None => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(ReadError::TimedOut);
            }
            s = self
                .cv
                .wait_timeout(s, deadline - now)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// Fills `buf` unless the end comes first (what a stream's reader expects: a
    /// short read means the end). Each wait is limited by `idle`, the whole call
    /// by `hard`.
    pub fn read_full(
        &self,
        buf: &mut [u8],
        idle: Duration,
        hard: Duration,
    ) -> Result<usize, ReadError> {
        let start = Instant::now();
        let mut n = 0;
        while n < buf.len() {
            let left = hard.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(ReadError::TimedOut);
            }
            match self.read(&mut buf[n..], idle.min(left))? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }
}

// ------------------------------------------------------------------ the system side

/// How the system reads one file of the drag: opens file `index` from `offset`;
/// the [`Pipe`] fills in the background.
pub type OpenFile = Arc<dyn Fn(u32, u64) -> Arc<Pipe> + Send + Sync>;

/// What happens to a drag on the computer it was dragged onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropEvent {
    /// The drag preview is ready for a release.
    Pressed,
    /// Dropped where files are taken; the copy is going on.
    Dropped,
    Ended(DragOutcome),
}

/// Everything a system drag needs.
pub struct DropStart {
    pub list: DragList,
    pub token: Arc<DragToken>,
    pub open: OpenFile,
    pub events: Arc<dyn Fn(DropEvent) + Send + Sync>,
    /// Where the files go when they are let go where nothing takes files: this
    /// computer's Downloads folder (0.6.5). `None`: nowhere, as before.
    pub downloads: Option<PathBuf>,
}

/// What the catcher found at the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Catch {
    /// These files and folders were being dragged; the drag here was called off.
    Files(Vec<PathBuf>),
    /// A browser link from an active drag, never the clipboard.
    Website(String),
    /// Nothing was being dragged, or nothing that is a file.
    Nothing,
    /// Files were being dragged but can't be carried across, in a plain sentence
    /// for the person dragging.
    Refused(String),
}

impl Catch {
    pub fn files(self) -> Option<Vec<PathBuf>> {
        match self {
            Catch::Files(f) if !f.is_empty() => Some(f),
            _ => None,
        }
    }
}

impl std::fmt::Debug for DropStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DropStart")
            .field("items", &self.list.items.len())
            .field("bytes", &self.list.total_bytes)
            .finish()
    }
}

/// The system's part of file drags.
pub trait FileDrag: Send + Sync {
    /// This receiver draws its own preview and uses the paired button-up
    /// directly. Do not inject a native press or release for its preview.
    fn pointer_drop(&self) -> bool {
        false
    }
    /// Open an explicitly dropped, validated address.
    fn open_website(&self, _address: &str) -> bool {
        false
    }
    /// Click-through feedback until the pending website is dropped or cancelled.
    /// Only the hostname is supplied. Failure to draw must not change the drop.
    fn preview_website(&self, _host: &str) -> Option<Box<dyn Send + Sync>> {
        None
    }
    /// An actual browser tab can use the browser's own window drag loop.
    fn tab_drag(&self) -> bool {
        false
    }
    /// Can this computer take part at all?
    fn supported(&self) -> bool;
    /// Is the left button down right now?
    fn left_down(&self) -> bool;
    /// Is another mouse button down as well? Only the left button alone carries
    /// a drag across (0.6.5).
    fn other_button_down(&self) -> bool {
        false
    }
    /// The catcher (blocking, up to `wait`): shows a window under `at`; when a
    /// file drag enters it, calls the drag here off and returns the paths. Files
    /// a program hands out one by one (a mail's attachment) are first saved
    /// below `spool`, a folder of this drag's own.
    fn catch(&self, at: (i32, i32), wait: Duration, spool: &Path) -> Catch;
    /// A picture of a dragged item, as straight-alpha RGBA (width, height, pixels).
    fn icon(&self, path: &Path) -> Option<(u32, u32, Vec<u8>)>;
    /// Starts the drag here. It runs on its own; `start.events` tells how it goes,
    /// and always ends with [`DropEvent::Ended`].
    fn start(&self, start: DropStart) -> Result<(), String>;
}

/// No file drags on this system (yet).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoDrag;

impl FileDrag for NoDrag {
    fn supported(&self) -> bool {
        false
    }
    fn left_down(&self) -> bool {
        false
    }
    fn catch(&self, _at: (i32, i32), _wait: Duration, _spool: &Path) -> Catch {
        Catch::Nothing
    }
    fn icon(&self, _path: &Path) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
    fn start(&self, _start: DropStart) -> Result<(), String> {
        Err("Dragging files onto this computer isn't available yet.".into())
    }
}

/// Whether the person dragging must be told on screen now (not only in the
/// window's "Last:" line): the files didn't arrive, or went somewhere they didn't
/// point at.
pub fn outcome_needs_alert(o: &DragOutcome) -> bool {
    matches!(
        o,
        DragOutcome::Failed(_)
            | DragOutcome::Elevated
            | DragOutcome::Unsupported
            | DragOutcome::NotTaken
            | DragOutcome::Downloads { .. }
    )
}

/// The plain sentence for an outcome, for the person dragging. `there` is the
/// computer the files were dragged onto. `None`: nothing to say (cancelled).
pub fn outcome_text(o: &DragOutcome, there: &str) -> Option<String> {
    let count = |files: &u32| {
        if *files == 1 {
            "1 file".to_string()
        } else {
            format!("{files} files")
        }
    };
    Some(match o {
        DragOutcome::Copied { files, bytes } => format!(
            "Copied {} ({}) to {there}.",
            count(files),
            crate::clip::size_text(*bytes)
        ),
        DragOutcome::Downloads { files, bytes } => format!(
            "Copied {} ({}) to the Downloads folder on {there}, because they were let go where nothing takes files.",
            count(files),
            crate::clip::size_text(*bytes)
        ),
        DragOutcome::Cancelled => return None,
        DragOutcome::NotTaken => {
            format!("Nothing was copied: that place on {there} can't take files.")
        }
        DragOutcome::Elevated => format!(
            "Nothing was copied: that window on {there} runs as administrator, so files can't be dropped on it from another computer. Drop them on a folder or a normal window instead."
        ),
        DragOutcome::Unsupported => format!(
            "Dragging files onto {there} isn't available yet (it works between Windows PCs)."
        ),
        DragOutcome::Failed(m) => format!("The files didn't copy to {there}: {m}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: Vec<(Vec<&str>, u64, bool)>) -> DragList {
        let total = items.iter().map(|i| i.1).fold(0u64, u64::saturating_add);
        DragList {
            drag: 1,
            items: items
                .into_iter()
                .map(|(p, b, f)| DragItem {
                    path: p.into_iter().map(String::from).collect(),
                    bytes: b,
                    folder: f,
                    modified_unix_ms: None,
                })
                .collect(),
            total_bytes: total,
            icon_png: None,
        }
    }

    #[test]
    fn query_continue_decides() {
        assert_eq!(query_continue(false, true, false, false), Continue::Go);
        assert_eq!(query_continue(false, false, false, false), Continue::Drop);
        assert_eq!(query_continue(true, true, false, false), Continue::Cancel);
        // Esc wins over a release that comes with it.
        assert_eq!(query_continue(true, false, false, false), Continue::Cancel);
        // The right button cancels, as in File Explorer.
        assert_eq!(query_continue(false, true, true, false), Continue::Cancel);
        assert_eq!(query_continue(false, false, true, false), Continue::Cancel);
        // A stop from the other side (or going back over the edge) wins over a drop.
        assert_eq!(query_continue(false, false, false, true), Continue::Cancel);
        assert_eq!(query_continue(false, true, false, true), Continue::Cancel);
    }

    #[test]
    fn move_size_gate() {
        let g = |block, clear_stale| Gate { block, clear_stale };
        // Nothing moving: cross.
        assert_eq!(gate(false, false, true), g(false, false));
        // A move or resize (either signal) with the button down: stay.
        assert_eq!(gate(true, false, true), g(true, false));
        assert_eq!(gate(false, true, true), g(true, false));
        assert_eq!(gate(true, true, true), g(true, false));
        // Button up: a left-over mark is stale and cleared; crossing goes on.
        assert_eq!(gate(true, false, false), g(false, true));
        assert_eq!(gate(false, true, false), g(false, false));
        assert_eq!(gate(false, false, false), g(false, false));
    }

    #[test]
    fn list_checks() {
        let ok = list(vec![
            (vec!["Photos"], 0, true),
            (vec!["Photos", "a.jpg"], 10, false),
            (vec!["notes.txt"], 5, false),
        ]);
        assert!(check_list(&ok).is_ok());
        for bad in [
            list(vec![]),
            list(vec![(vec![".."], 1, false)]),
            list(vec![(vec!["a", ".."], 1, false)]),
            list(vec![(vec!["C:"], 1, false)]),
            list(vec![(vec!["a.txt:stream"], 1, false)]),
            list(vec![(vec!["a\\b"], 1, false)]),
            list(vec![(vec!["a/b"], 1, false)]),
            list(vec![(vec![""], 1, false)]),
            list(vec![(vec!["con."], 1, false)]),
            list(vec![(vec!["tab\there"], 1, false)]),
            list(vec![(vec!["dir"], 3, true)]),
            // Contents before (or without) their folder.
            list(vec![(vec!["Photos", "a.jpg"], 1, false)]),
            list(vec![
                (vec!["Photos", "a.jpg"], 1, false),
                (vec!["Photos"], 0, true),
            ]),
        ] {
            assert!(check_list(&bad).is_err(), "{bad:?}");
        }
        let mut wrong_total = ok.clone();
        wrong_total.total_bytes = 1;
        assert!(check_list(&wrong_total).is_err());
        let mut overflow = list(vec![(vec!["a"], u64::MAX, false), (vec!["b"], 2, false)]);
        overflow.total_bytes = 1;
        assert!(check_list(&overflow).is_err());
        let long = "x".repeat(MAX_NAME_UNITS + 1);
        assert!(check_list(&list(vec![(vec![&long], 1, false)])).is_err());
        let mut big_icon = ok.clone();
        big_icon.icon_png = Some(vec![0; 300 * 1024]);
        assert!(check_list(&big_icon).is_err());
        let mut too_many = ok.clone();
        too_many.items = (0..=MAX_ITEMS)
            .map(|i| DragItem {
                path: vec![format!("f{i}")],
                bytes: 0,
                folder: false,
                modified_unix_ms: None,
            })
            .collect();
        too_many.total_bytes = 0;
        assert!(check_list(&too_many).is_err());
    }

    #[test]
    fn descriptor_builder() {
        let l = list(vec![
            (vec!["Photos"], 0, true),
            (vec!["Photos", "big.mov"], 5 * (1 << 30), false),
            (vec!["Photos", "æøå.txt"], 3, false),
        ]);
        let d = descriptors(&l);
        assert_eq!(d.len(), 3);
        assert!(d[0].folder);
        assert_eq!(String::from_utf16_lossy(&d[1].name), "Photos\\big.mov\0");
        assert_eq!(*d[2].name.last().unwrap(), 0);
        assert_eq!(
            String::from_utf16_lossy(&d[2].name[..d[2].name.len() - 1]),
            "Photos\\æøå.txt"
        );
        // Over 4 GB: the high part carries it.
        assert_eq!(d[1].size_parts(), (1, (1u64 << 30) as u32));
        assert_eq!(d[2].size_parts(), (0, 3));
        // Every name fits the descriptor's 260 units with its end mark.
        let long = "y".repeat(MAX_NAME_UNITS);
        let d = descriptors(&list(vec![(vec![&long], 1, false)]));
        assert_eq!(d[0].name.len(), 260);
        assert_eq!(unix_ms_to_filetime(0), 116_444_736_000_000_000);
    }

    #[test]
    fn build_list_walks_folders() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("Top");
        std::fs::create_dir_all(top.join("sub").join("empty")).unwrap();
        std::fs::write(top.join("a.txt"), b"hello").unwrap();
        std::fs::write(top.join("sub").join("b.bin"), vec![7u8; 1000]).unwrap();
        let single = dir.path().join("single.txt");
        std::fs::write(&single, b"xyz").unwrap();
        let (l, local) = build_list(9, &[top.clone(), single.clone()]).unwrap();
        assert!(check_list(&l).is_ok());
        assert_eq!(l.drag, 9);
        assert_eq!(l.total_bytes, 1008);
        let names: Vec<String> = l.items.iter().map(|i| i.path.join("/")).collect();
        assert_eq!(
            names,
            vec![
                "Top",
                "Top/a.txt",
                "Top/sub",
                "Top/sub/b.bin",
                "Top/sub/empty",
                "single.txt"
            ]
        );
        assert_eq!(local.len(), l.items.len());
        assert!(local[0].is_none());
        assert_eq!(local[1].as_deref(), Some(top.join("a.txt").as_path()));
        assert_eq!(local[5].as_deref(), Some(single.as_path()));
        assert!(build_list(1, &[dir.path().join("missing")]).is_err());
        assert!(build_list(1, &[]).is_err());
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn pipe_reads_everything_in_order_with_backpressure() {
        let rt = rt();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let p = Pipe::new(data.len() as u64, 16 * 1024);
        let p2 = p.clone();
        let d2 = data.clone();
        rt.spawn(async move {
            for c in d2.chunks(7000) {
                p2.push(c).await.unwrap();
            }
            p2.finish(Ok(()));
        });
        let mut out = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            let n = p
                .read_full(&mut buf, Duration::from_secs(5), Duration::from_secs(10))
                .unwrap();
            out.extend_from_slice(&buf[..n]);
            if n < buf.len() {
                break;
            }
        }
        assert_eq!(out, data);
        assert_eq!(p.read(&mut buf, Duration::from_millis(10)).unwrap(), 0);
    }

    #[test]
    fn pipe_times_out_instead_of_waiting_forever() {
        let p = Pipe::new(10, 1024);
        let t = Instant::now();
        let mut buf = [0u8; 4];
        assert_eq!(
            p.read(&mut buf, Duration::from_millis(100)),
            Err(ReadError::TimedOut)
        );
        assert!(t.elapsed() < Duration::from_secs(2));
        // The hard limit holds even when each wait could be longer.
        assert_eq!(
            p.read_full(&mut buf, Duration::from_secs(5), Duration::from_millis(50)),
            Err(ReadError::TimedOut)
        );
    }

    #[test]
    fn cancel_wakes_a_waiting_reader_and_the_writer() {
        let rt = rt();
        let token = DragToken::new();
        // A writer waiting for room (the read-ahead is full, nobody reads).
        let full = Pipe::new(1 << 20, 8);
        token.adopt(&full);
        let p2 = full.clone();
        let writer = rt.spawn(async move {
            p2.push(&[1; 8]).await.unwrap();
            p2.push(&[2; 8]).await
        });
        // A reader waiting for bytes that never come.
        let empty = Pipe::new(1 << 20, 8);
        token.adopt(&empty);
        let t2 = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            t2.cancel_all();
        });
        let t = Instant::now();
        let mut buf = [0u8; 8];
        assert_eq!(
            empty.read(&mut buf, Duration::from_secs(10)),
            Err(ReadError::Cancelled)
        );
        assert!(t.elapsed() < Duration::from_secs(5), "woken, not timed out");
        assert_eq!(rt.block_on(writer).unwrap(), Err(PipeClosed));
        assert_eq!(
            full.read(&mut buf, Duration::from_secs(1)),
            Err(ReadError::Cancelled)
        );
        // A pipe adopted after everything was cancelled is cancelled at once.
        let late = Pipe::new(1, 8);
        token.set_done();
        token.adopt(&late);
        assert!(late.is_cancelled());
    }

    #[test]
    fn pipe_bounds() {
        let rt = rt();
        // More than announced: refused, and the reader sees a failure.
        let p = Pipe::new(4, 1024);
        assert_eq!(rt.block_on(p.push(&[0; 5])), Err(PipeClosed));
        let mut buf = [0u8; 8];
        assert!(matches!(
            p.read(&mut buf, Duration::from_millis(50)),
            Err(ReadError::Failed(_))
        ));
        // Ending early is a failure, not a short file.
        let p = Pipe::new(10, 1024);
        rt.block_on(p.push(&[1; 4])).unwrap();
        p.finish(Ok(()));
        assert_eq!(p.read(&mut buf, Duration::from_millis(50)).unwrap(), 4);
        assert!(matches!(
            p.read(&mut buf, Duration::from_millis(50)),
            Err(ReadError::Failed(_))
        ));
        // An empty file ends at once.
        let p = Pipe::new(0, 1024);
        p.finish(Ok(()));
        assert_eq!(p.read(&mut buf, Duration::from_millis(50)).unwrap(), 0);
        // A link failure reaches the reader as a failure.
        let p = Pipe::new(10, 1024);
        p.finish(Err("link dropped".into()));
        assert_eq!(
            p.read(&mut buf, Duration::from_millis(50)),
            Err(ReadError::Failed("link dropped".into()))
        );
    }

    #[test]
    fn only_a_real_release_after_preview_can_commit_once() {
        let token = DragToken::new();
        assert!(!token.release_at((10, 20)));
        token.set_dragging();
        assert!(token.release_at((-180, 350)));
        assert!(!token.release_at((190, 300)));
        assert!(!token.cancel_drag());
        assert_eq!(token.wait_release(Duration::ZERO), Some((-180, 350)));
        for abort in [false, true] {
            let waiting = DragToken::new();
            waiting.set_dragging();
            let t = waiting.clone();
            let worker = std::thread::spawn(move || t.wait_release(Duration::from_secs(2)));
            if abort {
                waiting.cancel_all();
            } else {
                assert!(waiting.cancel_drag());
            }
            assert_eq!(worker.join().unwrap(), None);
            assert!(!waiting.release_at((12, 43)));
        }
        let expired = DragToken::new();
        expired.set_dragging();
        assert!(expired.wait_release(Duration::ZERO).is_none());
        assert!(!expired.release_at((0, 0)));
    }

    #[test]
    fn a_quick_release_of_an_identified_file_survives_preview_start() {
        let token = DragToken::new();
        assert!(token.release_identified_file((160, 980)));
        token.set_dragging();
        assert!(token.dropped());
        assert!(!token.release_identified_file((88, 54)));
        assert_eq!(token.wait_release(Duration::ZERO), Some((160, 980)));
        let cancelled = DragToken::new();
        cancelled.cancel_drag();
        assert!(!cancelled.release_identified_file((10, 20)));
        let lost = DragToken::new();
        assert!(lost.release_identified_file((120, 420)));
        lost.cancel_all();
        assert!(lost.wait_release(Duration::ZERO).is_none());
    }

    #[test]
    fn token_phases() {
        let t = DragToken::new();
        let woke = Arc::new(AtomicBool::new(false));
        let w = woke.clone();
        t.set_nudge(Some(Box::new(move || w.store(true, Ordering::SeqCst))));
        t.set_dragging();
        assert!(t.dragging());
        assert!(t.cancel_drag());
        assert!(t.cancelled());
        assert!(woke.load(Ordering::SeqCst));
        // After the drop, what Esc does no longer stops the copy.
        let t = DragToken::new();
        t.set_dragging();
        t.set_dropped();
        assert!(!t.cancel_drag());
        assert!(!t.cancelled());
        let p = Pipe::new(5, 8);
        t.adopt(&p);
        assert!(!p.is_cancelled());
        t.cancel_all();
        assert!(t.cancelled() && p.is_cancelled());
    }

    #[test]
    fn outcome_sentences() {
        assert_eq!(
            outcome_text(
                &DragOutcome::Copied {
                    files: 2,
                    bytes: 2048
                },
                "Desk"
            )
            .unwrap(),
            format!("Copied 2 files ({}) to Desk.", crate::clip::size_text(2048))
        );
        assert!(outcome_text(&DragOutcome::Cancelled, "Desk").is_none());
        assert!(
            outcome_text(&DragOutcome::Elevated, "Desk")
                .unwrap()
                .contains("administrator")
        );
    }
}

#[cfg(test)]
mod clean_tests {
    use super::*;

    fn item(path: &[&str], bytes: u64, folder: bool) -> DragItem {
        DragItem {
            path: path.iter().map(|s| s.to_string()).collect(),
            bytes,
            folder,
            modified_unix_ms: None,
        }
    }

    fn names(list: &DragList) -> Vec<String> {
        list.items.iter().map(|i| i.path.join("/")).collect()
    }

    #[test]
    fn names_that_clash_or_cannot_be_made_are_changed_not_refused() {
        let mut list = DragList {
            drag: 1,
            items: vec![
                // Two dragged files with one name (from different folders).
                item(&["report.pdf"], 3, false),
                item(&["report.pdf"], 4, false),
                item(&["Report.PDF"], 5, false),
                // A folder whose name Windows can't hold, with a file inside.
                item(&["what?"], 0, true),
                item(&["what?", "a:b.txt"], 1, false),
                item(&["what_"], 0, true),
                item(&["what_", "c.txt"], 1, false),
                // A device name, and a name ending in dots and spaces.
                item(&["NUL.txt"], 1, false),
                item(&["notes. . "], 1, false),
            ],
            total_bytes: 16,
            icon_png: None,
        };
        // As it came, it would be refused whole.
        assert!(check_list(&list).is_err());
        clean_list(&mut list);
        assert_eq!(
            names(&list),
            [
                "report.pdf",
                "report (2).pdf",
                "Report (3).PDF",
                "what_",
                "what_/a_b.txt",
                "what_ (2)",
                "what_ (2)/c.txt",
                "_NUL.txt",
                "notes",
            ]
        );
        check_list(&list).unwrap();
        // Sizes and order are untouched.
        assert_eq!(list.items[1].bytes, 4);
        assert_eq!(list.total_bytes, 16);
    }

    #[test]
    fn a_list_that_tries_to_climb_out_is_still_refused() {
        let mut list = DragList {
            drag: 1,
            items: vec![item(&["..", "evil.txt"], 1, false)],
            total_bytes: 1,
            icon_png: None,
        };
        clean_list(&mut list);
        // Its folder was never listed: the item is left as it came, and refused.
        assert!(check_list(&list).is_err());
    }

    #[test]
    fn only_a_failed_or_misplaced_drop_pops_up() {
        assert!(!outcome_needs_alert(&DragOutcome::Copied {
            files: 1,
            bytes: 1
        }));
        assert!(!outcome_needs_alert(&DragOutcome::Cancelled));
        assert!(outcome_needs_alert(&DragOutcome::NotTaken));
        assert!(outcome_needs_alert(&DragOutcome::Downloads {
            files: 1,
            bytes: 1
        }));
        assert!(
            outcome_text(
                &DragOutcome::Downloads {
                    files: 2,
                    bytes: 10
                },
                "Omen"
            )
            .unwrap()
            .contains("Downloads folder on Omen")
        );
    }
}
