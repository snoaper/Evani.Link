//! Two independent choices on the saved Home pair. Only relative choices
//! and revision numbers cross the authenticated stream. No hardware names,
//! addresses, new permissions or arbitrary device IDs come from a peer.
use super::*;
use api::{HomeAudioChoice, HomeAudioDevice};
use link_proto::StreamKind;
use link_screen::proto::{MAX_MSG, ScreenRequest};
use std::time::Duration;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pick {
    generation: u64,
    pub(super) here: Option<bool>,
    #[serde(default)]
    manual: bool,
}

impl Pick {
    fn choose(&mut self, here: bool) {
        self.generation = self.generation.saturating_add(1);
        self.here = Some(here);
        self.manual = false;
    }
    pub(super) fn manual(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.here = None;
        self.manual = true;
    }
    fn merge(&mut self, other: Self, local_first: bool) {
        let Some(remote_here) = other.here else {
            return;
        };
        let here = !remote_here;
        if self.manual
            || other.manual
            || other.generation == 0
            || other.generation > i64::MAX as u64
            || other.generation < self.generation
            || (other.generation == self.generation && here != local_first)
        {
            return;
        }
        self.generation = other.generation;
        self.here = Some(here);
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Audio {
    pub(super) output: Pick,
    pub(super) microphone: Pick,
}

impl Audio {
    fn matches(self, other: Self) -> bool {
        [
            (self.output, other.output),
            (self.microphone, other.microphone),
        ]
        .into_iter()
        .all(|(a, b)| {
            a.here.is_none() || a.here == b.here.map(|v| !v) && a.generation == b.generation
        })
    }
}

impl Product {
    fn home_audio_pair(&self, key: EndpointId) -> Option<Saved> {
        let s = self.auto_share.get()?;
        (self.same_pair(&s) == Some(key)
            && !self.paused.load(Ordering::SeqCst)
            && self.settings_refused().is_none()
            && self.peripherals_choice(&key) != Choice::Off
            && self.node.peer(&key).is_some_and(|p| home(p.state, &p.path)))
        .then_some(s)
    }

    pub(crate) fn home_microphone(&self) -> Option<(api::DeviceId, bool)> {
        let s = self.auto_share.get()?;
        let here = s.audio.microphone.here?;
        self.same_pair(&s)?;
        Some((s.peer, here))
    }

    pub(crate) fn manual_microphone(&self) -> ApiResult<()> {
        let _guard = self
            .auto_share
            .serial
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(mut s) = self.auto_share.get() {
            s.audio.microphone.manual();
            self.auto_share.save(&self.dir, Some(s))?;
            self.mic_route.refresh();
            self.publish_screen_share();
        }
        Ok(())
    }

    fn home_audio_change(
        &self,
        key: EndpointId,
        local: Option<HomeAudioChoice>,
        other: Option<Audio>,
    ) -> ApiResult<Audio> {
        let _guard = self
            .auto_share
            .serial
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut s = self
            .home_audio_pair(key)
            .ok_or_else(|| ApiError::link_not_ready("Connect both computers on Home first."))?;
        let before = s.audio;
        if let Some(choice) = local {
            match choice.device {
                HomeAudioDevice::Output => {
                    s.accept_output = true;
                    s.audio.output.choose(choice.here);
                }
                HomeAudioDevice::Microphone => {
                    if !self.may_use_home_mic(&s.peer) {
                        return Err(ApiError::conflict(
                            "conflict",
                            "Another computer supplies the microphone. Stop it in Advanced first.",
                        ));
                    }
                    s.audio.microphone.choose(choice.here);
                }
            }
        } else if let Some(received) = other {
            let first = s.owner.as_str() < s.peer.as_str();
            // The peer cannot turn on audio capture on a machine that
            // has never opted in, or override a local Advanced stop.
            if s.accept_output || s.speaker || received.output.here == Some(false) {
                s.audio.output.merge(received.output, first);
            }
            if self.mic_lend(&key).is_ok() && self.mic.sharing() && self.may_sync_home_mic(&s.peer)
            {
                s.audio.microphone.merge(received.microphone, first);
            }
        }
        let audio = s.audio;
        let changed_confirmation = if let Some(remote) = other {
            let mut slot = self
                .auto_share
                .confirmed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let value = audio.matches(remote).then_some((key, audio));
            let changed = *slot != value;
            *slot = value;
            changed
        } else {
            false
        };
        if before == audio {
            if changed_confirmation {
                self.publish_screen_share();
            }
            return Ok(audio);
        }
        let output = before.output != audio.output;
        if output {
            if self.screen_sound.destination().is_some_and(|k| k != key)
                || self.screen_sound.screen_target().is_some_and(|k| k != key)
                || self.peripherals.share_screen.load(Ordering::SeqCst)
            {
                return Err(ApiError::conflict(
                    "conflict",
                    "Another computer is using sound.",
                ));
            }
            s.accept_output |= s.speaker;
            s.speaker = audio.output.here == Some(false);
            s.sound = s.speaker && s.screen;
        }
        self.auto_share.save(&self.dir, Some(s.clone()))?;
        if output {
            // Stop the previous direction before listening to the reverse
            // stream. WASAPI captures our local playback in the PC mix.
            self.screen_sound.set_destination(s.speaker.then_some(key));
            self.screen_sound
                .set(s.sound, self.screen_sound.screen_target());
        }
        if before.microphone != audio.microphone {
            self.mic_route.refresh();
            self.publish_mic();
        }
        self.publish_screen_share();
        Ok(audio)
    }

    pub(crate) fn choose_home_audio(
        self: &Arc<Self>,
        choice: HomeAudioChoice,
    ) -> ApiResult<api::ShareState> {
        let key = convert::endpoint_id(&choice.peer).ok_or_else(ApiError::unknown_peer)?;
        self.home_audio_change(key, Some(choice), None)?;
        self.sync_home_audio(key);
        Ok(self.api_screen_share())
    }

    pub(crate) fn start_home_audio(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let capacity = Arc::new(tokio::sync::Semaphore::new(4));
        self.screen
            .on_home_audio(Arc::new(move |key, mut send, mut recv| {
                let Some(p) = weak.upgrade() else { return };
                let Ok(permit) = capacity.clone().try_acquire_owned() else {
                    return;
                };
                if p.home_audio_pair(key).is_none() {
                    return;
                }
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = tokio::time::timeout(Duration::from_secs(3), async {
                        let bytes = recv.read_to_end(512).await.ok()?;
                        let audio: Audio = serde_json::from_slice(&bytes).ok()?;
                        let result = p.home_audio_change(key, None, Some(audio)).ok()?;
                        send.write_all(&serde_json::to_vec(&result).ok()?)
                            .await
                            .ok()?;
                        send.finish().ok()
                    })
                    .await;
                });
            }));
    }

