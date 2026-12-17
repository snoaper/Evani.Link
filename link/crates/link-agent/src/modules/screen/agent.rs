//! Screen sharing in the agent (`link-screen`): "Share this screen", the trust
//! gate, the list of paired computers sharing theirs, and watching one through the
//! local API (`/v1/screen/...`, API.md section 6).
//!
//! Rules: sharing is off whenever the agent starts and only the owner turns it on
//! (through the local API); a screen stream is answered only for a computer on the
//! paired list (not a refused list) whose link is direct (on this network, this
//! computer or, from 0.5.0, the internet; never a relay), and the check comes
//! before anything else is read or sent. Over the internet a computer this one
//! lets use it with its mouse and keyboard sees it while it does, even with
//! sharing off: that is its full-screen view of this PC.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use iroh::EndpointId;
use link_api::{self as api, ApiError, ApiResult, Event};
use link_core::{
    handshake::LinkState,
    node::{Node, PathStatus, PeerStatus},
    path::{self, PathKind, Scope},
};
use link_screen::{
    Codec, Dialer, FastEvent, FastWatching, Gate, LinkStats, PathCheck, PathFault, ProbeAnswer,
    Quality, RefuseReason, ScreenShare, ShareConfig, ShareStatus, Source, WatchError, WatchEvent,
    WatchRequest, Watching,
};
use link_trust::paired::PairedList;
use tokio::sync::{Notify, mpsc};
use tracing::info;

use crate::product::{Product, convert};

/// Test hook: `pattern` (or `pattern:WxH`) shares a moving test pattern instead of
/// the real screen, so tests never capture the owner's desktop.
pub const TEST_SCREEN_ENV: &str = "EVANI_LINK_TEST_SCREEN";

/// Test hook: `classic` watches on the link's own stream even when the other
/// computer has screen connections (to measure one against the other).
pub const TEST_SCREEN_TRANSPORT_ENV: &str = "EVANI_LINK_TEST_SCREEN_TRANSPORT";

/// A screen connection's own path must be direct and on this network (or this
/// computer), like the link's: checked when it opens and every second after.
pub(crate) fn path_check() -> PathCheck {
    Arc::new(|conn| {
        match path::selected(conn) {
        PathKind::Direct(addr) => match path::link_scope(addr.ip()) {
            Scope::SameNetwork | Scope::ThisComputer => Ok(()),
            Scope::Internet => Err(PathFault::WrongNetwork(
                "Screen sharing works only when both computers are on the same network (this connection goes over the internet)."
                    .to_string(),
            )),
        },
        // No path chosen yet, or one through a relay: it settles, or comes back
        // after a change of network.
        other => Err(PathFault::NotDirect(format!(
            "Screen sharing needs a direct connection, and this one is \"{other}\"."
        ))),
    }
    })
}

/// Evani.Link 0.4.0 and later answer screen connections; older ones only the
/// link's own screen stream.
fn has_screen_connections(version: Option<&str>) -> bool {
    version
        .and_then(|v| {
            let mut it = v.trim().split('.').map(|p| p.parse::<u32>().ok());
            Some((it.next()??, it.next()??))
        })
        .is_some_and(|(major, minor)| (major, minor) >= (0, 4))
}

fn round1(v: f32) -> f64 {
    (v as f64 * 10.0).round() / 10.0
}

/// The once-a-second `stats` record of a watch on a screen connection.
fn fast_stats_record(s: &LinkStats, encoder: &str, hardware: bool) -> serde_json::Value {
    let latency = s.latency_ms.map(|[p50, p95, max]| {
        serde_json::json!({"p50": round1(p50), "p95": round1(p95), "max": round1(max)})
    });
    serde_json::json!({
        "type": "stats",
        "transport": "fast",
        "encoder": encoder,
        "hardware": hardware,
        "fps": s.delivered,
        "kbps": s.bytes * 8 / 1000,
        "latency_ms": latency,
        "stages_ms": {
            "capture": round1(s.capture_ms),
            "encode": round1(s.encode_ms),
            "send": round1(s.send_ms),
            "network": round1(s.network_ms),
            "receive": round1(s.receive_ms),
        },
        "expected": s.expected,
        "delivered": s.delivered,
        "dropped": s.lost,
        "late": s.late,
        "skipped": s.skipped,
        "repeated": s.repeated,
        "keys": s.keys,
        "rtt_ms": round1(s.rtt_ms),
        "clock_offset_ms": (s.clock_offset_ms * 10.0).round() / 10.0,
        "total_expected": s.total_expected,
        "total_delivered": s.total_delivered,
        "dropped_percent": (s.dropped_share() * 10_000.0).round() / 100.0,
        "reconnects": s.reconnects,
    })
}

