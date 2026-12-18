//! Dispatch a single upstream watch to all local viewers of the same peer.
//! Opening and changing formats are serialized. A re-dial cannot race the
//! previous watch's reconnect loop. No frame or key picture is cached.
use super::{
    Product, screen_peer,
    transport::{Record, Timeline},
};
use bytes::Bytes;
use iroh::EndpointId;
use link_api::{ApiError, ApiResult};
use link_screen::{Codec, WatchRequest};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc, oneshot};
use tracing::info;

type Output = mpsc::Receiver<Bytes>;
const MAX_LOCAL_VIEWERS: usize = 16;
const QUEUE: usize = 3;
const KEY_INTERVAL: Duration = Duration::from_millis(400);
const SLOW_READER: Duration = Duration::from_secs(30);

struct Join {
    request: WatchRequest,
    reply: oneshot::Sender<ApiResult<Output>>,
}

#[derive(Default)]
struct Signals {
    key: Notify,
    active: AtomicBool,
    cancel: tokio_util::sync::CancellationToken,
}

struct Entry {
    joins: mpsc::Sender<Join>,
    signals: Arc<Signals>,
}

#[derive(Default)]
pub(crate) struct RunningWatches {
    entries: Mutex<HashMap<EndpointId, Entry>>,
}

impl RunningWatches {
    pub(super) async fn join(
        &self,
        product: &Arc<Product>,
        peer: EndpointId,
        request: WatchRequest,
    ) -> ApiResult<Output> {
        // If a reader arrives while the last reader is closing, wait for that
        // worker to retire before creating a fresh one.
        for _ in 0..2 {
            let tx = {
                let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
                entries.retain(|_, e| !e.joins.is_closed());
                let entry = entries.entry(peer).or_insert_with(|| {
                    let (joins, rx) = mpsc::channel(MAX_LOCAL_VIEWERS);
                    let signals = Arc::new(Signals::default());
                    let owner = Arc::downgrade(product);
                    tokio::spawn(run(owner, peer, signals.clone(), rx));
                    Entry { joins, signals }
                });
                entry.joins.clone()
            };
            let (reply, rx) = oneshot::channel();
            let join = Join {
                request: request.clone(),
                reply,
            };
            match tx.try_send(join) {
                Ok(()) => {
                    if let Ok(r) = rx.await {
                        return r;
                    }
                }
                Err(mpsc::error::TrySendError::Full(_)) => return Err(busy()),
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        Err(ApiError::unavailable(
            "This screen is closing. Try again in a moment.",
        ))
    }

    pub(super) fn lifetime(
        &self,
        peer: &EndpointId,
    ) -> Option<tokio_util::sync::CancellationToken> {
        let map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.get(peer)?;
        (entry.signals.active.load(Ordering::Acquire)
            && !entry.signals.cancel.is_cancelled()
            && !entry.joins.is_closed())
        .then(|| entry.signals.cancel.child_token())
    }

    pub(super) fn ask_key(&self, peer: &EndpointId) -> bool {
        let map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let Some(e) = map.get(peer) else {
            return false;
        };
        if e.joins.is_closed()
            || !e.signals.active.load(Ordering::Acquire)
            || e.signals.cancel.is_cancelled()
        {
            return false;
        }
        e.signals.key.notify_one();
        true
    }

    pub(crate) fn forget(&self, peer: &EndpointId) {
        if let Some(e) = self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(peer)
        {
            e.signals.cancel.cancel();
        }
    }

    pub(crate) fn close(&self) {
        for entry in self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
        {
            entry.signals.cancel.cancel();
        }
    }
}

fn busy() -> ApiError {
    ApiError::conflict(
        "conflict",
        "This computer already has too many local views of that screen.",
    )
}

/// Keep the active profile whenever it meets every viewer's limits. Otherwise
/// narrow it once, before the next reader starts. Never send an unsupported
/// codec or exceed a reader's requested frame rate or dimensions.
fn common(mut req: WatchRequest, other: &WatchRequest) -> ApiResult<WatchRequest> {
    req.codecs.retain(|c| other.codecs.contains(c));
    if req.codecs.is_empty() {
        return Err(ApiError::conflict(
            "conflict",
            "Another viewer needs a different format. Allow both H.264 and JPEG or close the other view.",
        ));
    }
    req.max_fps = req.max_fps.min(other.max_fps);
    req.max_width = req.max_width.min(other.max_width);
    req.max_height = req.max_height.min(other.max_height);
    Ok(req)
}

struct Reader {
    tx: mpsc::Sender<Bytes>,
    request: WatchRequest,
    // If the queue is full, the description must precede the next key frame.
    pending: Option<Bytes>,
    key_needed: bool,
    blocked: Option<Instant>,
}

impl Reader {
    fn new(request: WatchRequest, start: Bytes) -> (Self, Output) {
        let (tx, rx) = mpsc::channel(QUEUE);
        tx.try_send(start).expect("a fresh queue has room");
        (
            Self {
                tx,
                request,
                pending: None,
                key_needed: true,
                blocked: None,
            },
            rx,
        )
    }

    fn describe(&mut self, start: &Bytes) {
        self.key_needed = true;
        self.pending = if self.tx.try_send(start.clone()).is_err() {
            Some(start.clone())
        } else {
            None
        };
    }

    fn interested(&self) -> bool {
        !self.tx.is_closed() && self.blocked.is_none_or(|t| t.elapsed() < SLOW_READER)
    }

    fn frame(&mut self, key: bool, data: &Bytes) {
        if self.key_needed && !key {
            return;
        }
        if let Some(description) = &self.pending {
            if self.tx.capacity() < 2 || self.tx.try_send(description.clone()).is_err() {
                self.blocked.get_or_insert_with(Instant::now);
                return;
            }
            self.pending = None;
        }
        // Never block a healthy viewer on another viewer's socket. After
        // dropping a delta frame its decoder waits for a new IDR with SPS/PPS.
        if self.tx.try_send(data.clone()).is_ok() {
            self.blocked = None;
            self.key_needed = false;
        } else {
            self.blocked.get_or_insert_with(Instant::now);
            self.key_needed = true;
        }
    }

    fn wants_key(&self) -> bool {
        self.key_needed && self.tx.capacity() > usize::from(self.pending.is_some())
    }
}

fn end(readers: &mut Vec<Reader>, end: Bytes) {
    for reader in readers.drain(..) {
        if let Err(mpsc::error::TrySendError::Full(bytes)) = reader.tx.try_send(end.clone()) {
            // Finish backlogged clients independently, without retaining capture.
            tokio::spawn(async move {
                let _ = tokio::time::timeout(SLOW_READER, reader.tx.send(bytes)).await;
            });
        }
    }
}

async fn empty(readers: &[Reader]) {
    for r in readers {
        r.tx.closed().await;
    }
}

fn ended() -> Bytes {
    Record::End(serde_json::json!({"type":"ended","reason":"sharing_stopped","message":"Screen sharing stopped."})).bytes()
}

/// One worker owns the upstream for this peer, including during initial dial,
/// reconnection, a negotiated change of format and final shutdown.
async fn run(
    owner: Weak<Product>,
    key: EndpointId,
    signals: Arc<Signals>,
    mut joins: mpsc::Receiver<Join>,
) {
    let _stop_sound = signals.cancel.clone().drop_guard();
    let Some(mut first) = joins.recv().await else {
        return;
    };
    let Some(product) = owner.upgrade() else {
        return;
    };
    let peer = screen_peer(&product, &key);
    let mut profile = first.request.clone();
    let opened = tokio::select! {
        _=signals.cancel.cancelled()=>return,
        _=first.reply.closed()=>return,
        result=product.open_screen(key,&profile)=>result,
    };
    drop(product);
    let mut transport = match opened {
        Ok(w) => w,
        Err(e) => {
            let _ = first.reply.send(Err(e));
            return;
        }
    };
    let mut start = Record::Description(transport.description(&peer)).bytes();
    let (reader, output) = Reader::new(first.request, start.clone());
    signals.active.store(true, Ordering::Release);
    let _ = first.reply.send(Ok(output));
    let mut readers = vec![reader];
    let mut clock = Timeline::default();
    let mut last_key: Option<Instant> = None;
    info!("Watching {}'s screen on one connection.", peer.name);
    loop {
        let count = readers.len();
        readers.retain(Reader::interested);
        if readers.is_empty() {
            break;
        }
        if count != readers.len() {
            info!("screen: {} local viewer(s) remaining.", readers.len());
        }
        let join = tokio::select! {
            _=signals.cancel.cancelled()=>break,
            _=empty(&readers)=>break,
            _=signals.key.notified()=>{
                transport.request_key().await;
                last_key=Some(Instant::now());
                continue;
            }
            next=transport.next(&peer,&mut clock)=>{
                match next{
                    Record::End(_)=>{end(&mut readers,next.bytes());break;}
                    Record::Description(_)=>{
                        start=next.bytes();
                        for r in &mut readers{r.describe(&start);}
                    }
                    Record::Frame(ref h,_)=>{
                        let bytes=next.bytes();
                        for r in &mut readers{r.frame(h.key,&bytes);}
                        if readers.iter().any(Reader::wants_key) && last_key.is_none_or(|t|t.elapsed()>=KEY_INTERVAL){
                            transport.request_key().await;
                            last_key=Some(Instant::now());
                        }
                    }
                    Record::Stats(mut stats)=>{
                        stats["local_viewers"]=readers.len().into();
                        let bytes=Record::Stats(stats).bytes();
                        for r in &readers{
                            if r.pending.is_none() && r.tx.capacity()>1 {let _=r.tx.try_send(bytes.clone());}
                        }
                    }
                    Record::Status(_)=>{
                        let bytes=next.bytes();
                        for r in &readers{
                            if r.pending.is_none(){let _=r.tx.try_send(bytes.clone());}
                        }
                    }
                }
                continue;
            }
            j=joins.recv()=>match j{Some(j)=>j,None=>break},
        };
        if join.reply.is_closed() {
            continue;
        }
        if readers.len() >= MAX_LOCAL_VIEWERS {
            let _ = join.reply.send(Err(busy()));
            continue;
        }
        let Some(product) = owner.upgrade() else {
            break;
        };
        if let Err(e) = product.screen_link(&key) {
            let _ = join.reply.send(Err(e));
            continue;
        }
        // Keep a previously narrowed profile while it still works. Readers
        // leaving must not cause a second format change or restart capture.
        if !matches!(common(profile.clone(),&join.request),Ok(ref q) if q==&profile) {
            let plan = readers
                .iter()
                .skip(1)
                .try_fold(readers[0].request.clone(), |q, r| common(q, &r.request))
                .and_then(|q| common(q, &join.request));
            let plan = match plan {
                Ok(q) => q,
                Err(e) => {
                    let _ = join.reply.send(Err(e));
                    continue;
                }
            };
            // No H.264 encoder was available when the current request tried
            // H.264 first. Do not interrupt a working JPEG feed to try it again.
            if plan.codecs == [Codec::H264]
                && profile.codecs.first() == Some(&Codec::H264)
                && transport.codec() == Codec::Jpeg
            {
                let _ = join.reply.send(Err(ApiError::conflict(
                    "conflict",
                    "This screen is sending JPEG. Allow JPEG to join this view.",
                )));
                continue;
            }
            clock.resume(transport.fps());
            transport.stop().await;
            let open = async |q: WatchRequest| {
                tokio::select! {
                    _=signals.cancel.cancelled()=>Err(ApiError::unavailable("This view was closed.")),
                    result=product.open_screen(key,&q)=>result,
                }
            };
            // A failed change may mean the encoder can't meet the request.
            // Recheck the gate and restore the old feed once, never in a loop.
            let (new, failed) = match open(plan.clone()).await {
                Ok(w) => {
                    profile = plan;
                    (w, None)
                }
                Err(e) => match open(profile.clone()).await {
                    Ok(w) => (w, Some(e)),
                    Err(_) => {
                        signals.active.store(false, Ordering::Release);
                        let _ = join.reply.send(Err(e));
                        end(&mut readers, ended());
                        return;
                    }
                },
            };
            transport = new;
            start = Record::Description(transport.description(&peer)).bytes();
            for r in &mut readers {
                r.describe(&start);
            }
            last_key = None;
            if let Some(e) = failed {
                let _ = join.reply.send(Err(e));
                continue;
            }
        }
        let (reader, output) = Reader::new(join.request, start.clone());
        if join.reply.send(Ok(output)).is_ok() {
            readers.push(reader);
            if transport.codec() == Codec::H264 {
                signals.key.notify_one();
            }
            info!("screen: {} local viewers sharing one watch.", readers.len());
        }
    }
    signals.active.store(false, Ordering::Release);
    signals.cancel.cancel();
    end(&mut readers, ended());
    transport.stop().await;
    info!("Stopped watching {}'s screen.", peer.name);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile(codecs: Vec<Codec>) -> WatchRequest {
        WatchRequest {
            codecs,
            max_fps: 60,
            max_width: 2560,
            max_height: 1600,
        }
    }
    fn reader() -> (Reader, Output) {
        let (r, mut rx) = Reader::new(profile(vec![Codec::H264]), Bytes::from_static(b"start"));
        assert_eq!(&rx.try_recv().unwrap()[..], b"start");
        (r, rx)
    }
    #[test]
    fn both_apps_keep_h264_when_their_limits_differ() {
        let tray = profile(vec![Codec::H264, Codec::Jpeg]);
        let live = WatchRequest {
            max_fps: 30,
            max_width: 1920,
            max_height: 1080,
            ..tray.clone()
        };
        assert_eq!(common(tray.clone(), &live).unwrap(), live);
        assert_eq!(common(live.clone(), &tray).unwrap(), live);
        let jpeg = profile(vec![Codec::Jpeg]);
        assert_eq!(common(tray, &jpeg).unwrap(), jpeg);
        assert!(common(jpeg, &profile(vec![Codec::H264])).is_err());
    }
    #[test]
    fn late_reader_waits_for_an_independent_picture() {
        let (mut original, mut a) = reader();
        let key = Bytes::from(vec![1; 1024]);
        let delta = Bytes::from(vec![2; 128]);
        original.frame(true, &key);
        a.try_recv().unwrap();
        let (mut late, mut b) = reader();
        original.frame(false, &delta);
        late.frame(false, &delta);
        assert_eq!(a.try_recv().unwrap(), delta);
        assert!(b.try_recv().is_err());
        assert!(late.wants_key());
        for r in [&mut original, &mut late] {
            r.frame(true, &key);
        }
        // A single serialized buffer is shared, even at full resolution.
        assert_eq!(a.try_recv().unwrap().as_ptr(), key.as_ptr());
        assert_eq!(b.try_recv().unwrap().as_ptr(), key.as_ptr());
        assert!(!late.wants_key());
    }
    #[test]
    fn one_full_queue_cannot_block_a_live_view_or_get_broken_deltas() {
        let (mut slow, mut a) = reader();
        let (mut live, mut b) = reader();
        for n in 0..100u8 {
            let frame = Bytes::from(vec![n]);
            slow.frame(n == 0, &frame);
            live.frame(n == 0, &frame);
            assert_eq!(b.try_recv().unwrap(), frame);
        }
        assert_eq!(a.len(), QUEUE);
        assert!(!slow.wants_key());
        for _ in 0..QUEUE {
            a.try_recv().unwrap();
        }
        slow.frame(false, &Bytes::from_static(b"old delta"));
        assert!(a.try_recv().is_err());
        assert!(slow.wants_key());
        slow.frame(true, &Bytes::from_static(b"IDR"));
        assert_eq!(&a.try_recv().unwrap()[..], b"IDR");
        assert!(!slow.wants_key());
        assert!(slow.blocked.is_none());
        slow.blocked = Some(Instant::now() - SLOW_READER);
        assert!(!slow.interested());
        assert!(live.interested());
    }
    #[test]
    fn latest_description_must_precede_key_even_after_pressure() {
        let (mut r, mut a) = reader();
        for _ in 0..QUEUE {
            r.frame(true, &Bytes::from_static(b"old"));
        }
        r.describe(&Bytes::from_static(b"superseded"));
        r.describe(&Bytes::from_static(b"new"));
        a.try_recv().unwrap();
        assert!(!r.wants_key());
        r.frame(true, &Bytes::from_static(b"early"));
        for _ in 1..QUEUE {
            assert_eq!(&a.try_recv().unwrap()[..], b"old");
        }
        assert!(r.wants_key());
        r.frame(false, &Bytes::from_static(b"delta"));
        r.frame(true, &Bytes::from_static(b"key"));
        assert_eq!(&a.try_recv().unwrap()[..], b"new");
        assert_eq!(&a.try_recv().unwrap()[..], b"key");
        assert!(a.try_recv().is_err());
    }
    #[tokio::test]
    async fn terminal_record_reaches_the_backlogged_reader_independently() {
        let (mut slow, mut a) = reader();
        let (ready, mut b) = reader();
        for _ in 0..QUEUE {
            slow.frame(true, &Bytes::from_static(b"frame"));
        }
        let mut readers = vec![slow, ready];
        end(&mut readers, ended());
        assert!(readers.is_empty());
        assert_eq!(b.try_recv().unwrap(), ended());
        for _ in 0..QUEUE {
            a.try_recv().unwrap();
        }
        assert_eq!(a.recv().await.unwrap(), ended());
        assert!(a.recv().await.is_none());
        assert!(b.recv().await.is_none());
    }
}
