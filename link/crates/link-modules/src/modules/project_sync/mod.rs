//! `modules/project-sync`: keeping a project in step across paired PCs. Owns the app
//! channel between two Evani.Apps ([`StreamKind::App`], 0.6.0): ordered app messages
//! and app files, which Evani.App's "Sync with…" and PCs-in-step sync ride on (their
//! hello messages carry the project's commit; that part lives in Evani.App). App files
//! themselves travel through `modules/files`.
//!
//! The work is done by [`ProjectSyncBackend`] (the agent's app channel and store), each
//! incoming app stream served as one of the instance's own tasks, which end with it (a
//! message is stored before it is acknowledged, so the sender sends again what was
//! cut off, and a repeat is answered "duplicate"). Messages this computer sends are its
//! own work, outside every instance.

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_proto::StreamKind;

use crate::{
    instance::Ctx,
    module::{FeatureModule, ModuleId},
    transport::BoxFuture,
};

/// What the project sync module needs from the agent.
pub trait ProjectSyncBackend: Send + Sync + 'static {
    /// Serves one app-channel stream (its first byte already read).
    fn serve(
        &self,
        peer: EndpointId,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>>;

    /// A paired computer's link changed (waiting messages go out when it is back).
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// The agent stops.
    fn close(&self) {}
}

/// Project sync as a module.
pub struct ProjectSyncModule<B: ProjectSyncBackend>(pub B);

impl<B: ProjectSyncBackend> FeatureModule for ProjectSyncModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::ProjectSync
    }

    fn dispose(&self) {
        self.0.close();
    }

    fn on_stream(
        &self,
        ctx: &Ctx,
        peer: EndpointId,
        _kind: StreamKind,
        send: SendStream,
        recv: RecvStream,
    ) {
        ctx.spawn("an app stream", self.0.serve(peer, send, recv));
    }

    fn on_peer(&self, _ctx: &Ctx, status: &PeerStatus) {
        self.0.peer_changed(status);
    }
}
