//! The input service: one per agent. It watches this computer's own mouse and
//! keyboard (while "Share keyboard and mouse" is on), moves onto the other computers
//! across the shared edges, answers other computers that want to control this one,
//! and keeps the clipboard offers.
//!
//! Safety, in order: everything is off until the owner turns it on, on each
//! computer; a computer is answered only when the agent's [`Host::check`] passes
//! (paired, allowed by name on this computer, Premium on both), and that check comes
//! before anything else is read; while another computer controls this one the
//! status says so (the tray shows it on screen); the release hotkey works on both
//! sides; nothing is injected while the screen is locked or a secure screen is up;
//! Ctrl+Alt+Delete is never sent; and every key is let go after about a second of
//! silence or when the link drops.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_proto::{
    StreamKind,
    frame::{read_frame, write_frame},
};
use tokio::sync::{Notify, mpsc, watch};
use tracing::{debug, info, warn};

use crate::{
    arrange::{LAYOUT_PROTOCOL, LayoutSync, Merge, PairLayout, merge},
    clip::{self, ClipBook, Look},
    drag::{self, Catch, DragToken, DropEvent, DropStart, OpenFile, Pipe},
    hotkey::{Held, Hotkey, is_secure_attention},
    keys::{Key, Modifier, Os, remap_between},
    layout::{Edge, EdgeRules, Screens, Side},
    motion::{Applier, Guard, HELD_PERIOD, MOVE_PERIOD, Merger, Release, SILENCE_END},
    platform::{
        Blocked, Captured, ClipContent, ClipRead, Desk, FilePromise, Grab, LostReason, SourceError,
        System,
    },
    proto::*,
};

/// A boxed future, for the [`Host`]'s file calls.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a request wants from this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// Control this computer's mouse and keyboard.
    Control,
    /// Read what was copied on this computer.
    Clipboard,
    /// Copy files dragged from this computer onto that one.
    Files,
}

/// A started file transfer: its ID, the file count and the bytes.
pub type SentFiles = ([u8; 16], u64, u64);

/// What the agent supplies: the trust check, the links, and file transfers.
pub trait Host: Send + Sync + 'static {
    /// Only a named Home connection with keyboard access enabled locally
    /// in both directions may use a separately attached keyboard.
    fn shared_keyboard(&self, _peer: &EndpointId) -> bool {
        false
    }
    fn sharing_pointer(&self, _peer: &EndpointId) -> bool {
        false
    }
    fn codex_screen(&self) -> bool {
        false
    }
    fn accept_drop(
        &self,
        _peer: EndpointId,
        _id: [u8; 16],
        _size: u64,
        _digest: [u8; 32],
    ) -> BoxFut<'static, Result<(), String>> {
        Box::pin(async { Err("The inbox is unavailable.".into()) })
    }
    /// May `peer` do this? Paired (and the paired list trusted), allowed by name on
    /// this computer, Evani Premium on both computers. `Err` holds the reason and a
    /// plain sentence for the other computer.
    fn check(&self, peer: &EndpointId, what: Use) -> Result<(), (Refuse, String)>;
    /// The link to a peer, while it is up.
    fn connection(&self, peer: &EndpointId) -> Option<Connection>;
    fn peer_name(&self, peer: &EndpointId) -> String;
    /// Linked paired computers (copies are announced to those `check` allows).
    fn linked_peers(&self) -> Vec<EndpointId>;
    /// Sends copied files to `peer` as transfer purpose `Clipboard { offer }`.
    /// Returns the transfer ID, the file count and the bytes, once it has started.
    fn send_files(
        &self,
        peer: EndpointId,
        offer: u64,
        files: Vec<(String, PathBuf)>,
    ) -> BoxFut<'static, Result<SentFiles, String>>;
    /// From now on, a `Clipboard { offer }` transfer from `peer` goes into `dest`.
    fn expect_files(&self, peer: EndpointId, offer: u64, dest: PathBuf);
    /// Waits for that transfer; returns the files where they now are.
    fn wait_files(
        &self,
        peer: EndpointId,
        offer: u64,
        transfer: [u8; 16],
    ) -> BoxFut<'static, Result<Vec<PathBuf>, String>>;
    /// A folder for files on their way in (one subfolder per paste).
    fn staging_dir(&self) -> PathBuf;
    /// The link to `peer` runs over the internet (not the home network): the
    /// pointer never crosses the screen edge to or from it, and it is used with
    /// the switch hotkeys instead (0.5.0). Default: the home network.
    fn over_internet(&self, _peer: &EndpointId) -> bool {
        false
    }
    /// This computer's saved arrangement for `peer`: where `peer` sits, seen from
    /// here, and who saved it when ([`crate::arrange`]). `None` when it has none.
    fn layout(&self, _peer: &EndpointId) -> Option<PairLayout> {
        None
    }
    /// `peer`'s arrangement is newer: save it (already mirrored to this side).
    /// The host saves it only if it is still newer than what it holds then.
    fn adopt_layout(&self, _peer: &EndpointId, _layout: PairLayout) {}
    /// `peer`'s monitors, as it sent them with its arrangement.
    fn peer_screens(&self, _peer: &EndpointId, _screens: Screens) {}
    /// This computer's Downloads folder: where dragged files go when they are let
    /// go where nothing takes files (0.6.5). `None`: nowhere.
    fn downloads_dir(&self) -> Option<PathBuf> {
        None
    }
    /// Free space for this user on the drive holding `dir`, when known.
    fn free_space(&self, dir: &std::path::Path) -> Option<u64> {
        crate::platform::free_space(dir)
    }
}

/// The owner's settings, as the service uses them.
#[derive(Debug, Clone)]
pub struct InputConfig {
    /// This computer's name.
    pub name: String,
    pub os: Os,
    /// "Share keyboard and mouse": off by default.
    pub enabled: bool,
    /// "Share what I copy" (with allowed computers): off by default.
    pub clipboard: bool,
    pub hotkey: Hotkey,
    /// Swap Ctrl and Command between a Mac and a Windows PC.
    pub swap_ctrl_cmd: bool,
    /// Where each paired computer sits (this computer moves onto those).
    pub layout: Vec<(EndpointId, Side)>,
    pub edge: EdgeRules,
    /// Over the internet: the hotkey that moves this computer's mouse and keyboard
    /// onto each paired computer (the other PC's screen opens full screen here).
    /// Pressing it again, or [`InputConfig::own_switch`], brings them back.
    pub switch_keys: Vec<(EndpointId, Hotkey)>,
    /// This computer's own switch hotkey (brings the mouse and keyboard back).
    pub own_switch: Option<Hotkey>,
}

impl InputConfig {
    pub fn new(name: impl Into<String>) -> InputConfig {
        InputConfig {
            name: name.into(),
            os: Os::this(),
            enabled: false,
            clipboard: false,
            hotkey: Hotkey::default(),
            swap_ctrl_cmd: true,
            layout: Vec::new(),
            edge: EdgeRules::default(),
            switch_keys: Vec::new(),
            own_switch: None,
        }
    }
}

/// What this computer's mouse and keyboard are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// "Share keyboard and mouse" is off.
    Off,
    /// On; this computer's mouse and keyboard work here.
    Ready,
    /// This computer's mouse and keyboard are working on that computer.
    Controlling(EndpointId),
    /// That computer's mouse and keyboard are working on this one.
    Controlled(EndpointId),
}

/// One paired computer this one can move onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerState {
    /// Asking it.
    Connecting,
    /// It allows this computer: move across the edge to use it.
    Ready,
    /// It said no, with its plain sentence.
    Refused { reason: Refuse, message: String },
    /// Not linked now.
    Offline,
}

/// The service's state for the API and the tray.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub mode: Mode,
    pub peers: Vec<(EndpointId, PeerState)>,
    /// Why sharing can't work right now (a missing permission ...).
    pub problem: Option<String>,
    /// The last thing that happened, in plain words ("Omen is locked ...").
    pub notice: Option<String>,
    /// A notice the owner must see on screen now (the tray pops it up): a file
    /// drag refused over the internet. Counted, so the same words show again.
    pub alert: Option<(u64, String)>,
    /// While [`Mode::Controlling`] in a full-screen view (a switch hotkey or the
    /// API, home network or internet): which computer, on which monitor here.
    /// The tray (or Evani.App) shows that computer's screen there.
    pub view: Option<View>,
    /// While [`Mode::Controlled`] by a computer that shows this one in its
    /// full-screen view: this screen is shown to it even with "Share this
    /// screen" off (0.5.3).
    pub viewed_by: Option<EndpointId>,
    /// Why the last copy didn't go to a linked paired computer, or didn't come
    /// here, in a plain sentence (0.6.5): that computer isn't allowed, what was
    /// copied is a kind that isn't carried, or taking it failed. `None` again
    /// after the next copy that went through.
    pub clip_why: Option<String>,
}

impl Default for Status {
    fn default() -> Self {
        Status {
            mode: Mode::Off,
            peers: Vec::new(),
            problem: None,
            notice: None,
            alert: None,
            view: None,
            viewed_by: None,
            clip_why: None,
        }
    }
}

/// How a full-screen view was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewBy {
    /// That computer's switch hotkey.
    Hotkey,
    /// The local API (`POST /v1/input/view`), for Evani.App.
    Api,
}

/// A full-screen view of another computer: this computer's mouse and keyboard
/// work on it, and its screen covers one monitor here (0.5.3).
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub peer: EndpointId,
    /// The monitor here that the view covers: the one the pointer was on when
    /// the hotkey went down (or the one the API asked for), in this computer's
    /// desktop pixels. The other monitors keep showing this computer.
    pub monitor: crate::layout::Monitor,
    /// Its place in [`Screens::monitors`].
    pub monitor_index: usize,
    /// That computer's monitor shown (0 = its main one; the only one for now).
    pub remote_monitor: u32,
    /// How many monitors that computer has (0: not known, an older Evani.Link).
    pub remote_monitors: u32,
    /// The other computer took the view message: its edge gives nothing back and
    /// its pointer stays on the monitor shown. False with an older Evani.Link
    /// (the view works, but its "Share this screen" must be on at home).
    pub full: bool,
    pub by: ViewBy,
}

/// Where fetched content goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchTo {
    /// Onto this computer's clipboard (paste with Ctrl+V or Command+V).
    Clipboard,
    /// Saved into this folder (text as .txt, a picture as .png, files as they are).
    Folder(PathBuf),
}

/// What a fetch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// Where it was saved (for a folder paste).
    pub saved: Vec<PathBuf>,
    /// The sentence for the person ("Copied the file "a.txt" (3.0 MB) from ...").
    pub text: String,
    /// The same for a log line: the kind and size only, never a file's name or
    /// anything of what was copied.
    pub log: String,
}

/// A fetch that failed, with the reason and a plain sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FetchError {
    pub reason: Refuse,
    pub message: String,
}

impl FetchError {
    fn new(reason: Refuse, message: impl Into<String>) -> FetchError {
        FetchError {
            reason,
            message: message.into(),
        }
    }
}

#[path = "assist.rs"]
mod assist;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The other computer's answer arrives within this.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// A refused computer is asked again after this (or at once when a setting changes).
const RETRY_REFUSED: Duration = Duration::from_secs(15);
/// A dropped session is opened again after this.
const RETRY_DROPPED: Duration = Duration::from_secs(2);
/// At most this many waiting moves are folded into one at a time (the loop
/// still answers its other messages in between).
const MAX_FOLD: usize = 256;
/// How far inside the edge the pointer lands when it comes back by the hotkey.
const BACK_INSET: f32 = 24.0;

/// The live link to one computer this one controls.
#[derive(Clone)]
struct Outgoing {
    peer: EndpointId,
    name: String,
    os: Os,
    session: u32,
    conn: Connection,
    tx: mpsc::UnboundedSender<Ctl>,
    datagrams: bool,
    /// It understands [`Ctl::View`] (its [`ViewCaps`]); `None`: an older one.
    view: Option<ViewCaps>,
}

impl Outgoing {
    fn desktop_v3(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.version >= 3)
    }

    fn desktop_v2(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.version >= 2)
    }

    fn send(&self, m: Ctl) {
        let _ = self.tx.send(m);
    }

    fn send_move(&mut self, st: MoveState) {
        if self.datagrams {
            let d = MoveDatagram {
                session: self.session,
                state: st,
            };
            if self
                .conn
                .send_datagram(bytes::Bytes::copy_from_slice(&d.encode()))
                .is_ok()
            {
                return;
            }
            self.datagrams = false;
            debug!("input: datagrams refused; moves go on the stream");
        }
        self.send(Ctl::Move(st));
    }
}

/// Messages into the brain (the task that owns this computer's mouse and keyboard).
enum Cmd {
    RefreshFocus,
    Up(Outgoing),
    Down {
        peer: EndpointId,
        session: u32,
    },
    Answer {
        peer: EndpointId,
        answer: Answer,
    },
    Release,
    Config,
    /// The computers whose link now runs over the internet.
    Places(HashSet<EndpointId>),
    /// The catcher at the edge is done: what it found being dragged.
    Caught {
        peer: EndpointId,
        side: Side,
        fraction: f32,
        pin: (i32, i32),
        caught: Catch,
    },
    /// The list of drag `drag` is ready to serve (`None`: it couldn't be made).
    DragReady {
        peer: EndpointId,
        drag: u64,
        ready: Option<(u32, u64)>,
    },
    /// The API opens a full-screen view of `peer` (on monitor `monitor` here,
    /// or the one under the pointer), or closes the view (`peer: None`).
    View {
        peer: Option<EndpointId>,
        monitor: Option<usize>,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
}

/// A drag this computer serves: the files dragged from here onto `peer`.
struct Served {
    peer: EndpointId,
    list: Arc<DragList>,
    /// The local file of each item (`None` for folders). Never sent.
    local: Arc<Vec<Option<PathBuf>>>,
    last: Instant,
    /// How long it may go unread before it is forgotten: [`drag::SERVE_IDLE`] while the
    /// drag is held over the other computer, [`drag::COPY_IDLE`] from the drop on (the
    /// copy there gives up after that long anyway).
    idle_limit: Duration,
}

impl Served {
    fn live(&self) -> bool {
        self.last.elapsed() < self.idle_limit
    }
}

/// A list of files and, for each, the local file to read (`None` for folders).
type FileList = (Arc<DragList>, Arc<Vec<Option<PathBuf>>>);

/// Copied files this computer hands out on demand: the list of one copy (names
/// and sizes, never paths) and the local file of each item. Kept while it is this
/// computer's newest copy, and for [`drag::COPY_IDLE`] after its last read (a
/// paste going on survives a newer copy).
struct ClipServed {
    list: Arc<DragList>,
    local: Arc<Vec<Option<PathBuf>>>,
    last: Instant,
}

/// Reads of promised files from one computer: one token for all of them, so a
/// link that drops ends every read at once.
struct Pulls {
    token: Arc<DragToken>,
    /// Files being read right now.
    active: AtomicUsize,
}

/// Whose copied files are promised on this clipboard now.
struct Promised {
    peer: EndpointId,
    /// That computer's number for the copy.
    offer: u64,
    /// A program has started pasting from the promise.
    used: Arc<AtomicBool>,
    /// The files are also being brought here whole (once per copy).
    staging: bool,
}

/// Which files a read asks the other computer for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pull {
    /// File drag `0`.
    Drag(u64),
    /// The files of its copy `0`.
    Clip(u64),
}

/// Tells the session controlling this computer to stop.
struct ControlledSlot {
    peer: EndpointId,
    id: u64,
    stop: mpsc::UnboundedSender<StopReason>,
}

struct OutTask {
    kick: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Activity {
    crossings: AtomicUsize,
    previews: AtomicUsize,
    completed: AtomicUsize,
    websites: AtomicUsize,
    // None before first handoff. Some(None) means the local desktop.
    location: Mutex<Option<Option<EndpointId>>>,
    // The optional microphone gate has its own user-selected fallback.
    // Editing it must never move the keyboard or invalidate a desk grant.
    mic_location: Mutex<Option<Option<EndpointId>>>,
    /// Only the two desktops that actually exchanged control can change
    /// physical ownership without another crossing.
    last_pair: Mutex<Option<EndpointId>>,
    keyboard_pair: Mutex<Option<EndpointId>>,
}

impl Activity {
    fn physical_focus(&self, peer: Option<EndpointId>) -> Option<Option<EndpointId>> {
        *lock(&self.mic_location) = Some(peer);
        lock(&self.location).replace(peer)
    }
}

struct Inner {
    activity: Activity,
    assist: Mutex<Option<assist::Permit>>,
    action: tokio::sync::Mutex<()>,
    cfg: RwLock<InputConfig>,
    host: Arc<dyn Host>,
    sys: System,
    book: ClipBook,
    status: watch::Sender<Status>,
    cmd: mpsc::UnboundedSender<Cmd>,
    captured_tx: mpsc::UnboundedSender<Captured>,
    capture_on: Mutex<bool>,
    out_tasks: Mutex<HashMap<EndpointId, OutTask>>,
    controlled: Mutex<Option<ControlledSlot>>,
    next_slot: std::sync::atomic::AtomicU64,
    offers_tx: watch::Sender<u64>,
    watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Drags from this computer, by number.
    drags: Mutex<HashMap<u64, Served>>,
    /// The computers whose link runs over the internet (see [`Host::over_internet`]).
    internet: Mutex<HashSet<EndpointId>>,
    /// Peers whose link is up and whose arrangement was swapped since it came up
    /// (link status repeats while linked; the swap runs once per link-up).
    linked_up: Mutex<std::collections::HashSet<EndpointId>>,
    /// One take onto this clipboard at a time ([`take_small`],
    /// [`take_files_promise`], the swap after [`stage_promised`]).
    take_lock: tokio::sync::Mutex<()>,
    /// Copied files this computer hands out, by the copy's number.
    clip_served: Mutex<HashMap<u64, ClipServed>>,
    /// One list of copied files is built at a time.
    clip_build: tokio::sync::Mutex<()>,
    /// Reads of promised files, per computer they come from. A promise outlives
    /// a link that drops and comes back, so the token is looked up when a file
    /// is opened; a dropped link takes it away and ends its reads.
    pulls: Mutex<HashMap<EndpointId, Arc<Pulls>>>,
    /// File drags going on here, per computer they come from: a dropped link
    /// ends their copy at once.
    drag_tokens: Mutex<Vec<(EndpointId, Weak<DragToken>)>>,
    /// The file promise on this clipboard, if it is one of ours.
    promised: Mutex<Option<Promised>>,
    /// The last on-screen notice about a paste that failed: which copy, and when
    /// (one notice per paste, not one per file).
    pull_alert: Mutex<Option<(u64, Instant)>>,
}

/// The service. Cheap to clone. Needs a Tokio runtime.
#[derive(Clone)]
pub struct InputService {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for InputService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputService")
            .field("mode", &self.status().mode)
            .finish()
    }
}

fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b) | 1
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    u32::from_le_bytes(b) | 1
}

impl InputService {
    /// Starts the service with everything off (whatever `cfg` says is applied with
    /// [`InputService::set_config`]).
    pub fn new(cfg: InputConfig, sys: System, host: Arc<dyn Host>) -> InputService {
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let (captured_tx, captured_rx) = mpsc::unbounded_channel();
        let start = cfg.clone();
        let mut off = cfg;
        off.enabled = false;
        off.clipboard = false;
        let inner = Arc::new(Inner {
            activity: Activity::default(),
            assist: Mutex::new(None),
            action: tokio::sync::Mutex::new(()),
            cfg: RwLock::new(off),
            host,
            sys,
            book: ClipBook::default(),
            status: watch::Sender::new(Status::default()),
            cmd,
            captured_tx,
            capture_on: Mutex::new(false),
            out_tasks: Mutex::new(HashMap::new()),
            controlled: Mutex::new(None),
            next_slot: std::sync::atomic::AtomicU64::new(1),
            offers_tx: watch::Sender::new(0),
            watcher: Mutex::new(None),
            drags: Mutex::new(HashMap::new()),
            internet: Mutex::new(HashSet::new()),
            linked_up: Mutex::new(std::collections::HashSet::new()),
            take_lock: tokio::sync::Mutex::new(()),
            clip_served: Mutex::new(HashMap::new()),
            clip_build: tokio::sync::Mutex::new(()),
            pulls: Mutex::new(HashMap::new()),
            drag_tokens: Mutex::new(Vec::new()),
            promised: Mutex::new(None),
            pull_alert: Mutex::new(None),
        });
        tokio::spawn(brain(Arc::downgrade(&inner), cmd_rx, captured_rx));
        tokio::spawn(recover_accessibility(Arc::downgrade(&inner)));
        let s = InputService { inner };
        s.set_config(start);
        s
    }

    pub fn config(&self) -> InputConfig {
        self.inner
            .cfg
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Applies new settings: starts or stops capture, the sessions and the
    /// clipboard watcher.
    pub fn set_config(&self, cfg: InputConfig) {
        self.apply_config(cfg, true);
    }

    /// Applying a saved switch at launch is not a new request for permission.
    /// The Mac setup window may already have asked, or the owner chose to skip.
    pub fn restore_config(&self, cfg: InputConfig) {
        self.apply_config(cfg, false);
    }

    fn apply_config(&self, cfg: InputConfig, ask_on_enable: bool) {
        if !cfg.enabled {
            self.revoke_codex();
            self.reset_idle_pointer();
            *lock(&self.inner.activity.location) = None;
            *lock(&self.inner.activity.last_pair) = None;
            *lock(&self.inner.activity.keyboard_pair) = None;
        }
        let was = self.config();
        *self.inner.cfg.write().unwrap_or_else(|p| p.into_inner()) = cfg.clone();
        let inner = &self.inner;
        if cfg.enabled && !was.enabled {
            info!("Share keyboard and mouse is on.");
            if ask_on_enable {
                inner.sys.source.request_accessibility();
            }
        }
        if !cfg.enabled && was.enabled {
            info!("Share keyboard and mouse is off.");
            self.stop_controlled(StopReason::Off);
        }
        // Capture.
        {
            let mut on = lock(&inner.capture_on);
            if cfg.enabled && !*on {
                match inner.sys.source.start(inner.captured_tx.clone()) {
                    Ok(()) => {
                        *on = true;
                        inner.status.send_modify(|s| s.problem = None);
                    }
                    Err(e) => {
                        warn!("Shared keyboard and mouse: {e}");
                        let msg = e.to_string();
                        inner.status.send_modify(|s| s.problem = Some(msg));
                    }
                }
            } else if !cfg.enabled && *on {
                inner.sys.source.set_grab(None);
                inner.sys.source.park(false);
                inner.sys.source.stop();
                *on = false;
            }
            if !cfg.enabled {
                inner.status.send_modify(|s| s.problem = None);
            }
        }
        inner.status.send_modify(|s| {
            if !cfg.enabled {
                s.mode = Mode::Off;
                s.peers.clear();
            } else if s.mode == Mode::Off {
                s.mode = Mode::Ready;
            }
        });
        // The clipboard watcher.
        {
            let mut w = lock(&inner.watcher);
            if cfg.clipboard && w.is_none() {
                *w = Some(tokio::spawn(watch_clipboard(Arc::downgrade(inner))));
            } else if !cfg.clipboard
                && let Some(t) = w.take()
            {
                t.abort();
                inner.book.reset_watch();
                inner.book.clear_own();
                // Nothing copied here is handed out any more, and what only works
                // while sharing is on comes off the clipboard (a file promise).
                lock(&inner.clip_served).clear();
                *lock(&inner.promised) = None;
                set_clip_why(inner, None);
                let store = inner.sys.clipboard.clone();
                tokio::task::spawn_blocking(move || {
                    store.unwatch();
                    store.close();
                });
            }
        }
        let _ = inner.cmd.send(Cmd::Config);
        self.refresh_sessions();
        if cfg.clipboard && !was.clipboard {
            info!("Share what I copy is on.");
        }
        // Someone may have been disallowed: end their control.
        // Release the slot before checking permissions or sending Stop.
        // stop_controlled takes this same lock to signal the active session.
        let current = lock(&inner.controlled).as_ref().map(|c| c.peer);
        if let Some(peer) = current
            && inner.host.check(&peer, Use::Control).is_err()
        {
            self.stop_controlled(StopReason::Off);
        }
    }

    /// The actual last edge return takes precedence over a previously
    /// configured physical selector. Local input wakes a parked receiver.
    pub fn idle_pointer(&self, fallback: Option<EndpointId>) -> Option<EndpointId> {
        match *lock(&self.inner.activity.mic_location) {
            Some(Some(peer)) if self.inner.sys.source.parked() => Some(peer),
            Some(_) => None,
            None => fallback,
        }
    }

    /// A new local physical-mouse choice takes priority over an old crossing.
    pub fn reset_idle_pointer(&self) {
        *lock(&self.inner.activity.mic_location) = None;
    }

    pub fn status(&self) -> Status {
        self.inner.status.borrow().clone()
    }

    /// The local agent's own OS permission and event tap, independent of
    /// outgoing peer authorization. Reading this never displays a prompt.
    pub fn capture_health(&self) -> (Option<bool>, bool) {
        let running = *lock(&self.inner.capture_on);
        let trusted = self.inner.sys.source.accessibility_trusted();
        (trusted, running && trusted != Some(false))
    }

    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.inner.status.subscribe()
    }

