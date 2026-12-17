//! Windows: this computer's clipboard (0.6.5).
//!
//! Written for Evani.Link from Microsoft's documentation of the clipboard
//! (`AddClipboardFormatListener`, `OpenClipboard`, `SetClipboardData`, the standard
//! and registered formats, the HTML clipboard format) and of OLE data transfer
//! (`OleSetClipboard`, `OleGetClipboard`, the shell's `FileGroupDescriptorW` and
//! `FileContents` formats). No other project's code.
//!
//! - **One thread owns the clipboard work** ("evani-clipboard"): a window that only
//!   takes messages is on Windows' list of clipboard listeners, so a copy is known
//!   the moment it happens (no polling), and every read and write runs there with
//!   that window as the clipboard's opener.
//! - **The mark.** Everything this computer puts on the clipboard carries a small
//!   format of its own. Its presence means "ours": never announced to the other
//!   computers, so a copy can't loop between them. The format's name is this
//!   service's own (it changes with every start), so only what this very service
//!   wrote counts as ours.
//! - **Private copies.** A program can ask that what it copies is not kept or
//!   passed on (a password manager does, for a password): Windows' formats
//!   `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`
//!   and `CanUploadToCloudClipboard` (Microsoft's "Cloud Clipboard and Clipboard
//!   History Formats"), and the older `Clipboard Viewer Ignore`. Such a copy is
//!   never read: nothing of it leaves this computer, and the reason shown says
//!   only that it was kept private. The question and the read are one look
//!   ([`Core::look`]): the clipboard is opened once and stays open for both, so a
//!   program that is still writing its copy (text first, its marks after) is
//!   waited for, and no copy can slip in between the question and the read.
//! - **Kinds.** Text (`CF_UNICODETEXT`) with its formatting (`HTML Format`,
//!   `Rich Text Format`), pictures (`PNG` as it is, and `CF_DIBV5` for programs that
//!   only take bitmaps; a bitmap another program copied is read through GDI, which
//!   knows every kind of Windows bitmap) and files (`CF_HDROP`).
//! - **Files that are still on the other computer** (the promise): a second thread
//!   hands Windows a data object with virtual files (`OleSetClipboard`): names and
//!   sizes now, each file read from the link when a program pastes it, with the
//!   shell's own progress window. It is the drag's own data object
//!   ([`super::windows_drag`]). A thread of its own, because a paste reads the link
//!   on it and the listener must not wait for that.
//! - **Files a program hands out one by one** (a mail's attachment, files inside a
//!   zip folder: a file group descriptor without `CF_HDROP`) are saved into a
//!   folder first (`OleGetClipboard`), then carried like any other files.

use std::{
    cell::RefCell,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ::windows::Win32::{
    Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, S_OK, WPARAM},
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    },
    System::{
        Com::{CoDisconnectObject, IDataObject},
        DataExchange::{
            AddClipboardFormatListener, CloseClipboard, CountClipboardFormats, EmptyClipboard,
            GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
            RemoveClipboardFormatListener, SetClipboardData,
        },
        LibraryLoader::GetModuleHandleW,
        Ole::{
            CF_BITMAP, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, OleGetClipboard,
            OleInitialize, OleSetClipboard, OleUninitialize,
        },
        Threading::GetCurrentThreadId,
    },
    UI::{
        Shell::{DragQueryFileW, HDROP},
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
            MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT,
            RegisterClassExW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE,
            WM_NULL, WNDCLASSEXW,
        },
    },
};
use ::windows::core::{HRESULT, HSTRING, Interface, w};

use super::windows_drag::{
    PromiseState, format_id, hglobal_bytes, hglobal_of, promise_object, pump, spool_virtual_files,
};
use super::{ClipContent, ClipRead, ClipWake, ClipboardStore, FilePromise, decode_png, encode_png};
use crate::clip;
use crate::drag;

/// How often an open of the clipboard is tried while another program holds it.
const OPEN_TRIES: u32 = 20;
const OPEN_WAIT: Duration = Duration::from_millis(15);
/// A read may save files a program hands out one by one first.
const READ_LIMIT: Duration = Duration::from_secs(45);
const WRITE_LIMIT: Duration = Duration::from_secs(10);
/// The promise is on the clipboard within this.
const PROMISE_LIMIT: Duration = Duration::from_secs(10);
/// Formatting (HTML, RTF) is asked for only with text up to this size: a program
/// can take very long to make the formatted form of a huge copy.
const RICH_TEXT_LIMIT: usize = 1024 * 1024;
/// Largest block of text read (UTF-16).
const MAX_TEXT_BLOCK: usize = 64 * 1024 * 1024;
/// Largest picture written or read as a bitmap (pixels times four).
const MAX_BITMAP_BYTES: u64 = 512 * 1024 * 1024;
/// Folders of files saved from a program's copy are removed after this.
const SPOOL_KEPT: Duration = Duration::from_secs(3600);
/// What the mark holds first.
const MARK_MAGIC: &[u8; 8] = b"EvLkClip";

const WHY_UNKNOWN: &str =
    "What was copied isn't text, a picture or files, so it stays on this computer.";
/// Said for a copy its program marked "don't keep or share". Nothing of the copy
/// is in it: it was never read.
const WHY_PRIVATE: &str = "What was copied is kept private (the program it came from asked for that, as a password manager does), so it stays on this computer.";
/// Said when Windows can't name the formats that mark a private copy (it has run
/// out of format names): no copy is read then, private or not.
const WHY_CANT_TELL: &str = "Evani.Link can't tell whether what was copied is private (Windows has no room for another clipboard format name), so it stays on this computer. Restarting Windows puts that right.";

/// File-promise threads alive in this process.
static PROMISE_THREADS: AtomicU32 = AtomicU32::new(0);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[link(name = "ole32")]
unsafe extern "system" {
    /// Declared here because the `windows` crate's wrapper answers "yes" for
    /// `S_FALSE` (not the current object) too.
    fn OleIsCurrentClipboard(data: *mut c_void) -> HRESULT;
}

fn is_current(data: &IDataObject) -> bool {
    // SAFETY: a live data object of this thread.
    unsafe { OleIsCurrentClipboard(data.as_raw()) == S_OK }
}

fn available(format: u32) -> bool {
    // SAFETY: plain call; needs no open clipboard.
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

/// What `CanIncludeInClipboardHistory` or `CanUploadToCloudClipboard` holds is a
/// number: 1 allows the copy to be kept and passed on, 0 asks for it not to be.
/// Only a clear 1 allows it: any other number, and a block too short to be that
/// number, counts as asking, to be safe.
fn says_keep_private(block: &[u8]) -> bool {
    block.get(..4).is_none_or(|n| n != 1u32.to_le_bytes())
}

/// What became of files a program hands out one by one ([`Core::virtual_files`]).
#[derive(Debug, PartialEq, Eq)]
enum Spooled {
    /// Saved: their top-level items.
    Files(Vec<PathBuf>),
    /// Not saved, with the plain sentence why.
    Refused(String),
    /// There are no such files after all.
    None,
    /// The clipboard changed since it was looked at: nothing that was saved is
    /// kept (it may be from another copy, a private one even).
    Changed,
}

/// A picture as it was taken off the clipboard while it was open; made into the
/// PNG that travels once the clipboard is closed again ([`picture_of`]).
enum RawPicture {
    Png(Vec<u8>),
    Pixels(u32, u32, Vec<u8>),
}

fn picture_of(raw: RawPicture) -> Option<ClipContent> {
    let (width, height, png) = match raw {
        RawPicture::Png(png) => {
            let (width, height) = png_size(&png)?;
            (width, height, png)
        }
        RawPicture::Pixels(width, height, rgba) => {
            (width, height, encode_png(width, height, &rgba).ok()?)
        }
    };
    Some(ClipContent::Png { width, height, png })
}

// ------------------------------------------------------------------ pure parts

/// Text as the clipboard holds it: UTF-16 with its end mark.
fn wide_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// The text of a `CF_UNICODETEXT` block (up to its end mark).
fn text_of(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|u| *u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

const FRAGMENT_START: &str = "<!--StartFragment-->";
const FRAGMENT_END: &str = "<!--EndFragment-->";

/// A number from the head of an `HTML Format` block ("StartHTML:0000000105").
fn html_head_number(head: &str, key: &str) -> Option<usize> {
    head.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?;
        // "-1" (no such part) reads as none.
        rest.trim().parse::<usize>().ok()
    })
}

/// The document inside an `HTML Format` block: the whole page the program gave,
/// with the copied part between the `StartFragment` and `EndFragment` comments.
/// `None` when the block makes no sense.
pub(crate) fn html_from_clipboard(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let bytes = &bytes[..end];
    // The head is plain ASCII lines before the page.
    let head_len = bytes.len().min(1024);
    let head = String::from_utf8_lossy(&bytes[..head_len]);
    let part = |from: &str, to: &str| -> Option<&[u8]> {
        let a = html_head_number(&head, from)?;
        let b = html_head_number(&head, to)?;
        (a <= b && b <= bytes.len()).then(|| &bytes[a..b])
    };
    if let Some(doc) = part("StartHTML:", "EndHTML:") {
        let doc = String::from_utf8_lossy(doc).into_owned();
        if !doc.trim().is_empty() {
            return Some(doc);
        }
    }
    // No page around it: only the copied part.
    let fragment = String::from_utf8_lossy(part("StartFragment:", "EndFragment:")?).into_owned();
    (!fragment.trim().is_empty())
        .then(|| format!("<html><body>{FRAGMENT_START}{fragment}{FRAGMENT_END}</body></html>"))
}

/// An `HTML Format` block for `doc`: the head with its four places (ten digits
/// each, so its own length is known first), then the page. A page without the
/// fragment comments is wrapped whole as the copied part.
pub(crate) fn html_to_clipboard(doc: &str) -> Vec<u8> {
    let marked = match (doc.find(FRAGMENT_START), doc.rfind(FRAGMENT_END)) {
        (Some(a), Some(b)) => a + FRAGMENT_START.len() <= b,
        _ => false,
    };
    let doc = if marked {
        std::borrow::Cow::Borrowed(doc)
    } else {
        std::borrow::Cow::Owned(format!(
            "<html><body>{FRAGMENT_START}{doc}{FRAGMENT_END}</body></html>"
        ))
    };
    let head = |a: usize, b: usize, c: usize, d: usize| {
        format!(
            "Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n"
        )
    };
    let head_len = head(0, 0, 0, 0).len();
    let start = doc
        .find(FRAGMENT_START)
        .map_or(0, |i| i + FRAGMENT_START.len());
    let end = doc.rfind(FRAGMENT_END).unwrap_or(doc.len());
    let mut out = head(
        head_len,
        head_len + doc.len(),
        head_len + start,
        head_len + end,
    )
    .into_bytes();
    out.extend_from_slice(doc.as_bytes());
    out.push(0);
    out
}

