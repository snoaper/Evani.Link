//! `modules/input` in the agent: shared keyboard and mouse. [`agent`] is the agent's
//! keyboard-and-mouse and "Paste from" code (settings, the trust check, the local API's
//! side), moved here from `product`. One `link-input` service does the work for three
//! modules (keyboard and mouse, the clipboard, a drag's files), each serving the input
//! streams it owns; this module also tells the service about link changes (once per
//! change, as before) and closes it when the agent stops.

pub mod agent;

use std::sync::{Arc, Weak};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_input::proto::Open;
use link_modules::{
    FeatureModule,
    modules::input::{InputBackend, InputModule},
    transport::BoxFuture,
};

use crate::product::Product;

/// Keyboard and mouse's work in the agent.
pub(crate) struct Input {
    product: Weak<Product>,
}

impl InputBackend for Input {
    fn serve(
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

    fn peer_changed(&self, status: &PeerStatus) {
        if let Some(p) = self.product.upgrade() {
            p.input_on_peer(status);
        }
    }

    /// Every injected key is let go, every read of promised or dragged files ends.
    fn close(&self) {
        if let Some(p) = self.product.upgrade() {
            p.input.close();
        }
    }
}

/// The keyboard-and-mouse module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(InputModule(Input {
        product: parts.product.clone(),
    }))
}