    /// Changes whenever another computer's clipboard offer arrives or goes.
    pub fn subscribe_offers(&self) -> watch::Receiver<u64> {
        self.inner.offers_tx.subscribe()
    }

    /// Takes this computer's mouse and keyboard back, and stops any other
    /// computer's control of this one (the window's "Release" button).
    pub fn release(&self) {
        let _ = self.inner.cmd.send(Cmd::Release);
        self.stop_controlled(StopReason::Hotkey);
    }

    fn stop_controlled(&self, why: StopReason) {
        stop_controlled(&self.inner, why);
    }

    /// Opens a full-screen view of `peer` (what its switch hotkey does): this
    /// computer's mouse and keyboard work on it, and its screen is to be shown on
    /// monitor `monitor` here ([`Screens::monitors`] index; `None`: the one under
    /// the pointer). From another view it goes straight across. `Err` holds the
    /// plain sentence why it can't (sharing off, that computer not ready).
    pub async fn open_view(&self, peer: EndpointId, monitor: Option<usize>) -> Result<(), String> {
        self.view_cmd(Some(peer), monitor).await
    }

    /// Closes the full-screen view (what the same hotkey again does): every key
    /// and button held on the other computer is let go there, and the pointer
    /// comes back where it was. Nothing happens when no view is open.
    pub async fn close_view(&self) -> Result<(), String> {
        self.view_cmd(None, None).await
    }

    async fn view_cmd(
        &self,
        peer: Option<EndpointId>,
        monitor: Option<usize>,
    ) -> Result<(), String> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.inner
            .cmd
            .send(Cmd::View {
                peer,
                monitor,
                reply,
            })
            .map_err(|_| "Evani.Link is stopping.".to_string())?;
        rx.await
            .map_err(|_| "Evani.Link is stopping.".to_string())?
    }

    /// This computer's monitors now.
    pub fn screens(&self) -> Screens {
        self.inner.sys.source.screens()
    }

    /// Swaps arrangements with `peer` (on link up, and after every save while
    /// linked): both keep the newest ([`crate::arrange::merge`]). Quietly does
    /// nothing with an older Evani.Link, or when `peer` isn't linked.
    pub fn sync_layout(&self, peer: EndpointId) {
        let inner = self.inner.clone();
        tokio::spawn(async move {
            if let Err(e) = sync_layout(&inner, peer).await {
                debug!(
                    "input: no arrangement swap with {}: {e:#}",
                    peer.fmt_short()
                );
            }
        });
    }

    /// A peer's link went up or down (or it was paired, unpaired, allowed ...).
    pub fn on_link(&self, peer: EndpointId, up: bool) {
        if !up {
            self.revoke_peer(peer);
            self.inner.sys.source.park(false);
        }
        if !up {
            lock(&self.inner.linked_up).remove(&peer);
            if lock(&self.inner.controlled)
                .as_ref()
                .is_some_and(|c| c.peer == peer)
            {
                self.stop_controlled(StopReason::Off);
            }
            if self.inner.book.forget_peer(&peer) {
                self.inner.offers_tx.send_modify(|n| *n += 1);
            }
            lock(&self.inner.drags).retain(|_, d| d.peer != peer);
            link_lost(&self.inner, peer);
        } else {
            if self.config().clipboard && self.inner.host.check(&peer, Use::Clipboard).is_ok() {
                // The clocks agree first (this computer may have restarted), then
                // what it copied last.
                let note = ClipNote {
                    clock: self.inner.book.clock(),
                    copying: false,
                };
                tell(&self.inner, peer, Open::Note(note));
                if let Some((offer, _)) = self.inner.book.own() {
                    tell(&self.inner, peer, Open::Offer(offer));
                }
            }
            if lock(&self.inner.linked_up).insert(peer) {
                self.sync_layout(peer);
            }
        }
        self.refresh_sessions();
    }

    /// Which linked computers are over the internet now (the agent asks the live
    /// connections). Edge crossing stops for those, and their switch hotkeys start
    /// working (0.5.0).
    pub fn set_internet(&self, peers: HashSet<EndpointId>) {
        {
            let mut cur = lock(&self.inner.internet);
            if *cur == peers {
                return;
            }
            *cur = peers.clone();
        }
        let _ = self.inner.cmd.send(Cmd::Places(peers));
        self.refresh_sessions();
    }

    /// The computers over the internet, as last set.
    pub fn internet(&self) -> HashSet<EndpointId> {
        lock(&self.inner.internet).clone()
    }

    /// Starts a session to every computer in the layout that is linked, and every
    /// computer with a switch hotkey (home network or internet, 0.5.3), and kicks
    /// the waiting ones.
    pub fn refresh_sessions(&self) {
        let cfg = self.config();
        let mut tasks = lock(&self.inner.out_tasks);
        tasks.retain(|_, t| !t.task.is_finished());
        let wanted: Vec<(EndpointId, Side)> = if cfg.enabled {
            let mut w = cfg.layout.clone();
            for (p, _) in &cfg.switch_keys {
                if !w.iter().any(|(q, _)| q == p) {
                    w.push((*p, Side::Right));
                }
            }
            w
        } else {
            Vec::new()
        };
        // Stop the ones no longer wanted.
        tasks.retain(|peer, t| {
            let keep = wanted.iter().any(|(p, _)| p == peer);
            if !keep {
                t.task.abort();
                let _ = self.inner.cmd.send(Cmd::Down {
                    peer: *peer,
                    session: 0,
                });
            }
            keep
        });
        for (peer, _) in wanted {
            if let Some(t) = tasks.get(&peer) {
                t.kick.notify_one();
                continue;
            }
            let kick = Arc::new(Notify::new());
            // The session doesn't keep the side: the owner can move the PC in the
            // arranger while it is up, and the crossing itself says which edge
            // it went through (see `Where::Remote`).
            let task = tokio::spawn(out_session(Arc::downgrade(&self.inner), peer, kick.clone()));
            tasks.insert(peer, OutTask { kick, task });
        }
    }

    /// An input stream another computer opened (its first byte is already read).
    pub fn handle(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        let inner = self.inner.clone();
        tokio::spawn(async move {
            if let Err(e) = incoming(inner, peer, send, recv).await {
                debug!("input stream from {}: {e:#}", peer.fmt_short());
            }
        });
    }

    /// Every paired computer's latest copy (metadata only), newest first.
    pub fn offers(&self) -> Vec<(EndpointId, ClipOffer)> {
        self.inner.book.offers()
    }

    /// This computer's own latest copy, if "Share what I copy" is on.
    pub fn own_offer(&self) -> Option<ClipOffer> {
        self.inner.book.own_offer()
    }

    /// Fetches `peer`'s latest copy into the clipboard or a folder.
    pub async fn fetch(&self, peer: EndpointId, to: FetchTo) -> Result<Fetched, FetchError> {
        let limit = clip_limit(&to);
        fetch(&self.inner, peer, to, limit).await
    }

    /// Stops everything (agent shutting down): lets go of every key, ends every
    /// read of promised or dragged files, and takes a file promise off the
    /// clipboard (it can't be pasted once this service is gone).
    pub fn close(&self) {
        let mut c = self.config();
        c.enabled = false;
        c.clipboard = false;
        self.set_config(c);
        let pulls: Vec<Arc<Pulls>> = lock(&self.inner.pulls).drain().map(|(_, p)| p).collect();
        for p in pulls {
            p.token.cancel_all();
        }
        let drags: Vec<Arc<DragToken>> = lock(&self.inner.drag_tokens)
            .drain(..)
            .filter_map(|(_, t)| t.upgrade())
            .collect();
        for t in drags {
            t.cancel_all();
        }
        // Done here, not left to a task: the runtime may be stopping too.
        self.inner.sys.clipboard.unwatch();
        self.inner.sys.clipboard.close();
    }
}

fn clip_limit(to: &FetchTo) -> u64 {
    match to {
        FetchTo::Clipboard => clip::MAX_CLIPBOARD_BYTES,
        FetchTo::Folder(_) => clip::MAX_FOLDER_BYTES,
    }
}

fn stop_controlled(inner: &Arc<Inner>, why: StopReason) {
    lock(&inner.assist).take();
    if let Some(c) = lock(&inner.controlled).as_ref() {
        let _ = c.stop.send(why);
    }
}

fn permitted_keyboard(inner: &Inner, peer: EndpointId) -> bool {
    if *lock(&inner.activity.keyboard_pair) != Some(peer) {
        return false;
    }
    keyboard_allowed(inner, peer)
}

fn keyboard_allowed(inner: &Inner, peer: EndpointId) -> bool {
    let enabled = {
        let cfg = inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        cfg.enabled && cfg.layout.iter().any(|(key, _)| *key == peer)
    };
    enabled
        && *lock(&inner.activity.last_pair) == Some(peer)
        && !inner.host.over_internet(&peer)
        && inner.host.shared_keyboard(&peer)
        && inner.host.check(&peer, Use::Control).is_ok()
        && inner.sys.sink.desk() == Desk::Normal
        && inner.sys.sink.blocked_now().is_none()
}

fn set_peer_state(inner: &Inner, peer: EndpointId, st: PeerState) {
    inner.status.send_if_modified(|s| {
        if !inner.cfg.read().unwrap_or_else(|p| p.into_inner()).enabled {
            return false;
        }
        match s.peers.iter_mut().find(|(p, _)| *p == peer) {
            Some((_, old)) if *old == st => false,
            Some((_, old)) => {
                *old = st;
                true
            }
            None => {
                s.peers.push((peer, st));
                true
            }
        }
    });
}

/// A notice that pops up on screen (see [`Status::alert`]).
fn alert(inner: &Inner, text: impl Into<String>) {
    let t = text.into();
    info!("{t}");
    inner.status.send_modify(|s| {
        let n = s.alert.as_ref().map_or(1, |(n, _)| n + 1);
        s.notice = Some(t.clone());
        s.alert = Some((n, t));
    });
}

fn notice(inner: &Inner, text: impl Into<String>) {
    let t = text.into();
    info!("{t}");
    inner.status.send_modify(|s| s.notice = Some(t));
}

/// A notice whose words name what was copied (a file's name): the person sees
/// `shown`, the log gets `logged`, which holds only the kind and size.
fn notice_named(inner: &Inner, shown: impl Into<String>, logged: impl std::fmt::Display) {
    info!("{logged}");
    let t = shown.into();
    inner.status.send_modify(|s| s.notice = Some(t));
}

/// Sets or clears the "why it didn't come over" line ([`Status::clip_why`]). The
/// first time a reason comes up it is also the notice; whoever shows the
/// clipboard's state is told of every change.
fn set_clip_why(inner: &Inner, why: Option<String>) {
    let mut fresh = None;
    let changed = inner.status.send_if_modified(|s| {
        if s.clip_why == why {
            return false;
        }
        s.clip_why = why.clone();
        if let Some(w) = &why {
            s.notice = Some(w.clone());
            fresh = Some(w.clone());
        }
        true
    });
    if let Some(w) = fresh {
        info!("{w}");
    }
    if changed {
        inner.offers_tx.send_modify(|n| *n += 1);
    }
}

/// The link to `peer` is gone (or it may no longer be used): every read of its
/// files ends now, not after a read's time limit. A copy that was going on is
/// said on screen, because the program copying only stops quietly.
fn link_lost(inner: &Arc<Inner>, peer: EndpointId) {
    {
        let mut granted = lock(&inner.activity.keyboard_pair);
        if *granted == Some(peer) {
            *granted = None;
        }
    }
    let name = inner.host.peer_name(&peer);
    if let Some(p) = lock(&inner.pulls).remove(&peer) {
        let busy = p.active.load(Ordering::SeqCst) > 0;
        p.token.cancel_all();
        if busy {
            alert(
                inner,
                format!(
                    "The link to {name} dropped while its copied files were being pasted here, so the paste stopped. Paste them again when it is linked."
                ),
            );
        }
    }
    let drags: Vec<Arc<DragToken>> = {
        let mut v = lock(&inner.drag_tokens);
        let mine = v
            .iter()
            .filter(|(p, _)| *p == peer)
            .filter_map(|(_, t)| t.upgrade())
            .collect();
        v.retain(|(p, t)| *p != peer && t.strong_count() > 0);
        mine
    };
    // How a copy cut short ended is said by the drag itself ([`start_drop`]).
    for t in drags {
        t.cancel_all();
    }
}

// ---------------------------------------------------------------- controlling side

/// A denied startup has no tap and therefore no tap watchdog. Retry locally
/// when permission becomes available, without reapplying a stale config,
/// changing consent or restarting any clipboard or network service.
async fn recover_accessibility(inner: Weak<Inner>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(i) = inner.upgrade() else { return };
        if i.status.borrow().problem.is_none()
            || !i.cfg.read().unwrap_or_else(|e| e.into_inner()).enabled
            || i.sys.source.accessibility_trusted() != Some(true)
        {
            continue;
        }
        let retry = tokio::task::spawn_blocking(move || {
            let mut on = lock(&i.capture_on);
            if *on
                || !i.cfg.read().unwrap_or_else(|e| e.into_inner()).enabled
                || i.sys.source.accessibility_trusted() != Some(true)
            {
                return false;
            }
            match i.sys.source.start(i.captured_tx.clone()) {
                Ok(()) => {
                    *on = true;
                    info!("Accessibility granted. Keyboard and mouse capture started.");
                    i.status.send_modify(|s| s.problem = None);
                    drop(on);
                    let _ = i.cmd.send(Cmd::Config);
                    true
                }
                Err(e) => {
                    let message = e.to_string();
                    i.status.send_if_modified(|s| {
                        if s.problem.as_ref() == Some(&message) {
                            return false;
                        }
                        s.problem = Some(message);
                        true
                    });
                    false
                }
            }
        })
        .await;
        if !matches!(retry, Ok(true)) {
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
    }
}

/// Keeps a session open to one computer in the layout, so crossing the edge is
/// instant: asks, waits, asks again when refused (or when kicked).
async fn out_session(inner: Weak<Inner>, peer: EndpointId, kick: Arc<Notify>) {
    loop {
        let Some(i) = inner.upgrade() else { return };
        let Some(conn) = i.host.connection(&peer) else {
            set_peer_state(&i, peer, PeerState::Offline);
            drop(i);
            kick.notified().await;
            continue;
        };
        set_peer_state(&i, peer, PeerState::Connecting);
        let result = run_out_session(&i, peer, conn).await;
        let wait = match result {
            Ok(()) => RETRY_DROPPED,
            Err(OutEnd::Refused(reason, message)) => {
                set_peer_state(&i, peer, PeerState::Refused { reason, message });
                RETRY_REFUSED
            }
            Err(OutEnd::Failed(e)) => {
                debug!("input: session to {} ended: {e:#}", peer.fmt_short());
                if i.host.connection(&peer).is_none() {
                    set_peer_state(&i, peer, PeerState::Offline);
                }
                RETRY_DROPPED
            }
        };
        drop(i);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = kick.notified() => {}
        }
    }
}

/// Asks whether the other computer understands [`Ctl::View`] (0.5.3). An older
/// one can't read the question and drops the stream: an error here.
async fn ask_view_caps(conn: &Connection) -> anyhow::Result<ViewCaps> {
    let ask = async {
        let (mut send, mut recv) = conn.open_bi().await?;
        let _ = send.set_priority(StreamKind::Input.priority());
        send.write_all(&[StreamKind::Input as u8]).await?;
        write_frame(&mut send, &Open::ViewCaps, MAX_MSG).await?;
        let caps: ViewCaps = read_frame(&mut recv, MAX_MSG).await?;
        let _ = send.finish();
        anyhow::Ok(caps)
    };
    tokio::time::timeout(Duration::from_secs(3), ask)
        .await
        .map_err(|_| anyhow::anyhow!("no answer"))?
}

enum OutEnd {
    Refused(Refuse, String),
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for OutEnd {
    fn from(e: E) -> Self {
        OutEnd::Failed(e.into())
    }
}

async fn run_out_session(
    inner: &Arc<Inner>,
    peer: EndpointId,
    conn: Connection,
) -> Result<(), OutEnd> {
    let cfg = inner.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    let (mut send, mut recv) = conn.open_bi().await?;
    let _ = send.set_priority(StreamKind::Input.priority());
    send.write_all(&[StreamKind::Input as u8]).await?;
    let session = random_u32();
    let hello = Hello {
        protocol: PROTOCOL,
        name: cfg.name.clone(),
        os: cfg.os,
        session,
    };
    write_frame(&mut send, &Open::Control(hello), MAX_MSG).await?;
    let first: Answer = tokio::time::timeout(ANSWER_TIMEOUT, read_frame(&mut recv, MAX_MSG))
        .await
        .map_err(|_| anyhow::anyhow!("no answer"))??;
    let (name, os) = match first {
        Answer::Accepted { name, os } => (name, os),
        Answer::Refused { reason, message } => return Err(OutEnd::Refused(reason, message)),
        other => return Err(anyhow::anyhow!("unexpected first answer {other:?}").into()),
    };
    info!("{name} can be used with this computer's mouse and keyboard.");
    let view = match ask_view_caps(&conn).await {
        Ok(c) => Some(c),
        Err(e) => {
            debug!("input: {name} has no full-screen view messages (an older Evani.Link): {e:#}");
            None
        }
    };
    set_peer_state(inner, peer, PeerState::Ready);
    let (tx, mut rx) = mpsc::unbounded_channel::<Ctl>();
    let out = Outgoing {
        peer,
        name,
        os,
        session,
        datagrams: conn.max_datagram_size().is_some_and(|n| n >= DATAGRAM_LEN),
        conn,
        tx,
        view,
    };
    let _ = inner.cmd.send(Cmd::Up(out));
    let writer = async {
        while let Some(m) = rx.recv().await {
            write_frame(&mut send, &m, MAX_MSG).await?;
        }
        Ok::<(), OutEnd>(())
    };
    let reader = async {
        loop {
            let a: Answer = read_frame(&mut recv, MAX_MSG).await?;
            // A receiver can lose Accessibility after accepting the session.
            // Drop this edge and use the refusal retry timer instead of
            // taking the pointer back on every subsequent mouse movement.
            if let Answer::Stopped {
                reason: StopReason::PermissionLost,
                message,
            } = &a
            {
                let result = OutEnd::Refused(Refuse::Failed, message.clone());
                let _ = inner.cmd.send(Cmd::Answer { peer, answer: a });
                return Err(result);
            }
            let _ = inner.cmd.send(Cmd::Answer { peer, answer: a });
        }
    };
    let r = tokio::select! {
        r = writer => r,
        r = reader => r,
    };
    let _ = inner.cmd.send(Cmd::Down { peer, session });
    r
}

enum Where {
    Local,
    /// On another computer. `side` is the edge of this desktop the pointer left
    /// through: it comes back through the same one, whatever the layout says by
    /// then.
    Remote {
        out: Outgoing,
        /// Position actually used by the mouse grab.
        pin: (i32, i32),
        /// Where the hand left the screen, for a release without a return point.
        departure: (i32, i32),
        /// A Mac can report a cursor warp with the first physical motion.
        pin_reports_left: u8,
        side: Side,
        /// A full-screen view (a switch hotkey or the API, home network or
        /// internet): it comes back with a hotkey, and the pointer goes back where
        /// it was.
        by_hotkey: bool,
    },
}

// A browser can consume a primary release during its own tear-off. On
// systems with a separate hardware state we can still observe that exact
// held -> released transition. Neither a timer nor a synthetic up counts.
struct WebRelease {
    next: Instant,
    observed_down: bool,
    saw_up: bool,
}

impl WebRelease {
    fn new(inner: &Inner) -> Option<Self> {
        // The website was just accepted. Use this first real sample too,
        // in case the button comes up before the first polling interval.
        let observed_down = inner.sys.source.hardware_left()?;
        Some(Self {
            next: Instant::now() + Duration::from_millis(12),
            observed_down,
            saw_up: false,
        })
    }

    fn released(&mut self, now: Instant, inner: &Inner) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + Duration::from_millis(12);
        match inner.sys.source.hardware_left() {
            Some(true) => {
                self.observed_down = true;
                self.saw_up = false;
            }
            Some(false) if self.observed_down => {
                if self.saw_up {
                    return true;
                }
                self.saw_up = true;
            }
            _ => self.saw_up = false,
        }
        false
    }
}

struct Brain {
    at: Where,
    pointer_only: bool,
    keyboard_peer: Option<EndpointId>,
    sessions: HashMap<EndpointId, Outgoing>,
    edges: Vec<(EndpointId, Edge)>,
    merger: Merger,
    /// Keys held on this keyboard (whatever the mode).
    local: Held,
    /// Keys sent down to the other computer (in its terms).
    sent: Held,
    /// Suppress repeats and the final S release after a Windows region shortcut.
    selecting_region: bool,
    buttons: u8,
    pass_up: Vec<Key>,
    last_held: Instant,
    cfg: InputConfig,
    /// The catcher is out at the edge; the pointer waits for it.
    catching: bool,
    /// The catcher already went out during this press of the left button.
    caught_hold: bool,
    /// Files were caught; their list is being made (drag number).
    drag_pending: Option<u64>,
    returned_site: Option<(EndpointId, crate::website::Pending)>,
    web_release: Option<WebRelease>,
    returned_files: Option<(EndpointId, Arc<DragToken>)>,
    /// The computers over the internet (no edge crossing; switch hotkeys).
    internet: HashSet<EndpointId>,
    /// Where this computer's pointer was last seen.
    last_pos: Option<(i32, i32)>,
    /// When "use the hotkey over the internet" was last said (at most every 10 s).
    edge_hint_at: Option<Instant>,
}

