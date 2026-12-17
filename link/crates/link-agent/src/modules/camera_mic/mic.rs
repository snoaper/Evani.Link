//! Microphone sharing in the agent (0.6.4; `link/docs/API.md` section 12): a paired PC on the
//! home network listens to this PC's microphone inside Evani.App (dictation, calls inside
//! Evani), with no driver. The sound itself is `link-audio`'s.
//!
//! Rules (the camera's, in the microphone's words):
//! - Lent only to the paired PCs "Allow peripherals" is on for (`peripherals.rs`), from the
//!   agent's start. `PUT /v1/mic` false is the lending PC's Stop; it ends the sound at once.
//! - A microphone stream is answered only for a paired, trusted PC whose link is ready on the
//!   home network (this network or this computer): never over the internet or a relay. The
//!   check comes before anything is read, and again every second while sound goes.
//! - The microphone is opened only while someone listens, and closed the moment they stop.
//! - On the listening PC one feed per PC is shared by every reader of
//!   `GET /v1/mic/sources/{id}/stream`; closing the last reader closes the other PC's
//!   microphone. A feed that drops for a passing reason says `stalled` every second and tries
//!   again for up to 30 seconds.
//! - Windows' microphone privacy settings stay in charge: a refusal is said plainly, never
//!   worked around. Nothing is recorded or saved on either PC.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use iroh::EndpointId;
use link_api::{self as api, ApiError, ApiResult, Event};
use link_audio::{
    ListenError, ListenEvent, ListenRequest, Listening, MicConfig, MicProbe, MicShare, MicSource,
    MicStatus,
};
use link_core::{
    handshake::LinkState,
    node::{Node, PeerStatus},
};
use link_screen::{EndReason, Gate, PathCheck, RefuseReason};
use link_trust::paired::PairedList;
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info};

use crate::product::{Product, camera, convert, screen};

/// Test hook: `tone` (or `tone:<hz>`) lends a sine tone instead of this PC's microphone, so
/// tests never open a real microphone.
pub const TEST_MIC_ENV: &str = "EVANI_LINK_TEST_MIC";

/// How long a feed that dropped for a passing reason tries again.
const FEED_RETRY_FOR: Duration = Duration::from_secs(30);

/// Records that may wait for a slow reader before the oldest are lost (half a second).
const FEED_BUFFER: usize = 25;

const MIC: &str = "The microphone";

const ONLY_PAIRED: &str = "Only your paired PCs can use this microphone.";

/// The microphone, or the test tone ([`TEST_MIC_ENV`]).
pub(crate) fn source_from_hook(v: Option<&str>) -> MicSource {
    match v.map(str::trim) {
        Some(v) if v.starts_with("tone") => {
            let hz = v
                .strip_prefix("tone:")
                .and_then(|h| h.trim().parse().ok())
                .unwrap_or(440);
            MicSource::TestTone { hz }
        }
        _ => MicSource::Microphone,
    }
}

/// The microphone share for this PC (not lent until the switch says so).
pub(crate) fn new_share(name: &str, gate: Gate) -> MicShare {
    let source = source_from_hook(std::env::var(TEST_MIC_ENV).ok().as_deref());
    if !source.is_microphone() {
        info!("Microphone sharing uses a test tone ({TEST_MIC_ENV}).");
    }
    MicShare::new(MicConfig::new(name, source), gate)
}

/// A microphone connection's own path must be direct and on the home network.
pub(crate) fn path_check() -> PathCheck {
    camera::home_path_check(MIC)
}

/// The trust gate for microphone streams: on the paired list (and the list is trusted),
/// linked, and on the home network.
pub(crate) fn gate(paired: Arc<Mutex<PairedList>>, node: Node) -> Gate {
    Arc::new(move |peer: &EndpointId| {
        let trusted = {
            let list = paired.lock().unwrap_or_else(|p| p.into_inner());
            list.refusal().is_none() && list.contains(peer)
        };
        if !trusted {
            return Err((RefuseReason::NotPaired, ONLY_PAIRED.to_string()));
        }
        match node.peer(peer) {
            Some(st) => camera::home_verdict(MIC, &st.name, st.state, &st.path),
            None => Err((RefuseReason::NotPaired, ONLY_PAIRED.to_string())),
        }
    })
}

/// What the other PCs said about their microphones.
#[derive(Default)]
pub(crate) struct SeenMics {
    map: Mutex<HashMap<EndpointId, MicStatus>>,
}

