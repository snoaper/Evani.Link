//! `modules/screen` in the agent: screen sharing, as it is. [`agent`] is the agent's
//! screen-sharing code (moved here from `product`); the backend below hands it the
//! screen stream, the screen connection (its own path checked before anything is
//! read) and link changes.

pub mod agent;

use std::sync::{Arc, Weak};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_modules::{
    FeatureModule,
    modules::screen::{ScreenBackend, ScreenModule},
};
use link_screen::{PathCheck, ScreenShare};

use crate::product::Product;

/// Screen sharing's work in the agent.
pub(crate) struct Screen {
    share: ScreenShare,
    check: PathCheck,
    product: Weak<Product>,
}

impl ScreenBackend for Screen {
    fn stream(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        self.share.handle(peer, send, recv);
    }

    fn conn(&self, peer: EndpointId, conn: Connection) {
        // The node has already closed every key that isn't pinned; the trust gate and
        // the connection's own path are checked before anything is read.
        self.share.handle_fast(peer, conn, Some(self.check.clone()));
    }

    fn peer_changed(&self, status: &PeerStatus) {
        if let Some(p) = self.product.upgrade() {
            p.screen_on_peer(status);
        }
    }

    fn end_peer(&self, peer: EndpointId) {
        if self.share.end_peer(&peer) {
            tracing::info!(
                "Screen sharing to {} ended: the part of Evani.Link serving it stopped.",
                peer.fmt_short()
            );
        }
    }

    fn close(&self) {
        // Watchers see "closing" before the links go.
        self.share.close();
    }
}

/// The screen module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(ScreenModule(Screen {
        share: parts.screen.clone(),
        check: agent::path_check(),
        product: parts.product.clone(),
    }))
}
