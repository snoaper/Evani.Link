//! `modules/input`: shared keyboard and mouse. Owns the input stream's control
//! sessions ([`Open::Control`]), the shared arrangement ([`Open::Layout`]) and the
//! full-screen view's capabilities ([`Open::ViewCaps`]). The pointer's own datagrams
//! stay on the control session that owns them.
//!
//! The work is done by [`InputBackend`] (the agent's `link-input` service). Each control
//! session, arrangement swap and capabilities answer runs as one of the instance's own
//! tasks, so it ends with the instance (or with its computer's sessions after a fault
//! there), and a session that ends this way still lets go of every key and button.
//! Sessions where this computer controls another are the service's own work, outside
//! every instance.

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

/// What the input module needs from the agent.
pub trait InputBackend: Send + Sync + 'static {
    /// Serves one input-stream opening this module owns (its first frame already read).
    fn serve(
        &self,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>>;

    /// A paired computer's link changed.
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// The agent stops: let go of every key, end every session.
    fn close(&self) {}
}

/// Shared keyboard and mouse as a module.
pub struct InputModule<B: InputBackend>(pub B);

impl<B: InputBackend> FeatureModule for InputModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::Input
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
