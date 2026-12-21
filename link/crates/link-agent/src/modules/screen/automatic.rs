//! Remember the one named connection that the local owner selected. An
//! ordinary share, a pairing or a request from another device cannot opt in.
//! Keyboard, media and clipboard permissions have their own persistent stores.
use super::{ApiError, ApiResult, EndpointId, LinkState, Mutex, PathStatus, Product, api, convert};
use crate::product::peripherals::Choice;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::Ordering},
};

const FILE: &str = "home-connection.json";

#[path = "owners.rs"]
mod owners;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    owner: api::DeviceId,
    peer: api::DeviceId,
    paired: u64,
    screen: bool,
    sound: bool,
    speaker: bool,
    #[serde(default)]
    audio: owners::Audio,
    #[serde(default)]
    accept_output: bool,
}

#[derive(Default)]
pub(crate) struct AutoShare {
    pub(super) serial: Mutex<()>,
    saved: Mutex<Option<Saved>>,
    confirmed: Mutex<Option<(EndpointId, owners::Audio)>>,
}

impl AutoShare {
    pub(crate) fn load(dir: &Path) -> Self {
        let saved = fs::read(dir.join(FILE))
            .ok()
            .filter(|b| b.len() <= 1024)
            .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
            .filter(|s| s.version == 1 && s.owner != s.peer);
        Self {
            saved: Mutex::new(saved),
            ..Self::default()
        }
    }

