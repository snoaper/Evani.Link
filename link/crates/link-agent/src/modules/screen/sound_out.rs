//! Computer sound belongs to a screen session, never to a microphone grant.
//! The picture stream still works if either endpoint has no audio support.
use super::{Product, TEST_SCREEN_ENV};
use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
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
    producer: Mutex<Weak<Producer>>,
}

impl Default for Sharing {
    fn default() -> Self {
        Self {
            enabled: watch::Sender::new(Grant::default()),
            receiving: Default::default(),
            listeners: Mutex::default(),
            producer: Mutex::default(),
        }
    }
}

impl Sharing {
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
            g.to = to;
            changed
        });
    }
    pub(crate) fn revoke(&self, key: &EndpointId) {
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
        self.receiving.forget(key);
    }
    pub(crate) fn close(&self) {
        self.enabled.send_replace(Grant::default());
        self.receiving.close();
    }

    pub(crate) fn set(&self, on: bool, screen_to: Option<EndpointId>) {
        self.enabled.send_if_modified(|old| {
            let changed = old.include != on || old.screen_to != screen_to;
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
    'session: loop {
        if !screen.sound_link_ok(&peer) {
            break;
        }
        let grant = *enabled.borrow_and_update();
        let on = grant.allows(&screen, &peer);
        if !on {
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
                write(&mut send, &Sound::Unavailable).await?;
                let _ = send.finish();
                return Ok(());
            }
            if state == Some(true) && !started {
                write(&mut send, &Sound::Started).await?;
                started = true;
            }
            tokio::select! {
                biased;
                _ = recv.read(&mut buf) => return Ok(()),
                changed = enabled.changed() => if changed.is_err() {break 'session;},
                _ = watchers.changed() => continue,
                _ = ready.changed() => continue,
                _ = check.tick() => {
                    if last.elapsed()>=Duration::from_secs(2){
                        write(&mut send,&Sound::Idle).await?;
                        last=tokio::time::Instant::now();
                    }
                }
                next = blocks.recv(), if started => match next {
                    Ok(block)=>{
                        if !enabled.borrow().allows(&screen,&peer) || !screen.sound_link_ok(&peer){continue 'session;}
                        write(&mut send,&block).await?;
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
