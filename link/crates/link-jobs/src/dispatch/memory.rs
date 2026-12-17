//! Two [`PeerLink`]s joined in memory, with a transfer that copies folders locally
//! and checks every file (BUILD-PLAN M7 tests: "two engines wired by in-memory
//! channels with a fake transfer").
//!
//! A [`MemoryHub`] joins end [`End::A`] and end [`End::B`]. The test (or demo)
//! brings the link up and down, chooses what each side hears in `Hello`, can slow
//! transfers down so a job can be caught mid-transfer, can attach a fresh end after
//! an engine was killed, and can push crafted messages in (repeats, old sequence
//! numbers, credential grants).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_proto::{Msg, TransferId, TransferPurpose};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, watch};

use super::folders::list_files;
use super::{DownCause, LinkError, LinkEvent, Meter, PeerLink, TransferError};

/// One end of the in-memory link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum End {
    A,
    B,
}

impl End {
    fn other(self) -> End {
        match self {
            End::A => End::B,
            End::B => End::A,
        }
    }
    fn idx(self) -> usize {
        match self {
            End::A => 0,
            End::B => 1,
        }
    }
}

fn purpose_key(p: &TransferPurpose) -> String {
    match p {
        TransferPurpose::JobInputs(j) => format!("in-{}", j.hex()),
        TransferPurpose::JobResult(j) => format!("out-{}", j.hex()),
        TransferPurpose::Update { version } => format!("upd-{version}"),
        TransferPurpose::Diagnostic => "diag".into(),
        TransferPurpose::Clipboard { offer } => format!("clip-{offer}"),
        TransferPurpose::AppFile { channel, id, .. } => {
            let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
            format!("app-{channel}-{hex}")
        }
    }
}

struct Waiting {
    transfer: TransferId,
    folder: PathBuf,
    done: tokio::sync::oneshot::Sender<Result<(), TransferError>>,
}

struct Inner {
    up: bool,
    /// Goes up by one every time the link drops; transfers that started before
    /// fail with `LinkDown`.
    epoch: u64,
    senders: [Option<mpsc::UnboundedSender<LinkEvent>>; 2],
    /// Folders offered by a sender, keyed by (purpose, sending end).
    offered: HashMap<(String, End), Waiting>,
    chunk_delay: Duration,
    tap: Vec<(End, Msg)>,
}

/// The shared middle of an in-memory link.
#[derive(Clone)]
pub struct MemoryHub {
    inner: Arc<Mutex<Inner>>,
    arrived: Arc<Notify>,
    epoch_tx: Arc<watch::Sender<u64>>,
    /// Folder transfers running now, both directions and both ends.
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
}

