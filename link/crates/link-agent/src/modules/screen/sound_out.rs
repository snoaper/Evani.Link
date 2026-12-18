//! Computer sound belongs to a screen session, never to a microphone grant.
//! The picture stream still works if either endpoint has no audio support.
use super::{Product, TEST_SCREEN_ENV};
use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_api::SoundStatus;
use link_audio::desktop::{self, Event};
use link_screen::{
    ScreenShare, Source,
    sound::{self, Sound},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{broadcast, watch};
use tracing::debug;

#[derive(Copy, Clone, Default, PartialEq, Eq)]
struct Grant {
    include: bool,
    screen_to: Option<EndpointId>,
    to: Option<EndpointId>,
}

impl Grant {
    fn allows(&self, screen: &ScreenShare, peer: &EndpointId) -> bool {
        self.to == Some(*peer)
            || (self.include
                && self.screen_to.is_none_or(|key| key == *peer)
                && screen.may_send_sound(peer))
    }
}

pub(crate) struct Sharing {
    enabled: watch::Sender<Grant>,
    pub(crate) receiving: super::sound_in::Feeds,
    listeners: Mutex<HashMap<EndpointId, Weak<()>>>,
    reports: Mutex<HashMap<EndpointId, SoundStatus>>,
    producer: Mutex<Weak<Producer>>,
}

impl Default for Sharing {
    fn default() -> Self {
        Self {
            enabled: watch::Sender::new(Grant::default()),
            receiving: Default::default(),
            listeners: Mutex::default(),
            reports: Mutex::default(),
            producer: Mutex::default(),
        }
    }
}

impl Sharing {
    pub(super) fn status(&self) -> std::collections::BTreeMap<String, SoundStatus> {
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(key, state)| (super::convert::device_id(key).to_string(), *state))
            .collect()
    }
    fn clear_error(&self, key: EndpointId) {
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|k, s| *k != key || *s != SoundStatus::Unavailable);
    }
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.borrow().include
    }
    pub(crate) fn screen_target(&self) -> Option<EndpointId> {
        self.enabled.borrow().screen_to
    }

    pub(crate) fn destination(&self) -> Option<EndpointId> {
        self.enabled.borrow().to
    }
    pub(crate) fn set_destination(&self, to: Option<EndpointId>) {
        self.enabled.send_if_modified(|g| {
            let changed = g.to != to;
            if changed {
                for key in g.to.into_iter().chain(to) {
                    self.clear_error(key);
                }
            }
            g.to = to;
            changed
        });
    }
    pub(crate) fn revoke(&self, key: &EndpointId) {
        self.clear_error(*key);
        self.enabled.send_if_modified(|g| {
            let previous = *g;
            if g.to == Some(*key) {
                g.to = None;
            }
            if g.screen_to == Some(*key) {
                g.screen_to = None;
                g.include = false;
            }
            previous != *g
        });
    }
    pub(crate) fn forget(&self, key: &EndpointId) {
        self.revoke(key);
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
        self.receiving.forget(key);
    }
    pub(crate) fn close(&self) {
        self.enabled.send_replace(Grant::default());
        self.receiving.close();
    }

    pub(crate) fn set(&self, on: bool, screen_to: Option<EndpointId>) {
        self.enabled.send_if_modified(|old| {
            let changed = old.include != on || old.screen_to != screen_to;
            if changed {
                self.reports
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|key, state| {
                        *state != SoundStatus::Unavailable || old.to == Some(*key)
                    });
            }
            old.screen_to = screen_to;
            old.include = on;
            changed
        });
    }

    fn claim(&self, peer: EndpointId) -> Option<Arc<()>> {
        let mut entries = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
        entries.retain(|_, r| r.strong_count() > 0);
        if entries.contains_key(&peer) {
            return None;
        }
        let token = Arc::new(());
        entries.insert(peer, Arc::downgrade(&token));
        Some(token)
    }

    /// One output device across all permitted PCs. The last subscription
    /// releases the capture even when the endpoint is completely silent.
    fn subscribe(&self) -> (Arc<Producer>, broadcast::Receiver<Arc<Sound>>) {
        let mut weak = self.producer.lock().unwrap_or_else(|p| p.into_inner());
        let producer = weak.upgrade().unwrap_or_else(|| {
            let producer = Arc::new(Producer {
                frames: broadcast::channel(6).0,
                ready: watch::Sender::new(None),
                stop: tokio_util::sync::CancellationToken::new(),
            });
            *weak = Arc::downgrade(&producer);
            let stop = producer.stop.clone();
            let frames = producer.frames.clone();
            let ready = producer.ready.clone();
            tokio::spawn(async move {
                let pattern = Source::from_hook(std::env::var(TEST_SCREEN_ENV).ok().as_deref())
                    != Source::Screen;
                let Ok(mut capture) = desktop::start(pattern) else {
                    ready.send_replace(Some(false));
                    return;
                };
                let mut seq = 0u64;
                loop {
                    let event = tokio::select! {
                        biased;
                        _ = stop.cancelled() => return,
                        next = capture.events.recv() => next,
                    };
                    match event {
                        Some(Event::Ready) => {
                            ready.send_replace(Some(true));
                        }
                        Some(Event::Samples {
                            pcm,
                            captured_unix_ms,
                            gap,
                        }) => {
                            seq += 1;
                            let _ = frames.send(Arc::new(Sound::Block {
                                seq,
                                captured_unix_ms,
                                gap,
                                pcm,
                            }));
                        }
                        Some(Event::Failed) | None => {
                            ready.send_replace(Some(false));
                            return;
                        }
                    }
                }
            });
            producer
        });
        let rx = producer.frames.subscribe();
        (producer, rx)
    }
}