    fn get(&self) -> Option<Saved> {
        self.saved.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    // Updates and revocations are serialised with the link-change callback.
    fn save(&self, dir: &Path, value: Option<Saved>) -> ApiResult<()> {
        if self.get() == value {
            return Ok(());
        }
        let path = dir.join(FILE);
        let write = || -> std::io::Result<()> {
            if let Some(v) = &value {
                let tmp = path.with_extension("json.tmp");
                fs::write(&tmp, serde_json::to_vec(v)?)?;
                fs::rename(tmp, &path)
            } else {
                match fs::remove_file(&path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    other => other,
                }
            }
        };
        let result = write();
        if result.is_ok() || value.is_none() {
            if value.is_none() {
                *self.confirmed.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            *self.saved.lock().unwrap_or_else(|e| e.into_inner()) = value;
        }
        result.map_err(|_| {
            ApiError::unavailable("Link couldn't save the automatic connection preference.")
        })
    }
}

fn home(state: LinkState, path: &PathStatus) -> bool {
    state == LinkState::Ready && super::home_network(path)
}

impl Product {
    pub(crate) fn saved_screen_target(&self) -> Option<EndpointId> {
        self.auto_share
            .get()
            .as_ref()
            .and_then(|s| self.same_pair(s))
    }

    fn same_pair(&self, s: &Saved) -> Option<EndpointId> {
        if s.owner != convert::device_id(&self.node.id()) {
            return None;
        }
        let key = convert::endpoint_id(&s.peer)?;
        let pairs = self.paired_list();
        (pairs.refusal().is_none() && pairs.get(&key)?.paired_at == s.paired).then_some(key)
    }

    pub(super) fn describe_auto_share(&self, state: &mut api::ShareState) {
        if let Some(s) = self.auto_share.get()
            && let Some(key) = self.same_pair(&s)
        {
            state.reconnect_to = Some(super::screen_peer(self, &key));
            state.reconnect_screen = s.screen;
            state.reconnect_sound = s.sound;
            state.reconnect_speaker = s.speaker;
            state.output_here = s.audio.output.here;
            state.microphone_here = s.audio.microphone.here;
            state.audio_confirmed = *self
                .auto_share
                .confirmed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                == Some((key, s.audio));
        }
    }

    pub(super) fn remember_share(
        &self,
        requested: Option<bool>,
        target: Option<EndpointId>,
        screen: bool,
        sound: bool,
    ) -> ApiResult<()> {
        let previous = self.auto_share.get();
        if requested == Some(true) {
            let key =
                target.ok_or_else(|| ApiError::bad_request("Select one paired home computer."))?;
            if self.paused.load(Ordering::SeqCst)
                || self.settings_refused().is_some()
                || self.peripherals_choice(&key) == Choice::Off
                || !self.node.peer(&key).is_some_and(|p| home(p.state, &p.path))
            {
                return Err(ApiError::conflict(
                    "conflict",
                    "Use a permitted connection on the home network.",
                ));
            }
            if previous
                .as_ref()
                .is_some_and(|s| self.same_pair(s).is_some_and(|k| k != key))
                || self.screen_sound.screen_target().is_some_and(|k| k != key)
                || self.screen_sound.destination().is_some_and(|k| k != key)
                || self.peripherals.share_screen.load(Ordering::SeqCst)
            {
                return Err(ApiError::conflict(
                    "conflict",
                    "Stop the other connection before choosing this one.",
                ));
            }
            let paired = self
                .paired_list()
                .get(&key)
                .ok_or_else(ApiError::unknown_peer)?
                .paired_at;
            return self.auto_share.save(
                &self.dir,
                Some(Saved {
                    version: 1,
                    owner: convert::device_id(&self.node.id()),
                    peer: convert::device_id(&key),
                    paired,
                    screen,
                    sound,
                    speaker: self.screen_sound.destination() == Some(key),
                    accept_output: previous
                        .as_ref()
                        .is_some_and(|s| self.same_pair(s) == Some(key) && s.accept_output),
                    audio: previous
                        .filter(|s| self.same_pair(s) == Some(key))
                        .map(|s| s.audio)
                        .unwrap_or_default(),
                }),
            );
        }
        if let Some(mut s) = previous {
            if requested == Some(false) && target.is_some() && self.same_pair(&s) != target {
                return Err(ApiError::conflict(
                    "conflict",
                    "The active connection changed.",
                ));
            }
            if requested == Some(false)
                || (screen && (target.is_none() || self.same_pair(&s) != target))
            {
                let result = self.auto_share.save(&self.dir, None);
                if s.audio.microphone.here.is_some() {
                    self.mic_route.refresh();
                }
                return result;
            }
            s.screen = screen;
            s.sound = sound;
            self.auto_share.save(&self.dir, Some(s))?;
        }
        Ok(())
    }

    pub(super) fn remember_speaker(&self, to: Option<EndpointId>) -> ApiResult<()> {
        if let Some(mut s) = self.auto_share.get() {
            s.audio.output.manual();
            s.accept_output = false;
            s.speaker = to.is_some() && self.same_pair(&s) == to;
            self.auto_share.save(&self.dir, Some(s))?;
        }
        Ok(())
    }

    pub(crate) fn forget_auto_share(&self, key: &EndpointId) {
        let _guard = self
            .auto_share
            .serial
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self
            .auto_share
            .get()
            .is_some_and(|s| s.peer == convert::device_id(key))
            && let Err(e) = self.auto_share.save(&self.dir, None)
        {
            tracing::warn!("{}", e.message);
        }
    }

    pub(crate) fn restore_auto_share(self: &Arc<Self>) {
        let _guard = self
            .auto_share
            .serial
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(s) = self.auto_share.get() else {
            return;
        };
        let Some(key) = self.same_pair(&s) else {
            return;
        };
        let allowed = !self.paused.load(Ordering::SeqCst)
            && self.settings_refused().is_none()
            && self.peripherals_choice(&key) != Choice::Off
            && self.node.peer(&key).is_some_and(|p| home(p.state, &p.path));
        let current = self.screen_sound.screen_target();
        let sending = self.screen_sound.destination();
        if !allowed {
            *self
                .auto_share
                .confirmed
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            if current != Some(key) && sending != Some(key) {
                return;
            }
            self.screen_sound.revoke(&key);
            self.input.revoke_codex();
        } else {
            if current.is_some_and(|k| k != key)
                || self.peripherals.share_screen.load(Ordering::SeqCst)
            {
                return;
            }
            let speaker = s.speaker && sending.is_none();
            let target = s.screen.then_some(key);
            if current == target && self.screen_sound.enabled() == s.sound && !speaker {
                return;
            }
            self.screen_sound.set(s.sound && s.screen, target);
            if speaker {
                self.screen_sound.set_destination(Some(key));
            }
        }
        self.apply_peripherals();
        self.screen_announce_to(vec![key]);
        self.publish_screen_share();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_named_local_connection_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let s = Saved {
            version: 1,
            owner: api::DeviceId::from_bytes(&[1; 32]),
            peer: api::DeviceId::from_bytes(&[2; 32]),
            paired: 27,
            screen: true,
            sound: true,
            speaker: false,
            audio: Default::default(),
            accept_output: false,
        };
        let store = AutoShare::load(dir.path());
        assert_eq!(store.get(), None);
        store.save(dir.path(), Some(s.clone())).unwrap();
        let again = AutoShare::load(dir.path());
        assert_eq!(again.get(), Some(s));
        again.save(dir.path(), None).unwrap();
        assert_eq!(AutoShare::load(dir.path()).get(), None);
        fs::write(dir.path().join(FILE), b"bad settings").unwrap();
        assert_eq!(AutoShare::load(dir.path()).get(), None);
        assert!(home(LinkState::Ready, &PathStatus::DirectSameNetwork));
        assert!(!home(LinkState::Ready, &PathStatus::DirectInternet));
        assert!(!home(LinkState::Ready, &PathStatus::Relayed));
        assert!(!home(
            LinkState::Reconnecting,
            &PathStatus::DirectSameNetwork
        ));
    }
}
