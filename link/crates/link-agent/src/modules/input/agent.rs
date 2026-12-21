//! Shared keyboard and mouse, and "Paste from", in the agent (`link-input`).
//!
//! Rules: both switches ("Share keyboard and mouse", "Share what I copy") are off on
//! every computer until the owner turns them on, and they need Evani Premium; a
//! paired computer may control this one, or paste what was copied here, only when
//! the owner ticked it by name on this computer. The trust check
//! ([`AgentHost::check`]) runs before anything else on an input stream is read.
//!
//! Settings live in `shared-input.json` in the settings folder. Copied files are
//! fetched through the transfer engine (purpose `Clipboard`), into the cache
//! folder first.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

use iroh::{EndpointId, endpoint::Connection};
use link_api::{self as api, ApiError, ApiResult, Event};
use link_core::{
    handshake::{Entitlement, LinkState},
    path::{self, Place},
};
use link_input::{
    FetchTo, Host, Hotkey, InputConfig, Mode, Os, PairLayout, PeerState, Refuse, Screens, Side,
    Stamp, Use, platform::System, service::BoxFut,
};
use link_proto::{TransferId, TransferPurpose};
use link_transfer::{Outgoing, ReceivePlan, new_transfer_id};
use tracing::{info, warn};

use crate::product::{Product, convert, peerlink};

/// The settings file in the settings folder.
pub const INPUT_SETTINGS_FILE: &str = "shared-input.json";

/// Test hook: `synthetic` runs the feature on stand-ins (no real mouse, keyboard or
/// clipboard is touched); the agent tests always set it.
pub const TEST_INPUT_ENV: &str = "EVANI_LINK_TEST_INPUT";

