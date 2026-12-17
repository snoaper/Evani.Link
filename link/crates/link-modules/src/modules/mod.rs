//! The feature modules, one folder each. Every module is written once, with a typed
//! interface to the agent code that does its work (its `...Backend` trait), and runs
//! as one instance per transport in a [`crate::ModuleSet`].
//!
//! | Folder | Module | Owns on the link |
//! |---|---|---|
//! | [`input`] | shared keyboard and mouse | input stream: control, arrangement, view capabilities |
//! | [`files`] | file sharing | transfer streams; a drag's files |
//! | [`screen`] | screen sharing | screen stream; screen connection |
//! | [`camera_mic`] | camera and microphone sharing | camera and audio streams and connections |
//! | [`clipboard`] | shared clipboard | input stream: copies announced, taken, copied files |
//! | [`jobs`] | sharing PC power for jobs | job and report messages |
//! | [`project_sync`] | project sync between Evani.Apps | app channel stream |
//! | [`pairing`] | pairing and trust (shared core, not run per transport) | pairing connection |
//!
//! [`crate::module`] holds the one ownership table the contract test checks.

pub mod camera_mic;
pub mod clipboard;
pub mod files;
pub mod input;
pub mod jobs;
pub mod pairing;
pub mod project_sync;
pub mod screen;
