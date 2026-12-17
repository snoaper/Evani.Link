//! `modules/jobs` in the agent: sharing PC power for jobs. [`agent`] holds the job
//! engines, one per paired computer (moved here from `product`); the module's two
//! instances (home network, internet) hand them the job messages and link changes of
//! the computers on their transport. The engines are shared: a computer whose link
//! moves from one transport to the other keeps its engine and its jobs, and its job
//! messages and link changes keep their order (one lane per computer, shared by both
//! instances).

pub mod agent;

pub(crate) use agent::PeerJobs;

use std::sync::{Arc, Weak};

use iroh::EndpointId;
use link_core::node::PeerStatus;
use link_modules::{
    FeatureModule,
    modules::jobs::{JobsBackend, JobsModule},
};
use link_proto::Msg;

use crate::product::Product;

/// Jobs' work in the agent.
pub(crate) struct Jobs {
    product: Weak<Product>,
}

impl JobsBackend for Jobs {
    fn message(&self, peer: EndpointId, msg: &Msg) {
        if let Some(p) = self.product.upgrade() {
            p.jobs_message(peer, msg);
        }
    }

    fn peer_changed(&self, status: &PeerStatus) {
        if let Some(p) = self.product.upgrade() {
            p.jobs_on_peer(status);
        }
    }
}

/// The jobs module.
pub(crate) fn module(parts: &super::Parts) -> Arc<dyn FeatureModule> {
    Arc::new(JobsModule(Jobs {
        product: parts.product.clone(),
    }))
}
