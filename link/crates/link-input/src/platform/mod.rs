//! What the input service needs from the system, behind traits, so tests drive it
//! with synthetic input and never touch the owner's real mouse, keyboard or
//! clipboard.
//!
//! | Trait | Real | Test |
//! |---|---|---|
//! | [`InputSource`] (capture) | Windows low-level hooks on their own thread; macOS `CGEventTap` | [`synthetic::SyntheticSource`] |
//! | [`InputSink`] (injection) | Windows `SendInput` (scan codes, relative moves); macOS `CGEvent` posts | [`synthetic::RecordingSink`] |
//! | [`ClipboardStore`] | Windows: [`windows_clip::WinClipboard`] (a listener, text with its formatting, pictures, files and file promises); macOS: arboard (text, pictures, file lists) | [`synthetic::MemoryClipboard`] |
//!
//! Events this computer injects carry a marker, and capture ignores them, so the
//! two never loop.

use std::path::PathBuf;

use tokio::sync::mpsc;

use crate::keys::Key;
use crate::layout::Screens;
use crate::proto::Button;

pub mod synthetic;

#[cfg(any(test, target_os = "macos"))]
mod promise;

#[cfg(target_os = "macos")]
pub mod mac_drag;

#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub mod windows_drag;

#[cfg(windows)]
mod tab;

#[cfg(windows)]
pub mod windows_clip;

/// Real-Windows tests run on a hidden desktop of another window station.
#[cfg(all(windows, test))]
#[path = "../../tests/support/hidden.rs"]
pub(crate) mod hidden;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "macos")]
pub mod clipboard;

/// The marker on every event this computer injects ("EvLk").
pub const INJECTED_MARK: usize = 0x4576_4C6B;

/// One captured event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Captured {
    /// A key redirected while the mouse is physically attached to the
    /// other desktop. Unlike a full grab, movement remains local.
    DeskKey {
        key: Key,
        down: bool,
    },
    /// The pointer moved. `pos` is where the system says it is (or would be);
    /// `delta` is the device's own movement when the system tells it.
    Move {
        pos: (i32, i32),
        delta: Option<(i32, i32)>,
    },
    Key {
        key: Key,
        down: bool,
    },
    Button {
        button: Button,
        down: bool,
    },
    /// Wheel clicks in 1/120 units; positive is up (or right).
    Wheel {
        dx: i32,
        dy: i32,
    },
    /// Capture stopped on its own (macOS took the permission away). Everything is
    /// let through again.
    Lost(LostReason),
    /// Windows switched the screen that gets the mouse and keyboard (an
    /// administrator prompt, the lock screen, Ctrl+Alt+Delete, or back to the
    /// normal desktop). The hooks never see input on a secure screen, so whatever
    /// they last saw (held keys, where the pointer is) is stale from here on.
    Desktop(Desk),
}

/// Which screen gets this computer's mouse and keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desk {
    /// The normal desktop.
    Normal,
    /// A secure screen while signed in: an administrator (UAC) prompt or
    /// Ctrl+Alt+Delete.
    Secure,
    /// The lock screen.
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostReason {
    PermissionRevoked,
    Failed,
}

/// While another computer is in control: pin the pointer here and swallow every
/// event, except the releases of keys still held from before (so nothing sticks
/// on this computer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grab {
    pub pin: (i32, i32),
    pub pass_up: Vec<Key>,
}

/// Why capture can't start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    #[error(
        "macOS has not granted Accessibility to the running Evani Link agent. Allow Evani Link in System Settings > Privacy & Security > Accessibility. Link will check again automatically."
    )]
    NeedsPermission,
    #[error("Shared keyboard and mouse isn't available on this system yet.")]
    Unsupported,
    #[error("The keyboard and mouse couldn't be watched: {0}")]
    Failed(String),
}

