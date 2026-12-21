//! The sharing side: "Share this screen" (off until the owner turns it on), and the
//! answers to the screen streams other computers open.
//!
//! Every stream is checked by the [`Gate`] the agent supplies (paired, trusted, same
//! network) before anything else is read or sent; a computer that fails it gets
//! [`ScreenReply::Refused`] and not one picture.
//!
//! Pictures are made by one loop ([`picture_loop`], with a [`crate::make`] maker)
//! whichever way they travel: on a stream of the link (this file, for computers
//! before 0.4.0) or on a screen connection of their own ([`crate::fast`]).

use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_proto::frame::{read_frame, write_frame};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    capture::{self, Source},
    encode,
    make::{self, Made, MakerInfo, Next},
    proto::*,
    quality::Quality,
};

/// The agent's check of the asking computer: `Ok` when it is paired and trusted
/// and the link is on the home network; else why not, with a plain sentence.
pub type Gate = Arc<dyn Fn(&EndpointId) -> Result<(), (RefuseReason, String)> + Send + Sync>;

/// Whether a computer may watch this screen while "Share this screen" is off:
/// the agent says yes for a computer this one lets use it with its mouse and
/// keyboard over the internet (its full-screen view of this PC, 0.5.0). Asked when
/// the watch starts and every second while it runs.
pub type RemoteViewHook = Arc<dyn Fn(&EndpointId) -> bool + Send + Sync>;

/// Called when a paired computer says it started or stopped sharing.
pub type AnnounceHook = Arc<dyn Fn(EndpointId, ShareStatus) + Send + Sync>;

/// Whether this computer lends what it shares to `peer` (0.6.4, "Allow peripherals"): `Ok`, or
/// the plain sentence why not. Asked when the other computer looks (`Probe`: it hears "not
/// sharing"), when a watch starts and every second while it runs; a watch it no longer lends to
/// ends with `sharing_stopped`. Without a hook every computer the [`Gate`] accepts may watch
/// while sharing is on, as before 0.6.4. A watch by control ([`RemoteViewHook`]) is the input
/// side's own decision and isn't asked here.
pub type LendHook = Arc<dyn Fn(&EndpointId) -> Result<(), String> + Send + Sync>;

/// A stereo side stream for a named, active screen watcher. The agent
/// applies the separate owner consent and stops capture on permission changes.
pub type SoundHook = Arc<dyn Fn(EndpointId, SendStream, RecvStream) + Send + Sync>;

/// The per-computer watch signal on a connection of its own: running, ended quietly (the
/// computer connected again, it was unpaired, its link went away), or no longer lent to it.
pub(crate) const WATCH_RUNNING: u8 = 0;
pub(crate) const WATCH_REPLACED: u8 = 1;
pub(crate) const WATCH_REVOKED: u8 = 2;

/// What a [`ScreenShare`] shares: this computer's screen, or its camera ("Let my other PC
/// use this PC's camera", 0.6.4). It decides the plain sentences the other computer shows,
/// and a camera's extra rules: one watching computer, pictures only on a connection of
/// their own (the home network), and the trust gate asked again every second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShareKind {
    #[default]
    Screen,
    Camera,
}

impl ShareKind {
    /// The word in the log.
    pub(crate) fn log_name(self) -> &'static str {
        match self {
            ShareKind::Screen => "screen",
            ShareKind::Camera => "camera",
        }
    }

    pub(crate) fn not_sharing(self, name: &str) -> String {
        match self {
            ShareKind::Screen => {
                format!("{name} isn't sharing its screen. Turn on \"Share this screen\" on {name}.")
            }
            ShareKind::Camera => format!(
                "{name} doesn't let this PC use its camera. Turn on \"Let my other PC use this PC's camera\" on {name}."
            ),
        }
    }

    pub(crate) fn no_codec(self, name: &str) -> String {
        match self {
            ShareKind::Screen => {
                format!("{name} can't send its screen in a form this viewer shows.")
            }
            ShareKind::Camera => format!("{name} can't send its camera in a form this PC shows."),
        }
    }

    pub(crate) fn full(self, name: &str) -> String {
        match self {
            ShareKind::Screen => {
                format!("{name} already shares its screen with as many computers as it can.")
            }
            ShareKind::Camera => format!("{name}'s camera is in use by another PC."),
        }
    }

    pub(crate) fn cannot_start(self, name: &str, why: &str) -> String {
        match self {
            ShareKind::Screen => format!("{name} can't capture its screen right now: {why}"),
            ShareKind::Camera => format!("{name}'s camera can't be used right now: {why}"),
        }
    }

    pub(crate) fn stopped_working(self, name: &str, why: &str) -> String {
        match self {
            ShareKind::Screen => format!("{name} can't capture its screen any more: {why}"),
            ShareKind::Camera => format!("{name}'s camera stopped: {why}"),
        }
    }

    pub(crate) fn stopped_sharing(self, name: &str) -> String {
        match self {
            ShareKind::Screen => format!("{name} stopped sharing its screen."),
            ShareKind::Camera => format!("{name} switched off camera sharing."),
        }
    }

    /// The refusal for a source that couldn't start: Windows' camera privacy settings are
    /// `Blocked`, another app holding the camera is `Busy` (both said plainly, never worked
    /// around); anything else `CaptureFailed`.
    pub(crate) fn refusal_for(self, why: &str) -> RefuseReason {
        match self {
            ShareKind::Camera if why.contains(capture::CAMERA_BLOCKED) => RefuseReason::Blocked,
            ShareKind::Camera if why.contains(capture::CAMERA_BUSY) => RefuseReason::Busy,
            _ => RefuseReason::CaptureFailed,
        }
    }

    /// Why pictures that were coming end when the source fails.
    pub(crate) fn end_for(self, why: &str) -> EndReason {
        match self {
            ShareKind::Camera if why.contains(capture::CAMERA_BLOCKED) => EndReason::Blocked,
            _ => EndReason::CaptureFailed,
        }
    }
}

