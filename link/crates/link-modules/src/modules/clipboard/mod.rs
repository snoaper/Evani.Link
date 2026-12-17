//! `modules/clipboard`: the shared clipboard. Owns the input stream's copy openings:
//! a copy announced ([`Open::Offer`], [`Open::Note`]), taken ([`Open::Fetch`]), and
//! copied files read on demand ([`Open::ClipList`], [`Open::ClipFile`]). What may be
//! read (a copy marked private never is) stays the `link-input` service's decision.
//!
//! The work is done by [`ClipboardBackend`] (the agent's `link-input` service), each
//! opening served as one of the instance's own tasks, which end with it.

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_input::proto::Open;

use crate::{
    instance::Ctx,
    module::{FeatureModule, ModuleId},
    transport::BoxFuture,
};

/// What the clipboard module needs from the agent.
pub trait ClipboardBackend: Send + Sync + 'static {
    /// Serves one copy opening (its first frame already read).
    fn serve(
        &self,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>>;

    /// A paired computer's link changed.
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// The agent stops.
    fn close(&self) {}
}

/// The shared clipboard as a module.
pub struct ClipboardModule<B: ClipboardBackend>(pub B);

impl<B: ClipboardBackend> FeatureModule for ClipboardModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::Clipboard
    }

    fn dispose(&self) {
        self.0.close();
    }

    fn on_input(
        &self,
        _ctx: &Ctx,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> Option<BoxFuture<'static, anyhow::Result<()>>> {
        Some(self.0.serve(peer, open, send, recv))
    }

    fn on_peer(&self, _ctx: &Ctx, status: &PeerStatus) {
        self.0.peer_changed(status);
    }
}
