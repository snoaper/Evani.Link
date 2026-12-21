//! Call apps use a single Evani.Link Microphone on each computer. The owner
//! chooses a physical input. The listener remembers exactly one paired source.
//! A native reader is needed before a call route opens any audio.
use crate::product::{Product, convert};
use iroh::EndpointId;
use link_api::{
    self as api, ApiError, ApiResult,
    mic::{ConfigureMic, MicPreferences, MicSetup, PhysicalMic},
};
use link_audio::{
    MicSource,
    capture::{self, Captured},
    virtual_mic::Endpoint,
};
use link_input::Mode;
use std::{
    path::Path,
    sync::{Arc, Mutex, Weak, atomic::Ordering},
    time::Duration,
};
use tokio::sync::{mpsc, watch};

const FILE: &str = "microphone.json";
const INSTALL: &str = "Set up Evani.Link Microphone on this computer first.";
const CHOOSE: &str = "Choose a connected physical microphone.";
const READY: &str = "Ready. Choose Evani.Link Microphone in your call app.";
const WAIT: Duration = Duration::from_millis(250);
const RETRY: Duration = Duration::from_secs(2);

pub(crate) struct Routing {
    prefs: Mutex<MicPreferences>,
    status: Mutex<(bool, String)>,
    wake: watch::Sender<bool>,
    simulated: bool,
}

fn load(dir: &Path) -> MicPreferences {
    let invalid = || MicPreferences {
        // An unreadable selection must never open the default microphone.
        input: Some(String::new()),
        ..Default::default()
    };
    match std::fs::read(dir.join(FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => MicPreferences::default(),
        Err(_) => invalid(),
        Ok(data) => serde_json::from_slice::<MicPreferences>(&data)
            .ok()
            .filter(|v| {
                (!v.follow || v.local)
                    && (!v.local || (v.input.is_some() && v.receive.is_none()))
                    && (v.mouse.is_none() || v.follow)
                    && [&v.mouse, &v.receive]
                        .into_iter()
                        .flatten()
                        .all(|id| convert::endpoint_id(id).is_some())
            })
            .unwrap_or_else(invalid),
    }
}

fn save(dir: &Path, prefs: &MicPreferences) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(FILE);
    let temp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(prefs).map_err(std::io::Error::other)?;
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path)
}

impl Routing {
    pub(crate) fn open(dir: &Path, mic: &link_audio::MicShare) -> Self {
        let prefs = load(dir);
        let simulated = !mic.source().is_microphone();
        if !simulated && let Some(id) = &prefs.input {
            mic.choose(MicSource::Selected(id.clone()));
        }
        Self {
            status: Mutex::new((false, String::new())),
            prefs: Mutex::new(prefs),
            wake: watch::Sender::new(false),
            simulated,
        }
    }

    fn prefs(&self) -> std::sync::MutexGuard<'_, MicPreferences> {
        self.prefs.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn report(&self, live: bool, message: &str) {
        let mut state = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if state.0 != live || state.1 != message {
            *state = (live, message.to_owned());
        }
    }
    pub(crate) fn refresh(&self) {
        self.wake.send_if_modified(|closing| !*closing);
    }
    pub(crate) fn close(&self) {
        self.wake.send_replace(true);
    }
    pub(crate) fn forget(&self, dir: &Path, key: &EndpointId) {
        let mut prefs = self.prefs();
        let id = convert::device_id(key);
        if prefs.receive.as_ref() == Some(&id) || prefs.mouse.as_ref() == Some(&id) {
            if prefs.receive.as_ref() == Some(&id) {
                prefs.receive = None;
            }
            // Never route to the removed peer. A missing mouse owner mutes
            // handoff to that computer until another source is chosen.
            if prefs.mouse.as_ref() == Some(&id) {
                prefs.mouse = None;
            }
            if save(dir, &prefs).is_err() {
                tracing::warn!("Could not persist removal of the microphone route");
            }
            self.refresh();
        }
    }
}

fn endpoint(simulated: bool) -> Option<Endpoint> {
    if simulated {
        #[cfg(all(feature = "isolated-desktop-test", target_os = "macos"))]
        if std::env::var("EVANI_LINK_TEST_VIRTUAL_MIC").as_deref() == Ok("installed") {
            return Endpoint::find();
        }
        #[cfg(feature = "isolated-desktop-test")]
        return Some(Endpoint::isolated());
        #[cfg(not(feature = "isolated-desktop-test"))]
        return None;
    }
    Endpoint::find()
}

