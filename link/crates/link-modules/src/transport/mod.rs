//! The link layer under every feature module: one interface ([`Transport`]) with two
//! implementations, [`LocalTransport`] (the home network) and [`InternetTransport`]
//! (over the internet, direct or through the owner's relay).
//!
//! Both run on the one link the computer already has ([`Links`]: one Iroh endpoint and
//! one connection per paired computer, `link-core`'s [`Node`]). Nothing on the wire
//! changes: a paired computer's link belongs to the local transport while its selected
//! path is on the home network (or this computer, in tests), and to the internet
//! transport while it runs across the internet or through the relay. "Same network
//! only" switches the internet transport off ([`TransportState::Off`]); the node then
//! refuses every internet path itself, as before.
//!
//! The transport a link was last on is remembered, so a link that drops (its path goes
//! to "waiting") is still reported to the instances that carried it.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, RwLock},
};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_core::{
    node::{Node, PathStatus, PeerStatus},
    path::{self, PathKind, Scope},
};
use link_proto::{Msg, StreamKind};

pub mod internet;
pub mod local;

pub use internet::InternetTransport;
pub use local::LocalTransport;

/// A boxed future, so [`Transport`] can be used as `dyn Transport`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Which transport: the home network or the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TransportKind {
    /// A direct path on the home network (or this computer).
    Local,
    /// A direct path across the internet, or the owner's relay.
    Internet,
}

impl TransportKind {
    /// Both transports, local first.
    pub const ALL: [TransportKind; 2] = [TransportKind::Local, TransportKind::Internet];

    /// The short name in logs and folder names (`transport/local`, `transport/internet`).
    pub fn tag(self) -> &'static str {
        match self {
            TransportKind::Local => "local",
            TransportKind::Internet => "internet",
        }
    }

    /// The other transport.
    pub fn other(self) -> TransportKind {
        match self {
            TransportKind::Local => TransportKind::Internet,
            TransportKind::Internet => TransportKind::Local,
        }
    }

    /// The transport a link's path belongs to; `None` while it has no path (waiting,
    /// asleep).
    pub fn of_path(p: &PathStatus) -> Option<TransportKind> {
        match p {
            PathStatus::DirectThisComputer | PathStatus::DirectSameNetwork => {
                Some(TransportKind::Local)
            }
            PathStatus::DirectInternet | PathStatus::Relayed => Some(TransportKind::Internet),
            PathStatus::Waiting(_) | PathStatus::AsleepOffline => None,
        }
    }

    /// The transport a connection's own selected path belongs to (the screen, camera
    /// and microphone connections beside the link), with the owner's place override
    /// applied as everywhere else ([`path::link_scope`]).
    pub fn of_conn(conn: &Connection) -> Option<TransportKind> {
        match path::selected(conn) {
            PathKind::Direct(sa) => Some(match path::link_scope(sa.ip()) {
                Scope::ThisComputer | Scope::SameNetwork => TransportKind::Local,
                Scope::Internet => TransportKind::Internet,
            }),
            PathKind::Relayed(_) => Some(TransportKind::Internet),
            _ => None,
        }
    }
}

impl std::fmt::Display for TransportKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.tag())
    }
}

/// A transport's health.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportState {
    /// Switched off: the internet transport while "Same network only" is chosen.
    Off,
    /// On; `linked` paired computers are linked on it now.
    Up { linked: usize },
}

impl TransportState {
    pub fn is_up(&self) -> bool {
        matches!(self, TransportState::Up { .. })
    }
}

/// Decides a peer's transport from the transport its path says (`None`: no path).
/// The default keeps the path's answer; tests (and nothing else) put two loopback
/// computers on different transports with it.
pub type Classifier =
    Arc<dyn Fn(&EndpointId, Option<TransportKind>) -> Option<TransportKind> + Send + Sync>;

/// The one link both transports share: this computer's [`Node`], and which transport
/// each paired computer's link is on.
#[derive(Clone)]
pub struct Links {
    node: Node,
    classifier: Arc<RwLock<Option<Classifier>>>,
    last: Arc<Mutex<HashMap<EndpointId, TransportKind>>>,
}

impl std::fmt::Debug for Links {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Links").field("node", &self.node).finish()
    }
}