pub fn load_settings(dir: &Path) -> api::InputSettings {
    std::fs::read_to_string(dir.join(INPUT_SETTINGS_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_settings(dir: &Path, s: &api::InputSettings) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(INPUT_SETTINGS_FILE);
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(s).map_err(std::io::Error::other)? + "\n";
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)
}

/// The real system, or stand-ins under the test hook.
pub(crate) fn system() -> System {
    if std::env::var(TEST_INPUT_ENV).is_ok_and(|v| !v.trim().is_empty()) {
        use link_input::platform::synthetic::*;
        let screens = link_input::Screens::single(1920, 1080);
        info!("Shared keyboard and mouse uses stand-ins ({TEST_INPUT_ENV}).");
        return System {
            source: Arc::new(SyntheticSource::new(screens.clone())),
            sink: Arc::new(RecordingSink::new(screens)),
            clipboard: Arc::new(MemoryClipboard::default()),
            drag: Arc::new(link_input::drag::NoDrag),
        };
    }
    link_input::platform::system()
}

fn side_of(s: api::ScreenSide) -> Option<Side> {
    match s {
        api::ScreenSide::Left => Some(Side::Left),
        api::ScreenSide::Right => Some(Side::Right),
        api::ScreenSide::Above => Some(Side::Above),
        api::ScreenSide::Below => Some(Side::Below),
        api::ScreenSide::None => None,
    }
}

fn screen_side(s: Option<Side>) -> api::ScreenSide {
    match s {
        Some(Side::Left) => api::ScreenSide::Left,
        Some(Side::Right) => api::ScreenSide::Right,
        Some(Side::Above) => api::ScreenSide::Above,
        Some(Side::Below) => api::ScreenSide::Below,
        None => api::ScreenSide::None,
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn api_stamp(s: &Stamp) -> api::LayoutStamp {
    api::LayoutStamp {
        version: s.version,
        saved_unix_ms: s.saved_unix_ms,
        by: api::DeviceId::from_bytes(&s.by),
        by_name: s.by_name.clone(),
    }
}

fn input_stamp(s: &api::LayoutStamp) -> Stamp {
    Stamp {
        version: s.version,
        saved_unix_ms: s.saved_unix_ms,
        by: s.by.to_bytes(),
        by_name: s.by_name.clone(),
    }
}

/// Monitors as the API shows them (at most 16).
pub(crate) fn monitor_boxes(s: &Screens) -> Vec<api::MonitorBox> {
    s.monitors
        .iter()
        .filter(|m| m.rect.w > 0 && m.rect.h > 0)
        .take(link_input::arrange::MAX_MONITORS)
        .map(monitor_box)
        .collect()
}

/// One monitor as the API shows it.
pub(crate) fn monitor_box(m: &link_input::Monitor) -> api::MonitorBox {
    api::MonitorBox {
        x: m.rect.x,
        y: m.rect.y,
        w: m.rect.w,
        h: m.rect.h,
        scale_pct: (m.scale * 100.0).round().clamp(10.0, 1000.0) as u32,
    }
}

/// What the agent gives the input service.
pub(crate) struct AgentHost {
    pub p: Weak<Product>,
}

impl AgentHost {
    fn product(&self) -> Option<Arc<Product>> {
        self.p.upgrade()
    }
}

impl Host for AgentHost {
    fn shared_keyboard(&self, peer: &EndpointId) -> bool {
        let Some(p) = self.product() else {
            return false;
        };
        if p.saved_screen_target() != Some(*peer)
            || p.paused.load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        let s = p.input_settings();
        let settings = s.peer(&convert::device_id(peer));
        s.enabled && settings.allowed && s.sharing_for(&settings).keyboard
    }
    fn sharing_pointer(&self, peer: &EndpointId) -> bool {
        self.product().is_some_and(|p| {
            !p.paused.load(std::sync::atomic::Ordering::SeqCst)
                && p.screen.sharing()
                && p.screen_lend(peer).is_ok()
                && p.screen_sound.screen_target().is_none_or(|id| id == *peer)
        })
    }
    fn codex_screen(&self) -> bool {
        self.product().is_some_and(|p| {
            !p.paused.load(std::sync::atomic::Ordering::SeqCst)
                && p.peripherals
                    .share_screen
                    .load(std::sync::atomic::Ordering::SeqCst)
                && p.screen.sharing()
        })
    }
    fn accept_drop(
        &self,
        peer: EndpointId,
        id: [u8; 16],
        size: u64,
        digest: [u8; 32],
    ) -> BoxFut<'static, Result<(), String>> {
        let product = self.product();
        Box::pin(async move {
            let p = product.ok_or("Link is closing.")?;
            let req = api::AppFileExpect {
                from: convert::device_id(&peer),
                channel: link_proto::assist::CHANNEL.into(),
                size,
                sha256: api::Sha256Hex::from_bytes(&digest),
            };
            req.validate().map_err(|e| e.message)?;
            p.app_expect_file(&api::AppId::from_bytes(&id), req)
                .await
                .map_err(|e| e.message)?;
            Ok(())
        })
    }
    fn check(&self, peer: &EndpointId, what: Use) -> Result<(), (Refuse, String)> {
        let Some(p) = self.product() else {
            return Err((Refuse::Failed, "Evani.Link is stopping.".into()));
        };
        let me = p.device_name.clone();
        let (trusted, name) = {
            let list = p.paired_list();
            (
                list.refusal().is_none() && list.contains(peer),
                list.get(peer).map(|d| d.name.clone()),
            )
        };
        let Some(name) = name.filter(|_| trusted) else {
            return Err((
                Refuse::NotPaired,
                "Only your paired computers can use this.".into(),
            ));
        };
        // "Allow peripherals" off for it (0.6.4): its own tick can't let it in.
        if p.peripherals_choice(peer) == crate::product::peripherals::Choice::Off {
            return Err((
                Refuse::NotAllowed,
                format!("Allow peripherals is off for {name} on {me}."),
            ));
        }
        if !p.input_premium() {
            return Err((
                Refuse::NoPremium,
                format!("Shared keyboard and mouse needs Evani Premium, and {me} doesn't have it."),
            ));
        }
        let st = p.node.peer(peer);
        if st
            .as_ref()
            .is_some_and(|s| s.state == LinkState::PremiumNeeded)
        {
            return Err((
                Refuse::NoPremium,
                format!("Shared keyboard and mouse needs Evani Premium on {name} too."),
            ));
        }
        let settings = p.input_settings();
        let saved = settings.peer(&convert::device_id(peer));
        let allowed = match what {
            Use::Clipboard => settings.sharing_for(&saved).clipboard,
            Use::Control | Use::Files => saved.allowed,
        };
        if !allowed {
            let what = match what {
                Use::Control => "use it with its mouse and keyboard",
                Use::Clipboard => "paste what was copied on it",
                Use::Files => "copy files dragged from it",
            };
            return Err((
                Refuse::NotAllowed,
                format!(
                    "{me} hasn't allowed {name} to {what}. On {me}, open Evani.Link, Keyboard & mouse, and tick {name}."
                ),
            ));
        }
        match st {
            Some(s) if s.state == LinkState::Ready => Ok(()),
            _ => Err((Refuse::Failed, format!("{name} isn't linked right now."))),
        }
    }

    fn connection(&self, peer: &EndpointId) -> Option<Connection> {
        self.product()?.node.connection(peer)
    }

    fn peer_name(&self, peer: &EndpointId) -> String {
        self.product()
            .and_then(|p| p.node.peer(peer).map(|s| s.name))
            .unwrap_or_else(|| "Your other computer".into())
    }

    fn linked_peers(&self) -> Vec<EndpointId> {
        self.product()
            .map(|p| {
                p.node
                    .peers()
                    .into_iter()
                    .filter(|s| s.state == LinkState::Ready)
                    .map(|s| s.key)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn send_files(
        &self,
        peer: EndpointId,
        offer: u64,
        files: Vec<(String, PathBuf)>,
    ) -> BoxFut<'static, Result<([u8; 16], u64, u64), String>> {
        let p = self.product();
        Box::pin(async move {
            let p = p.ok_or("Evani.Link is stopping.")?;
            let conn = p
                .node
                .connection(&peer)
                .ok_or("The other computer isn't linked right now.")?;
            let name = p.node.peer(&peer).map(|s| s.name).unwrap_or_default();
            let out = Outgoing::from_files(
                new_transfer_id(),
                TransferPurpose::Clipboard { offer },
                files,
            )
            .await
            .map_err(|e| e.to_string())?;
            let id = out.id();
            let count = out.manifest.files.len() as u64;
            let total = out.total_bytes();
            let tp = link_transfer::Peer::new(peer, name.clone()).with_gate(peerlink::gate(
                p.node.clone(),
                peer,
                name.clone(),
            ));
            let task = p.hub.send(conn, tp, Arc::new(out));
            tokio::spawn(async move {
                match task.wait().await {
                    Ok(_) => info!("Copied files went to {name}."),
                    Err(e) => warn!("Copied files to {name} stopped: {e}"),
                }
            });
            Ok((id.0, count, total))
        })
    }

    fn expect_files(&self, peer: EndpointId, offer: u64, dest: PathBuf) {
        if let Some(p) = self.product() {
            p.expected.expect(
                peer,
                TransferPurpose::Clipboard { offer },
                ReceivePlan {
                    dest,
                    allowed_bytes: None,
                },
            );
        }
    }

    fn wait_files(
        &self,
        peer: EndpointId,
        offer: u64,
        transfer: [u8; 16],
    ) -> BoxFut<'static, Result<Vec<PathBuf>, String>> {
        let p = self.product();
        Box::pin(async move {
            let p = p.ok_or("Evani.Link is stopping.")?;
            let r = p.hub.wait_received(&peer, &TransferId(transfer)).await;
            p.expected
                .forget(&peer, &TransferPurpose::Clipboard { offer });
            r.map(|r| r.files.clone()).map_err(|e| e.to_string())
        })
    }

    fn staging_dir(&self) -> PathBuf {
        self.product()
            .map(|p| p.agent.dirs().cache.join("clipboard"))
            .unwrap_or_else(|| std::env::temp_dir().join("evani-link-clipboard"))
    }

    fn over_internet(&self, peer: &EndpointId) -> bool {
        self.product()
            .is_some_and(|p| p.peer_place(peer) == Some(Place::Internet))
    }

    /// Where dragged files go when they are let go where nothing takes files.
    fn downloads_dir(&self) -> Option<PathBuf> {
        dirs::download_dir()
    }
    fn layout(&self, peer: &EndpointId) -> Option<PairLayout> {
        let p = self.product()?;
        let set = p.input_settings().peer(&convert::device_id(peer));
        Some(PairLayout {
            side: side_of(set.side),
            stamp: input_stamp(set.saved.as_ref()?),
        })
    }

    fn adopt_layout(&self, peer: &EndpointId, l: PairLayout) {
        let Some(p) = self.product() else { return };
        let id = convert::device_id(peer);
        let changed = p.update_input_settings(|s| {
            let mut set = s.peer(&id);
            // Only if it is still the newest (a save here may have come in between).
            if set
                .saved
                .as_ref()
                .is_some_and(|cur| !l.stamp.newer_than(&input_stamp(cur)))
            {
                return false;
            }
            set.side = screen_side(l.side);
            set.saved = Some(api_stamp(&l.stamp));
            s.peers.retain(|x| x.id != id);
            s.peers.push(set);
            true
        });
        if changed {
            p.apply_input();
            p.publish_input();
        }
    }

    fn peer_screens(&self, peer: &EndpointId, screens: Screens) {
        let Some(p) = self.product() else { return };
        let id = convert::device_id(peer);
        let boxes = monitor_boxes(&screens);
        let changed = p.update_input_settings(|s| {
            let mut set = s.peer(&id);
            if set.screen == boxes {
                return false;
            }
            set.screen = boxes.clone();
            s.peers.retain(|x| x.id != id);
            s.peers.push(set);
            true
        });
        if changed {
            p.publish_input();
        }
    }
}

/// Reads a switch hotkey: two modifiers and a key, not the release hotkey.
fn parse_switch(text: &str, release: &Hotkey) -> Result<Hotkey, String> {
    let h = Hotkey::parse(text)?;
    if h == *release {
        return Err(format!(
            "{} is already the hotkey that takes the mouse and keyboard back. Pick another.",
            h.text()
        ));
    }
    Ok(h)
}

impl Product {
    pub(crate) fn input_settings(&self) -> api::InputSettings {
        self.input_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Where the link to `peer` runs now, from its live connection (the owner's
    /// Settings choice and the test hook applied): `None` when it isn't linked on
    /// a direct path.
    pub(crate) fn peer_place(&self, peer: &EndpointId) -> Option<Place> {
        let conn = self.node.connection(peer)?;
        path::place(&conn)
    }

    /// Applies the network choice (Settings, or the test hook when it's Auto).
    /// With "Same network only" a link never counts as the internet (the choice
    /// "internet" and the test hook are ignored), so the internet screen view
    /// never starts.
    pub(crate) fn apply_network_choice(&self) {
        let local = self.node.link_scope().is_local();
        let place = match self.input_settings().network {
            api::NetworkChoice::Home => Some(Place::Home),
            _ if local => None,
            api::NetworkChoice::Auto => path::test_place(),
            api::NetworkChoice::Internet => Some(Place::Internet),
        };
        if path::place_override() != place {
            info!(
                "Links count as {}.",
                place.map_or("the connection says", |p| p.words())
            );
        }
        path::set_place_override(place);
    }

    /// Tells the input service which computers are over the internet now.
    pub(crate) fn refresh_places(&self) {
        let set: HashSet<EndpointId> = self
            .node
            .peers()
            .into_iter()
            .filter(|s| s.state == LinkState::Ready)
            .filter(|s| self.peer_place(&s.key) == Some(Place::Internet))
            .map(|s| s.key)
            .collect();
        if set != self.input.internet() {
            self.input.set_internet(set);
            self.bus.publish(Event::Input {
                input: Box::new(self.input_state()),
            });
        }
    }

    /// The switch hotkey of each paired computer (saved, or Alt+Shift+1 for the
    /// first, Alt+Shift+2 for the second ...), and this computer's own (none
    /// unless the owner set one, 0.5.3).
    fn switch_hotkeys(
        &self,
        s: &api::InputSettings,
    ) -> (Option<Hotkey>, Vec<(EndpointId, Hotkey)>) {
        let release = Hotkey::parse(&s.hotkey).unwrap_or_default();
        let own = s
            .own_switch_hotkey
            .clone()
            .and_then(|t| parse_switch(&t, &release).ok());
        let peers = self
            .paired_list()
            .devices()
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let key = d.endpoint_id()?;
                let text = s
                    .peer(&convert::device_id(&key))
                    .switch_hotkey
                    .or_else(|| api::default_switch_hotkey(i + 1))?;
                Some((key, parse_switch(&text, &release).ok()?))
            })
            .collect();
        (own, peers)
    }

    /// Changes the saved settings under the lock and writes them when `f` says it
    /// changed something. Returns whether it did.
    pub(crate) fn update_input_settings(
        &self,
        f: impl FnOnce(&mut api::InputSettings) -> bool,
    ) -> bool {
        let mut g = self
            .input_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut s = g.clone();
        if !f(&mut s) {
            return false;
        }
        if let Err(e) = save_settings(&self.dir, &s) {
            warn!("The shared keyboard and mouse settings couldn't be saved: {e}");
        }
        *g = s;
        true
    }

    fn publish_input(&self) {
        self.bus.publish(Event::Input {
            input: Box::new(self.input_state()),
        });
    }

    /// Premium allows the feature on this computer.
    pub(crate) fn input_premium(&self) -> bool {
        !self.opts().force_no_premium && self.ent.own_premium_ok()
    }

    /// The service's settings from the saved ones (both switches stay off without
    /// Premium).
    fn input_config(&self) -> InputConfig {
        let s = self.input_settings();
        let premium = self.input_premium();
        let mut c = InputConfig::new(&self.device_name);
        c.os = Os::this();
        c.enabled = s.enabled && premium;
        // The clipboard goes with the shared keyboard and mouse (0.6.5): Evani.App's
        // one switch (Allow peripherals) turns that on, and nothing else is needed.
        c.clipboard = s.shares_copies() && premium;
        c.hotkey = Hotkey::parse(&s.hotkey).unwrap_or_default();
        c.swap_ctrl_cmd = s.swap_ctrl_cmd;
        c.layout = self
            .paired_list()
            .devices()
            .iter()
            .filter_map(|d| {
                let key = d.endpoint_id()?;
                let saved = s.peer(&convert::device_id(&key));
                if !s.sharing_for(&saved).keyboard {
                    return None;
                }
                let side = side_of(saved.side)?;
                Some((key, side))
            })
            .collect();
        let (own, switch) = self.switch_hotkeys(&s);
        c.own_switch = own;
        c.switch_keys = switch
            .into_iter()
            .filter(|(k, _)| s.sharing_for(&s.peer(&convert::device_id(k))).keyboard)
            .collect();
        c
    }

    pub(crate) fn apply_input(&self) {
        self.apply_network_choice();
        self.input.set_config(self.input_config());
        self.refresh_places();
    }

    /// Wiring done once at start: settings in, status and offers out.
    pub(crate) fn start_input(self: &Arc<Self>) {
        self.apply_network_choice();
        self.input.restore_config(self.input_config());
        self.refresh_places();
        let weak = Arc::downgrade(self);
        let mut status = self.input.subscribe();
        tokio::spawn(async move {
            while status.changed().await.is_ok() {
                let Some(p) = weak.upgrade() else { return };
                p.bus.publish(Event::Input {
                    input: Box::new(p.input_state()),
                });
            }
        });
        // The place of each link can change while it is up (a laptop that left
        // home): looked at every second.
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(p) = weak.upgrade() else { return };
                p.refresh_places();
            }
        });
        let weak = Arc::downgrade(self);
        let mut offers = self.input.subscribe_offers();
        tokio::spawn(async move {
            while offers.changed().await.is_ok() {
                let Some(p) = weak.upgrade() else { return };
                p.bus.publish(Event::Clipboard {
                    clipboard: Box::new(p.clipboard_state()),
                });
            }
        });
        self.sync_paste_menu();
    }

    /// A peer's link changed.
    pub(crate) fn input_on_peer(&self, st: &link_core::node::PeerStatus) {
        self.refresh_places();
        self.input.on_link(st.key, st.state == LinkState::Ready);
    }

    /// The pairings changed (a computer was paired or removed).
    pub(crate) fn input_pairings_changed(&self) {
        self.apply_input();
        self.sync_paste_menu();
    }

    fn api_ref(&self, key: &EndpointId) -> api::InputPeerRef {
        api::InputPeerRef {
            id: convert::device_id(key),
            name: self
                .node
                .peer(key)
                .map(|s| s.name)
                .unwrap_or_else(|| "Your other computer".into()),
        }
    }

    pub(crate) fn input_state(&self) -> api::InputState {
        let s = self.input_settings();
        let st = self.input.status();
        let premium = self.input_premium();
        let (accessibility_trusted, capture_ready) = self.input.capture_health();
        let (mode, other) = match st.mode {
            Mode::Off => ("off", None),
            Mode::Ready if accessibility_trusted == Some(false) => ("waiting_permission", None),
            Mode::Ready if !capture_ready || st.problem.is_some() => ("capture_error", None),
            Mode::Ready => ("ready", None),
            Mode::Controlling(k) => ("controlling", Some(k)),
            Mode::Controlled(k) => ("controlled", Some(k)),
        };
        let other_ref = other.map(|k| self.api_ref(&k));
        let internet = self.input.internet();
        let cfg = self.input.config();
        let cfg_sharing = cfg.clipboard;
        let switch_text = |k: &EndpointId| {
            cfg.switch_keys
                .iter()
                .find(|(p, _)| p == k)
                .map(|(_, h)| h.text())
                .unwrap_or_default()
        };
        let remote_view = match (st.mode, &other_ref, &st.view) {
            (Mode::Controlling(k), Some(r), Some(v)) if v.peer == k => {
                let hotkey = switch_text(&k);
                let release = Hotkey::parse(&s.hotkey).unwrap_or_default().text();
                let mut back: Vec<String> = Vec::new();
                for h in [
                    hotkey.clone(),
                    cfg.own_switch
                        .as_ref()
                        .map(|h| h.text())
                        .unwrap_or_default(),
                    release,
                ] {
                    if !h.is_empty() && !back.contains(&h) {
                        back.push(h);
                    }
                }
                let over_internet = internet.contains(&k);
                Some(api::RemoteView {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    monitor: monitor_box(&v.monitor),
                    monitor_index: v.monitor_index as u32,
                    remote_monitor: v.remote_monitor,
                    remote_monitors: v.remote_monitors,
                    by: match v.by {
                        link_input::ViewBy::Hotkey => "hotkey",
                        link_input::ViewBy::Api => "api",
                    }
                    .into(),
                    hotkey,
                    back: back.join(" or "),
                    place: self
                        .peer_place(&k)
                        .map(|p| p.tag().to_string())
                        .unwrap_or_default(),
                    stream: format!(
                        "/v1/screen/sources/{}/stream?{}",
                        r.id.as_str(),
                        api::view_stream_query(over_internet)
                    ),
                    full: v.full,
                })
            }
            _ => None,
        };
        let peers = self
            .paired_list()
            .devices()
            .iter()
            .filter_map(|d| {
                let key = d.endpoint_id()?;
                let id = convert::device_id(&key);
                let set = s.peer(&id);
                let ps = self.node.peer(&key);
                let linked = ps.as_ref().is_some_and(|x| x.state == LinkState::Ready);
                let os = ps.as_ref().and_then(|x| x.os.clone()).unwrap_or_default();
                let name = d.name.clone();
                let svc = st
                    .peers
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.clone());
                let place = if linked {
                    self.peer_place(&key)
                } else {
                    None
                };
                let switch = switch_text(&key);
                let (state, text) = if other == Some(key) && mode == "controlling" {
                    (
                        "controlling",
                        format!("This PC's mouse and keyboard are on {name}."),
                    )
                } else if other == Some(key) && mode == "controlled" {
                    ("controlled_by", format!("{name} is using this PC."))
                } else if mode == "off" {
                    ("off", "Share keyboard and mouse is off.".to_string())
                } else if !s.sharing_for(&set).keyboard {
                    ("off", format!("Sending this keyboard and mouse to {name} is off."))
                } else if !linked {
                    ("offline", format!("{name} isn't linked right now."))
                } else if place == Some(Place::Internet) {
                    match svc {
                        Some(PeerState::Ready) if !switch.is_empty() => (
                            "ready",
                            format!("Linked over the internet. Press {switch} to use {name} full screen."),
                        ),
                        Some(PeerState::Ready) => (
                            "ready",
                            format!("Linked over the internet. Give {name} a switch hotkey to use it full screen."),
                        ),
                        Some(PeerState::Refused { message, .. }) => ("refused", message),
                        _ if switch.is_empty() => (
                            "ready",
                            format!("Linked over the internet. Give {name} a switch hotkey to use it full screen."),
                        ),
                        _ => ("connecting", format!("Asking {name}…")),
                    }
                } else if set.side == api::ScreenSide::None {
                    match svc {
                        Some(PeerState::Ready) if !switch.is_empty() => (
                            "ready",
                            format!("Not placed next to this PC. Press {switch} to use {name} full screen."),
                        ),
                        Some(PeerState::Refused { message, .. }) => ("refused", message),
                        _ => ("ready", format!("{name} isn't placed next to this PC.")),
                    }
                } else {
                    match svc {
                        Some(PeerState::Ready) if !switch.is_empty() => (
                            "ready",
                            format!(
                                "Move the pointer off the {} edge to use {name}, or press {switch} to use it full screen.",
                                api::side_word(set.side)
                            ),
                        ),
                        Some(PeerState::Ready) => (
                            "ready",
                            format!(
                                "Move the pointer off the {} edge to use {name}.",
                                api::side_word(set.side)
                            ),
                        ),
                        Some(PeerState::Refused { message, .. }) => ("refused", message),
                        Some(PeerState::Offline) => {
                            ("offline", format!("{name} isn't linked right now."))
                        }
                        _ => ("connecting", format!("Asking {name}…")),
                    }
                };
                Some(api::InputPeer {
                    id,
                    name,
                    os,
                    side: set.side,
                    allowed: set.allowed,
                    sharing: Some(s.sharing_for(&set)),
                    linked,
                    state: state.into(),
                    text,
                    place: place.map(|p| p.tag().to_string()).unwrap_or_default(),
                    switch_hotkey: switch,
                    saved: set.saved.clone(),
                    screen: set.screen.clone(),
                })
            })
            .collect();
        api::InputState {
            capture_ready,
            accessibility_trusted,
            enabled: s.enabled,
            clipboard: s.clipboard,
            hotkey: Hotkey::parse(&s.hotkey).unwrap_or_default().text(),
            swap_ctrl_cmd: s.swap_ctrl_cmd,
            premium,
            mode: mode.into(),
            text: api::input_text(
                if remote_view.is_some() {
                    "viewing"
                } else {
                    mode
                },
                other_ref.as_ref(),
                &s.hotkey,
            ),
            other: other_ref,
            peers,
            problem: if premium {
                st.problem
            } else {
                Some("Shared keyboard and mouse needs Evani Premium on this PC.".into())
            },
            notice: st.notice,
            limits: api::input_limits(),
            own_switch_hotkey: cfg.own_switch.map(|h| h.text()).unwrap_or_default(),
            network: s.network.name().into(),
            remote_view,
            alert_seq: st.alert.as_ref().map_or(0, |(n, _)| *n),
            alert: st.alert.map(|(_, t)| t),
            screen: monitor_boxes(&self.input.screens()),
            last_saved: s.last_saved(),
            sharing_copies: cfg_sharing,
        }
    }

    fn offer_view(&self, key: &EndpointId, o: &link_input::ClipOffer) -> api::ClipboardOffer {
        let (kind, count, bytes) = match &o.kind {
            // Formatted text is text to everything that reads this.
            link_input::ClipKind::Text { .. } | link_input::ClipKind::Rich { .. } => {
                ("text", None, None)
            }
            link_input::ClipKind::Image { png_bytes, .. } => ("image", None, Some(*png_bytes)),
            link_input::ClipKind::Files {
                count, total_bytes, ..
            } => ("files", Some(*count), Some(*total_bytes)),
        };
        api::ClipboardOffer {
            peer: self.api_ref(key),
            kind: kind.into(),
            copied_unix_ms: o.copied_unix_ms,
            text: link_input::clip::describe(&o.kind),
            count,
            bytes,
        }
    }

    pub(crate) fn clipboard_state(&self) -> api::ClipboardState {
        let me = self.node.id();
        api::ClipboardState {
            sharing: self.input.config().clipboard,
            own: self.input.own_offer().map(|o| self.offer_view(&me, &o)),
            peers: self
                .input
                .offers()
                .iter()
                .map(|(k, o)| self.offer_view(k, o))
                .collect(),
            why: self.input.status().clip_why,
        }
    }

    /// `PUT /v1/input`.
    pub(crate) fn api_set_input(&self, patch: api::InputPatch) -> ApiResult<api::InputState> {
        let mut g = self
            .input_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut s = g.clone();
        let me = self.node.id();
        let mut placed = Vec::new();
        let turning_on = patch.enabled == Some(true)
            || patch.clipboard == Some(true)
            || patch.share.as_ref().is_some_and(|change| change.allowed);
        if turning_on && !self.input_premium() {
            return Err(ApiError::premium_needed(
                "Shared keyboard and mouse needs Evani Premium on this PC.",
            ));
        }
        if let Some(change) = &patch.share {
            let key = convert::endpoint_id(&change.id).ok_or_else(ApiError::unknown_peer)?;
            if change.allowed
                && change.device != api::InputDevice::Keyboard
                && self.peripherals_choice(&key) == crate::product::peripherals::Choice::Off
            {
                return Err(ApiError::conflict(
                    "conflict",
                    "This computer is blocked by the saved peripheral settings.",
                ));
            }
            let paired: Vec<_> = self
                .paired_list()
                .keys()
                .iter()
                .map(convert::device_id)
                .collect();
            s.choose(&paired, change)?;
            if change.allowed
                && matches!(
                    change.device,
                    api::InputDevice::Control | api::InputDevice::KeyboardMouse
                )
            {
                placed.push(key);
            }
        }
        if let Some(h) = &patch.hotkey {
            let hk = Hotkey::parse(h).map_err(ApiError::bad_request)?;
            s.hotkey = hk.text();
        }
        if let Some(v) = patch.enabled {
            s.enabled = v;
        }
        if let Some(v) = patch.clipboard {
            s.clipboard = v;
            // "Share what I copy" switched off by hand means off: the clipboard no
            // longer goes with the keyboard and mouse either. On puts both back.
            s.clipboard_with_input = v;
        }
        if let Some(v) = patch.clipboard_with_input {
            s.clipboard_with_input = v;
        }
        if let Some(v) = patch.swap_ctrl_cmd {
            s.swap_ctrl_cmd = v;
        }
        if let Some(n) = patch.network {
            s.network = n;
        }
        let release = Hotkey::parse(&s.hotkey).unwrap_or_default();
        let read_switch = |t: &str| -> ApiResult<Option<String>> {
            if t.trim().is_empty() {
                return Ok(None);
            }
            parse_switch(t, &release)
                .map(|h| Some(h.text()))
                .map_err(ApiError::bad_request)
        };
        if let Some(h) = &patch.own_switch_hotkey {
            s.own_switch_hotkey = read_switch(h)?;
        }
        for pp in &patch.peers {
            let known =
                convert::endpoint_id(&pp.id).is_some_and(|k| self.paired_list().contains(&k));
            if !known {
                return Err(ApiError::unknown_peer());
            }
            let mut set = s.peer(&pp.id);
            if let Some(side) = pp.side {
                // Every save of a place is stamped: one more than the newest version
                // seen for the pair, the time, and this computer.
                set.side = side;
                let last = set.saved.as_ref().map(input_stamp);
                let stamp =
                    Stamp::next(last.as_ref(), unix_ms(), *me.as_bytes(), &self.device_name);
                set.saved = Some(api_stamp(&stamp));
                if let Some(k) = convert::endpoint_id(&pp.id) {
                    placed.push(k);
                }
            }
            if let Some(a) = pp.allowed {
                set.allowed = a;
                if !a && let Some(flags) = set.sharing.as_mut() {
                    flags.clipboard = false;
                }
                // Ticked just now: only a ticked computer's arrangement is used, so
                // swap with it again (it may have saved one while it wasn't).
                if a && let Some(k) = convert::endpoint_id(&pp.id)
                    && !placed.contains(&k)
                {
                    placed.push(k);
                }
            }
            if let Some(h) = &pp.switch_hotkey {
                set.switch_hotkey = read_switch(h)?;
            }
            s.peers.retain(|x| x.id != set.id);
            s.peers.push(set);
        }
        // Forget computers that are no longer paired.
        let paired: Vec<api::DeviceId> = self
            .paired_list()
            .keys()
            .iter()
            .map(convert::device_id)
            .collect();
        s.peers.retain(|x| paired.contains(&x.id));
        // No two computers on one switch hotkey.
        {
            let (own, peers) = self.switch_hotkeys(&s);
            let mut seen: Vec<Hotkey> = own.into_iter().collect();
            for (_, h) in peers {
                if seen.contains(&h) {
                    return Err(ApiError::bad_request(format!(
                        "{} is the switch hotkey of two computers. Give each its own.",
                        h.text()
                    )));
                }
                seen.push(h);
            }
        }
        save_settings(&self.dir, &s)
            .map_err(|e| ApiError::unavailable(format!("The settings couldn't be saved: {e}.")))?;
        *g = s;
        drop(g);
        // The other computer gets the new arrangement at once when it is linked
        // (else when it links up next).
        for k in placed {
            self.input.sync_layout(k);
        }
        self.apply_input();
        // Drop the session immediately if this save removed its permission.
        let _ = self.input.codex_status();
        self.sync_paste_menu();
        let st = self.input_state();
        self.bus.publish(Event::Input {
            input: Box::new(st.clone()),
        });
        Ok(st)
    }

    /// `POST /v1/clipboard/{id}/paste`.
    pub(crate) async fn api_paste_from(
        &self,
        id: &api::DeviceId,
        req: api::PasteRequest,
    ) -> ApiResult<api::PasteResult> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        if !self.input_premium() {
            return Err(ApiError::premium_needed(
                "Paste from needs Evani Premium on this PC.",
            ));
        }
        let to = match &req.into {
            Some(dir) => {
                let d = PathBuf::from(dir);
                if !d.is_absolute() {
                    return Err(ApiError::bad_request("The folder must be a full path."));
                }
                FetchTo::Folder(d)
            }
            None => FetchTo::Clipboard,
        };
        match self.input.fetch(key, to).await {
            Ok(f) => {
                // The log line names the kind and size only, never a file.
                info!("{}", f.log);
                Ok(api::PasteResult {
                    saved: f.saved.iter().map(|p| p.display().to_string()).collect(),
                    text: f.text,
                })
            }
            Err(e) if e.reason == Refuse::NoPremium => Err(ApiError::premium_needed(e.message)),
            Err(e) => Err(ApiError::conflict("conflict", e.message)),
        }
    }

    /// Keeps the Explorer right-click "Paste from" submenu's computers in step with
    /// the pairings, and hides the menu while the feature is off here (both
    /// switches off, or no Premium). Only when the installer added the menu (never
    /// in tests).
    pub(crate) fn sync_paste_menu(&self) {
        #[cfg(windows)]
        {
            if std::env::var_os(crate::product::TEST_BIND_ENV).is_some()
                || std::env::var_os(TEST_INPUT_ENV).is_some()
            {
                return;
            }
            let s = self.input_settings();
            let shown = self.input_premium() && (s.enabled || s.clipboard);
            let peers: Vec<(String, String)> = self
                .paired_list()
                .devices()
                .iter()
                .filter_map(|d| {
                    d.endpoint_id()
                        .map(|k| (convert::device_id(&k).to_string(), d.name.clone()))
                })
                .collect();
            if let Err(e) = paste_menu::sync(&peers, shown) {
                warn!("The Paste from menu couldn't be updated: {e}");
            }
        }
    }
}

