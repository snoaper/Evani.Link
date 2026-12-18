//! A single negotiated screen stream, independent of how many local readers it has.
//! The camera keeps its own one-reader adapter and never joins a screen session.

use super::{ClassicSecond, fast_started_record, fast_stats_record, stalled_record};
use bytes::Bytes;
use link_api as api;
use link_screen::{FastEvent, FastWatching, WatchEvent, Watching};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Notify, mpsc};
use tracing::info;

pub(super) enum Transport {
    Fast(FastWatching),
    Classic {
        stream: Watching,
        counts: ClassicSecond,
        tick: tokio::time::Interval,
    },
}

pub(super) enum Record {
    Frame(api::PictureHeader, Vec<u8>),
    Description(Value),
    Stats(Value),
    Status(Value),
    End(Value),
}

/// Frame counters on the wire restart at each connection. Keep a single local
/// timeline, including when a second reader asks for a smaller common format.
#[derive(Default)]
pub(super) struct Timeline {
    base_seq: u64,
    base_pts: u64,
    last_seq: u64,
    last_pts: u64,
}

impl Timeline {
    pub fn resume(&mut self, fps: u32) {
        self.base_seq = self.last_seq;
        self.base_pts = self.last_pts + 1_000_000 / u64::from(fps.max(1));
    }

    fn frame(&mut self, mut h: api::PictureHeader, data: Vec<u8>) -> Record {
        h.seq += self.base_seq;
        h.pts_us += self.base_pts;
        self.last_seq = h.seq;
        self.last_pts = h.pts_us;
        Record::Frame(h, data)
    }
}

impl Record {
    pub fn bytes(&self) -> Bytes {
        match self {
            Self::Frame(h, data) => api::picture_record(h, data),
            Self::Description(v) | Self::Stats(v) | Self::Status(v) | Self::End(v) => {
                api::json_record(v)
            }
        }
        .into()
    }
}

impl Transport {
    pub fn classic(stream: Watching) -> Self {
        let period = Duration::from_secs(1);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self::Classic {
            stream,
            counts: ClassicSecond::default(),
            tick,
        }
    }

    pub fn codec(&self) -> link_screen::Codec {
        match self {
            Self::Fast(w) => w.started.codec,
            Self::Classic { stream, .. } => stream.started.codec,
        }
    }

    pub fn fps(&self) -> u32 {
        match self {
            Self::Fast(w) => w.started.fps,
            Self::Classic { stream, .. } => stream.started.fps,
        }
    }

    pub fn description(&self, peer: &api::ScreenPeer) -> Value {
        match self {
            Self::Fast(w) => fast_started_record(&w.started, peer),
            Self::Classic { stream, .. } => {
                let s = &stream.started;
                json!({"type":"started","codec":s.codec.name(),"codec_string":s.codec_string,
                    "width":s.width,"height":s.height,"fps":s.fps,"transport":"classic",
                    "source":{"id":peer.id,"name":peer.name}})
            }
        }
    }

    pub async fn request_key(&mut self) {
        match self {
            Self::Fast(w) => w.request_key(),
            Self::Classic { stream, .. } => {
                if let Err(e) = stream.request_key().await {
                    tracing::debug!("screen: key picture request failed: {e:#}");
                }
            }
        }
    }

    pub async fn stop(self) {
        match self {
            Self::Fast(w) => w.stop().await,
            Self::Classic { stream, .. } => stream.stop().await,
        }
    }

    /// Both readers are cancel safe in select! (the classic stream retains partial records).
    pub async fn next(&mut self, peer: &api::ScreenPeer, clock: &mut Timeline) -> Record {
        let name = &peer.name;
        let gone = || {
            Record::End(
                json!({"type":"ended","reason":"error","message":format!("{name} stopped sending pictures.")}),
            )
        };
        match self {
            Self::Fast(w) => match w.next().await {
                Some(FastEvent::Picture(h, data)) => clock.frame(
                    api::PictureHeader {
                        key: h.key,
                        width: h.width.min(u16::MAX as u32) as u16,
                        height: h.height.min(u16::MAX as u32) as u16,
                        seq: h.seq,
                        pts_us: h.pts_us,
                        captured_unix_ms: h.captured_unix_us / 1000,
                    },
                    data,
                ),
                Some(FastEvent::Stats(s)) => Record::Stats(fast_stats_record(
                    &s,
                    &w.started.encoder,
                    w.started.hardware,
                )),
                Some(FastEvent::Stalled { reason, waited_ms }) => {
                    Record::Status(stalled_record(name, reason, waited_ms))
                }
                Some(FastEvent::Resumed { started, changed }) => {
                    clock.resume(w.started.fps);
                    w.started = started;
                    info!("{name}'s screen is back.");
                    if changed {
                        Record::Description(fast_started_record(&w.started, peer))
                    } else {
                        Record::Status(json!({"type":"resumed"}))
                    }
                }
                Some(FastEvent::Ended { reason, message }) => {
                    Record::End(json!({"type":"ended","reason":reason.name(),"message":message}))
                }
                None => gone(),
            },
            Self::Classic {
                stream,
                counts,
                tick,
            } => {
                let event = tokio::select! {
                    n=stream.next()=>n,
                    _=tick.tick()=>return Record::Stats(counts.record()),
                };
                match event {
                    Some(Ok(WatchEvent::Picture(h, data))) => {
                        counts.add(data.len(), h.key);
                        clock.frame(
                            api::PictureHeader {
                                key: h.key,
                                width: h.width.min(u16::MAX as u32) as u16,
                                height: h.height.min(u16::MAX as u32) as u16,
                                seq: h.seq,
                                pts_us: h.pts_us,
                                captured_unix_ms: h.captured_unix_ms,
                            },
                            data,
                        )
                    }
                    Some(Ok(WatchEvent::Ended { reason, message })) => Record::End(
                        json!({"type":"ended","reason":reason.name(),"message":message}),
                    ),
                    Some(Err(e)) => Record::End(
                        json!({"type":"ended","reason":"error","message":format!("The link to {name} stopped: {e:#}.")}),
                    ),
                    None => gone(),
                }
            }
        }
    }
}

/// Preserve the independent camera stream's backpressure and lifetime.
pub(crate) fn stream_fast(
    peer: api::ScreenPeer,
    watching: FastWatching,
    key_asked: Arc<Notify>,
) -> mpsc::Receiver<Bytes> {
    let mut transport = Transport::Fast(watching);
    let (tx, rx) = mpsc::channel::<Bytes>(2);
    tokio::spawn(async move {
        let mut clock = Timeline::default();
        let initial = Record::Description(transport.description(&peer));
        let _ = tx.try_send(initial.bytes());
        loop {
            let record = tokio::select! {
                n=transport.next(&peer,&mut clock)=>n,
                _=key_asked.notified()=>{ transport.request_key().await;continue; }
                _=tx.closed()=>break,
            };
            let bytes = record.bytes();
            if matches!(record, Record::Stats(_)) {
                let _ = tx.try_send(bytes);
                continue;
            }
            if !matches!(
                tokio::time::timeout(Duration::from_secs(30), tx.send(bytes)).await,
                Ok(Ok(()))
            ) {
                break;
            }
            if matches!(record, Record::End(_)) {
                return;
            }
        }
        transport.stop().await;
    });
    rx
}