/// One second of a watch on the link's own stream (computers before 0.4.0): what
/// this computer can count by itself. The delay isn't known (no clock exchange).
#[derive(Default)]
struct ClassicSecond {
    pictures: u32,
    bytes: u64,
    keys: u32,
    total: u64,
}

impl ClassicSecond {
    fn add(&mut self, bytes: usize, key: bool) {
        self.pictures += 1;
        self.bytes += bytes as u64;
        self.keys += key as u32;
        self.total += 1;
    }

    fn record(&mut self) -> serde_json::Value {
        let v = serde_json::json!({
            "type": "stats",
            "transport": "classic",
            "fps": self.pictures,
            "kbps": self.bytes * 8 / 1000,
            "latency_ms": null,
            "delivered": self.pictures,
            "keys": self.keys,
            "total_delivered": self.total,
        });
        self.pictures = 0;
        self.bytes = 0;
        self.keys = 0;
        v
    }
}

/// What other computers said about their screens, newest first.
#[derive(Default)]
pub(crate) struct SeenSources {
    map: Mutex<HashMap<EndpointId, (ShareStatus, Instant)>>,
}

impl SeenSources {
    pub(crate) fn set(&self, peer: EndpointId, st: ShareStatus) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(peer, (st, Instant::now()));
    }

    pub(crate) fn forget(&self, peer: &EndpointId) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(peer);
    }

    pub(crate) fn sharing(&self) -> Vec<(EndpointId, ShareStatus)> {
        let mut v: Vec<_> = self
            .map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(_, (s, _))| s.sharing)
            .map(|(k, (s, _))| (*k, s.clone()))
            .collect();
        v.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        v
    }
}

/// The watches running through the local API, by the computer watched. Each
/// stream's task keeps its own bell; a watch that ended is forgotten by itself.
#[derive(Default)]
pub(crate) struct RunningWatches {
    map: Mutex<HashMap<EndpointId, Vec<std::sync::Weak<Notify>>>>,
}

impl RunningWatches {
    /// A new watch of that computer: its bell rings when a key picture is asked for.
    fn add(&self, peer: EndpointId) -> Arc<Notify> {
        let bell = Arc::new(Notify::new());
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, v| {
            v.retain(|w| w.strong_count() > 0);
            !v.is_empty()
        });
        map.entry(peer).or_default().push(Arc::downgrade(&bell));
        bell
    }

    /// Asks every running watch of that computer for a key picture; `false` when
    /// none is running.
    fn ask_key(&self, peer: &EndpointId) -> bool {
        let map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        let mut asked = false;
        for bell in map
            .get(peer)
            .into_iter()
            .flatten()
            .filter_map(|w| w.upgrade())
        {
            // Kept until the watch's task looks, so an ask is never lost.
            bell.notify_one();
            asked = true;
        }
        asked
    }
}

/// The link is on this network (or this computer).
pub(crate) fn home_network(path: &PathStatus) -> bool {
    matches!(
        path,
        PathStatus::DirectSameNetwork | PathStatus::DirectThisComputer
    )
}

/// The link is direct (home network, this computer or the internet): screen
/// sharing's rule from 0.5.0. A relay never carries pictures.
pub(crate) fn direct_link(path: &PathStatus) -> bool {
    home_network(path) || *path == PathStatus::DirectInternet
}

/// What the link's state says about a screen request from a paired computer.
///
/// - `Ready` on a direct path: allowed.
/// - `Ready` on another path (a relay carries no pictures): `NotSameNetwork`, the
///   one real mismatch.
/// - Any other state is the link being made or made again (reconnecting, shaking
///   hands, waiting for a direct path, updating): `LinkNotReady`, which comes back
///   by itself, so the asking side tries again in a moment.
pub(crate) fn link_verdict(
    name: &str,
    state: LinkState,
    path: &PathStatus,
) -> Result<(), (RefuseReason, String)> {
    if state != LinkState::Ready {
        return Err((
            RefuseReason::LinkNotReady,
            format!(
                "The link to {name} isn't ready for a moment. Evani.Link tries again by itself."
            ),
        ));
    }
    if direct_link(path) {
        return Ok(());
    }
    if matches!(path, PathStatus::Waiting(_) | PathStatus::AsleepOffline) {
        // Ready with no path to name is a state that is being changed.
        return Err((
            RefuseReason::LinkNotReady,
            format!("The link to {name} is changing its path. Evani.Link tries again by itself."),
        ));
    }
    Err((
        RefuseReason::NotSameNetwork,
        format!(
            "Screen sharing needs a direct link between the two computers ({name} is on \"{}\").",
            path.label()
        ),
    ))
}

