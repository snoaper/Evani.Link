//! Evani.Link trust: who this computer is and whom it accepts.
//!
//! - [`code`]: pairing codes such as `4-amber-kite` (copied from the spike).
//! - [`trust`]: the spike's file-based device key and paired list (copied from the
//!   spike; used by `evani-link diag` and to import the spike's pairing).
//! - [`keystore`], [`identity`], [`paired`]: the product's device key in the OS key
//!   store and its sealed paired list (BUILD-PLAN M2).
//! - [`pairing`]: SPAKE2 pairing (protocol 1 from the spike; protocol 2 adds the
//!   account proof, Premium claim and the confirmation on both screens).

pub mod code;
pub mod identity;
pub mod keystore;
pub mod paired;
pub mod trust;