/// How this computer shares.
#[derive(Debug, Clone)]
pub struct ShareConfig {
    /// This computer's name as the others show it.
    pub name: String,
    /// The screen, or the test pattern.
    pub source: Source,
    /// The screen or the camera ([`ShareKind`]).
    pub kind: ShareKind,
    /// Computers that may watch at once.
    pub max_watchers: usize,
    /// How long a watch request waits for a link that is only reconnecting before it
    /// is answered `LinkNotReady` ([`crate::fast::LINK_WAIT`]).
    pub link_wait: std::time::Duration,
}

impl ShareConfig {
    pub fn new(name: impl Into<String>, source: Source) -> Self {
        ShareConfig {
            name: name.into(),
            source,
            kind: ShareKind::Screen,
            max_watchers: 3,
            link_wait: crate::fast::LINK_WAIT,
        }
    }

    /// Camera sharing (0.6.4): one watching computer at a time.
    pub fn camera(name: impl Into<String>, source: Source) -> Self {
        ShareConfig {
            kind: ShareKind::Camera,
            max_watchers: 1,
            ..ShareConfig::new(name, source)
        }
    }
}

/// "Share this screen" and the watchers. Cheap to clone.
#[derive(Clone)]
pub struct ScreenShare {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) cfg: ShareConfig,
    pub(crate) gate: Gate,
    sharing: watch::Sender<bool>,
    pub(crate) closing: watch::Sender<bool>,
    watchers: Mutex<Vec<(u64, EndpointId)>>,
    watchers_tx: watch::Sender<usize>,
    next_id: AtomicU64,
    announce: RwLock<Option<AnnounceHook>>,
    sound: RwLock<Option<SoundHook>>,
    home_audio: RwLock<Option<SoundHook>>,
    remote_view: RwLock<Option<RemoteViewHook>>,
    lend: RwLock<Option<LendHook>>,
    last_size: Mutex<Option<(u32, u32)>>,
    /// Best quality, Balanced or Low delay (the Screens tab); new watches use it.
    pub(crate) quality: watch::Sender<Quality>,
    /// The watch each computer has on a screen connection of its own: a new one
    /// from the same computer ends the old one (it reconnected). The signal is one of
    /// `WATCH_RUNNING`, `WATCH_REPLACED` or `WATCH_REVOKED`.
    pub(crate) fast: Mutex<HashMap<EndpointId, (u64, watch::Sender<u8>)>>,
    /// Bumped per computer by [`ScreenShare::end_peer`]: its watches on the link's own
    /// stream end when their computer's count moves.
    link_watch_ends: watch::Sender<HashMap<EndpointId, u64>>,
}

impl std::fmt::Debug for ScreenShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenShare")
            .field("sharing", &self.sharing())
            .field("watchers", &self.watchers().len())
            .finish()
    }
}

/// Takes a watcher off the list when its stream ends.
pub(crate) struct WatcherGuard(Arc<Inner>, pub(crate) u64);

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        let mut w = self.0.watchers.lock().unwrap_or_else(|p| p.into_inner());
        w.retain(|(id, _)| *id != self.1);
        self.0.watchers_tx.send_replace(w.len());
    }
}