/// The trust gate for screen streams: on the paired list (and the list is
/// trusted), linked, and on this network.
pub(crate) fn gate(paired: Arc<Mutex<PairedList>>, node: Node) -> Gate {
    Arc::new(move |peer: &EndpointId| {
        let trusted = {
            let list = paired.lock().unwrap_or_else(|p| p.into_inner());
            list.refusal().is_none() && list.contains(peer)
        };
        if !trusted {
            return Err((
                RefuseReason::NotPaired,
                "Only your paired computers can see this screen.".to_string(),
            ));
        }
        match node.peer(peer) {
            // "Same network only": never the internet screen view.
            Some(st) if node.link_scope().is_local() && st.path == PathStatus::DirectInternet => {
                Err((
                    RefuseReason::NotSameNetwork,
                    link_core::scope::NOT_ON_THIS_NETWORK.to_string(),
                ))
            }
            Some(st) => link_verdict(&st.name, st.state, &st.path),
            None => Err((
                RefuseReason::NotPaired,
                "Only your paired computers can see this screen.".to_string(),
            )),
        }
    })
}

/// Makes the sharing service for this computer (sharing off).
pub(crate) fn new_share(name: &str, gate: Gate) -> ScreenShare {
    let source = Source::from_hook(std::env::var(TEST_SCREEN_ENV).ok().as_deref());
    if source != Source::Screen {
        info!("Screen sharing uses the test pattern ({TEST_SCREEN_ENV}).");
    }
    ScreenShare::new(ShareConfig::new(name, source), gate)
}

/// The file in the settings folder that keeps the screen's picture quality.
pub const SCREEN_QUALITY_FILE: &str = "screen-quality.txt";

/// The kept picture quality (Best quality when none is kept or it can't be read).
pub(crate) fn load_quality(dir: &std::path::Path) -> Quality {
    std::fs::read_to_string(dir.join(SCREEN_QUALITY_FILE))
        .ok()
        .and_then(|t| Quality::from_name(&t))
        .unwrap_or_default()
}

fn save_quality(dir: &std::path::Path, q: Quality) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(SCREEN_QUALITY_FILE), q.name())
}

fn from_api_quality(q: api::ScreenQuality) -> Quality {
    match q {
        api::ScreenQuality::Best => Quality::Best,
        api::ScreenQuality::Balanced => Quality::Balanced,
        api::ScreenQuality::LowDelay => Quality::LowDelay,
    }
}

fn to_api_quality(q: Quality) -> api::ScreenQuality {
    match q {
        Quality::Best => api::ScreenQuality::Best,
        Quality::Balanced => api::ScreenQuality::Balanced,
        Quality::LowDelay => api::ScreenQuality::LowDelay,
    }
}

/// The largest request an Evani.Link before 0.2.2 gets (the graphics-card encoder
/// first shipped in 0.2.2): it encodes on the processor and doesn't cap what it's
/// asked for, so a bigger wish only slows it.
fn cap_for_old_sender(version: Option<&str>, q: &mut api::StreamQuery) {
    let new_enough = version
        .and_then(|v| {
            let v = v.trim().split(['-', '+', ' ']).next()?;
            let mut it = v.split('.').map(|p| p.parse::<u32>().ok());
            Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
        })
        .is_some_and(|v| v >= (0, 2, 2));
    if !new_enough {
        q.max_fps = q.max_fps.min(30);
        q.max_width = q.max_width.min(1920);
        q.max_height = q.max_height.min(1080);
    }
}