/// The task that owns this computer's mouse and keyboard.
async fn brain(
    inner: Weak<Inner>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    mut captured: mpsc::UnboundedReceiver<Captured>,
) {
    let mut b = Brain {
        at: Where::Local,
        pointer_only: false,
        keyboard_peer: None,
        sessions: HashMap::new(),
        edges: Vec::new(),
        merger: Merger::new(MOVE_PERIOD),
        local: Held::default(),
        sent: Held::default(),
        selecting_region: false,
        buttons: 0,
        pass_up: Vec::new(),
        last_held: Instant::now(),
        cfg: InputConfig::new(""),
        catching: false,
        caught_hold: false,
        drag_pending: None,
        returned_site: None,
        web_release: None,
        returned_files: None,
        internet: HashSet::new(),
        last_pos: None,
        edge_hint_at: None,
    };
    if let Some(i) = inner.upgrade() {
        b.config(&i);
    }
    loop {
        let deadline = match &b.at {
            Where::Remote { .. } => {
                let held = b.last_held + HELD_PERIOD;
                Some(b.merger.deadline().map_or(held, |d| d.min(held)))
            }
            Where::Local if b.keyboard_peer.is_some() => Some(b.last_held + HELD_PERIOD),
            Where::Local => None,
        };
        let deadline = match &b.web_release {
            Some(w) => Some(deadline.map_or(w.next, |d| d.min(w.next))),
            None => deadline,
        };
        let sleep = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            ev = captured.recv() => {
                let Some(ev) = ev else { return };
                let Some(i) = inner.upgrade() else { return };
                b.on_captured(&i, ev);
            }
            c = cmds.recv() => {
                let Some(c) = c else { return };
                let Some(i) = inner.upgrade() else { return };
                b.on_cmd(&i, c);
            }
            _ = sleep => {
                let Some(i) = inner.upgrade() else { return };
                b.tick(&i,Instant::now());
            }
        }
    }
}

impl Brain {
    fn end_keyboard(&mut self, inner: &Inner) {
        if let Some(peer) = self.keyboard_peer.take() {
            inner.sys.source.desk_keyboard(false);
            if let Some(out) = self.sessions.get(&peer) {
                out.send(Ctl::DeskHeld { keys: Vec::new() });
            }
            self.sent.clear();
        }
    }

    fn update_keyboard(&mut self, inner: &Inner) {
        let target = if matches!(self.at, Where::Local)
            && self.cfg.enabled
            && inner.sys.source.parked()
            && self.local.is_empty()
            && inner.status.borrow().mode == Mode::Ready
        {
            let last = *lock(&inner.activity.location);
            last.flatten().filter(|peer| {
                self.sessions.get(peer).is_some_and(Outgoing::desktop_v3)
                    && permitted_keyboard(inner, *peer)
            })
        } else {
            None
        };
        if self.keyboard_peer == target {
            return;
        }
        self.end_keyboard(inner);
        if let Some(peer) = target {
            self.keyboard_peer = Some(peer);
            self.last_held = Instant::now();
            inner.sys.source.desk_keyboard(true);
            notice(
                inner,
                format!(
                    "Keyboard follows the pointer on {}.",
                    inner.host.peer_name(&peer)
                ),
            );
        }
    }

    fn local_focus(&mut self, inner: &Inner) {
        self.end_keyboard(inner);
        let previous = inner.activity.physical_focus(None);
        if let Some(Some(peer)) = previous
            && let Some(out) = self.sessions.get(&peer)
            && out.desktop_v3()
            && !inner.host.over_internet(&peer)
            && lock(&inner.controlled).is_none()
        {
            out.send(Ctl::PointerHere);
        }
    }

    fn cancel_return(&mut self) {
        self.web_release = None;
        self.returned_site = None;
        if let Some((_, token)) = self.returned_files.take() {
            token.cancel_drag();
        }
    }
    fn config(&mut self, inner: &Inner) {
        self.cfg = inner.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
        let rules = self.cfg.edge;
        self.edges = self
            .cfg
            .layout
            .iter()
            .map(|(p, s)| (*p, Edge::new(*s, rules)))
            .collect();
    }

    /// Tells capture which hotkeys to keep from the app in front: the switch
    /// hotkeys of the computers with a session up (home network or internet).
    fn sync_swallow(&self, inner: &Inner) {
        let keys: Vec<Hotkey> = if self.cfg.enabled {
            self.cfg
                .switch_keys
                .iter()
                .filter(|(p, _)| self.sessions.contains_key(p))
                .map(|(_, h)| h.clone())
                .collect()
        } else {
            Vec::new()
        };
        inner.sys.source.set_swallow(keys);
    }

    /// What a switch hotkey going down means now: `Some(None)` = back to this
    /// computer, `Some(Some(peer))` = that computer. On the home network and
    /// over the internet alike (0.5.3); exact modifiers, so AltGr never counts.
    fn switch_target(&self, key: Key) -> Option<Option<EndpointId>> {
        if !self.cfg.enabled {
            return None;
        }
        let exact = |h: &Hotkey| {
            h.key == key
                && h.ctrl == self.local.has(Modifier::Ctrl)
                && h.shift == self.local.has(Modifier::Shift)
                && h.alt == self.local.has(Modifier::Alt)
                && h.meta == self.local.has(Modifier::Meta)
        };
        let remote = matches!(self.at, Where::Remote { .. });
        if remote && self.cfg.own_switch.as_ref().is_some_and(exact) {
            return Some(None);
        }
        let (peer, _) = self.cfg.switch_keys.iter().find(|(_, h)| exact(h))?;
        Some(Some(*peer))
    }

    /// A switch hotkey: onto that computer full screen, or back to this one.
    fn on_switch(&mut self, inner: &Arc<Inner>, target: Option<EndpointId>) {
        let now_on = match &self.at {
            Where::Remote { out, .. } => Some((out.peer, out.name.clone())),
            Where::Local => None,
        };
        // Back here: this computer's own hotkey, or the one of the computer in use.
        if let Some((peer, name)) = &now_on
            && (target.is_none() || target == Some(*peer))
        {
            let peer = *peer;
            self.mask_remote();
            self.back(inner, None, true);
            notice(
                inner,
                format!(
                    "{} took the mouse and keyboard back from {name}.",
                    self.cfg.name
                ),
            );
            take_clipboard_from(inner, peer);
            return;
        }
        let Some(target) = target else { return };
        if let Some((peer, _)) = now_on {
            // Straight from one computer to another.
            self.mask_remote();
            self.back(inner, None, true);
            take_clipboard_from(inner, peer);
        }
        if let Err(e) = self.open_view(inner, target, None, ViewBy::Hotkey) {
            notice(inner, e);
        }
    }

    /// The hotkey's modifiers went to the other computer (it was typed there):
    /// the mask key goes after them, so letting them go there doesn't switch its
    /// input language or open a menu.
    fn mask_remote(&mut self) {
        let Where::Remote { out, .. } = &self.at else {
            return;
        };
        if self.sent.keys().iter().any(|k| k.modifier().is_some()) {
            out.send(Ctl::Key {
                key: Key::MASK,
                down: true,
            });
            out.send(Ctl::Key {
                key: Key::MASK,
                down: false,
            });
        }
    }

    /// Moves this computer's mouse and keyboard onto `target`, shown full screen
    /// on monitor `monitor` here (`None`: the one under the pointer).
    fn open_view(
        &mut self,
        inner: &Arc<Inner>,
        target: EndpointId,
        monitor: Option<usize>,
        by: ViewBy,
    ) -> Result<(), String> {
        let Some(out) = self.sessions.get(&target).cloned() else {
            let name = inner.host.peer_name(&target);
            return Err(format!(
                "{name} isn't ready to be used from this PC yet (it's still being asked, or it said no)."
            ));
        };
        let screens = inner.sys.source.screens();
        let (index, mon, pin) = crate::layout::view_place(&screens, monitor, self.last_pos)?;
        let side = self
            .cfg
            .layout
            .iter()
            .find(|(p, _)| *p == target)
            .map(|(_, s)| *s)
            .unwrap_or(Side::Right);
        let view = View {
            peer: target,
            monitor: mon,
            monitor_index: index,
            remote_monitor: 0,
            remote_monitors: out.view.as_ref().map_or(0, |c| c.monitors),
            full: out.view.is_some(),
            by,
        };
        self.enter(inner, target, side, 0.5, pin, Some(view));
        if out.view.is_some() {
            out.send(Ctl::View { monitor: 0 });
        }
        info!(
            "{} is shown full screen on monitor {} here.",
            out.name,
            index + 1
        );
        Ok(())
    }

    /// The API's view request ([`Cmd::View`]).
    fn on_view_cmd(
        &mut self,
        inner: &Arc<Inner>,
        peer: Option<EndpointId>,
        monitor: Option<usize>,
    ) -> Result<(), String> {
        let viewing = match &self.at {
            Where::Remote { out, by_hotkey, .. } => Some((out.peer, *by_hotkey)),
            Where::Local => None,
        };
        let Some(peer) = peer else {
            if let Some((p, _)) = viewing {
                self.back(inner, None, true);
                take_clipboard_from(inner, p);
            }
            return Ok(());
        };
        if !self.cfg.enabled {
            return Err("Share keyboard and mouse is off on this PC.".into());
        }
        if !self.sessions.contains_key(&peer) {
            let name = inner.host.peer_name(&peer);
            return Err(format!(
                "{name} isn't ready to be used from this PC yet (it's still being asked, or it said no)."
            ));
        }
        let already = viewing == Some((peer, true))
            && inner
                .status
                .borrow()
                .view
                .as_ref()
                .is_some_and(|v| monitor.is_none_or(|m| v.monitor_index == m));
        if already {
            return Ok(());
        }
        if let Some((p, _)) = viewing {
            self.back(inner, None, true);
            take_clipboard_from(inner, p);
        }
        self.open_view(inner, peer, monitor, ViewBy::Api)
    }

    fn on_cmd(&mut self, inner: &Arc<Inner>, c: Cmd) {
        match c {
            Cmd::RefreshFocus => self.update_keyboard(inner),
            Cmd::Up(out) => {
                self.sessions.insert(out.peer, out);
                self.sync_swallow(inner);
                self.update_keyboard(inner);
            }
            Cmd::Down { peer, session } => {
                let gone = self
                    .sessions
                    .get(&peer)
                    .is_some_and(|o| session == 0 || o.session == session);
                if gone {
                    if self.keyboard_peer == Some(peer) {
                        self.end_keyboard(inner);
                        inner.sys.source.park(false);
                    }
                    if self.returned_site.as_ref().is_some_and(|v| v.0 == peer) {
                        self.returned_site = None;
                        self.web_release = None;
                    }
                    if self.returned_files.as_ref().is_some_and(|v| v.0 == peer)
                        && let Some((_, token)) = self.returned_files.take()
                    {
                        token.cancel_drag();
                    }
                    self.sessions.remove(&peer);
                    self.sync_swallow(inner);
                }
                if let Where::Remote { out, .. } = &self.at
                    && out.peer == peer
                    && (session == 0 || out.session == session)
                {
                    let name = out.name.clone();
                    self.back(inner, None, false);
                    notice(
                        inner,
                        format!(
                            "The link to {name} dropped, so the mouse and keyboard came back here."
                        ),
                    );
                }
            }
            Cmd::Answer { peer, answer } => self.on_answer(inner, peer, answer),
            Cmd::Places(set) => {
                self.internet = set;
                self.sync_swallow(inner);
                if self
                    .keyboard_peer
                    .is_some_and(|p| self.internet.contains(&p))
                {
                    self.end_keyboard(inner);
                    inner.sys.source.park(false);
                }
            }
            Cmd::Caught {
                peer,
                side,
                fraction,
                pin,
                caught,
            } => self.on_caught(inner, peer, side, fraction, pin, caught),
            Cmd::DragReady { peer, drag, ready } => {
                let current = self.drag_pending == Some(drag);
                match (&self.at, ready) {
                    (Where::Remote { out, .. }, Some((count, total_bytes)))
                        if current && out.peer == peer =>
                    {
                        out.send(Ctl::DragStart {
                            drag,
                            count,
                            total_bytes,
                        });
                        info!(
                            "input: a file drag went across ({count} items, {total_bytes} bytes)"
                        );
                    }
                    _ => {
                        lock(&inner.drags).remove(&drag);
                    }
                }
                if current {
                    self.drag_pending = None;
                }
            }
            Cmd::Release => {
                self.cancel_return();
                if inner.sys.source.parked() {
                    inner.sys.source.park(false);
                    self.local_focus(inner);
                }
                if matches!(self.at, Where::Remote { .. }) {
                    self.back(inner, None, true);
                }
            }
            Cmd::View {
                peer,
                monitor,
                reply,
            } => {
                let _ = reply.send(self.on_view_cmd(inner, peer, monitor));
            }
            Cmd::Config => {
                self.config(inner);
                self.sync_swallow(inner);
                if self.local.is_empty()
                    || !self.cfg.enabled
                    || self
                        .keyboard_peer
                        .is_some_and(|p| !permitted_keyboard(inner, p))
                {
                    self.update_keyboard(inner);
                }
                if !self.cfg.enabled {
                    self.cancel_return();
                    if matches!(self.at, Where::Remote { .. }) {
                        self.back(inner, None, true);
                    }
                    self.sessions.clear();
                    self.local.clear();
                } else if let Where::Remote { out, by_hotkey, .. } = &self.at
                    && !self.cfg.layout.iter().any(|(p, _)| *p == out.peer)
                    && !*by_hotkey
                {
                    self.back(inner, None, true);
                }
            }
        }
    }