impl ScreenShare {
    /// Sharing starts **off**.
    pub fn new(cfg: ShareConfig, gate: Gate) -> ScreenShare {
        ScreenShare {
            inner: Arc::new(Inner {
                cfg,
                gate,
                sharing: watch::Sender::new(false),
                closing: watch::Sender::new(false),
                watchers: Mutex::new(Vec::new()),
                watchers_tx: watch::Sender::new(0),
                next_id: AtomicU64::new(1),
                announce: RwLock::new(None),
                sound: RwLock::new(None),
                home_audio: RwLock::new(None),
                remote_view: RwLock::new(None),
                lend: RwLock::new(None),
                last_size: Mutex::new(None),
                quality: watch::Sender::new(Quality::default()),
                fast: Mutex::new(HashMap::new()),
                link_watch_ends: watch::Sender::new(HashMap::new()),
            }),
        }
    }

    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// Puts a computer on the watchers list; `None` when the list is full.
    pub(crate) fn add_watcher(&self, peer: EndpointId) -> Option<WatcherGuard> {
        let mut w = self
            .inner
            .watchers
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if w.len() >= self.inner.cfg.max_watchers {
            return None;
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        w.push((id, peer));
        self.inner.watchers_tx.send_replace(w.len());
        Some(WatcherGuard(self.inner.clone(), id))
    }

    /// Starts the picture thread for one watch. The first receiver gives the
    /// pictures (at most `queue` wait there), the second says what they will be,
    /// or why the screen can't be captured.
    #[allow(clippy::type_complexity)]
    pub(crate) fn start_pictures(
        &self,
        codec: Codec,
        req: WatchRequest,
        flow: Arc<dyn Flow>,
        queue: usize,
    ) -> std::io::Result<(
        mpsc::Receiver<Out>,
        oneshot::Receiver<Result<MakerInfo, String>>,
    )> {
        let (pic_tx, pic_rx) = mpsc::channel::<Out>(queue);
        let (ready_tx, ready_rx) = oneshot::channel();
        let source = self.inner.cfg.source.clone();
        let quality = self.quality();
        let inner = self.inner.clone();
        std::thread::Builder::new()
            .name("evani-screen".into())
            .spawn(move || {
                picture_loop(
                    source,
                    codec,
                    req,
                    quality,
                    flow,
                    pic_tx,
                    ready_tx,
                    move |w, h| {
                        *inner.last_size.lock().unwrap_or_else(|p| p.into_inner()) = Some((w, h));
                    },
                )
            })?;
        Ok((pic_rx, ready_rx))
    }

    /// The picture quality this computer sends at.
    pub fn quality(&self) -> Quality {
        *self.inner.quality.borrow()
    }

    /// Sets the picture quality. Watchers already watching get it at once: their
    /// pictures restart with a key picture at the new size and rate.
    pub fn set_quality(&self, q: Quality) -> bool {
        self.inner.quality.send_if_modified(|s| {
            let changed = *s != q;
            *s = q;
            changed
        })
    }

    pub fn sharing(&self) -> bool {
        *self.inner.sharing.borrow()
    }

    /// Turns "Share this screen" on or off. Turning it off ends every watcher's
    /// pictures at once. Returns whether it changed.
    pub fn set_sharing(&self, on: bool) -> bool {
        self.inner.sharing.send_if_modified(|s| {
            let changed = *s != on;
            *s = on;
            changed
        })
    }

    /// Follows "Share this screen".
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.inner.sharing.subscribe()
    }

    /// Follows how many computers are watching.
    pub fn subscribe_watchers(&self) -> watch::Receiver<usize> {
        self.inner.watchers_tx.subscribe()
    }

