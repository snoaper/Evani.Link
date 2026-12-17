//! Evani.Link's module layout (owner, 20 Nov 2026: "break it down into modules ...
//! local and over the internet ... and then for everything else it is doubled over
//! local and internet").
//!
//! ```text
//! transport/            the link layer: one interface, two transports
//!   local               the home network
//!   internet            over the internet (direct, or the owner's relay)
//! modules/              one folder per feature, each written once
//!   input  files  screen  camera_mic  clipboard  jobs  project_sync
//!   pairing             the shared trust core (not per transport, unchanged)
//! ```
//!
//! A [`ModuleSet`] runs every module as one [`Instance`] per transport. Each instance
//! has its own on/off switch, its own health and its own fault wall ([`instance`] says
//! exactly what the wall does):
//!
//! - everything for one module from one paired computer (link changes, messages,
//!   streams, connections) waits on one lane shared by the module's two instances and is
//!   handed over in the order it came, on a thread of the lane's own, each piece to the
//!   instance of the transport it came on: one computer's work keeps its order when its
//!   path moves between the home network and the internet, and a module that is slow or
//!   stuck holds up only its own work from that computer (with at most
//!   [`STREAM_BUDGET`] of its streams waiting);
//! - a panic in a call into it stops that instance only: its sessions on that
//!   transport end, it says so in the log and starts again after a pause (which grows
//!   with faults in a row and resets after a healthy while);
//! - a panic in one of its tasks ends only the sessions of the paired computer that
//!   task served.
//!
//! The other modules, and the same module on the other transport, keep running.
//!
//! Why (the 5 Whys of 20 Nov 2026): every feature ran inside one shared object, one
//! event loop and one stream router per paired computer, with no wall between them, so
//! a fault or a slow call in one reached all the others (camera and microphone holding
//! up the first link), and each new feature was wired into the same central files. The
//! router and the event fan-out now live here, and each call into a feature crosses its
//! instance's lane and wall.
//!
//! Nothing on the wire changes: the same endpoint, connections, stream kinds, ALPNs
//! and messages as Evani.Link 0.6.5. Outgoing work (this computer opening streams,
//! connections and transfers) still goes straight through the node; the [`Transport`]
//! interface describes it but nothing in the agent calls it yet.

pub mod instance;
mod lane;
pub mod module;
pub mod modules;
pub mod set;
pub mod transport;

pub use instance::{Ctx, Health, Instance, InstanceReport};
pub use lane::{MAX_QUEUED, STREAM_BUDGET};
pub use module::{FeatureModule, InputOpenKind, ModuleId, Owner};
pub use set::{Heard, ModuleSet, RestartPlan};
pub use transport::{
    InternetTransport, Links, LocalTransport, Transport, TransportKind, TransportState,
};
