//! The module contract: which features there are ([`ModuleId`]), what each one owns
//! on the link ([`owner_of_stream`], [`owner_of_conn`], [`owner_of_input`],
//! [`owner_of_class`]), and the interface every module fills in ([`FeatureModule`]).
//!
//! Ownership is one table, here. A stream kind, a feature connection (ALPN), an
//! opening of the input stream and a control-message class each have exactly one owner:
//! a module, or the shared core (the link itself, pairing and trust). The contract
//! test checks the table against every value `link-proto` and `link-input` define, so
//! a new message can't be added without saying whose it is.

use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_input::proto::Open;
use link_proto::{Msg, MsgClass, StreamKind};

use crate::{instance::Ctx, transport::BoxFuture};

/// Evani.Link's features, each a module (owner, 20 Nov 2026).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModuleId {
    /// Shared keyboard and mouse: control sessions, the arrangement, the full-screen
    /// view's capabilities.
    Input,
    /// File sharing: transfers (job files, app files) and the files of a drag across
    /// the shared edge.
    Files,
    /// Screen sharing (live screen and the pictures taken from it).
    Screen,
    /// Camera and microphone sharing.
    CameraMic,
    /// The shared clipboard: copies announced and taken, copied files read on demand.
    Clipboard,
    /// Sharing PC power for jobs: reports, offers, replies and running jobs.
    Jobs,
    /// Project sync: app messages and files between two Evani.Apps (the PCs-in-step
    /// sync rides on them).
    ProjectSync,
}

impl ModuleId {
    /// Every module.
    pub const ALL: [ModuleId; 7] = [
        ModuleId::Input,
        ModuleId::Files,
        ModuleId::Screen,
        ModuleId::CameraMic,
        ModuleId::Clipboard,
        ModuleId::Jobs,
        ModuleId::ProjectSync,
    ];

    /// The module's folder and log name.
    pub fn tag(self) -> &'static str {
        match self {
            ModuleId::Input => "input",
            ModuleId::Files => "files",
            ModuleId::Screen => "screen",
            ModuleId::CameraMic => "camera-mic",
            ModuleId::Clipboard => "clipboard",
            ModuleId::Jobs => "jobs",
            ModuleId::ProjectSync => "project-sync",
        }
    }

    /// Plain words for log lines.
    pub fn words(self) -> &'static str {
        match self {
            ModuleId::Input => "keyboard and mouse sharing",
            ModuleId::Files => "file sharing",
            ModuleId::Screen => "screen sharing",
            ModuleId::CameraMic => "camera and microphone sharing",
            ModuleId::Clipboard => "the shared clipboard",
            ModuleId::Jobs => "jobs",
            ModuleId::ProjectSync => "project sync",
        }
    }
}

impl std::fmt::Display for ModuleId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.tag())
    }
}

/// Who owns something on the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    /// A feature module.
    Module(ModuleId),
    /// The shared core (the link's own control stream, pairing and trust), or a stream
    /// kind nothing uses yet, which is refused as it always was.
    Core,
}

/// The openings of an input stream (its first frame, [`Open`]), without their data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InputOpenKind {
    Control,
    Offer,
    Fetch,
    DragList,
    DragFile,
    Layout,
    ViewCaps,
    Note,
    ClipList,
    ClipFile,
}

impl InputOpenKind {
    /// Every opening.
    pub const ALL: [InputOpenKind; 10] = [
        InputOpenKind::Control,
        InputOpenKind::Offer,
        InputOpenKind::Fetch,
        InputOpenKind::DragList,
        InputOpenKind::DragFile,
        InputOpenKind::Layout,
        InputOpenKind::ViewCaps,
        InputOpenKind::Note,
        InputOpenKind::ClipList,
        InputOpenKind::ClipFile,
    ];

    /// Which opening `open` is. A new [`Open`] variant fails to compile here until it
    /// is given a kind, and then an owner.
    pub fn of(open: &Open) -> InputOpenKind {
        match open {
            Open::Control(_) | Open::Assist | Open::Pointer => InputOpenKind::Control,
            Open::Offer(_) => InputOpenKind::Offer,
            Open::Fetch { .. } => InputOpenKind::Fetch,
            Open::DragList { .. } => InputOpenKind::DragList,
            Open::DragFile { .. } => InputOpenKind::DragFile,
            Open::Layout(_) => InputOpenKind::Layout,
            Open::ViewCaps => InputOpenKind::ViewCaps,
            Open::Note(_) => InputOpenKind::Note,
            Open::ClipList { .. } => InputOpenKind::ClipList,
            Open::ClipFile { .. } => InputOpenKind::ClipFile,
        }
    }
}