    fn on_answer(&mut self, inner: &Arc<Inner>, peer: EndpointId, a: Answer) {
        if self.keyboard_peer == Some(peer)
            && let Answer::Stopped { message, .. } = &a
        {
            self.end_keyboard(inner);
            inner.sys.source.park(false);
            *lock(&inner.activity.location) = Some(None);
            notice(inner, message.clone());
            return;
        }
        if let Answer::DragEnded { drag, outcome } = &a {
            let known = lock(&inner.drags)
                .remove(drag)
                .is_some_and(|d| d.peer == peer);
            if known {
                let there = self
                    .sessions
                    .get(&peer)
                    .map(|o| o.name.clone())
                    .unwrap_or_else(|| inner.host.peer_name(&peer));
                if let Some(t) = drag::outcome_text(outcome, &there) {
                    notice(inner, t);
                }
            }
            return;
        }
        let Where::Remote { out, .. } = &self.at else {
            return;
        };
        if out.peer != peer {
            return;
        }
        let name = out.name.clone();
        match a {
            Answer::DeskKeyboard(approved) if out.desktop_v3() => {
                *lock(&inner.activity.keyboard_pair) =
                    (approved && keyboard_allowed(inner, peer)).then_some(peer);
            }
            Answer::PointerOnly(on) if out.desktop_v3() => {
                self.pointer_only = on;
                self.sent.clear();
                if on {
                    self.web_release = None;
                    self.drag_pending = None;
                    notice(
                        inner,
                        format!("Typing is protected on {name}. The mouse is still available."),
                    );
                } else {
                    notice(inner, format!("Keyboard and mouse are ready on {name}."));
                }
            }
            Answer::LocalMouse if out.desktop_v3() && !inner.host.over_internet(&peer) => {
                self.end_control(inner, None, false, true);
                self.update_keyboard(inner);
            }
            Answer::Returned { fraction } => {
                self.back(inner, Some(fraction), false);
                take_clipboard_from(inner, peer);
            }
            Answer::ReturnDrag { fraction, carry } => {
                let out = out.clone();
                let held = self.buttons == Button::Left.bit();
                self.back(inner, Some(fraction), false);
                if !held
                    || !out.desktop_v2()
                    || inner.host.over_internet(&peer)
                    || inner.host.check(&peer, Use::Control).is_err()
                    || inner.sys.sink.blocked_now().is_some()
                {
                    if let Carry::Files(drag) = carry {
                        out.send(Ctl::ReturnEnded { drag });
                    }
                    return;
                }
                match carry {
                    Carry::Website(url) => {
                        self.returned_site =
                            crate::website::Pending::new(&url, inner.sys.drag.as_ref())
                                .map(|site| (peer, site));
                        if self.returned_site.is_some() {
                            self.web_release = WebRelease::new(inner);
                        }
                    }
                    Carry::Files(drag) => {
                        let token = track_drag(inner, peer);
                        self.returned_files = Some((peer, token.clone()));
                        let (tx, mut rx) = mpsc::unbounded_channel();
                        tokio::spawn(start_drop(inner.clone(), peer, drag, token.clone(), tx));
                        let i = inner.clone();
                        tokio::spawn(async move {
                            while let Some((_, event)) = rx.recv().await {
                                match event {
                                    DropEvent::Pressed
                                        if token.cancelled() && !i.sys.drag.pointer_drop() =>
                                    {
                                        i.sys.sink.button(Button::Left, false)
                                    }
                                    DropEvent::Ended(outcome) => {
                                        out.send(Ctl::ReturnEnded { drag });
                                        if drag::outcome_needs_alert(&outcome)
                                            && let Some(message) =
                                                drag::outcome_text(&outcome, "this computer")
                                        {
                                            alert(&i, message);
                                        }
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        });
                    }
                }
            }
            Answer::Stopped { reason, message } => {
                self.back(inner, None, false);
                let text = if message.is_empty() {
                    match reason {
                        StopReason::Hotkey => format!("{name} took its mouse and keyboard back."),
                        _ => format!("{name} stopped the control."),
                    }
                } else {
                    message
                };
                if matches!(reason, StopReason::PermissionLost | StopReason::Locked) {
                    alert(inner, text);
                } else {
                    notice(inner, text);
                }
            }
            _ => {}
        }
    }

    fn on_captured(&mut self, inner: &Arc<Inner>, ev: Captured) {
        let now = Instant::now();
        if matches!(
            ev,
            Captured::Move { .. } | Captured::Button { down: true, .. } | Captured::Wheel { .. }
        ) && matches!(self.at, Where::Local)
            && !inner.sys.source.parked()
            && (self.keyboard_peer.is_some()
                || matches!(*lock(&inner.activity.location), Some(Some(_))))
        {
            self.local_focus(inner);
        }
        match ev {
            Captured::Lost(why) => {
                self.end_keyboard(inner);
                self.cancel_return();
                if matches!(self.at, Where::Remote { .. }) {
                    self.back(inner, None, true);
                }
                *lock(&inner.capture_on) = false;
                let msg = match why {
                    LostReason::PermissionRevoked => SourceError::NeedsPermission.to_string(),
                    LostReason::Failed => {
                        "Watching the mouse and keyboard stopped. Turn sharing off and on to try again."
                            .to_string()
                    }
                };
                warn!("{msg}");
                inner.status.send_modify(|s| s.problem = Some(msg));
                self.local.clear();
            }
            Captured::Desktop(desk) => self.on_desktop(inner, desk, now),
            Captured::Key { key, down } => self.on_key(inner, key, down, false),
            Captured::DeskKey { key, down } => {
                if matches!(self.at, Where::Local) {
                    self.on_key(inner, key, down, true)
                }
            }
            Captured::Move { pos, delta } => match &mut self.at {
                Where::Local => {
                    // A receiving desktop is never a second controller for the
                    // same crossing. Return motion belongs to Controlled only.
                    if lock(&inner.controlled).is_some() {
                        for (_, edge) in &mut self.edges {
                            edge.reset();
                        }
                        return;
                    }
                    self.last_pos = Some(pos);
                    if self.catching {
                        // The catcher is out: the pointer waits at the edge.
                        return;
                    }
                    let screens = inner.sys.source.screens();
                    let mut crossed = None;
                    for (peer, edge) in &mut self.edges {
                        if !self.sessions.contains_key(peer) {
                            continue;
                        }
                        if let Some(f) = edge.on_move(now, &screens, pos, delta) {
                            crossed = Some((*peer, edge.side, f));
                            break;
                        }
                    }
                    if let Some((peer, side, f)) = crossed {
                        if self.internet.contains(&peer) {
                            self.edge_over_internet(inner, peer, now);
                        } else {
                            self.try_cross(inner, peer, side, f, screens.clamp(pos.0, pos.1));
                        }
                    }
                }
                Where::Remote {
                    out,
                    pin,
                    departure,
                    pin_reports_left,
                    side,
                    ..
                } => {
                    // A clamped move queued before the grab can carry only the
                    // old edge point. It is not a jump from the new centre pin.
                    let (dx, dy) = delta.unwrap_or_else(|| {
                        let near = |p: (i32, i32)| pos.0.abs_diff(p.0).max(pos.1.abs_diff(p.1));
                        if near(*departure) < near(*pin) {
                            (0, 0)
                        } else {
                            (pos.0.saturating_sub(pin.0), pos.1.saturating_sub(pin.1))
                        }
                    });
                    if *pin_reports_left > 0 && (dx, dy) != (0, 0) {
                        *pin_reports_left -= 1;
                        if side.is_pin_move(*departure, *pin, (dx, dy)) {
                            return;
                        }
                    }
                    if let Some(st) = self.merger.add(dx, dy, now) {
                        out.send_move(st);
                    }
                }
            },
            Captured::Button { button, down } => {
                if button == Button::Left && !down {
                    self.web_release = None;
                    // Let go before the list was ready: nothing is dragged.
                    self.drag_pending = None;
                    self.caught_hold = false;
                    if let Some((peer, site)) = self.returned_site.take() {
                        open_site(inner, peer, site.url);
                    }
                    if let Some((peer, token)) = self.returned_files.take() {
                        if inner.sys.drag.pointer_drop() {
                            // The physical mouse belongs here. The last injected
                            // coordinate may be from an earlier visit.
                            commit_preview(inner, peer, &token, inner.sys.sink.live_cursor());
                        } else if !token.dragging() {
                            token.cancel_drag();
                        }
                    }
                }
                if let Where::Remote { out, .. } = &mut self.at {
                    let at = self.merger.flush(now).unwrap_or(self.merger.sent());
                    if down {
                        self.buttons |= button.bit();
                    } else if self.buttons & button.bit() == 0 {
                        return;
                    } else {
                        self.buttons &= !button.bit();
                        if button == Button::Left {
                            // Dropped: the copy on the other computer starts reading
                            // now, and a drag nobody reads for COPY_IDLE is forgotten.
                            let peer = out.peer;
                            for d in lock(&inner.drags).values_mut() {
                                if d.peer == peer {
                                    d.last = Instant::now();
                                    d.idle_limit = d.idle_limit.min(drag::COPY_IDLE);
                                }
                            }
                        }
                    }
                    out.send(Ctl::Button { button, down, at });
                }
            }
            Captured::Wheel { dx, dy } => {
                if let Where::Remote { out, .. } = &self.at {
                    out.send(Ctl::Wheel { dx, dy });
                }
            }
        }
    }

    /// The pointer was pushed against the edge towards a computer linked over the
    /// internet: it stays here (that computer is used full screen with its
    /// hotkey), and the owner is told how, at most every 10 seconds.
    fn edge_over_internet(&mut self, inner: &Arc<Inner>, peer: EndpointId, now: Instant) {
        if let Some((_, e)) = self.edges.iter_mut().find(|(p, _)| *p == peer) {
            e.cool_down(now);
        }
        let dragging = !inner.sys.source.moving_window()
            && inner.sys.drag.supported()
            && inner.sys.drag.left_down();
        if dragging {
            // Something is being dragged across: refused, and said on screen.
            if self.caught_hold {
                return;
            }
            self.caught_hold = true;
            let name = inner.host.peer_name(&peer);
            alert(
                inner,
                format!(
                    "Dragging files to {name} is off while it's linked over the internet. Copy them here and paste them on {name} instead."
                ),
            );
            return;
        }
        self.caught_hold = false;
        if self
            .edge_hint_at
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(10))
        {
            return;
        }
        self.edge_hint_at = Some(now);
        let name = inner.host.peer_name(&peer);
        let key = self
            .cfg
            .switch_keys
            .iter()
            .find(|(p, _)| *p == peer)
            .map(|(_, h)| h.text());
        notice(
            inner,
            match key {
                Some(k) => format!(
                    "{name} is linked over the internet, so the pointer doesn't cross the edge. Press {k} to use {name} full screen."
                ),
                None => format!(
                    "{name} is linked over the internet, so the pointer doesn't cross the edge."
                ),
            },
        );
    }

    /// Windows moved this computer's mouse and keyboard to another screen (an
    /// administrator prompt, the lock screen) or back to the desktop. The hooks
    /// see nothing on a secure screen, so everything they knew is stale: keys
    /// pressed before were let go over there, and the pointer moved freely.
    ///
    /// The owner's rule: when a prompt comes up here, the mouse and keyboard come
    /// back here so it can be answered at once. Coming back to the desktop, the
    /// capture is put back in line with "here" (nothing swallowed), every key is
    /// forgotten, and the edges wait a moment so the pointer resting on one
    /// doesn't cross by itself.
    fn on_desktop(&mut self, inner: &Arc<Inner>, desk: Desk, now: Instant) {
        if desk != Desk::Normal {
            self.end_keyboard(inner);
            inner.sys.source.park(false);
            *lock(&inner.activity.location) = None;
            self.cancel_return();
            lock(&inner.assist).take();
        }
        self.local.clear();
        if desk != Desk::Normal
            && let Where::Remote { out, .. } = &self.at
        {
            let name = out.name.clone();
            self.back(inner, None, true);
            let me = &self.cfg.name;
            notice(
                inner,
                match desk {
                    Desk::Locked => {
                        format!("{me} was locked, so its mouse and keyboard came back from {name}.")
                    }
                    _ => format!(
                        "An administrator prompt came up on {me}, so its mouse and keyboard came back from {name}. Answer it with {me}'s own mouse and keyboard."
                    ),
                },
            );
        }
        if desk == Desk::Normal {
            // The prompt here is gone: so is the notice about it.
            inner.status.send_if_modified(|s| {
                let about_prompt = s
                    .notice
                    .as_deref()
                    .is_some_and(|n| n.contains("administrator prompt"));
                if about_prompt {
                    s.notice = None;
                }
                about_prompt
            });
        }
        match &self.at {
            // The grab is released, whatever the hook thought.
            Where::Local => inner.sys.source.set_grab(None),
            // Still on the other computer (only possible coming back to the
            // desktop): pin the pointer again where the hook expects it.
            Where::Remote { pin, .. } => inner.sys.source.set_grab(Some(Grab {
                pin: *pin,
                pass_up: Vec::new(),
            })),
        }
        self.pass_up.clear();
        for (_, e) in &mut self.edges {
            e.cool_down(now);
        }
        debug!("input: the input desktop is now {desk:?}; capture resynced");
    }

    fn on_key(&mut self, inner: &Arc<Inner>, key: Key, down: bool, desk_key: bool) {
        let hotkey = down && self.cfg.hotkey.matches(key, &self.local);
        if hotkey {
            lock(&inner.assist).take();
        }
        let secure = down && is_secure_attention(key, &self.local);
        let switch = if down && !hotkey {
            self.switch_target(key)
        } else {
            None
        };
        if down {
            self.local.press(key);
        } else {
            self.local.release(key);
        }
        if let Some(target) = switch {
            self.on_switch(inner, target);
            return;
        }
        if key == Key::ESCAPE && down {
            // Esc before the list was ready: nothing is dragged.
            self.cancel_return();
            self.caught_hold = false;
            self.drag_pending = None;
        }
        match &self.at {
            Where::Local => {
                if hotkey {
                    stop_controlled(inner, StopReason::Hotkey);
                    if inner.sys.source.parked() {
                        inner.sys.source.park(false);
                        self.local_focus(inner);
                    }
                } else if desk_key
                    && !secure
                    && !key.is_local_only()
                    && let Some(peer) = self.keyboard_peer
                    && let Some(out) = self.sessions.get(&peer)
                    && inner.sys.source.parked()
                    && permitted_keyboard(inner, peer)
                {
                    let k = remap_between(key, self.cfg.os, out.os, self.cfg.swap_ctrl_cmd);
                    if down {
                        self.sent.press(k);
                    } else if !self.sent.release(k) {
                        return;
                    }
                    out.send(Ctl::DeskKey { key: k, down });
                } else if !down
                    && self.local.is_empty()
                    && self.keyboard_peer.is_none()
                    && inner.sys.source.parked()
                {
                    self.update_keyboard(inner);
                }
            }
            Where::Remote { out, .. } => {
                if hotkey {
                    let name = out.name.clone();
                    self.back(inner, None, true);
                    notice(
                        inner,
                        format!(
                            "{} took the mouse and keyboard back from {name}.",
                            self.cfg.name
                        ),
                    );
                    return;
                }
                if !down && let Some(i) = self.pass_up.iter().position(|k| *k == key) {
                    // Held from before the crossing: its release went to this computer.
                    self.pass_up.remove(i);
                    return;
                }
                if self.pointer_only || secure || key.is_local_only() {
                    // AltGr's made-up Ctrl stays here: the other computer makes
                    // its own from right Alt (see `crate::altgr`).
                    return;
                }
                // The Windows sender knows which physical key was Win before
                // swapping Ctrl and Command. Never infer that from the Mac's
                // independent preference, or Ctrl+Shift+S can steal Save As.
                if key == Key::S && self.cfg.os == Os::Windows && out.os == Os::Mac {
                    if self.selecting_region {
                        self.selecting_region = down;
                        return;
                    }
                    if down
                        && self.buttons == 0
                        && self.local.has(Modifier::Meta)
                        && !self.local.has(Modifier::Ctrl)
                        && !self.local.altgr()
                        && self.sent.has(Modifier::Shift)
                        && self.sent.has(Modifier::Ctrl) != self.sent.has(Modifier::Meta)
                        && !self.sent.has(Modifier::Alt)
                        && self.sent.keys().iter().all(|k| k.modifier().is_some())
                    {
                        // Only the missing modifier and 4 need to be tapped.
                        // Leave the two real modifiers down until their key-ups.
                        self.selecting_region = true;
                        let extra = if self.sent.has(Modifier::Ctrl) {
                            Key::LEFT_META
                        } else {
                            Key::LEFT_CTRL
                        };
                        for (key, down) in [
                            (extra, true),
                            (Key::FOUR, true),
                            (Key::FOUR, false),
                            (extra, false),
                        ] {
                            out.send(Ctl::Key { key, down });
                        }
                        return;
                    }
                }
                let k = remap_between(key, self.cfg.os, out.os, self.cfg.swap_ctrl_cmd);
                if down {
                    self.sent.press(k);
                } else if !self.sent.release(k) {
                    return;
                }
                out.send(Ctl::Key { key: k, down });
            }
        }
    }

    /// The pointer was pushed through an edge: cross, unless a window is being
    /// moved or resized (so Snap works at the edge). With the left button held,
    /// the catcher goes out first (files may be being dragged).
    fn try_cross(
        &mut self,
        inner: &Arc<Inner>,
        peer: EndpointId,
        side: Side,
        fraction: f32,
        pin: (i32, i32),
    ) {
        if self.returned_files.is_some() || self.returned_site.is_some() {
            self.cancel_return();
            self.enter(inner, peer, side, fraction, pin, None);
            return;
        }
        if inner.sys.source.moving_window() && !inner.sys.drag.tab_drag() {
            debug!("input: a window is being moved or resized; the edge stays shut");
            return;
        }
        let fd = inner.sys.drag.clone();
        // Only the left button alone carries a drag across.
        if fd.other_button_down() {
            return;
        }
        if fd.left_down() {
            if !fd.supported() {
                return;
            }
            if !self.caught_hold {
                self.caught_hold = true;
                self.catching = true;
                let cmd = inner.cmd.clone();
                let spool = drag_spool_dir(inner);
                tokio::task::spawn_blocking(move || {
                    let caught = fd.catch(pin, drag::CATCH_WAIT, &spool);
                    let _ = cmd.send(Cmd::Caught {
                        peer,
                        side,
                        fraction,
                        pin,
                        caught,
                    });
                });
            }
            return;
        } else {
            self.caught_hold = false;
        }
        self.enter(inner, peer, side, fraction, pin, None);
    }

    fn on_caught(
        &mut self,
        inner: &Arc<Inner>,
        peer: EndpointId,
        side: Side,
        fraction: f32,
        pin: (i32, i32),
        caught: Catch,
    ) {
        self.catching = false;
        if !matches!(self.at, Where::Local) || !self.cfg.enabled {
            return;
        }
        if !self.sessions.contains_key(&peer) {
            return;
        }
        if let Catch::Refused(why) = &caught {
            // Files were dragged but can't be carried: said on screen, and the
            // pointer (with the drag) stays here.
            alert(inner, why.clone());
            return;
        }
        // A text selection, splitter, window drag or resize must stay
        // native. Never start a second mouse gesture on the far desktop.
        if caught == Catch::Nothing
            || !self.caught_hold
            || inner.host.over_internet(&peer)
            || (inner.sys.source.moving_window() && !matches!(caught, Catch::Website(_)))
            || lock(&inner.controlled).is_some()
        {
            return;
        }
        if let Catch::Website(address) = &caught {
            let Some(url) = crate::website::checked(address) else {
                return;
            };
            if !self.sessions.get(&peer).is_some_and(Outgoing::desktop_v2) {
                alert(
                    inner,
                    "Update the other computer before dragging a website.",
                );
                return;
            }
            self.enter(inner, peer, side, fraction, pin, None);
            if let Where::Remote { out, .. } = &self.at {
                self.buttons |= Button::Left.bit();
                self.web_release = WebRelease::new(inner);
                out.send(Ctl::Website { url });
            }
            return;
        }
        self.enter(inner, peer, side, fraction, pin, None);
        let Some(paths) = caught.files() else {
            return;
        };
        if !matches!(self.at, Where::Remote { .. }) {
            return;
        }
        // The left button stays held, on the other computer now.
        self.buttons |= Button::Left.bit();
        let id = random_u64();
        self.drag_pending = Some(id);
        let inner2 = inner.clone();
        tokio::spawn(async move {
            let ready = offer_drag(inner2.clone(), peer, id, paths).await;
            let _ = inner2.cmd.send(Cmd::DragReady {
                peer,
                drag: id,
                ready,
            });
        });
    }

    fn enter(
        &mut self,
        inner: &Arc<Inner>,
        peer: EndpointId,
        side: Side,
        fraction: f32,
        pin: (i32, i32),
        view: Option<View>,
    ) {
        let Some(out) = self.sessions.get(&peer).cloned() else {
            return;
        };
        if lock(&inner.controlled).is_some() {
            return;
        }
        self.end_keyboard(inner);
        self.pass_up = self.local.keys();
        // Keep the original crossing for return mapping, but hold the
        // actual cursor away from hot corners, resize grips and clipped deltas.
        let hold = if view.is_some() {
            pin
        } else {
            inner
                .sys
                .source
                .screens()
                .nearest(pin.0, pin.1)
                .map(|m| {
                    if self.cfg.os == Os::Mac {
                        side.aligned_pin(pin, m.rect)
                    } else {
                        m.rect.center()
                    }
                })
                .unwrap_or(pin)
        };
        inner.sys.source.park(false);
        inner.sys.source.set_grab(Some(Grab {
            pin: hold,
            pass_up: self.pass_up.clone(),
        }));
        let at = self.merger.restart();
        self.sent.clear();
        self.selecting_region = false;
        self.buttons = 0;
        self.last_held = Instant::now();
        self.pointer_only = false;
        let direct = view.is_none() && !inner.host.over_internet(&peer);
        *lock(&inner.activity.keyboard_pair) = None;
        if direct && out.desktop_v3() {
            *lock(&inner.activity.last_pair) = Some(peer);
            out.send(Ctl::EnterDesk {
                side: side.opposite(),
                fraction,
                at,
                shared_keyboard: keyboard_allowed(inner, peer),
            });
        } else {
            out.send(Ctl::Enter {
                side: side.opposite(),
                fraction,
                at,
            });
            if direct && out.desktop_v2() {
                out.send(Ctl::DesktopV2);
            }
        }
        inner.activity.crossings.fetch_add(1, Ordering::Relaxed);
        info!("The mouse and keyboard moved to {}.", out.name);
        let by_hotkey = view.is_some();
        inner.status.send_modify(|s| {
            s.mode = Mode::Controlling(peer);
            s.notice = None;
            s.view = view;
        });
        self.at = Where::Remote {
            out,
            pin: hold,
            departure: pin,
            pin_reports_left: if !by_hotkey && self.cfg.os == Os::Mac {
                12
            } else {
                0
            },
            side,
            by_hotkey,
        };
    }

    /// Back to this computer: through the edge at `fraction` (the pointer was
    /// pushed back), or by the hotkey, the window or a dropped link.
    fn back(&mut self, inner: &Arc<Inner>, fraction: Option<f32>, tell: bool) {
        self.end_control(inner, fraction, tell, false);
    }

    fn end_control(&mut self, inner: &Arc<Inner>, fraction: Option<f32>, tell: bool, parked: bool) {
        let Where::Remote {
            out,
            departure: pin,
            side,
            by_hotkey,
            ..
        } = std::mem::replace(&mut self.at, Where::Local)
        else {
            return;
        };
        if tell {
            out.send(Ctl::Leave);
        }
        let screens = inner.sys.source.screens();
        let landing = if by_hotkey && fraction.is_none() {
            // Back where it was when the hotkey took it over.
            pin
        } else {
            let (f, inset) = match fraction {
                Some(f) => (f, self.cfg.edge.inset),
                None => (screens.fraction(pin.0, pin.1, side), BACK_INSET),
            };
            // Back on the edge it left through, at the same place along it.
            screens.entry_point(side, f, inset)
        };
        if parked {
            inner.sys.source.set_grab(None);
            inner.sys.source.park(true);
        } else {
            inner.sys.source.finish_grab(landing);
        }
        self.web_release = None;
        self.caught_hold = false;
        if let Some((_, e)) = self.edges.iter_mut().find(|(p, _)| *p == out.peer) {
            e.cool_down(Instant::now());
        }
        if self.buttons & Button::Left.bit() != 0 {
            // Back across the edge with the button still down: the drag was not
            // dropped there, so what it offered is no longer readable by that computer.
            lock(&inner.drags).retain(|_, d| d.peer != out.peer);
        }
        self.sent.clear();
        self.selecting_region = false;
        self.buttons = 0;
        self.pass_up.clear();
        self.drag_pending = None;
        // Full-screen views return to the explicitly selected mouse owner.
        // Only a physical edge traversal identifies a new idle desktop.
        if !by_hotkey {
            inner.activity.physical_focus(parked.then_some(out.peer));
        }
        inner.activity.crossings.fetch_add(1, Ordering::Relaxed);
        info!("The mouse and keyboard are back on {}.", self.cfg.name);
        inner.status.send_modify(|s| {
            if let Mode::Controlling(_) = s.mode {
                s.mode = if self.cfg.enabled {
                    Mode::Ready
                } else {
                    Mode::Off
                };
            }
            s.view = None;
        });
    }

    fn tick(&mut self, inner: &Arc<Inner>, now: Instant) {
        if let Some(peer) = self.keyboard_peer
            && now >= self.last_held + HELD_PERIOD
        {
            if inner.sys.source.parked()
                && permitted_keyboard(inner, peer)
                && let Some(out) = self.sessions.get(&peer)
            {
                self.last_held = now;
                if !self.sent.is_empty() {
                    out.send(Ctl::DeskHeld {
                        keys: self.sent.keys(),
                    });
                }
            } else {
                self.end_keyboard(inner);
                inner.sys.source.park(false);
            }
        }
        if self
            .web_release
            .as_mut()
            .is_some_and(|w| w.released(now, inner))
        {
            if inner.sys.sink.blocked_now().is_some() || inner.sys.sink.desk() != Desk::Normal {
                self.cancel_return();
                self.back(inner, None, true);
                return;
            }
            // Same ordered button path as a real mouse-up. The first release
            // consumes the offer and a later delayed hook event is harmless.
            self.on_captured(
                inner,
                Captured::Button {
                    button: Button::Left,
                    down: false,
                },
            );
        }
        let Where::Remote { out, .. } = &mut self.at else {
            return;
        };
        if let Some(st) = self.merger.due(now) {
            out.send_move(st);
        }
        if now >= self.last_held + HELD_PERIOD {
            self.last_held = now;
            out.send(Ctl::Held {
                keys: self.sent.keys(),
                buttons: self.buttons,
                at: self.merger.sent(),
            });
        }
    }
}

// ---------------------------------------------------------------- controlled side

async fn incoming(
    inner: Arc<Inner>,
    peer: EndpointId,
    send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let _ = send.set_priority(StreamKind::Input.priority());
    let open = read_open(&mut recv).await?;
    serve_open(inner, peer, open, send, recv).await
}

/// Reads an input stream's first frame, its [`Open`] (within the usual time limit).
/// Evani.Link's module router reads it to know which module the stream is for
/// (keyboard and mouse, the clipboard, or a drag's files), then hands it to
/// [`InputService::serve_open`].
pub async fn read_open(recv: &mut RecvStream) -> anyhow::Result<Open> {
    Ok(
        tokio::time::timeout(ANSWER_TIMEOUT, read_frame(recv, MAX_MSG))
            .await
            .map_err(|_| anyhow::anyhow!("no opening message"))??,
    )
}

impl InputService {
    /// Serves an input stream whose opening was already read ([`read_open`]); the
    /// same as [`InputService::handle`] from there on, as a task's work.
    pub fn serve_open(
        &self,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send + 'static {
        let _ = send.set_priority(StreamKind::Input.priority());
        serve_open(self.inner.clone(), peer, open, send, recv)
    }
}

async fn serve_open(
    inner: Arc<Inner>,
    peer: EndpointId,
    open: Open,
    send: SendStream,
    recv: RecvStream,
) -> anyhow::Result<()> {
    match open {
        Open::Control(hello) => controlled(inner, peer, hello, send, recv).await,
        Open::Assist => assist::receive(&inner, peer, send, recv).await,
        Open::Pointer => assist::pointer_reply(&inner, peer, send).await,
        Open::Offer(offer) => {
            // Offers are kept only from computers that pass the trust check for
            // reading (paired, allowed, Premium): the same rule both ways.
            if keeps_offers_from(&inner, &peer) {
                let name = inner.host.peer_name(&peer);
                debug!("{name} copied {}.", clip::describe_for_log(&offer.kind));
                if inner.book.offered(peer, offer) {
                    inner.offers_tx.send_modify(|n| *n += 1);
                    take_on_arrival(&inner, peer);
                }
            }
            Ok(())
        }
        Open::Note(note) => {
            if keeps_offers_from(&inner, &peer) {
                inner
                    .book
                    .noted(peer, note.clock, note.copying, Instant::now());
            }
            Ok(())
        }
        Open::Fetch { offer } => serve_fetch(&inner, peer, offer, send).await,
        Open::DragList { drag } => serve_drag(&inner, peer, drag, None, send).await,
        Open::DragFile {
            drag,
            index,
            offset,
        } => serve_drag(&inner, peer, drag, Some((index, offset)), send).await,
        // Copied files, read on demand while they are pasted there (0.6.5).
        Open::ClipList { offer } => serve_clip(&inner, peer, offer, None, send).await,
        Open::ClipFile {
            offer,
            index,
            offset,
        } => serve_clip(&inner, peer, offer, Some((index, offset)), send).await,
        Open::Layout(theirs) => serve_layout(&inner, peer, theirs, send).await,
        Open::ViewCaps => serve_view_caps(&inner, send).await,
    }
}

/// Says this computer understands [`Ctl::View`], and how many monitors it has.
async fn serve_view_caps(inner: &Arc<Inner>, mut send: SendStream) -> anyhow::Result<()> {
    let caps = ViewCaps {
        version: VIEW_VERSION,
        monitors: inner.sys.sink.screens().monitors.len() as u32,
    };
    write_frame(&mut send, &caps, MAX_MSG).await?;
    let _ = send.finish();
    Ok(())
}

/// Serves a drag from this computer: its list, or one file from an offset. Only
/// to the computer it was dragged onto, only while it is paired and allowed, and
/// only the files that were dragged (by their number in the list).
async fn serve_drag(
    inner: &Arc<Inner>,
    peer: EndpointId,
    drag: u64,
    file: Option<(u32, u64)>,
    send: SendStream,
) -> anyhow::Result<()> {
    let _ = send.set_priority(StreamKind::Input.priority());
    let found = {
        let mut d = lock(&inner.drags);
        d.retain(|_, s| s.live());
        d.get_mut(&drag).filter(|s| s.peer == peer).map(|s| {
            s.last = Instant::now();
            (s.list.clone(), s.local.clone())
        })
    };
    let refused = |reason, message: &str| DragReply::Refused {
        reason,
        message: message.to_string(),
    };
    let r = if let Err((reason, message)) = inner.host.check(&peer, Use::Files) {
        Err(refused(reason, &message))
    } else {
        found.ok_or_else(|| refused(Refuse::Gone, "That drag is over. Drag the files again."))
    };
    reply_list_or_file(send, r, file, Pull::Drag(drag)).await
}

/// Serves the files of this computer's copy `offer` while they are pasted on
/// `peer`: their list, or one file from an offset. Only to a computer that may
/// read what is copied here (paired, allowed, Premium), only while what is copied
/// is shared, and only the files of that copy (by their number in its list).
async fn serve_clip(
    inner: &Arc<Inner>,
    peer: EndpointId,
    offer: u64,
    file: Option<(u32, u64)>,
    send: SendStream,
) -> anyhow::Result<()> {
    let _ = send.set_priority(StreamKind::Input.priority());
    let (sharing, me) = {
        let cfg = inner.cfg.read().unwrap_or_else(|p| p.into_inner());
        (cfg.clipboard, cfg.name.clone())
    };
    let refused = |reason, message: String| DragReply::Refused { reason, message };
    let r = if let Err((reason, message)) = inner.host.check(&peer, Use::Clipboard) {
        Err(refused(reason, message))
    } else if !sharing {
        Err(refused(
            Refuse::ClipboardOff,
            format!(
                "Share what I copy is off on {me}. Turn it on there in Evani.Link's Keyboard & mouse tab."
            ),
        ))
    } else {
        copied_files(inner, offer, &me)
            .await
            .map_err(|(reason, message)| refused(reason, message))
    };
    reply_list_or_file(send, r, file, Pull::Clip(offer)).await
}

/// The list of this computer's copy `offer` (built on the first ask) and the
/// local file of each item.
async fn copied_files(
    inner: &Arc<Inner>,
    offer: u64,
    me: &str,
) -> Result<FileList, (Refuse, String)> {
    let _one = inner.clip_build.lock().await;
    let current = inner.book.own();
    {
        let now = current.as_ref().map(|(o, _)| o.id);
        let mut served = lock(&inner.clip_served);
        served.retain(|id, s| Some(*id) == now || s.last.elapsed() < drag::COPY_IDLE);
        if let Some(s) = served.get_mut(&offer) {
            s.last = Instant::now();
            return Ok((s.list.clone(), s.local.clone()));
        }
    }
    let gone = |m: String| (Refuse::Gone, m);
    let paths = match current {
        None => return Err(gone(format!("Nothing has been copied on {me} yet."))),
        Some((o, _)) if o.id != offer => {
            return Err(gone(format!(
                "Something newer was copied on {me}. Copy the files there again."
            )));
        }
        Some((_, ClipContent::Files(paths))) => paths,
        Some(_) => return Err(gone(format!("What was copied on {me} isn't files."))),
    };
    let (list, local) = tokio::task::spawn_blocking(move || drag::build_list(offer, &paths))
        .await
        .map_err(|e| (Refuse::Failed, e.to_string()))?
        .map_err(|m| (Refuse::Failed, m))?;
    let (list, local) = (Arc::new(list), Arc::new(local));
    lock(&inner.clip_served).insert(
        offer,
        ClipServed {
            list: list.clone(),
            local: local.clone(),
            last: Instant::now(),
        },
    );
    Ok((list, local))
}

/// Answers one ask for dragged or copied files: the refusal, the list, or one
/// file's bytes.
async fn reply_list_or_file(
    mut send: SendStream,
    found: Result<FileList, DragReply>,
    file: Option<(u32, u64)>,
    what: Pull,
) -> anyhow::Result<()> {
    let r = match (found, file) {
        (Err(e), _) => Err(e),
        (Ok((list, _)), None) => {
            write_frame(&mut send, &DragReply::List((*list).clone()), MAX_DRAG_LIST).await?;
            Ok(())
        }
        (Ok((list, local)), Some((index, offset))) => {
            match (list.items.get(index as usize), local.get(index as usize)) {
                (Some(item), Some(Some(path))) if offset <= item.bytes => {
                    send_file(&mut send, path, item.bytes, offset, what).await
                }
                _ => Err(DragReply::Refused {
                    reason: Refuse::Failed,
                    message: match what {
                        Pull::Drag(_) => "That file isn't part of the drag.",
                        Pull::Clip(_) => "That file isn't part of what was copied.",
                    }
                    .into(),
                }),
            }
        }
    };
    if let Err(reply) = r {
        write_frame(&mut send, &reply, MAX_MSG).await?;
    }
    send.finish()?;
    let _ = tokio::time::timeout(Duration::from_secs(30), send.stopped()).await;
    Ok(())
}

/// One dragged or copied file from `offset` to its end, exactly as many bytes as
/// the list says it holds. A file that changed size since then is refused.
async fn send_file(
    send: &mut SendStream,
    path: &std::path::Path,
    bytes: u64,
    offset: u64,
    what: Pull,
) -> Result<(), DragReply> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let failed = |m: &str| DragReply::Refused {
        reason: Refuse::Failed,
        message: m.to_string(),
    };
    let changed = match what {
        Pull::Drag(_) => "A dragged file changed or was moved since it was dragged. Drag it again.",
        Pull::Clip(_) => "A copied file changed or was moved since it was copied. Copy it again.",
    };
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|_| failed(changed))?;
    let len = f.metadata().await.map_err(|_| failed(changed))?.len();
    if len != bytes {
        return Err(failed(changed));
    }
    f.seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(|_| failed(changed))?;
    let mut left = bytes - offset;
    if write_frame(send, &DragReply::File { len: left }, MAX_MSG)
        .await
        .is_err()
    {
        return Ok(());
    }
    let mut buf = vec![0u8; 64 * 1024];
    while left > 0 {
        let want = (left as usize).min(buf.len());
        let n = match f.read(&mut buf[..want]).await {
            Ok(0) | Err(_) => {
                // Shorter than it was: break the stream, so the other side fails
                // the copy instead of keeping a short file.
                let _ = send.reset(1u32.into());
                return Ok(());
            }
            Ok(n) => n,
        };
        if send.write_all(&buf[..n]).await.is_err() {
            // The reader stopped (cancelled or done with it).
            return Ok(());
        }
        left -= n as u64;
    }
    Ok(())
}