pub(crate) fn screen_peer(p: &Product, key: &EndpointId) -> api::ScreenPeer {
    let name = p
        .node
        .peer(key)
        .map(|s| s.name)
        .unwrap_or_else(|| "Your other computer".into());
    api::ScreenPeer {
        id: convert::device_id(key),
        name,
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn api_source(p: &Product, key: &EndpointId, st: &ShareStatus) -> api::ScreenSource {
    let mut peer = screen_peer(p, key);
    if peer.name.is_empty() {
        peer.name = st.name.clone();
    }
    api::ScreenSource::new(
        peer,
        st.width,
        st.height,
        st.codecs.iter().map(|c| c.name().to_string()).collect(),
    )
}

/// Linked computers on a direct path (home network or internet).
fn home_peers(p: &Product) -> Vec<PeerStatus> {
    p.node
        .peers()
        .into_iter()
        .filter(|s| s.state == LinkState::Ready && direct_link(&s.path))
        .collect()
}

impl Product {
    /// Wiring done once at start: announcements in, watcher changes out.
    pub(crate) fn start_screen(self: &Arc<Self>) {
        // Over the internet, the computer using this one with its mouse and
        // keyboard sees this screen while it does (sharing off or not).
        let weak = Arc::downgrade(self);
        self.screen.on_remote_view(Arc::new(move |peer| {
            weak.upgrade().is_some_and(|p| p.remote_view_allowed(peer))
        }));
        let weak = Arc::downgrade(self);
        self.screen.on_announce(Arc::new(move |peer, st| {
            if let Some(p) = weak.upgrade() {
                info!(
                    "{} {} sharing its screen.",
                    st.name,
                    if st.sharing { "started" } else { "stopped" }
                );
                p.screen_seen.set(peer, st);
                p.publish_sources();
            }
        }));
        let weak = Arc::downgrade(self);
        let mut watchers = self.screen.subscribe_watchers();
        tokio::spawn(async move {
            while watchers.changed().await.is_ok() {
                let Some(p) = weak.upgrade() else { return };
                p.bus.publish(Event::ScreenShare {
                    share: Box::new(p.share_state()),
                });
            }
        });
    }

    /// `peer` controls this computer right now, over the internet or in its
    /// full-screen view (0.5.3: at home too), and passes the shared-input check
    /// (paired, allowed by name here, Premium).
    pub(crate) fn remote_view_allowed(&self, peer: &EndpointId) -> bool {
        use link_input::{Host, Use};
        let st = self.input.status();
        let controlled_by_it = st.mode == link_input::Mode::Controlled(*peer);
        controlled_by_it
            && (st.viewed_by == Some(*peer)
                || self.peer_place(peer) == Some(link_core::path::Place::Internet))
            && crate::product::input::AgentHost { p: self.me.clone() }
                .check(peer, Use::Control)
                .is_ok()
    }

    /// `sharing` is the owner's own "Share this screen" (what `PUT /v1/screen/share` sets);
    /// the PCs "Allow peripherals" is on for see the screen either way (0.6.4), and the
    /// watchers list names everyone watching.
    fn share_state(&self) -> api::ShareState {
        let watchers: Vec<api::ScreenPeer> = self
            .screen
            .watchers()
            .iter()
            .map(|k| screen_peer(self, k))
            .collect();
        let own = self
            .peripherals
            .share_screen
            .load(std::sync::atomic::Ordering::SeqCst);
        let lent = !own && self.screen.sharing();
        let mut s = api::ShareState::new(own || lent, watchers);
        if lent {
            s.sharing = false;
            if s.watchers.is_empty() {
                s.text = "Shared only with the PCs Allow peripherals is on for.".into();
            }
        }
        s.with_quality(
            to_api_quality(self.screen.quality()),
            link_screen::encode::hardware_h264(),
        )
        .with_picture_mode(link_screen::encode::picture_mode().map(str::to_string))
    }

    pub(crate) fn publish_screen_share(&self) {
        self.bus.publish(Event::ScreenShare {
            share: Box::new(self.share_state()),
        });
    }

    /// The list as last seen (no new looks), for the `screen_sources` event.
    fn known_sources(&self) -> api::ScreenSources {
        let home: Vec<EndpointId> = home_peers(self).iter().map(|s| s.key).collect();
        let sources = self
            .screen_seen
            .sharing()
            .into_iter()
            .filter(|(k, _)| home.contains(k))
            .map(|(k, st)| api_source(self, &k, &st))
            .collect();
        api::ScreenSources::new(sources, home.len() as u32, unix_ms())
    }

    fn publish_sources(&self) {
        self.bus.publish(Event::ScreenSources {
            sources: Box::new(self.known_sources()),
        });
    }

    /// A peer's link changed: tell it we share (it just came back), or forget what
    /// it said when it left this network.
    pub(crate) fn screen_on_peer(self: &Arc<Self>, st: &PeerStatus) {
        if st.state == LinkState::Ready && direct_link(&st.path) {
            if self.screen.status_for(&st.key).sharing {
                self.screen_announce_to(vec![st.key]);
            }
        } else {
            let was = self.screen_seen.sharing().iter().any(|(k, _)| *k == st.key);
            self.screen_seen.forget(&st.key);
            if was {
                self.publish_sources();
            }
        }
    }

    /// Tells each computer whether this screen is shared with it now (each hears its own
    /// answer: "Allow peripherals" can lend it to one and not another, 0.6.4).
    pub(crate) fn screen_announce_to(self: &Arc<Self>, keys: Vec<EndpointId>) {
        for key in keys {
            let Some(conn) = self.node.connection(&key) else {
                continue;
            };
            let status = self.screen.status_for(&key);
            tokio::spawn(async move {
                if let Err(e) = link_screen::announce(&conn, &status).await {
                    tracing::debug!("screen: couldn't tell {}: {e:#}", key.fmt_short());
                }
            });
        }
    }

    /// `GET /v1/screen/share`.
    pub(crate) fn api_screen_share(&self) -> api::ShareState {
        self.share_state()
    }

    /// `PUT /v1/screen/share` (with a picture quality, when given: kept in the
    /// settings folder).
    pub(crate) fn api_set_screen_share(
        self: &Arc<Self>,
        on: bool,
        quality: Option<api::ScreenQuality>,
    ) -> api::ShareState {
        if let Some(q) = quality.map(from_api_quality)
            && self.screen.set_quality(q)
        {
            info!("Screen picture quality: {}.", q.name());
            if let Err(e) = save_quality(&self.dir, q) {
                tracing::warn!("couldn't keep the screen picture quality: {e}");
            }
        }
        if !on {
            self.input.revoke_codex();
        }
        let was = self
            .peripherals
            .share_screen
            .swap(on, std::sync::atomic::Ordering::SeqCst);
        if was != on {
            info!("Share this screen is {}.", if on { "on" } else { "off" });
            // The screen itself stays lent to the PCs "Allow peripherals" is on for; a PC
            // that isn't lent it any more stops seeing it at once.
            self.apply_peripherals();
            let keys = home_peers(self).iter().map(|s| s.key).collect();
            self.screen_announce_to(keys);
        }
        let state = self.share_state();
        self.bus.publish(Event::ScreenShare {
            share: Box::new(state.clone()),
        });
        state
    }

    /// `GET /v1/screen/sources`: asks every linked computer on this network now.
    pub(crate) async fn api_screen_sources(self: &Arc<Self>) -> api::ScreenSources {
        let peers = home_peers(self);
        let mut set = tokio::task::JoinSet::new();
        for st in &peers {
            let Some(conn) = self.node.connection(&st.key) else {
                continue;
            };
            let key = st.key;
            set.spawn(async move { (key, link_screen::probe(&conn).await) });
        }
        while let Some(r) = set.join_next().await {
            let Ok((key, answer)) = r else { continue };
            match answer {
                Ok(ProbeAnswer::Status(st)) => self.screen_seen.set(key, st),
                Ok(ProbeAnswer::Refused { .. }) => self.screen_seen.forget(&key),
                // No answer in time: keep what it said last.
                Err(e) => tracing::debug!("screen: no answer from {}: {e:#}", key.fmt_short()),
            }
        }
        let list = self.known_sources();
        self.bus.publish(Event::ScreenSources {
            sources: Box::new(list.clone()),
        });
        list
    }

    /// `GET /v1/screen/sources/{id}/stream`.
    pub(crate) async fn api_screen_stream(
        self: &Arc<Self>,
        id: &api::DeviceId,
        q: api::StreamQuery,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        let peer = screen_peer(self, &key);
        let st = self.node.peer(&key).ok_or_else(ApiError::unknown_peer)?;
        if st.state != LinkState::Ready {
            // Retryable: the link is being made again (or never came up; the person
            // may need to open Evani there, which the message says).
            return Err(ApiError::link_not_ready(format!(
                "{} isn't linked right now. Check that Evani is open on it.",
                peer.name
            )));
        }
        if !direct_link(&st.path) {
            return Err(ApiError::conflict(
                "conflict",
                format!(
                    "Screen sharing needs a direct link, and {} is on \"{}\".",
                    peer.name,
                    st.path.label()
                ),
            ));
        }
        let conn = self.node.connection(&key).ok_or_else(|| {
            ApiError::conflict("conflict", format!("{} isn't linked right now.", peer.name))
        })?;
        let mut q = q;
        cap_for_old_sender(st.version.as_deref(), &mut q);
        let req = WatchRequest {
            codecs: q
                .codecs
                .iter()
                .filter_map(|c| Codec::from_name(c))
                .collect(),
            max_fps: q.max_fps,
            max_width: q.max_width,
            max_height: q.max_height,
        };
        let refused = |me: &Self, reason: RefuseReason, message: String| {
            if reason == RefuseReason::NotSharing {
                me.screen_seen.forget(&key);
            }
            if reason == RefuseReason::LinkNotReady {
                return ApiError::link_not_ready(message);
            }
            ApiError::conflict("conflict", message)
        };
        // A connection of its own for the pictures, when the other computer has
        // them (0.4.0 on); else, or when that connection doesn't open, the link's
        // own screen stream as before.
        // Over the internet the pictures stay on the link itself (its path is
        // already open through both routers); a second connection is for home.
        let classic_only = std::env::var(TEST_SCREEN_TRANSPORT_ENV).is_ok_and(|v| v == "classic")
            || self.peer_place(&key) == Some(link_core::path::Place::Internet);
        if has_screen_connections(st.version.as_deref()) && !classic_only {
            let node = self.node.clone();
            let dial: Dialer = Arc::new(move || {
                let node = node.clone();
                Box::pin(async move { node.dial_screen(&key).await })
            });
            match link_screen::watch_fast(dial, &req).await {
                Ok(w) => return Ok(stream_fast(peer, w, self.screen_watches.add(key))),
                Err(WatchError::Refused { reason, message }) => {
                    return Err(refused(self, reason, message));
                }
                Err(WatchError::Failed(e)) => info!(
                    "A screen connection to {} didn't open ({e}); using the link's own stream.",
                    peer.name
                ),
            }
        }
        match link_screen::watch(&conn, &req).await {
            Ok(w) => Ok(stream_classic(peer, w, self.screen_watches.add(key))),
            Err(WatchError::Refused { reason, message }) => Err(refused(self, reason, message)),
            Err(WatchError::Failed(e)) => Err(ApiError::unavailable(format!(
                "{}'s screen couldn't be shown: {e}.",
                peer.name
            ))),
        }
    }

    /// `POST /v1/screen/sources/{id}/key`: the next picture of every watch of that
    /// computer running here is a key picture (it makes one only when asked).
    pub(crate) fn api_screen_key(&self, id: &api::DeviceId) -> ApiResult<api::KeyAsked> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        if !self.screen_watches.ask_key(&key) {
            return Err(ApiError::conflict(
                "conflict",
                format!(
                    "{}'s screen isn't being watched right now.",
                    screen_peer(self, &key).name
                ),
            ));
        }
        Ok(api::KeyAsked { asked: true })
    }
}

/// Sends one record to the local viewer; `false` when it has gone (or takes
/// longer than 30 s to read one).
async fn send_record(tx: &mpsc::Sender<Bytes>, rec: Vec<u8>) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(30), tx.send(Bytes::from(rec))).await,
        Ok(Ok(()))
    )
}