/// The owner of a two-way or one-way stream of `kind` on the link. The input stream is
/// shared by three modules: its first frame decides ([`owner_of_input`]).
pub fn owner_of_stream(kind: StreamKind) -> Owner {
    match kind {
        StreamKind::Control => Owner::Core,
        // Defined for one stream per job, never opened: jobs run on the control
        // stream's messages. Refused, as before.
        StreamKind::Job => Owner::Core,
        StreamKind::TransferControl | StreamKind::TransferChunks => Owner::Module(ModuleId::Files),
        // Defined for a signed update package, never opened: refused, as before.
        StreamKind::Update => Owner::Core,
        StreamKind::Screen => Owner::Module(ModuleId::Screen),
        StreamKind::Input => Owner::Module(ModuleId::Input),
        StreamKind::App => Owner::Module(ModuleId::ProjectSync),
        StreamKind::Camera | StreamKind::Audio => Owner::Module(ModuleId::CameraMic),
    }
}

/// The owner of an input stream's opening.
pub fn owner_of_input(open: InputOpenKind) -> ModuleId {
    match open {
        InputOpenKind::Control | InputOpenKind::Layout | InputOpenKind::ViewCaps => ModuleId::Input,
        InputOpenKind::DragList | InputOpenKind::DragFile => ModuleId::Files,
        InputOpenKind::Offer
        | InputOpenKind::Fetch
        | InputOpenKind::Note
        | InputOpenKind::ClipList
        | InputOpenKind::ClipFile => ModuleId::Clipboard,
    }
}

/// The owner of a connection beside the link, by its ALPN (`None`: not Evani.Link's).
pub fn owner_of_conn(alpn: &[u8]) -> Option<Owner> {
    if alpn == link_proto::SCREEN_ALPN {
        Some(Owner::Module(ModuleId::Screen))
    } else if alpn == link_proto::CAMERA_ALPN || alpn == link_proto::AUDIO_ALPN {
        Some(Owner::Module(ModuleId::CameraMic))
    } else if alpn == link_proto::ALPN
        || alpn == link_proto::PAIR_ALPN
        || alpn == link_proto::v1::ALPN
        || alpn == link_proto::v1::PAIR_ALPN
    {
        Some(Owner::Core)
    } else {
        None
    }
}

/// The owner of a control-message class.
pub fn owner_of_class(class: MsgClass) -> Owner {
    match class {
        MsgClass::Hello
        | MsgClass::Premium
        | MsgClass::KeepAlive
        | MsgClass::Goodbye
        | MsgClass::Update
        | MsgClass::Mesh => Owner::Core,
        MsgClass::Report | MsgClass::NewJob | MsgClass::JobReply | MsgClass::RunningJob => {
            Owner::Module(ModuleId::Jobs)
        }
    }
}

/// Every stream kind `link-proto` defines (from its own byte table).
pub fn all_stream_kinds() -> Vec<StreamKind> {
    (0..=u8::MAX).filter_map(StreamKind::from_byte).collect()
}

/// Every feature-connection and link ALPN `link-proto` defines.
pub fn all_alpns() -> [&'static [u8]; 7] {
    [
        link_proto::ALPN,
        link_proto::PAIR_ALPN,
        link_proto::SCREEN_ALPN,
        link_proto::CAMERA_ALPN,
        link_proto::AUDIO_ALPN,
        link_proto::v1::ALPN,
        link_proto::v1::PAIR_ALPN,
    ]
}

/// Every control-message class. A new [`MsgClass`] fails to compile in
/// [`owner_of_class`] until it has an owner, and the contract test then asks for it
/// here.
pub const ALL_CLASSES: [MsgClass; 10] = [
    MsgClass::Hello,
    MsgClass::Premium,
    MsgClass::KeepAlive,
    MsgClass::Goodbye,
    MsgClass::Update,
    MsgClass::Report,
    MsgClass::NewJob,
    MsgClass::JobReply,
    MsgClass::RunningJob,
    MsgClass::Mesh,
];