fn hardware(simulated: bool) -> Result<(Vec<PhysicalMic>, bool), String> {
    let drivers = endpoint(simulated).is_some();
    let inputs = if simulated {
        vec![PhysicalMic {
            id: "tone".into(),
            name: "Test microphone".into(),
            system_default: true,
        }]
    } else {
        capture::inputs()?
            .into_iter()
            .map(|d| PhysicalMic {
                id: d.id,
                name: d.name,
                system_default: d.system_default,
            })
            .collect()
    };
    Ok((inputs, drivers))
}

fn destination(mode: Mode, mouse: Option<EndpointId>, target: Option<EndpointId>) -> bool {
    match mode {
        Mode::Off => false,
        Mode::Ready => mouse == target,
        Mode::Controlling(key) => target == Some(key),
        Mode::Controlled(_) => target.is_none(),
    }
}

impl Product {
    pub(crate) fn may_use_home_mic(&self, peer: &api::DeviceId) -> bool {
        self.mic_route
            .prefs()
            .receive
            .as_ref()
            .is_none_or(|id| id == peer)
    }

    pub(crate) fn may_sync_home_mic(&self, peer: &api::DeviceId) -> bool {
        self.may_use_home_mic(peer) && !self.mic_route.prefs().follow
    }

    // The Home choice overrides routing only for this saved pair. It never
    // grants hardware access or changes another computer's physical input.
    fn active_mic_prefs(&self) -> MicPreferences {
        let mut prefs = self.mic_route.prefs().clone();
        if let Some((peer, here)) = self.home_microphone()
            && prefs.receive.as_ref().is_none_or(|id| *id == peer)
        {
            prefs.receive = (!here).then_some(peer);
            prefs.local = here;
            prefs.follow = false;
            prefs.mouse = None;
        }
        prefs
    }

    // The test is made at the source. Muted audio is never sent over the wire.
    fn wants_sound(&self, target: Option<EndpointId>) -> bool {
        if self.paused.load(Ordering::SeqCst) || !self.mic.sharing() {
            return false;
        }
        if let Some((peer, here)) = self.home_microphone()
            && (target.is_none() || target == convert::endpoint_id(&peer))
        {
            return here;
        }
        let mouse = {
            let prefs = self.mic_route.prefs();
            if !prefs.follow {
                return target.is_some() || prefs.local;
            }
            prefs.mouse.as_ref().and_then(convert::endpoint_id)
        };
        let status = self.input.status();
        status.problem.is_none() && destination(status.mode, self.input.idle_pointer(mouse), target)
    }

    pub(crate) fn start_mic_route(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.mic.on_route(Arc::new(move |key| {
            weak.upgrade().is_some_and(|p| p.wants_sound(Some(*key)))
        }));
        tokio::spawn(supervise(
            Arc::downgrade(self),
            self.mic_route.wake.subscribe(),
        ));
    }

    pub(crate) async fn api_mic_setup(&self) -> ApiResult<MicSetup> {
        let simulated = self.mic_route.simulated;
        let (inputs, installed) = tokio::task::spawn_blocking(move || hardware(simulated))
            .await
            .map_err(|e| ApiError::unavailable(e.to_string()))?
            .map_err(ApiError::unavailable)?;
        let preferences = self.active_mic_prefs();
        let (live, text) = self
            .mic_route
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Ok(MicSetup {
            inputs,
            installed,
            can_install: link_audio::virtual_mic::BUNDLED,
            preferences,
            live,
            text,
        })
    }