/// The Explorer "Paste from" submenu (HKCU, per user). The installer adds the menu
/// itself and its "Newest copy" entry, and removes everything on uninstall; the
/// agent only adds and removes one entry per paired computer.
#[cfg(windows)]
pub mod paste_menu {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ, RegCloseKey, RegDeleteTreeW,
                RegOpenKeyExW, RegSetKeyValueW,
            },
        },
        core::HSTRING,
    };

    /// The installer's parent verb (its presence means "installed").
    pub const PARENT: &str = r"Software\Classes\Directory\Background\shell\EvaniLink.PasteFrom";
    /// Submenu entries for a folder background (and the Desktop) and for a folder.
    pub const BACKGROUND: &str = r"Software\Classes\EvaniLink.PasteFrom.Background\shell";
    pub const FOLDER: &str = r"Software\Classes\EvaniLink.PasteFrom.Folder\shell";

    fn exists(key: &str) -> bool {
        let mut h = HKEY::default();
        // SAFETY: plain registry call; the handle is closed.
        unsafe {
            let r = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                None,
                KEY_READ,
                &mut h,
            );
            if r == ERROR_SUCCESS {
                let _ = RegCloseKey(h);
                true
            } else {
                false
            }
        }
    }

    fn set(key: &str, name: &str, value: &str) -> Result<(), String> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a NUL-terminated UTF-16 buffer of the given size.
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(wide.as_ptr().cast()),
                (wide.len() * 2) as u32,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(r.0 as i32).to_string())
        }
    }

    fn delete_tree(key: &str) -> Result<(), String> {
        // SAFETY: plain registry call.
        let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(r.0 as i32).to_string())
        }
    }

    /// The installer's verbs (folder background, Desktop, folder).
    pub const VERBS: [&str; 3] = [
        PARENT,
        r"Software\Classes\DesktopBackground\shell\EvaniLink.PasteFrom",
        r"Software\Classes\Directory\shell\EvaniLink.PasteFrom",
    ];

    fn delete_value(key: &str, name: &str) -> Result<(), String> {
        use windows::Win32::System::Registry::RegDeleteKeyValueW;
        // SAFETY: plain registry call.
        let r = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name))
        };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(r.0 as i32).to_string())
        }
    }

    /// Rewrites the per-computer entries: (device ID, name) for each paired
    /// computer; `shown: false` hides the whole menu (Explorer's `LegacyDisable`).
    pub fn sync(peers: &[(String, String)], shown: bool) -> Result<(), String> {
        if !exists(PARENT) {
            return Ok(());
        }
        for verb in VERBS {
            if !exists(verb) {
                continue;
            }
            if shown {
                delete_value(verb, "LegacyDisable")?;
            } else {
                set(verb, "LegacyDisable", "")?;
            }
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cli = exe.with_file_name("evani-link.exe");
        let icon = exe.with_file_name("icon.ico");
        for (root, arg) in [(BACKGROUND, "%V"), (FOLDER, "%1")] {
            // Drop old per-computer entries (the installer's "00newest" stays).
            for i in 0..64 {
                delete_tree(&format!(r"{root}\peer{i:02}"))?;
            }
            for (i, (id, name)) in peers.iter().take(64).enumerate() {
                let k = format!(r"{root}\peer{i:02}");
                set(&k, "MUIVerb", &format!("Paste from {name}"))?;
                set(&k, "Icon", &icon.display().to_string())?;
                set(
                    &format!(r"{k}\command"),
                    "",
                    &format!(
                        "\"{}\" paste-from {id} --into \"{arg}\" --window",
                        cli.display()
                    ),
                )?;
            }
        }
        Ok(())
    }
}
