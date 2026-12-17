//! `modules/clipboard` in the agent: the shared clipboard. Its input streams (a copy
//! announced or taken, copied files read while they are pasted) are served by the one
//! `link-input` service, which keeps every check it had (a copy marked private is never
//! read; only to allowed, paired computers). The settings and "Paste from" live with
//! keyboard and mouse ([`crate::modules::input::agent`]); the service hears link changes
//! through the keyboard-and-mouse module.

use std::sync::{Arc, Weak};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_input::proto::Open;
use link_modules::{
    FeatureModule,
    modules::clipboard::{ClipboardBackend, ClipboardModule},
    transport::BoxFuture,
};

use crate::product::Product;

/// The shared clipboard's work in the agent.
pub(crate) struct Clipboard {
    product: Weak<Product>,
}

impl ClipboardBackend for Clipboard {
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
}

/// The clipboard module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(ClipboardModule(Clipboard {
        product: parts.product.clone(),
    }))
}