/// Watching this computer's own mouse and keyboard.
pub trait InputSource: Send + Sync {
    /// Forward only the keyboard of an inactive, parked desktop. Never
    /// confine or pin the mouse for this operation.
    fn desk_keyboard(&self, _enabled: bool) {}
    /// Evidence of local pointing-device activity. Injected movement, cursor
    /// warps and forwarded keyboard events must never take ownership.
    fn local_motion(&self) -> u32 {
        0
    }
    /// The physical primary button, independent of Link's simulated release.
    /// A platform without a separate reliable state uses the normal hook.
    fn hardware_left(&self) -> Option<bool> {
        None
    }
    /// Live, non-prompting check in the process that owns the input tap.
    fn accessibility_trusted(&self) -> Option<bool> {
        None
    }
    /// May prompt only when the owner enables sharing, never from a retry.
    fn request_accessibility(&self) {}
    /// Starts watching; events go to `out` until [`InputSource::stop`].
    fn start(&self, out: mpsc::UnboundedSender<Captured>) -> Result<(), SourceError>;
    fn stop(&self);
    /// Grab (pin and swallow) or let go.
    fn set_grab(&self, grab: Option<Grab>);
    /// Hand back to this point without exposing the old pin. A platform
    /// with a position guard must disarm it atomically with the landing.
    fn finish_grab(&self, point: (i32, i32)) {
        self.warp(point.0, point.1);
        self.set_grab(None);
    }
    /// Hide the old receiver's cursor after a normal edge return. A local
    /// movement/button, another entry, disconnect or shutdown must reveal it.
    fn park(&self, _parked: bool) {}
    fn parked(&self) -> bool {
        false
    }
    /// OS cursor visibility, if the system can report it.
    fn visible(&self) -> Option<bool> {
        None
    }
    /// Moves this computer's pointer.
    fn warp(&self, x: i32, y: i32);
    fn screens(&self) -> Screens;
    /// A window is being moved or resized with the mouse right now (the edge then
    /// stays shut, so the system's snapping works there). Asked only when the
    /// pointer is about to cross.
    fn moving_window(&self) -> bool {
        false
    }
    /// While not grabbing, swallow these hotkeys (the internet switch hotkeys,
    /// 0.5.0) so the app in front never sees them. Exact modifiers only, so
    /// AltGr (Ctrl+Alt) never matches a Ctrl+Shift hotkey. Default: nothing.
    fn set_swallow(&self, _keys: Vec<crate::hotkey::Hotkey>) {}
}

/// Why injected input can't be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// The screen is locked.
    Locked,
    /// A secure screen is up (sign-in, administrator prompt, Ctrl+Alt+Del).
    SecureDesktop,
    /// macOS: a password field turned on Secure Keyboard Entry.
    SecureInput,
    /// macOS: the Accessibility permission is missing.
    NoPermission,
}

impl Blocked {
    pub fn sentence(self, me: &str) -> String {
        match self {
            Blocked::Locked => {
                format!(
                    "{me} is locked. Sign in with its local controls. Link will reconnect automatically."
                )
            }
            Blocked::SecureDesktop => format!(
                "{me} is showing an administrator prompt or another protected system screen. Use its local mouse and keyboard to continue."
            ),
            Blocked::SecureInput => format!(
                "A password field on {me} is blocking the keyboard. Click somewhere else on it first."
            ),
            Blocked::NoPermission => format!(
                "{me} needs the Accessibility permission for Evani.Link (System Settings > Privacy & Security > Accessibility)."
            ),
        }
    }
}

/// Injecting input for another computer.
pub trait InputSink: Send + Sync {
    fn key(&self, key: Key, down: bool);
    fn button(&self, button: Button, down: bool);
    /// Local diagnostics for Link's own outgoing OS events. Totals for
    /// accepted presses, accepted releases and rejections since startup.
    fn primary_totals(&self) -> Option<(u32, u32, u32)> {
        None
    }
    fn move_by(&self, dx: i32, dy: i32);
    /// During an edge handoff the destination is already known in pixels.
    /// A platform that accelerates relative motion can place this point
    /// directly without changing the speed of the physical mouse.
    fn move_on_entry(&self, delta: (i32, i32), _point: (i32, i32), _bounds: crate::layout::Rect) {
        self.move_by(delta.0, delta.1);
    }
    fn wheel(&self, dx: i32, dy: i32);
    fn warp(&self, x: i32, y: i32);
    /// Where the pointer is now, when the system says.
    fn cursor(&self) -> Option<(i32, i32)>;
    /// Physical pointer after a return, without a cached injected position.
    fn live_cursor(&self) -> Option<(i32, i32)> {
        self.cursor()
    }
    fn screens(&self) -> Screens;
    /// `Some` while input must not be injected.
    fn blocked(&self) -> Option<Blocked>;
    /// [`InputSink::blocked`] asked now, for key presses, clicks and entries
    /// (`blocked` may answer from a short cache, which is fine for moves).
    fn blocked_now(&self) -> Option<Blocked> {
        self.blocked()
    }
    /// Which screen gets the input now (releases sent while it isn't the
    /// desktop are thrown away by Windows, so they are sent again later).
    fn desk(&self) -> Desk {
        Desk::Normal
    }
}

