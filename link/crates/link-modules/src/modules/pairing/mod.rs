//! `modules/pairing`: pairing and trust, the shared core every module stands on. It is
//! not a feature module and is not run per transport: there is one device key, one
//! paired list and one key store per computer, and they are unchanged by the module
//! layout (`link-trust` for the key, the key store and the sealed paired list;
//! `link-core::pairing` for the SPAKE2 pairing on its own connection,
//! [`link_proto::PAIR_ALPN`]; the node refuses every key that isn't pinned before any
//! module sees it).
//!
//! This folder only names that core in the layout; nothing here changes how it works.

/// The pairing connection's ALPN, owned by the shared core.
pub const PAIRING_ALPN: &[u8] = link_proto::PAIR_ALPN;