/// A `CF_DIBV5` block for straight-alpha RGBA pixels: a 124-byte header (32 bits a
/// pixel, uncompressed, sRGB, with the alpha mask named for the programs that
/// look at it), then the rows from the bottom one up, each pixel as blue, green,
/// red, alpha. Uncompressed (`BI_RGB`) on purpose: with `BI_BITFIELDS` programs
/// disagree on whether three more masks follow the header, and a picture read
/// the other way comes out shifted. Windows makes `CF_DIB` and `CF_BITMAP` from
/// this for the programs that ask for those.
pub(crate) fn dibv5(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let size = u64::from(width) * u64::from(height) * 4;
    if width == 0 || height == 0 || size > MAX_BITMAP_BYTES || rgba.len() as u64 != size {
        return Err("the picture is too big for the clipboard".into());
    }
    let mut out = Vec::with_capacity(124 + size as usize);
    let u = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    u(&mut out, 124); // bV5Size
    u(&mut out, width); // bV5Width
    u(&mut out, height); // bV5Height (positive: bottom row first)
    out.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    u(&mut out, 0); // bV5Compression: BI_RGB
    u(&mut out, size as u32); // bV5SizeImage
    u(&mut out, 0); // bV5XPelsPerMeter
    u(&mut out, 0); // bV5YPelsPerMeter
    u(&mut out, 0); // bV5ClrUsed
    u(&mut out, 0); // bV5ClrImportant
    u(&mut out, 0x00FF_0000); // bV5RedMask
    u(&mut out, 0x0000_FF00); // bV5GreenMask
    u(&mut out, 0x0000_00FF); // bV5BlueMask
    u(&mut out, 0xFF00_0000); // bV5AlphaMask
    u(&mut out, 0x7352_4742); // bV5CSType: LCS_sRGB
    out.extend_from_slice(&[0u8; 36]); // bV5Endpoints (unused with sRGB)
    u(&mut out, 0); // bV5GammaRed
    u(&mut out, 0); // bV5GammaGreen
    u(&mut out, 0); // bV5GammaBlue
    u(&mut out, 4); // bV5Intent: LCS_GM_IMAGES
    u(&mut out, 0); // bV5ProfileData
    u(&mut out, 0); // bV5ProfileSize
    u(&mut out, 0); // bV5Reserved
    debug_assert_eq!(out.len(), 124);
    let row = width as usize * 4;
    for y in (0..height as usize).rev() {
        for p in rgba[y * row..(y + 1) * row].as_chunks::<4>().0 {
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    Ok(out)
}

/// A `CF_HDROP` block: the 20-byte head (where the names start, wide names), then
/// each path with its end mark, and one more end mark after the last.
pub(crate) fn hdrop(paths: &[PathBuf]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    out.extend_from_slice(&[0u8; 8]); // pt
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for p in paths {
        for unit in p.as_os_str().encode_wide().chain([0]) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// The pixels of a bitmap the clipboard holds (any kind Windows knows), as
/// opaque RGBA: (width, height, pixels). A bitmap's fourth byte means nothing
/// in most programs' copies, so it is not read as see-through (a picture with
/// real transparency comes as PNG).
fn bitmap_pixels(bmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: plain GDI calls on a bitmap the clipboard owns (read while it is
    // open, never deleted here); the buffer has the size asked for.
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(bmp.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        ) == 0
        {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || (w as u64) * (h as u64) * 4 > MAX_BITMAP_BYTES {
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Negative: the top row first.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; w as usize * h as usize * 4];
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let lines = GetDIBits(
            dc,
            bmp,
            0,
            h as u32,
            Some(px.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        if lines != h {
            return None;
        }
        // Blue, green, red, unused becomes red, green, blue, opaque.
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        Some((w as u32, h as u32, px))
    }
}

/// A PNG's width and height, from its head.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let r = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .ok()?;
    let i = r.info();
    Some((i.width, i.height))
}

// ------------------------------------------------------------------ the thread

type Job = Box<dyn FnOnce(HWND) + Send>;
type WakeSlot = Arc<Mutex<Option<ClipWake>>>;

thread_local! {
    /// The clipboard thread's wake call, for its window.
    static WAKE: RefCell<Option<WakeSlot>> = const { RefCell::new(None) };
}

unsafe extern "system" fn clip_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        let wake = WAKE.with(|slot| slot.borrow().as_ref().and_then(|s| lock(s).clone()));
        if let Some(wake) = wake {
            wake();
        }
        return LRESULT(0);
    }
    // SAFETY: the default handling.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// The running clipboard thread.
struct ClipThread {
    jobs: mpsc::Sender<Job>,
    id: u32,
}

impl ClipThread {
    fn start(wake: WakeSlot) -> Option<ClipThread> {
        let (jobs, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        std::thread::Builder::new()
            .name("evani-clipboard".into())
            .spawn(move || clip_thread(wake, rx, ready_tx))
            .ok()?;
        let id = ready_rx.recv_timeout(Duration::from_secs(10)).ok()??;
        Some(ClipThread { jobs, id })
    }

    fn nudge(&self) {
        // SAFETY: posting to the clipboard thread's queue.
        let _ = unsafe { PostThreadMessageW(self.id, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

fn clip_thread(wake: WakeSlot, jobs: mpsc::Receiver<Job>, ready: mpsc::Sender<Option<u32>>) {
    // SAFETY: OLE, a window class and a message-only window on this thread; all
    // undone below.
    let hwnd = unsafe {
        if OleInitialize(None).is_err() {
            let _ = ready.send(None);
            return;
        }
        let name = w!("EvaniLinkClipboard");
        let made = GetModuleHandleW(None).ok().and_then(|module| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(clip_proc),
                hInstance: module.into(),
                lpszClassName: name,
                ..Default::default()
            };
            // A second registration of the same name just fails.
            RegisterClassExW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                name,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            )
            .ok()
        });
        let Some(hwnd) = made else {
            OleUninitialize();
            let _ = ready.send(None);
            return;
        };
        if AddClipboardFormatListener(hwnd).is_err() {
            let _ = DestroyWindow(hwnd);
            OleUninitialize();
            let _ = ready.send(None);
            return;
        }
        hwnd
    };
    WAKE.with(|slot| *slot.borrow_mut() = Some(wake));
    // SAFETY: plain call.
    let _ = ready.send(Some(unsafe { GetCurrentThreadId() }));
    'run: loop {
        let mut msg = MSG::default();
        // SAFETY: this thread's message loop.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        loop {
            match jobs.try_recv() {
                Ok(job) => job(hwnd),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'run,
            }
        }
        // SAFETY: waits for a message (a clipboard change, or a job's nudge).
        unsafe {
            MsgWaitForMultipleObjects(None, false, 1000, QS_ALLINPUT);
        }
    }
    WAKE.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: what was made above, on the thread that made it.
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = DestroyWindow(hwnd);
        OleUninitialize();
    }
}

/// The clipboard, open for this thread's window; closed when dropped.
struct Opened;

impl Opened {
    fn new(hwnd: HWND) -> Option<Opened> {
        for _ in 0..OPEN_TRIES {
            // SAFETY: plain call; closed in `Drop`.
            if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
                return Some(Opened);
            }
            std::thread::sleep(OPEN_WAIT);
        }
        None
    }

    fn handle(&self, format: u32) -> Option<HANDLE> {
        // SAFETY: the clipboard is open (this value exists).
        unsafe { GetClipboardData(format) }.ok()
    }

    /// The bytes of a format held as a memory block, when there are at most `most`.
    fn bytes(&self, format: u32, most: usize) -> Option<Vec<u8>> {
        let h = self.handle(format)?;
        // SAFETY: a memory block the clipboard owns, read while it is open.
        unsafe { hglobal_bytes(HGLOBAL(h.0), most) }
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: opened in `new`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Puts `parts` on the clipboard in one go, in their order.
fn put(hwnd: HWND, parts: Vec<(u32, Vec<u8>)>) -> Result<(), String> {
    let _open = Opened::new(hwnd).ok_or("another program is holding the clipboard")?;
    // SAFETY: the clipboard is open for our window; each block belongs to the
    // clipboard once it is set, and is freed here when it isn't taken.
    unsafe {
        EmptyClipboard().map_err(|e| e.to_string())?;
        for (format, bytes) in parts {
            let h = hglobal_of(&bytes).map_err(|e| e.to_string())?;
            if let Err(e) = SetClipboardData(format, Some(HANDLE(h.0))) {
                let _ = GlobalFree(Some(h));
                return Err(e.to_string());
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ the store

/// The formats this clipboard works with, and where spooled files go.
struct Core {
    mark: u32,
    html: u32,
    rtf: u32,
    png: u32,
    descriptor: u32,
    effect: u32,
    /// "Don't keep or pass on this copy", said by a format being there at all.
    private_marks: [u32; 2],
    /// The same, said by a number: 0 asks for it ([`says_keep_private`]).
    private_numbers: [u32; 2],
    spool: Mutex<PathBuf>,
}

impl Core {
    /// Windows gave no number to one of the "keep this private" formats (it
    /// can't name any more formats): whether a copy is private can't be told.
    fn unknown_marks(&self) -> bool {
        self.private_marks
            .iter()
            .chain(&self.private_numbers)
            .any(|f| *f == 0)
    }

    /// Whether the program that copied asked for this copy not to be kept or
    /// passed on (see the module's "Private copies"). Asked with the clipboard
    /// open, before anything of the copy is read under that same open. A number
    /// that can't be read counts as asking.
    fn kept_private(&self, open: &Opened) -> bool {
        if self.private_marks.iter().any(|f| available(*f)) {
            return true;
        }
        self.private_numbers
            .iter()
            .filter(|f| available(**f))
            .any(|f| open.bytes(*f, 64).is_none_or(|b| says_keep_private(&b)))
    }

    fn mark_part(&self, hash: [u8; 32]) -> (u32, Vec<u8>) {
        let mut b = MARK_MAGIC.to_vec();
        b.extend_from_slice(&hash);
        (self.mark, b)
    }

    /// What `content` is on the clipboard: the mark first, so that even a write
    /// that fails half way is known as this computer's own.
    fn parts_of(&self, content: &ClipContent) -> Result<Vec<(u32, Vec<u8>)>, String> {
        let mut v = vec![self.mark_part(content.hash())];
        match content {
            ClipContent::Text(t) => v.push((u32::from(CF_UNICODETEXT.0), wide_bytes(t))),
            ClipContent::Rich { text, html, rtf } => {
                if !text.is_empty() {
                    v.push((u32::from(CF_UNICODETEXT.0), wide_bytes(text)));
                }
                if let Some(h) = html {
                    v.push((self.html, html_to_clipboard(h)));
                }
                if let Some(r) = rtf {
                    let mut b = r.clone();
                    b.push(0);
                    v.push((self.rtf, b));
                }
            }
            ClipContent::Png { png, .. } => {
                let (w, h, rgba) = decode_png(png)?;
                v.push((self.png, png.clone()));
                v.push((u32::from(CF_DIBV5.0), dibv5(w, h, &rgba)?));
            }
            ClipContent::Files(paths) => {
                v.push((u32::from(CF_HDROP.0), hdrop(paths)));
                v.push((self.effect, DROPEFFECT_COPY.0.to_le_bytes().to_vec()));
            }
        }
        Ok(v)
    }

    /// A folder of its own for one copy's files; older ones are removed.
    fn new_spool_dir(&self) -> PathBuf {
        let base = lock(&self.spool).clone();
        if let Ok(rd) = std::fs::read_dir(&base) {
            for e in rd.flatten() {
                let old = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > SPOOL_KEPT);
                if old {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let mut b = [0u8; 8];
        let _ = getrandom::fill(&mut b);
        base.join(format!("{:016x}", u64::from_le_bytes(b)))
    }

    /// On the clipboard thread: what is on the clipboard now.
    fn read_now(&self, hwnd: HWND) -> ClipRead {
        self.look(hwnd, true)
    }

    /// One look at the clipboard. It is opened once and stays open from the
    /// question "is this copy private?" until everything of the copy is read.
    /// While it is open no other program can change it, and a program that is in
    /// the middle of putting a copy there still holds it, so the open waits until
    /// that copy is whole. What is asked about is therefore what is read.
    ///
    /// `spool`: files a program hands out one by one are saved (the one read
    /// that needs the clipboard closed; see [`Core::virtual_files`]).
    fn look(&self, hwnd: HWND, spool: bool) -> ClipRead {
        let Some(open) = Opened::new(hwnd) else {
            // Another program keeps hold of the clipboard: nothing can be asked
            // of this copy, so nothing of it is read.
            return ClipRead::Nothing(None);
        };
        if available(self.mark) {
            return ClipRead::Ours;
        }
        // SAFETY: plain call.
        if unsafe { CountClipboardFormats() } == 0 {
            return ClipRead::Nothing(None);
        }
        // A copy its program wants kept private (a password): none of it is read.
        if self.unknown_marks() {
            return ClipRead::Nothing(Some(WHY_CANT_TELL.into()));
        }
        if self.kept_private(&open) {
            return ClipRead::Nothing(Some(WHY_PRIVATE.into()));
        }
        // Files, as paths on a disk.
        if available(u32::from(CF_HDROP.0)) {
            let paths = open
                .handle(u32::from(CF_HDROP.0))
                .map(hdrop_paths)
                .unwrap_or_default();
            if !paths.is_empty() {
                return ClipRead::Content(ClipContent::Files(paths));
            }
        } else if spool && available(self.descriptor) {
            // Files a program hands out one by one: saved first. Windows reads
            // them itself and needs the clipboard closed for it, so the change
            // number says afterwards whether it was still this copy.
            let checked = super::windows::clipboard_sequence();
            drop(open);
            return match self.virtual_files(checked) {
                Spooled::Files(paths) => ClipRead::Content(ClipContent::Files(paths)),
                Spooled::Refused(why) => ClipRead::Nothing(Some(why)),
                // Another copy by now: the next look is at that one.
                Spooled::Changed => ClipRead::Nothing(None),
                // None after all: the other kinds, in a look of their own.
                Spooled::None => self.look(hwnd, false),
            };
        }
        // Text, with its formatting when the program gave it.
        if available(u32::from(CF_UNICODETEXT.0)) {
            let text = open
                .bytes(u32::from(CF_UNICODETEXT.0), MAX_TEXT_BLOCK)
                .map(|b| text_of(&b))
                .unwrap_or_default();
            if !text.is_empty() {
                let (html, rtf) = if text.len() <= RICH_TEXT_LIMIT {
                    (self.html_now(&open), self.rtf_now(&open))
                } else {
                    (None, None)
                };
                return ClipRead::Content(ClipContent::rich(text, html, rtf));
            }
        }
        // A picture, or formatting alone (part of a web page with no plain
        // text): taken now, and made into what travels once the clipboard is
        // closed again (a big picture takes a while, and other programs wait).
        let picture = self.picture_raw(&open);
        let html = self.html_now(&open);
        drop(open);
        if let Some(picture) = picture.and_then(picture_of) {
            return ClipRead::Content(picture);
        }
        if let Some(html) = html {
            return ClipRead::Content(ClipContent::rich(String::new(), Some(html), None));
        }
        ClipRead::Nothing(Some(WHY_UNKNOWN.into()))
    }

    fn html_now(&self, open: &Opened) -> Option<String> {
        if !available(self.html) {
            return None;
        }
        let bytes = open.bytes(self.html, clip::MAX_RICH_PART as usize + 4096)?;
        html_from_clipboard(&bytes).filter(|h| h.len() as u64 <= clip::MAX_RICH_PART)
    }

    fn rtf_now(&self, open: &Opened) -> Option<Vec<u8>> {
        if !available(self.rtf) {
            return None;
        }
        let mut bytes = open.bytes(self.rtf, clip::MAX_RICH_PART as usize + 1)?;
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        (!bytes.is_empty() && bytes.len() as u64 <= clip::MAX_RICH_PART).then_some(bytes)
    }

    /// A picture as it is on the open clipboard: the PNG a program gave, as it
    /// is; else its bitmap's pixels ([`picture_of`] makes the PNG).
    fn picture_raw(&self, open: &Opened) -> Option<RawPicture> {
        if available(self.png)
            && let Some(png) = open.bytes(self.png, clip::MAX_PNG as usize)
            && png_size(&png).is_some()
        {
            return Some(RawPicture::Png(png));
        }
        // A bitmap of any kind: Windows hands every one of them out as
        // `CF_BITMAP` too, and GDI gives its pixels.
        if !available(u32::from(CF_BITMAP.0)) {
            return None;
        }
        let h = open.handle(u32::from(CF_BITMAP.0))?;
        let (width, height, rgba) = bitmap_pixels(HBITMAP(h.0))?;
        Some(RawPicture::Pixels(width, height, rgba))
    }

    /// Files a program hands out one by one, saved into a folder of their own.
    ///
    /// Windows reads them from the clipboard itself, so the clipboard is closed
    /// by now. `checked` is the clipboard's change number from when this copy was
    /// looked at (open, and not private). The files count only if that number
    /// never moved: it is asked again once Windows has the copy in hand, and once
    /// more when everything is saved. If it moved, another copy came in between
    /// (a private one, perhaps) and nothing that was saved is kept.
    fn virtual_files(&self, checked: u64) -> Spooled {
        self.virtual_files_if(|| super::windows::clipboard_sequence() != checked)
    }

    /// [`Core::virtual_files`], with `moved` saying whether the clipboard has
    /// changed since it was looked at.
    fn virtual_files_if(&self, moved: impl Fn() -> bool) -> Spooled {
        // SAFETY: OLE is up on this thread.
        let Ok(data) = (unsafe { OleGetClipboard() }) else {
            return Spooled::None;
        };
        if moved() {
            return Spooled::Changed;
        }
        let dir = self.new_spool_dir();
        let got = spool_virtual_files(&data, &dir, clip::MAX_SPOOL_BYTES, clip::SPOOL_WAIT);
        drop(data);
        if moved() {
            let _ = std::fs::remove_dir_all(&dir);
            return Spooled::Changed;
        }
        match got {
            Ok(Some(paths)) => Spooled::Files(paths),
            Ok(None) => Spooled::None,
            Err(why) => {
                let _ = std::fs::remove_dir_all(&dir);
                Spooled::Refused(why)
            }
        }
    }
}

/// The paths of a `CF_HDROP` block (read while the clipboard is open).
fn hdrop_paths(h: HANDLE) -> Vec<PathBuf> {
    let hdrop = HDROP(h.0);
    let mut out = Vec::new();
    // SAFETY: a file list the clipboard owns, read while it is open.
    unsafe {
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..n.min(clip::MAX_FILES as u32 + 1) {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
            if got > 0 {
                out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
            }
        }
    }
    out
}

/// A file promise on the clipboard, and the thread that serves it.
struct Promised {
    stop: Arc<AtomicBool>,
    thread: u32,
    done: mpsc::Receiver<()>,
}

/// This computer's clipboard on Windows.
pub struct WinClipboard {
    core: Arc<Core>,
    wake: WakeSlot,
    thread: Mutex<Option<ClipThread>>,
    promised: Mutex<Option<Promised>>,
}

impl Default for WinClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for WinClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinClipboard").finish()
    }
}

impl WinClipboard {
    pub fn new() -> WinClipboard {
        let mut b = [0u8; 8];
        let _ = getrandom::fill(&mut b);
        // This service's own mark: another computer's (carried here by a remote
        // desktop program, say) or an earlier run's is not ours.
        let mark = HSTRING::from(format!(
            "Evani.Link Clipboard Mark {:016x}",
            u64::from_le_bytes(b)
        ));
        WinClipboard {
            core: Arc::new(Core {
                // SAFETY: plain call with a valid name.
                mark: unsafe { RegisterClipboardFormatW(&mark) },
                html: u32::from(format_id(w!("HTML Format"))),
                rtf: u32::from(format_id(w!("Rich Text Format"))),
                png: u32::from(format_id(w!("PNG"))),
                descriptor: u32::from(format_id(w!("FileGroupDescriptorW"))),
                effect: u32::from(format_id(w!("Preferred DropEffect"))),
                private_marks: [
                    u32::from(format_id(w!(
                        "ExcludeClipboardContentFromMonitorProcessing"
                    ))),
                    u32::from(format_id(w!("Clipboard Viewer Ignore"))),
                ],
                private_numbers: [
                    u32::from(format_id(w!("CanIncludeInClipboardHistory"))),
                    u32::from(format_id(w!("CanUploadToCloudClipboard"))),
                ],
                spool: Mutex::new(std::env::temp_dir().join("Evani.Link").join("copied")),
            }),
            wake: Arc::new(Mutex::new(None)),
            thread: Mutex::new(None),
            promised: Mutex::new(None),
        }
    }

    /// Runs `f` on the clipboard thread (started on first use) and waits up to
    /// `limit` for what it returns.
    fn run<T: Send + 'static>(
        &self,
        limit: Duration,
        f: impl FnOnce(HWND) -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        {
            let mut t = lock(&self.thread);
            if t.is_none() {
                *t = ClipThread::start(self.wake.clone());
            }
            let t = t.as_ref()?;
            t.jobs
                .send(Box::new(move |hwnd| {
                    let _ = tx.send(f(hwnd));
                }))
                .ok()?;
            t.nudge();
        }
        rx.recv_timeout(limit).ok()
    }

    /// Ends the thread serving the promise on the clipboard, if there is one.
    /// `take_back`: the promise comes off the clipboard too (when it is still
    /// what is there).
    fn end_promise(&self, take_back: bool) {
        let Some(p) = lock(&self.promised).take() else {
            return;
        };
        if !take_back {
            // Left to itself: it ends once the clipboard holds something else
            // and no program is pasting from it.
            return;
        }
        p.stop.store(true, Ordering::SeqCst);
        // SAFETY: posting to the promise thread's queue.
        let _ = unsafe { PostThreadMessageW(p.thread, WM_NULL, WPARAM(0), LPARAM(0)) };
        let _ = p.done.recv_timeout(Duration::from_secs(3));
    }

    /// Test use: these formats as they are, with no mark (what another program
    /// would put there).
    #[cfg(test)]
    fn put_raw(&self, parts: Vec<(u32, Vec<u8>)>) -> Result<(), String> {
        self.run(WRITE_LIMIT, move |hwnd| put(hwnd, parts))
            .unwrap_or_else(|| Err("the clipboard can't be reached".into()))
    }
}

impl Drop for WinClipboard {
    fn drop(&mut self) {
        self.end_promise(true);
        if let Some(t) = lock(&self.thread).take() {
            let id = t.id;
            drop(t);
            // SAFETY: wakes the clipboard thread so it sees its jobs are over.
            let _ = unsafe { PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0)) };
        }
    }
}

impl ClipboardStore for WinClipboard {
    fn change_count(&self) -> u64 {
        super::windows::clipboard_sequence()
    }

    fn read(&self) -> ClipRead {
        let core = self.core.clone();
        self.run(READ_LIMIT, move |hwnd| core.read_now(hwnd))
            .unwrap_or(ClipRead::Nothing(None))
    }

    fn write(&self, content: &ClipContent) -> Result<(), String> {
        let parts = self.core.parts_of(content)?;
        self.run(WRITE_LIMIT, move |hwnd| put(hwnd, parts))
            .unwrap_or_else(|| Err("the clipboard can't be reached".into()))
    }

    fn is_ours(&self) -> bool {
        available(self.core.mark)
    }

    fn watch(&self, wake: ClipWake) -> bool {
        *lock(&self.wake) = Some(wake);
        // The listener is the clipboard thread's window: make sure it runs.
        let up = self.run(WRITE_LIMIT, |_| ()).is_some();
        if !up {
            *lock(&self.wake) = None;
        }
        up
    }

    fn unwatch(&self) {
        *lock(&self.wake) = None;
    }

    fn set_spool(&self, dir: &Path) {
        *lock(&self.core.spool) = dir.to_path_buf();
    }

    fn promises(&self) -> bool {
        true
    }

    fn promise(&self, files: FilePromise) -> Result<(), String> {
        let FilePromise { list, open, used } = files;
        let mark = (self.core.mark as u16, MARK_MAGIC.to_vec());
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (set_tx, set_rx) = mpsc::channel::<Result<u32, String>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("evani-clipboard-files".into())
            .spawn(move || {
                // A pasting program waits for this thread's answers (link-qos).
                link_qos::keep_thread_quick(link_qos::Role::Window);
                PROMISE_THREADS.fetch_add(1, Ordering::SeqCst);
                promise_thread(list, open, used, mark, stop2, set_tx);
                PROMISE_THREADS.fetch_sub(1, Ordering::SeqCst);
                let _ = done_tx.send(());
            })
            .map_err(|e| e.to_string())?;
        let thread = set_rx
            .recv_timeout(PROMISE_LIMIT)
            .map_err(|_| "the clipboard didn't take the files in time".to_string())??;
        // An earlier promise ends by itself now that this one replaced it.
        *lock(&self.promised) = Some(Promised {
            stop,
            thread,
            done: done_rx,
        });
        Ok(())
    }

    fn close(&self) {
        self.end_promise(true);
    }
}

/// Puts the promise on the clipboard and serves it: until the clipboard holds
/// something else and no program is pasting from it any more, or until `stop`.
fn promise_thread(
    list: crate::proto::DragList,
    open: drag::OpenFile,
    used: Arc<AtomicBool>,
    mark: (u16, Vec<u8>),
    stop: Arc<AtomicBool>,
    set: mpsc::Sender<Result<u32, String>>,
) {
    // SAFETY: OLE on this thread, undone at the end.
    if unsafe { OleInitialize(None) }.is_err() {
        let _ = set.send(Err("the clipboard couldn't be used for files".into()));
        return;
    }
    let (data, state): (IDataObject, PromiseState) = promise_object(list, open, used, vec![mark]);
    // SAFETY: OLE's clipboard call on this thread with our object.
    if let Err(e) = unsafe { OleSetClipboard(&data) } {
        drop(data);
        // SAFETY: matches OleInitialize.
        unsafe { OleUninitialize() };
        let _ = set.send(Err(format!("the clipboard didn't take the files ({e})")));
        return;
    }
    // SAFETY: plain call.
    let _ = set.send(Ok(unsafe { GetCurrentThreadId() }));
    let mut mine = Some(data);
    let mut replaced: Option<Instant> = None;
    loop {
        pump(100);
        if stop.load(Ordering::SeqCst) {
            if let Some(d) = mine.take() {
                // SAFETY: OLE calls on this thread with our object: off the
                // clipboard if it is still there, and cut from whoever holds it.
                unsafe {
                    if is_current(&d) {
                        let _ = OleSetClipboard(None::<&IDataObject>);
                    }
                    let _ = CoDisconnectObject(&d, None);
                }
            }
            break;
        }
        if mine.as_ref().is_some_and(|d| !is_current(d)) {
            // Something else was copied: a paste still going on reads to its end.
            mine = None;
            replaced = Some(Instant::now());
        }
        if let Some(at) = replaced {
            let free = state.released() && state.streams() == 0;
            let quiet = at.elapsed() > drag::COPY_IDLE && state.idle_for() > drag::COPY_IDLE;
            if free || quiet {
                break;
            }
        }
    }
    // SAFETY: matches OleInitialize.
    unsafe { OleUninitialize() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_html_format_block_is_built_and_read_back() {
        let doc =
            "<html><body><!--StartFragment--><b>bold</b> and plain<!--EndFragment--></body></html>";
        let block = html_to_clipboard(doc);
        let text = String::from_utf8(block.clone()).unwrap();
        assert!(text.starts_with("Version:0.9\r\nStartHTML:"));
        let head = &text[..text.find('<').unwrap()];
        let (sh, eh, sf, ef) = (
            html_head_number(head, "StartHTML:").unwrap(),
            html_head_number(head, "EndHTML:").unwrap(),
            html_head_number(head, "StartFragment:").unwrap(),
            html_head_number(head, "EndFragment:").unwrap(),
        );
        assert_eq!(&text[sh..eh], doc);
        assert_eq!(&text[sf..ef], "<b>bold</b> and plain");
        assert_eq!(block.last(), Some(&0));
        assert_eq!(html_from_clipboard(&block).as_deref(), Some(doc));
    }

    #[test]
    fn a_page_without_the_fragment_comments_is_wrapped_whole() {
        let block = html_to_clipboard("<i>caf\u{e9}</i>");
        let doc = html_from_clipboard(&block).unwrap();
        assert_eq!(
            doc,
            "<html><body><!--StartFragment--><i>caf\u{e9}</i><!--EndFragment--></body></html>"
        );
        // The places count bytes, not characters.
        let text = String::from_utf8(block).unwrap();
        let head = &text[..text.find('<').unwrap()];
        let sf = html_head_number(head, "StartFragment:").unwrap();
        let ef = html_head_number(head, "EndFragment:").unwrap();
        assert_eq!(&text.as_bytes()[sf..ef], "<i>caf\u{e9}</i>".as_bytes());
    }

    #[test]
    fn another_programs_html_block_is_read() {
        // What a browser puts there: a source address in the head too.
        let page = "<html>\r\n<body>\r\n<!--StartFragment--><a href=\"https://example.com\">link</a><!--EndFragment-->\r\n</body>\r\n</html>";
        let head_len = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\nSourceURL:https://example.com/page\r\n".len();
        let sf = head_len + page.find("<a ").unwrap();
        let ef = head_len + page.find("<!--EndFragment").unwrap();
        let block = format!(
            "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\nSourceURL:https://example.com/page\r\n{page}",
            head_len,
            head_len + page.len(),
            sf,
            ef
        );
        assert_eq!(html_from_clipboard(block.as_bytes()).as_deref(), Some(page));
        // Only the copied part is known (StartHTML is -1): it is wrapped.
        let only = "Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:0000000078\r\nEndFragment:0000000082\r\n....<b>x</b>bold";
        let at = only.find("bold").unwrap();
        let only = only
            .replace("0000000078", &format!("{at:010}"))
            .replace("0000000082", &format!("{:010}", at + 4));
        assert_eq!(
            html_from_clipboard(only.as_bytes()).as_deref(),
            Some("<html><body><!--StartFragment-->bold<!--EndFragment--></body></html>")
        );
        // Nonsense is no HTML at all.
        assert_eq!(html_from_clipboard(b"hello"), None);
        assert_eq!(
            html_from_clipboard(b"Version:0.9\r\nStartHTML:0000000900\r\nEndHTML:0000000100\r\n"),
            None
        );
    }

    #[test]
    fn text_and_file_lists_are_laid_out_as_windows_expects() {
        assert_eq!(wide_bytes("hi"), [b'h', 0, b'i', 0, 0, 0]);
        assert_eq!(
            text_of(&wide_bytes("caf\u{e9} \u{1F600}")),
            "caf\u{e9} \u{1F600}"
        );
        // Whatever follows the end mark in the block is not text.
        let mut b = wide_bytes("one");
        b.extend_from_slice(&wide_bytes("junk"));
        assert_eq!(text_of(&b), "one");
        let h = hdrop(&[PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b")]);
        assert_eq!(u32::from_le_bytes(h[..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(h[16..20].try_into().unwrap()), 1);
        let names: Vec<u16> = h[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        assert_eq!(String::from_utf16_lossy(&names), "C:\\a.txt\0C:\\b\0\0");
    }

    #[test]
    fn a_bitmap_block_holds_the_rows_bottom_up_as_bgra() {
        // Two pixels wide, two high: red, green / blue, half-clear white.
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, //
            0, 0, 255, 255, 255, 255, 255, 128,
        ];
        let b = dibv5(2, 2, &rgba).unwrap();
        assert_eq!(b.len(), 124 + 16);
        assert_eq!(u32::from_le_bytes(b[..4].try_into().unwrap()), 124);
        assert_eq!(i32::from_le_bytes(b[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(b[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(b[14..16].try_into().unwrap()), 32);
        // Uncompressed, with the alpha mask named.
        assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(b[52..56].try_into().unwrap()),
            0xFF00_0000
        );
        // The bottom row comes first: blue, then half-clear white.
        assert_eq!(&b[124..132], &[255, 0, 0, 255, 255, 255, 255, 128]);
        assert_eq!(&b[132..140], &[0, 0, 255, 255, 0, 255, 0, 255]);
        assert!(dibv5(0, 2, &[]).is_err());
        assert!(dibv5(2, 2, &rgba[..8]).is_err());
    }

    #[test]
    fn the_keep_private_number_is_read_safely() {
        // 0: don't keep or pass on. Only a clear 1 allows the copy.
        assert!(says_keep_private(&0u32.to_le_bytes()));
        assert!(!says_keep_private(&1u32.to_le_bytes()));
        // A number Windows doesn't define: kept private, to be safe.
        assert!(says_keep_private(&2u32.to_le_bytes()));
        assert!(says_keep_private(&u32::MAX.to_le_bytes()));
        assert!(says_keep_private(&0x0100_0000u32.to_le_bytes()));
        // Windows may hand out a longer block: the number is its first four bytes.
        assert!(says_keep_private(&[0, 0, 0, 0, 9, 9, 9, 9]));
        assert!(!says_keep_private(&[1, 0, 0, 0, 0, 0, 0, 0]));
        // Too short to be the number: kept private, to be safe.
        assert!(says_keep_private(&[]));
        assert!(says_keep_private(&[1]));
        assert!(says_keep_private(&[1, 0, 0]));
        // The reason is one fixed sentence that says so.
        assert!(WHY_PRIVATE.contains("kept private"));
    }

    #[test]
    fn a_format_windows_cant_name_means_private_copies_cant_be_told() {
        let core = |marks: [u32; 2], numbers: [u32; 2]| Core {
            mark: 1,
            html: 2,
            rtf: 3,
            png: 4,
            descriptor: 5,
            effect: 6,
            private_marks: marks,
            private_numbers: numbers,
            spool: Mutex::new(PathBuf::new()),
        };
        assert!(!core([10, 11], [12, 13]).unknown_marks());
        // 0 is what Windows answers when it can't name a format.
        for (marks, numbers) in [
            ([0, 11], [12, 13]),
            ([10, 0], [12, 13]),
            ([10, 11], [0, 13]),
            ([10, 11], [12, 0]),
        ] {
            assert!(core(marks, numbers).unknown_marks());
        }
        assert!(WHY_CANT_TELL.contains("stays on this computer"));
    }
}

/// The real clipboard, on a hidden desktop of another window station (see
/// `tests/support/hidden.rs`): never the owner's own clipboard.
#[cfg(test)]
pub(crate) mod real {
    use super::*;
    use crate::platform::hidden;
    use crate::platform::windows_drag::{drop_on_folder, real as drag_real};

    fn until(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + limit;
        while !f() {
            assert!(Instant::now() < end, "timed out: {what}");
            pump(20);
        }
    }

    /// What this computer writes carries its mark and is never read as a copy;
    /// what another program copies is read with its formatting.
    #[test]
    fn our_own_writes_are_marked_and_another_programs_copy_is_read() {
        hidden::run(
            concat!(
                module_path!(),
                "::our_own_writes_are_marked_and_another_programs_copy_is_read"
            ),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let other = WinClipboard::new();
                // Another program copies plain text.
                let before = agent.change_count();
                other
                    .write(&ClipContent::Text("typed in another program".into()))
                    .unwrap();
                assert!(agent.change_count() > before);
                assert!(!agent.is_ours());
                assert_eq!(
                    agent.read(),
                    ClipRead::Content(ClipContent::Text("typed in another program".into()))
                );
                // This computer puts formatted text there (taken from the other PC).
                let rich = ClipContent::Rich {
                    text: "bold and plain \u{e9}".into(),
                    html: Some(
                        "<html><body><!--StartFragment--><b>bold</b> and plain \u{e9}<!--EndFragment--></body></html>"
                            .into(),
                    ),
                    rtf: Some(br"{\rtf1\ansi {\b bold} and plain \'e9}".to_vec()),
                };
                agent.write(&rich).unwrap();
                assert!(agent.is_ours(), "the mark is there");
                assert_eq!(agent.read(), ClipRead::Ours);
                // Any other program reads all three forms.
                assert!(!other.is_ours());
                assert_eq!(other.read(), ClipRead::Content(rich));
                // Emptied: nothing, and nothing to say about it.
                other.put_raw(Vec::new()).unwrap();
                assert_eq!(agent.read(), ClipRead::Nothing(None));
                // A kind nobody carries: said so.
                let odd = u32::from(format_id(w!("Evani.Link Test Odd Format")));
                other.put_raw(vec![(odd, vec![1, 2, 3])]).unwrap();
                assert_eq!(agent.read(), ClipRead::Nothing(Some(WHY_UNKNOWN.into())));
            },
        );
    }

    /// What a program marks "don't keep or pass on" (a password manager's copy)
    /// is never read, whatever kind it is, and the reason holds nothing of it.
    #[test]
    fn a_copy_marked_private_is_never_read() {
        hidden::run(
            concat!(module_path!(), "::a_copy_marked_private_is_never_read"),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let other = WinClipboard::new();
                let secret = "hunter2 correct horse";
                let text = || (u32::from(CF_UNICODETEXT.0), wide_bytes(secret));
                let id = |name| u32::from(format_id(name));
                let no = || 0u32.to_le_bytes().to_vec();
                let yes = || 1u32.to_le_bytes().to_vec();
                let private = ClipRead::Nothing(Some(WHY_PRIVATE.into()));
                let read_whole = ClipRead::Content(ClipContent::Text(secret.into()));
                // Unmarked, the same copy is read (so the marks are what decide).
                other.put_raw(vec![text()]).unwrap();
                assert_eq!(agent.read(), read_whole);
                // A mark that says it by being there, whatever it holds.
                for name in [
                    w!("ExcludeClipboardContentFromMonitorProcessing"),
                    w!("Clipboard Viewer Ignore"),
                ] {
                    for held in [vec![0u8], yes()] {
                        other.put_raw(vec![text(), (id(name), held)]).unwrap();
                        assert!(!agent.is_ours());
                        assert_eq!(agent.read(), private);
                    }
                }
                // A number: 0 asks for it, 1 allows the copy.
                for name in [
                    w!("CanIncludeInClipboardHistory"),
                    w!("CanUploadToCloudClipboard"),
                ] {
                    other.put_raw(vec![text(), (id(name), no())]).unwrap();
                    assert_eq!(agent.read(), private);
                    other.put_raw(vec![text(), (id(name), yes())]).unwrap();
                    assert_eq!(agent.read(), read_whole);
                    // A number Windows doesn't define: kept private, to be safe.
                    let odd = 2u32.to_le_bytes().to_vec();
                    other.put_raw(vec![text(), (id(name), odd)]).unwrap();
                    assert_eq!(agent.read(), private);
                }
                // One "no" is enough, next to a "yes".
                other
                    .put_raw(vec![
                        text(),
                        (id(w!("CanIncludeInClipboardHistory")), yes()),
                        (id(w!("CanUploadToCloudClipboard")), no()),
                    ])
                    .unwrap();
                assert_eq!(agent.read(), private);
                // As a password manager copies: all three, before the text.
                other
                    .put_raw(vec![
                        (
                            id(w!("ExcludeClipboardContentFromMonitorProcessing")),
                            vec![0],
                        ),
                        (id(w!("CanIncludeInClipboardHistory")), no()),
                        (id(w!("CanUploadToCloudClipboard")), no()),
                        text(),
                    ])
                    .unwrap();
                assert_eq!(agent.read(), private);
                // Files marked so stay as well.
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("keys.txt");
                std::fs::write(&file, b"x").unwrap();
                other
                    .put_raw(vec![
                        (u32::from(CF_HDROP.0), hdrop(&[file])),
                        (id(w!("CanUploadToCloudClipboard")), no()),
                    ])
                    .unwrap();
                assert_eq!(agent.read(), private);
                // The reason is a fixed sentence: nothing of the copy is in it.
                assert!(!WHY_PRIVATE.contains("hunter2"));
                // The next ordinary copy is read as ever.
                other
                    .write(&ClipContent::Text("an ordinary copy".into()))
                    .unwrap();
                assert_eq!(
                    agent.read(),
                    ClipRead::Content(ClipContent::Text("an ordinary copy".into()))
                );
                // Should Windows ever be unable to name one of those formats, a
                // private copy can't be told from another: nothing is read at
                // all, and that is said.
                let c = &agent.core;
                let blind = WinClipboard {
                    core: Arc::new(Core {
                        mark: WinClipboard::new().core.mark,
                        html: c.html,
                        rtf: c.rtf,
                        png: c.png,
                        descriptor: c.descriptor,
                        effect: c.effect,
                        private_marks: [c.private_marks[0], 0],
                        private_numbers: c.private_numbers,
                        spool: Mutex::new(lock(&c.spool).clone()),
                    }),
                    wake: Arc::new(Mutex::new(None)),
                    thread: Mutex::new(None),
                    promised: Mutex::new(None),
                };
                assert_eq!(blind.read(), ClipRead::Nothing(Some(WHY_CANT_TELL.into())));
            },
        );
    }

    /// A program that is still writing its private copy (the text first, its
    /// marks after, in one go, as the `arboard` library of 1Password does) is
    /// waited for: a look that starts in between reads nothing of it.
    /// (The independent review's probe, 20 November 2026.)
    #[test]
    fn a_private_copy_still_being_written_is_never_read() {
        hidden::run(
            concat!(
                module_path!(),
                "::a_private_copy_still_being_written_is_never_read"
            ),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let writer = WinClipboard::new();
                writer.put_raw(Vec::new()).unwrap();
                let secret = "secret with its marks after the text";
                let text_bytes = wide_bytes(secret);
                let exclude = u32::from(format_id(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )));
                let (tx, rx) = mpsc::channel();
                let got = std::thread::scope(|s| {
                    s.spawn(|| {
                        writer.run(WRITE_LIMIT, move |hwnd| {
                            let open = Opened::new(hwnd).expect("open");
                            // SAFETY: the clipboard is open for this window; each
                            // block belongs to the clipboard once it is set.
                            unsafe {
                                EmptyClipboard().unwrap();
                                let h = hglobal_of(&text_bytes).unwrap();
                                SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(h.0)))
                                    .unwrap();
                            }
                            // The text is there, its marks not yet: now the look.
                            tx.send(()).unwrap();
                            std::thread::sleep(Duration::from_millis(120));
                            // SAFETY: as above.
                            unsafe {
                                let h = hglobal_of(&[0u8]).unwrap();
                                SetClipboardData(exclude, Some(HANDLE(h.0))).unwrap();
                            }
                            drop(open);
                        })
                    });
                    rx.recv().unwrap();
                    agent.read()
                });
                assert!(
                    matches!(got, ClipRead::Nothing(_)),
                    "a private copy was read while its program was still writing it: {got:?}"
                );
                assert_eq!(agent.read(), ClipRead::Nothing(Some(WHY_PRIVATE.into())));
            },
        );
    }

    /// A private copy that follows an ordinary one (its marks first, as KeePass
    /// writes it): a look that began while the ordinary copy was still there
    /// reads nothing of the private one. What is asked about is what is read.
    /// (The independent review's probe, 20 November 2026.)
    #[test]
    fn a_private_copy_that_replaces_the_copy_being_looked_at_is_never_read() {
        hidden::run(
            concat!(
                module_path!(),
                "::a_private_copy_that_replaces_the_copy_being_looked_at_is_never_read"
            ),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let writer = WinClipboard::new();
                writer
                    .put_raw(vec![(
                        u32::from(CF_UNICODETEXT.0),
                        wide_bytes("an ordinary copy before"),
                    )])
                    .unwrap();
                let secret = "secret with its marks first";
                let text_bytes = wide_bytes(secret);
                let id = |name| u32::from(format_id(name));
                let marks = vec![
                    (
                        id(w!("ExcludeClipboardContentFromMonitorProcessing")),
                        vec![0u8],
                    ),
                    (
                        id(w!("CanIncludeInClipboardHistory")),
                        0u32.to_le_bytes().to_vec(),
                    ),
                    (
                        id(w!("CanUploadToCloudClipboard")),
                        0u32.to_le_bytes().to_vec(),
                    ),
                ];
                let (tx, rx) = mpsc::channel();
                let got = std::thread::scope(|s| {
                    s.spawn(|| {
                        writer.run(WRITE_LIMIT, move |hwnd| {
                            let open = Opened::new(hwnd).expect("open");
                            // The ordinary copy is still there: now the look.
                            tx.send(()).unwrap();
                            std::thread::sleep(Duration::from_millis(60));
                            // SAFETY: the clipboard is open for this window; each
                            // block belongs to the clipboard once it is set.
                            unsafe {
                                EmptyClipboard().unwrap();
                                for (f, b) in marks {
                                    let h = hglobal_of(&b).unwrap();
                                    SetClipboardData(f, Some(HANDLE(h.0))).unwrap();
                                }
                                let h = hglobal_of(&text_bytes).unwrap();
                                SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(h.0)))
                                    .unwrap();
                            }
                            drop(open);
                        })
                    });
                    rx.recv().unwrap();
                    agent.read()
                });
                assert!(
                    matches!(got, ClipRead::Nothing(_)),
                    "a private copy was read (the look began at the copy before it): {got:?}"
                );
                assert_eq!(agent.read(), ClipRead::Nothing(Some(WHY_PRIVATE.into())));
            },
        );
    }

    /// The listener tells of a copy at once (no polling).
    #[test]
    fn a_copy_wakes_the_listener_at_once() {
        hidden::run(
            concat!(module_path!(), "::a_copy_wakes_the_listener_at_once"),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let other = WinClipboard::new();
                let (tx, rx) = mpsc::channel::<Instant>();
                let tx = Mutex::new(tx);
                assert!(agent.watch(Arc::new(move || {
                    let _ = lock(&tx).send(Instant::now());
                })));
                // Whatever was pending from before is not this copy.
                std::thread::sleep(Duration::from_millis(200));
                while rx.try_recv().is_ok() {}
                let copied = Instant::now();
                other
                    .write(&ClipContent::Text("copied now".into()))
                    .unwrap();
                let woke = rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("the listener was told within a second");
                println!("the listener woke {:?} after the copy", woke - copied);
                agent.unwatch();
                std::thread::sleep(Duration::from_millis(200));
                while rx.try_recv().is_ok() {}
                other
                    .write(&ClipContent::Text("not watched".into()))
                    .unwrap();
                assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
            },
        );
    }

    /// A picture arrives as PNG and as a bitmap for programs that only take
    /// bitmaps, and a bitmap another program copies is read.
    #[test]
    fn a_picture_round_trips_as_png_and_as_a_bitmap() {
        hidden::run(
            concat!(
                module_path!(),
                "::a_picture_round_trips_as_png_and_as_a_bitmap"
            ),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let other = WinClipboard::new();
                let (w, h) = (37u32, 21u32);
                let rgba: Vec<u8> = (0..w * h)
                    .flat_map(|i| [(i * 7) as u8, (i * 3) as u8, (i * 11) as u8, 255])
                    .collect();
                let png = encode_png(w, h, &rgba).unwrap();
                let picture = ClipContent::Png {
                    width: w,
                    height: h,
                    png,
                };
                agent.write(&picture).unwrap();
                assert!(agent.is_ours());
                // The PNG as it was sent (the same bytes, so the same hash).
                assert_eq!(other.read(), ClipRead::Content(picture));
                // Windows makes the plain bitmap forms from ours, and a program
                // that takes only those gets the same pixels.
                assert!(available(u32::from(CF_DIBV5.0)));
                assert!(available(8), "CF_DIB");
                assert!(available(u32::from(CF_BITMAP.0)));
                let seen = other
                    .run(WRITE_LIMIT, |hwnd| {
                        let open = Opened::new(hwnd)?;
                        let h = open.handle(u32::from(CF_BITMAP.0))?;
                        bitmap_pixels(HBITMAP(h.0))
                    })
                    .flatten()
                    .expect("the bitmap Windows made from ours");
                assert_eq!(seen, (w, h, rgba.clone()));
                // A program that copies only a bitmap (a screenshot tool).
                other
                    .put_raw(vec![(u32::from(CF_DIBV5.0), dibv5(w, h, &rgba).unwrap())])
                    .unwrap();
                let ClipRead::Content(ClipContent::Png { width, height, png }) = agent.read()
                else {
                    panic!("the bitmap wasn't read as a picture");
                };
                assert_eq!((width, height), (w, h));
                assert_eq!(decode_png(&png).unwrap(), (w, h, rgba));
            },
        );
    }

    /// Copied files are read as their paths, and staged files are put there as
    /// paths.
    #[test]
    fn copied_files_are_read_and_written_as_paths() {
        hidden::run(
            concat!(
                module_path!(),
                "::copied_files_are_read_and_written_as_paths"
            ),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let other = WinClipboard::new();
                let dir = tempfile::tempdir().unwrap();
                let a = dir.path().join("report \u{e9}.pdf");
                let b = dir.path().join("Photos");
                std::fs::write(&a, b"pdf").unwrap();
                std::fs::create_dir_all(&b).unwrap();
                let files = ClipContent::Files(vec![a, b]);
                other.write(&files).unwrap();
                assert_eq!(agent.read(), ClipRead::Content(files.clone()));
                agent.write(&files).unwrap();
                assert_eq!(agent.read(), ClipRead::Ours);
                assert_eq!(other.read(), ClipRead::Content(files));
            },
        );
    }

    fn promise_of(
        list: crate::proto::DragList,
        data: Vec<Option<Vec<u8>>>,
    ) -> (FilePromise, Arc<AtomicBool>) {
        let used = Arc::new(AtomicBool::new(false));
        (
            FilePromise {
                list,
                open: drag_real::opener(data),
                used: used.clone(),
            },
            used,
        )
    }

    const PASTE_INTO: &str = "EVANI_LINK_TEST_PASTE_INTO";
    const PASTE_SECS: &str = "EVANI_LINK_TEST_PASTE_SECS";

    /// Another program that pastes the clipboard into a folder.
    pub(crate) struct Paster {
        child: std::process::Child,
        done: PathBuf,
    }

    impl Paster {
        /// Stops the test if the other program has ended without pasting.
        pub(crate) fn still_pasting(&mut self) {
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!("the pasting program ended early ({status})");
            }
        }

        /// The paste is over: the other program ends.
        pub(crate) fn finish(mut self) {
            let _ = std::fs::write(&self.done, b"done");
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                match self.child.try_wait() {
                    Ok(Some(status)) => {
                        assert!(status.success(), "the pasting program failed ({status})");
                        return;
                    }
                    Ok(None) if Instant::now() < end => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    _ => {
                        let _ = self.child.kill();
                        panic!("the pasting program didn't end");
                    }
                }
            }
        }
    }

    /// Pastes what is on the clipboard into `dir` from another process, the way
    /// File Explorer does it: OLE's clipboard object handed to the folder's own
    /// drop target. That process is this test program again, on the same hidden
    /// desktop.
    pub(crate) fn paste_in_another_process(dir: &Path) -> Paster {
        paste_in_another_process_within(dir, Duration::from_secs(90))
    }

    /// [`paste_in_another_process`] for a paste that may take up to `limit`.
    pub(crate) fn paste_in_another_process_within(dir: &Path, limit: Duration) -> Paster {
        use std::os::windows::process::CommandExt;
        hidden::assert_hidden();
        let done = dir.with_extension("pasted");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "platform::windows_clip::real::the_other_program_pastes",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PASTE_INTO, dir)
            .env(PASTE_SECS, limit.as_secs().to_string())
            .stdin(std::process::Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .expect("the pasting program starts");
        Paster { child, done }
    }

    /// Not a test of its own: the other program of [`paste_in_another_process`].
    #[test]
    #[ignore = "a helper process of the clipboard tests"]
    fn the_other_program_pastes() {
        let Ok(dir) = std::env::var(PASTE_INTO) else {
            return;
        };
        hidden::assert_hidden();
        let dir = PathBuf::from(dir);
        let done = dir.with_extension("pasted");
        // SAFETY: OLE on this thread, and its calls with the clipboard's object.
        unsafe {
            OleInitialize(None).unwrap();
            let obj = OleGetClipboard().expect("the clipboard's object");
            let effect = drop_on_folder(&obj, &dir).expect("the folder takes the paste");
            println!("pasting program: effect {effect:?}");
            let secs = std::env::var(PASTE_SECS)
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(90);
            let end = Instant::now() + Duration::from_secs(secs);
            while !done.exists() && Instant::now() < end {
                pump(20);
            }
            drop(obj);
            OleUninitialize();
        }
        let _ = std::fs::remove_file(&done);
    }

    /// Files promised on the clipboard are pasted whole by the real shell (what
    /// Ctrl+V in File Explorer does), each read on demand; another service reads
    /// them as files a program hands out; and the promise comes off the clipboard
    /// when the service stops.
    #[test]
    fn promised_files_paste_into_a_real_folder_whole() {
        hidden::run(
            concat!(
                module_path!(),
                "::promised_files_paste_into_a_real_folder_whole"
            ),
            Duration::from_secs(120),
            || {
                let _turn = hidden::clipboard_turn();
                // SAFETY: OLE on this thread for the test.
                unsafe { OleInitialize(None) }.unwrap();
                let agent = WinClipboard::new();
                let (list, data) = drag_real::sample();
                let want = drag_real::expected(&list, &data);
                let (promise, used) = promise_of(list, data);
                let before = agent.change_count();
                agent.promise(promise).unwrap();
                assert!(agent.change_count() > before);
                assert!(agent.is_ours(), "the promise carries the mark");
                assert_eq!(agent.read(), ClipRead::Ours);
                assert!(available(agent.core.descriptor));
                assert!(
                    !available(u32::from(CF_HDROP.0)),
                    "no CF_HDROP in a promise: File Explorer would wait for it"
                );
                assert!(!used.load(Ordering::SeqCst));

                // Paste, from another program (as File Explorer is): the
                // clipboard's object goes to a real folder's drop target there,
                // and the shell copies the files.
                let dir = tempfile::tempdir().unwrap();
                let paster = paste_in_another_process(dir.path());
                let end = Instant::now() + Duration::from_secs(60);
                loop {
                    let got = drag_real::tree(dir.path());
                    let whole = got.len() == want.len()
                        && got
                            .iter()
                            .zip(&want)
                            .all(|((n, a), (m, b))| n == m && a.len() == b.len());
                    if whole {
                        break;
                    }
                    if Instant::now() >= end {
                        let have: Vec<(&str, usize)> =
                            got.iter().map(|(n, b)| (n.as_str(), b.len())).collect();
                        panic!(
                            "the shell never copied every file; in the folder: {have:?}; used: {}",
                            used.load(Ordering::SeqCst)
                        );
                    }
                    pump(20);
                }
                paster.finish();
                let got = drag_real::tree(dir.path());
                for ((name, a), (_, b)) in got.iter().zip(&want) {
                    assert_eq!(
                        blake3::hash(a),
                        blake3::hash(b),
                        "{name} differs from what was copied"
                    );
                }
                assert!(dir.path().join("Photos").join("2024").is_dir());
                assert!(used.load(Ordering::SeqCst), "the paste was noticed");

                // Another service (its own mark) sees files a program hands out
                // one by one, and saves them first.
                let other = WinClipboard::new();
                let spool = tempfile::tempdir().unwrap();
                other.set_spool(spool.path());
                let ClipRead::Content(ClipContent::Files(tops)) = other.read() else {
                    panic!("the virtual files weren't read");
                };
                let names: Vec<String> = tops
                    .iter()
                    .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                    .collect();
                assert_eq!(names, ["hello.txt", "Photos"]);
                let saved = tops[0].parent().unwrap();
                let got = drag_real::tree(saved);
                assert_eq!(got.len(), want.len());
                for ((name, a), (other_name, b)) in got.iter().zip(&want) {
                    assert_eq!(name, other_name);
                    assert_eq!(blake3::hash(a), blake3::hash(b), "{name} was saved wrong");
                }

                // Windows reads such files with the clipboard closed, so another
                // copy can come in meanwhile (a private one, perhaps). Had the
                // clipboard changed while they were being saved, nothing that
                // was saved would be kept.
                let folders = || std::fs::read_dir(spool.path()).unwrap().count();
                assert_eq!(folders(), 1);
                let core = other.core.clone();
                let asked = Arc::new(AtomicU32::new(0));
                let n = asked.clone();
                let dropped = other.run(READ_LIMIT, move |_| {
                    // Unchanged when Windows has the copy in hand; changed by
                    // the time everything is saved.
                    core.virtual_files_if(|| n.fetch_add(1, Ordering::SeqCst) > 0)
                });
                assert_eq!(dropped, Some(Spooled::Changed));
                assert_eq!(asked.load(Ordering::SeqCst), 2);
                assert_eq!(folders(), 1, "what was saved meanwhile is gone again");
                // Changed before Windows even had it in hand: nothing is saved.
                let core = other.core.clone();
                let stale = other.change_count() - 1;
                let dropped = other.run(READ_LIMIT, move |_| core.virtual_files(stale));
                assert_eq!(dropped, Some(Spooled::Changed));
                assert_eq!(folders(), 1);
                // And unchanged, they are saved as before.
                let core = other.core.clone();
                let now = other.change_count();
                let kept = other.run(READ_LIMIT, move |_| core.virtual_files(now));
                assert!(matches!(kept, Some(Spooled::Files(_))), "{kept:?}");
                assert_eq!(folders(), 2);

                // The service stops: the promise comes off the clipboard.
                agent.close();
                until("the promise is gone", Duration::from_secs(5), || {
                    !available(agent.core.descriptor)
                });
                assert!(!agent.is_ours());
                // SAFETY: matches OleInitialize.
                unsafe { OleUninitialize() };
            },
        );
    }

    /// A newer copy replaces the promise, and the thread that served it ends.
    #[test]
    fn a_newer_copy_ends_the_promise() {
        hidden::run(
            concat!(module_path!(), "::a_newer_copy_ends_the_promise"),
            Duration::from_secs(60),
            || {
                let _turn = hidden::clipboard_turn();
                let agent = WinClipboard::new();
                let other = WinClipboard::new();
                let (list, data) = drag_real::sample();
                let (promise, _used) = promise_of(list, data);
                agent.promise(promise).unwrap();
                assert_eq!(PROMISE_THREADS.load(Ordering::SeqCst), 1);
                other
                    .write(&ClipContent::Text("something else".into()))
                    .unwrap();
                until("the promise thread ended", Duration::from_secs(10), || {
                    PROMISE_THREADS.load(Ordering::SeqCst) == 0
                });
                assert_eq!(
                    agent.read(),
                    ClipRead::Content(ClipContent::Text("something else".into()))
                );
                // A second promise replaces a first with no stop in between.
                let (list, data) = drag_real::sample();
                let (first, _) = promise_of(list.clone(), data.clone());
                let (second, _) = promise_of(list, data);
                agent.promise(first).unwrap();
                agent.promise(second).unwrap();
                until(
                    "only the newer promise is served",
                    Duration::from_secs(10),
                    || PROMISE_THREADS.load(Ordering::SeqCst) == 1,
                );
                assert!(agent.is_ours());
                agent.close();
                until("no promise is left", Duration::from_secs(10), || {
                    PROMISE_THREADS.load(Ordering::SeqCst) == 0
                });
            },
        );
    }

    // ------------------------------------------ two computers, one real clipboard

    use crate::platform::System;
    use crate::platform::synthetic::{
        MemoryClipboard, RecordingSink, SyntheticDrag, SyntheticSource,
    };
    use crate::proto::Refuse;
    use crate::service::{BoxFut, Host, InputConfig, InputService, SentFiles, Use};
    use iroh::{
        Endpoint, EndpointAddr, EndpointId, RelayMode,
        endpoint::{Connection, PortmapperConfig, presets},
    };

    const ALPN: &[u8] = b"evani-link-input-test/1";

    /// One of two computers linked over a real connection on this PC. They are
    /// each other's paired, allowed computer, so nothing is ever asked.
    struct Linked {
        peer: EndpointId,
        conn: Mutex<Option<Connection>>,
        staging: PathBuf,
    }

    impl Host for Linked {
        fn check(&self, peer: &EndpointId, _what: Use) -> Result<(), (Refuse, String)> {
            if *peer == self.peer {
                Ok(())
            } else {
                Err((Refuse::NotPaired, "not paired".into()))
            }
        }
        fn connection(&self, peer: &EndpointId) -> Option<Connection> {
            if *peer != self.peer {
                return None;
            }
            lock(&self.conn).clone()
        }
        fn peer_name(&self, _peer: &EndpointId) -> String {
            "the other PC".into()
        }
        fn linked_peers(&self) -> Vec<EndpointId> {
            vec![self.peer]
        }
        // The transfer engine isn't part of these tests: copied files are read
        // through the link as they are pasted.
        fn send_files(
            &self,
            _peer: EndpointId,
            _offer: u64,
            _files: Vec<(String, PathBuf)>,
        ) -> BoxFut<'static, Result<SentFiles, String>> {
            Box::pin(async { Err("no transfer engine in this test".into()) })
        }
        fn expect_files(&self, _peer: EndpointId, _offer: u64, _dest: PathBuf) {}
        fn wait_files(
            &self,
            _peer: EndpointId,
            _offer: u64,
            _transfer: [u8; 16],
        ) -> BoxFut<'static, Result<Vec<PathBuf>, String>> {
            Box::pin(async { Err("no transfer engine in this test".into()) })
        }
        fn staging_dir(&self) -> PathBuf {
            self.staging.clone()
        }
    }

    async fn endpoint() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .portmapper_config(PortmapperConfig::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap())
            .unwrap()
            .bind()
            .await
            .unwrap()
    }

    fn serve(conn: Connection, svc: InputService) {
        tokio::spawn(async move {
            let peer = conn.remote_id();
            while let Ok((send, mut recv)) = conn.accept_bi().await {
                let mut k = [0u8; 1];
                if recv.read_exact(&mut k).await.is_err() {
                    continue;
                }
                assert_eq!(k[0], link_proto::StreamKind::Input as u8);
                svc.handle(peer, send, recv);
            }
        });
    }

    /// Two input services over a real connection on this PC, both sharing what
    /// they copy: `a` is the other computer (its clipboard is in memory, and it
    /// tells of a copy at once and takes copied files as a promise, as Windows
    /// does); `b` is this computer, on the real clipboard of the hidden desktop.
    struct Two {
        rt: tokio::runtime::Runtime,
        _eps: (Endpoint, Endpoint),
        _dir: tempfile::TempDir,
        a: InputService,
        a_clip: MemoryClipboard,
        b: InputService,
        b_clip: Arc<WinClipboard>,
    }

    /// These tests use a real clipboard: only ever the hidden desktop's, or the
    /// one of Windows Sandbox. Never the owner's.
    fn assert_not_the_owners_clipboard() {
        let sandbox = std::env::var("EVANI_LINK_SANDBOX_TEST").as_deref() == Ok("1")
            && std::env::var("USERNAME")
                .is_ok_and(|u| u.eq_ignore_ascii_case("WDAGUtilityAccount"));
        if !sandbox {
            hidden::assert_hidden();
        }
    }

    impl Two {
        fn new() -> Two {
            assert_not_the_owners_clipboard();
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let a_clip = MemoryClipboard::default();
            a_clip.listens.store(true, Ordering::SeqCst);
            a_clip.takes_promises.store(true, Ordering::SeqCst);
            let b_clip = Arc::new(WinClipboard::new());
            let side = |name: &str,
                        peer: EndpointId,
                        clipboard: Arc<dyn ClipboardStore>,
                        staging: PathBuf| {
                let screens = crate::Screens::single(1920, 1080);
                let host = Arc::new(Linked {
                    peer,
                    conn: Mutex::new(None),
                    staging,
                });
                let sys = System {
                    source: Arc::new(SyntheticSource::new(screens.clone())),
                    sink: Arc::new(RecordingSink::new(screens)),
                    clipboard,
                    drag: Arc::new(SyntheticDrag::default()),
                };
                let svc = InputService::new(InputConfig::new(name), sys, host.clone());
                (svc, host)
            };
            let (eps, a, b) = rt.block_on(async {
                let ea = endpoint().await;
                let eb = endpoint().await;
                let (a, ha) = side(
                    "Laptop",
                    eb.id(),
                    Arc::new(a_clip.clone()),
                    dir.path().join("a"),
                );
                let (b, hb) = side("Desk", ea.id(), b_clip.clone(), dir.path().join("b"));
                // B must be accepting while A connects.
                let eb2 = eb.clone();
                let accept =
                    tokio::spawn(async move { eb2.accept().await.unwrap().await.unwrap() });
                let mut to_b = EndpointAddr::new(eb.id());
                for s in eb.bound_sockets() {
                    to_b = to_b.with_ip_addr(s);
                }
                let ca = ea.connect(to_b, ALPN).await.unwrap();
                let cb = accept.await.unwrap();
                *lock(&ha.conn) = Some(ca.clone());
                *lock(&hb.conn) = Some(cb.clone());
                serve(ca, a.clone());
                serve(cb, b.clone());
                for s in [&a, &b] {
                    let mut c = s.config();
                    c.clipboard = true;
                    s.set_config(c);
                }
                ((ea, eb), a, b)
            });
            // The first look at each clipboard: what is there was copied before.
            std::thread::sleep(Duration::from_millis(500));
            Two {
                rt,
                _eps: eps,
                _dir: dir,
                a,
                a_clip,
                b,
                b_clip,
            }
        }

        /// Both services stop; this computer's promise comes off the clipboard.
        fn end(self) {
            {
                let _in = self.rt.enter();
                self.a.close();
                self.b.close();
            }
            let descriptor = self.b_clip.core.descriptor;
            until(
                "the promise is off the clipboard",
                Duration::from_secs(5),
                || !available(descriptor),
            );
            self.rt.shutdown_timeout(Duration::from_secs(2));
        }
    }

    /// Writes the sample files (see `windows_drag::real::sample`) into `dir`, as
    /// files on a disk. Returns what was copied (its top-level items) and what a
    /// folder they are pasted into should then hold.
    fn sample_on_disk(dir: &Path) -> (Vec<PathBuf>, Vec<(String, Vec<u8>)>) {
        let (list, data) = drag_real::sample();
        let want = drag_real::expected(&list, &data);
        for (it, d) in list.items.iter().zip(&data) {
            let to = it.path.iter().fold(dir.to_path_buf(), |p, c| p.join(c));
            match d {
                None => std::fs::create_dir_all(&to).unwrap(),
                Some(bytes) => {
                    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                    std::fs::write(&to, bytes).unwrap();
                }
            }
        }
        (vec![dir.join("hello.txt"), dir.join("Photos")], want)
    }

    /// Nobody has `path` open any more (the program writing it has finished).
    fn closed(path: &Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .is_ok()
    }

    /// Waits until the shell has pasted every file of `want` into `dir`, whole.
    /// `paster` is the other program doing it, when there is one.
    fn until_pasted(
        dir: &Path,
        want: &[(String, Vec<u8>)],
        limit: Duration,
        mut paster: Option<&mut Paster>,
    ) {
        let end = Instant::now() + limit;
        loop {
            if let Some(p) = paster.as_deref_mut() {
                p.still_pasting();
            }
            let got = drag_real::tree(dir);
            let whole = got.len() == want.len()
                && got
                    .iter()
                    .zip(want)
                    .all(|((n, a), (m, b))| n == m && a.len() == b.len())
                && want.iter().all(|(n, _)| closed(&dir.join(n)));
            if whole {
                return;
            }
            if Instant::now() >= end {
                let have: Vec<(&str, usize)> =
                    got.iter().map(|(n, b)| (n.as_str(), b.len())).collect();
                panic!("the shell never pasted every file; in the folder: {have:?}");
            }
            pump(20);
        }
    }

    /// The owner's report (19 November 2026), on the real Windows clipboard, both
    /// ways and with nothing asked: text is there to paste within a second, with
    /// its formatting; pictures arrive; files copied on the other computer are
    /// pasted whole by the real shell from another program; and files a program
    /// copies here can be pasted on the other computer.
    #[test]
    fn two_computers_share_what_is_copied_on_the_real_clipboard() {
        hidden::run(
            concat!(
                module_path!(),
                "::two_computers_share_what_is_copied_on_the_real_clipboard"
            ),
            Duration::from_secs(180),
            || {
                let _turn = hidden::clipboard_turn();
                // Another program on this computer: what the person copies and
                // pastes with (File Explorer, an editor).
                let program = WinClipboard::new();
                program.put_raw(Vec::new()).unwrap();
                let t = Two::new();
                let second = Duration::from_secs(1);

                // Text copied on the other computer: pasted here within a second.
                let text = ClipContent::Text("copied on the laptop \u{e9}".into());
                let copied = Instant::now();
                t.a_clip.copy(text.clone());
                until("the text is on this clipboard", second * 5, || {
                    !program.is_ours()
                        && t.b_clip.is_ours()
                        && program.read() == ClipRead::Content(text.clone())
                });
                println!("text from the other PC: here after {:?}", copied.elapsed());
                assert!(copied.elapsed() < second, "within a second");
                // What this computer put there is its own: never offered back.
                std::thread::sleep(Duration::from_millis(600));
                assert!(t.a.offers().is_empty(), "no echo");
                let a_copied = t.a.own_offer().map(|o| o.id);
                assert!(a_copied.is_some());

                // Text a program copies here: on the other computer within a second.
                let text = ClipContent::Text("typed on the desk PC".into());
                let copied = Instant::now();
                program.write(&text).unwrap();
                until(
                    "the text is on the other PC's clipboard",
                    second * 5,
                    || t.a_clip.content() == Some(text.clone()),
                );
                println!("text from this PC: there after {:?}", copied.elapsed());
                assert!(copied.elapsed() < second, "within a second");
                // What the other computer took is its own there: its last copy
                // is still the one it made itself.
                std::thread::sleep(Duration::from_millis(600));
                assert_eq!(t.a.own_offer().map(|o| o.id), a_copied, "no echo");

                // Formatted text arrives here with its HTML and RTF.
                let rich = ClipContent::Rich {
                    text: "bold and plain".into(),
                    html: Some(
                        "<html><body><!--StartFragment--><b>bold</b> and plain<!--EndFragment--></body></html>"
                            .into(),
                    ),
                    rtf: Some(br"{\rtf1\ansi {\b bold} and plain}".to_vec()),
                };
                t.a_clip.copy(rich.clone());
                until(
                    "the formatted text is on this clipboard",
                    second * 5,
                    || t.b_clip.is_ours() && program.read() == ClipRead::Content(rich.clone()),
                );

                // A picture each way (the same PNG, byte for byte).
                let (w, h) = (64u32, 40u32);
                let picture = |seed: u32| {
                    let rgba: Vec<u8> = (0..w * h)
                        .flat_map(|i| [(i * 5 + seed) as u8, (i * 3) as u8, (i * 7) as u8, 255])
                        .collect();
                    ClipContent::Png {
                        width: w,
                        height: h,
                        png: encode_png(w, h, &rgba).unwrap(),
                    }
                };
                let from_here = picture(1);
                program.write(&from_here).unwrap();
                until(
                    "the picture is on the other PC's clipboard",
                    second * 5,
                    || t.a_clip.content() == Some(from_here.clone()),
                );
                let from_there = picture(90);
                t.a_clip.copy(from_there.clone());
                until("the picture is on this clipboard", second * 5, || {
                    t.b_clip.is_ours() && program.read() == ClipRead::Content(from_there.clone())
                });
                assert!(available(u32::from(CF_BITMAP.0)), "and as a bitmap");

                // Files copied on the other computer: promised here at once (only
                // their names and sizes travel), then pasted whole by the real
                // shell from another program, each file read through the link.
                let there = tempfile::tempdir().unwrap();
                let (tops, want) = sample_on_disk(there.path());
                let from_here = t.a.offers().first().map(|(_, o)| o.id);
                let copied = Instant::now();
                t.a_clip.copy(ClipContent::Files(tops));
                let descriptor = t.b_clip.core.descriptor;
                until(
                    "the files are promised on this clipboard",
                    second * 5,
                    || t.b_clip.is_ours() && available(descriptor),
                );
                println!(
                    "files from the other PC: promised after {:?}",
                    copied.elapsed()
                );
                assert!(copied.elapsed() < second, "within a second");
                assert!(
                    !available(u32::from(CF_HDROP.0)),
                    "nothing is brought here yet"
                );
                let into = tempfile::tempdir().unwrap();
                let mut paster = paste_in_another_process(into.path());
                until_pasted(
                    into.path(),
                    &want,
                    Duration::from_secs(60),
                    Some(&mut paster),
                );
                paster.finish();
                for ((name, a), (_, b)) in drag_real::tree(into.path()).iter().zip(&want) {
                    assert_eq!(blake3::hash(a), blake3::hash(b), "{name} was pasted wrong");
                }
                assert!(into.path().join("Photos").join("2024").is_dir());
                assert_eq!(
                    t.a.offers().first().map(|(_, o)| o.id),
                    from_here,
                    "no echo"
                );

                // Files a program copies here (Ctrl+C in File Explorer): promised
                // on the other computer, and read from this disk when pasted there.
                let here = tempfile::tempdir().unwrap();
                let (tops, want) = sample_on_disk(here.path());
                program.write(&ClipContent::Files(tops)).unwrap();
                until("the files are promised on the other PC", second * 5, || {
                    t.a_clip.promised().is_some()
                });
                let into = tempfile::tempdir().unwrap();
                let pasted = t.a_clip.paste_promise_into(into.path());
                let bytes: u64 = want.iter().map(|(_, b)| b.len() as u64).sum();
                assert_eq!(pasted, Ok((want.len() as u32, bytes)));
                let got = drag_real::tree(into.path());
                assert_eq!(got.len(), want.len());
                for ((name, a), (other, b)) in got.iter().zip(&want) {
                    assert_eq!(name, other);
                    assert_eq!(blake3::hash(a), blake3::hash(b), "{name} was pasted wrong");
                }
                t.end();
            },
        );
    }

    /// A password manager's copy on this computer (marked "don't keep or pass
    /// on") never reaches the other one: nothing is offered, the other clipboard
    /// keeps what it held, and this computer says why with nothing of the copy.
    /// Ordinary copies go over before and after it.
    #[test]
    fn a_copy_marked_private_never_reaches_the_other_computer() {
        hidden::run(
            concat!(
                module_path!(),
                "::a_copy_marked_private_never_reaches_the_other_computer"
            ),
            Duration::from_secs(120),
            || {
                let _turn = hidden::clipboard_turn();
                let program = WinClipboard::new();
                program.put_raw(Vec::new()).unwrap();
                let t = Two::new();
                let second = Duration::from_secs(1);

                // An ordinary copy goes over: the two are sharing.
                let plain = ClipContent::Text("an ordinary copy".into());
                program.write(&plain).unwrap();
                until("the ordinary copy is on the other PC", second * 5, || {
                    t.a_clip.content() == Some(plain.clone())
                });
                let offered = t.b.own_offer().map(|o| o.id);
                assert!(offered.is_some());
                let seen_there = t.a.offers().first().map(|(_, o)| o.id);
                assert!(seen_there.is_some());

                // The password manager copies a password.
                let secret = "correct horse battery staple";
                let id = |name| u32::from(format_id(name));
                program
                    .put_raw(vec![
                        (u32::from(CF_UNICODETEXT.0), wide_bytes(secret)),
                        (
                            id(w!("ExcludeClipboardContentFromMonitorProcessing")),
                            vec![0],
                        ),
                        (
                            id(w!("CanIncludeInClipboardHistory")),
                            0u32.to_le_bytes().to_vec(),
                        ),
                        (
                            id(w!("CanUploadToCloudClipboard")),
                            0u32.to_le_bytes().to_vec(),
                        ),
                    ])
                    .unwrap();
                until(
                    "this computer says the copy was kept private",
                    second * 5,
                    || t.b.status().clip_why.as_deref() == Some(WHY_PRIVATE),
                );
                // Long enough for an offer to have gone over many times.
                std::thread::sleep(second * 2);
                assert_eq!(
                    t.a_clip.content(),
                    Some(plain.clone()),
                    "the other PC still holds what it held"
                );
                assert_eq!(
                    t.b.own_offer().map(|o| o.id),
                    offered,
                    "nothing new was offered"
                );
                assert_eq!(
                    t.a.offers().first().map(|(_, o)| o.id),
                    seen_there,
                    "the other PC was offered nothing new"
                );
                let status = t.b.status();
                for said in [status.clip_why, status.notice].into_iter().flatten() {
                    assert!(!said.contains("horse"), "nothing of the copy is said");
                }

                // The next ordinary copy goes over, and the reason is gone.
                let next = ClipContent::Text("copied after the password".into());
                program.write(&next).unwrap();
                until("the next copy is on the other PC", second * 5, || {
                    t.a_clip.content() == Some(next.clone())
                });
                until("the reason is gone", second * 5, || {
                    t.b.status().clip_why.is_none()
                });
                t.end();
            },
        );
    }

    /// The owner's report with real keys, inside Windows Sandbox (its own
    /// keyboard, mouse, clipboard and File Explorer): files copied on the other
    /// computer are pasted into a real File Explorer window with a real Ctrl+V,
    /// each file read through the link as File Explorer pastes it.
    #[test]
    #[ignore = "real input: only inside Windows Sandbox (scripts/sandbox-input-test.mjs)"]
    fn sandbox_files_copied_on_the_other_pc_paste_with_ctrl_v_in_file_explorer() {
        if !drag_real::in_sandbox() {
            return;
        }
        let t = Two::new();
        let there = tempfile::tempdir().unwrap();
        let (tops, want) = sample_on_disk(there.path());
        t.a_clip.copy(ClipContent::Files(tops));
        let descriptor = t.b_clip.core.descriptor;
        until(
            "the files are promised on this clipboard",
            Duration::from_secs(5),
            || t.b_clip.is_ours() && available(descriptor),
        );
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Evani paste test");
        std::fs::create_dir_all(&folder).unwrap();
        let (hwnd, rect) = drag_real::open_in_file_explorer(&folder);
        // A click in the files pane (right of the navigation pane, below the
        // toolbars) makes it the place the keys go to.
        drag_real::click_at(
            rect.left + (rect.right - rect.left) * 2 / 3,
            rect.top + (rect.bottom - rect.top) * 2 / 3,
        );
        std::thread::sleep(Duration::from_millis(600));
        drag_real::press_ctrl_v();
        until_pasted(&folder, &want, Duration::from_secs(90), None);
        for ((name, a), (_, b)) in drag_real::tree(&folder).iter().zip(&want) {
            assert_eq!(blake3::hash(a), blake3::hash(b), "{name} was pasted wrong");
        }
        assert!(folder.join("Photos").join("2024").is_dir());
        println!("File Explorer pasted every file with Ctrl+V");
        drag_real::close_window(hwnd);
        std::thread::sleep(Duration::from_millis(500));
        t.end();
    }

    /// Where the big test keeps its files: `EVANI_LINK_TEST_BIG_DIR`, else the
    /// temporary folder.
    fn big_dir() -> tempfile::TempDir {
        match std::env::var_os("EVANI_LINK_TEST_BIG_DIR") {
            Some(d) => {
                // Spelt the way Windows spells a path (the shell takes no other).
                let d: PathBuf = PathBuf::from(d).components().collect();
                std::fs::create_dir_all(&d).unwrap();
                tempfile::tempdir_in(d).unwrap()
            }
            None => tempfile::tempdir().unwrap(),
        }
    }

    /// The hash of a file, read piece by piece.
    fn hash_file(path: &Path) -> blake3::Hash {
        use std::io::Read;
        let mut f = std::fs::File::open(path).unwrap();
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 4 * 1024 * 1024];
        loop {
            let n = f.read(&mut buf).unwrap();
            if n == 0 {
                return hasher.finalize();
            }
            hasher.update(&buf[..n]);
        }
    }

    /// A file of more than 1 GiB copied on the other computer is pasted here whole
    /// by the real shell, read through the link as it is pasted: nothing is brought
    /// over first, and the hash at both ends is the same. Slow, and it needs about
    /// 2.1 GiB of disk (in `EVANI_LINK_TEST_BIG_DIR`, else the temporary folder):
    /// `cargo test -p link-input -- --ignored a_file_over_a_gigabyte`.
    #[test]
    #[ignore = "writes and copies more than 1 GiB: run by hand before a release"]
    fn a_file_over_a_gigabyte_is_pasted_whole() {
        hidden::run(
            concat!(module_path!(), "::a_file_over_a_gigabyte_is_pasted_whole"),
            Duration::from_secs(1500),
            || {
                use std::io::Write;
                let _turn = hidden::clipboard_turn();
                let program = WinClipboard::new();
                program.put_raw(Vec::new()).unwrap();
                let t = Two::new();
                let dir = big_dir();
                let there = dir.path().join("on the other PC");
                let into = dir.path().join("pasted here");
                std::fs::create_dir_all(&there).unwrap();
                std::fs::create_dir_all(&into).unwrap();
                // More than 1 GiB, and not a whole number of blocks.
                let len: u64 = (1 << 30) + 123_457;
                let file = there.join("film.bin");
                {
                    let mut out = std::fs::File::create(&file).unwrap();
                    let mut left = len;
                    let mut n = 0u8;
                    while left > 0 {
                        let block = drag_real::pattern(n, left.min(4 * 1024 * 1024) as usize);
                        out.write_all(&block).unwrap();
                        left -= block.len() as u64;
                        n = n.wrapping_add(1);
                    }
                }
                let want = hash_file(&file);
                t.a_clip.copy(ClipContent::Files(vec![file]));
                let descriptor = t.b_clip.core.descriptor;
                until(
                    "the file is promised on this clipboard",
                    Duration::from_secs(5),
                    || t.b_clip.is_ours() && available(descriptor),
                );
                assert!(
                    std::fs::read_dir(&into).unwrap().next().is_none(),
                    "nothing is brought here before the paste"
                );
                let started = Instant::now();
                let limit = Duration::from_secs(1200);
                let mut paster = paste_in_another_process_within(&into, limit);
                let pasted = into.join("film.bin");
                until("the file is pasted whole", limit, || {
                    paster.still_pasting();
                    pasted.metadata().is_ok_and(|m| m.len() == len) && closed(&pasted)
                });
                println!("{len} bytes pasted in {:?}", started.elapsed());
                paster.finish();
                assert_eq!(hash_file(&pasted), want, "the pasted file differs");
                t.end();
            },
        );
    }
}