/// Reads one dragged or copied file from the computer it comes from into `pipe`.
async fn pull_file(
    inner: Weak<Inner>,
    peer: EndpointId,
    what: Pull,
    index: u32,
    offset: u64,
    pipe: Arc<Pipe>,
) {
    let weak = inner;
    let r = async {
        let inner = weak.upgrade().ok_or("Evani.Link is stopping.")?;
        // Only drags are kept to the home network: a paste is asked for, file by
        // file, on the computer the files go to.
        if matches!(what, Pull::Drag(_)) && inner.host.over_internet(&peer) {
            return Err(NO_INTERNET_DRAG.to_string());
        }
        let open = match what {
            Pull::Drag(drag) => Open::DragFile {
                drag,
                index,
                offset,
            },
            Pull::Clip(offer) => Open::ClipFile {
                offer,
                index,
                offset,
            },
        };
        let name = inner.host.peer_name(&peer);
        let gone = || format!("the link to {name} stopped.");
        let conn = inner.host.connection(&peer).ok_or_else(gone)?;
        let (mut send, mut recv) = tokio::time::timeout(drag::READ_IDLE, conn.open_bi())
            .await
            .map_err(|_| gone())?
            .map_err(|_| gone())?;
        let _ = send.set_priority(StreamKind::Input.priority());
        send.write_all(&[StreamKind::Input as u8])
            .await
            .map_err(|_| gone())?;
        write_frame(&mut send, &open, MAX_MSG)
            .await
            .map_err(|_| gone())?;
        let _ = send.finish();
        let reply: DragReply =
            tokio::time::timeout(drag::READ_IDLE, read_frame(&mut recv, MAX_MSG))
                .await
                .map_err(|_| format!("{name} didn't answer in time."))?
                .map_err(|_| gone())?;
        match reply {
            DragReply::File { len } if len == pipe.expected() => {}
            DragReply::File { .. } => {
                return Err(match what {
                    Pull::Drag(_) => "a dragged file changed size since it was dragged.",
                    Pull::Clip(_) => "a copied file changed size since it was copied.",
                }
                .to_string());
            }
            DragReply::Refused { message, .. } => return Err(message),
            DragReply::List(_) => return Err("the other computer answered wrongly.".into()),
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if pipe.is_cancelled() {
                let _ = recv.stop(0u32.into());
                return Ok(());
            }
            match tokio::time::timeout(drag::READ_IDLE, recv.read(&mut buf)).await {
                Err(_) => return Err(format!("{name} stopped sending.")),
                Ok(Err(_)) => return Err(gone()),
                Ok(Ok(None)) => return Ok(()),
                Ok(Ok(Some(n))) => {
                    if pipe.push(&buf[..n]).await.is_err() {
                        let _ = recv.stop(0u32.into());
                        return Ok(());
                    }
                }
            }
        }
    }
    .await;
    // A paste that fails is said on screen (the pasting program only stops
    // quietly), unless it was called off: by the program itself, or by the link
    // going, which says so itself ([`link_lost`]).
    if let (Pull::Clip(offer), Err(why)) = (what, &r)
        && !pipe.is_cancelled()
        && let Some(inner) = weak.upgrade()
    {
        paste_failed(&inner, peer, offer, why);
    }
    pipe.finish(r);
}

/// One on-screen notice for a paste of `peer`'s copied files that failed, however
/// many of its files were being read.
fn paste_failed(inner: &Arc<Inner>, peer: EndpointId, offer: u64, why: &str) {
    {
        let mut last = lock(&inner.pull_alert);
        if last.is_some_and(|(o, at)| o == offer && at.elapsed() < Duration::from_secs(5)) {
            return;
        }
        *last = Some((offer, Instant::now()));
    }
    let name = inner.host.peer_name(&peer);
    alert(
        inner,
        format!("The files copied on {name} couldn't be pasted here: {why}"),
    );
}

/// Why a file drag is refused on this computer while the link runs over the internet.
const NO_INTERNET_DRAG: &str = "dragging files is off while the computers are linked over the internet. Copy them and paste them on the other computer instead.";

/// Asks the computer the files come from for their list: of a drag, or of what
/// it copied.
async fn fetch_list(inner: &Arc<Inner>, peer: EndpointId, what: Pull) -> Result<DragList, String> {
    let (open, id) = match what {
        Pull::Drag(drag) => {
            if inner.host.over_internet(&peer) {
                return Err(NO_INTERNET_DRAG.into());
            }
            (Open::DragList { drag }, drag)
        }
        Pull::Clip(offer) => (Open::ClipList { offer }, offer),
    };
    let name = inner.host.peer_name(&peer);
    let gone = || format!("the link to {name} stopped.");
    let conn = inner.host.connection(&peer).ok_or_else(gone)?;
    let (mut send, mut recv) = conn.open_bi().await.map_err(|_| gone())?;
    let _ = send.set_priority(StreamKind::Input.priority());
    send.write_all(&[StreamKind::Input as u8])
        .await
        .map_err(|_| gone())?;
    write_frame(&mut send, &open, MAX_MSG)
        .await
        .map_err(|_| gone())?;
    let _ = send.finish();
    let reply: DragReply = tokio::time::timeout(
        Duration::from_secs(15),
        read_frame(&mut recv, MAX_DRAG_LIST),
    )
    .await
    .map_err(|_| format!("{name} didn't send the list of files in time."))?
    .map_err(|_| gone())?;
    match reply {
        DragReply::List(mut l) if l.drag == id => {
            // Names this computer can't hold are made usable, not refused.
            drag::clean_list(&mut l);
            drag::check_list(&l)?;
            Ok(l)
        }
        DragReply::Refused { message, .. } => Err(message),
        _ => Err("the other computer answered wrongly.".into()),
    }
}

/// How the system reads one file of a checked list from `peer`, on demand: a
/// [`Pipe`] that fills in the background. `token` gives the token that ends the
/// read (asked each time a file is opened) and what to call when it is over.
fn opener(
    inner: &Arc<Inner>,
    peer: EndpointId,
    what: Pull,
    list: &DragList,
    token: impl Fn(&Arc<Inner>) -> (Arc<DragToken>, Option<Arc<Pulls>>) + Send + Sync + 'static,
) -> OpenFile {
    let sizes: Vec<Option<u64>> = list
        .items
        .iter()
        .map(|i| (!i.folder).then_some(i.bytes))
        .collect();
    let rt = tokio::runtime::Handle::current();
    let weak = Arc::downgrade(inner);
    Arc::new(move |index: u32, offset: u64| {
        let size = sizes.get(index as usize).copied().flatten();
        let Some(size) = size.filter(|s| offset <= *s) else {
            let p = Pipe::new(0, 1);
            p.finish(Err(match what {
                Pull::Drag(_) => "that isn't one of the dragged files.",
                Pull::Clip(_) => "that isn't one of the copied files.",
            }
            .into()));
            return p;
        };
        let pipe = Pipe::new(size - offset, drag::READ_AHEAD);
        let Some(inner) = weak.upgrade() else {
            pipe.finish(Err("Evani.Link is stopping.".into()));
            return pipe;
        };
        let (tok, pulls) = token(&inner);
        tok.adopt(&pipe);
        if size == offset {
            pipe.finish(Ok(()));
        } else {
            if let Some(p) = &pulls {
                p.active.fetch_add(1, Ordering::SeqCst);
            }
            let (weak, pipe2) = (weak.clone(), pipe.clone());
            rt.spawn(async move {
                pull_file(weak, peer, what, index, offset, pipe2).await;
                if let Some(p) = &pulls {
                    p.active.fetch_sub(1, Ordering::SeqCst);
                }
            });
        }
        pipe
    })
}

/// The token for reads of `peer`'s promised files (made when there is none: the
/// last one went with a dropped link).
fn pulls_of(inner: &Inner, peer: EndpointId) -> Arc<Pulls> {
    lock(&inner.pulls)
        .entry(peer)
        .or_insert_with(|| {
            Arc::new(Pulls {
                token: DragToken::new(),
                active: AtomicUsize::new(0),
            })
        })
        .clone()
}

fn commit_preview(inner: &Inner, peer: EndpointId, token: &DragToken, pos: Option<(i32, i32)>) {
    if inner.host.over_internet(&peer)
        || inner.host.check(&peer, Use::Control).is_err()
        || inner.sys.sink.blocked_now().is_some()
        || inner.sys.sink.desk() != Desk::Normal
        || !inner.cfg.read().unwrap_or_else(|p| p.into_inner()).enabled
        || !pos.is_some_and(|point| token.release_identified_file(point))
    {
        token.cancel_drag();
    }
}

fn track_drag(inner: &Inner, peer: EndpointId) -> Arc<DragToken> {
    let token = DragToken::new();
    {
        // Known per computer, so a link that drops ends the copy at once.
        let mut all = lock(&inner.drag_tokens);
        all.retain(|(_, t)| t.strong_count() > 0);
        all.push((peer, Arc::downgrade(&token)));
    }

    token
}