impl SeenMics {
    fn set(&self, peer: EndpointId, st: MicStatus) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(peer, st);
    }

    fn forget(&self, peer: &EndpointId) -> bool {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(peer)
            .is_some_and(|s| s.sharing)
    }

    fn sharing(&self) -> Vec<(EndpointId, MicStatus)> {
        let mut v: Vec<_> = self
            .map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(_, s)| s.sharing)
            .map(|(k, s)| (*k, s.clone()))
            .collect();
        v.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        v
    }
}

// ---------------------------------------------------------------------------
// The PC that listens: one feed per other PC, any number of readers
// ---------------------------------------------------------------------------

/// One record of a feed, as the local API sends it.
#[derive(Clone)]
struct Rec {
    bytes: Bytes,
    /// A sound record (its gap flag can be set for a reader that fell behind).
    audio: bool,
}

/// One other PC's microphone being listened to here.
struct Feed {
    id: u64,
    tx: broadcast::Sender<Rec>,
    /// The `started` record, sent first to every reader.
    started: Bytes,
    readers: usize,
    stop: watch::Sender<bool>,
}

/// The feeds, by the PC listened to.
#[derive(Default)]
pub(crate) struct Feeds {
    map: Mutex<HashMap<EndpointId, Feed>>,
    /// One feed is made at a time (so two readers never open two connections).
    making: tokio::sync::Mutex<()>,
    next: AtomicU64,
}

impl Feeds {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<EndpointId, Feed>> {
        self.map.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A new reader of `peer`'s running feed, if there is one.
    fn join(&self, peer: &EndpointId) -> Option<(u64, broadcast::Receiver<Rec>, Bytes)> {
        let mut map = self.map();
        let f = map.get_mut(peer)?;
        f.readers += 1;
        Some((f.id, f.tx.subscribe(), f.started.clone()))
    }

    /// A reader left: the last one stops the feed (the other PC closes its microphone).
    fn leave(&self, peer: &EndpointId, id: u64) {
        let mut map = self.map();
        let last = match map.get_mut(peer) {
            Some(f) if f.id == id => {
                f.readers = f.readers.saturating_sub(1);
                f.readers == 0
            }
            _ => false,
        };
        if last && let Some(f) = map.remove(peer) {
            f.stop.send_replace(true);
            info!("Nobody here listens to that PC's microphone any more; it is let go.");
        }
    }

    /// The feed ended by itself: forgotten (its readers see the end).
    fn ended(&self, peer: &EndpointId, id: u64) {
        let mut map = self.map();
        if map.get(peer).is_some_and(|f| f.id == id) {
            map.remove(peer);
        }
    }