    /// The computers watching now.
    pub fn watchers(&self) -> Vec<EndpointId> {
        self.inner
            .watchers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(_, k)| *k)
            .collect()
    }

    /// What this computer says when asked.
    pub fn status(&self) -> ShareStatus {
        let sharing = self.sharing();
        let size = if sharing {
            (*self
                .inner
                .last_size
                .lock()
                .unwrap_or_else(|p| p.into_inner()))
            .or_else(|| capture::screen_size(&self.inner.cfg.source))
            .unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        ShareStatus {
            sharing,
            name: self.inner.cfg.name.clone(),
            width: size.0,
            height: size.1,
            codecs: if sharing {
                encode::available()
            } else {
                Vec::new()
            },
        }
    }

    /// What this computer says when `peer` asks (0.6.4): [`ScreenShare::status`], but "not
    /// sharing" when it isn't lent to `peer` ([`LendHook`]).
    pub fn status_for(&self, peer: &EndpointId) -> ShareStatus {
        if self.lend_to(peer).is_ok() {
            self.status()
        } else {
            ShareStatus {
                sharing: false,
                name: self.inner.cfg.name.clone(),
                width: 0,
                height: 0,
                codecs: Vec::new(),
            }
        }
    }

    /// Sets who this computer lends to (see [`LendHook`]).
    pub fn on_lend(&self, hook: LendHook) {
        *self.inner.lend.write().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// Whether it is lent to `peer` now (always, without a hook).
    pub(crate) fn lend_to(&self, peer: &EndpointId) -> Result<(), String> {
        let hook = self
            .inner
            .lend
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        match hook {
            Some(h) => h(peer),
            None => Ok(()),
        }
    }

    /// Called with every "I started / stopped sharing" a trusted computer sends.
    pub fn on_announce(&self, hook: AnnounceHook) {
        *self
            .inner
            .announce
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    pub fn on_sound(&self, hook: SoundHook) {
        *self.inner.sound.write().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    pub fn on_home_audio(&self, hook: SoundHook) {
        *self
            .inner
            .home_audio
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// Common pairing, connection and shutdown checks for both sound modes.
    pub fn sound_link_ok(&self, peer: &EndpointId) -> bool {
        self.inner.cfg.kind == ShareKind::Screen
            && !*self.inner.closing.borrow()
            && (self.inner.gate)(peer).is_ok()
    }

    /// A camera grant, input-only view or stale stream cannot authorize sound.
    pub fn may_send_sound(&self, peer: &EndpointId) -> bool {
        let watching = self
            .inner
            .watchers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|(_, key)| key == peer);
        // Gate and lending callbacks may re-enter the product. Hold no locks here.
        watching && self.sharing() && self.sound_link_ok(peer) && self.lend_to(peer).is_ok()
    }

    /// Sets who may watch while sharing is off (see [`RemoteViewHook`]).
    pub fn on_remote_view(&self, hook: RemoteViewHook) {
        *self
            .inner
            .remote_view
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// `peer` may watch now although sharing is off.
    pub(crate) fn remote_view_allowed(&self, peer: &EndpointId) -> bool {
        let hook = self
            .inner
            .remote_view
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        hook.is_some_and(|h| h(peer))
    }

    /// Ends the pictures `peer` gets on a connection of its own, now (it was unpaired, or
    /// its link went away). Returns whether it had any.
    pub fn end_watch(&self, peer: &EndpointId) -> bool {
        let fast = self.inner.fast.lock().unwrap_or_else(|p| p.into_inner());
        match fast.get(peer) {
            Some((_, tx)) => {
                let _ = tx.send(WATCH_REPLACED);
                true
            }
            None => false,
        }
    }

    /// Ends the pictures `peer` gets on a connection of its own now, with `sharing_stopped`
    /// and the [`LendHook`]'s sentence: this computer no longer lends to it (0.6.4, "Allow
    /// peripherals" switched off). The watcher doesn't try again until it is lent again.
    /// Returns whether it had any.
    pub fn revoke(&self, peer: &EndpointId) -> bool {
        let fast = self.inner.fast.lock().unwrap_or_else(|p| p.into_inner());
        match fast.get(peer) {
            Some((_, tx)) => {
                let _ = tx.send(WATCH_REVOKED);
                true
            }
            None => false,
        }
    }

    /// Ends every watch `peer` has now: the pictures on a connection of its own as
    /// [`ScreenShare::end_watch`] ends them, and those on the link's own stream with
    /// [`EndReason::Error`] and "the picture comes back in a moment" (as a change of
    /// picture quality ends them). For the part of Evani.Link serving `peer` stopping
    /// (its module instance stopped or failed). Returns whether it had any.
    pub fn end_peer(&self, peer: &EndpointId) -> bool {
        let fast = self.end_watch(peer);
        let on_link = self.watchers().contains(peer);
        if on_link {
            self.inner
                .link_watch_ends
                .send_modify(|m| *m.entry(*peer).or_default() += 1);
        }
        fast || on_link
    }

    /// Screen or camera.
    pub fn kind(&self) -> ShareKind {
        self.inner.cfg.kind
    }

    /// Ends every watcher's pictures ("Evani.Link is closing").
    pub fn close(&self) {
        self.inner.closing.send_replace(true);
        self.set_sharing(false);
    }

    /// Answers one screen stream another computer opened (its first byte, the
    /// stream kind, was already read). Returns at once; the work runs in a task.
    pub fn handle(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.serve(peer, send, recv).await {
                tracing::debug!("screen stream from {}: {e:#}", peer.fmt_short());
            }
        });
    }

    async fn serve(
        &self,
        peer: EndpointId,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> anyhow::Result<()> {
        let req: ScreenRequest =
            tokio::time::timeout(Duration::from_secs(10), read_frame(&mut recv, MAX_MSG)).await??;
        // The gate comes first: an untrusted computer learns nothing more.
        let gated = if matches!(req, ScreenRequest::Watch(_)) {
            self.wait_for_gate(&peer).await
        } else {
            (self.inner.gate)(&peer)
        };
        if let Err((reason, message)) = gated {
            tracing::info!(
                "screen: refused {} ({reason:?}): {message}",
                peer.fmt_short()
            );
            if !matches!(req, ScreenRequest::Announce(_)) {
                write_frame(
                    &mut send,
                    &ScreenReply::Refused { reason, message },
                    MAX_MSG,
                )
                .await?;
            }
            let _ = send.finish();
            return Ok(());
        }
        match req {
            ScreenRequest::HomeAudio => {
                let hook = self
                    .inner
                    .home_audio
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                if let Some(hook) = hook
                    && self.sound_link_ok(&peer)
                {
                    hook(peer, send, recv);
                }
                Ok(())
            }
            ScreenRequest::Sound => {
                let hook = self
                    .inner
                    .sound
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                if let Some(hook) = hook
                    && self.sound_link_ok(&peer)
                {
                    hook(peer, send, recv);
                } else {
                    crate::sound::send(&mut send, &crate::sound::Sound::Ended).await?;
                    let _ = send.finish();
                }
                Ok(())
            }
            ScreenRequest::Announce(st) => {
                let hook = self
                    .inner
                    .announce
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                if let Some(h) = hook {
                    h(peer, st);
                }
                let _ = send.finish();
                Ok(())
            }
            ScreenRequest::Probe => {
                let status = self.status_for(&peer);
                write_frame(&mut send, &ScreenReply::Status(status), MAX_MSG).await?;
                let _ = send.finish();
                Ok(())
            }
            // A camera's pictures go only on a connection of their own, on the home
            // network; never on the link's own stream.
            ScreenRequest::Watch(_) if self.inner.cfg.kind == ShareKind::Camera => {
                let r = ScreenReply::Refused {
                    reason: RefuseReason::NotSameNetwork,
                    message: format!(
                        "{}'s camera works only when both PCs are on the same home network.",
                        self.inner.cfg.name
                    ),
                };
                write_frame(&mut send, &r, MAX_MSG).await?;
                let _ = send.finish();
                Ok(())
            }
            ScreenRequest::Watch(w) => self.serve_watch(peer, w.clamped(), send, recv).await,
        }
    }

    async fn serve_watch(
        &self,
        peer: EndpointId,
        req: WatchRequest,
        mut send: SendStream,
        recv: RecvStream,
    ) -> anyhow::Result<()> {
        let refuse =
            |reason: RefuseReason, message: String| ScreenReply::Refused { reason, message };
        let name = &self.inner.cfg.name;
        // A computer using this one over the internet sees it while sharing is off.
        let by_control = !self.sharing() && self.remote_view_allowed(&peer);
        if !self.sharing() && !by_control {
            let r = refuse(
                RefuseReason::NotSharing,
                format!(
                    "{name} isn't sharing its screen. Turn on \"Share this screen\" on {name}."
                ),
            );
            write_frame(&mut send, &r, MAX_MSG).await?;
            let _ = send.finish();
            return Ok(());
        }
        if !by_control && let Err(message) = self.lend_to(&peer) {
            let r = refuse(RefuseReason::NotSharing, message);
            write_frame(&mut send, &r, MAX_MSG).await?;
            let _ = send.finish();
            return Ok(());
        }
        let Some(codec) = encode::choose(&req.codecs) else {
            let r = refuse(
                RefuseReason::NoCodec,
                format!("{name} can't send its screen in a form this viewer shows."),
            );
            write_frame(&mut send, &r, MAX_MSG).await?;
            let _ = send.finish();
            return Ok(());
        };
        let Some(_guard) = self.add_watcher(peer) else {
            let r = refuse(
                RefuseReason::Busy,
                format!("{name} already shares its screen with as many computers as it can."),
            );
            write_frame(&mut send, &r, MAX_MSG).await?;
            let _ = send.finish();
            return Ok(());
        };
        // Asked again now it is on the list (a switch turned off meanwhile, 0.6.4).
        if !by_control && let Err(message) = self.lend_to(&peer) {
            let r = refuse(RefuseReason::NotSharing, message);
            write_frame(&mut send, &r, MAX_MSG).await?;
            let _ = send.finish();
            return Ok(());
        }
        let _ = send.set_priority(link_proto::StreamKind::Screen.priority());

        // Pictures are made on their own thread; the stream waits for them here.
        let ctl = Arc::new(Ctl::default());
        let (mut pic_rx, ready_rx) = self.start_pictures(codec, req.clone(), ctl.clone(), 1)?;
        let _stop_on_exit = StopOnDrop(ctl.clone());
        let started = match ready_rx.await {
            Ok(Ok(i)) => ScreenReply::Started {
                codec: i.codec,
                width: i.width,
                height: i.height,
                fps: i.fps,
                codec_string: i.codec_string,
            },
            Ok(Err(why)) => {
                let r = refuse(
                    RefuseReason::CaptureFailed,
                    format!("{name} can't capture its screen right now: {why}"),
                );
                write_frame(&mut send, &r, MAX_MSG).await?;
                let _ = send.finish();
                return Ok(());
            }
            Err(_) => anyhow::bail!("the picture thread stopped"),
        };
        tracing::info!(
            "screen: {} is watching ({}, up to {} fps)",
            peer.fmt_short(),
            codec.name(),
            req.max_fps
        );
        write_frame(&mut send, &started, MAX_MSG).await?;

        // The watcher's acknowledgements, read on their own task (reads aren't
        // safe to cancel half way).
        let (msg_tx, mut msg_rx) = mpsc::channel::<WatcherMsg>(16);
        let reader = tokio::spawn(async move {
            let mut recv = recv;
            while let Ok(m) = read_frame::<_, WatcherMsg>(&mut recv, MAX_MSG).await {
                if msg_tx.send(m).await.is_err() {
                    break;
                }
            }
        });
        let _abort_reader = AbortOnDrop(reader);

        let mut sharing = self.subscribe();
        let mut closing = self.inner.closing.subscribe();
        let mut quality = self.inner.quality.subscribe();
        quality.mark_unchanged();
        let mut ends = self.inner.link_watch_ends.subscribe();
        let ended_at = ends.borrow().get(&peer).copied().unwrap_or(0);
        let mut lend_tick = tokio::time::interval(Duration::from_secs(1));
        lend_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let end = loop {
            tokio::select! {
                out = pic_rx.recv() => match out {
                    Some(Out::Picture(p, data)) => {
                        let h = FrameHeader {
                            seq: p.seq,
                            key: p.key,
                            pts_us: p.pts_us,
                            captured_unix_ms: p.captured_unix_us / 1000,
                            width: p.width,
                            height: p.height,
                            len: data.len() as u32,
                        };
                        write_frame(&mut send, &ScreenReply::Frame(h), MAX_MSG).await?;
                        send.write_all(&data).await?;
                    }
                    Some(Out::Failed(why)) => break (EndReason::CaptureFailed, format!("{name} can't capture its screen any more: {why}")),
                    Some(Out::Restart(why)) => break (EndReason::Error, format!("{name}: {why}; the picture comes back in a moment.")),
                    None => break (EndReason::Error, format!("{name} stopped sending pictures.")),
                },
                m = msg_rx.recv() => match m {
                    Some(WatcherMsg::Ack { .. }) => ctl.ack(),
                    Some(WatcherMsg::KeyPicture) => ctl.want_key(),
                    Some(WatcherMsg::Stop) | None => {
                        tracing::info!("screen: {} stopped watching", peer.fmt_short());
                        let _ = send.finish();
                        return Ok(());
                    }
                },
                _ = async {
                    if by_control {
                        // Ends when this computer no longer lets it in.
                        loop {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            if !self.remote_view_allowed(&peer) { break }
                        }
                    } else {
                        let _ = sharing.wait_for(|on| !on).await;
                    }
                } => break (EndReason::SharingStopped, format!("{name} stopped sharing its screen.")),
                _ = async { let _ = closing.wait_for(|c| *c).await; } => break (EndReason::Closing, format!("Evani.Link on {name} is closing.")),
                // A new quality: this watch ends and the viewer opens a new one at once
                // (the size and rate are settled when a watch starts).
                Ok(()) = quality.changed() => break (EndReason::Error, format!("{name} changed its picture quality; the picture comes back in a moment.")),
                // The part of Evani.Link serving this computer stopped (`end_peer`).
                _ = async { let _ = ends.wait_for(|m| m.get(&peer).copied().unwrap_or(0) != ended_at).await; } => break (EndReason::Error, format!("{name} stopped these pictures for a moment; the picture comes back in a moment.")),
                _ = lend_tick.tick() => {
                    if !by_control && let Err(message) = self.lend_to(&peer) {
                        break (EndReason::SharingStopped, message);
                    }
                }
            }
        };
        ctl.stop();
        tracing::info!("screen: pictures to {} ended: {}", peer.fmt_short(), end.1);
        let _ = write_frame(
            &mut send,
            &ScreenReply::Ended {
                reason: end.0,
                message: end.1,
            },
            MAX_MSG,
        )
        .await;
        let _ = send.finish();
        // Let the last bytes leave before the stream is dropped.
        let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
        Ok(())
    }
}

pub(crate) struct AbortOnDrop(pub(crate) tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) struct StopOnDrop(pub(crate) Arc<dyn Flow>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// What the picture thread hands to the stream.
pub(crate) enum Out {
    Picture(PicOut, Vec<u8>),
    /// The screen can't be captured any more.
    Failed(String),
    /// This watch must start again (the screen changed size, the card's encoder was
    /// lost); the words say why.
    Restart(String),
}

/// One picture's details as the picture thread knows them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PicOut {
    /// 1, 2, 3 ... in making order.
    pub seq: u64,
    /// The place [`Flow::turn`] gave for it.
    pub ticket: u64,
    pub key: bool,
    pub pts_us: u64,
    pub captured_unix_us: u64,
    pub capture_us: u32,
    pub encode_us: u32,
    pub width: u32,
    pub height: u32,
    pub repeat: bool,
    /// Turns without a picture because the network was behind, so far.
    pub skipped: u32,
}

/// What the network says before each picture.
pub(crate) enum Turn {
    /// Make one: with this place, as a key picture or not, at this quality step.
    Go {
        ticket: u64,
        key: bool,
        step: usize,
    },
    /// The network is behind: no picture this turn.
    Skip,
    Stop,
}

/// Flow control between a stream and its picture thread.
pub(crate) trait Flow: Send + Sync + 'static {
    /// Called before each picture; may wait a moment for room.
    fn turn(&self, interval: Duration) -> Turn;
    /// A place given by [`Flow::turn`] was not used (no picture was made).
    fn unused(&self, ticket: u64);
    fn stop(&self);
    fn stopped(&self) -> bool;
}

/// Flow control of the in-link protocol: at most [`MAX_IN_FLIGHT`] pictures unanswered.
#[derive(Default)]
struct Ctl {
    m: Mutex<CtlState>,
    cv: Condvar,
    adapt: Mutex<Adapt>,
}

#[derive(Default)]
struct CtlState {
    in_flight: u32,
    key: bool,
    stop: bool,
}

impl Ctl {
    fn lock(&self) -> std::sync::MutexGuard<'_, CtlState> {
        self.m.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Waits until fewer than [`MAX_IN_FLIGHT`] pictures are unanswered, takes a
    /// place, and says how long it waited and whether a key picture is wanted.
    /// `None`: stop.
    fn acquire(&self) -> Option<(Duration, bool)> {
        let start = Instant::now();
        let mut s = self.lock();
        while s.in_flight >= MAX_IN_FLIGHT && !s.stop {
            s = self
                .cv
                .wait_timeout(s, Duration::from_millis(250))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        if s.stop {
            return None;
        }
        s.in_flight += 1;
        let key = std::mem::take(&mut s.key);
        Some((start.elapsed(), key))
    }

    /// A place taken by [`Ctl::acquire`] was not used (the picture was skipped).
    fn release(&self) {
        let mut s = self.lock();
        s.in_flight = s.in_flight.saturating_sub(1);
        self.cv.notify_all();
    }

    fn ack(&self) {
        self.release();
    }

    fn want_key(&self) {
        self.lock().key = true;
    }
}

impl Flow for Ctl {
    fn turn(&self, interval: Duration) -> Turn {
        let Some((waited, key)) = self.acquire() else {
            return Turn::Stop;
        };
        let mut a = self.adapt.lock().unwrap_or_else(|p| p.into_inner());
        a.record(waited, interval);
        Turn::Go {
            ticket: 0,
            key,
            step: a.step,
        }
    }

    fn unused(&self, _ticket: u64) {
        self.release();
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.cv.notify_all();
    }

    fn stopped(&self) -> bool {
        self.lock().stop
    }
}

/// Lowers quality when pictures wait for the link or the viewer, raises it again
/// when they don't.
struct Adapt {
    step: usize,
    window_start: Instant,
    waited: Duration,
    frames: u32,
    calm_since: Instant,
    last_change: Instant,
}

impl Default for Adapt {
    fn default() -> Adapt {
        Adapt::new()
    }
}

impl Adapt {
    fn new() -> Adapt {
        let now = Instant::now();
        Adapt {
            step: 0,
            window_start: now,
            waited: Duration::ZERO,
            frames: 0,
            calm_since: now,
            last_change: now,
        }
    }

    /// Records one picture's wait; returns a new step when it should change.
    fn record(&mut self, waited: Duration, interval: Duration) -> Option<usize> {
        self.waited += waited;
        self.frames += 1;
        let now = Instant::now();
        if now - self.window_start < Duration::from_secs(1) {
            return None;
        }
        let avg = self.waited / self.frames.max(1);
        self.window_start = now;
        self.waited = Duration::ZERO;
        self.frames = 0;
        let slow = avg > interval / 2;
        if !slow && avg > interval / 8 {
            self.calm_since = now;
        }
        if slow {
            self.calm_since = now;
            if self.step + 1 < encode::STEPS && now - self.last_change >= Duration::from_secs(2) {
                self.step += 1;
                self.last_change = now;
                return Some(self.step);
            }
        } else if self.step > 0
            && now - self.calm_since >= Duration::from_secs(5)
            && now - self.last_change >= Duration::from_secs(5)
        {
            self.step -= 1;
            self.last_change = now;
            self.calm_since = now;
            return Some(self.step);
        }
        None
    }
}

/// While the real screen is shared, the picture thread runs ahead of a game's own
/// threads (its work is a few milliseconds a picture). Test sources never ask.
#[cfg(windows)]
fn picture_thread_first() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    // SAFETY: a plain Win32 call on this thread's own pseudo-handle.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    // Never in efficiency mode either: it holds the desktop-duplication frame, and a
    // starved holder is what a busy PC must never get (link-qos).
    link_qos::keep_thread_quick(link_qos::Role::Capture);
}

#[cfg(not(windows))]
fn picture_thread_first() {}

fn micros(d: Duration) -> u32 {
    d.as_micros().min(u32::MAX as u128) as u32
}

/// The picture thread: ask the network, keep the rhythm, make a picture, hand it over.
#[allow(clippy::too_many_arguments)]
pub(crate) fn picture_loop(
    source: Source,
    codec: Codec,
    req: WatchRequest,
    quality: Quality,
    flow: Arc<dyn Flow>,
    out: mpsc::Sender<Out>,
    ready: oneshot::Sender<Result<MakerInfo, String>>,
    size_seen: impl Fn(u32, u32),
) {
    let mut maker = match make::open(&source, codec, &req, quality) {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(format!("{e:#}")));
            return;
        }
    };
    let info = maker.info().clone();
    size_seen(info.screen.0, info.screen.1);
    tracing::info!(
        "screen: capturing with {} ({}x{}), sending {} {}x{} at {} ({}, {})",
        info.capture,
        info.screen.0,
        info.screen.1,
        codec.name(),
        info.width,
        info.height,
        info.fps,
        quality.name(),
        info.encoder
    );
    if ready.send(Ok(info.clone())).is_err() {
        return;
    }
    if source == Source::Screen {
        picture_thread_first();
    }
    // Only for the real screen: a test picture never touches the Wi-Fi adapter.
    let _wifi = (source == Source::Screen).then(crate::wifi::Streaming::new);
    let interval = Duration::from_secs_f64(1.0 / info.fps as f64);
    let t0 = Instant::now();
    // When the next picture is due: one interval after the last was, so the rate is
    // exact; never bunched up after a late one.
    let mut due = Instant::now();
    let mut seq = 0u64;
    let mut step = 0usize;
    let mut skipped = 0u32;
    let mut want_key = true;
    let mut last_good = Instant::now();
    let mut stats = Stats::new();
    loop {
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if flow.stopped() {
            break;
        }
        let ticket = match flow.turn(interval) {
            Turn::Stop => break,
            Turn::Skip => {
                skipped = skipped.saturating_add(1);
                stats.skipped += 1;
                due = (due + interval).max(Instant::now());
                continue;
            }
            Turn::Go {
                ticket,
                key,
                step: wanted,
            } => {
                want_key |= key;
                if wanted != step {
                    step = wanted;
                    tracing::info!("screen: quality step {step}");
                    maker.set_step(step);
                }
                ticket
            }
        };
        // A new screen picture is taken the moment it shows; when none comes within
        // one more interval, the last one goes again (a still screen keeps a rhythm).
        let wait = (due + interval).saturating_duration_since(Instant::now());
        let made = match maker.next(wait, want_key) {
            Ok(Next::Picture(m)) => m,
            Ok(Next::Nothing) => {
                // The encoder kept it (and remembers a wanted key picture itself).
                want_key = false;
                flow.unused(ticket);
                due = (due + interval).max(Instant::now());
                continue;
            }
            Ok(Next::Restart(why)) => {
                flow.unused(ticket);
                let _ = out.blocking_send(Out::Restart(why));
                flow.stop();
                break;
            }
            Err(e) => {
                flow.unused(ticket);
                if last_good.elapsed() > Duration::from_secs(10) {
                    let _ = out.blocking_send(Out::Failed(format!("{e:#}")));
                    flow.stop();
                    break;
                }
                // A secure desktop or a mode change: try again shortly.
                std::thread::sleep(Duration::from_millis(100));
                due = Instant::now();
                continue;
            }
        };
        let made_at = Instant::now();
        last_good = made_at;
        want_key = false;
        seq += 1;
        stats.record(&made);
        let pic = PicOut {
            seq,
            ticket,
            key: made.key,
            pts_us: t0.elapsed().as_micros() as u64,
            captured_unix_us: made.captured_unix_us,
            capture_us: micros(made.capture),
            encode_us: micros(made.encode),
            width: info.width,
            height: info.height,
            repeat: made.repeat,
            skipped,
        };
        if out.blocking_send(Out::Picture(pic, made.data)).is_err() {
            flow.stop();
            break;
        }
        due = (due + interval).max(made_at + interval * 3 / 4);
    }
}