async fn offer_drag(
    inner2: Arc<Inner>,
    peer: EndpointId,
    id: u64,
    paths: Vec<PathBuf>,
) -> Option<(u32, u64)> {
    let fd = inner2.sys.drag.clone();
    let made = tokio::task::spawn_blocking(move || {
        let (mut list, local) = drag::build_list(id, &paths)?;
        list.icon_png = paths
            .first()
            .and_then(|p| fd.icon(p))
            .and_then(|(w, h, rgba)| crate::platform::encode_png(w, h, &rgba).ok())
            .filter(|png| png.len() <= 256 * 1024);
        Ok::<_, String>((list, local))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match made {
        Ok((list, local)) => {
            let r = (list.items.len() as u32, list.total_bytes);
            let mut d = lock(&inner2.drags);
            d.retain(|_, s| s.live());
            d.insert(
                id,
                Served {
                    peer,
                    list: Arc::new(list),
                    local: Arc::new(local),
                    last: Instant::now(),
                    idle_limit: drag::SERVE_IDLE,
                },
            );
            Some(r)
        }
        Err(m) => {
            // The person is mid-drag: say it on screen.
            alert(&inner2, m);
            None
        }
    }
}

fn open_site(inner: &Arc<Inner>, peer: EndpointId, url: String) {
    if inner.host.over_internet(&peer)
        || inner.host.check(&peer, Use::Control).is_err()
        || inner.sys.sink.blocked_now().is_some()
    {
        return;
    }
    let Some(url) = crate::website::checked(&url) else {
        return;
    };
    let inner = inner.clone();
    tokio::task::spawn_blocking(move || {
        if inner.sys.drag.open_website(&url) {
            inner.activity.websites.fetch_add(1, Ordering::Relaxed);
        } else {
            alert(&inner, "The web address couldn't be opened here.");
        }
    });
}

/// Starts drag `drag` on this computer: gets its list, then hands it to the system
/// with a way to read each file on demand. Events go to `events`.
async fn start_drop(
    inner: Arc<Inner>,
    peer: EndpointId,
    drag: u64,
    token: Arc<DragToken>,
    events: mpsc::UnboundedSender<(u64, DropEvent)>,
) {
    let ev = events.clone();
    let end = move |o: DragOutcome| {
        let _ = ev.send((drag, DropEvent::Ended(o)));
    };
    let list = match fetch_list(&inner, peer, Pull::Drag(drag)).await {
        Ok(l) => l,
        Err(m) => return end(DragOutcome::Failed(m)),
    };
    if token.cancelled() {
        return end(DragOutcome::Cancelled);
    }
    let tok = token.clone();
    let open = opener(&inner, peer, Pull::Drag(drag), &list, move |_| {
        (tok.clone(), None)
    });
    let weak = Arc::downgrade(&inner);
    let preview_token = token.clone();
    let thumbnail = inner.sys.drag.pointer_drop();
    let start = DropStart {
        list,
        token,
        open,
        events: Arc::new(move |e| {
            if let Some(i) = weak.upgrade() {
                match &e {
                    DropEvent::Pressed if thumbnail || preview_token.preview_visible() => {
                        i.activity.previews.fetch_add(1, Ordering::Relaxed);
                    }
                    DropEvent::Ended(
                        DragOutcome::Copied { .. } | DragOutcome::Downloads { .. },
                    ) => {
                        i.activity.completed.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            let Err(mpsc::error::SendError((_, DropEvent::Ended(outcome)))) =
                events.send((drag, e))
            else {
                return;
            };
            // The control this drag came with is over (its link dropped while the
            // files were being copied): how the copy ended is still said here.
            if drag::outcome_needs_alert(&outcome)
                && let Some(inner) = weak.upgrade()
            {
                let me = inner
                    .cfg
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .name
                    .clone();
                if let Some(t) = drag::outcome_text(&outcome, &me) {
                    alert(&inner, t);
                }
            }
        }),
        downloads: inner.host.downloads_dir(),
    };
    let fd = inner.sys.drag.clone();
    let r = tokio::task::spawn_blocking(move || fd.start(start))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    if let Err(m) = r {
        end(DragOutcome::Failed(m));
    }
}

/// A folder of its own for one drag's files that a program hands out one by one
/// (see [`crate::drag::FileDrag::catch`]). Folders of drags long over are removed.
fn drag_spool_dir(inner: &Inner) -> PathBuf {
    let base = inner.host.staging_dir().join("dragged");
    if let Ok(rd) = std::fs::read_dir(&base) {
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(3600));
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    base.join(format!("{:016x}", random_u64()))
}

// ---------------------------------------------------------------- arrangement

/// This computer's side of the swap.
fn own_layout(inner: &Inner, peer: &EndpointId) -> LayoutSync {
    let name = inner
        .cfg
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .name
        .clone();
    LayoutSync {
        protocol: LAYOUT_PROTOCOL,
        name,
        screens: inner.sys.source.screens(),
        pair: inner.host.layout(peer),
    }
    .trimmed()
}

/// After the swap, on either side: keep the other computer's monitors, and its
/// arrangement if it is the newest.
fn apply_layout(inner: &Inner, peer: EndpointId, mine: Option<&PairLayout>, theirs: LayoutSync) {
    let theirs = theirs.trimmed();
    if !theirs.screens.monitors.is_empty() {
        inner.host.peer_screens(&peer, theirs.screens.clone());
    }
    if theirs.protocol != LAYOUT_PROTOCOL {
        // A later version of the arrangement: its monitors are still useful.
        return;
    }
    // Where a computer sits next to this one decides where this computer's pointer
    // can cross to it, so only a computer this one has ticked (and that is linked
    // now) can place itself; its monitors above are only geometry. A computer that
    // isn't ticked yet gets the arrangement when it is, at the next swap.
    if inner.host.check(&peer, Use::Control).is_err() {
        debug!("The arrangement of an unticked computer is not used.");
        return;
    }
    if let Merge::Adopt(l) = merge(mine, theirs.pair.as_ref()) {
        info!(
            "The arrangement saved on {} is newer; using it here too.",
            l.stamp.by_name
        );
        inner.host.adopt_layout(&peer, l);
    }
}

/// Layouts are swapped with paired computers that pass the Premium check (the
/// same rule as copy offers: placing a computer is no permission to use it).
fn swaps_layout_with(inner: &Inner, peer: &EndpointId) -> bool {
    keeps_offers_from(inner, peer)
}

async fn sync_layout(inner: &Arc<Inner>, peer: EndpointId) -> anyhow::Result<()> {
    if !swaps_layout_with(inner, &peer) {
        return Ok(());
    }
    let conn = inner
        .host
        .connection(&peer)
        .ok_or_else(|| anyhow::anyhow!("not linked"))?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let _ = send.set_priority(StreamKind::Input.priority());
    send.write_all(&[StreamKind::Input as u8]).await?;
    let mine = own_layout(inner, &peer);
    write_frame(&mut send, &Open::Layout(mine.clone()), MAX_MSG).await?;
    // An older Evani.Link can't read the message and drops the stream: the read
    // fails and nothing changes here.
    let theirs: LayoutSync = tokio::time::timeout(ANSWER_TIMEOUT, read_frame(&mut recv, MAX_MSG))
        .await
        .map_err(|_| anyhow::anyhow!("no answer"))??;
    let _ = send.finish();
    apply_layout(inner, peer, mine.pair.as_ref(), theirs);
    Ok(())
}

async fn serve_layout(
    inner: &Arc<Inner>,
    peer: EndpointId,
    theirs: LayoutSync,
    mut send: SendStream,
) -> anyhow::Result<()> {
    if !swaps_layout_with(inner, &peer) {
        let _ = send.finish();
        return Ok(());
    }
    let mine = own_layout(inner, &peer);
    write_frame(&mut send, &mine, MAX_MSG).await?;
    let _ = send.finish();
    apply_layout(inner, peer, mine.pair.as_ref(), theirs);
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
    Ok(())
}

/// An offer from a paired computer is kept even when this computer doesn't allow
/// that computer anything: offers are only metadata, and pasting *from* it is
/// decided on its side. Only unpaired and Premium refusals drop it.
fn keeps_offers_from(inner: &Inner, peer: &EndpointId) -> bool {
    match inner.host.check(peer, Use::Clipboard) {
        Ok(()) => true,
        Err((Refuse::NotPaired | Refuse::NoPremium, _)) => false,
        Err(_) => true,
    }
}

async fn refuse(send: &mut SendStream, reason: Refuse, message: String) -> anyhow::Result<()> {
    write_frame(send, &Answer::Refused { reason, message }, MAX_MSG).await?;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
    Ok(())
}

async fn controlled(
    inner: Arc<Inner>,
    peer: EndpointId,
    hello: Hello,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let cfg = inner.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    // The trust check first, before anything else is read.
    if let Err((reason, message)) = inner.host.check(&peer, Use::Control) {
        info!("Refused control from {}: {message}", hello.name);
        return refuse(&mut send, reason, message).await;
    }
    if !cfg.enabled {
        return refuse(
            &mut send,
            Refuse::Off,
            format!(
                "Share keyboard and mouse is off on {}. Turn it on there in Evani.Link's Keyboard & mouse tab.",
                cfg.name
            ),
        )
        .await;
    }
    if hello.protocol != PROTOCOL {
        return refuse(
            &mut send,
            Refuse::Version,
            format!(
                "{} runs a different Evani.Link version. Update both computers.",
                cfg.name
            ),
        )
        .await;
    }
    // Permission to send input is distinct from the OS permission to
    // receive it. Check after trust and before advertising a usable edge.
    // Keep checks on entry and every action for later revocation.
    if inner.sys.sink.blocked_now() == Some(Blocked::NoPermission) {
        return refuse(
            &mut send,
            Refuse::Failed,
            Blocked::NoPermission.sentence(&cfg.name),
        )
        .await;
    }
    if inner.sys.source.accessibility_trusted().is_some() && !*lock(&inner.capture_on) {
        return refuse(
            &mut send,
            Refuse::Failed,
            format!(
                "{} is waiting for its keyboard and mouse listener. Check Accessibility there.",
                cfg.name
            ),
        )
        .await;
    }
    let conn = inner
        .host
        .connection(&peer)
        .ok_or_else(|| anyhow::anyhow!("no link"))?;
    write_frame(
        &mut send,
        &Answer::Accepted {
            name: cfg.name.clone(),
            os: cfg.os,
        },
        MAX_MSG,
    )
    .await?;
    info!(
        "{} may now use this computer's screen with its mouse and keyboard.",
        hello.name
    );
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let slot_id = inner.next_slot.fetch_add(1, Ordering::Relaxed);
    let (return_tx, mut return_rx) = mpsc::unbounded_channel();
    let mut c = Controlled {
        inner: inner.clone(),
        peer,
        name: hello.name.clone(),
        session: hello.session,
        active: false,
        applier: Applier::default(),
        pending: None,
        guard: Guard::new(Instant::now()),
        source_os: hello.os,
        print_screen_down: false,
        edge: Edge::new(Side::Left, cfg.edge),
        arrival: None,
        no_return_edge: false,
        view: None,
        model: (0, 0),
        slot_id,
        stop_tx,
        drag: None,
        drag_pressed: false,
        desktop_v2: false,
        local_motion: None,
        pointer_only: false,
        pointer_changed: false,
        website: None,
        return_tx,
        catch_id: None,
        tried_return: false,
        drag_tx: mpsc::unbounded_channel().0,
        unsent: Vec::new(),
        ended: false,
    };
    let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel::<Ctl>();
    let (drag_tx, mut drag_rx) = mpsc::unbounded_channel::<(u64, DropEvent)>();
    c.drag_tx = drag_tx;
    let result = {
        // Reads whole frames into the channel (reading inside `select!` could lose
        // half a frame).
        let reader = async {
            loop {
                let m: Ctl = read_frame(&mut recv, MAX_MSG).await?;
                if ctl_tx.send(m).is_err() {
                    break;
                }
            }
            anyhow::Ok(())
        };
        let mut reader = std::pin::pin!(reader);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // Biased, in this order: frames waiting on the stream (a click carries the
            // total it was made at) are handled before newer moves are placed, so a
            // click or the start of a drag lands where the hand was when it clicked.
            let answer = tokio::select! {
                biased;
                r = &mut reader => break r,
                m = ctl_rx.recv() => match m {
                    Some(m) => c.on_ctl(m).await,
                    None => break Ok(()),
                },
                why = stop_rx.recv() => why.and_then(|w| c.stop(w)),
                Some((id,f,carry)) = return_rx.recv()=>c.return_caught(id,f,carry),
                e = drag_rx.recv() => match e {
                    Some((drag, e)) => c.on_drop_event(drag, e),
                    None => None,
                },
                d = conn.read_datagram() => {
                    let Ok(d) = d else { break Err(anyhow::anyhow!("link closed")) };
                    if let Some(m) = MoveDatagram::decode(&d)
                        && m.session == hello.session
                    {
                        c.fold(m.state);
                    }
                    // Every move already waiting joins the fold at once.
                    for _ in 0..MAX_FOLD {
                        let more = tokio::select! {
                            biased;
                            m = conn.read_datagram() => m.ok(),
                            _ = std::future::ready(()) => None,
                        };
                        let Some(more) = more else { break };
                        if let Some(m) = MoveDatagram::decode(&more)
                            && m.session == hello.session
                        {
                            c.fold(m.state);
                        }
                    }
                    None
                }
                // Nothing else is waiting: the folded move is placed now.
                _ = std::future::ready(()), if c.pending.is_some() => {
                    c.pending.take().and_then(|s| c.on_move(s))
                }
                _ = tick.tick() => c.tick(Instant::now()),
            };
            if let Some(a) = answer {
                write_frame(&mut send, &a, MAX_MSG).await?;
            }
            if std::mem::take(&mut c.pointer_changed) && c.active {
                write_frame(&mut send, &Answer::PointerOnly(c.pointer_only), MAX_MSG).await?;
            }
        }
    };
    c.end();
    info!("{} no longer controls this computer.", hello.name);
    result
}

struct Controlled {
    inner: Arc<Inner>,
    peer: EndpointId,
    name: String,
    session: u32,
    active: bool,
    applier: Applier,
    /// Moves received and not placed yet, folded into the newest running total.
    /// Moves are running totals, so only the newest matters: when this computer
    /// takes longer to place a move than the 8 ms between them (a busy Mac's
    /// window server can), the moves that queued up meanwhile become one move
    /// instead of being placed one by one ever further behind the hand. It is
    /// placed once nothing else is waiting (see the loop in `serve_open`).
    pending: Option<MoveState>,
    guard: Guard,
    source_os: Os,
    /// Consume key repeat and the matching release for one OS shortcut.
    print_screen_down: bool,
    /// The edge facing the controlling computer (pushing through it gives control back).
    edge: Edge,
    /// Over the internet, or in a full-screen view, the edge gives nothing
    /// back: the other computer's switch hotkey does (0.5.0, 0.5.3).
    no_return_edge: bool,
    arrival: Option<crate::layout::Arrival>,
    /// In a full-screen view ([`Ctl::View`]): the monitor shown, which the
    /// pointer stays on.
    view: Option<crate::layout::Rect>,
    /// Where the pointer should be, when the system can't say.
    model: (i32, i32),
    slot_id: u64,
    stop_tx: mpsc::UnboundedSender<StopReason>,
    /// A file drag going on here (its number and token).
    drag: Option<(u64, Arc<DragToken>)>,
    /// The system's drag loop holds the left button for it.
    drag_pressed: bool,
    desktop_v2: bool,
    local_motion: Option<u32>,
    pointer_only: bool,
    pointer_changed: bool,
    website: Option<crate::website::Pending>,
    return_tx: mpsc::UnboundedSender<(u64, f32, Option<Carry>)>,
    catch_id: Option<u64>,
    tried_return: bool,
    drag_tx: mpsc::UnboundedSender<(u64, DropEvent)>,
    /// Keys and buttons let go of while a secure screen was up: Windows throws
    /// those releases away, so they are sent again once the desktop is back.
    unsent: Vec<Release>,
    /// [`Controlled::end`] ran.
    ended: bool,
}

/// A session dropped before it ended (its task was stopped from outside: Evani.Link's
/// keyboard-and-mouse module stopped or failed on that transport; or a fault inside the
/// session itself) still lets go of every key and button and gives the slot
/// "controlled by" back, as its own end does. While a fault unwinds, the end is run
/// inside a wall of its own: a second fault there is caught and logged, so it can't end
/// the whole program.
impl Drop for Controlled {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        if std::thread::panicking() {
            let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.end()));
            if end.is_err() {
                warn!(
                    "input: {}'s session ended after a fault and couldn't let go of every key",
                    self.name
                );
            }
        } else {
            self.end();
        }
    }
}

impl Controlled {
    /// Calls the drag here off, if it hasn't been dropped yet.
    fn cancel_drag(&mut self) {
        if let Some((_, t)) = &self.drag {
            t.cancel_drag();
        }
    }

    fn catch_return(&mut self, pos: (i32, i32), fraction: f32) {
        if self.pointer_only
            || self.tried_return
            || !self.desktop_v2
            || self.inner.host.over_internet(&self.peer)
            || !self.inner.sys.drag.supported()
            || self.inner.host.check(&self.peer, Use::Files).is_err()
        {
            return;
        }
        self.tried_return = true;
        let id = random_u64();
        self.catch_id = Some(id);
        let peer = self.peer;
        let tx = self.return_tx.clone();
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let fd = inner.sys.drag.clone();
            let spool = drag_spool_dir(&inner);
            let caught =
                tokio::task::spawn_blocking(move || fd.catch(pos, drag::CATCH_WAIT, &spool)).await;
            let carry = match caught {
                Ok(Catch::Files(paths)) => offer_drag(inner.clone(), peer, id, paths)
                    .await
                    .map(|_| Carry::Files(id)),
                Ok(Catch::Website(url)) => crate::website::checked(&url).map(Carry::Website),
                Ok(Catch::Refused(m)) => {
                    alert(&inner, m);
                    None
                }
                _ => None,
            };
            if tx.send((id, fraction, carry)).is_err() {
                lock(&inner.drags).remove(&id);
            }
        });
    }

    fn return_caught(&mut self, id: u64, fraction: f32, carry: Option<Carry>) -> Option<Answer> {
        let current = self.catch_id == Some(id);
        if current {
            self.catch_id = None;
        }
        if !current
            || !self.active
            || !self.guard.holds_button(Button::Left)
            || self.no_return_edge
            || self.inner.host.over_internet(&self.peer)
            || self.inner.host.check(&self.peer, Use::Files).is_err()
            || self.sink().blocked_now().is_some()
        {
            lock(&self.inner.drags).remove(&id);
            return None;
        }
        let carry = carry?;
        self.inner.activity.physical_focus(Some(self.peer));
        self.inner
            .activity
            .crossings
            .fetch_add(1, Ordering::Relaxed);
        self.inner.sys.source.park(true);
        self.deactivate();
        let _ = self.inner.cmd.send(Cmd::RefreshFocus);
        Some(Answer::ReturnDrag { fraction, carry })
    }

    fn on_drag_start(&mut self, drag: u64) -> Option<Answer> {
        if !self.active {
            return None;
        }
        if self.pointer_only || self.sink().blocked_now().is_some() {
            return Some(Answer::DragEnded {
                drag,
                outcome: DragOutcome::Cancelled,
            });
        }
        // Not over the internet: the sending computer refuses it too, but this
        // computer doesn't rely on that.
        if self.inner.host.over_internet(&self.peer) {
            return Some(Answer::DragEnded {
                drag,
                outcome: DragOutcome::Failed(NO_INTERNET_DRAG.into()),
            });
        }
        if !self.inner.sys.drag.supported() {
            return Some(Answer::DragEnded {
                drag,
                outcome: DragOutcome::Unsupported,
            });
        }
        // An older drag that is still being dragged ends first; a copy that
        // was already dropped carries on.
        self.cancel_drag();
        let token = track_drag(&self.inner, self.peer);
        self.drag = Some((drag, token.clone()));
        self.drag_pressed = false;
        tokio::spawn(start_drop(
            self.inner.clone(),
            self.peer,
            drag,
            token,
            self.drag_tx.clone(),
        ));
        None
    }

    // The native loop sets its token before queuing Pressed. A Button-up
    // can arrive on the higher-priority control channel in between. Adopt
    // that press exactly once, so a quick drop is neither cancelled nor
    // re-pressed when the notification eventually arrives.
    fn adopt_native_press(&mut self) {
        if self.active
            && !self.drag_pressed
            && self
                .drag
                .as_ref()
                .is_some_and(|(_, t)| t.dragging() && !t.dropped() && !t.cancelled())
        {
            if !self.inner.sys.drag.pointer_drop() {
                self.guard.button(Button::Left, true);
            }
            self.drag_pressed = true;
        }
    }

    fn on_drop_event(&mut self, drag: u64, e: DropEvent) -> Option<Answer> {
        let current = self.drag.as_ref().is_some_and(|(d, _)| *d == drag);
        match e {
            DropEvent::Pressed => {
                let live = current
                    && self.active
                    && self.drag.as_ref().is_some_and(|(_, t)| !t.cancelled());
                if live {
                    self.adopt_native_press();
                } else if (!current || !self.drag_pressed) && !self.inner.sys.drag.pointer_drop() {
                    // Ended while starting: the button the drag pressed goes up.
                    self.sink().button(Button::Left, false);
                }
                None
            }
            DropEvent::Dropped => None,
            DropEvent::Ended(outcome) => {
                if current {
                    self.drag = None;
                    self.drag_pressed = false;
                }
                match &outcome {
                    DragOutcome::Copied { files, bytes } => {
                        info!("input: a file drag was copied here ({files} files, {bytes} bytes)")
                    }
                    DragOutcome::Downloads { files, bytes } => info!(
                        "input: a file drag let go on nothing went to Downloads ({files} files, {bytes} bytes)"
                    ),
                    _ => debug!("input: a file drag ended without a copy"),
                }
                if drag::outcome_needs_alert(&outcome) {
                    // The pointer is on this computer, so this is where the person
                    // looks: said on screen here.
                    let me = self
                        .inner
                        .cfg
                        .read()
                        .unwrap_or_else(|p| p.into_inner())
                        .name
                        .clone();
                    if let Some(t) = drag::outcome_text(&outcome, &me) {
                        alert(&self.inner, t);
                    }
                }
                Some(Answer::DragEnded { drag, outcome })
            }
        }
    }

    fn sink(&self) -> &dyn crate::platform::InputSink {
        self.inner.sys.sink.as_ref()
    }

    fn release(&mut self, r: Vec<Release>) {
        if !r.is_empty() && self.desktop_blocked() {
            // Lost on a secure screen: again when the desktop is back.
            for x in &r {
                if !self.unsent.contains(x) {
                    self.unsent.push(*x);
                }
            }
        }
        for x in r {
            match x {
                Release::Key(k) => self.sink().key(k, false),
                Release::Button(b) => self.sink().button(b, false),
            }
        }
    }

    fn blocked(&self) -> Option<Blocked> {
        self.sink().blocked()
    }

    /// Whether this computer's input desktop is a secure screen or the lock
    /// screen right now (whether or not input can still reach it).
    fn desktop_blocked(&self) -> bool {
        self.sink().desk() != Desk::Normal
    }

    /// The releases a secure screen swallowed, once the desktop is back.
    fn flush_unsent(&mut self) {
        if self.unsent.is_empty() || self.desktop_blocked() {
            return;
        }
        debug!("input: the desktop is back; letting go of keys again");
        for x in std::mem::take(&mut self.unsent) {
            match x {
                Release::Key(k) => self.sink().key(k, false),
                Release::Button(b) => self.sink().button(b, false),
            }
        }
    }

    /// Takes the slot "controlled by"; a newer controller replaces an older one.
    fn claim(&mut self) {
        let mut slot = lock(&self.inner.controlled);
        if let Some(old) = slot.as_ref()
            && old.id != self.slot_id
        {
            let _ = old.stop.send(StopReason::Off);
        }
        *slot = Some(ControlledSlot {
            peer: self.peer,
            id: self.slot_id,
            stop: self.stop_tx.clone(),
        });
        let peer = self.peer;
        self.inner.status.send_modify(|s| {
            s.mode = Mode::Controlled(peer);
            s.notice = None;
        });
    }

    fn unclaim(&mut self) {
        let mut slot = lock(&self.inner.controlled);
        if slot.as_ref().is_some_and(|s| s.id == self.slot_id) {
            *slot = None;
            let enabled = self
                .inner
                .cfg
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .enabled;
            let peer = self.peer;
            self.inner.status.send_modify(|s| {
                if s.mode == Mode::Controlled(peer) {
                    s.mode = if enabled { Mode::Ready } else { Mode::Off };
                }
            });
        }
    }

    fn deactivate(&mut self) {
        self.pointer_only = false;
        self.pointer_changed = false;
        self.local_motion = None;
        self.arrival = None;
        self.print_screen_down = false;
        self.cancel_drag();
        let r = self.guard.release_all();
        self.release(r);
        self.active = false;
        self.website = None;
        self.desktop_v2 = false;
        self.catch_id = None;
        self.tried_return = false;
        self.pending = None;
        self.applier.stop();
        self.end_view();
        self.unclaim();
    }

    /// No longer shown in the other computer's full-screen view.
    fn end_view(&mut self) {
        if self.view.take().is_some() {
            let peer = self.peer;
            self.inner.status.send_if_modified(|s| {
                let ours = s.viewed_by == Some(peer);
                if ours {
                    s.viewed_by = None;
                }
                ours
            });
        }
    }

    /// A stop from this side: the hotkey here, a lock, a setting.
    fn stop(&mut self, why: StopReason) -> Option<Answer> {
        if !self.active {
            return None;
        }
        self.deactivate();
        let me = self
            .inner
            .cfg
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .name
            .clone();
        let message = match why {
            StopReason::Hotkey => format!("{me} took its mouse and keyboard back."),
            StopReason::Locked => Blocked::Locked.sentence(&me),
            StopReason::PermissionLost => Blocked::NoPermission.sentence(&me),
            StopReason::Off => format!("Share keyboard and mouse was turned off on {me}."),
        };
        notice(
            &self.inner,
            match why {
                StopReason::Hotkey => format!("{} no longer controls {me}.", self.name),
                _ => message.clone(),
            },
        );
        Some(Answer::Stopped {
            reason: why,
            message,
        })
    }

    /// Asks live (not the short cache moves use) whether input is blocked here, and
    /// if so stops the control: before every key press, click and entry.
    fn check_blocked(&mut self) -> Option<Answer> {
        let blocked = self.sink().blocked_now();
        // Secure Keyboard Entry in an *unlocked* application protects
        // keystrokes, not ordinary pointing. Never apply this to an OS
        // lock, a sign-in desktop, a privileged prompt or a remote view.
        let mouse_only = blocked == Some(Blocked::SecureInput)
            && self.local_motion.is_some()
            && self.view.is_none()
            && self.sink().desk() == Desk::Normal
            && !self.inner.host.over_internet(&self.peer);
        if mouse_only != self.pointer_only {
            self.pointer_only = mouse_only;
            self.pointer_changed = true;
            if mouse_only {
                self.website = None;
                self.catch_id = None;
                self.cancel_drag();
                let old = self.guard.release_all();
                self.release(old);
            }
        }
        if mouse_only {
            return None;
        }
        let b = blocked?;
        let why = match b {
            Blocked::NoPermission => StopReason::PermissionLost,
            _ => StopReason::Locked,
        };
        let me = self
            .inner
            .cfg
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .name
            .clone();
        let msg = b.sentence(&me);
        if self.active {
            self.deactivate();
            notice(&self.inner, msg.clone());
        }
        Some(Answer::Stopped {
            reason: why,
            message: msg,
        })
    }

    fn remote_gesture(&mut self) {
        if let Some(start) = &mut self.local_motion {
            *start = self.inner.sys.source.local_motion();
        }
    }

    fn take_local_mouse(&mut self) -> Option<Answer> {
        // Sample only on the 100 ms tick. A button's final move or a held
        // snapshot must never end control before processing its release.
        // Do not accumulate isolated corrections over a long session, or
        // carry activity during a press into the next gesture.
        let start = self.local_motion.as_mut()?;
        let current = self.inner.sys.source.local_motion();
        let activity = current.wrapping_sub(*start);
        *start = current;
        if !self.active
            || activity < 3
            || self.no_return_edge
            || self.view.is_some()
            || Button::ALL.into_iter().any(|b| self.guard.holds_button(b))
            || self.website.is_some()
            || self.catch_id.is_some()
            || self
                .drag
                .as_ref()
                .is_some_and(|(_, t)| !t.dropped() && !t.cancelled())
            || self.inner.host.over_internet(&self.peer)
        {
            return None;
        }
        // A genuine change of hardware ends only this control session. Do
        // not warp either pointer, save another layout or revoke sharing.
        self.deactivate();
        self.inner.sys.source.park(false);
        self.inner.activity.physical_focus(None);
        self.inner
            .activity
            .crossings
            .fetch_add(1, Ordering::Relaxed);
        *lock(&self.inner.activity.last_pair) = Some(self.peer);
        info!("The local mouse took over from {}.", self.name);
        Some(Answer::LocalMouse)
    }

    fn on_move(&mut self, st: MoveState) -> Option<Answer> {
        self.guard.heard(Instant::now());
        if !self.active {
            return None;
        }
        let (dx, dy) = self.applier.apply(st)?;
        self.remote_gesture();
        if self.blocked().is_some()
            && let Some(stop) = self.check_blocked()
        {
            return Some(stop);
        }
        let screens = self.sink().screens();
        let landing = self
            .arrival
            .as_ref()
            .filter(|_| self.view.is_none() && !self.no_return_edge)
            .and_then(|a| a.motion(Instant::now(), self.model, (dx, dy)));
        let (dx, dy) = landing.unwrap_or((dx, dy));
        self.model = screens.clamp(
            self.model.0.saturating_add(dx),
            self.model.1.saturating_add(dy),
        );
        if landing.is_some() {
            self.sink()
                .move_on_entry((dx, dy), self.model, screens.bounds());
        } else {
            self.arrival = None;
            self.sink().move_by(dx, dy);
        }
        let mut pos = self.sink().cursor().unwrap_or(self.model);
        if let Some(r) = self.view
            && !r.contains(pos.0, pos.1)
        {
            // Off the monitor the other computer shows: back onto its edge.
            pos = r.clamp(pos.0, pos.1);
            self.sink().warp(pos.0, pos.1);
        }
        self.model = pos;
        if self.no_return_edge {
            return None;
        }
        let f = self
            .edge
            .on_move(Instant::now(), &screens, pos, Some((dx, dy)))?;
        if self.inner.sys.source.moving_window() && !self.inner.sys.drag.tab_drag() {
            // A window is being moved or resized here: the edge stays shut (Snap).
            return None;
        }
        self.adopt_native_press();
        // A gesture begun here may be a window, splitter, tab or native
        // file drag. Only an identified payload may leave this desktop.
        if Button::ALL
            .into_iter()
            .any(|b| b != Button::Left && self.guard.holds_button(b))
        {
            return None;
        }
        if self.guard.holds_button(Button::Left) && !self.drag_pressed {
            self.catch_return(pos, f);
            return None;
        }
        // Pushed back through the edge: control goes back (and a drag that came
        // over is called off).
        // Hide this receiver until entry or physical input here. Do not
        // keep a resize cursor on the shared edge when the hand moves back.
        self.inner.activity.physical_focus(Some(self.peer));
        self.inner
            .activity
            .crossings
            .fetch_add(1, Ordering::Relaxed);
        self.inner.sys.source.park(true);
        self.deactivate();
        let _ = self.inner.cmd.send(Cmd::RefreshFocus);
        Some(Answer::Returned { fraction: f })
    }

    fn catch_up(&mut self, at: MoveState) -> Option<Answer> {
        self.on_move(at)
    }

    /// A move received: folded into the moves waiting to be placed.
    fn fold(&mut self, st: MoveState) {
        self.guard.heard(Instant::now());
        self.pending = Some(match self.pending {
            Some(p) => crate::motion::newest(p, st),
            None => st,
        });
    }

    async fn on_ctl(&mut self, m: Ctl) -> Option<Answer> {
        let now = Instant::now();
        self.guard.heard(now);
        self.adopt_native_press();
        let requested_keys = matches!(
            m,
            Ctl::EnterDesk {
                shared_keyboard: true,
                ..
            }
        );
        let desk = matches!(m, Ctl::EnterDesk { .. }) && !self.inner.host.over_internet(&self.peer);
        match m {
            Ctl::Enter { side, fraction, at }
            | Ctl::EnterDesk {
                side, fraction, at, ..
            } => {
                self.website = None;
                self.local_motion = desk.then(|| self.inner.sys.source.local_motion());
                self.desktop_v2 = desk;
                if !self.active && !self.guard.is_empty() {
                    let r = self.guard.release_all();
                    self.release(r);
                }
                if let Some(a) = self.check_blocked() {
                    return Some(a);
                }
                if matches!(self.inner.status.borrow().mode, Mode::Controlling(_)) {
                    return Some(Answer::Stopped {
                        reason: StopReason::Off,
                        message: "The mouse is already on another computer.".into(),
                    });
                }
                self.inner
                    .activity
                    .crossings
                    .fetch_add(1, Ordering::Relaxed);
                self.inner.sys.source.park(false);
                if desk {
                    // Enter followed by View is a temporary monitor, not
                    // a physical return. It must preserve the owner's mic.
                    self.inner.activity.physical_focus(None);
                    *lock(&self.inner.activity.last_pair) = Some(self.peer);
                }
                let shared_keyboard =
                    desk && requested_keys && keyboard_allowed(&self.inner, self.peer);
                *lock(&self.inner.activity.keyboard_pair) = shared_keyboard.then_some(self.peer);
                let screens = self.sink().screens();
                let edge_rules = self.edge.rules;
                let pos = screens.entry_point(side, fraction, edge_rules.inset);
                self.sink().warp(pos.0, pos.1);
                self.model = pos;
                self.arrival = crate::layout::Arrival::new(Instant::now(), pos, side, &screens);
                self.pending = None;
                self.applier.restart(at);
                self.edge = Edge::new(side, edge_rules);
                self.edge.cool_down(now);
                self.no_return_edge = self.inner.host.over_internet(&self.peer);
                self.end_view();
                self.active = true;
                self.claim();
                let _ = self.inner.cmd.send(Cmd::RefreshFocus);
                info!("{} is controlling this computer.", self.name);
                if !self.pointer_only {
                    take_clipboard_from(&self.inner, self.peer);
                }
                desk.then_some(Answer::DeskKeyboard(shared_keyboard))
            }
            Ctl::DesktopV2 => {
                self.desktop_v2 = self.active
                    && !self.no_return_edge
                    && !self.inner.host.over_internet(&self.peer);
                None
            }
            Ctl::PointerHere => {
                if !self.active
                    && !self.inner.host.over_internet(&self.peer)
                    && self.inner.host.check(&self.peer, Use::Control).is_ok()
                    && *lock(&self.inner.activity.last_pair) == Some(self.peer)
                    && self.inner.status.borrow().mode == Mode::Ready
                    && self.sink().blocked_now().is_none()
                    && self.sink().desk() == Desk::Normal
                {
                    self.inner.activity.physical_focus(Some(self.peer));
                    self.inner.sys.source.park(true);
                    let _ = self.inner.cmd.send(Cmd::RefreshFocus);
                }
                None
            }
            Ctl::DeskHeld { keys } => {
                if !self.active && !self.guard.is_empty() {
                    let released = if self.accepts_keyboard() {
                        self.guard.snapshot(&keys, 0)
                    } else {
                        self.guard.release_all()
                    };
                    self.release(released);
                }
                None
            }
            Ctl::DeskKey { key, down } => {
                if self.active || key.is_local_only() {
                    return None;
                }
                if !self.accepts_keyboard() {
                    let old = self.guard.release_all();
                    self.release(old);
                    return Some(Answer::Stopped{reason:StopReason::Off,
                        message:"The shared keyboard returned here. Check control and lock status on the other computer.".into()});
                }
                if down {
                    if is_secure_attention(key, &self.held()) {
                        return None;
                    }
                    if key == Key::V && self.paste_modifier_held() {
                        self.paste_first().await;
                        if !self.accepts_keyboard() {
                            return None;
                        }
                    }
                    self.guard.key(key, true);
                    self.sink().key(key, true);
                } else if self.guard.holds(key) {
                    self.guard.key(key, false);
                    self.sink().key(key, false);
                }
                None
            }
            Ctl::Website { url } => {
                if self.active
                    && self.desktop_v2
                    && self.drag.is_none()
                    && !self.no_return_edge
                    && !self.pointer_only
                    && self.sink().blocked_now().is_none()
                {
                    self.website = crate::website::Pending::new(&url, self.inner.sys.drag.as_ref());
                    if self.website.is_some() {
                        notice(
                            &self.inner,
                            "Release to open the website here. Press Esc to cancel.",
                        );
                    }
                }
                None
            }
            Ctl::ReturnEnded { drag } => {
                lock(&self.inner.drags).retain(|key, d| *key != drag || d.peer != self.peer);
                None
            }
            Ctl::Leave => {
                if self.active {
                    self.deactivate();
                }
                None
            }
            Ctl::Move(st) => {
                self.fold(st);
                None
            }
            Ctl::Key { key, .. } if key.is_local_only() => None,
            Ctl::Key { key, down } => {
                if down {
                    if !self.active {
                        return None;
                    }
                    if let Some(a) = self.check_blocked() {
                        return Some(a);
                    }
                    if self.pointer_only {
                        return None;
                    }
                    let held = self.held();
                    if is_secure_attention(key, &held) {
                        return None;
                    }
                    if key == Key::PRINT_SCREEN
                        && (self.print_screen_down || self.mac_print_screen())
                    {
                        return None;
                    }
                    if key == Key::ESCAPE {
                        self.catch_id = None;
                        if self.website.take().is_some() {
                            return None;
                        }
                    }
                    if key == Key::ESCAPE
                        && self.inner.sys.drag.pointer_drop()
                        && self.drag.as_ref().is_some_and(|(_, t)| !t.dropped())
                    {
                        self.cancel_drag();
                        return None;
                    }
                    if key == Key::ESCAPE && !self.drag_pressed {
                        // Esc while the drag here is still starting.
                        self.cancel_drag();
                    }
                    if key == Key::V && self.paste_modifier_held() {
                        self.paste_first().await;
                        if let Some(stop) = self.check_blocked() {
                            return Some(stop);
                        }
                        if self.pointer_only {
                            return None;
                        }
                    }
                    self.guard.key(key, true);
                    self.sink().key(key, true);
                } else if key == Key::PRINT_SCREEN && self.print_screen_down {
                    self.print_screen_down = false;
                } else if self.guard.holds(key) {
                    self.guard.key(key, false);
                    self.sink().key(key, false);
                }
                None
            }
            Ctl::Button { button, down, at } => {
                self.remote_gesture();
                let a = self.catch_up(at);
                if a.is_some() {
                    return a;
                }
                if button == Button::Left {
                    self.catch_id = None;
                    self.tried_return = false;
                    if let Some(site) = self.website.take()
                        && !down
                        && self.active
                    {
                        open_site(&self.inner, self.peer, site.url);
                        return None;
                    }
                }
                if button == Button::Left
                    && self.inner.sys.drag.pointer_drop()
                    && let Some((_, token)) = &self.drag
                    && !token.dropped()
                {
                    if !down && self.active {
                        // catch_up above places every final move before the drop.
                        commit_preview(&self.inner, self.peer, token, Some(self.model));
                    } else {
                        token.cancel_drag();
                    }
                    return None;
                }
                if button == Button::Left && !down && !self.drag_pressed {
                    // Let go before the drag here started: nothing is dropped.
                    self.cancel_drag();
                }
                if down {
                    if !self.active {
                        return None;
                    }
                    if let Some(a) = self.check_blocked() {
                        return Some(a);
                    }
                    self.guard.button(button, true);
                    self.sink().button(button, true);
                } else if self.guard.holds_button(button) {
                    self.guard.button(button, false);
                    self.sink().button(button, false);
                }
                None
            }
            Ctl::Wheel { dx, dy } => {
                if self.active
                    && (self.blocked().is_none()
                        || self.pointer_only && self.blocked() == Some(Blocked::SecureInput))
                {
                    self.sink().wheel(dx, dy);
                }
                None
            }
            Ctl::DragStart { drag, .. } => self.on_drag_start(drag),
            Ctl::DragCancel { drag } => {
                if self.drag.as_ref().is_some_and(|(d, _)| *d == drag) {
                    self.cancel_drag();
                }
                None
            }
            Ctl::View { monitor } => {
                if !self.active {
                    return None;
                }
                let screens = self.sink().screens();
                let i = match monitor {
                    0 => screens.main_index(),
                    n => (n as usize).min(screens.monitors.len().saturating_sub(1)),
                };
                let m = screens.monitors.get(i).copied()?;
                let (x, y) = m.rect.center();
                self.sink().warp(x, y);
                self.model = (x, y);
                self.no_return_edge = true;
                self.view = Some(m.rect);
                let peer = self.peer;
                self.inner.status.send_modify(|s| s.viewed_by = Some(peer));
                info!(
                    "{} shows this computer's screen full screen and uses it.",
                    self.name
                );
                None
            }
            Ctl::Held { keys, buttons, at } => {
                let a = self.catch_up(at);
                self.print_screen_down &= keys.contains(&Key::PRINT_SCREEN);
                if buttons & Button::Left.bit() == 0 {
                    if self.inner.sys.drag.pointer_drop() {
                        self.cancel_drag();
                    }
                    self.website = None;
                    self.catch_id = None;
                }
                let r = self.guard.snapshot(&keys, buttons);
                self.release(r);
                if a.is_some() {
                    return a;
                }
                if self.active {
                    return self.check_blocked();
                }
                None
            }
        }
    }

    /// Print Screen has no macOS virtual key. Handle it on the Mac so
    /// existing Windows senders that send the scan code work too. The OS
    /// handles the region selector and the local clipboard.
    fn mac_print_screen(&mut self) -> bool {
        if self.source_os != Os::Windows || !self.guard.is_empty() {
            return false;
        }
        let os = self.inner.cfg.read().unwrap_or_else(|p| p.into_inner()).os;
        if os != Os::Mac {
            return false;
        }
        self.print_screen_down = true;
        let chord = [Key::LEFT_CTRL, Key::LEFT_META, Key::LEFT_SHIFT, Key::FOUR];
        for k in chord {
            self.guard.key(k, true);
            self.sink().key(k, true);
        }
        for k in chord.into_iter().rev() {
            self.guard.key(k, false);
            self.sink().key(k, false);
        }
        true
    }

    fn held(&self) -> Held {
        let mut h = Held::default();
        for k in [
            Key::LEFT_CTRL,
            Key::RIGHT_CTRL,
            Key::LEFT_ALT,
            Key::RIGHT_ALT,
            Key::LEFT_SHIFT,
            Key::RIGHT_SHIFT,
            Key::LEFT_META,
            Key::RIGHT_META,
        ] {
            if self.guard.holds(k) {
                h.press(k);
            }
        }
        h
    }

    fn paste_modifier_held(&self) -> bool {
        let h = self.held();
        let m = if self.inner.cfg.read().unwrap_or_else(|p| p.into_inner()).os == Os::Mac {
            Modifier::Meta
        } else {
            Modifier::Ctrl
        };
        h.has(m) && !h.has(Modifier::Alt)
    }

    /// Ctrl+V (Command+V) on this computer while another controls it: whatever
    /// that computer copied last is on this clipboard before the paste goes in
    /// (every kind since 0.6.5: text and pictures too, not only files).
    async fn paste_first(&mut self) {
        // It said "I copied" and the offer isn't here yet: wait for it, briefly.
        let mut offers = self.inner.offers_tx.subscribe();
        let _ = tokio::time::timeout(clip::NOTE_WAIT, async {
            while self.inner.book.awaiting(&self.peer, Instant::now()) {
                if offers.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
        match self.inner.book.should_take(&self.peer).map(|o| o.kind) {
            None => {}
            Some(ClipKind::Files { .. }) if self.inner.sys.clipboard.promises() => {
                // Only the names and sizes are needed before the paste: the files
                // themselves are read as the program pastes them.
                let take = take_files_promise(&self.inner, self.peer);
                match tokio::time::timeout(clip::PROMISE_WAIT, take).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => {
                        // The person is waiting for this paste: said on screen.
                        set_clip_why(&self.inner, Some(e.message.clone()));
                        alert(&self.inner, e.message);
                    }
                    Err(_) => alert(
                        &self.inner,
                        format!(
                            "The files copied on {} didn't arrive in time to paste. Press Ctrl+V again.",
                            self.name
                        ),
                    ),
                }
            }
            Some(ClipKind::Files { .. }) => self.paste_files_first().await,
            Some(_) => {
                let take = take_small(&self.inner, self.peer);
                match tokio::time::timeout(clip::PASTE_WAIT, take).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => take_failed(&self.inner, self.peer, e),
                    Err(_) => notice(
                        &self.inner,
                        format!("What was copied on {} didn't arrive in time.", self.name),
                    ),
                }
            }
        }
        // The wait wasn't the other side's silence.
        self.guard.heard(Instant::now());
    }

    /// Ctrl+V (Command+V) while the controlling computer has copied files this
    /// computer hasn't got: fetch them onto the clipboard first, then paste.
    async fn paste_files_first(&mut self) {
        let Some(offer) = self.inner.book.should_take(&self.peer) else {
            return;
        };
        let ClipKind::Files { total_bytes, .. } = offer.kind else {
            return;
        };
        if total_bytes > clip::MAX_KEYPASTE_BYTES {
            notice(
                &self.inner,
                format!(
                    "The files copied on {} are too big to paste this way ({}). Right-click a folder and choose Paste from {}.",
                    self.name,
                    clip::size_text(total_bytes),
                    self.name
                ),
            );
            return;
        }
        notice_named(
            &self.inner,
            format!(
                "Copying {} from {}…",
                clip::describe(&offer.kind),
                self.name
            ),
            format_args!(
                "Copying {} from {}…",
                clip::describe_for_log(&offer.kind),
                self.name
            ),
        );
        let r = tokio::time::timeout(
            Duration::from_secs(120),
            fetch(
                &self.inner,
                self.peer,
                FetchTo::Clipboard,
                clip::MAX_KEYPASTE_BYTES,
            ),
        )
        .await;
        match r {
            Ok(Ok(f)) => notice_named(&self.inner, f.text, f.log),
            Ok(Err(e)) => notice(&self.inner, e.message),
            Err(_) => notice(
                &self.inner,
                format!("Copying the files from {} took too long.", self.name),
            ),
        }
        // The fetch took a while: that wasn't the other side's silence.
        self.guard.heard(Instant::now());
    }

    fn accepts_keyboard(&self) -> bool {
        !self.active
            && !self.inner.sys.source.parked()
            && *lock(&self.inner.activity.location) == Some(None)
            && self.inner.status.borrow().mode == Mode::Ready
            && permitted_keyboard(&self.inner, self.peer)
    }

    fn tick(&mut self, now: Instant) -> Option<Answer> {
        self.flush_unsent();
        if !self.active {
            if !self.guard.is_empty() {
                let released = if self.accepts_keyboard() {
                    self.guard.check_silence(now)
                } else {
                    self.guard.release_all()
                };
                self.release(released);
            }
            return None;
        }
        if let Some(answer) = self.take_local_mouse() {
            return Some(answer);
        }
        if self.guard.silent_for(now) >= crate::motion::SILENCE_RELEASE {
            // A Mac preview holds no injected button. A late heartbeat must
            // not erase it before the real release arrives. A missing left
            // button in Held, a disconnect or SILENCE_END still cancels it.
            self.website = None;
            self.catch_id = None;
            self.print_screen_down = false;
        }
        let r = self.guard.check_silence(now);
        if !r.is_empty() {
            debug!("input: {} went quiet; keys let go", self.name);
            self.release(r);
        }
        if self.guard.silent_for(now) >= SILENCE_END {
            self.deactivate();
            let message = format!("{} went quiet, so its control ended.", self.name);
            notice(&self.inner, message.clone());
            // Tell the other computer too: if it still thinks it is in control
            // here (it missed something), it takes its own mouse back instead of
            // swallowing it for nothing.
            return Some(Answer::Stopped {
                reason: StopReason::Off,
                message,
            });
        }
        self.check_blocked()
    }

    fn end(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.cancel_drag();
        let r = self.guard.release_all();
        self.release(r);
        let unsent = std::mem::take(&mut self.unsent);
        if !unsent.is_empty()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            // The session is ending while a secure screen is up: let go of these
            // once the desktop is back (for up to a minute).
            let sys = self.inner.sys.sink.clone();
            rt.spawn(async move {
                let start = Instant::now();
                while sys.desk() != Desk::Normal && start.elapsed() < Duration::from_secs(60) {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                for x in unsent {
                    match x {
                        Release::Key(k) => sys.key(k, false),
                        Release::Button(b) => sys.button(b, false),
                    }
                }
            });
        }
        if self.active {
            self.active = false;
            notice(
                &self.inner,
                format!("The link to {} ended; every key was let go.", self.name),
            );
        }
        self.unclaim();
        let _ = self.session;
    }
}