    pub(crate) async fn api_configure_mic(
        self: &Arc<Self>,
        req: ConfigureMic,
    ) -> ApiResult<MicSetup> {
        let stop = matches!(req, ConfigureMic::Receive { source: None });
        // Unsubscribe first, even if a disconnected device is slow to enumerate.
        let mut setup = if stop {
            MicSetup::default()
        } else {
            self.api_mic_setup().await?
        };
        {
            let paired = self.paired_list();
            let check = |id: &api::DeviceId| {
                convert::endpoint_id(id)
                    .filter(|k| paired.contains(k))
                    .ok_or_else(ApiError::unknown_peer)
            };
            let mut prefs = self.mic_route.prefs();
            let mut next = prefs.clone();
            match req {
                ConfigureMic::Choose {
                    input,
                    follow,
                    mouse,
                } => {
                    if !setup.inputs.iter().any(|d| d.id == input) {
                        return Err(ApiError::conflict("conflict", CHOOSE));
                    }
                    if follow {
                        if !setup.installed {
                            return Err(ApiError::conflict("conflict", INSTALL));
                        }
                        if next.receive.is_some() {
                            return Err(ApiError::conflict(
                                "conflict",
                                "Turn off the other computer’s mic for calls here first.",
                            ));
                        }
                        if let Some(id) = &mouse {
                            check(id)?;
                        }
                        if matches!(self.input.status().mode, Mode::Off) {
                            return Err(ApiError::conflict(
                                "conflict",
                                "Turn on keyboard and mouse sharing first.",
                            ));
                        }
                    } else if mouse.is_some() {
                        return Err(ApiError::bad_request(
                            "Mouse location only applies to Follow mouse.",
                        ));
                    }
                    next.input = Some(input);
                    next.follow = follow;
                    next.local = setup.installed && next.receive.is_none();
                    next.mouse = mouse;
                }
                ConfigureMic::Receive { source } => {
                    if let Some(id) = &source {
                        check(id)?;
                        if !setup.installed {
                            return Err(ApiError::conflict("conflict", INSTALL));
                        }
                        if next.follow && self.mic.sharing() {
                            return Err(ApiError::conflict(
                                "conflict",
                                "Turn off Follow mouse for your shared mic first.",
                            ));
                        }
                        // A stopped share has no Change button. Its saved
                        // handoff must not block a new explicit call route.
                        next.follow = false;
                        next.mouse = None;
                        if !self.is_mic_offered(id) {
                            return Err(ApiError::conflict(
                                "conflict",
                                "Share a microphone on the other computer first.",
                            ));
                        }
                    }
                    // Stop on a borrowed input must stay silent. Never fall
                    // back to this computer's hardware without a new choice.
                    if source.is_some() || next.receive.is_some() {
                        next.local = false;
                    }
                    next.receive = source;
                }
            }
            save(&self.dir, &next).map_err(|e| {
                ApiError::unavailable(format!("Could not save your microphone choice. {e}"))
            })?;
            if !self.mic_route.simulated
                && let Some(id) = &next.input
            {
                self.mic.choose(MicSource::Selected(id.clone()));
            }
            self.input.reset_idle_pointer();
            *prefs = next.clone();
            setup.preferences = next;
            self.mic_route.report(false, "");
            self.mic_route.refresh();
        }
        self.manual_microphone()?;
        self.invalidate_mic_check();
        self.publish_mic();
        self.publish_peripherals(true);
        if stop {
            return Ok(self.api_mic_setup().await.unwrap_or(setup));
        }
        setup.live = false;
        setup.text.clear();
        Ok(setup)
    }
}

