//! Share one remote sound feed between the Link monitor and local apps.
//! Late readers get the current format or permission status and fresh PCM.
//! A normal listener is cancelled with its picture session. An explicit
//! speaker listener can remain, subject to the sender's active permission.
use super::{Product, screen_peer};
use bytes::Bytes;
use iroh::EndpointId;
use link_api::{self as api, ApiError, ApiResult};
use link_screen::sound::{self, Sound};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct Feeds(Mutex<HashMap<EndpointId, Weak<Feed>>>);
struct Feed {
    // Registration and status changes share a lock. A subscriber cannot
    // miss Started between reading this field and joining the broadcast.
    status: Mutex<Option<Bytes>>,
    frames: broadcast::Sender<(Bytes, bool)>,
    stop: CancellationToken,
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Feeds {
    pub(super) fn listen(
        &self,
        owner: &Arc<Product>,
        peer: EndpointId,
        until: CancellationToken,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        let mut map = self.0.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, f| f.strong_count() > 0);
        let mut fresh = false;
        let feed = map
            .get(&peer)
            .and_then(Weak::upgrade)
            .filter(|f| !f.stop.is_cancelled())
            .unwrap_or_else(|| {
                let f = Arc::new(Feed {
                    status: Mutex::new(None),
                    frames: broadcast::channel(6).0,
                    stop: CancellationToken::new(),
                });
                map.insert(peer, Arc::downgrade(&f));
                fresh = true;
                f
            });
        if feed.frames.receiver_count() >= 16 {
            return Err(ApiError::conflict(
                "conflict",
                "Close another sound preview first.",
            ));
        }
        let (tx, rx) = mpsc::channel(5);
        let mut frames = {
            let status = feed.status.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(record) = &*status {
                let _ = tx.try_send(record.clone());
            }
            feed.frames.subscribe()
        };
        if fresh {
            let weak = Arc::downgrade(&feed);
            let stop = feed.stop.clone();
            let owner = Arc::downgrade(owner);
            tokio::spawn(async move {
                tokio::select! {
                    _ = stop.cancelled() => {},
                    _ = receive(owner,peer,weak.clone()) => {},
                }
                stop.cancel();
            });
        }
        tokio::spawn(async move {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = until.cancelled() => break,
                    _ = tx.closed() => break,
                    next = frames.recv() => next,
                    _ = feed.stop.cancelled() => break,
                };
                let (record, terminal) = match next {
                    Ok(r) => r,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        frames = feed.frames.subscribe();
                        let latest = feed
                            .status
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        if let Some(status) = latest {
                            (status, false)
                        } else {
                            continue;
                        }
                    }
                    Err(_) => break,
                };
                // Slow readers never delay a different monitor or accumulate
                // seconds of sound. Reopen if the local consumer is stuck.
                if !matches!(
                    tokio::time::timeout(Duration::from_millis(150), tx.send(record)).await,
                    Ok(Ok(()))
                ) || terminal
                {
                    break;
                }
            }
        });
        Ok(rx)
    }

    pub(crate) fn forget(&self, peer: &EndpointId) {
        if let Some(f) = self
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(peer)
            .and_then(|w| w.upgrade())
        {
            f.stop.cancel();
        }
    }
    pub(crate) fn close(&self) {
        for (_, feed) in self.0.lock().unwrap_or_else(|p| p.into_inner()).drain() {
            if let Some(f) = feed.upgrade() {
                f.stop.cancel();
            }
        }
    }
}

fn describe(feed: &Weak<Feed>, value: serde_json::Value) {
    let Some(f) = feed.upgrade() else {
        return;
    };
    let mut status = f.status.lock().unwrap_or_else(|p| p.into_inner());
    let record = Bytes::from(api::json_record(&value));
    *status = Some(record.clone());
    let _ = f.frames.send((record, value["type"] == "ended"));
}

async fn receive(owner: Weak<Product>, peer: EndpointId, feed: Weak<Feed>) {
    let Some((conn, source)) = owner
        .upgrade()
        .and_then(|p| Some((p.node.connection(&peer)?, screen_peer(&p, &peer))))
    else {
        return;
    };
    let Ok(Ok((_control, mut recv))) =
        tokio::time::timeout(Duration::from_secs(3), sound::open(&conn)).await
    else {
        describe(
            &feed,
            json!({"type":"ended","reason":"unavailable","message":"The computer sound stream did not open."}),
        );
        return;
    };
    let mut answered = false;
    let mut started = false;
    let mut seq = 0u64;
    let mut last = None;
    loop {
        let next = tokio::time::timeout(Duration::from_secs(10), sound::read(&mut recv)).await;
        let Ok(Ok(msg)) = next else {
            if !answered {
                describe(
                    &feed,
                    json!({"type":"ended","reason":"unsupported","message":"Update Evani.Link on the sharing computer to receive computer sound."}),
                );
            } else {
                describe(
                    &feed,
                    json!({"type":"ended","reason":"disconnected","message":"Computer sound disconnected."}),
                );
            }
            return;
        };
        answered = true;
        match msg {
            Sound::Started => {
                started = true;
                last = None;
                describe(
                    &feed,
                    json!({"type":"started","codec":"pcm_s16le","sample_rate":sound::RATE,
                    "channels":sound::CHANNELS,"frame_samples":sound::FRAMES,"source":{"id":source.id,"name":source.name}}),
                );
            }
            Sound::Off => {
                started = false;
                describe(
                    &feed,
                    json!({"type":"paused","reason":"sound_off","message":"Turn on Computer sound on the sharing computer."}),
                );
            }
            Sound::Unavailable => {
                describe(
                    &feed,
                    json!({"type":"ended","reason":"unavailable","message":"Check the sharing computer’s output device or system audio permission."}),
                );
                return;
            }
            Sound::Ended => {
                describe(
                    &feed,
                    json!({"type":"ended","reason":"sharing_stopped","message":"Computer sound stopped."}),
                );
                return;
            }
            Sound::Block {
                seq: n,
                captured_unix_ms,
                gap,
                pcm,
            } if started => {
                let Some(f) = feed.upgrade() else {
                    return;
                };
                let Ok(()) = owner
                    .upgrade()
                    .ok_or(())
                    .and_then(|p| p.screen_link(&peer).map(|_| ()).map_err(|_| ()))
                else {
                    return;
                };
                let gap = gap || last.is_none_or(|a: u64| a.checked_add(1) != Some(n));
                last = Some(n);
                let bytes =
                    api::mic::audio_record(gap, seq + 1, seq * 20_000, captured_unix_ms, &pcm);
                seq += 1;
                let _ = f.frames.send((Bytes::from(bytes), false));
            }
            Sound::Idle => {
                if let Some(f) = feed.upgrade() {
                    let _ = f.frames.send((
                        Bytes::from(api::json_record(&json!({"type":"idle"}))),
                        false,
                    ));
                }
            }
            _ => return,
        }
    }
}