/// Sending permission and actual audio activity are different. A receiver can
/// be waiting, playing or gone while its owner's Home switch remains on.
struct Report {
    owner: Weak<Product>,
    peer: EndpointId,
    state: Option<SoundStatus>,
    last_signal: Option<tokio::time::Instant>,
}
impl Report {
    fn new(owner: Weak<Product>, peer: EndpointId) -> Self {
        Self {
            owner,
            peer,
            state: None,
            last_signal: None,
        }
    }
    fn set(&mut self, state: Option<SoundStatus>) {
        if state == self.state {
            return;
        }
        self.state = state;
        if state != Some(SoundStatus::Sending) {
            self.last_signal = None;
        }
        if let Some(owner) = self.owner.upgrade() {
            {
                let mut map = owner
                    .screen_sound
                    .reports
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(s) = state {
                    map.insert(self.peer, s);
                } else {
                    map.remove(&self.peer);
                }
            }
            owner.publish_screen_share();
        }
    }
    fn sent(&mut self, block: &Sound) {
        if let Sound::Block { pcm, .. } = block
            && audible(pcm)
        {
            self.last_signal = Some(tokio::time::Instant::now());
            self.set(Some(SoundStatus::Sending));
        }
    }
    fn quiet_check(&mut self) {
        if self
            .last_signal
            .is_some_and(|then| then.elapsed() >= Duration::from_millis(1200))
        {
            self.set(Some(SoundStatus::Quiet));
        }
    }
}
impl Drop for Report {
    fn drop(&mut self) {
        if self.state != Some(SoundStatus::Unavailable) {
            self.set(None);
        }
    }
}

fn audible(pcm: &[u8]) -> bool {
    pcm.as_chunks::<2>()
        .0
        .iter()
        .any(|b| i16::from_le_bytes(*b).unsigned_abs() > 32)
}

struct Producer {
    frames: broadcast::Sender<Arc<Sound>>,
    ready: watch::Sender<Option<bool>>,
    stop: tokio_util::sync::CancellationToken,
}
impl Drop for Producer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(super) fn register(owner: &Arc<Product>) {
    let weak = Arc::downgrade(owner);
    owner.screen.on_sound(Arc::new(move |peer, send, recv| {
        let Some(p) = weak.upgrade() else {
            return;
        };
        let Some(claim) = p.screen_sound.claim(peer) else {
            // A quick mute/unmute or speaker change can race the previous
            // stream's FIN. Report an ended session so the client can retry,
            // instead of making this look like a pre-audio sender.
            tokio::spawn(async move {
                let mut send = send;
                let _ = write(&mut send, &Sound::Ended).await;
                let _ = send.finish();
            });
            return;
        };
        let enabled = p.screen_sound.enabled.subscribe();
        let screen = p.screen.clone();
        let owner = weak.clone();
        tokio::spawn(async move {
            let _claim = claim;
            if let Err(e) = serve(owner, screen, enabled, peer, send, recv).await {
                debug!("Screen sound closed: {e}");
            }
        });
    }));
}