    pub(crate) fn sync_home_audio(self: &Arc<Self>, key: EndpointId) {
        let Some(s) = self.home_audio_pair(key) else {
            return;
        };
        if s.audio == Audio::default() {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            for delay in [0, 1, 4, 12] {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                let Some(p) = weak.upgrade() else { return };
                if !p
                    .home_audio_pair(key)
                    .is_some_and(|now| now.paired == s.paired && now.audio == s.audio)
                {
                    return;
                }
                let sync = async {
                    let conn = p.node.connection(&key)?;
                    let (mut send, mut recv) = conn.open_bi().await.ok()?;
                    send.write_all(&[StreamKind::Screen as u8]).await.ok()?;
                    link_proto::frame::write_frame(&mut send, &ScreenRequest::HomeAudio, MAX_MSG)
                        .await
                        .ok()?;
                    send.write_all(&serde_json::to_vec(&s.audio).ok()?)
                        .await
                        .ok()?;
                    send.finish().ok()?;
                    let bytes = recv.read_to_end(512).await.ok()?;
                    let answer: Audio = serde_json::from_slice(&bytes).ok()?;
                    if p.home_audio_pair(key)?.paired != s.paired {
                        return None;
                    }
                    p.home_audio_change(key, None, Some(answer)).ok()
                };
                if matches!(
                    tokio::time::timeout(Duration::from_secs(3), sync).await,
                    Ok(Some(_))
                ) {
                    return;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revisions_do_not_cross_devices_or_resurrect_stopped_sharing() {
        let mut a = Audio::default();
        a.output.choose(false);
        a.microphone.choose(true);
        let mut b = Audio::default();
        b.output.merge(a.output, false);
        b.microphone.merge(a.microphone, false);
        assert!(a.matches(b) && b.matches(a));
        b.output.choose(false);
        let old = a.output;
        a.output.merge(b.output, true);
        b.output.merge(old, false);
        assert!(a.matches(b));
        assert_eq!(a.microphone.here, Some(true));
        b.output.manual();
        a.output.choose(true);
        a.output.choose(true);
        b.output.merge(a.output, false);
        assert_eq!(b.output.here, None);
        assert!(!a.matches(b));
    }
    #[test]
    fn simultaneous_selections_resolve_to_one_computer() {
        for here in [false, true] {
            let mut a = Pick::default();
            let mut b = Pick::default();
            a.choose(here);
            b.choose(here);
            let old = a;
            a.merge(b, true);
            b.merge(old, false);
            assert_eq!(a.here, Some(true));
            assert_eq!(b.here, Some(false));
        }
    }
}
