//! The lending side: "lend my microphone" (off until "Allow peripherals" says so) and the
//! answers to the microphone connections paired computers open.
//!
//! Rules (the same as the camera's):
//! - Every stream and connection is checked by the agent's [`Gate`] (paired, trusted, linked on
//!   the home network) before anything else is read; a computer that fails it gets a refusal and
//!   not one chunk.
//! - The microphone is lent only to a computer the [`LendHook`] accepts ("Allow peripherals" on
//!   for it), asked when it looks, when it starts listening and every second while it listens.
//! - The sound goes only on a connection of its own on the home network (the agent's
//!   [`PathCheck`], every second): never on the link itself, over the internet or a relay.
//! - The microphone is opened only while someone listens, and closed the moment they stop, the
//!   link drops, the switch goes off or Evani.Link closes.
//! - Nothing is recorded or saved.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use link_proto::frame::{read_frame, write_frame};
use link_screen::{EndReason, Gate, LendHook, PathCheck, PathFault, RefuseReason};
use tokio::sync::{mpsc, watch};

use crate::{
    capture::{self, CaptureError, Captured, MicSource},
    proto::*,
};

/// Called when a paired computer says it now lends (or no longer lends) its microphone.
pub type MicAnnounceHook = Arc<dyn Fn(EndpointId, MicStatus) + Send + Sync>;

/// How the microphone is lent.
#[derive(Debug, Clone)]
pub struct MicConfig {
    /// This computer's name as the others show it.
    pub name: String,
    /// The microphone, or a test tone.
    pub source: MicSource,
    /// Computers that may listen at once (each listening computer shares one feed among all
    /// its own listeners).
    pub max_listeners: usize,
    /// How long a request waits for a link that is only reconnecting.
    pub link_wait: Duration,
}

impl MicConfig {
    pub fn new(name: impl Into<String>, source: MicSource) -> Self {
        MicConfig {
            name: name.into(),
            source,
            max_listeners: 1,
            link_wait: link_screen::LINK_WAIT,
        }
    }
}

const RUNNING: u8 = 0;
const REPLACED: u8 = 1;
const REVOKED: u8 = 2;

/// The lent microphone and who listens. Cheap to clone.
#[derive(Clone)]
pub struct MicShare {
    inner: Arc<Inner>,
}

/// Only the owner decides which side hears a frame when following the mouse.
pub type RouteHook = Arc<dyn Fn(&EndpointId) -> bool + Send + Sync>;

struct Inner {
    source: watch::Sender<MicSource>,
    route: RwLock<Option<RouteHook>>,
    cfg: MicConfig,
    gate: Gate,
    lend: RwLock<Option<LendHook>>,
    announce: RwLock<Option<MicAnnounceHook>>,
    sharing: watch::Sender<bool>,
    closing: watch::Sender<bool>,
    listeners: Mutex<Vec<(u64, EndpointId)>>,
    listeners_tx: watch::Sender<usize>,
    next_id: AtomicU64,
    conns: Mutex<HashMap<EndpointId, (u64, watch::Sender<u8>)>>,
}

impl std::fmt::Debug for MicShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MicShare")
            .field("sharing", &self.sharing())
            .field("listeners", &self.listeners().len())
            .finish()
    }
}

struct ListenerGuard(Arc<Inner>, u64);

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        let mut l = self.0.listeners.lock().unwrap_or_else(|p| p.into_inner());
        l.retain(|(id, _)| *id != self.1);
        self.0.listeners_tx.send_replace(l.len());
    }
}

struct Forget(Arc<Inner>, EndpointId, u64);

impl Drop for Forget {
    fn drop(&mut self) {
        let mut map = self.0.conns.lock().unwrap_or_else(|p| p.into_inner());
        if map.get(&self.1).is_some_and(|(id, _)| *id == self.2) {
            map.remove(&self.1);
        }
    }
}