async fn write(send: &mut SendStream, msg: &Sound) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_millis(500), sound::send(send, msg)).await??;
    Ok(())
}

async fn serve(
    owner: Weak<Product>,
    screen: ScreenShare,
    mut enabled: watch::Receiver<Grant>,
    peer: EndpointId,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let _ = send.set_priority(link_proto::StreamKind::Screen.priority());
    // The lending callback can read this same watch value. Copy the grant
    // and release the guard before entering it, including under revocation.
    let allowed = |rx: &watch::Receiver<Grant>| {
        let grant = *rx.borrow();
        grant.allows(&screen, &peer)
    };
    let mut watchers = screen.subscribe_watchers();
    let mut check = tokio::time::interval(Duration::from_millis(200));
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buf = [0; 1];
    let mut last = tokio::time::Instant::now();
    let mut report = Report::new(owner.clone(), peer);
    'session: loop {
        if !screen.sound_link_ok(&peer) {
            break;
        }
        let grant = *enabled.borrow_and_update();
        let on = grant.allows(&screen, &peer);
        if !on {
            report.set(None);
            write(&mut send, &Sound::Off).await?;
            loop {
                tokio::select! {
                    _ = recv.read(&mut buf) => return Ok(()),
                    changed = enabled.changed() => if changed.is_err() {break 'session;},
                    _ = watchers.changed() => {},
                    _ = check.tick() => {},
                }
                if !screen.sound_link_ok(&peer) {
                    break 'session;
                }
                if allowed(&enabled) {
                    continue 'session;
                }
                if last.elapsed() >= Duration::from_secs(2) {
                    write(&mut send, &Sound::Idle).await?;
                    last = tokio::time::Instant::now();
                }
            }
        }
        report.set(Some(SoundStatus::Opening));
        let Some((producer, mut blocks)) = owner.upgrade().map(|p| p.screen_sound.subscribe())
        else {
            break;
        };
        let mut ready = producer.ready.subscribe();
        let mut started = false;
        loop {
            if !screen.sound_link_ok(&peer) {
                break 'session;
            }
            if !allowed(&enabled) {
                continue 'session;
            }
            let state = *ready.borrow_and_update();
            if state == Some(false) {
                report.set(Some(SoundStatus::Unavailable));
                write(&mut send, &Sound::Unavailable).await?;
                let _ = send.finish();
                return Ok(());
            }
            if state == Some(true) && !started {
                write(&mut send, &Sound::Started).await?;
                report.set(Some(SoundStatus::Quiet));
                started = true;
            }
            tokio::select! {
                biased;
                _ = recv.read(&mut buf) => return Ok(()),
                changed = enabled.changed() => if changed.is_err() {break 'session;},
                _ = watchers.changed() => continue,
                _ = ready.changed() => continue,
                _ = check.tick() => {
                    report.quiet_check();
                    if last.elapsed()>=Duration::from_secs(2){
                        write(&mut send,&Sound::Idle).await?;
                        last=tokio::time::Instant::now();
                    }
                }
                next = blocks.recv(), if started => match next {
                    Ok(block)=>{
                        if !allowed(&enabled) || !screen.sound_link_ok(&peer){continue 'session;}
                        write(&mut send,&block).await?;
                        report.sent(&block);
                        last=tokio::time::Instant::now();
                    }
                    Err(broadcast::error::RecvError::Lagged(_))=>continue,
                    Err(_)=>break 'session,
                },
            }
        }
    }
    write(&mut send, &Sound::Ended).await?;
    let _ = send.finish();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permission_silence_and_audible_data_are_different() {
        assert!(!audible(&[0; 3840]));
        assert!(!audible(&32_i16.to_le_bytes()));
        assert!(audible(&(-33_i16).to_le_bytes()));
        assert!(audible(&i16::MIN.to_le_bytes()));
    }
}
