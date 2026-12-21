//! The input stream on the link ([`link_proto::StreamKind::Input`]) and the pointer
//! datagrams.
//!
//! Every input stream is two-way and opened by the side that wants something. Its
//! first frame is an [`Open`]:
//!
//! | Opener sends | The other side answers |
//! |---|---|
//! | [`Open::Control`] | [`Answer::Accepted`] or [`Answer::Refused`]; then the opener sends [`Ctl`] messages and the other side sends [`Answer`]s until either ends |
//! | [`Open::Offer`] | nothing: "this is what I copied now" (metadata only, never the content) |
//! | [`Open::Fetch`] | one [`FetchReply`]; text and pictures follow as raw bytes, copied files come through the transfer engine |
//! | [`Open::DragList`] | one [`DragReply`]: the list of a file drag (names and sizes, never paths) |
//! | [`Open::DragFile`] | one [`DragReply::File`], then exactly that many raw bytes of one dragged file |
//! | [`Open::Layout`] | its own [`LayoutSync`]; both then keep the newest arrangement ([`crate::arrange`]). An older Evani.Link drops the stream unanswered |
//! | [`Open::ViewCaps`] | one [`ViewCaps`]: it understands [`Ctl::View`] (0.5.3). An older Evani.Link drops the stream unanswered |
//! | [`Open::Note`] | nothing: "my copy clock is here" at link up, and "I copied just now, the offer follows" (0.6.5) |
//! | [`Open::ClipList`] | one [`DragReply`]: the list of the files that were copied (0.6.5) |
//! | [`Open::ClipFile`] | one [`DragReply::File`], then exactly that many raw bytes of one copied file (0.6.5) |
//!
//! Pointer moves travel as QUIC datagrams ([`MoveDatagram`]): latest wins, each one
//! carries the running total of the movement since the pointer came in, so a lost
//! or late datagram costs nothing (the next one carries everything) and an old one
//! is dropped by its sequence number. Keys, buttons, the wheel, enter and leave, and
//! a snapshot of held keys every 250 ms go on the reliable stream.
//!
//! Frames are the link's usual framing ([`link_proto::frame`]). New enum variants go
//! last.

use serde::{Deserialize, Serialize};

use crate::arrange::LayoutSync;
use crate::keys::{Key, Os};
use crate::layout::Side;

/// The version of these messages.
pub const PROTOCOL: u16 = 1;
/// Largest input message.
pub const MAX_MSG: usize = 64 * 1024;
/// First byte of every input datagram.
pub const DATAGRAM_TAG: u8 = b'I';
/// Length of a [`MoveDatagram`] on the wire.
pub const DATAGRAM_LEN: usize = 17;

/// The first frame on an input stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Open {
    /// "Let me move onto your screen." Answered before anything else is read.
    Control(Hello),
    /// "This is what I copied now."
    Offer(ClipOffer),
    /// "Send me what you copied" (offer number; 0 means the newest).
    Fetch { offer: u64 },
    /// "List the files of drag `drag`" (the computer the files were dragged onto
    /// asks the one they come from).
    DragList { drag: u64 },
    /// "Send file `index` of drag `drag`, from byte `offset` on." Read on demand,
    /// while the program they were dropped on copies them.
    DragFile { drag: u64, index: u32, offset: u64 },
    /// "This is my arrangement for us; send me yours." Answered with one
    /// [`LayoutSync`]. (Added in 0.5.2; older computers can't read it and drop the
    /// stream.)
    Layout(LayoutSync),
    /// "Can you be used full screen in a view?" (0.5.3). Answered with one
    /// [`ViewCaps`]. An older Evani.Link can't read it and drops the stream, so the
    /// asking computer knows not to send it [`Ctl::View`].
    ViewCaps,
    /// "This is my copy clock", sent at link up, and with `copying` the moment
    /// something is copied, before it is read: the offer follows (0.6.5). Never
    /// answered.
    Note(ClipNote),
    /// "List the files of your copy `offer`" (0.6.5): the computer the files are
    /// pasted on asks the one they were copied on. Answered with one
    /// [`DragReply`], like [`Open::DragList`] (names and sizes, never paths).
    ClipList { offer: u64 },
    /// "Send file `index` of your copy `offer`, from byte `offset` on" (0.6.5).
    /// Read on demand, while the program they are pasted into copies them.
    ClipFile { offer: u64, index: u32, offset: u64 },
    /// One attended request. Never goes through durable queues.
    Assist,
    /// Read-only, available only while sharing the screen with this peer.
    Pointer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerReport {
    pub mode: String,
    pub position: Option<(i32, i32)>,
    pub hidden_by_link: bool,
    pub os_visible: Option<bool>,
    pub crossings: usize,
    pub file_previews: usize,
    pub completed_drops: usize,
    pub websites_opened: usize,
}