impl MicShare {
    /// Lending starts **off**.
    pub fn new(cfg: MicConfig, gate: Gate) -> MicShare {
        MicShare {
            inner: Arc::new(Inner {
                source: watch::Sender::new(cfg.source.clone()),
                route: RwLock::new(None),
                cfg,
                gate,
                lend: RwLock::new(None),
                announce: RwLock::new(None),
                sharing: watch::Sender::new(false),
                closing: watch::Sender::new(false),
                listeners: Mutex::new(Vec::new()),
                listeners_tx: watch::Sender::new(0),
                next_id: AtomicU64::new(1),
                conns: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn name(&self) -> &str {
        &self.inner.cfg.name
    }

    /// The microphone (or the test tone) this lends.
    pub fn source(&self) -> MicSource {
        self.inner.source.borrow().clone()
    }

    pub fn choose(&self, source: MicSource) {
        self.inner.source.send_if_modified(|old| {
            if *old == source {
                return false;
            }
            *old = source;
            true
        });
    }

    pub fn on_route(&self, hook: RouteHook) {
        *self.inner.route.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn sharing(&self) -> bool {
        *self.inner.sharing.borrow()
    }

    /// Lends the microphone (to the computers the [`LendHook`] accepts) or stops lending it.
    /// Off ends every listener at once. Returns whether it changed.
    pub fn set_sharing(&self, on: bool) -> bool {
        self.inner.sharing.send_if_modified(|s| {
            let changed = *s != on;
            *s = on;
            changed
        })
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.inner.sharing.subscribe()
    }

    /// Follows how many computers listen.
    pub fn subscribe_listeners(&self) -> watch::Receiver<usize> {
        self.inner.listeners_tx.subscribe()
    }

    /// The computers listening now.
    pub fn listeners(&self) -> Vec<EndpointId> {
        self.inner
            .listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(_, k)| *k)
            .collect()
    }

    /// Sets who this computer lends its microphone to.
    pub fn on_lend(&self, hook: LendHook) {
        *self.inner.lend.write().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    fn lend_to(&self, peer: &EndpointId) -> Result<(), String> {
        let hook = self
            .inner
            .lend
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        match hook {
            Some(h) => h(peer),
            None => Ok(()),
        }
    }

    /// Called with every "I now lend / no longer lend my microphone" a trusted computer sends.
    pub fn on_announce(&self, hook: MicAnnounceHook) {
        *self
            .inner
            .announce
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// What this computer tells `peer`: lent to it now, or not.
    pub fn status_for(&self, peer: &EndpointId) -> MicStatus {
        let sharing = self.sharing() && self.lend_to(peer).is_ok();
        MicStatus {
            sharing,
            name: self.inner.cfg.name.clone(),
            codecs: if sharing {
                vec![AudioCodec::Pcm16]
            } else {
                Vec::new()
            },
        }
    }

    fn signal(&self, peer: &EndpointId, what: u8) -> bool {
        let conns = self.inner.conns.lock().unwrap_or_else(|p| p.into_inner());
        match conns.get(peer) {
            Some((_, tx)) => {
                let _ = tx.send(what);
                true
            }
            None => false,
        }
    }

    /// Ends `peer`'s listening now, quietly (unpaired, its link went away). Returns whether it
    /// was listening.
    pub fn end_listen(&self, peer: &EndpointId) -> bool {
        self.signal(peer, REPLACED)
    }

    /// Ends `peer`'s listening now with `sharing_stopped`: no longer lent to it.
    pub fn revoke(&self, peer: &EndpointId) -> bool {
        self.signal(peer, REVOKED)
    }

    /// Ends every listener ("Evani.Link is closing").
    pub fn close(&self) {
        self.inner.closing.send_replace(true);
        self.set_sharing(false);
    }

    /// Answers one link stream of kind `Audio` (its first byte was already read): a look or an
    /// announcement. Returns at once.
    pub fn handle(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.serve_stream(peer, send, recv).await {
                tracing::debug!("microphone stream from {}: {e:#}", peer.fmt_short());
            }
        });
    }

    async fn serve_stream(
        &self,
        peer: EndpointId,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> anyhow::Result<()> {
        let req: MicRequest =
            tokio::time::timeout(Duration::from_secs(10), read_frame(&mut recv, MAX_MSG)).await??;
        // The gate comes first: an untrusted computer learns nothing more.
        if let Err((reason, message)) = (self.inner.gate)(&peer) {
            tracing::info!("microphone: refused {} ({reason:?})", peer.fmt_short());
            if matches!(req, MicRequest::Probe) {
                write_frame(&mut send, &MicReply::Refused { reason, message }, MAX_MSG).await?;
            }
            let _ = send.finish();
            return Ok(());
        }
        match req {
            MicRequest::Probe => {
                let status = self.status_for(&peer);
                write_frame(&mut send, &MicReply::Status(status), MAX_MSG).await?;
            }
            MicRequest::Announce(st) => {
                let hook = self
                    .inner
                    .announce
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                if let Some(h) = hook {
                    h(peer, st);
                }
            }
        }
        let _ = send.finish();
        Ok(())
    }

    /// Answers one microphone connection a paired computer opened (the node has closed every
    /// key that isn't pinned, and every connection from off the home network). Returns at once;
    /// the connection is closed when it ends.
    pub fn handle_conn(&self, peer: EndpointId, conn: Connection, path: Option<PathCheck>) {
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.serve_conn(peer, &conn, path).await {
                tracing::debug!("microphone connection from {}: {e:#}", peer.fmt_short());
            }
            conn.close(VarInt::from_u32(0), b"done");
        });
    }

    async fn wait_for_gate(&self, peer: &EndpointId) -> Result<(), (RefuseReason, String)> {
        let began = Instant::now();
        loop {
            match (self.inner.gate)(peer) {
                Err((RefuseReason::LinkNotReady, _))
                    if began.elapsed() < self.inner.cfg.link_wait =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                other => return other,
            }
        }
    }

    async fn serve_conn(
        &self,
        peer: EndpointId,
        conn: &Connection,
        path: Option<PathCheck>,
    ) -> anyhow::Result<()> {
        let (mut send, mut recv) =
            tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await??;
        let _ = send.set_priority(link_proto::StreamKind::Audio.priority());
        if let Err((reason, message)) = self.wait_for_gate(&peer).await {
            tracing::info!("microphone: refused {} ({reason:?})", peer.fmt_short());
            return refuse(&mut send, reason, message).await;
        }
        let hello: ToSharer =
            tokio::time::timeout(Duration::from_secs(10), read_frame(&mut recv, MAX_MSG)).await??;
        let ToSharer::Hello { req } = hello else {
            anyhow::bail!("the first message wasn't Hello");
        };
        let name = self.inner.cfg.name.clone();
        if let Some(check) = &path {
            // A new connection may need a moment to settle on its direct path.
            let asked = Instant::now();
            loop {
                match check(conn) {
                    Ok(()) => break,
                    Err(PathFault::WrongNetwork(why))
                        if asked.elapsed() > Duration::from_secs(2) =>
                    {
                        return refuse(&mut send, RefuseReason::NotSameNetwork, why).await;
                    }
                    Err(PathFault::NotDirect(why))
                        if asked.elapsed() > self.inner.cfg.link_wait =>
                    {
                        return refuse(&mut send, RefuseReason::LinkNotReady, why).await;
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }
        if !self.sharing() {
            return refuse(&mut send, RefuseReason::NotSharing, not_lent(&name)).await;
        }
        if let Err(message) = self.lend_to(&peer) {
            return refuse(&mut send, RefuseReason::NotSharing, message).await;
        }
        if !req.codecs.contains(&AudioCodec::Pcm16) {
            return refuse(
                &mut send,
                RefuseReason::NoCodec,
                format!("{name} can't send its microphone in a form this PC plays."),
            )
            .await;
        }
        // A new connection from the same computer ends its old one (it connected again).
        let (signal_tx, mut signal) = watch::channel(RUNNING);
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let old = self
            .inner
            .conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(peer, (id, signal_tx));
        let _forget = Forget(self.inner.clone(), peer, id);
        let had_old = old.is_some();
        if let Some((_, old)) = old {
            let _ = old.send(REPLACED);
        }
        let mut guard = self.add_listener(peer);
        for _ in 0..40 {
            if guard.is_some() || !had_old {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            guard = self.add_listener(peer);
        }
        let Some(_guard) = guard else {
            return refuse(
                &mut send,
                RefuseReason::Busy,
                format!("{name}'s microphone is in use by another PC."),
            )
            .await;
        };
        // Asked again now it is on the list: a switch turned off while it was being let in
        // looked before it was there to be stopped.
        let now = if self.sharing() {
            self.lend_to(&peer)
        } else {
            Err(not_lent(&name))
        };
        if let Err(message) = now {
            tracing::info!(
                "microphone: no longer lent to {} (not_sharing)",
                peer.fmt_short()
            );
            return refuse(&mut send, RefuseReason::NotSharing, message).await;
        }

        // The microphone opens now, and closes when `capture_guard` goes.
        let (cap_tx, mut cap_rx) = mpsc::channel::<Captured>(capture::QUEUE);
        let mut choice = self.inner.source.subscribe();
        let source = choice.borrow_and_update().clone();
        let opened = tokio::task::spawn_blocking(move || capture::start(&source, cap_tx)).await?;
        let capture_guard = match opened {
            Ok(c) => c,
            Err(e) => {
                let (reason, message) = refusal_for(&name, &e);
                tracing::info!(
                    "microphone: can't open for {} ({reason:?})",
                    peer.fmt_short()
                );
                return refuse(&mut send, reason, message).await;
            }
        };
        tracing::info!(
            "microphone: {} is listening ({})",
            peer.fmt_short(),
            if self.source().is_microphone() {
                "the microphone"
            } else {
                "a test tone"
            }
        );
        write_frame(
            &mut send,
            &ToListener::Started(AudioStarted {
                codec: AudioCodec::Pcm16,
                sample_rate: SAMPLE_RATE,
                channels: 1,
                frame_samples: FRAME_SAMPLES as u32,
            }),
            MAX_MSG,
        )
        .await?;

        // The listener's messages, read on their own task.
        let (msg_tx, mut msg_rx) = mpsc::channel::<ToSharer>(8);
        let reader = tokio::spawn(async move {
            let mut recv = recv;
            while let Ok(m) = read_frame::<_, ToSharer>(&mut recv, MAX_MSG).await {
                if msg_tx.send(m).await.is_err() {
                    break;
                }
            }
        });
        let _abort = AbortOnDrop(reader);

        let mut sharing = self.subscribe();
        let mut closing = self.inner.closing.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut seq: u64 = 0;
        let began = Instant::now();
        let end: Option<(EndReason, String)> = loop {
            tokio::select! {
                _ = choice.changed() => break Some((EndReason::Error, "Microphone changed. Reconnecting.".into())),
                c = cap_rx.recv() => match c {
                    Some(Captured::Frame(mut f)) => {
                        if choice.has_changed().unwrap_or(true) { continue; }
                        let allowed = self.inner.route.read().unwrap_or_else(|e| e.into_inner())
                            .as_ref().is_none_or(|route| route(&peer));
                        // Keep the call open during mouse handoffs. No muted samples go on the wire.
                        if !allowed { f.samples.fill(0); }
                        seq += 1;
                        let mut data = Vec::with_capacity(PCM_FRAME_BYTES);
                        for s in &f.samples {
                            data.extend_from_slice(&s.to_le_bytes());
                        }
                        let chunk = ToListener::Chunk(Chunk {
                            seq,
                            pts_us: began.elapsed().as_micros() as u64,
                            captured_unix_ms: f.captured_unix_ms,
                            gap: f.gap,
                            data,
                        });
                        write_frame(&mut send, &chunk, MAX_MSG).await?;
                    }
                    Some(Captured::Failed(e)) => {
                        let reason = match e {
                            CaptureError::Blocked(_) => EndReason::Blocked,
                            _ => EndReason::CaptureFailed,
                        };
                        break Some((reason, format!("{name}'s microphone stopped: {e}")));
                    }
                    None => break Some((EndReason::Error, format!("{name}'s microphone stopped."))),
                },
                m = msg_rx.recv() => match m {
                    Some(ToSharer::Stop) | None => break None,
                    Some(ToSharer::Hello { .. }) => {}
                },
                _ = async { let _ = sharing.wait_for(|on| !on).await; } => {
                    break Some((EndReason::SharingStopped, stopped(&name)));
                }
                _ = async { let _ = closing.wait_for(|c| *c).await; } => {
                    break Some((EndReason::Closing, format!("Evani.Link on {name} is closing.")));
                }
                r = async {
                    signal.wait_for(|s| *s != RUNNING).await.map(|s| *s).unwrap_or(REPLACED)
                } => {
                    if r == REVOKED {
                        let message = self.lend_to(&peer).err().unwrap_or_else(|| stopped(&name));
                        break Some((EndReason::SharingStopped, message));
                    }
                    break None;
                }
                _ = conn.closed() => break None,
                _ = tick.tick() => {
                    if let Some(check) = &path
                        && let Err(fault) = check(conn)
                    {
                        break Some((EndReason::Error, format!("The connection's path changed ({}); connecting again.", fault.message().trim_end_matches('.'))));
                    }
                    // Asked again every second: a dropped, unpaired or off-home link ends the
                    // sound at once.
                    if let Err((reason, message)) = (self.inner.gate)(&peer) {
                        tracing::info!("microphone: sound to {} stops ({reason:?})", peer.fmt_short());
                        break Some((EndReason::Error, message));
                    }
                    if let Err(message) = self.lend_to(&peer) {
                        break Some((EndReason::SharingStopped, message));
                    }
                }
            }
        };
        drop(capture_guard);
        tracing::info!(
            "microphone: {} stopped listening; the microphone is closed",
            peer.fmt_short()
        );
        if let Some((reason, message)) = end {
            let _ = write_frame(&mut send, &ToListener::Ended { reason, message }, MAX_MSG).await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
        }
        Ok(())
    }

    fn add_listener(&self, peer: EndpointId) -> Option<ListenerGuard> {
        let mut l = self
            .inner
            .listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if l.len() >= self.inner.cfg.max_listeners {
            return None;
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        l.push((id, peer));
        self.inner.listeners_tx.send_replace(l.len());
        Some(ListenerGuard(self.inner.clone(), id))
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn not_lent(name: &str) -> String {
    format!("{name} doesn't lend its microphone to this PC. Turn on Allow peripherals on {name}.")
}

fn stopped(name: &str) -> String {
    format!("{name} stopped lending its microphone.")
}

/// A capture error as the refusal the listener sees.
pub fn refusal_for(name: &str, e: &CaptureError) -> (RefuseReason, String) {
    match e {
        CaptureError::Blocked(_) => (
            RefuseReason::Blocked,
            format!(
                "Windows' microphone privacy settings on {name} don't let Evani.Link use the microphone. On {name}, open Settings, Privacy & security, Microphone, and turn on \"Let desktop apps access your microphone\"."
            ),
        ),
        CaptureError::Busy(_) => (
            RefuseReason::Busy,
            format!("Another app on {name} is using the microphone on its own right now."),
        ),
        CaptureError::Failed(why) => (
            RefuseReason::CaptureFailed,
            format!("{name}'s microphone can't be used right now: {why}"),
        ),
    }
}

async fn refuse(
    send: &mut SendStream,
    reason: RefuseReason,
    message: String,
) -> anyhow::Result<()> {
    write_frame(send, &ToListener::Refused { reason, message }, MAX_MSG).await?;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_refusals_are_said_plainly() {
        let (r, m) = refusal_for("Omen", &CaptureError::Blocked(capture::BLOCKED_TEXT.into()));
        assert_eq!(r, RefuseReason::Blocked);
        assert!(m.contains("privacy settings on Omen"), "{m}");
        let (r, _) = refusal_for("Omen", &CaptureError::Busy(capture::BUSY_TEXT.into()));
        assert_eq!(r, RefuseReason::Busy);
        let (r, m) = refusal_for("Omen", &CaptureError::Failed(capture::NO_MIC_TEXT.into()));
        assert_eq!(r, RefuseReason::CaptureFailed);
        assert!(m.contains("no microphone"), "{m}");
    }
}
