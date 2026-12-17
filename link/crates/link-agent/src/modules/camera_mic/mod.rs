//! `modules/camera-mic` in the agent: camera and microphone sharing. [`camera`] and
//! [`mic`] are the agent's camera and microphone code (moved here from `product`); the
//! backend below hands them their streams, their connections (home network only: the
//! node refuses them off the home network first, and each share checks the path
//! again) and link changes.

pub mod camera;
pub mod mic;
pub(crate) mod routing;

use std::sync::{Arc, Weak};

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_audio::MicShare;
use link_core::node::PeerStatus;
use link_modules::{
    FeatureModule,
    modules::camera_mic::{CameraMicBackend, CameraMicModule},
};
use link_screen::{PathCheck, ScreenShare};

use crate::product::Product;

/// Camera and microphone sharing's work in the agent.
pub(crate) struct CameraMic {
    camera: ScreenShare,
    camera_check: PathCheck,
    mic: MicShare,
    mic_check: PathCheck,
    product: Weak<Product>,
}

impl CameraMicBackend for CameraMic {
    fn camera_stream(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        // Only "is your camera on?" and "mine is on/off": a camera's pictures never
        // travel on the link itself.
        self.camera.handle(peer, send, recv);
    }

    fn camera_conn(&self, peer: EndpointId, conn: Connection) {
        // The gate is asked again every second while pictures go.
        self.camera
            .handle_fast(peer, conn, Some(self.camera_check.clone()));
    }

    fn mic_stream(&self, peer: EndpointId, send: SendStream, recv: RecvStream) {
        // Only "do you lend me your microphone?" and "mine is lent / not lent": the
        // sound never travels on the link itself.
        self.mic.handle(peer, send, recv);
    }

    fn mic_conn(&self, peer: EndpointId, conn: Connection) {
        self.mic
            .handle_conn(peer, conn, Some(self.mic_check.clone()));
    }

    fn peer_changed(&self, status: &PeerStatus) {
        if let Some(p) = self.product.upgrade() {
            p.camera_on_peer(status);
            p.mic_on_peer(status);
        }
    }

    /// As when that computer's link goes away: its pictures and its listening end now.
    fn end_peer(&self, peer: EndpointId) {
        let camera = self.camera.end_watch(&peer);
        let mic = self.mic.end_listen(&peer);
        if camera || mic {
            tracing::info!(
                "Camera and microphone sharing to {} ended: the part of Evani.Link serving it \
                 stopped.",
                peer.fmt_short()
            );
        }
    }

    fn close(&self) {
        if let Some(p) = self.product.upgrade() {
            p.camera_close();
            p.mic_close();
        }
    }
}

/// The camera and microphone module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(CameraMicModule(CameraMic {
        camera: parts.camera.clone(),
        camera_check: camera::path_check(),
        mic: parts.mic.clone(),
        mic_check: mic::path_check(),
        product: parts.product.clone(),
    }))
}