// ---------------------------------------------------------------- clipboard

/// Watches this computer's clipboard while "Share what I copy" is on.
async fn watch_clipboard(inner: Weak<Inner>) {
    // Told by the system the moment something is copied, where it can tell
    // (Windows' clipboard listener); else the change number is looked at.
    let wake = Arc::new(Notify::new());
    let listening = {
        let Some(i) = inner.upgrade() else { return };
        let store = i.sys.clipboard.clone();
        let spool = i.host.staging_dir().join("copied");
        let wake = wake.clone();
        tokio::task::spawn_blocking(move || {
            store.set_spool(&spool);
            store.watch(Arc::new(move || wake.notify_one()))
        })
        .await
        .unwrap_or(false)
    };
    let mut tick = tokio::time::interval(clip::POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut first = true;
    loop {
        if listening && !first {
            // The timeout is only a safety net, should a call ever be missed.
            let _ = tokio::time::timeout(clip::LISTEN_SAFETY, wake.notified()).await;
        } else {
            tick.tick().await;
        }
        first = false;
        let Some(i) = inner.upgrade() else { return };
        let store = i.sys.clipboard.clone();
        let looked =
            tokio::task::spawn_blocking(move || (store.change_count(), store.is_ours())).await;
        let Ok((count, ours)) = looked else { continue };
        if i.book.look(count) != Look::Read {
            continue;
        }
        // What this computer put there itself (its mark) is never a copy: nothing
        // is said about it and nothing of it is read.
        if ours {
            continue;
        }
        // Said at once, before the content is read: "I copied; the offer follows".
        let mut refused: Option<String> = None;
        let peers: Vec<EndpointId> = i
            .host
            .linked_peers()
            .into_iter()
            .filter(|p| match i.host.check(p, Use::Clipboard) {
                Ok(()) => true,
                Err((_, sentence)) => {
                    refused.get_or_insert(sentence);
                    false
                }
            })
            .collect();
        let note = ClipNote {
            clock: i.book.clock(),
            copying: true,
        };
        for peer in &peers {
            tell(&i, *peer, Open::Note(note));
        }
        let store = i.sys.clipboard.clone();
        let read = tokio::task::spawn_blocking(move || store.read())
            .await
            .unwrap_or(ClipRead::Nothing(None));
        let content = match read {
            ClipRead::Content(c) => c,
            ClipRead::Ours => {
                not_copying(&i, &peers);
                continue;
            }
            ClipRead::Nothing(why) => {
                not_copying(&i, &peers);
                if why.is_some() {
                    // A kind that isn't carried: it stays here, and that is said.
                    set_clip_why(&i, why);
                }
                continue;
            }
        };
        let book_inner = i.clone();
        let offer = tokio::task::spawn_blocking(move || book_inner.book.copied(content))
            .await
            .ok()
            .flatten();
        let Some(offer) = offer else {
            not_copying(&i, &peers);
            continue;
        };
        // A copy made here: whatever was promised on this clipboard is gone.
        *lock(&i.promised) = None;
        debug!(
            "This computer copied {}.",
            clip::describe_for_log(&offer.kind)
        );
        for peer in peers {
            tell(&i, peer, Open::Offer(offer.clone()));
        }
        // A linked paired computer that isn't allowed didn't get it: its reason is
        // the "why it didn't come over" line (cleared when every one got it).
        set_clip_why(&i, refused);
    }
}

/// The "I copied" just sent came to nothing (nothing we carry, or what this
/// computer put there itself): nobody waits for an offer.
fn not_copying(inner: &Arc<Inner>, peers: &[EndpointId]) {
    let note = ClipNote {
        clock: inner.book.clock(),
        copying: false,
    };
    for peer in peers {
        tell(inner, *peer, Open::Note(note));
    }
}

/// Sends one unanswered message about copies to `peer` (an offer or a note).
fn tell(inner: &Arc<Inner>, peer: EndpointId, msg: Open) {
    let Some(conn) = inner.host.connection(&peer) else {
        return;
    };
    tokio::spawn(async move {
        let r = async {
            let (mut send, _recv) = conn.open_bi().await?;
            let _ = send.set_priority(StreamKind::Input.priority());
            send.write_all(&[StreamKind::Input as u8]).await?;
            write_frame(&mut send, &msg, MAX_MSG).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = r {
            debug!(
                "input: couldn't tell {} about a copy: {e:#}",
                peer.fmt_short()
            );
        }
    });
}

/// After the pointer crossed, take what the other computer copied: text and
/// pictures at once. Copied files are promised on the clipboard where the system
/// can (pasted at once, each file read as it is pasted) and, up to the Ctrl+V
/// limit, also brought here whole in the background; elsewhere they are brought
/// here whole first.
fn take_clipboard_from(inner: &Arc<Inner>, peer: EndpointId) {
    if inner.sys.clipboard.promises() {
        let files = inner
            .book
            .offer_of(&peer)
            .is_some_and(|o| matches!(o.kind, ClipKind::Files { .. }));
        if files {
            let inner = inner.clone();
            tokio::spawn(async move {
                match take_files_promise(&inner, peer).await {
                    Ok(_) => stage_promised(&inner, peer),
                    Err(e) => {
                        // No promise: bring them here whole, as before.
                        debug!("input: files of {} not promised: {e}", peer.fmt_short());
                        if let Some(offer) = inner.book.should_take(&peer)
                            && let ClipKind::Files { total_bytes, .. } = offer.kind
                        {
                            take_files_from(&inner, peer, &offer, total_bytes);
                        }
                    }
                }
            });
            return;
        }
    }
    let Some(offer) = inner.book.should_take(&peer) else {
        return;
    };
    if let ClipKind::Files { total_bytes, .. } = offer.kind {
        take_files_from(inner, peer, &offer, total_bytes);
        return;
    }
    let inner = inner.clone();
    tokio::spawn(async move {
        if let Err(e) = take_small(&inner, peer).await {
            take_failed(&inner, peer, e);
        }
    });
}

/// Takes text or a picture `peer` copied onto this clipboard, unless it is here
/// already. One at a time: a second caller waits for the first and then finds
/// nothing left to take.
async fn take_small(inner: &Arc<Inner>, peer: EndpointId) -> Result<(), FetchError> {
    let _one = inner.take_lock.lock().await;
    match inner.book.should_take(&peer) {
        Some(o) if !matches!(o.kind, ClipKind::Files { .. }) => {
            fetch(inner, peer, FetchTo::Clipboard, clip::MAX_PNG)
                .await
                .map(|_| ())
        }
        _ => Ok(()),
    }
}

/// A take failed: the plain reason is the "why it didn't come over" line (and,
/// the first time, the notice). A copy replaced by a newer one is no failure:
/// the newer one is on its way.
fn take_failed(inner: &Arc<Inner>, peer: EndpointId, e: FetchError) {
    debug!(
        "input: clipboard from {}: {}",
        peer.fmt_short(),
        e.reason.code()
    );
    if e.reason != Refuse::Gone {
        set_clip_why(inner, Some(e.message));
    }
}

/// An offer just arrived: what a computer this one allows copied is taken at
/// once, wherever the pointer is, so a paste never waits for a crossing (0.6.5).
/// Text and pictures are fetched; copied files are promised (only their names and
/// sizes travel now), where this clipboard can hold a promise. Only while this
/// computer shares what it copies itself: with that off, its clipboard is its own.
fn take_on_arrival(inner: &Arc<Inner>, peer: EndpointId) {
    let Some(offer) = inner.book.should_take(&peer) else {
        return;
    };
    if !inner
        .cfg
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clipboard
    {
        return;
    }
    if inner.host.check(&peer, Use::Clipboard).is_err() {
        return;
    }
    let bytes = match &offer.kind {
        ClipKind::Text { bytes, .. } => *bytes,
        ClipKind::Image { png_bytes, .. } => *png_bytes,
        ClipKind::Rich {
            bytes,
            html_bytes,
            rtf_bytes,
            ..
        } => bytes + html_bytes + rtf_bytes,
        ClipKind::Files { .. } => {
            if inner.sys.clipboard.promises() {
                let inner = inner.clone();
                tokio::spawn(async move {
                    if let Err(e) = take_files_promise(&inner, peer).await {
                        take_failed(&inner, peer, e);
                    }
                });
            }
            return;
        }
    };
    if inner.host.over_internet(&peer) && bytes > clip::EAGER_INTERNET_BYTES {
        return;
    }
    let inner = inner.clone();
    tokio::spawn(async move {
        if let Err(e) = take_small(&inner, peer).await {
            take_failed(&inner, peer, e);
        }
    });
}

/// Puts the files `peer` copied on this clipboard as a promise: their names and
/// sizes now, each file read from `peer` when a program pastes it (0.6.5). Any
/// size, and nothing is written on this computer until something is pasted.
/// `Ok(false)`: nothing to do (it is there already, or it isn't files). One take
/// at a time.
async fn take_files_promise(inner: &Arc<Inner>, peer: EndpointId) -> Result<bool, FetchError> {
    let _one = inner.take_lock.lock().await;
    let Some(offer) = inner.book.should_take(&peer) else {
        return Ok(false);
    };
    if !matches!(offer.kind, ClipKind::Files { .. }) {
        return Ok(false);
    }
    let name = inner.host.peer_name(&peer);
    let list = fetch_list(inner, peer, Pull::Clip(offer.id))
        .await
        .map_err(|m| {
            FetchError::new(
                Refuse::Failed,
                format!("The files copied on {name} can't be pasted here: {m}"),
            )
        })?;
    // Something newer was copied there meanwhile: that one is on its way.
    if inner.book.offer_of(&peer).is_none_or(|o| o.id != offer.id) {
        return Ok(false);
    }
    let used = Arc::new(AtomicBool::new(false));
    let open = opener(inner, peer, Pull::Clip(offer.id), &list, move |i| {
        let p = pulls_of(i, peer);
        (p.token.clone(), Some(p))
    });
    let promise = FilePromise {
        list,
        open,
        used: used.clone(),
    };
    // Known as this computer's own before it is there, so the watcher never takes
    // it for a copy.
    inner.book.wrote(offer.hash);
    let store = inner.sys.clipboard.clone();
    let count =
        tokio::task::spawn_blocking(move || store.promise(promise).map(|()| store.change_count()))
            .await
            .map_err(|e| FetchError::new(Refuse::Failed, e.to_string()))?
            .map_err(|e| {
                FetchError::new(
                    Refuse::Failed,
                    format!("The files copied on {name} couldn't be put on the clipboard: {e}."),
                )
            })?;
    inner.book.took(&offer, offer.hash, count);
    *lock(&inner.promised) = Some(Promised {
        peer,
        offer: offer.id,
        used,
        staging: false,
    });
    set_clip_why(inner, None);
    info!(
        "Files copied on {name} can be pasted here ({}).",
        clip::describe_for_log(&offer.kind)
    );
    Ok(true)
}

/// The files promised on this clipboard are also brought here whole in the
/// background, up to the Ctrl+V limit, and then put on the clipboard as files on
/// this disk: for the programs that take nothing else, and so that a paste still
/// works once the other computer is gone. Once per copy, and never once a program
/// has started pasting from the promise.
fn stage_promised(inner: &Arc<Inner>, peer: EndpointId) {
    let (id, used) = {
        let mut g = lock(&inner.promised);
        match g.as_mut() {
            Some(p) if p.peer == peer && !p.staging && !p.used.load(Ordering::SeqCst) => {
                p.staging = true;
                (p.offer, p.used.clone())
            }
            _ => return,
        }
    };
    let Some(offer) = inner.book.offer_of(&peer).filter(|o| o.id == id) else {
        return;
    };
    let ClipKind::Files {
        count, total_bytes, ..
    } = offer.kind
    else {
        return;
    };
    // Quietly: the promise already serves a copy of any size.
    if count > clip::MAX_FILES || total_bytes > clip::MAX_KEYPASTE_BYTES {
        return;
    }
    let staging = inner.host.staging_dir();
    if inner
        .host
        .free_space(&staging)
        .is_some_and(|free| free < total_bytes.saturating_add(clip::STAGING_SPARE))
    {
        return;
    }
    let inner = inner.clone();
    tokio::spawn(async move {
        let name = inner.host.peer_name(&peer);
        let fetched = tokio::time::timeout(
            Duration::from_secs(300),
            fetch_content(&inner, peer, &offer, clip::MAX_KEYPASTE_BYTES, true),
        )
        .await;
        let content = match fetched {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                debug!("input: staging copied files: {}", e.reason.code());
                return;
            }
            Err(_) => return,
        };
        let _one = inner.take_lock.lock().await;
        let still = lock(&inner.promised)
            .as_ref()
            .is_some_and(|p| p.peer == peer && p.offer == offer.id)
            && !used.load(Ordering::SeqCst);
        if !still {
            // Something newer is on the clipboard, or a paste from the promise has
            // begun: what was brought here isn't needed.
            let _ = std::fs::remove_dir_all(staging_of(&inner, peer, &offer));
            return;
        }
        if let Err(e) = deliver(&inner, &name, &offer, content, FetchTo::Clipboard).await {
            debug!("input: staged files not put on the clipboard: {e}");
        }
    });
}

/// Copied files come along whole (0.5.0), up to the Ctrl+V limit, through the
/// transfer engine: they reach the clipboard only once every file is complete.
/// Bigger ones wait for Paste from. (Where this clipboard can't hold a promise.)
fn take_files_from(inner: &Arc<Inner>, peer: EndpointId, offer: &ClipOffer, total_bytes: u64) {
    let name = inner.host.peer_name(&peer);
    if total_bytes > clip::MAX_KEYPASTE_BYTES {
        notice(
            inner,
            format!(
                "The files copied on {name} are too big to bring over by themselves ({}). Right-click a folder and choose Paste from {name}.",
                clip::size_text(total_bytes)
            ),
        );
        return;
    }
    notice_named(
        inner,
        format!("Copying {} from {name}…", clip::describe(&offer.kind)),
        format_args!(
            "Copying {} from {name}…",
            clip::describe_for_log(&offer.kind)
        ),
    );
    let inner = inner.clone();
    tokio::spawn(async move {
        let r = tokio::time::timeout(
            Duration::from_secs(300),
            fetch(&inner, peer, FetchTo::Clipboard, clip::MAX_KEYPASTE_BYTES),
        )
        .await;
        match r {
            Ok(Ok(f)) => notice_named(&inner, f.text, f.log),
            Ok(Err(e)) => notice(&inner, e.message),
            Err(_) => notice(
                &inner,
                format!("Copying the files from {name} took too long."),
            ),
        }
    });
}

async fn serve_fetch(
    inner: &Arc<Inner>,
    peer: EndpointId,
    want: u64,
    mut send: SendStream,
) -> anyhow::Result<()> {
    let cfg = inner.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    let reply = |reason, message: String| FetchReply::Refused { reason, message };
    let answer = if let Err((reason, message)) = inner.host.check(&peer, Use::Clipboard) {
        Err(reply(reason, message))
    } else if !cfg.clipboard {
        Err(reply(
            Refuse::ClipboardOff,
            format!(
                "Share what I copy is off on {}. Turn it on there in Evani.Link's Keyboard & mouse tab.",
                cfg.name
            ),
        ))
    } else {
        match inner.book.own() {
            None => Err(reply(
                Refuse::Gone,
                format!("Nothing has been copied on {} yet.", cfg.name),
            )),
            Some((o, _)) if want != 0 && o.id != want => Err(reply(
                Refuse::Gone,
                format!(
                    "Something newer was copied on {}. Try Paste from again.",
                    cfg.name
                ),
            )),
            Some(x) => Ok(x),
        }
    };
    let (offer, content) = match answer {
        Ok(x) => x,
        Err(r) => {
            write_frame(&mut send, &r, MAX_MSG).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
            return Ok(());
        }
    };
    match content {
        ClipContent::Text(t) => {
            write_frame(
                &mut send,
                &FetchReply::Text {
                    offer: offer.id,
                    len: t.len() as u64,
                },
                MAX_MSG,
            )
            .await?;
            send.write_all(t.as_bytes()).await?;
        }
        ClipContent::Png { png, .. } => {
            write_frame(
                &mut send,
                &FetchReply::Png {
                    offer: offer.id,
                    len: png.len() as u64,
                },
                MAX_MSG,
            )
            .await?;
            send.write_all(&png).await?;
        }
        ClipContent::Rich { text, html, rtf } => {
            let html = html.unwrap_or_default();
            let rtf = rtf.unwrap_or_default();
            write_frame(
                &mut send,
                &FetchReply::Rich {
                    offer: offer.id,
                    text_len: text.len() as u64,
                    html_len: html.len() as u64,
                    rtf_len: rtf.len() as u64,
                },
                MAX_MSG,
            )
            .await?;
            send.write_all(text.as_bytes()).await?;
            send.write_all(html.as_bytes()).await?;
            send.write_all(&rtf).await?;
        }
        ClipContent::Files(paths) => {
            let files = tokio::task::spawn_blocking(move || clip::files_of(&paths)).await?;
            let r = match files {
                Err(m) => reply(Refuse::TooBig, m),
                Ok(files) => match inner.host.send_files(peer, offer.id, files).await {
                    Ok((transfer, count, total_bytes)) => FetchReply::Files {
                        offer: offer.id,
                        transfer,
                        count,
                        total_bytes,
                    },
                    Err(m) => reply(Refuse::Failed, m),
                },
            };
            write_frame(&mut send, &r, MAX_MSG).await?;
        }
    }
    send.finish()?;
    let _ = tokio::time::timeout(Duration::from_secs(30), send.stopped()).await;
    Ok(())
}

async fn fetch(
    inner: &Arc<Inner>,
    peer: EndpointId,
    to: FetchTo,
    max_files_bytes: u64,
) -> Result<Fetched, FetchError> {
    let name = inner.host.peer_name(&peer);
    let Some(offer) = inner.book.offer_of(&peer) else {
        return Err(FetchError::new(
            Refuse::Gone,
            format!(
                "Nothing copied on {name} has reached this computer yet. Copy something there (with Share what I copy on), then try again."
            ),
        ));
    };
    let to_clipboard = matches!(to, FetchTo::Clipboard);
    let content = fetch_content(inner, peer, &offer, max_files_bytes, to_clipboard).await?;
    deliver(inner, &name, &offer, content, to).await
}

/// Where the files of `peer`'s copy `offer` are brought before they go on the
/// clipboard or into a folder.
fn staging_of(inner: &Inner, peer: EndpointId, offer: &ClipOffer) -> PathBuf {
    inner
        .host
        .staging_dir()
        .join(format!("{}-{}", peer.fmt_short(), offer.id))
}

/// Removes the folders of `peer`'s earlier copies from the staging folder, once
/// they are old enough that nothing is being pasted from them any more (the
/// clipboard holds a newer copy by then).
fn clear_old_staging(inner: &Inner, peer: EndpointId, keep: &std::path::Path) {
    let prefix = format!("{}-", peer.fmt_short());
    let Ok(rd) = std::fs::read_dir(inner.host.staging_dir()) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let mine = e.file_name().to_string_lossy().starts_with(&prefix);
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > clip::STAGING_KEPT);
        if mine && old && path != keep && path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Brings what `peer` copied (its copy `offer`) here: text, formatted text and
/// pictures as they are, files whole into the staging folder.
async fn fetch_content(
    inner: &Arc<Inner>,
    peer: EndpointId,
    offer: &ClipOffer,
    max_files_bytes: u64,
    to_clipboard: bool,
) -> Result<ClipContent, FetchError> {
    let name = inner.host.peer_name(&peer);
    let failed = |m: String| FetchError::new(Refuse::Failed, m);
    if let ClipKind::Files {
        count, total_bytes, ..
    } = &offer.kind
    {
        if *count > clip::MAX_FILES {
            return Err(FetchError::new(
                Refuse::TooBig,
                format!(
                    "That's more than {} files. Send them with Send files instead.",
                    clip::MAX_FILES
                ),
            ));
        }
        if *total_bytes > max_files_bytes {
            return Err(FetchError::new(
                Refuse::TooBig,
                format!(
                    "The files copied on {name} are {}, more than this way of pasting takes ({}). {}",
                    clip::size_text(*total_bytes),
                    clip::size_text(max_files_bytes),
                    if to_clipboard {
                        format!("Right-click a folder and choose Paste from {name} instead.")
                    } else {
                        "Send them with Send files instead.".to_string()
                    }
                ),
            ));
        }
    }
    let conn = inner.host.connection(&peer).ok_or_else(|| {
        failed(format!(
            "{name} isn't linked right now. Check that Evani.Link is open on it."
        ))
    })?;
    let staging = staging_of(inner, peer, offer);
    if let ClipKind::Files { total_bytes, .. } = &offer.kind {
        clear_old_staging(inner, peer, &staging);
        let _ = std::fs::remove_dir_all(&staging);
        // Room for the files first: a full drive is said before anything travels.
        if let Some(free) = inner.host.free_space(&staging)
            && free < *total_bytes
        {
            return Err(FetchError::new(
                Refuse::TooBig,
                format!(
                    "There isn't enough free space on this computer for the files copied on {name} ({} needed, {} free).",
                    clip::size_text(*total_bytes),
                    clip::size_text(free)
                ),
            ));
        }
        std::fs::create_dir_all(&staging)
            .map_err(|e| failed(format!("Couldn't make a folder for the files: {e}.")))?;
        inner.host.expect_files(peer, offer.id, staging.clone());
    }
    let io = |e: anyhow::Error| failed(format!("The link to {name} stopped: {e:#}."));
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| io(e.into()))?;
    let _ = send.set_priority(StreamKind::Input.priority());
    send.write_all(&[StreamKind::Input as u8])
        .await
        .map_err(|e| io(e.into()))?;
    write_frame(&mut send, &Open::Fetch { offer: offer.id }, MAX_MSG)
        .await
        .map_err(|e| io(e.into()))?;
    let _ = send.finish();
    let reply: FetchReply =
        tokio::time::timeout(Duration::from_secs(60), read_frame(&mut recv, MAX_MSG))
            .await
            .map_err(|_| failed(format!("{name} didn't answer in time.")))?
            .map_err(|e| io(e.into()))?;
    let content = match reply {
        FetchReply::Refused { reason, message } => {
            if reason == Refuse::Gone {
                inner.book.forget_peer(&peer);
                inner.offers_tx.send_modify(|n| *n += 1);
            }
            return Err(FetchError::new(reason, message));
        }
        FetchReply::Text { len, .. } => {
            let b = read_bytes(&mut recv, len, clip::MAX_TEXT, &name).await?;
            ClipContent::Text(String::from_utf8_lossy(&b).into_owned())
        }
        FetchReply::Png { len, .. } => {
            let png = read_bytes(&mut recv, len, clip::MAX_PNG, &name).await?;
            let (width, height) = match &offer.kind {
                ClipKind::Image { width, height, .. } => (*width, *height),
                _ => (0, 0),
            };
            ClipContent::Png { width, height, png }
        }
        FetchReply::Rich {
            text_len,
            html_len,
            rtf_len,
            ..
        } => {
            let text = read_bytes(&mut recv, text_len, clip::MAX_TEXT, &name).await?;
            let html = read_bytes(&mut recv, html_len, clip::MAX_RICH_PART, &name).await?;
            let rtf = read_bytes(&mut recv, rtf_len, clip::MAX_RICH_PART, &name).await?;
            ClipContent::rich(
                String::from_utf8_lossy(&text).into_owned(),
                (!html.is_empty()).then(|| String::from_utf8_lossy(&html).into_owned()),
                (!rtf.is_empty()).then_some(rtf),
            )
        }
        FetchReply::Files {
            transfer,
            total_bytes,
            ..
        } => {
            if total_bytes > max_files_bytes {
                return Err(FetchError::new(
                    Refuse::TooBig,
                    format!(
                        "Those files are {}, too big to paste this way.",
                        clip::size_text(total_bytes)
                    ),
                ));
            }
            inner
                .host
                .wait_files(peer, offer.id, transfer)
                .await
                .map_err(failed)?;
            // The top-level items of the copy, as they now are in the staging folder.
            let mut tops: Vec<PathBuf> = std::fs::read_dir(&staging)
                .map_err(|e| failed(format!("The files arrived but can't be read: {e}.")))?
                .flatten()
                .map(|e| e.path())
                .collect();
            tops.sort();
            ClipContent::Files(tops)
        }
    };
    Ok(content)
}

