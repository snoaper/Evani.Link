//! `modules/files`: file sharing. Owns the transfer streams (the manifest and its
//! answers, [`StreamKind::TransferControl`]; the chunks, [`StreamKind::TransferChunks`])
//! that carry job files and app files, and the files of a drag across the shared edge
//! ([`Open::DragList`], [`Open::DragFile`] on the input stream). What may be taken stays
//! the transfer hub's and the input service's decision.
//!
//! The work is done by [`FilesBackend`] (the agent's transfer hub and `link-input`). A
//! drag's files are served on the instance's own tasks; transfers run on the hub's, and
//! are paused by [`FilesBackend::end_peer`] when an instance stops or fails. Transfers
//! this computer sends are its own work, outside every instance.

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_input::proto::Open;
use link_proto::StreamKind;

use crate::{
    instance::Ctx,
    module::{FeatureModule, ModuleId},
    transport::BoxFuture,
};

/// What the files module needs from the agent.
pub trait FilesBackend: Send + Sync + 'static {
    /// A transfer's two-way control stream arrived.
    fn transfer_control(&self, peer: EndpointId, send: SendStream, recv: RecvStream);

    /// A one-way stream of a transfer's chunks arrived.
    fn transfer_chunks(&self, peer: EndpointId, recv: RecvStream);

    /// A drag's file list or one of its files is asked for (the opening already read).
    fn serve_drag(
        &self,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>>;

    /// A paired computer's link changed.
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// `peer`'s transfers into this computer stop now at a chunk boundary and keep what
    /// arrived, so each carries on later: this instance stopped or failed, or a task
    /// serving `peer` faulted. (Its drags' files are served by the instance's own tasks,
    /// which end with it.)
    fn end_peer(&self, _peer: EndpointId) {}

    /// The agent stops.
    fn close(&self) {}
}

/// File sharing as a module.
pub struct FilesModule<B: FilesBackend>(pub B);

impl<B: FilesBackend> FeatureModule for FilesModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::Files
    }

    fn dispose(&self) {
        self.0.close();
    }

    fn on_stream(
        &self,
        _ctx: &Ctx,
        peer: EndpointId,
        kind: StreamKind,
        send: SendStream,
        mut recv: RecvStream,
    ) {
        if kind == StreamKind::TransferControl {
            self.0.transfer_control(peer, send, recv);
        } else {
            let _ = recv.stop(iroh::endpoint::VarInt::from_u32(
                link_proto::close_code::PROTOCOL_VIOLATION,
            ));
        }
    }

    fn on_uni(&self, _ctx: &Ctx, peer: EndpointId, kind: StreamKind, mut recv: RecvStream) {
        if kind == StreamKind::TransferChunks {
            self.0.transfer_chunks(peer, recv);
        } else {
            let _ = recv.stop(iroh::endpoint::VarInt::from_u32(
                link_proto::close_code::PROTOCOL_VIOLATION,
            ));
        }
    }

    fn on_input(
        &self,
        _ctx: &Ctx,
        peer: EndpointId,
        open: Open,
        send: SendStream,
        recv: RecvStream,
    ) -> Option<BoxFuture<'static, anyhow::Result<()>>> {
        Some(self.0.serve_drag(peer, open, send, recv))
    }

    fn on_peer(&self, _ctx: &Ctx, status: &PeerStatus) {
        self.0.peer_changed(status);
    }

    fn stop_peer(&self, _ctx: &Ctx, peer: EndpointId) {
        self.0.end_peer(peer);
    }
}
