//! `modules/jobs`: sharing PC power for jobs. Owns the control messages of jobs:
//! reports (capabilities, resources, open to jobs), new jobs, their replies, and the
//! messages of running jobs ([`link_proto::MsgClass`] `Report`, `NewJob`, `JobReply`,
//! `RunningJob`). The node still checks each against the link's state first, as before;
//! the files a job needs travel through `modules/files`.
//!
//! The work is done by [`JobsBackend`] (the agent's job engine per paired computer). The
//! engines and their running jobs are shared by both instances and are not ended when
//! one stops or fails: it only stops taking job messages from the computers on its
//! transport until it runs again (and then hears their links as they are).

use iroh::EndpointId;
use link_core::node::PeerStatus;
use link_proto::Msg;

use crate::{
    instance::Ctx,
    module::{FeatureModule, ModuleId},
};

/// What the jobs module needs from the agent.
pub trait JobsBackend: Send + Sync + 'static {
    /// A job message (or report) from `peer`.
    fn message(&self, peer: EndpointId, msg: &Msg);

    /// A paired computer's link changed (its job engine hears up and down).
    fn peer_changed(&self, _status: &PeerStatus) {}

    /// The agent stops.
    fn close(&self) {}
}

/// Jobs as a module.
pub struct JobsModule<B: JobsBackend>(pub B);

impl<B: JobsBackend> FeatureModule for JobsModule<B> {
    fn id(&self) -> ModuleId {
        ModuleId::Jobs
    }

    fn dispose(&self) {
        self.0.close();
    }

    fn on_message(&self, _ctx: &Ctx, peer: EndpointId, msg: &Msg) {
        self.0.message(peer, msg);
    }

    fn on_peer(&self, _ctx: &Ctx, status: &PeerStatus) {
        self.0.peer_changed(status);
    }
}