/// Every 5 s, one log line with where a picture's time goes on this computer.
struct Stats {
    since: Instant,
    n: u32,
    repeats: u32,
    skipped: u32,
    capture: Duration,
    encode: Duration,
}

impl Stats {
    fn new() -> Stats {
        Stats {
            since: Instant::now(),
            n: 0,
            repeats: 0,
            skipped: 0,
            capture: Duration::ZERO,
            encode: Duration::ZERO,
        }
    }

    fn record(&mut self, made: &Made) {
        self.n += 1;
        self.repeats += made.repeat as u32;
        self.capture += made.capture;
        self.encode += made.encode;
        let secs = self.since.elapsed().as_secs_f64();
        if secs >= 5.0 {
            let n = self.n.max(1) as f64;
            tracing::info!(
                "screen: {:.1} pictures a second made ({} of them repeats of a still screen, {} turns skipped for the network); capture {:.1} ms, encode {:.1} ms (averages)",
                self.n as f64 / secs,
                self.repeats,
                self.skipped,
                self.capture.as_secs_f64() * 1000.0 / n,
                self.encode.as_secs_f64() * 1000.0 / n,
            );
            *self = Stats::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate_all() -> Gate {
        Arc::new(|_| Ok(()))
    }

    #[test]
    fn sharing_starts_off() {
        let s = ScreenShare::new(
            ShareConfig::new(
                "PC",
                Source::TestPattern {
                    width: 64,
                    height: 64,
                },
            ),
            gate_all(),
        );
        assert!(!s.sharing());
        let st = s.status();
        assert!(!st.sharing);
        assert!(st.codecs.is_empty());
        assert!(s.set_sharing(true));
        assert!(!s.set_sharing(true));
        assert!(s.status().sharing);
        assert_eq!(s.status().width, 64);
    }

    #[test]
    fn flow_control_holds_at_two_pictures() {
        let c = Arc::new(Ctl::default());
        assert!(c.acquire().is_some());
        assert!(c.acquire().is_some());
        // A third picture must wait for an answer. Checked on state, not on how long
        // it waited: on a busy PC the thread may start late, so a measured wait says
        // nothing (it once read 97 ms after a 150 ms hold).
        let c2 = c.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let _ = tx.send(c2.acquire().map(|(w, _)| w));
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "a third picture went out with two unanswered"
        );
        assert_eq!(c.lock().in_flight, 2, "nothing more was taken");
        c.ack();
        let got = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the answer lets the third picture go");
        assert!(got.is_some(), "not stopped");
        assert_eq!(c.lock().in_flight, 2, "the answered place was taken again");
        t.join().unwrap();
        c.stop();
        assert!(c.acquire().is_none());
    }

    #[test]
    fn adapt_steps_down_when_pictures_wait() {
        let mut a = Adapt::new();
        a.last_change -= Duration::from_secs(10);
        a.window_start -= Duration::from_secs(2);
        let i = Duration::from_millis(33);
        assert_eq!(a.record(Duration::from_millis(30), i), Some(1));
    }
}