/// A watch on the link's own screen stream as API records (the other computer is
/// older than 0.4.0, or a screen connection didn't open).
fn stream_classic(
    peer: api::ScreenPeer,
    mut watching: Watching,
    key_asked: Arc<Notify>,
) -> mpsc::Receiver<Bytes> {
    let s = &watching.started;
    let started = serde_json::json!({
        "type": "started",
        "codec": s.codec.name(),
        "codec_string": s.codec_string,
        "width": s.width,
        "height": s.height,
        "fps": s.fps,
        "transport": "classic",
        "source": { "id": peer.id, "name": peer.name },
    });
    info!(
        "Watching {}'s screen ({} {}x{}, on the link's own stream).",
        peer.name,
        s.codec.name(),
        s.width,
        s.height
    );
    let (tx, rx) = mpsc::channel::<Bytes>(2);
    let name = peer.name;
    tokio::spawn(async move {
        if !send_record(&tx, api::json_record(&started)).await {
            watching.stop().await;
            return;
        }
        let mut second = ClassicSecond::default();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        let ended = loop {
            // `next` loses nothing when another arm wins: what it had read of a
            // picture is kept for the next call.
            let next = tokio::select! {
                n = watching.next() => n,
                _ = tick.tick() => {
                    // A summary never waits for a slow viewer.
                    let _ = tx.try_send(Bytes::from(api::json_record(&second.record())));
                    continue;
                }
                _ = key_asked.notified() => {
                    if let Err(e) = watching.request_key().await {
                        tracing::debug!("screen: couldn't ask {name} for a key picture: {e:#}");
                    }
                    continue;
                }
                _ = tx.closed() => {
                    info!("Stopped watching {name}'s screen.");
                    watching.stop().await;
                    return;
                }
            };
            match next {
                Some(Ok(WatchEvent::Picture(h, data))) => {
                    second.add(data.len(), h.key);
                    let header = api::PictureHeader {
                        key: h.key,
                        width: h.width.min(u16::MAX as u32) as u16,
                        height: h.height.min(u16::MAX as u32) as u16,
                        seq: h.seq,
                        pts_us: h.pts_us,
                        captured_unix_ms: h.captured_unix_ms,
                    };
                    // Waiting here holds the next acknowledgement back, so a slow
                    // viewer slows the pictures instead of queueing them.
                    if !send_record(&tx, api::picture_record(&header, &data)).await {
                        info!("Stopped watching {name}'s screen.");
                        watching.stop().await;
                        return;
                    }
                }
                Some(Ok(WatchEvent::Ended { reason, message })) => {
                    break serde_json::json!({"type": "ended", "reason": reason.name(), "message": message});
                }
                Some(Err(e)) => {
                    break serde_json::json!({
                        "type": "ended", "reason": "error",
                        "message": format!("The link to {name} stopped: {e:#}."),
                    });
                }
                None => {
                    break serde_json::json!({
                        "type": "ended", "reason": "error",
                        "message": format!("{name} stopped sending pictures."),
                    });
                }
            }
        };
        info!("{name}'s screen: {}", ended["message"]);
        let _ = tx.send(Bytes::from(api::json_record(&ended))).await;
    });
    rx
}