// Changed choices and Stop cancel an in-progress connection as well as a running
// feed. Keep no strong Product reference between calls or while waiting for IO.
async fn supervise(me: Weak<Product>, mut wake: watch::Receiver<bool>) {
    loop {
        if *wake.borrow_and_update() {
            return;
        }
        let Some(p) = me.upgrade() else { return };
        let prefs = p.active_mic_prefs();
        let wanted = prefs.receive.is_some() || (prefs.local && p.mic.sharing());
        let paused = p.paused.load(Ordering::SeqCst);
        let simulated = p.mic_route.simulated;
        if !wanted || paused {
            p.mic_route
                .report(false, if paused && wanted { "Paused" } else { "" });
            drop(p);
            if wake.changed().await.is_err() {
                return;
            }
            continue;
        }
        drop(p);
        let result = tokio::select! {
            biased;
            changed = wake.changed() => { if changed.is_err() { return; } continue; },
            result = run(&me, prefs.receive.as_ref(), simulated) => result,
        };
        let Some(p) = me.upgrade() else { return };
        let (delay, message) = match result {
            Ok(()) => (WAIT, READY.to_owned()),
            Err(message) => (RETRY, message),
        };
        p.mic_route.report(false, &message);
        drop(p);
        tokio::select! {
            changed = wake.changed() => if changed.is_err() { return; },
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

fn current(me: &Weak<Product>) -> Result<Arc<Product>, String> {
    me.upgrade().ok_or_else(|| "Evani.Link is stopping.".into())
}

async fn run(
    me: &Weak<Product>,
    source: Option<&api::DeviceId>,
    simulated: bool,
) -> Result<(), String> {
    let mut device = tokio::task::spawn_blocking(move || endpoint(simulated))
        .await
        .map_err(|e| e.to_string())?
        .ok_or(INSTALL)?;
    while !device.reading()? {
        current(me)?.mic_route.report(false, READY);
        tokio::time::sleep(WAIT).await;
    }
    let mut tick = tokio::time::interval(WAIT);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    if let Some(id) = source {
        let p = current(me)?;
        if !p.is_mic_offered(id) {
            return Err("Waiting for the selected computer to share its mic.".into());
        }
        let mut feed = tokio::time::timeout(Duration::from_secs(10), p.api_mic_stream(id))
            .await
            .map_err(|_| "Waiting for the selected microphone.")?
            .map_err(|e| e.message)?;
        drop(p);
        loop {
            let frame = tokio::select! {
                _ = tick.tick() => {
                    if !device.reading()? { return Ok(()); }
                    if !current(me)?.is_mic_offered(id) { return Err("Waiting for the selected microphone.".into()); }
                    continue;
                }
                next = feed.recv() => next.ok_or("Microphone disconnected. Reconnecting…")?,
            };
            let p = current(me)?;
            if p.paused.load(Ordering::SeqCst) {
                return Ok(());
            }
            match api::mic::parse_mic_record(&frame) {
                Ok(Some((api::mic::MicRecord::Audio(a), _))) => {
                    device.push(&a.pcm, a.gap)?;
                    p.mic_route
                        .report(true, "Connected to Evani.Link Microphone");
                }
                Ok(Some((api::mic::MicRecord::Json(v), _))) => match v["type"].as_str() {
                    Some("stalled") => {
                        device.mute();
                        p.mic_route.report(false, "Reconnecting…");
                    }
                    Some("ended") => {
                        return Err(v["message"]
                            .as_str()
                            .unwrap_or("Microphone disconnected.")
                            .to_string());
                    }
                    _ => {}
                },
                _ => return Err("Invalid microphone frame.".into()),
            }
        }
    }

    // The local route on the physical mic’s computer. A hardware mic selected
    // directly in an app bypasses this route, so the UI names the virtual input.
    let src = current(me)?.mic.source();
    let (tx, mut rx) = mpsc::channel(capture::QUEUE);
    let _capture = tokio::task::spawn_blocking(move || capture::start(&src, tx))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let mut pcm = [0; link_audio::PCM_FRAME_BYTES];
    loop {
        let data = tokio::select! {
            _ = tick.tick() => {
                if !device.reading()? || !current(me)?.mic.sharing() { return Ok(()); }
                continue;
            }
            data = rx.recv() => data.ok_or("The selected microphone disconnected.")?,
        };
        let frame = match data {
            Captured::Frame(f) => f,
            Captured::Failed(e) => return Err(e.to_string()),
        };
        let p = current(me)?;
        if !p.wants_sound(None) {
            device.mute();
            p.mic_route
                .report(false, "Muted here while following the mouse");
            continue;
        }
        if frame.samples.len() != link_audio::FRAME_SAMPLES {
            return Err("Invalid microphone frame.".into());
        }
        for (pair, sample) in pcm.as_chunks_mut::<2>().0.iter_mut().zip(frame.samples) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        device.push(&pcm, frame.gap)?;
        p.mic_route
            .report(true, "Sharing this microphone with local apps");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(x: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[x; 32]).public()
    }

    #[test]
    fn one_pointer_destination_for_either_mouse_and_no_third_peer() {
        let remote = key(1);
        let other = key(2);
        for owner in [None, Some(remote)] {
            for (mode, right) in [
                (Mode::Ready, owner),
                (Mode::Controlling(remote), Some(remote)),
                (Mode::Controlled(remote), None),
                (Mode::Controlling(other), Some(other)),
            ] {
                for candidate in [None, Some(remote), Some(other)] {
                    assert_eq!(destination(mode, owner, candidate), candidate == right);
                    assert!(!destination(Mode::Off, owner, candidate));
                }
            }
        }
    }

    #[test]
    fn saved_microphone_is_pinned_and_invalid_settings_never_use_the_default() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(load(dir), MicPreferences::default());
        let prefs = MicPreferences {
            input: Some("a USB device".into()),
            receive: Some(convert::device_id(&key(1))),
            ..Default::default()
        };
        save(dir, &prefs).unwrap();
        assert_eq!(load(dir), prefs);
        let conflict = MicPreferences {
            follow: true,
            ..prefs
        };
        save(dir, &conflict).unwrap();
        assert_eq!(load(dir).input.as_deref(), Some(""));
        assert_eq!(load(dir).receive, None);
        std::fs::write(dir.join(FILE), "{").unwrap();
        assert_eq!(load(dir).input.as_deref(), Some(""));
    }
}
