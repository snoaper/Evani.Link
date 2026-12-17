//! `transport/internet`: the existing over-the-internet path (direct across the
//! internet, or through the owner's relay; no new path). A paired computer is on it
//! while its link's selected path is one of those. It is off while "Same network only"
//! is chosen: the node then refuses every such path itself, as it always did.

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_proto::{Msg, StreamKind};

use super::{BoxFuture, Links, Side, Transport, TransportKind, TransportState};

/// The over-the-internet transport.
#[derive(Debug, Clone)]
pub struct InternetTransport {
    side: Side,
}

impl InternetTransport {
    pub fn new(links: Links) -> Self {
        InternetTransport {
            side: Side {
                links,
                kind: TransportKind::Internet,
            },
        }
    }

    fn switched_off(&self) -> bool {
        self.side.links.node().link_scope().is_local()
    }
}

impl Transport for InternetTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Internet
    }

    fn state(&self) -> TransportState {
        if self.switched_off() {
            TransportState::Off
        } else {
            TransportState::Up {
                linked: self.side.peers().len(),
            }
        }
    }

    fn carries(&self, peer: &EndpointId) -> bool {
        !self.switched_off() && self.side.carries(peer)
    }

    fn peers(&self) -> Vec<EndpointId> {
        if self.switched_off() {
            return Vec::new();
        }
        self.side.peers()
    }

    fn connect<'a>(
        &'a self,
        peer: &'a EndpointId,
        alpn: &'static [u8],
    ) -> BoxFuture<'a, anyhow::Result<Connection>> {
        Box::pin(async move {
            if self.switched_off() {
                anyhow::bail!("Same network only is on, so nothing goes over the internet.");
            }
            self.side.connect(peer, alpn).await
        })
    }

    fn open<'a>(
        &'a self,
        peer: &'a EndpointId,
        kind: StreamKind,
    ) -> BoxFuture<'a, anyhow::Result<(SendStream, RecvStream)>> {
        Box::pin(async move {
            if self.switched_off() {
                anyhow::bail!("Same network only is on, so nothing goes over the internet.");
            }
            self.side.open(peer, kind).await
        })
    }

    fn send<'a>(&'a self, peer: &'a EndpointId, msg: Msg) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if self.switched_off() {
                anyhow::bail!("Same network only is on, so nothing goes over the internet.");
            }
            self.side.send(peer, msg).await
        })
    }
}