/// The `stalled` record: the watch is being made again by itself. `reason` says
/// why, `waited_ms` how long it has lasted and `gives_up_in_ms` how long it will
/// still try before an `ended` record. Always `retrying`: the viewer shows
/// "Reconnecting…" and keeps the stream open.
fn stalled_record(
    name: &str,
    reason: link_screen::StallReason,
    waited_ms: u64,
) -> serde_json::Value {
    let left = (link_screen::GIVE_UP_AFTER.as_millis() as u64).saturating_sub(waited_ms);
    serde_json::json!({
        "type": "stalled",
        "reason": reason.name(),
        "retrying": true,
        "waited_ms": waited_ms,
        "gives_up_in_ms": left,
        "message": format!("The pictures from {name} stopped; connecting again."),
    })
}

fn fast_started_record(s: &link_screen::FastStarted, peer: &api::ScreenPeer) -> serde_json::Value {
    serde_json::json!({
        "type": "started",
        "codec": s.codec.name(),
        "codec_string": s.codec_string,
        "width": s.width,
        "height": s.height,
        "fps": s.fps,
        "transport": "fast",
        "encoder": s.encoder,
        "hardware": s.hardware,
        "source": { "id": peer.id, "name": peer.name },
    })
}

/// A watch on a screen connection as API records: pictures, a `stats` record once a
/// second, `stalled` while the connection is made again and `resumed` (or `started`
/// again, when the picture's size or encoding changed) when it is back. Picture
/// numbers and times keep going up across a reconnection.
pub(crate) fn stream_fast(
    peer: api::ScreenPeer,
    mut watching: FastWatching,
    key_asked: Arc<Notify>,
) -> mpsc::Receiver<Bytes> {
    let mut now = watching.started.clone();
    info!(
        "Watching {}'s screen ({} {}x{} at {}, {}, on a connection of its own).",
        peer.name,
        now.codec.name(),
        now.width,
        now.height,
        now.fps,
        now.encoder
    );
    let (tx, rx) = mpsc::channel::<Bytes>(2);
    tokio::spawn(async move {
        let name = peer.name.clone();
        if !send_record(&tx, api::json_record(&fast_started_record(&now, &peer))).await {
            watching.stop().await;
            return;
        }
        // The sharing computer counts from 1 again after a reconnection; the
        // viewer's numbers and times carry on from the last picture it got.
        let (mut seq_base, mut pts_base) = (0u64, 0u64);
        let (mut last_seq, mut last_pts) = (0u64, 0u64);
        let ended = loop {
            let next = tokio::select! {
                n = watching.next() => n,
                _ = key_asked.notified() => {
                    watching.request_key();
                    continue;
                }
                _ = tx.closed() => {
                    info!("Stopped watching {name}'s screen.");
                    watching.stop().await;
                    return;
                }
            };
            let record = match next {
                Some(FastEvent::Picture(h, data)) => {
                    last_seq = seq_base + h.seq;
                    last_pts = pts_base + h.pts_us;
                    let header = api::PictureHeader {
                        key: h.key,
                        width: h.width.min(u16::MAX as u32) as u16,
                        height: h.height.min(u16::MAX as u32) as u16,
                        seq: last_seq,
                        pts_us: last_pts,
                        captured_unix_ms: h.captured_unix_us / 1000,
                    };
                    // A viewer that reads slowly makes the watch drop pictures and
                    // ask for a key picture (newest wins); nothing queues up here.
                    if !send_record(&tx, api::picture_record(&header, &data)).await {
                        info!("Stopped watching {name}'s screen.");
                        watching.stop().await;
                        return;
                    }
                    continue;
                }
                Some(FastEvent::Stats(s)) => {
                    // A summary never waits for a slow viewer.
                    let rec = fast_stats_record(&s, &now.encoder, now.hardware);
                    let _ = tx.try_send(Bytes::from(api::json_record(&rec)));
                    continue;
                }
                Some(FastEvent::Stalled { reason, waited_ms }) => {
                    stalled_record(&name, reason, waited_ms)
                }
                Some(FastEvent::Resumed { started, changed }) => {
                    seq_base = last_seq;
                    pts_base = last_pts + 1_000_000 / now.fps.max(1) as u64;
                    info!("{name}'s screen is back.");
                    now = started;
                    if changed {
                        fast_started_record(&now, &peer)
                    } else {
                        serde_json::json!({"type": "resumed"})
                    }
                }
                Some(FastEvent::Ended { reason, message }) => {
                    break serde_json::json!({"type": "ended", "reason": reason.name(), "message": message});
                }
                None => {
                    break serde_json::json!({
                        "type": "ended", "reason": "error",
                        "message": format!("{name} stopped sending pictures."),
                    });
                }
            };
            if !send_record(&tx, api::json_record(&record)).await {
                info!("Stopped watching {name}'s screen.");
                watching.stop().await;
                return;
            }
        };
        info!("{name}'s screen: {}", ended["message"]);
        let _ = tx.send(Bytes::from(api::json_record(&ended))).await;
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q() -> api::StreamQuery {
        api::StreamQuery {
            max_fps: 60,
            max_width: 2560,
            max_height: 1600,
            ..Default::default()
        }
    }

    #[test]
    fn an_old_sender_is_asked_for_no_more_than_1080p30() {
        for v in [
            None,
            Some("0.2.0"),
            Some("0.2.1"),
            Some("0.1.9"),
            Some("junk"),
        ] {
            let mut x = q();
            cap_for_old_sender(v, &mut x);
            assert_eq!(
                (x.max_fps, x.max_width, x.max_height),
                (30, 1920, 1080),
                "{v:?}"
            );
        }
        for v in ["0.2.2", "0.2.10", "0.3.0", "0.3.1", "1.0.0"] {
            let mut x = q();
            cap_for_old_sender(Some(v), &mut x);
            assert_eq!(
                (x.max_fps, x.max_width, x.max_height),
                (60, 2560, 1600),
                "{v}"
            );
        }
    }

    /// `NotSameNetwork` is only for a link that is Ready but not on a direct path;
    /// every state where the link is being made again is `LinkNotReady`.
    #[test]
    fn not_same_network_is_only_for_a_real_mismatch() {
        let states = [
            LinkState::Connecting,
            LinkState::Authenticating,
            LinkState::VersionCheck,
            LinkState::PremiumCheck,
            LinkState::Ready,
            LinkState::UpdateNeeded,
            LinkState::Updating,
            LinkState::PremiumNeeded,
            LinkState::Reconnecting,
            LinkState::Asleep,
            LinkState::WaitingDirect,
            LinkState::Closed,
        ];
        let paths = [
            PathStatus::DirectThisComputer,
            PathStatus::DirectSameNetwork,
            PathStatus::DirectInternet,
            PathStatus::Relayed,
            PathStatus::Waiting("no direct path yet".into()),
            PathStatus::AsleepOffline,
        ];
        let mut real_mismatches = 0;
        for state in states {
            for path in &paths {
                let verdict = link_verdict("Omen", state, path);
                match (state, path) {
                    (LinkState::Ready, p) if direct_link(p) => assert!(verdict.is_ok()),
                    (LinkState::Ready, PathStatus::Relayed) => {
                        real_mismatches += 1;
                        assert_eq!(verdict.unwrap_err().0, RefuseReason::NotSameNetwork);
                    }
                    _ => {
                        let (reason, message) = verdict.unwrap_err();
                        assert_eq!(
                            reason,
                            RefuseReason::LinkNotReady,
                            "{state:?} on {path:?} is a blip, not a mismatch"
                        );
                        assert!(reason.is_retryable());
                        assert!(message.contains("Omen"));
                    }
                }
            }
        }
        assert_eq!(real_mismatches, 1, "only Ready on a relay");
        assert!(!RefuseReason::NotSameNetwork.is_retryable());
    }

    #[test]
    fn a_stalled_record_says_why_and_how_long_it_will_still_try() {
        let r = stalled_record("Omen", link_screen::StallReason::LinkNotReady, 4_000);
        assert_eq!(r["type"], "stalled");
        assert_eq!(r["reason"], "link_not_ready");
        assert_eq!(r["retrying"], true);
        assert_eq!(r["waited_ms"], 4_000);
        assert_eq!(r["gives_up_in_ms"], 26_000);
        let late = stalled_record("Omen", link_screen::StallReason::PicturesStopped, 99_000);
        assert_eq!(late["gives_up_in_ms"], 0);
    }

    #[test]
    fn the_quality_is_kept_in_the_settings_folder() {
        let dir = std::env::temp_dir().join(format!("evani-link-quality-{}", std::process::id()));
        assert_eq!(load_quality(&dir), Quality::Best);
        save_quality(&dir, Quality::LowDelay).unwrap();
        assert_eq!(load_quality(&dir), Quality::LowDelay);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