/// A computer's place in the shared order of copies ([`crate::clip`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipNote {
    /// The largest copy number it has seen or given.
    pub clock: u64,
    /// It copied something just now; its offer (a number above `clock`) follows.
    pub copying: bool,
}

/// The answer to [`Open::ViewCaps`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewCaps {
    /// Version 2 supports return drags and websites. Version 3 negotiates
    /// local mouse takeover, a paired keyboard and pointer-only operation.
    pub version: u16,
    /// How many monitors that computer has (its main one is shown).
    pub monitors: u32,
}

/// The version of the view messages in [`ViewCaps`].
pub const VIEW_VERSION: u16 = 3;

/// Who wants to control, and how its keys are mapped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub name: String,
    pub os: Os,
    /// Names this conversation's datagrams.
    pub session: u32,
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Refuse {
    /// Shared keyboard and mouse is off on that computer.
    Off,
    /// That computer hasn't allowed this one.
    NotAllowed,
    /// Not a paired computer.
    NotPaired,
    /// Evani Premium is needed and isn't there (on either computer).
    NoPremium,
    /// The messages differ (an older or newer Evani.Link).
    Version,
    /// "Share what I copy" is off on that computer.
    ClipboardOff,
    /// That copy is gone (something newer was copied).
    Gone,
    /// The copy is too big for this way of pasting.
    TooBig,
    /// It couldn't be read or sent.
    Failed,
}

impl Refuse {
    pub fn code(self) -> &'static str {
        match self {
            Refuse::Off => "off",
            Refuse::NotAllowed => "not_allowed",
            Refuse::NotPaired => "not_paired",
            Refuse::NoPremium => "no_premium",
            Refuse::Version => "version",
            Refuse::ClipboardOff => "clipboard_off",
            Refuse::Gone => "gone",
            Refuse::TooBig => "too_big",
            Refuse::Failed => "failed",
        }
    }
}

/// Why the controlled computer stopped the control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StopReason {
    /// Its screen is locked, or a secure screen (sign-in, administrator prompt) is up.
    Locked,
    /// Someone pressed the release hotkey on it.
    Hotkey,
    /// macOS took the permission away.
    PermissionLost,
    /// Shared keyboard and mouse was turned off on it, or it was disallowed.
    Off,
}

/// The controlled computer's messages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    Accepted {
        name: String,
        os: Os,
    },
    Refused {
        reason: Refuse,
        message: String,
    },
    /// The pointer was pushed back through the edge at this fraction: the
    /// controlling computer takes over again.
    Returned {
        fraction: f32,
    },
    /// The control ended on this side.
    Stopped {
        reason: StopReason,
        message: String,
    },
    /// The file drag `drag` ended on this side (dropped and copied, or not).
    DragEnded {
        drag: u64,
        outcome: DragOutcome,
    },
    /// v2: the button was pressed on the remote desktop and returns here.
    ReturnDrag {
        fraction: f32,
        carry: Carry,
    },
    /// v3: a physical mouse is now moving on this desktop. The sender
    /// releases its grab and keeps its cursor hidden without warping back.
    LocalMouse,
    /// An unlocked app has protected typing. The pointer remains usable.
    PointerOnly(bool),
    /// Both owners must have chosen the same two-way Home connection.
    DeskKeyboard(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Carry {
    Files(u64),
    Website(String),
}

/// Mouse buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl Button {
    pub const ALL: [Button; 5] = [
        Button::Left,
        Button::Right,
        Button::Middle,
        Button::Back,
        Button::Forward,
    ];

    pub fn bit(self) -> u8 {
        match self {
            Button::Left => 1,
            Button::Right => 2,
            Button::Middle => 4,
            Button::Back => 8,
            Button::Forward => 16,
        }
    }
}

/// The pointer's running total since it came in, numbered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MoveState {
    pub seq: u32,
    pub x: i32,
    pub y: i32,
}

