//! Evani.Link shared keyboard and mouse, and "Paste from".
//!
//! One mouse and keyboard work across paired computers: push the pointer through
//! the shared edge and it carries on on the other computer, with the keyboard; push
//! it back and it returns. What was copied on one computer can be pasted on the
//! other. Everything travels on the existing paired Evani.Link connection (Iroh
//! QUIC); there is no other network service.
//!
//! | Module | What it does |
//! |---|---|
//! | [`keys`] | keys as USB HID codes; Windows scan codes and Mac key codes; Ctrl/Command swap |
//! | [`arrange`] | one shared arrangement per pair: stamped saves, newest wins, mirrored |
//! | [`altgr`] | AltGr: the made-up Ctrl Windows adds stays home; the receiving PC makes its own |
//! | [`hotkey`] | the release hotkey (Ctrl+Alt+Esc by default); the switch hotkeys' filter and mask key; Ctrl+Alt+Delete is never sent |
//! | [`layout`] | monitors, the shared edge, push-through and cooldown, DPI-aware mapping |
//! | [`motion`] | pointer pacing (one datagram per 8 ms at most), the stuck-key guard |
//! | [`proto`] | the input stream's messages and the pointer datagrams |
//! | [`clip`] | copy offers (metadata only), anti-echo, limits, saving into a folder |
//! | [`drag`] | dragging files across the edge (virtual files read on demand); the move/size gate for Snap |
//! | [`platform`] | capture, injection and clipboard behind traits (real and synthetic) |
//! | [`service`] | the input service the agent runs |
//!
//! Our own work, built fresh on Microsoft's documented Windows APIs and Apple's
//! documentation, from Evani.Link's own notes. Ideas (not code) came from Microsoft's
//! Mouse Without Borders (MIT); see `link/CREDITS.md`. No upstream code from
//! Deskflow, Input Leap, Barrier, Synergy or lan-mouse was read or used; the file drag
//! follows ideas from the owner's own Deskflow-fork commits (see
//! `platform/windows_drag.rs`).

pub mod altgr;
pub mod arrange;
pub mod clip;
pub mod counters;
pub mod drag;
pub mod hotkey;
pub mod keys;
pub mod layout;
pub mod motion;
pub mod platform;
pub mod proto;
pub mod service;
pub mod website;

pub use arrange::{LayoutSync, Merge, PairLayout, Stamp};
pub use hotkey::{DEFAULT_HOTKEY, Hotkey, KeyVerdict, Mods, ShortcutModel, SwitchFilter};
pub use keys::{Key, Os};
pub use layout::{EdgeRules, Monitor, Rect, Screens, Side};
pub use platform::{
    Blocked, Captured, ClipContent, ClipRead, ClipboardStore, Desk, FilePromise, InputSink,
    InputSource, System,
};
pub use proto::{ClipKind, ClipOffer, Refuse};
pub use service::{
    BoxFut, FetchError, FetchTo, Fetched, Host, InputConfig, InputService, Mode, PeerState, Status,
    Use, View, ViewBy,
};