/// Clipboard content as it travels: text, formatted text, a picture (always PNG),
/// or files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipContent {
    Text(String),
    Png {
        width: u32,
        height: u32,
        png: Vec<u8>,
    },
    Files(Vec<PathBuf>),
    /// Text with its formatting (0.6.5): the plain text every program takes, and
    /// the same as HTML (a whole document, the copied part between the
    /// `StartFragment` and `EndFragment` comments) and as RTF, when the program it
    /// was copied from gave them.
    Rich {
        text: String,
        html: Option<String>,
        rtf: Option<Vec<u8>>,
    },
}

impl ClipContent {
    /// What [`crate::proto::ClipOffer::hash`] holds.
    pub fn hash(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        match self {
            ClipContent::Text(t) => {
                h.update(b"text\0");
                h.update(t.as_bytes());
            }
            ClipContent::Png { png, .. } => {
                h.update(b"png\0");
                h.update(png);
            }
            ClipContent::Files(paths) => {
                h.update(b"files\0");
                for p in paths {
                    h.update(p.to_string_lossy().as_bytes());
                    h.update(b"\0");
                }
            }
            ClipContent::Rich { text, html, rtf } => {
                h.update(b"rich\0");
                h.update(&(text.len() as u64).to_le_bytes());
                h.update(text.as_bytes());
                let html = html.as_deref().unwrap_or("");
                h.update(&(html.len() as u64).to_le_bytes());
                h.update(html.as_bytes());
                h.update(rtf.as_deref().unwrap_or(&[]));
            }
        }
        *h.finalize().as_bytes()
    }

    /// Formatted text, or plain text when there is no formatting to carry.
    pub fn rich(text: String, html: Option<String>, rtf: Option<Vec<u8>>) -> ClipContent {
        let html = html.filter(|h| !h.is_empty());
        let rtf = rtf.filter(|r| !r.is_empty());
        if html.is_none() && rtf.is_none() {
            ClipContent::Text(text)
        } else {
            ClipContent::Rich { text, html, rtf }
        }
    }
}

/// What a look at the clipboard found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipRead {
    /// Something that can be carried to another computer.
    Content(ClipContent),
    /// What is there is what this computer put there itself (taken from another
    /// computer): never offered back.
    Ours,
    /// Nothing there, or nothing that can be carried; with a plain sentence when
    /// the owner should know why (a kind Evani.Link doesn't carry).
    Nothing(Option<String>),
}

impl ClipRead {
    pub fn content(self) -> Option<ClipContent> {
        match self {
            ClipRead::Content(c) => Some(c),
            _ => None,
        }
    }
}

/// Files offered on the clipboard before their bytes are here: names and sizes
/// now, each file read from the other computer when a program pastes it.
pub struct FilePromise {
    /// Checked ([`crate::drag::check_list`]).
    pub list: crate::proto::DragList,
    pub open: crate::drag::OpenFile,
    /// Set once a program has started pasting from it.
    pub used: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for FilePromise {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilePromise")
            .field("items", &self.list.items.len())
            .field("bytes", &self.list.total_bytes)
            .finish()
    }
}

/// Called on every change of the clipboard.
pub type ClipWake = std::sync::Arc<dyn Fn() + Send + Sync>;