/// The controlling computer's messages, after [`Answer::Accepted`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Ctl {
    /// The pointer comes in through the controlled desktop's `side` edge at
    /// `fraction` (see [`crate::layout`]). Movement totals restart from `at`.
    Enter {
        side: Side,
        fraction: f32,
        at: MoveState,
    },
    /// The controlling computer took its mouse and keyboard back.
    Leave,
    Key {
        key: Key,
        down: bool,
    },
    /// Applied after the pointer has caught up with `at`.
    Button {
        button: Button,
        down: bool,
        at: MoveState,
    },
    /// Wheel clicks in 1/120 units; positive is up (or right).
    Wheel {
        dx: i32,
        dy: i32,
    },
    /// A move on the reliable stream, when datagrams can't be sent.
    Move(MoveState),
    /// Every 250 ms while in control: what is held down now. Anything held on the
    /// controlled side but not listed is let go there.
    Held {
        keys: Vec<Key>,
        buttons: u8,
        at: MoveState,
    },
    /// Files were dragged across the edge: carry the drag on here (the left button
    /// is held). The list comes with [`Open::DragList`].
    DragStart {
        drag: u64,
        count: u32,
        total_bytes: u64,
    },
    /// Stop drag `drag` if it hasn't been dropped yet.
    DragCancel {
        drag: u64,
    },
    /// Sent just after [`Ctl::Enter`] when this control is a full-screen view
    /// (a switch hotkey, or the API's `POST /v1/input/view`), on the home network
    /// or over the internet (0.5.3): the edge gives nothing back, the pointer
    /// starts in the middle of monitor `monitor` (0 = the main one, the one the
    /// view shows) and stays on it, and the screen is shown to this computer even
    /// with "Share this screen" off. Only sent to a computer that answered
    /// [`Open::ViewCaps`].
    View {
        monitor: u32,
    },
    /// Negotiated only with a v2 receiver, immediately after Enter.
    DesktopV2,
    Website {
        url: String,
    },
    ReturnEnded {
        drag: u64,
    },
    /// v3: allow a change of physical mouse without a second crossing.
    EnterDesk {
        side: Side,
        fraction: f32,
        at: MoveState,
        shared_keyboard: bool,
    },
    /// The local mouse started moving again on a previously parked desk.
    PointerHere,
    /// The other desktop is parked, with a separately connected keyboard.
    /// Only accepted on a mutually authorised pair with the local pointer.
    DeskKey {
        key: Key,
        down: bool,
    },
    DeskHeld {
        keys: Vec<Key>,
    },
}

/// One pointer datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveDatagram {
    pub session: u32,
    pub state: MoveState,
}

impl MoveDatagram {
    pub fn encode(&self) -> [u8; DATAGRAM_LEN] {
        let mut b = [0u8; DATAGRAM_LEN];
        b[0] = DATAGRAM_TAG;
        b[1..5].copy_from_slice(&self.session.to_be_bytes());
        b[5..9].copy_from_slice(&self.state.seq.to_be_bytes());
        b[9..13].copy_from_slice(&self.state.x.to_be_bytes());
        b[13..17].copy_from_slice(&self.state.y.to_be_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Option<MoveDatagram> {
        if b.len() != DATAGRAM_LEN || b[0] != DATAGRAM_TAG {
            return None;
        }
        let n = |i: usize| [b[i], b[i + 1], b[i + 2], b[i + 3]];
        Some(MoveDatagram {
            session: u32::from_be_bytes(n(1)),
            state: MoveState {
                seq: u32::from_be_bytes(n(5)),
                x: i32::from_be_bytes(n(9)),
                y: i32::from_be_bytes(n(13)),
            },
        })
    }
}

/// What was copied, without the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipOffer {
    /// Grows with every copy on that computer.
    pub id: u64,
    pub copied_unix_ms: u64,
    pub kind: ClipKind,
    /// BLAKE3 of the content: a computer that already holds the same content never
    /// fetches it again (and never announces it back).
    pub hash: [u8; 32],
}

/// Most copied items listed by name in an offer (the count is always complete).
pub const MAX_LISTED_ITEMS: usize = 50;

/// The kind and size of a copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    Text {
        chars: u64,
        bytes: u64,
    },
    Image {
        width: u32,
        height: u32,
        png_bytes: u64,
    },
    Files {
        /// The first [`MAX_LISTED_ITEMS`] top-level items.
        items: Vec<ClipItem>,
        count: u64,
        total_bytes: u64,
    },
    /// Text with its formatting (0.6.5): the plain text, and how many bytes of
    /// HTML and of RTF come with it (0: none).
    Rich {
        chars: u64,
        bytes: u64,
        html_bytes: u64,
        rtf_bytes: u64,
    },
}

/// A copied file or folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipItem {
    pub name: String,
    pub bytes: u64,
    pub folder: bool,
}

/// The answer to [`Open::Fetch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FetchReply {
    Refused {
        reason: Refuse,
        message: String,
    },
    /// UTF-8 text of `len` bytes follows.
    Text {
        offer: u64,
        len: u64,
    },
    /// A PNG of `len` bytes follows.
    Png {
        offer: u64,
        len: u64,
    },
    /// The files come as transfer `transfer` (purpose `Clipboard { offer }`).
    Files {
        offer: u64,
        transfer: [u8; 16],
        count: u64,
        total_bytes: u64,
    },
    /// Formatted text follows (0.6.5): `text_len` bytes of UTF-8 text, then
    /// `html_len` bytes of UTF-8 HTML, then `rtf_len` bytes of RTF.
    Rich {
        offer: u64,
        text_len: u64,
        html_len: u64,
        rtf_len: u64,
    },
}