impl Links {
    pub fn new(node: Node) -> Self {
        Links {
            node,
            classifier: Arc::new(RwLock::new(None)),
            last: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Replaces the classifier (`None`: the path decides).
    pub fn set_classifier(&self, c: Option<Classifier>) {
        *self.classifier.write().unwrap_or_else(|p| p.into_inner()) = c;
    }

    fn classify(
        &self,
        peer: &EndpointId,
        from_path: Option<TransportKind>,
    ) -> Option<TransportKind> {
        let c = self
            .classifier
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        match c {
            Some(c) => c(peer, from_path),
            None => from_path,
        }
    }

    /// The transport `peer` is on now, else the one it was last on, else local.
    fn settle(&self, peer: &EndpointId, now: Option<TransportKind>) -> TransportKind {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        match now {
            Some(t) => {
                last.insert(*peer, t);
                t
            }
            None => last.get(peer).copied().unwrap_or(TransportKind::Local),
        }
    }

    /// The transport `peer`'s link is on now ([`TransportKind::of_path`]); while it
    /// has no path, the one it was last on.
    pub fn transport_of(&self, peer: &EndpointId) -> TransportKind {
        let now = self
            .node
            .peer(peer)
            .and_then(|st| self.classify(peer, TransportKind::of_path(&st.path)));
        self.settle(peer, now)
    }

    /// The same, from a status the node just reported.
    pub fn transport_of_status(&self, st: &PeerStatus) -> TransportKind {
        let now = self.classify(&st.key, TransportKind::of_path(&st.path));
        self.settle(&st.key, now)
    }

    /// The transport of a connection beside the link (screen, camera, microphone): its
    /// own path first, else the link's.
    pub fn transport_of_conn(&self, peer: &EndpointId, conn: &Connection) -> TransportKind {
        match self.classify(peer, TransportKind::of_conn(conn)) {
            Some(t) => t,
            None => self.transport_of(peer),
        }
    }

    /// Whether `peer` is linked (handshake done) and on transport `kind` now.
    pub fn linked_on(&self, peer: &EndpointId, kind: TransportKind) -> bool {
        self.node.peer(peer).is_some_and(|st| {
            st.state.is_linked()
                && self.classify(peer, TransportKind::of_path(&st.path)) == Some(kind)
        })
    }

    /// The paired computers linked on transport `kind` now.
    pub fn peers_on(&self, kind: TransportKind) -> Vec<EndpointId> {
        self.node
            .peers()
            .into_iter()
            .filter(|st| {
                st.state.is_linked()
                    && self.classify(&st.key, TransportKind::of_path(&st.path)) == Some(kind)
            })
            .map(|st| st.key)
            .collect()
    }
}

/// The interface every transport gives the feature modules: connect, send, receive
/// (incoming streams are handed to the module instance of the transport they came
/// on, by [`crate::ModuleSet`]), and health.
pub trait Transport: Send + Sync {
    /// Which transport this is.
    fn kind(&self) -> TransportKind;

    /// Its health now.
    fn state(&self) -> TransportState;

    /// Whether `peer`'s link is on this transport now (and so whether its incoming
    /// streams go to this transport's module instances).
    fn carries(&self, peer: &EndpointId) -> bool;

    /// The paired computers linked on this transport now.
    fn peers(&self) -> Vec<EndpointId>;

    /// Opens a connection of its own beside the link (screen, camera or microphone,
    /// by its ALPN), only while `peer`'s link is on this transport.
    fn connect<'a>(
        &'a self,
        peer: &'a EndpointId,
        alpn: &'static [u8],
    ) -> BoxFuture<'a, anyhow::Result<Connection>>;

    /// Opens a two-way stream of `kind` on `peer`'s link (its first byte and priority
    /// set, as every feature does), only while the link is on this transport.
    fn open<'a>(
        &'a self,
        peer: &'a EndpointId,
        kind: StreamKind,
    ) -> BoxFuture<'a, anyhow::Result<(SendStream, RecvStream)>>;

    /// Sends a control message on `peer`'s link, only while it is on this transport.
    fn send<'a>(&'a self, peer: &'a EndpointId, msg: Msg) -> BoxFuture<'a, anyhow::Result<()>>;
}

/// What the two transports share: everything but their kind and their state.
#[derive(Debug, Clone)]
pub(crate) struct Side {
    pub links: Links,
    pub kind: TransportKind,
}

impl Side {
    fn not_here(&self, peer: &EndpointId) -> anyhow::Error {
        let name = self
            .links
            .node
            .peer(peer)
            .map(|s| s.name)
            .unwrap_or_else(|| "That computer".into());
        match self.kind {
            TransportKind::Local => {
                anyhow::anyhow!("{name} isn't linked on the home network right now.")
            }
            TransportKind::Internet => {
                anyhow::anyhow!("{name} isn't linked over the internet right now.")
            }
        }
    }

    pub fn carries(&self, peer: &EndpointId) -> bool {
        self.links.linked_on(peer, self.kind)
    }

    pub fn peers(&self) -> Vec<EndpointId> {
        self.links.peers_on(self.kind)
    }

    pub async fn connect(
        &self,
        peer: &EndpointId,
        alpn: &'static [u8],
    ) -> anyhow::Result<Connection> {
        if !self.carries(peer) {
            return Err(self.not_here(peer));
        }
        let node = &self.links.node;
        if alpn == link_proto::SCREEN_ALPN {
            node.dial_screen(peer).await
        } else if alpn == link_proto::CAMERA_ALPN {
            node.dial_camera(peer).await
        } else if alpn == link_proto::AUDIO_ALPN {
            node.dial_audio(peer).await
        } else {
            anyhow::bail!("No feature connection of that kind.")
        }
    }

    pub async fn open(
        &self,
        peer: &EndpointId,
        kind: StreamKind,
    ) -> anyhow::Result<(SendStream, RecvStream)> {
        if !self.carries(peer) {
            return Err(self.not_here(peer));
        }
        let conn = self
            .links
            .node
            .connection(peer)
            .ok_or_else(|| self.not_here(peer))?;
        let (mut send, recv) = conn.open_bi().await?;
        let _ = send.set_priority(kind.priority());
        send.write_all(&[kind as u8]).await?;
        Ok((send, recv))
    }

    pub async fn send(&self, peer: &EndpointId, msg: Msg) -> anyhow::Result<()> {
        if !self.carries(peer) {
            return Err(self.not_here(peer));
        }
        self.links.node.send(peer, msg).await
    }
}