    /// Ends `peer`'s feed (or every feed) now.
    fn stop(&self, peer: Option<&EndpointId>) {
        let mut map = self.map();
        let keys: Vec<EndpointId> = map
            .keys()
            .filter(|k| peer.is_none_or(|p| p == *k))
            .copied()
            .collect();
        for k in keys {
            if let Some(f) = map.remove(&k) {
                f.stop.send_replace(true);
            }
        }
    }
}

fn json(v: serde_json::Value) -> Rec {
    Rec {
        bytes: Bytes::from(api::screen::json_record(&v)),
        audio: false,
    }
}

fn ended_rec(reason: EndReason, message: &str) -> Rec {
    json(serde_json::json!({"type": "ended", "reason": reason.name(), "message": message}))
}

/// A refusal as the local API's error.
fn listen_error(name: &str, e: ListenError) -> ApiError {
    match e {
        ListenError::Refused {
            reason: RefuseReason::LinkNotReady,
            message,
        } => ApiError::link_not_ready(message),
        ListenError::Refused { message, .. } => ApiError::conflict("conflict", message),
        ListenError::Failed(e) => ApiError::unavailable(format!(
            "{name}'s microphone can't be reached right now ({e})."
        )),
    }
}

async fn open_listening(node: &Node, peer: &EndpointId) -> Result<Listening, ListenError> {
    let conn = node
        .dial_audio(peer)
        .await
        .map_err(|e| ListenError::Failed(format!("{e:#}")))?;
    link_audio::listen(conn, &ListenRequest::default()).await
}

/// One feed's life: sound to every reader until it ends; a passing drop is tried again for
/// up to [`FEED_RETRY_FOR`] with `stalled` every second.
async fn run_feed(
    me: Weak<Product>,
    peer: EndpointId,
    id: u64,
    name: String,
    mut listening: Listening,
    tx: broadcast::Sender<Rec>,
    mut stop: watch::Receiver<bool>,
) {
    let finish = |rec: Option<Rec>| {
        if let Some(r) = rec {
            let _ = tx.send(r);
        }
        if let Some(p) = me.upgrade() {
            p.mic_feeds.ended(&peer, id);
            p.publish_mic();
        }
    };
    loop {
        let end = loop {
            tokio::select! {
                ev = listening.next() => match ev {
                    Some(ListenEvent::Chunk(c)) => {
                        let rec = api::mic::audio_record(c.gap, c.seq, c.pts_us, c.captured_unix_ms, &c.data);
                        let _ = tx.send(Rec { bytes: Bytes::from(rec), audio: true });
                    }
                    Some(ListenEvent::Ended { reason, message }) => break Some((reason, message)),
                    None => break None,
                },
                _ = stop.changed() => {
                    listening.stop().await;
                    return;
                }
            }
        };
        drop(listening);
        match end {
            // An answer about the other PC's settings or microphone: the end.
            Some((reason, message)) if reason != EndReason::Error => {
                info!("{name}'s microphone: {message}");
                if reason == EndReason::SharingStopped
                    && let Some(p) = me.upgrade()
                {
                    p.mic_seen.forget(&peer);
                }
                return finish(Some(ended_rec(reason, &message)));
            }
            other => {
                if let Some((_, m)) = &other {
                    debug!("{name}'s microphone dropped: {m}");
                }
            }
        }
        // A passing drop: try again, saying `stalled` every second.
        let began = Instant::now();
        listening = loop {
            let waited_ms = began.elapsed().as_millis() as u64;
            let _ = tx.send(json(
                serde_json::json!({"type": "stalled", "waited_ms": waited_ms}),
            ));
            if began.elapsed() >= FEED_RETRY_FOR {
                return finish(Some(ended_rec(
                    EndReason::Error,
                    &format!("{name}'s microphone can't be reached right now."),
                )));
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = stop.changed() => return,
            }
            let Some(node) = me.upgrade().map(|p| p.node.clone()) else {
                return;
            };
            let opened = tokio::select! {
                r = tokio::time::timeout(Duration::from_secs(10), open_listening(&node, &peer)) => r,
                _ = stop.changed() => return,
            };
            match opened {
                Ok(Ok(l)) => break l,
                Ok(Err(ListenError::Refused { reason, message })) if !reason.is_retryable() => {
                    let end = match reason {
                        RefuseReason::Blocked => EndReason::Blocked,
                        RefuseReason::CaptureFailed => EndReason::CaptureFailed,
                        _ => EndReason::SharingStopped,
                    };
                    return finish(Some(ended_rec(end, &message)));
                }
                _ => {}
            }
        };
        info!("{name}'s microphone is back.");
        let _ = tx.send(json(serde_json::json!({"type": "resumed"})));
    }
}

/// One reader: the `started` record, then the feed's records; a reader that falls behind
/// loses the oldest, and the next sound record says so (its gap flag).
async fn read_feed(
    me: Weak<Product>,
    peer: EndpointId,
    id: u64,
    mut rx: broadcast::Receiver<Rec>,
    started: Bytes,
    out: mpsc::Sender<Bytes>,
) {
    let send = |b: Bytes| {
        let out = out.clone();
        async move {
            matches!(
                tokio::time::timeout(Duration::from_secs(30), out.send(b)).await,
                Ok(Ok(()))
            )
        }
    };
    if send(started).await {
        let mut gap = false;
        loop {
            tokio::select! {
                r = rx.recv() => match r {
                    Ok(rec) => {
                        let bytes = if gap && rec.audio {
                            let mut v = rec.bytes.to_vec();
                            // 4-byte length, kind, then the flags.
                            if let Some(f) = v.get_mut(5) {
                                *f |= api::mic::AUDIO_FLAG_GAP;
                            }
                            Bytes::from(v)
                        } else {
                            rec.bytes
                        };
                        if rec.audio {
                            gap = false;
                        }
                        if !send(bytes).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => gap = true,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = out.closed() => break,
            }
        }
    }
    if let Some(p) = me.upgrade() {
        p.mic_feeds.leave(&peer, id);
        p.publish_mic();
    }
}

impl Product {
    /// Wiring done once at start: what the other PCs say about their microphones, and who
    /// listens to this one.
    pub(crate) fn start_mic(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.mic.on_announce(Arc::new(move |peer, st| {
            if let Some(p) = weak.upgrade() {
                info!(
                    "{} {} its microphone to this PC.",
                    st.name,
                    if st.sharing {
                        "now lends"
                    } else {
                        "no longer lends"
                    }
                );
                p.mic_seen.set(peer, st);
                p.publish_mic();
            }
        }));
        let weak = Arc::downgrade(self);
        let mut listeners = self.mic.subscribe_listeners();
        tokio::spawn(async move {
            let mut before: Vec<EndpointId> = Vec::new();
            while listeners.changed().await.is_ok() {
                let Some(p) = weak.upgrade() else { return };
                let now = p.mic.listeners();
                for k in now.iter().filter(|k| !before.contains(k)) {
                    info!(
                        "{} is listening to this microphone.",
                        screen::screen_peer(&p, k).name
                    );
                }
                for k in before.iter().filter(|k| !now.contains(k)) {
                    info!(
                        "{} stopped listening; this microphone is closed.",
                        screen::screen_peer(&p, k).name
                    );
                }
                before = now;
                p.publish_mic();
                p.publish_peripherals(false);
            }
        });
    }

    /// The paired PCs on the home network that lend this PC their microphone.
    fn mic_sources(&self) -> Vec<api::ScreenPeer> {
        let paired = self.paired_list().keys();
        self.mic_seen
            .sharing()
            .into_iter()
            .filter(|(k, _)| paired.contains(k))
            .filter(|(k, _)| {
                self.node
                    .peer(k)
                    .is_some_and(|s| s.state == LinkState::Ready && screen::home_network(&s.path))
            })
            .map(|(k, st)| {
                let mut peer = screen::screen_peer(self, &k);
                if peer.name.is_empty() {
                    peer.name = st.name;
                }
                peer
            })
            .collect()
    }

    pub(crate) fn is_mic_offered(&self, id: &api::DeviceId) -> bool {
        let Some(key) = convert::endpoint_id(id) else {
            return false;
        };
        self.node
            .peer(&key)
            .is_some_and(|s| s.state == LinkState::Ready && screen::home_network(&s.path))
            && self
                .mic_seen
                .map
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .is_some_and(|st| st.sharing)
    }

    fn mic_state(&self) -> api::MicState {
        let in_use_by = self
            .mic
            .listeners()
            .first()
            .map(|k| screen::screen_peer(self, k));
        let mut s = api::MicState::new(self.mic.sharing(), in_use_by);
        s.sources = self.mic_sources();
        s
    }

    pub(crate) fn publish_mic(&self) {
        self.bus.publish(Event::Mic {
            mic: Box::new(self.mic_state()),
        });
    }

    /// Tells each PC whether this microphone is lent to it now.
    pub(crate) fn mic_announce_to(self: &Arc<Self>, keys: Vec<EndpointId>) {
        for key in keys {
            let Some(conn) = self.node.connection(&key) else {
                continue;
            };
            let status = self.mic.status_for(&key);
            tokio::spawn(async move {
                if let Err(e) = link_audio::announce(&conn, &status).await {
                    debug!("microphone: couldn't tell {}: {e:#}", key.fmt_short());
                }
            });
        }
    }

    fn mic_probe(self: &Arc<Self>, key: EndpointId) {
        let Some(conn) = self.node.connection(&key) else {
            return;
        };
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            let answer = link_audio::probe(&conn).await;
            let Some(p) = me.upgrade() else { return };
            match answer {
                Ok(MicProbe::Status(st)) => {
                    p.mic_seen.set(key, st);
                    p.publish_mic();
                }
                Ok(MicProbe::Refused { .. }) => {
                    if p.mic_seen.forget(&key) {
                        p.publish_mic();
                    }
                }
                // No answer in time.
                Err(e) => debug!("microphone: no answer from {}: {e:#}", key.fmt_short()),
            }
        });
    }

    /// A peer's link changed: tell it whether this microphone is lent to it and ask about
    /// its own; or, when the link left the home network or dropped, end its listening now.
    pub(crate) fn mic_on_peer(self: &Arc<Self>, st: &PeerStatus) {
        if st.state == LinkState::Ready && screen::home_network(&st.path) {
            if self.mic.status_for(&st.key).sharing {
                self.mic_announce_to(vec![st.key]);
            }
            self.mic_probe(st.key);
        } else {
            if self.mic.end_listen(&st.key) {
                info!(
                    "The link to {} went away: its listening to this microphone ended.",
                    st.name
                );
            }
            if self.mic_seen.forget(&st.key) {
                self.publish_mic();
            }
        }
    }

    /// The pairing is gone: its listening ends now, and so does this PC's feed of it.
    pub(crate) fn mic_forget(&self, key: &EndpointId) {
        self.mic_route.forget(&self.dir, key);
        self.mic.end_listen(key);
        self.mic_seen.forget(key);
        self.mic_feeds.stop(Some(key));
        self.publish_mic();
    }

    /// The agent is stopping: every listener and every feed ends.
    pub(crate) fn mic_close(&self) {
        self.mic_route.close();
        self.mic.close();
        self.mic_feeds.stop(None);
    }

    /// `GET /v1/mic`.
    pub(crate) fn api_mic(&self) -> api::MicState {
        self.mic_state()
    }

    /// `PUT /v1/mic`: `false` is the lending PC's Stop; `true` lends it again, only to the PCs
    /// "Allow peripherals" is on for (409 when it is on for none).
    pub(crate) fn api_set_mic(self: &Arc<Self>, on: bool) -> ApiResult<api::MicState> {
        if on && !self.any_media_allowed(api::MediaDevice::Mic) {
            return Err(ApiError::conflict(
                "conflict",
                "Choose a paired computer before sharing this device.",
            ));
        }
        let was = self.peripherals.set_stopped(api::MediaDevice::Mic, !on);
        if was == on {
            info!(
                "This PC's microphone is {} for the PCs Allow peripherals is on for.",
                if on { "lent again" } else { "stopped" }
            );
        }
        let (_, _, changed) = self.apply_peripherals();
        if changed {
            let keys = self
                .node
                .peers()
                .into_iter()
                .filter(|s| s.state == LinkState::Ready && screen::home_network(&s.path))
                .map(|s| s.key)
                .collect();
            self.mic_announce_to(keys);
        }
        let state = self.mic_state();
        self.bus.publish(Event::Mic {
            mic: Box::new(state.clone()),
        });
        self.publish_peripherals(false);
        Ok(state)
    }

    /// The receiving user selects a concrete local output. An unplugged
    /// device must never redirect private audio to the default speakers.
    pub(crate) async fn api_listen_mic(
        self: &Arc<Self>,
        id: &api::DeviceId,
        output: String,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        let mut player = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "isolated-desktop-test")]
            if output == "isolated-silent" {
                return Ok(link_audio::playback::Player::silent());
            }
            link_audio::playback::open(&output)
        })
        .await
        .map_err(|e| ApiError::unavailable(e.to_string()))?
        .map_err(|e| ApiError::conflict("conflict", e))?;
        let mut feed = self.api_mic_stream(id).await?;
        let (tx, rx) = mpsc::channel::<Bytes>(4);
        tokio::spawn(async move {
            // The player consumes the PCM here. Keep the local control
            // stream alive even during uninterrupted playback.
            let mut heartbeat = std::time::Instant::now();
            let error = loop {
                let bytes = tokio::select! {
                    _ = tx.closed() => return,
                    message = player.failed() => break message,
                    r = feed.recv() => match r { Some(r) => r, None => return }
                };
                match api::mic::parse_mic_record(&bytes) {
                    Ok(Some((api::mic::MicRecord::Audio(a), _))) => {
                        if let Err(message) = player.push(&a.pcm, a.gap) {
                            break message;
                        }
                        if heartbeat.elapsed() >= std::time::Duration::from_secs(5) {
                            heartbeat = std::time::Instant::now();
                            let pulse = api::json_record(&serde_json::json!({"type": "playing"}));
                            if tx.try_send(Bytes::from(pulse)).is_err() {
                                return;
                            }
                        }
                    }
                    Ok(Some((api::mic::MicRecord::Json(v), _))) => {
                        let ended = v["type"] == "ended";
                        if tx.try_send(bytes).is_err() || ended {
                            return;
                        }
                    }
                    _ => break "The microphone returned an invalid record.".into(),
                }
            };
            let _ = tx.try_send(Bytes::from(api::json_record(
                &serde_json::json!({"type":"ended", "reason":"error", "message":error}),
            )));
        });
        Ok(rx)
    }

    /// `GET /v1/mic/sources/{id}/stream`: joins this PC's feed of that PC's microphone, or
    /// starts one.
    pub(crate) async fn api_mic_stream(
        self: &Arc<Self>,
        id: &api::DeviceId,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        let peer = screen::screen_peer(self, &key);
        let st = self.node.peer(&key).ok_or_else(ApiError::unknown_peer)?;
        if st.state != LinkState::Ready {
            return Err(ApiError::link_not_ready(format!(
                "{} isn't linked right now. Check that Evani is open on it.",
                peer.name
            )));
        }
        if let Err((reason, message)) = camera::home_verdict(MIC, &peer.name, st.state, &st.path) {
            return Err(if reason == RefuseReason::LinkNotReady {
                ApiError::link_not_ready(message)
            } else {
                ApiError::conflict("conflict", message)
            });
        }
        let (out_tx, out_rx) = mpsc::channel::<Bytes>(16);
        let making = self.mic_feeds.making.lock().await;
        let joined = match self.mic_feeds.join(&key) {
            Some(j) => j,
            None => {
                let listening = open_listening(&self.node, &key).await.map_err(|e| {
                    if matches!(
                        e,
                        ListenError::Refused {
                            reason: RefuseReason::NotSharing,
                            ..
                        }
                    ) && self.mic_seen.forget(&key)
                    {
                        self.publish_mic();
                    }
                    listen_error(&peer.name, e)
                })?;
                let s = &listening.started;
                let started = Bytes::from(api::screen::json_record(&serde_json::json!({
                    "type": "started",
                    "codec": s.codec.name(),
                    "sample_rate": s.sample_rate,
                    "channels": s.channels,
                    "frame_samples": s.frame_samples,
                    "source": peer,
                })));
                info!("Listening to {}'s microphone.", peer.name);
                let id = self.mic_feeds.next.fetch_add(1, Ordering::Relaxed) + 1;
                let (tx, rx) = broadcast::channel(FEED_BUFFER);
                let (stop_tx, stop_rx) = watch::channel(false);
                self.mic_feeds.map().insert(
                    key,
                    Feed {
                        id,
                        tx: tx.clone(),
                        started: started.clone(),
                        readers: 1,
                        stop: stop_tx,
                    },
                );
                tokio::spawn(run_feed(
                    Arc::downgrade(self),
                    key,
                    id,
                    peer.name.clone(),
                    listening,
                    tx,
                    stop_rx,
                ));
                (id, rx, started)
            }
        };
        drop(making);
        let (feed_id, rx, started) = joined;
        tokio::spawn(read_feed(
            Arc::downgrade(self),
            key,
            feed_id,
            rx,
            started,
            out_tx,
        ));
        self.publish_mic();
        Ok(out_rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_never_open_a_real_microphone_unless_asked() {
        assert_eq!(source_from_hook(None), MicSource::Microphone);
        assert_eq!(source_from_hook(Some("nonsense")), MicSource::Microphone);
        assert_eq!(
            source_from_hook(Some("tone")),
            MicSource::TestTone { hz: 440 }
        );
        assert_eq!(
            source_from_hook(Some(" tone:1000 ")),
            MicSource::TestTone { hz: 1000 }
        );
    }

    /// The microphone, like the camera, is for the home network only.
    #[test]
    fn the_microphone_is_for_the_home_network_only() {
        use link_core::node::PathStatus;
        assert!(
            camera::home_verdict(
                MIC,
                "Omen",
                LinkState::Ready,
                &PathStatus::DirectSameNetwork
            )
            .is_ok()
        );
        for path in [PathStatus::DirectInternet, PathStatus::Relayed] {
            let (reason, message) =
                camera::home_verdict(MIC, "Omen", LinkState::Ready, &path).unwrap_err();
            assert_eq!(reason, RefuseReason::NotSameNetwork);
            assert!(
                message.starts_with(
                    "The microphone works only when both PCs are on the same home network"
                ),
                "{message}"
            );
        }
        let (reason, _) = camera::home_verdict(
            MIC,
            "Omen",
            LinkState::UpdateNeeded,
            &PathStatus::DirectSameNetwork,
        )
        .unwrap_err();
        assert_eq!(reason, RefuseReason::LinkNotReady);
    }
}
