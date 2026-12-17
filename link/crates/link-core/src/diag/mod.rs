//! The spike's connection test (protocol 1), kept working as `evani-link diag ...`
//! (BUILD-PLAN M1: "the spike's direct commands live on as `evani-link diag ...`").
//!
//! The spike's modules were copied here unchanged except for their import paths
//! (`crate::x` became `crate::diag::x`). This module recreates the spike's crate root,
//! so the copies, their tests and `spike/connection-test` stay byte-compatible on
//! the wire: same ALPNs, same messages, same app version. The spike itself stays
//! untouched in `spike/connection-test` as the reference.
//!
//! Transport: Iroh (n0-computer), https://github.com/n0-computer/iroh,
//! MIT OR Apache-2.0. Iroh is used as a library; no Iroh code is copied.

pub mod entitlement;
pub mod link;
pub mod pairing;
pub mod testdata;

pub use crate::{firewall, intro, path, ticket};
pub use link_proto::close_code;
pub use link_proto::v1::{ALPN, PROTOCOL_VERSION};
pub use link_proto::wire;
pub use link_trust::{code, trust};

/// The spike's app version (`spike-final`, 0.2.0). Frozen here, not the workspace
/// version, so `diag` keeps passing the spike's same-version check whatever version
/// the product has (BUILD-PLAN M1 check 4).
pub const APP_VERSION: &str = "0.2.0";
