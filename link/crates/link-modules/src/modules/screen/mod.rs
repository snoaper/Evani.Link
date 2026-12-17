//! `modules/screen`: screen sharing, as it is: the screen stream on the link (is it
//! shared, watch it, it was switched on or off: [`StreamKind::Screen`]) and the
//! screen's pictures on their own connection ([`link_proto::SCREEN_ALPN`]), which also
//! carry the key pictures the full-screen view and Evani.App take from it.
//!
//! The work is done by [`ScreenBackend`] (the agent's `link-screen` share), on tasks of
//! its own: when an instance stops or fails, the watches of the computers it served end
//! ([`ScreenBackend::end_peer`]).

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_proto::StreamKind;

use crate::{
    instance::Ctx,
    module::{FeatureModule, ModuleId},
};

/// What the screen module needs from the agent.
pub trait ScreenBackend: Send + Sync + 'static {
    /// A screen stream arrived on the link (its first byte already read).
    fn stream(&self, peer: EndpointId, send: SendStream, recv: RecvStream);

    /// A screen connection arrived beside the link.
    fn conn(&self, peer: EndpointId, conn: Connection);

    /// A paired computer's link changed.
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// `peer`'s watches of this screen end now (on its own connection and on the link's
    /// stream): this instance stopped or failed, or a task serving `peer` faulted.
    fn end_peer(&self, _peer: EndpointId) {}

    /// The agent stops: watchers see "closing".
    fn close(&self) {}
}

/// Screen sharing as a module.
pub struct ScreenModule<B: ScreenBackend>(pub B);

impl<B: ScreenBackend> FeatureModule for ScreenModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::Screen
    }

    fn dispose(&self) {
        self.0.close();
    }

    fn on_stream(
        &self,
        _ctx: &Ctx,
        peer: EndpointId,
        _kind: StreamKind,
        send: SendStream,
        recv: RecvStream,
    ) {
        self.0.stream(peer, send, recv);
    }

    fn on_conn(&self, _ctx: &Ctx, peer: EndpointId, _alpn: &[u8], conn: Connection) {
        self.0.conn(peer, conn);
    }

    fn on_peer(&self, _ctx: &Ctx, status: &PeerStatus) {
        self.0.peer_changed(status);
    }

    fn stop_peer(&self, _ctx: &Ctx, peer: EndpointId) {
        self.0.end_peer(peer);
    }
}
