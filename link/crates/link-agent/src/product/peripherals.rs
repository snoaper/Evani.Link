//! "Allow peripherals" in the agent (0.6.4; `link/docs/API.md` section 11): one remembered
//! switch per paired PC that lends it this PC's keyboard and mouse, screen, camera and
//! microphone together.
//!
//! Rules:
//! - Remembered in `peripherals.json` in the settings folder, so it holds from the agent's
//!   start, before Evani.App runs. A file that can't be read or trusted counts as Off for every
//!   PC (fail closed); it is kept (`peripherals.json.damaged`) and replaced only when a `PUT`
//!   sets the switch again.
//! - Not chosen yet (no record for that PC, as right after the update to 0.6.4): the camera
//!   and microphone aren't lent to it, and keyboard and mouse and the screen keep their own
//!   switches for it exactly as before. The update widens nothing.
//! - On ticks that PC in Keyboard & mouse (and turns Keyboard & mouse on) and lends it the
//!   screen, the camera and the microphone. Off unticks it, ends each of its streams at once
//!   (`sharing_stopped`), and no per-device switch lets it back in while it stays off.
//! - Each device keeps its own checks (paired, linked, Premium for keyboard and mouse, the home
//!   network for the camera and microphone); this switch only lends or narrows on top of them.
//!   Streams still start only when someone views or uses them.
//! - A PC on another Evani.Link version never has a `Ready` link, so nothing at all is lent to
//!   it; it shows as `update_needed`.
//! - Evani.App keeps the two PCs' switches the same; this agent decides only for its own devices.

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use iroh::EndpointId;
use link_api::{self as api, ApiError, ApiResult, Event};
use link_core::{
    handshake::LinkState,
    node::{PathStatus, PeerStatus},
};
use link_input::{Host, Use};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{Product, camera, convert, screen};

/// The file in the settings folder.
pub const PERIPHERALS_FILE: &str = "peripherals.json";

/// A file that couldn't be read or trusted is kept under this name when a `PUT` writes a new
/// one.
pub const PERIPHERALS_DAMAGED_FILE: &str = "peripherals.json.damaged";

/// The file's own version: a file with another one is not trusted (fail closed).
const FILE_VERSION: u32 = 1;

/// How long the microphone look is believed (it reads the device list).
const MIC_LOOK_FRESH: Duration = Duration::from_secs(30);

/// The switch for one paired PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// No record (after the update to 0.6.4): the camera and microphone aren't lent, the
    /// keyboard and mouse and the screen follow their own switches as before.
    NotChosen,
    On,
    Off,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedFile {
    version: u32,
    peers: Vec<SavedPeer>,
    // Omit when unused. Older agents reject an unknown field, never falling
    // back to a broader grant when a specific permission has been revoked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    media: Vec<SavedMedia>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedMedia {
    id: api::DeviceId,
    access: api::MediaAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPeer {
    id: api::DeviceId,
    allowed: bool,
    #[serde(default)]
    changed_unix_ms: u64,
}

/// The remembered switches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Book {
    peers: HashMap<EndpointId, (bool, u64)>,
    media: HashMap<EndpointId, api::MediaAccess>,
    /// The file couldn't be read or trusted: the plain sentence. Every PC is Off.
    refused: Option<String>,
}

impl Book {
    pub(crate) fn choice(&self, key: &EndpointId) -> Choice {
        if self.refused.is_some() {
            return Choice::Off;
        }
        match self.peers.get(key) {
            Some((true, _)) => Choice::On,
            Some((false, _)) => Choice::Off,
            None => Choice::NotChosen,
        }
    }

    fn media_access(&self, key: &EndpointId) -> api::MediaAccess {
        if self.refused.is_some() {
            return api::MediaAccess::default();
        }
        let combined = self.choice(key) == Choice::On;
        self.media.get(key).copied().unwrap_or(api::MediaAccess {
            camera: combined,
            mic: combined,
        })
    }

    fn set_media(&mut self, key: EndpointId, device: api::MediaDevice, allowed: bool) {
        let mut access = self.media_access(&key);
        access.set(device, allowed);
        self.media.insert(key, access);
    }

    fn changed_at(&self, key: &EndpointId) -> u64 {
        self.peers.get(key).map(|(_, t)| *t).unwrap_or(0)
    }

    fn refused(why: &str) -> Book {
        Book {
            peers: HashMap::new(),
            media: HashMap::new(),
            refused: Some(format!(
                "Evani.Link couldn't use its Allow peripherals settings ({why}), so they are off for every PC until they are set again."
            )),
        }
    }
}

/// Reads the switches (fail closed): no file is "not chosen" for every PC; a file that can't
/// be read, isn't valid, has another version or names a PC twice is Off for every PC.
pub(crate) fn load(dir: &Path) -> Book {
    match std::fs::read_to_string(dir.join(PERIPHERALS_FILE)) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Book::default(),
        Err(e) => Book::refused(&format!("the file can't be read: {e}")),
    }
}