/// Largest [`DragReply`] frame (a drag of many files lists them all).
pub const MAX_DRAG_LIST: usize = 8 * 1024 * 1024;

/// One file or folder of a drag. Folders come before what is in them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DragItem {
    /// The name, below the dragged top-level item: `["Photos", "2024", "a.jpg"]`.
    pub path: Vec<String>,
    pub bytes: u64,
    pub folder: bool,
    /// Last change, in milliseconds since 1970, when known.
    pub modified_unix_ms: Option<u64>,
}

/// What was dragged: names and sizes only (paths stay on their computer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DragList {
    pub drag: u64,
    pub items: Vec<DragItem>,
    pub total_bytes: u64,
    /// A picture of the first item (PNG, at most 96 x 96), for the drag image.
    pub icon_png: Option<Vec<u8>>,
}

/// The answer to [`Open::DragList`] and [`Open::DragFile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DragReply {
    Refused {
        reason: Refuse,
        message: String,
    },
    List(DragList),
    /// Exactly `len` bytes follow (the file from the asked offset to its end).
    File {
        len: u64,
    },
}

/// How a file drag ended on the computer it was dropped on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DragOutcome {
    /// Dropped and copied.
    Copied { files: u32, bytes: u64 },
    /// Esc, moved back across the edge, or stopped from the other side.
    Cancelled,
    /// Dropped where files can't go.
    NotTaken,
    /// Dropped on a program running as administrator, which a normal program
    /// can't drop files on.
    Elevated,
    /// That computer cannot take dragged files.
    Unsupported,
    /// Something went wrong, in a plain sentence.
    Failed(String),
    /// Let go where nothing takes files: copied to that computer's Downloads
    /// folder instead (0.6.5).
    Downloads { files: u32, bytes: u64 },
}

/// The opening frame of a stream, encoded (for tests and tools).
pub fn encode_open(o: &Open) -> Vec<u8> {
    link_proto::frame::encode(o, MAX_MSG).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datagrams_round_trip_and_refuse_garbage() {
        let d = MoveDatagram {
            session: 0xDEAD_BEEF,
            state: MoveState {
                seq: 7,
                x: -1234,
                y: 99_999,
            },
        };
        assert_eq!(MoveDatagram::decode(&d.encode()), Some(d));
        assert_eq!(MoveDatagram::decode(&d.encode()[..16]), None);
        let mut bad = d.encode();
        bad[0] = b'X';
        assert_eq!(MoveDatagram::decode(&bad), None);
    }

    /// What Evani.Link 0.4.2 knows of [`Open`] (same order, no `Layout`; 0.4.1 knew
    /// only the first three).
    #[derive(Debug, Serialize, Deserialize)]
    #[allow(dead_code)]
    enum OldOpen {
        Control(Hello),
        Offer(ClipOffer),
        Fetch { offer: u64 },
        DragList { drag: u64 },
        DragFile { drag: u64, index: u32, offset: u64 },
    }

    #[test]
    fn an_older_computer_cannot_read_a_layout_message_and_old_messages_still_read() {
        let sync = LayoutSync {
            protocol: crate::arrange::LAYOUT_PROTOCOL,
            name: "Desk".into(),
            screens: crate::layout::Screens::single(1920, 1080),
            pair: None,
        };
        let body = postcard::to_allocvec(&Open::Layout(sync)).unwrap();
        // The older computer fails to read it (and drops the stream): nothing else.
        assert!(postcard::from_bytes::<OldOpen>(&body).is_err());
        // Its own messages still read the same here.
        let old = postcard::to_allocvec(&OldOpen::Fetch { offer: 9 }).unwrap();
        assert_eq!(
            postcard::from_bytes::<Open>(&old).unwrap(),
            Open::Fetch { offer: 9 }
        );
    }

    #[test]
    fn messages_fit_a_frame() {
        let held = Ctl::Held {
            keys: (0..120).map(Key).collect(),
            buttons: 31,
            at: MoveState::default(),
        };
        assert!(link_proto::frame::encode(&held, MAX_MSG).is_ok());
        let offer = ClipOffer {
            id: 1,
            copied_unix_ms: 1,
            kind: ClipKind::Files {
                items: (0..MAX_LISTED_ITEMS)
                    .map(|i| ClipItem {
                        name: format!("{i:0>200}"),
                        bytes: 1,
                        folder: false,
                    })
                    .collect(),
                count: 10_000,
                total_bytes: 1 << 40,
            },
            hash: [0; 32],
        };
        assert!(link_proto::frame::encode(&Open::Offer(offer), MAX_MSG).is_ok());
    }
}
