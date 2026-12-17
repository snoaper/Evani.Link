//! `modules/files` in the agent: file sharing. Transfers (job files and app files) go
//! to the transfer hub, each gated by the link to that computer as before; the files of
//! a drag across the shared edge are served by the input service, which keeps its own
//! checks (only to the computer they were dragged onto, only while it is allowed).

use std::sync::{Arc, Weak};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::Node;
use link_input::proto::Open;
use link_modules::{
    FeatureModule,
    modules::files::{FilesBackend, FilesModule},
    transport::BoxFuture,
};
use link_transfer::TransferHub;

use crate::product::{Product, peerlink};

/// File sharing's work in the agent.
pub(crate) struct Files {
    hub: TransferHub,
    node: Node,
    product: Weak<Product>,
}

impl FilesBackend for Files {
    fn transfer_control(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        let name = self.node.peer(&peer).map(|s| s.name).unwrap_or_default();
        let p = link_transfer::Peer::new(peer, name.clone()).with_gate(peerlink::gate(
            self.node.clone(),
            peer,
            name,
        ));
        self.hub.incoming_control(p, send, recv);
    }

    fn transfer_chunks(&self, peer: EndpointId, recv: RecvStream) {
        self.hub.incoming_chunks(peer, recv);
    }

    /// Its transfers into this computer pause at a chunk boundary, as at sleep or quit,
    /// and carry on when the sender sends them again.
    fn end_peer(&self, peer: EndpointId) {
        let n = self.hub.interrupt_from(&peer);
        if n > 0 {
            tracing::info!(
                "{n} transfer(s) from {} paused: the part of Evani.Link taking them stopped.",
                peer.fmt_short()
            );
        }
    }

    fn serve_drag(
        &self,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        match self.product.upgrade() {
            Some(p) => Box::pin(p.input.serve_open(peer, open, send, recv)),
            None => Box::pin(async { Ok(()) }),
        }
    }
}

/// The files module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(FilesModule(Files {
        hub: parts.hub.clone(),
        node: parts.node.clone(),
        product: parts.product.clone(),
    }))
}
