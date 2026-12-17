//! `modules/project-sync` in the agent: the app channel between two Evani.Apps, which
//! Evani.App's "Sync with…" and PCs-in-step project sync ride on. [`app`] (messages,
//! delivery, the local API's side) and [`app_store`] (the journal on disk) are the
//! agent's app-channel code, moved here from `product`. The project's own sync logic
//! (its hello messages carrying the commit, git) lives in Evani.App.

pub mod app;
pub mod app_store;

use std::sync::{Arc, Weak};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_modules::{
    FeatureModule,
    modules::project_sync::{ProjectSyncBackend, ProjectSyncModule},
    transport::BoxFuture,
};

use crate::product::Product;

/// Project sync's work in the agent.
pub(crate) struct ProjectSync {
    product: Weak<Product>,
}

impl ProjectSyncBackend for ProjectSync {
    fn serve(
        &self,
        peer: EndpointId,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        let me = self.product.clone();
        Box::pin(async move {
            app::app_serve(me, peer, send, recv).await;
            Ok(())
        })
    }

    fn peer_changed(&self, status: &PeerStatus) {
        if let Some(p) = self.product.upgrade() {
            p.app_on_peer(status);
        }
    }
}

/// The project sync module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(ProjectSyncModule(ProjectSync {
        product: parts.product.clone(),
    }))
}
