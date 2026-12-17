//! Evani.Link core: the link between paired computers.
//!
//! Copied from the spike (BUILD-PLAN M1), shared by `diag` and the product:
//! - [`path`]: which network path a connection uses, the "Direct only" gate and the
//!   relay watch.
//! - [`intro`]: the introductions setting (off, n0 for test builds, own relay).
//! - [`firewall`]: reads whether the Windows firewall lets Evani.Link in.
//! - [`ticket`]: the copyable ticket that dials a computer by key.
//! - [`diag`]: the spike's one-shot connection test, protocol 1.
//!
//! Product (BUILD-PLAN M2):
//! - [`handshake`]: the link state machine of SPEC 3.1 (pure logic).
//! - [`node`]: one long-lived link per paired computer, keep-alive, reconnect.
//! - [`discovery`]: finding paired computers on the local network (mDNS).
//! - [`pairing`]: pairing with a code (protocol 2), confirmed on both screens.
//! - [`premium`]: the account and Premium checks backed by `link-entitlement`.
//! - [`remembered`]: last direct addresses per peer.
//! - [`connlog`]: the local connection log and its summary.
//! - [`scope`]: "Same network only" or "Over the internet" (0.6.1).
//!
//! Transport: Iroh (n0-computer), https://github.com/n0-computer/iroh,
//! MIT OR Apache-2.0.

pub mod adapters;
pub mod connlog;
pub mod diag;
pub mod discovery;
pub mod firewall;
pub mod firewall_rules;
pub mod handshake;
pub mod intro;
pub mod liveness;
pub mod node;
pub mod pairing;
pub mod path;
pub mod premium;
pub mod refusal;
pub mod remembered;
pub mod retry;
pub mod scope;
pub mod ticket;