impl Default for MemoryHub {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryHub {
    pub fn new() -> Self {
        let (epoch_tx, _) = watch::channel(0);
        MemoryHub {
            inner: Arc::new(Mutex::new(Inner {
                up: false,
                epoch: 0,
                senders: [None, None],
                offered: HashMap::new(),
                chunk_delay: Duration::ZERO,
                tap: Vec::new(),
            })),
            arrived: Arc::new(Notify::new()),
            epoch_tx: Arc::new(epoch_tx),
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A link object for `end`. Attaching again replaces the earlier one (an engine
    /// restarted after a crash).
    pub fn attach(&self, end: End) -> MemoryLink {
        let (tx, rx) = mpsc::unbounded_channel();
        self.lock().senders[end.idx()] = Some(tx);
        MemoryLink {
            end,
            hub: self.clone(),
            rx: tokio::sync::Mutex::new(rx),
        }
    }

    fn deliver(&self, to: End, ev: LinkEvent) {
        if let Some(tx) = &self.lock().senders[to.idx()] {
            let _ = tx.send(ev);
        }
    }

    /// Bring the link up. `a_hears` is the app version end A sees in B's `Hello`,
    /// and the other way round.
    ///
    /// Both `Up` events are delivered before either side can send anything on the
    /// new link (as a real link delivers `Up` before the session's first message).
    pub fn up(&self, a_hears: &str, b_hears: &str, relayed: bool) {
        let mut g = self.lock();
        g.up = true;
        for (end, hears) in [(End::A, a_hears), (End::B, b_hears)] {
            if let Some(tx) = &g.senders[end.idx()] {
                let _ = tx.send(LinkEvent::Up {
                    peer_version: hears.into(),
                    relayed,
                });
            }
        }
    }

    /// Drop the link. Each end is told its own cause (`a_cause` is what A hears
    /// about B). Transfers on the way fail.
    pub fn down(&self, a_cause: DownCause, b_cause: DownCause) {
        let epoch = {
            let mut g = self.lock();
            g.up = false;
            g.epoch += 1;
            // Pending offers of folders fail.
            for (_, w) in g.offered.drain() {
                let _ = w.done.send(Err(TransferError::LinkDown));
            }
            g.epoch
        };
        self.epoch_tx.send_replace(epoch);
        self.arrived.notify_waiters();
        self.deliver(End::A, LinkEvent::Down { cause: a_cause });
        self.deliver(End::B, LinkEvent::Down { cause: b_cause });
    }

    /// The connection under the transfers is replaced while both ends stay linked
    /// (neither hears a link down or up): transfers on the way fail with
    /// `LinkDown`, as a real transfer does when its connection goes.
    pub fn interrupt_transfers(&self) {
        let epoch = {
            let mut g = self.lock();
            g.epoch += 1;
            for (_, w) in g.offered.drain() {
                let _ = w.done.send(Err(TransferError::LinkDown));
            }
            g.epoch
        };
        self.epoch_tx.send_replace(epoch);
        self.arrived.notify_waiters();
    }

    /// How many folder transfers are running now (each end counts its own side).
    pub fn transfers_in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn is_up(&self) -> bool {
        self.lock().up
    }

    /// Wait this long per 64 KiB copied (to catch a job mid-transfer).
    pub fn set_chunk_delay(&self, d: Duration) {
        self.lock().chunk_delay = d;
    }

    /// Hand `to` a message as if the other end had sent it.
    pub fn inject(&self, to: End, msg: Msg) {
        self.deliver(to, LinkEvent::Msg(msg));
    }

    /// Every message sent so far, with the end that sent it.
    pub fn sent(&self) -> Vec<(End, Msg)> {
        self.lock().tap.clone()
    }
}

/// One end of an in-memory link.
pub struct MemoryLink {
    end: End,
    hub: MemoryHub,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<LinkEvent>>,
}

const CHUNK: usize = 64 * 1024;

impl MemoryLink {
    /// Fail with `LinkDown` if the link drops while `fut` runs.
    async fn while_up<T>(
        &self,
        fut: impl std::future::Future<Output = Result<T, TransferError>>,
    ) -> Result<T, TransferError> {
        let mut epoch_rx = self.hub.epoch_tx.subscribe();
        let start = *epoch_rx.borrow_and_update();
        if !self.hub.is_up() {
            return Err(TransferError::LinkDown);
        }
        struct Count(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for Count {
            fn drop(&mut self) {
                self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        self.hub
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _count = Count(self.hub.in_flight.clone());
        // The link going wins a tie: when the connection goes, both ends of a real
        // transfer see it interrupted (`LinkDown`), not "the receiver stopped".
        tokio::select! {
            biased;
            _ = async {
                loop {
                    if epoch_rx.changed().await.is_err() { std::future::pending::<()>().await; }
                    if *epoch_rx.borrow() != start { break; }
                }
            } => Err(TransferError::LinkDown),
            r = fut => r,
        }
    }
}

impl PeerLink for MemoryLink {
    async fn send(&self, msg: Msg) -> Result<(), LinkError> {
        {
            let mut g = self.hub.lock();
            if !g.up {
                return Err(LinkError::Down);
            }
            g.tap.push((self.end, msg.clone()));
        }
        self.hub.deliver(self.end.other(), LinkEvent::Msg(msg));
        Ok(())
    }

    async fn recv(&self) -> Option<LinkEvent> {
        self.rx.lock().await.recv().await
    }

    async fn send_folder(
        &self,
        transfer: TransferId,
        purpose: TransferPurpose,
        folder: PathBuf,
        meter: watch::Sender<Meter>,
    ) -> Result<(), TransferError> {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        self.while_up(async {
            {
                let mut g = self.hub.lock();
                g.offered.insert(
                    (purpose_key(&purpose), self.end),
                    Waiting {
                        transfer,
                        folder,
                        done: done_tx,
                    },
                );
            }
            self.hub.arrived.notify_waiters();
            meter.send_modify(|m| m.started = true);
            match done_rx.await {
                Ok(r) => r,
                Err(_) => Err(TransferError::Failed("the receiver stopped".into())),
            }
        })
        .await
    }

    async fn receive_folder(
        &self,
        expect: Option<TransferId>,
        purpose: TransferPurpose,
        into: PathBuf,
        meter: watch::Sender<Meter>,
    ) -> Result<TransferId, TransferError> {
        let key = (purpose_key(&purpose), self.end.other());
        self.while_up(async {
            // Wait for the sender's folder.
            let w = loop {
                let arrived = self.hub.arrived.notified();
                tokio::pin!(arrived);
                arrived.as_mut().enable();
                let found = {
                    let mut g = self.hub.lock();
                    let matches = g
                        .offered
                        .get(&key)
                        .is_some_and(|w| expect.is_none_or(|e| e == w.transfer));
                    if matches {
                        g.offered.remove(&key)
                    } else {
                        None
                    }
                };
                if let Some(w) = found {
                    break w;
                }
                arrived.await;
            };
            meter.send_modify(|m| m.started = true);
            let delay = self.hub.lock().chunk_delay;
            let r = copy_checked(&w.folder, &into, &meter, delay).await;
            let reply = r.clone().map(|_| ());
            let _ = w.done.send(reply);
            r.map(|_| w.transfer)
        })
        .await
    }
}

/// Copy every file and check it by its BLAKE3 hash, updating `meter`.
async fn copy_checked(
    from: &Path,
    to: &Path,
    meter: &watch::Sender<Meter>,
    delay: Duration,
) -> Result<(), TransferError> {
    let fail = |e: std::io::Error| TransferError::Failed(e.to_string());
    let from_owned = from.to_path_buf();
    let files = tokio::task::spawn_blocking(move || list_files(&from_owned))
        .await
        .map_err(|e| TransferError::Failed(e.to_string()))?
        .map_err(fail)?;
    let total: u64 = files.iter().map(|(_, s)| *s).sum();
    meter.send_modify(|m| {
        m.total = total;
        m.done = 0;
    });
    tokio::fs::create_dir_all(to).await.map_err(fail)?;
    let mut buf = vec![0u8; CHUNK];
    for (rel, _) in files {
        let src = from.join(&rel);
        let dst = to.join(&rel);
        if let Some(parent) = dst.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(fail)?;
        }
        let mut r = tokio::fs::File::open(&src).await.map_err(fail)?;
        let mut w = tokio::fs::File::create(&dst).await.map_err(fail)?;
        let mut h = blake3::Hasher::new();
        loop {
            let n = r.read(&mut buf).await.map_err(fail)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            w.write_all(&buf[..n]).await.map_err(fail)?;
            meter.send_modify(|m| m.done += n as u64);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        w.flush().await.map_err(fail)?;
        drop(w);
        let want = h.finalize();
        let got = hash_file(&dst).await.map_err(fail)?;
        if got != want {
            return Err(TransferError::Failed(format!(
                "{rel} did not match its checksum"
            )));
        }
    }
    Ok(())
}

async fn hash_file(p: &Path) -> std::io::Result<blake3::Hash> {
    let mut f = tokio::fs::File::open(p).await?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::JobId;

    fn tmp() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new()
            .prefix("memory-")
            .tempdir_in(base)
            .unwrap()
    }

    #[tokio::test]
    async fn messages_and_a_folder_cross() {
        let d = tmp();
        let src = d.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"hello").unwrap();
        std::fs::write(src.join("sub/b.bin"), vec![7u8; 200_000]).unwrap();
        let hub = MemoryHub::new();
        let a = hub.attach(End::A);
        let b = hub.attach(End::B);
        hub.up("1", "1", false);
        assert!(matches!(a.recv().await, Some(LinkEvent::Up { .. })));
        assert!(matches!(b.recv().await, Some(LinkEvent::Up { .. })));
        a.send(Msg::KeepAlive { n: 1 }).await.unwrap();
        assert_eq!(
            b.recv().await,
            Some(LinkEvent::Msg(Msg::KeepAlive { n: 1 }))
        );
        let job = JobId([3; 16]);
        let t = TransferId([4; 16]);
        let (m1, _r1) = watch::channel(Meter::default());
        let (m2, r2) = watch::channel(Meter::default());
        let dst = d.path().join("dst");
        let (s, r) = tokio::join!(
            a.send_folder(t, TransferPurpose::JobInputs(job), src.clone(), m1),
            b.receive_folder(None, TransferPurpose::JobInputs(job), dst.clone(), m2)
        );
        s.unwrap();
        assert_eq!(r.unwrap(), t);
        assert_eq!(std::fs::read(dst.join("sub/b.bin")).unwrap().len(), 200_000);
        assert_eq!(r2.borrow().done, 200_005);
    }

    #[tokio::test]
    async fn a_drop_fails_transfers_and_sends() {
        let d = tmp();
        let hub = MemoryHub::new();
        let a = hub.attach(End::A);
        let _b = hub.attach(End::B);
        hub.up("1", "1", false);
        let (m, _r) = watch::channel(Meter::default());
        let job = JobId([5; 16]);
        let h = tokio::spawn(async move {
            a.send_folder(
                TransferId([1; 16]),
                TransferPurpose::JobResult(job),
                d.path().to_path_buf(),
                m,
            )
            .await
        });
        tokio::task::yield_now().await;
        hub.down(DownCause::Offline, DownCause::Offline);
        assert_eq!(h.await.unwrap(), Err(TransferError::LinkDown));
        let a2 = hub.attach(End::A);
        assert_eq!(a2.send(Msg::KeepAlive { n: 2 }).await, Err(LinkError::Down));
    }
}