fn parse(text: &str) -> Book {
    let Ok(file) = serde_json::from_str::<SavedFile>(text) else {
        return Book::refused("the file isn't valid");
    };
    if file.version != FILE_VERSION {
        return Book::refused("the file is from another version");
    }
    let mut peers = HashMap::new();
    for p in file.peers {
        let Some(key) = convert::endpoint_id(&p.id) else {
            return Book::refused("the file names a PC this version can't read");
        };
        if peers.insert(key, (p.allowed, p.changed_unix_ms)).is_some() {
            return Book::refused("the file names a PC twice");
        }
    }
    let mut media = HashMap::new();
    for entry in file.media {
        let Some(key) = convert::endpoint_id(&entry.id) else {
            return Book::refused("a media permission has an invalid computer ID");
        };
        if media.insert(key, entry.access).is_some() {
            return Book::refused("a media permission names a computer twice");
        }
    }
    Book {
        peers,
        media,
        refused: None,
    }
}

/// Writes the switches (temporary file, then rename). A damaged file is kept first.
fn save(dir: &Path, book: &Book) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(PERIPHERALS_FILE);
    let mut peers: Vec<SavedPeer> = book
        .peers
        .iter()
        .map(|(k, (allowed, at))| SavedPeer {
            id: convert::device_id(k),
            allowed: *allowed,
            changed_unix_ms: *at,
        })
        .collect();
    peers.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    let mut media: Vec<_> = book
        .media
        .iter()
        .map(|(key, access)| SavedMedia {
            id: convert::device_id(key),
            access: *access,
        })
        .collect();
    media.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    let file = SavedFile {
        version: FILE_VERSION,
        peers,
        media,
    };
    let text = serde_json::to_string_pretty(&file).map_err(std::io::Error::other)? + "\n";
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)
}

/// The switches and the per-device stops that sit beside them.
pub(crate) struct Peripherals {
    book: Mutex<Book>,
    // Tickets belong to the device, never to a particular dialog. A later
    // Stop makes an earlier grant stale while the OS sheet is still open.
    camera_ticket: AtomicU64,
    mic_ticket: AtomicU64,
    /// The owner's own "Share this screen" (off at every start): what the screen does for a PC
    /// the switch isn't chosen for.
    pub(crate) share_screen: AtomicBool,
    /// The lending PC's Stop for its camera (`PUT /v1/camera` false; not remembered).
    pub(crate) camera_stopped: AtomicBool,
    /// The lending PC's Stop for its microphone (`PUT /v1/mic` false; not remembered).
    pub(crate) mic_stopped: AtomicBool,
    /// The last `peripherals` event (sent again only when something changed).
    last: Mutex<Option<api::PeripheralsState>>,
    /// Whether this PC has a microphone (it reads the device list).
    mic_look: super::slow::SlowLook<bool>,
}

impl Peripherals {
    pub(crate) fn open(dir: &Path) -> Peripherals {
        let book = load(dir);
        if let Some(r) = &book.refused {
            warn!("{r}");
        }
        Peripherals {
            book: Mutex::new(book),
            camera_ticket: AtomicU64::new(0),
            mic_ticket: AtomicU64::new(0),
            share_screen: AtomicBool::new(false),
            camera_stopped: AtomicBool::new(false),
            mic_stopped: AtomicBool::new(false),
            last: Mutex::new(None),
            mic_look: super::slow::SlowLook::new(MIC_LOOK_FRESH),
        }
    }

    fn ticket(&self, device: api::MediaDevice) -> &AtomicU64 {
        match device {
            api::MediaDevice::Camera => &self.camera_ticket,
            api::MediaDevice::Mic => &self.mic_ticket,
        }
    }