/// The interface every feature module fills in. A module is written once; the
/// [`crate::ModuleSet`] runs it as one instance per transport, and every call below
/// comes with that instance's [`Ctx`] (which transport, which paired computer the call
/// is about, and its own task spawner).
///
/// Every call is made inside the instance's fault wall ([`crate::instance`] says
/// exactly what it does): a panic in a call stops that instance only; a panic in a task
/// started with [`Ctx::spawn`] ends only the tasks of the computer that task served.
/// The other modules, and the same module on the other transport, keep running.
///
/// Link changes, messages, streams and connections reach the module through one lane
/// per paired computer ([`crate::lane`]), shared by its two instances: one at a time and
/// in the order they came, whichever transport carried them, on a thread of the lane's
/// own inside the agent's runtime, each with the [`Ctx`] of the instance for the
/// transport it came on. A call that is slow, or never returns, holds up only this
/// module's work from that computer. Calls should still return quickly (that
/// computer's next work waits); anything long goes into [`Ctx::spawn`]. The input
/// stream's openings arrive on a task of their own each.
pub trait FeatureModule: Send + Sync + 'static {
    /// Which module this is.
    fn id(&self) -> ModuleId;

    /// An instance starts (at the agent's start, and after a restart).
    fn start(&self, _ctx: &Ctx) -> anyhow::Result<()> {
        Ok(())
    }

    /// An instance stops because it failed or was switched off, after its tasks were
    /// ended and each computer it served was given its [`Self::stop_peer`] (on that
    /// computer's lane, so it may not have run yet). For anything the module keeps for
    /// the instance as a whole; the per-computer sessions end in `stop_peer`. Not called
    /// when the agent stops: [`Self::dispose`] closes everything then.
    fn stop(&self, _ctx: &Ctx) {}

    /// One computer's sessions end: a task serving it faulted, or the instance stopped
    /// (it failed or was switched off) after taking work for it in that run. Its tasks
    /// started with [`Ctx::spawn`] are ended for it; here the module ends the sessions
    /// that run on tasks of its own, the way they end when that computer's link goes
    /// away. Called on that computer's lane, right after the piece of its work in hand,
    /// so whatever that piece started ends too. Not called when the agent stops:
    /// [`Self::dispose`] closes everything then.
    fn stop_peer(&self, _ctx: &Ctx, _peer: EndpointId) {}

    /// The module ends for good (the agent stops), after every instance stopped.
    fn dispose(&self) {}

    /// A two-way stream of a kind it owns arrived (its first byte already read).
    fn on_stream(
        &self,
        _ctx: &Ctx,
        _peer: EndpointId,
        _kind: StreamKind,
        _send: SendStream,
        mut recv: RecvStream,
    ) {
        let _ = recv.stop(iroh::endpoint::VarInt::from_u32(
            link_proto::close_code::PROTOCOL_VIOLATION,
        ));
    }

    /// A one-way stream of a kind it owns arrived (its first byte already read).
    fn on_uni(&self, _ctx: &Ctx, _peer: EndpointId, _kind: StreamKind, mut recv: RecvStream) {
        let _ = recv.stop(iroh::endpoint::VarInt::from_u32(
            link_proto::close_code::PROTOCOL_VIOLATION,
        ));
    }

    /// A connection beside the link, of an ALPN it owns, arrived from a pinned computer.
    fn on_conn(&self, _ctx: &Ctx, _peer: EndpointId, _alpn: &[u8], conn: Connection) {
        conn.close(
            iroh::endpoint::VarInt::from_u32(link_proto::close_code::ERROR),
            b"not handled",
        );
    }

    /// An input stream whose opening it owns arrived (the opening already read). The
    /// returned work runs as one of the instance's tasks.
    fn on_input(
        &self,
        _ctx: &Ctx,
        _peer: EndpointId,
        _open: Open,
        _send: SendStream,
        _recv: RecvStream,
    ) -> Option<BoxFuture<'static, anyhow::Result<()>>> {
        None
    }

    /// A paired computer's link changed (state, path, details).
    fn on_peer(&self, _ctx: &Ctx, _status: &PeerStatus) {}

    /// A control message of a class it owns arrived.
    fn on_message(&self, _ctx: &Ctx, _peer: EndpointId, _msg: &Msg) {}
}