/// This computer's clipboard.
pub trait ClipboardStore: Send + Sync {
    /// A number that changes with every copy (cheap).
    fn change_count(&self) -> u64;
    fn read(&self) -> ClipRead;
    fn write(&self, content: &ClipContent) -> Result<(), String>;
    /// Asks to be told of every change: `wake` is then called at once when
    /// something is copied (0.6.5; Windows' clipboard listener). `false`: this
    /// clipboard can't tell, so [`ClipboardStore::change_count`] is polled.
    fn watch(&self, _wake: ClipWake) -> bool {
        false
    }
    /// Stops the calls asked for with [`ClipboardStore::watch`].
    fn unwatch(&self) {}
    /// Whether what is on the clipboard now was put there by this computer itself
    /// (taken from another computer): its mark is there. Cheap, and asked before
    /// anything is read or announced. `false` when this clipboard has no mark.
    fn is_ours(&self) -> bool {
        false
    }
    /// Where copied files that a program hands out one by one (a mail's
    /// attachment) are saved before they are carried: a folder of this service's
    /// own. Default: such files aren't read.
    fn set_spool(&self, _dir: &std::path::Path) {}
    /// Whether copied files can be offered as a promise ([`FilePromise`]).
    fn promises(&self) -> bool {
        false
    }
    /// Puts copied files on the clipboard as a promise. Only when
    /// [`ClipboardStore::promises`].
    fn promise(&self, _files: FilePromise) -> Result<(), String> {
        Err("this clipboard can't hold files that are still on another computer".into())
    }
    /// The service is stopping: take back what only works while it runs (a file
    /// promise still on the clipboard).
    fn close(&self) {}
}

/// Free space for this user on the drive that holds `dir` (or the nearest folder
/// above it that exists), when the system says.
pub fn free_space(dir: &std::path::Path) -> Option<u64> {
    #[cfg(windows)]
    {
        windows::free_space(dir)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        None
    }
}

/// Pixels to PNG (pictures travel and are saved as PNG).
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        w.write_image_data(rgba).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Only decode small drag images. Strip ancillary data before giving a
/// peer's thumbnail to a native image decoder.
pub fn validated_thumbnail(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > 256 * 1024 {
        return None;
    }
    let decoder = png::Decoder::new(std::io::Cursor::new(data));
    let r = decoder.read_info().ok()?;
    let (w, h) = r.info().size();
    if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
        return None;
    }
    let (_, _, rgba) = decode_png(data).ok()?;
    if rgba.len() != (w * h * 4) as usize {
        return None;
    }
    encode_png(w, h, &rgba).ok()
}

/// PNG to RGBA pixels: (width, height, pixels).
pub fn decode_png(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(data));
    dec.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let size = r
        .output_buffer_size()
        .ok_or_else(|| "the picture is too big".to_string())?;
    let mut buf = vec![0u8; size];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(info.buffer_size());
    let (w, h) = (info.width, info.height);
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::Indexed => return Err("unexpected palette picture".into()),
    };
    Ok((w, h, rgba))
}

/// The real system for this computer: capture, injection and clipboard.
pub struct System {
    pub source: std::sync::Arc<dyn InputSource>,
    pub sink: std::sync::Arc<dyn InputSink>,
    pub clipboard: std::sync::Arc<dyn ClipboardStore>,
    /// File drags across the edge.
    pub drag: std::sync::Arc<dyn crate::drag::FileDrag>,
}

/// This computer's real input and clipboard (an inert stand-in on other systems).
pub fn system() -> System {
    #[cfg(windows)]
    {
        System {
            source: std::sync::Arc::new(windows::HookSource::new()),
            sink: std::sync::Arc::new(windows::SendInputSink::new()),
            clipboard: std::sync::Arc::new(windows_clip::WinClipboard::new()),
            drag: std::sync::Arc::new(windows_drag::OleDrag::new()),
        }
    }
    #[cfg(target_os = "macos")]
    {
        System {
            source: std::sync::Arc::new(macos::TapSource::new()),
            sink: std::sync::Arc::new(macos::PostSink::new()),
            clipboard: std::sync::Arc::new(clipboard::SystemClipboard::new()),
            drag: std::sync::Arc::new(mac_drag::MacDrag),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        System {
            source: std::sync::Arc::new(synthetic::Unsupported),
            sink: std::sync::Arc::new(synthetic::RecordingSink::new(Screens::single(1920, 1080))),
            clipboard: std::sync::Arc::new(synthetic::MemoryClipboard::default()),
            drag: std::sync::Arc::new(crate::drag::NoDrag),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trips() {
        let rgba: Vec<u8> = (0..4 * 3 * 2).map(|i| i as u8).collect();
        let png = encode_png(3, 2, &rgba).unwrap();
        assert_eq!(decode_png(&png).unwrap(), (3, 2, rgba));
        assert!(decode_png(b"not a png").is_err());
    }
}