    fn invalidate_pending(&self) {
        self.camera_ticket.fetch_add(1, Ordering::SeqCst);
        self.mic_ticket.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn set_stopped(&self, device: api::MediaDevice, stopped: bool) -> bool {
        let _guard = self.book();
        self.ticket(device).fetch_add(1, Ordering::SeqCst);
        let flag = match device {
            api::MediaDevice::Camera => &self.camera_stopped,
            api::MediaDevice::Mic => &self.mic_stopped,
        };
        flag.swap(stopped, Ordering::SeqCst)
    }

    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn choice(&self, key: &EndpointId) -> Choice {
        self.book().choice(key)
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How a paired PC's link stands for the switch.
pub(crate) fn link_state(st: Option<&PeerStatus>) -> api::PeripheralsLink {
    match st {
        Some(s) if s.state == LinkState::UpdateNeeded => api::PeripheralsLink::UpdateNeeded,
        Some(s) if s.state == LinkState::Ready && screen::home_network(&s.path) => {
            api::PeripheralsLink::Ready
        }
        Some(s) if s.state == LinkState::Ready => api::PeripheralsLink::NotHomeNetwork,
        _ => api::PeripheralsLink::NotLinked,
    }
}

/// The plain sentence for one PC.
fn peer_text(
    name: &str,
    choice: Choice,
    link: api::PeripheralsLink,
    detail: Option<&str>,
) -> String {
    use api::PeripheralsLink as L;
    if link == L::UpdateNeeded {
        return detail
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("{d} Allow peripherals waits until both PCs run the same version."))
            .unwrap_or_else(|| {
                format!(
                    "{name} runs another Evani.Link version. Update Evani.App on the older PC; until then nothing is lent to it."
                )
            });
    }
    match (choice, link) {
        (Choice::NotChosen, _) => format!(
            "Allow peripherals isn't set for {name} yet: its keyboard and mouse and screen settings stay as they were."
        ),
        (Choice::Off, _) => {
            format!("{name} can't use this PC's keyboard and mouse, screen, camera or microphone.")
        }
        (Choice::On, L::Ready) => {
            format!("{name} may use this PC's keyboard and mouse, screen, camera and microphone.")
        }
        (Choice::On, L::NotHomeNetwork) => format!(
            "Allow peripherals is on for {name}. It isn't on this home network, so the camera and microphone wait until it is."
        ),
        (Choice::On, _) => {
            format!("Allow peripherals is on for {name}. It isn't linked right now.")
        }
    }
}

impl Product {
    /// Disconnecting a saved Home connection must also stop its older
    /// combined grant. A separate explicit block always remains a block.
    pub(crate) fn disconnect_home_group(self: &Arc<Self>, key: EndpointId) -> ApiResult<()> {
        {
            let mut book = self.peripherals.book();
            if book.choice(&key) != Choice::On {
                return Ok(());
            }
            let mut next = book.clone();
            next.peers.remove(&key);
            next.media.insert(key, api::MediaAccess::default());
            save(&self.dir, &next).map_err(|_| {
                ApiError::unavailable("Could not save this device's sharing choices.")
            })?;
            self.peripherals.invalidate_pending();
            *book = next;
        }
        self.peripherals_to_input(&[(key, Choice::On, Choice::NotChosen)]);
        self.apply_peripherals();
        self.publish_peripherals(false);
        self.announce_lending();
        Ok(())
    }

    /// The switch for `key` (Off for every PC while the file is refused).
    pub(crate) fn peripherals_choice(&self, key: &EndpointId) -> Choice {
        self.peripherals.choice(key)
    }

    /// The switch is on for at least one paired PC.
    pub(crate) fn any_peripherals_on(&self) -> bool {
        let keys = self.paired_list().keys();
        let book = self.peripherals.book();
        keys.iter().any(|k| book.choice(k) == Choice::On)
    }

    fn peer_name(&self, key: &EndpointId) -> String {
        self.paired_list()
            .get(key)
            .map(|d| d.name.clone())
            .or_else(|| self.node.peer(key).map(|s| s.name))
            .unwrap_or_else(|| "Your other PC".into())
    }

    fn turned_off_for(&self, key: &EndpointId) -> String {
        format!(
            "Allow peripherals is off for {} on {}.",
            self.peer_name(key),
            self.device_name
        )
    }

    /// An explicit Home share lasts until stopped or the group is disabled.
    /// Otherwise follow the combined choice, or the pre-0.6.4 behaviour
    /// ("Share this screen", or the PC controls this one in its full-screen view).
    pub(crate) fn screen_lend(&self, key: &EndpointId) -> Result<(), String> {
        // A per-session screen switch never changes the legacy group grant,
        // microphone, camera, keyboard or Codex permissions.
        if self.screen_sound.screen_target() == Some(*key) {
            return Ok(());
        }
        match self.peripherals_choice(key) {
            Choice::On => Ok(()),
            Choice::Off => Err(self.turned_off_for(key)),
            Choice::NotChosen => {
                if self.peripherals.share_screen.load(Ordering::SeqCst)
                    || self.remote_view_allowed(key)
                {
                    Ok(())
                } else {
                    let me = &self.device_name;
                    Err(format!(
                        "{me} isn't sharing its screen. Turn on \"Share this screen\" on {me}."
                    ))
                }
            }
        }
    }

    pub(crate) fn camera_lend(&self, key: &EndpointId) -> Result<(), String> {
        if self.peripherals.book().media_access(key).camera {
            return Ok(());
        }
        Err(format!(
            "On {}, turn on Camera for {}.",
            self.device_name,
            self.peer_name(key)
        ))
    }

    pub(crate) fn mic_lend(&self, key: &EndpointId) -> Result<(), String> {
        if self.peripherals.book().media_access(key).mic {
            return Ok(());
        }
        Err(format!(
            "On {}, turn on Microphone for {}.",
            self.device_name,
            self.peer_name(key)
        ))
    }

    pub(crate) fn any_media_allowed(&self, device: api::MediaDevice) -> bool {
        let keys = self.paired_list().keys();
        let book = self.peripherals.book();
        keys.iter().any(|k| book.media_access(k).allows(device))
    }

    /// Wiring done once at start, before any link: who each device is lent to, and the
    /// devices following the remembered switch.
    pub(crate) fn start_peripherals(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.screen
            .on_lend(Arc::new(move |peer| match weak.upgrade() {
                Some(p) => p.screen_lend(peer),
                None => Err("Evani.Link is stopping.".into()),
            }));
        let weak = Arc::downgrade(self);
        self.camera
            .on_lend(Arc::new(move |peer| match weak.upgrade() {
                Some(p) => p.camera_lend(peer),
                None => Err("Evani.Link is stopping.".into()),
            }));
        let weak = Arc::downgrade(self);
        self.mic.on_lend(Arc::new(move |peer| match weak.upgrade() {
            Some(p) => p.mic_lend(peer),
            None => Err("Evani.Link is stopping.".into()),
        }));
        self.apply_peripherals();
        // The slow looks (the device list, the camera setup) are done once now, on a blocking
        // thread, so the first link isn't held up by them.
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let me = Arc::downgrade(self);
            h.spawn_blocking(move || {
                if let Some(p) = me.upgrade() {
                    let _ = p.mic_supported();
                    p.camera_rx.warm();
                }
            });
        }
        let on: Vec<String> = {
            let keys = self.paired_list().keys();
            keys.iter()
                .filter(|k| self.peripherals_choice(k) == Choice::On)
                .map(|k| self.peer_name(k))
                .collect()
        };
        if !on.is_empty() {
            info!("Allow peripherals is on for {}.", on.join(", "));
        }
    }

    /// Sets each device's own sharing from the switches and the stops, then ends at once what
    /// is no longer lent. Returns which devices' sharing changed (screen, camera, microphone).
    pub(crate) fn apply_peripherals(&self) -> (bool, bool, bool) {
        let any_on = self.any_peripherals_on();
        let screen_on = self.peripherals.share_screen.load(Ordering::SeqCst)
            || self.screen_sound.screen_target().is_some()
            || any_on;
        let camera_on = self.any_media_allowed(api::MediaDevice::Camera)
            && !self.peripherals.camera_stopped.load(Ordering::SeqCst);
        let mic_on = !self.paused.load(Ordering::SeqCst)
            && self.any_media_allowed(api::MediaDevice::Mic)
            && !self.peripherals.mic_stopped.load(Ordering::SeqCst);
        let changed = (
            self.screen.set_sharing(screen_on),
            self.camera.set_sharing(camera_on),
            self.mic.set_sharing(mic_on),
        );
        if changed.2 {
            self.mic_route.refresh();
        }
        self.end_unlent();
        changed
    }

    /// Ends every stream whose PC this device is no longer lent to (`sharing_stopped`).
    fn end_unlent(&self) {
        for k in self.screen.watchers() {
            if self.screen_lend(&k).is_err() && self.screen.revoke(&k) {
                info!(
                    "{} can no longer see this screen; its pictures ended.",
                    self.peer_name(&k)
                );
            }
        }
        for k in self.camera.watchers() {
            if self.camera_lend(&k).is_err() && self.camera.revoke(&k) {
                info!(
                    "{} can no longer use this camera; it is closed.",
                    self.peer_name(&k)
                );
            }
        }
        for k in self.mic.listeners() {
            if self.mic_lend(&k).is_err() && self.mic.revoke(&k) {
                info!(
                    "{} can no longer listen to this microphone; it is closed.",
                    self.peer_name(&k)
                );
            }
        }
    }

    /// Tells every linked PC what is lent to it now (screen, camera and microphone; each hears
    /// its own answer).
    pub(crate) fn announce_lending(self: &Arc<Self>) {
        let peers = self.node.peers();
        let direct: Vec<EndpointId> = peers
            .iter()
            .filter(|s| s.state == LinkState::Ready && screen::direct_link(&s.path))
            .map(|s| s.key)
            .collect();
        let home: Vec<EndpointId> = peers
            .iter()
            .filter(|s| s.state == LinkState::Ready && screen::home_network(&s.path))
            .map(|s| s.key)
            .collect();
        self.screen_announce_to(direct);
        self.camera_announce_to(home.clone());
        self.mic_announce_to(home);
    }

    /// What `key` may use on this PC right now.
    fn devices_for(&self, key: &EndpointId, st: Option<&PeerStatus>) -> api::Devices {
        let Some(st) = st else {
            return api::Devices::default();
        };
        let input = self.input_settings().enabled
            && super::input::AgentHost { p: self.me.clone() }
                .check(key, Use::Control)
                .is_ok();
        let screen_link = st.state == LinkState::Ready
            && screen::direct_link(&st.path)
            && !(self.node.link_scope().is_local() && st.path == PathStatus::DirectInternet);
        let home = camera::home_verdict("", &st.name, st.state, &st.path).is_ok();
        api::Devices {
            input,
            screen: screen_link && self.screen.sharing() && self.screen_lend(key).is_ok(),
            camera: home
                && self.camera.sharing()
                && self.camera_lend(key).is_ok()
                && self.camera_supported(),
            mic: home && self.mic.sharing() && self.mic_lend(key).is_ok() && self.mic_supported(),
        }
    }

    fn camera_supported(&self) -> bool {
        cfg!(any(windows, target_os = "macos"))
            || matches!(
                camera::source_from_hook(std::env::var(camera::TEST_CAMERA_ENV).ok().as_deref()),
                link_screen::Source::TestCamera { .. }
            )
    }

    /// This PC has a microphone (or the test tone), looked at every half minute at most (off the
    /// async threads' work).
    pub(crate) fn invalidate_mic_check(&self) {
        self.peripherals.mic_look.invalidate();
    }

    fn mic_supported(&self) -> bool {
        self.peripherals
            .mic_look
            .get(|| link_audio::has_microphone(&self.mic.source()))
    }

    fn peripherals_state(&self) -> api::PeripheralsState {
        let (book, keys) = {
            let list = self.paired_list();
            (self.peripherals.book().clone(), list.keys())
        };
        let mut peers: Vec<api::PeripheralsPeer> = keys
            .iter()
            .map(|k| {
                let st = self.node.peer(k);
                let choice = book.choice(k);
                let link = link_state(st.as_ref());
                let name = self.peer_name(k);
                api::PeripheralsPeer {
                    id: convert::device_id(k),
                    text: peer_text(
                        &name,
                        choice,
                        link,
                        st.as_ref().and_then(|s| s.detail.as_deref()),
                    ),
                    name,
                    allowed: choice == Choice::On,
                    chosen: choice != Choice::NotChosen,
                    changed_unix_ms: book.changed_at(k),
                    media: Some(book.media_access(k)),
                    state: link,
                    devices: if link == api::PeripheralsLink::UpdateNeeded {
                        api::Devices::default()
                    } else {
                        self.devices_for(k, st.as_ref())
                    },
                }
            })
            .collect();
        peers.sort_by(|a, b| a.name.cmp(&b.name));
        let supports = api::Devices {
            input: self.input_premium(),
            screen: true,
            camera: self.camera_supported(),
            mic: self.mic_supported(),
        };
        let on: Vec<&str> = peers
            .iter()
            .filter(|p| p.allowed)
            .map(|p| p.name.as_str())
            .collect();
        let text = match (&book.refused, on.as_slice()) {
            (Some(r), _) => r.clone(),
            (None, []) if peers.is_empty() => "No PC is paired with this one.".to_string(),
            (None, []) => "Allow peripherals is off for every paired PC.".to_string(),
            (None, names) => format!("Allow peripherals is on for {}.", names.join(", ")),
        };
        api::PeripheralsState {
            peers,
            supports,
            text,
        }
    }

    /// Sends the `peripherals` event when it differs from the last one (or always, `force`).
    pub(crate) fn publish_peripherals(&self, force: bool) -> api::PeripheralsState {
        let state = self.peripherals_state();
        let send = {
            let mut last = self
                .peripherals
                .last
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let send = force || last.as_ref() != Some(&state);
            *last = Some(state.clone());
            send
        };
        if send {
            self.bus.publish(Event::Peripherals {
                peripherals: Box::new(state.clone()),
            });
        }
        state
    }

    /// A PC linked, went away or changed version.
    pub(crate) fn peripherals_on_peer(&self, _st: &PeerStatus) {
        self.publish_peripherals(false);
    }

    /// The pairing is gone: its record goes too (pairing it again starts not chosen).
    pub(crate) fn peripherals_forget(&self, key: &EndpointId) {
        let saved = {
            let mut book = self.peripherals.book();
            self.peripherals.invalidate_pending();
            let media_removed = book.media.remove(key).is_some();
            if book.refused.is_none() && (book.peers.remove(key).is_some() || media_removed) {
                Some(save(&self.dir, &book))
            } else {
                None
            }
        };
        if let Some(Err(e)) = saved {
            warn!("The Allow peripherals settings couldn't be saved: {e}");
        }
        self.apply_peripherals();
        self.publish_peripherals(false);
    }

    /// `GET /v1/peripherals`.
    pub(crate) fn api_peripherals(&self) -> api::PeripheralsState {
        self.peripherals_state()
    }

    /// A narrow grant never calls peripherals_to_input, touches screen sharing
    /// or enables a different peer. A global Stop remains in force for others.
    pub(crate) async fn api_set_media(
        self: &Arc<Self>,
        req: api::MediaRequest,
    ) -> ApiResult<api::PeripheralsState> {
        let key = convert::endpoint_id(&req.id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        let ticket = {
            let book = self.peripherals.book();
            if let Some(message) = &book.refused {
                return Err(ApiError::conflict("conflict", message.clone()));
            }
            self.peripherals
                .ticket(req.device)
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1)
        };
        if req.allowed {
            self.check_media_permission(req.device).await?;
        }
        {
            // Recheck the pairing after any OS dialog. Lock order matches peripherals_state.
            let paired = self.paired_list();
            if !paired.contains(&key) || paired.refusal().is_some() {
                return Err(ApiError::unknown_peer());
            }
            let mut book = self.peripherals.book();
            if let Some(message) = &book.refused {
                return Err(ApiError::conflict("conflict", message.clone()));
            }
            if self.peripherals.ticket(req.device).load(Ordering::SeqCst) != ticket {
                return Err(ApiError::conflict(
                    "conflict",
                    "A newer sharing choice replaced this request.",
                ));
            }
            let stopped = match req.device {
                api::MediaDevice::Camera => &self.peripherals.camera_stopped,
                api::MediaDevice::Mic => &self.peripherals.mic_stopped,
            };
            let mut next = book.clone();
            next.media.retain(|id, _| paired.contains(id));
            if req.allowed && stopped.load(Ordering::SeqCst) {
                for other in paired.keys() {
                    if other != key && next.media_access(&other).allows(req.device) {
                        next.set_media(other, req.device, false);
                    }
                }
            }
            next.set_media(key, req.device, req.allowed);
            save(&self.dir, &next).map_err(|e| {
                ApiError::unavailable(format!("Could not save your device choice. {e}"))
            })?;
            *book = next;
            if req.allowed {
                stopped.store(false, Ordering::SeqCst);
            }
        }
        self.apply_peripherals();
        self.announce_lending();
        self.publish_camera();
        self.publish_mic();
        Ok(self.publish_peripherals(true))
    }

    async fn check_media_permission(&self, device: api::MediaDevice) -> ApiResult<()> {
        match device {
            api::MediaDevice::Camera if !self.camera_supported() => {
                return Err(ApiError::conflict(
                    "conflict",
                    "This computer cannot share a camera.",
                ));
            }
            api::MediaDevice::Mic if !self.mic_supported() => {
                return Err(ApiError::conflict(
                    "conflict",
                    "Connect a microphone to this computer first.",
                ));
            }
            _ => {}
        }
        #[cfg(target_os = "macos")]
        {
            let video = device == api::MediaDevice::Camera;
            let real = if video {
                camera::source_from_hook(std::env::var(camera::TEST_CAMERA_ENV).ok().as_deref())
                    == link_screen::Source::Camera
            } else {
                self.mic.source().is_microphone()
            };
            if real {
                tokio::task::spawn_blocking(move || {
                    link_screen::capture::request_media_access(video)
                })
                .await
                .map_err(|e| ApiError::unavailable(e.to_string()))?
                .map_err(|e| ApiError::conflict("conflict", e))?;
            }
        }
        Ok(())
    }

    /// `PUT /v1/peripherals`: every PC named must be paired (else nothing changes). On ticks it
    /// in Keyboard & mouse and lends it the screen, camera and microphone; Off unticks it and
    /// ends its streams at once.
    pub(crate) fn api_set_peripherals(
        self: &Arc<Self>,
        req: api::PeripheralsRequest,
    ) -> ApiResult<api::PeripheralsState> {
        req.validate()?;
        let paired = self.paired_list().keys();
        let mut changes = Vec::with_capacity(req.peers.len());
        for c in &req.peers {
            let key = convert::endpoint_id(&c.id).ok_or_else(ApiError::unknown_peer)?;
            if !paired.contains(&key) {
                return Err(ApiError::unknown_peer());
            }
            changes.push((key, c.allowed));
        }
        let now = unix_ms();
        // (PC, was, now) for each PC whose switch changed.
        let mut turned: Vec<(EndpointId, Choice, Choice)> = Vec::new();
        {
            let mut book = self.peripherals.book();
            let mut next = book.clone();
            if next.refused.take().is_some() {
                // The damaged file is kept; every other paired PC stays Off, now on record.
                let _ = std::fs::copy(
                    self.dir.join(PERIPHERALS_FILE),
                    self.dir.join(PERIPHERALS_DAMAGED_FILE),
                );
                next.peers.clear();
                for k in &paired {
                    next.peers.insert(*k, (false, now));
                }
            }
            for (key, allowed) in &changes {
                let was = book.choice(key);
                let is = if *allowed { Choice::On } else { Choice::Off };
                if was != is {
                    turned.push((*key, was, is));
                }
                // Each PUT is on record with its time, even when the value is the same.
                // A background replay of an old combined On must never
                // silently undo a later camera or mic denial.
                if !*allowed || was != is {
                    next.media.remove(key);
                }
                next.peers.insert(*key, (*allowed, now));
            }
            // Forget PCs that are no longer paired.
            next.peers.retain(|k, _| paired.contains(k));
            next.media.retain(|k, _| paired.contains(k));
            save(&self.dir, &next).map_err(|e| {
                ApiError::unavailable(format!(
                    "The Allow peripherals settings couldn't be saved: {e}."
                ))
            })?;
            self.peripherals.invalidate_pending();
            *book = next;
            if turned.iter().any(|(_, _, is)| *is == Choice::On) {
                self.peripherals
                    .camera_stopped
                    .store(false, Ordering::SeqCst);
                self.peripherals.mic_stopped.store(false, Ordering::SeqCst);
            }
        }
        for (key, was, is) in &turned {
            info!(
                "Allow peripherals is {} for {} (was {}).",
                if *is == Choice::On { "on" } else { "off" },
                self.peer_name(key),
                match was {
                    Choice::On => "on",
                    Choice::Off => "off",
                    Choice::NotChosen => "not set",
                }
            );
        }
        // An explicit group denial also cancels a previous session grant.
        // Leave the reverse direction and all the other computers alone.
        for (key, allowed) in &changes {
            if !allowed {
                self.forget_auto_share(key);
                self.screen_sound.revoke(key);
            }
        }
        self.peripherals_to_input(&turned);
        self.apply_peripherals();
        self.announce_lending();
        self.publish_camera();
        self.publish_mic();
        self.publish_screen_share();
        Ok(self.publish_peripherals(true))
    }

    /// Keyboard & mouse follows the switch: On ticks the PC (and turns Keyboard & mouse on,
    /// with Premium); Off unticks it (its control of this PC ends at once).
    fn peripherals_to_input(&self, turned: &[(EndpointId, Choice, Choice)]) {
        if turned.is_empty() {
            return;
        }
        let premium = self.input_premium();
        let changed = self.update_input_settings(|s| {
            let mut changed = false;
            for (key, _, is) in turned {
                let id = convert::device_id(key);
                let mut set = s.peer(&id);
                let tick = *is == Choice::On;
                if tick && premium && !s.enabled {
                    s.enabled = true;
                    changed = true;
                }
                if set.allowed != tick {
                    set.allowed = tick;
                    s.peers.retain(|x| x.id != set.id);
                    s.peers.push(set);
                    changed = true;
                }
            }
            changed
        });
        // Ticked just now: swap the arrangement with it again.
        for (key, _, is) in turned {
            if *is == Choice::On {
                self.input.sync_layout(*key);
            }
        }
        // Applied either way: Off must end a running control even when the tick was already
        // off (the agent's check refuses an Off PC by itself).
        self.apply_input();
        self.sync_paste_menu();
        if changed {
            self.bus.publish(Event::Input {
                input: Box::new(self.input_state()),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[b; 32]).public()
    }

    fn folder(tag: &str) -> tempfile::TempDir {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join(".evani")
            .join("tmp")
            .join("link-agent");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new()
            .prefix(&format!("{tag}-"))
            .tempdir_in(root)
            .unwrap()
    }

    #[test]
    fn a_stop_invalidates_a_pending_os_grant_for_that_device_only() {
        let dir = folder("late-grant");
        let p = Peripherals::open(dir.path());
        let camera = api::MediaDevice::Camera;
        let mic = api::MediaDevice::Mic;
        let pending = p.ticket(camera).fetch_add(1, Ordering::SeqCst) + 1;
        p.set_stopped(mic, true);
        assert_eq!(p.ticket(camera).load(Ordering::SeqCst), pending);
        p.set_stopped(camera, true);
        assert_ne!(p.ticket(camera).load(Ordering::SeqCst), pending);
        assert!(p.camera_stopped.load(Ordering::SeqCst));
        assert_eq!(p.book().media_access(&key(1)), api::MediaAccess::default());
    }

    #[test]
    fn each_media_decision_is_local_and_narrow_even_after_reloading() {
        let d = folder("media-roundtrip");
        let mut b = Book::default();
        b.peers.insert(key(1), (true, 5));
        assert!(b.media_access(&key(1)).mic && b.media_access(&key(1)).camera);
        b.set_media(key(1), api::MediaDevice::Camera, false);
        b.set_media(key(2), api::MediaDevice::Camera, true);
        save(d.path(), &b).unwrap();
        let back = load(d.path());
        assert_eq!(back, b);
        assert!(back.media_access(&key(1)).mic && !back.media_access(&key(1)).camera);
        assert!(back.media_access(&key(2)).camera && !back.media_access(&key(2)).mic);
        assert_eq!(back.choice(&key(2)), Choice::NotChosen);
        assert_eq!(back.media_access(&key(3)), api::MediaAccess::default());
    }

    #[test]
    fn invalid_or_duplicate_media_grants_fail_closed() {
        let row = serde_json::json!({"id":convert::device_id(&key(1)),"access":{"mic":false,"camera":true}});
        for media in [
            serde_json::json!([row, row]),
            serde_json::json!([{"id":"invalid","access":{"mic":true,"camera":true}}]),
            serde_json::json!([{"id":convert::device_id(&key(1)), "access":{"camera":true}}]),
        ] {
            let b = parse(&serde_json::json!({"version":1,"peers":[],"media":media}).to_string());
            assert!(b.refused.is_some());
            assert_eq!(b.media_access(&key(1)), api::MediaAccess::default());
        }
    }

    #[test]
    fn no_file_is_not_chosen_and_a_saved_file_reads_back() {
        let d = folder("periph-roundtrip");
        let b = load(d.path());
        assert_eq!(b, Book::default());
        assert_eq!(b.choice(&key(1)), Choice::NotChosen);
        let mut b = Book::default();
        b.peers.insert(key(1), (true, 5));
        b.peers.insert(key(2), (false, 6));
        save(d.path(), &b).unwrap();
        let back = load(d.path());
        assert_eq!(back, b);
        assert_eq!(back.choice(&key(1)), Choice::On);
        assert_eq!(back.choice(&key(2)), Choice::Off);
        assert_eq!(back.choice(&key(3)), Choice::NotChosen);
        assert_eq!(back.changed_at(&key(2)), 6);
    }

    /// Anything this version can't trust is Off for every PC, never "not chosen" (which keeps
    /// the screen's and keyboard's own switches) and never On.
    #[test]
    fn a_file_that_cant_be_trusted_is_off_for_every_pc() {
        let id = convert::device_id(&key(1));
        let bad = [
            "not json".to_string(),
            r#"{"version":2,"peers":[]}"#.to_string(),
            format!(
                r#"{{"version":1,"peers":[{{"id":"{}","allowed":true,"camera":true}}]}}"#,
                id.as_str()
            ),
            format!(
                r#"{{"version":1,"peers":[{{"id":"{0}","allowed":true}},{{"id":"{0}","allowed":false}}]}}"#,
                id.as_str()
            ),
            r#"{"version":1,"peers":[],"extra":1}"#.to_string(),
        ];
        for text in bad {
            let b = parse(&text);
            assert!(b.refused.is_some(), "{text}");
            assert_eq!(b.choice(&key(1)), Choice::Off, "{text}");
            assert_eq!(b.choice(&key(9)), Choice::Off, "{text}");
        }
        let fine = parse(&format!(
            r#"{{"version":1,"peers":[{{"id":"{}","allowed":true}}]}}"#,
            id.as_str()
        ));
        assert!(fine.refused.is_none());
        assert_eq!(fine.choice(&key(1)), Choice::On);
    }

    /// A PC on another version shows `update_needed`; only `Ready` on the home network is
    /// `ready`.
    #[test]
    fn link_states() {
        let st = |state: LinkState, path: PathStatus| PeerStatus {
            key: key(1),
            name: "Omen".into(),
            state,
            path,
            signalling_used: false,
            version: None,
            os: None,
            open: false,
            detail: None,
            next_attempt_at: None,
            attempt: 0,
            refusal: None,
        };
        use api::PeripheralsLink as L;
        assert_eq!(link_state(None), L::NotLinked);
        assert_eq!(
            link_state(Some(&st(
                LinkState::UpdateNeeded,
                PathStatus::DirectSameNetwork
            ))),
            L::UpdateNeeded
        );
        assert_eq!(
            link_state(Some(&st(LinkState::Ready, PathStatus::DirectSameNetwork))),
            L::Ready
        );
        assert_eq!(
            link_state(Some(&st(LinkState::Ready, PathStatus::Relayed))),
            L::NotHomeNetwork
        );
        assert_eq!(
            link_state(Some(&st(
                LinkState::Reconnecting,
                PathStatus::DirectSameNetwork
            ))),
            L::NotLinked
        );
        let t = peer_text("Omen", Choice::On, L::UpdateNeeded, None);
        assert!(t.contains("another Evani.Link version"), "{t}");
        assert!(peer_text("Omen", Choice::Off, L::Ready, None).contains("can't use"));
        assert!(peer_text("Omen", Choice::NotChosen, L::Ready, None).contains("isn't set"));
    }
}
