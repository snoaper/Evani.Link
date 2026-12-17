//! `transport/local`: the home network. A paired computer is on it while its link's
//! selected path is direct on this network (or this computer, in tests). It is never
//! switched off: "Same network only" and "Over the internet" both allow it.

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_proto::{Msg, StreamKind};

use super::{BoxFuture, Links, Side, Transport, TransportKind, TransportState};

/// The home-network transport.
#[derive(Debug, Clone)]
pub struct LocalTransport {
    side: Side,
}

impl LocalTransport {
    pub fn new(links: Links) -> Self {
        LocalTransport {
            side: Side {
                links,
                kind: TransportKind::Local,
            },
        }
    }
}

impl Transport for LocalTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Local
    }

    fn state(&self) -> TransportState {
        TransportState::Up {
            linked: self.side.peers().len(),
        }
    }

    fn carries(&self, peer: &EndpointId) -> bool {
        self.side.carries(peer)
    }

    fn peers(&self) -> Vec<EndpointId> {
        self.side.peers()
    }

    fn connect<'a>(
        &'a self,
        peer: &'a EndpointId,
        alpn: &'static [u8],
    ) -> BoxFuture<'a, anyhow::Result<Connection>> {
        Box::pin(self.side.connect(peer, alpn))
    }

    fn open<'a>(
        &'a self,
        peer: &'a EndpointId,
        kind: StreamKind,
    ) -> BoxFuture<'a, anyhow::Result<(SendStream, RecvStream)>> {
        Box::pin(self.side.open(peer, kind))
    }

    fn send<'a>(&'a self, peer: &'a EndpointId, msg: Msg) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(self.side.send(peer, msg))
    }
}
