//! Screen sharing in the agent (`link-screen`): "Share this screen", the trust
//! gate, the list of paired computers sharing theirs, and watching one through the
//! local API (`/v1/screen/...`, API.md section 6).
//!
//! A named home connection can resume if the local owner explicitly remembers
//! it. Ordinary shares start off. A stream is answered only for a computer on the
//! paired list (not a refused list) whose link is direct (on this network, this
//! computer or, from 0.5.0, the internet; never a relay), and the check comes
//! before anything else is read or sent. Over the internet a computer this one
//! lets use it with its mouse and keyboard sees it while it does, even with
//! sharing off: that is its full-screen view of this PC.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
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
    Codec, Dialer, Gate, LinkStats, PathCheck, PathFault, ProbeAnswer, Quality, RefuseReason,
    ScreenShare, ShareConfig, ShareStatus, Source, WatchError, WatchRequest,
};
use link_trust::paired::PairedList;
use tokio::sync::mpsc;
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

#[path = "automatic.rs"]
mod automatic;
#[path = "shared.rs"]
mod shared;
#[path = "sound_in.rs"]
mod sound_in;
#[path = "sound_out.rs"]
mod sound_out;
pub(crate) use automatic::AutoShare;
pub(crate) use sound_out::Sharing as SoundSharing;
#[path = "transport.rs"]
mod transport;
pub(crate) use shared::RunningWatches;
use transport::Transport;
pub(crate) use transport::stream_fast;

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
        sound_out::register(self);
        self.start_home_audio();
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
        let target = self.screen_sound.screen_target();
        let own = target.is_some()
            || self
                .peripherals
                .share_screen
                .load(std::sync::atomic::Ordering::SeqCst);
        let lent = !own && self.screen.sharing();
        let mut s = api::ShareState::new(own || lent, watchers);
        self.describe_auto_share(&mut s);
        s.sound = own && self.screen_sound.enabled();
        s.sound_status = self.screen_sound.status();
        s.screen_to = target.map(|key| screen_peer(self, &key));
        if let Some(peer) = &s.screen_to
            && s.watchers.is_empty()
        {
            s.text = format!("Sharing this screen with {}.", peer.name);
        }
        s.sound_to = self
            .screen_sound
            .destination()
            .map(|key| screen_peer(self, &key));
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
        self.restore_auto_share();
        if st.state == LinkState::Ready && home_network(&st.path) {
            self.sync_home_audio(st.key);
        }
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
        req: api::ShareRequest,
    ) -> ApiResult<api::ShareState> {
        let _guard = self
            .auto_share
            .serial
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let api::ShareRequest {
            reconnect,
            sharing: on,
            quality,
            sound,
            to,
        } = req;
        let old_target = self.screen_sound.screen_target();
        if reconnect.is_some() && to.is_none() {
            return Err(ApiError::bad_request("Select one paired home computer."));
        }
        let selected = to.as_ref().and_then(convert::endpoint_id);
        if !on
            && to.is_some()
            && (selected.is_none()
                || old_target.is_some_and(|k| Some(k) != selected)
                || self
                    .peripherals
                    .share_screen
                    .load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err(ApiError::conflict(
                "conflict",
                "The selected screen changed.",
            ));
        }
        let target = match (on, to) {
            (false, _) => None,
            (true, None) => {
                let keep = old_target.or_else(|| self.saved_screen_target());
                if let Some(key) = keep
                    && old_target.is_none()
                {
                    let st = self.screen_link(&key)?;
                    if !home_network(&st.path)
                        || self.paused.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        return Err(ApiError::link_not_ready(
                            "Waiting for your home connection.",
                        ));
                    }
                }
                keep
            }
            (true, Some(id)) => {
                let key = convert::endpoint_id(&id).ok_or_else(ApiError::unknown_peer)?;
                self.screen_link(&key)?;
                Some(key)
            }
        };
        if let Some(q) = quality.map(from_api_quality)
            && self.screen.set_quality(q)
        {
            info!("Screen picture quality: {}.", q.name());
            if let Err(e) = save_quality(&self.dir, q) {
                tracing::warn!("couldn't keep the screen picture quality: {e}");
            }
        }
        let was_active = old_target.is_some()
            || self
                .peripherals
                .share_screen
                .load(std::sync::atomic::Ordering::SeqCst);
        let audio = on && sound.unwrap_or(was_active && self.screen_sound.enabled());
        if !on && reconnect == Some(false) {
            let key = selected
                .filter(|k| Some(*k) == self.saved_screen_target())
                .ok_or_else(|| ApiError::conflict("conflict", "The active connection changed."))?;
            self.disconnect_home_group(key)?;
            if self.screen_sound.destination() == Some(key) {
                self.screen_sound.set_destination(None);
            }
        }
        if reconnect.is_some() || on || quality.is_none() {
            self.remember_share(reconnect, target.or(selected), on, audio)?;
        }
        if !on || target.is_some() {
            self.input.revoke_codex();
        }
        let broad = self
            .peripherals
            .share_screen
            .swap(on && target.is_none(), std::sync::atomic::Ordering::SeqCst);
        let was = broad || old_target.is_some();
        self.screen_sound.set(audio, target);
        if was != on || old_target != target {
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
        Ok(state)
    }

    /// Sound-only grants are local, named and cleared on quit or unpair.
    pub(crate) fn api_set_screen_speaker(
        self: &Arc<Self>,
        req: api::SpeakerRequest,
    ) -> ApiResult<api::ShareState> {
        if let Some(choice) = req.home {
            if req.to.is_some() || req.temporary {
                return Err(ApiError::bad_request("Choose a single Home audio setting."));
            }
            return self.choose_home_audio(choice);
        }
        let _guard = self
            .auto_share
            .serial
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let to = match req.to {
            Some(id) => {
                let key = convert::endpoint_id(&id).ok_or_else(ApiError::unknown_peer)?;
                self.screen_link(&key)?;
                Some(key)
            }
            None => None,
        };
        if !req.temporary {
            self.remember_speaker(to)?;
        }
        self.screen_sound.set_destination(to);
        self.publish_screen_share();
        Ok(self.share_state())
    }

    pub(crate) fn api_screen_sound(
        self: &Arc<Self>,
        id: &api::DeviceId,
        standalone: bool,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        self.screen_link(&key)?;
        let until = if standalone {
            tokio_util::sync::CancellationToken::new()
        } else {
            self.screen_watches.lifetime(&key).ok_or_else(|| {
                ApiError::conflict("conflict", "Open this screen before listening.")
            })?
        };
        self.screen_sound.receiving.listen(self, key, until)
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
        let st = self.screen_link(&key)?;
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
        self.screen_watches.join(self, key, req).await
    }

    /// Check every local reader, including later readers of an existing stream.
    fn screen_link(&self, key: &EndpointId) -> ApiResult<PeerStatus> {
        if !{
            let list = self.paired_list();
            list.refusal().is_none() && list.contains(key)
        } {
            return Err(ApiError::unknown_peer());
        }
        let peer = screen_peer(self, key);
        let st = self.node.peer(key).ok_or_else(ApiError::unknown_peer)?;
        if st.state != LinkState::Ready {
            // Retryable: the link is being made again (or never came up; the person
            // may need to open Evani there, which the message says).
            return Err(ApiError::link_not_ready(format!(
                "{} isn't linked right now. Check that Evani is open on it.",
                peer.name
            )));
        }
        if !direct_link(&st.path)
            || (self.node.link_scope().is_local() && st.path == PathStatus::DirectInternet)
        {
            return Err(ApiError::conflict(
                "conflict",
                format!(
                    "Screen sharing needs a direct link, and {} is on \"{}\".",
                    peer.name,
                    st.path.label()
                ),
            ));
        }
        Ok(st)
    }

    async fn open_screen(&self, key: EndpointId, req: &WatchRequest) -> ApiResult<Transport> {
        let st = self.screen_link(&key)?;
        let peer = screen_peer(self, &key);
        let conn = self.node.connection(&key).ok_or_else(|| {
            ApiError::conflict("conflict", format!("{} isn't linked right now.", peer.name))
        })?;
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
            match link_screen::watch_fast(dial, req).await {
                Ok(w) => return Ok(Transport::Fast(w)),
                Err(WatchError::Refused { reason, message }) => {
                    return Err(refused(self, reason, message));
                }
                Err(WatchError::Failed(e)) => info!(
                    "A screen connection to {} didn't open ({e}); using the link's own stream.",
                    peer.name
                ),
            }
        }
        match link_screen::watch(&conn, req).await {
            Ok(w) => Ok(Transport::classic(w)),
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