async fn read_bytes(
    recv: &mut RecvStream,
    len: u64,
    max: u64,
    name: &str,
) -> Result<Vec<u8>, FetchError> {
    if len > max {
        return Err(FetchError::new(
            Refuse::TooBig,
            format!("That copy is {}, too big to paste.", clip::size_text(len)),
        ));
    }
    let mut buf = vec![0u8; len as usize];
    recv.read_exact(&mut buf).await.map_err(|e| {
        FetchError::new(Refuse::Failed, format!("The link to {name} stopped: {e}."))
    })?;
    Ok(buf)
}

async fn deliver(
    inner: &Arc<Inner>,
    name: &str,
    offer: &ClipOffer,
    content: ClipContent,
    to: FetchTo,
) -> Result<Fetched, FetchError> {
    let failed = |m: String| FetchError::new(Refuse::Failed, m);
    let what = clip::describe(&offer.kind);
    let what_log = clip::describe_for_log(&offer.kind);
    match to {
        FetchTo::Clipboard => {
            // Known as this computer's own before the write, so the watcher never
            // takes it for a copy (a file list's paths differ from the other
            // computer's, so its hash does too).
            inner.book.wrote(offer.hash);
            inner.book.wrote(content.hash());
            let store = inner.sys.clipboard.clone();
            let c = content.clone();
            let count =
                tokio::task::spawn_blocking(move || store.write(&c).map(|()| store.change_count()))
                    .await
                    .map_err(|e| failed(e.to_string()))?
                    .map_err(|e| failed(format!("The clipboard couldn't be set: {e}.")))?;
            inner.book.took(offer, content.hash(), count);
            // Whatever was promised there is replaced (so files brought here for
            // an older promise can never take a newer copy's place).
            *lock(&inner.promised) = None;
            set_clip_why(inner, None);
            Ok(Fetched {
                saved: Vec::new(),
                text: format!("Copied {what} from {name}. Paste it with Ctrl+V."),
                log: format!("Copied {what_log} from {name} onto the clipboard."),
            })
        }
        FetchTo::Folder(dir) => {
            let dir2 = dir.clone();
            let name2 = name.to_string();
            let saved = tokio::task::spawn_blocking(move || -> Result<Vec<PathBuf>, String> {
                std::fs::create_dir_all(&dir2)
                    .map_err(|e| format!("{} can't be used: {e}.", dir2.display()))?;
                let base = clip::safe_name(&format!("Copied from {name2}"));
                match content {
                    ClipContent::Text(t) => {
                        let p = clip::free_name(&dir2, &format!("{base}.txt"));
                        std::fs::write(&p, t.as_bytes())
                            .map_err(|e| format!("Couldn't save {}: {e}.", p.display()))?;
                        Ok(vec![p])
                    }
                    ClipContent::Rich { text, html, .. } => {
                        // The text every program reads; a copy with no plain
                        // text (a web page's part) is saved as the page it is.
                        let (ext, body) = match html {
                            Some(h) if text.is_empty() => ("html", h),
                            _ => ("txt", text),
                        };
                        let p = clip::free_name(&dir2, &format!("{base}.{ext}"));
                        std::fs::write(&p, body.as_bytes())
                            .map_err(|e| format!("Couldn't save {}: {e}.", p.display()))?;
                        Ok(vec![p])
                    }
                    ClipContent::Png { png, .. } => {
                        let p = clip::free_name(&dir2, &format!("{base}.png"));
                        std::fs::write(&p, &png)
                            .map_err(|e| format!("Couldn't save {}: {e}.", p.display()))?;
                        Ok(vec![p])
                    }
                    ClipContent::Files(tops) => {
                        let mut out = Vec::new();
                        for src in tops {
                            let fname = src
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "Copied".into());
                            let dest = clip::free_name(&dir2, &fname);
                            move_item(&src, &dest)
                                .map_err(|e| format!("Couldn't put {fname} in the folder: {e}."))?;
                            out.push(dest);
                        }
                        Ok(out)
                    }
                }
            })
            .await
            .map_err(|e| failed(e.to_string()))?
            .map_err(failed)?;
            let place = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.display().to_string());
            Ok(Fetched {
                saved,
                text: format!("Saved {what} from {name} in {place}."),
                log: format!("Saved {what_log} from {name} into a folder."),
            })
        }
    }
}

/// Moves a file or folder; copies when it is on another drive.
fn move_item(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    if src.is_dir() {
        std::fs::create_dir_all(dest)?;
        for e in std::fs::read_dir(src)?.flatten() {
            move_item(&e.path(), &dest.join(e.file_name()))?;
        }
        std::fs::remove_dir_all(src)
    } else {
        std::fs::copy(src, dest)?;
        std::fs::remove_file(src)
    }
}
