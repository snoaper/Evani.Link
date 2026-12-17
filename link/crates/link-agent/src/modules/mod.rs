//! The agent's feature modules (the layout of `link-modules`): one folder per feature,
//! each holding the agent code that does that feature's work and its backend for the
//! module. [`all`] lists them for the product's [`link_modules::ModuleSet`], which runs
//! each as one fault-contained instance per transport (home network, internet).
//!
//! Shared by every module and kept in `product`: the link, pairing and trust, the
//! settings, "Allow peripherals" (one switch that lends keyboard and mouse, screen,
//! camera and microphone together), the local API and the event loop.

use std::sync::{Arc, Weak};

use link_core::node::Node;
use link_modules::FeatureModule;
use link_transfer::TransferHub;

use crate::product::Product;

pub mod camera_mic;
pub mod clipboard;
pub mod files;
pub mod input;
pub mod jobs;
pub mod project_sync;
pub mod screen;

/// What the modules are built from: the product (held weakly) and the parts made
/// before it.
pub(crate) struct Parts {
    pub product: Weak<Product>,
    pub node: Node,
    pub hub: TransferHub,
    pub screen: link_screen::ScreenShare,
    pub camera: link_screen::ScreenShare,
    pub mic: link_audio::MicShare,
}

/// Every module the agent runs.
pub(crate) fn all(parts: &Parts) -> Vec<Arc<dyn FeatureModule>> {
    vec![
        files::module(parts),
        screen::module(parts),
        camera_mic::module(parts),
        project_sync::module(parts),
        input::module(parts),
        clipboard::module(parts),
        jobs::module(parts),
    ]
}
