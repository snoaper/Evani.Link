//! `modules/camera-mic`: camera and microphone sharing. Owns the camera's and the
//! microphone's streams on the link (is it lent, it was switched on or off:
//! [`StreamKind::Camera`], [`StreamKind::Audio`]) and their own connections
//! ([`link_proto::CAMERA_ALPN`], [`link_proto::AUDIO_ALPN`]). Both stay home network
//! only: the node refuses their connections off the home network before this module
//! sees them, on either transport, as before.
//!
//! The work is done by [`CameraMicBackend`] (the agent's camera and microphone shares),
//! on tasks of their own: when an instance stops or fails, the pictures and sound of the
//! computers it served end ([`CameraMicBackend::end_peer`]).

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

/// What the camera and microphone module needs from the agent.
pub trait CameraMicBackend: Send + Sync + 'static {
    /// A camera stream arrived on the link.
    fn camera_stream(&self, peer: EndpointId, send: SendStream, recv: RecvStream);

    /// A camera connection arrived beside the link.
    fn camera_conn(&self, peer: EndpointId, conn: Connection);

    /// A microphone stream arrived on the link.
    fn mic_stream(&self, peer: EndpointId, send: SendStream, recv: RecvStream);

    /// A microphone connection arrived beside the link.
    fn mic_conn(&self, peer: EndpointId, conn: Connection);

    /// A paired computer's link changed.
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// `peer`'s use of this camera and this microphone ends now, as when its link goes
    /// away: this instance stopped or failed, or a task serving `peer` faulted.
    fn end_peer(&self, _peer: EndpointId) {}

    /// The agent stops.
    fn close(&self) {}
}

/// Camera and microphone sharing as a module.
pub struct CameraMicModule<B: CameraMicBackend>(pub B);

impl<B: CameraMicBackend> FeatureModule for CameraMicModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::CameraMic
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
        match kind {
            StreamKind::Camera => self.0.camera_stream(peer, send, recv),
            StreamKind::Audio => self.0.mic_stream(peer, send, recv),
            _ => {
                let _ = recv.stop(iroh::endpoint::VarInt::from_u32(
                    link_proto::close_code::PROTOCOL_VIOLATION,
                ));
            }
        }
    }

    fn on_conn(&self, _ctx: &Ctx, peer: EndpointId, alpn: &[u8], conn: Connection) {
        if alpn == link_proto::AUDIO_ALPN {
            self.0.mic_conn(peer, conn);
        } else {
            self.0.camera_conn(peer, conn);
        }
    }

    fn on_peer(&self, _ctx: &Ctx, status: &PeerStatus) {
        self.0.peer_changed(status);
    }

    fn stop_peer(&self, _ctx: &Ctx, peer: EndpointId) {
        self.0.end_peer(peer);
    }
}
