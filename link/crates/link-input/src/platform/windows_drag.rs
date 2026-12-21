//! Windows: file drags across the edge (see [`crate::drag`] for the design).
//!
//! Written for Evani.Link from Microsoft's documentation of OLE drag and drop
//! (`DoDragDrop`, `IDropSource`, `IDropTarget`, `RegisterDragDrop`) and the shell's
//! data transfer formats (`FileGroupDescriptorW`, `FileContents`,
//! `IDataObjectAsyncCapability`, `IDragSourceHelper`). No other project's code.
//!
//! - **Catcher** (the computer the files come from): a small solid topmost window
//!   that never takes the focus appears under the pointer at the edge, registered
//!   as a drop target on its own OLE thread. The drag passing over it shows its
//!   `CF_HDROP` file list; the window answers "no drop here", keeps the paths, and
//!   calls the drag off (Esc, then the left button let go).
//! - **Drop source** (the computer they go to): its own OLE thread puts a tiny
//!   window under the pointer, presses the left button on it (so nothing else gets
//!   clicked), hides it, and runs `DoDragDrop` with virtual files: a file group
//!   descriptor with sizes and progress UI, and one stream per file that reads from
//!   the link on demand. Copy only. A thread timer and a posted message keep the
//!   drag loop asking [`crate::drag::query_continue`]. After the drop it keeps
//!   serving the copying program until it says it is done (or goes quiet).
//! - **Drag image**: a click-through layer near the cursor shows the first
//!   picture or file icon. The shell's drag image remains a fallback. This follows the owner's file
//!   drag in his Deskflow fork (his commits 799b368e1 and 14bafcf23, files
//!   `DestSide.cpp` and `SourceSide.cpp` that he wrote), redone here in Rust; none of
//!   Deskflow's upstream (GPL) code is used.
//!
//! Proven reference: the owner's own file drag in his Deskflow fork (branch
//! `file-drag`, his commits c7213f391, ec8a416ed, a4ebfc634 and ea1d69ab0, tested on
//! two Windows 11 PCs; only files he added, none of upstream's). Ideas taken from it
//! and redone here: a failed read answers "cancelled" so the copy engine stops
//! quietly and removes its partial file; the right button cancels; a cancel wakes
//! the drag loop by posting to its capture window; the local drag ends by letting
//! the button go over the catcher (which takes nothing) instead of an Esc that the
//! program in front could see; the copy counts as done only when the program
//! reports an effect; and the drag start waits up to 5 s for its press.

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    mem::ManuallyDrop,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use ::windows::Win32::{
    Foundation::{
        COLORREF, CloseHandle, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
        DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, E_FAIL, E_NOTIMPL, E_POINTER, FILETIME,
        GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, OLE_E_ADVISENOTSUPPORTED, POINT, POINTL, RECT,
        S_FALSE, S_OK, SIZE, STG_E_INVALIDFUNCTION, WPARAM,
    },
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetMonitorInfoW, GetObjectW,
        HBITMAP, HBRUSH, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        ReleaseDC, SelectObject,
    },
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemAlloc, CoUninitialize, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink,
            IBindCtx, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA,
            ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATFLAG_NONAME,
            STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR,
            STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
        },
        DataExchange::RegisterClipboardFormatW,
        LibraryLoader::GetModuleHandleW,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{
            CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource,
            IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize,
            RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
        },
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenProcess,
            OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
            KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS,
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
            VIRTUAL_KEY, VK_LBUTTON, VK_RBUTTON,
        },
        Shell::{
            BHID_SFUIObject, CLSID_DragDropHelper, DSH_ALLOWDROPDESCRIPTIONTEXT, DragQueryFileW,
            FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME, FILEDESCRIPTORW,
            FILEGROUPDESCRIPTORW, HDROP, IDataObjectAsyncCapability,
            IDataObjectAsyncCapability_Impl, IDragSourceHelper, IDragSourceHelper2, IShellItem,
            IShellItemImageFactory, SHCreateItemFromParsingName, SHCreateStdEnumFmtEtc,
            SHDRAGIMAGE, SHGSI_ICON, SHGSI_LARGEICON, SHGetStockIconInfo, SHSTOCKICONINFO,
            SIID_DOCNOASSOC, SIID_FOLDER, SIIGBF_RESIZETOFIT,
        },
        WindowsAndMessaging::{
            CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
            DestroyWindow, DispatchMessageW, DrawIconEx, GA_ROOT, GetAncestor, GetCursorPos,
            GetSystemMetrics, GetWindowThreadProcessId, HWND_TOPMOST, KillTimer, MSG,
            MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT,
            RegisterClassExW, SM_SWAPBUTTON, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetTimer,
            SetWindowPos, ShowWindow, TranslateMessage, WM_LBUTTONDOWN, WM_NULL, WNDCLASSEXW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WindowFromPoint,
        },
    },
};
use ::windows::core::{BOOL, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, Ref, implement, w};

use super::INJECTED_MARK;
use crate::drag::{
    self, Catch, Continue, DragToken, DropEvent, DropStart, FileDrag, OpenFile, Pipe,
};
use crate::proto::{DragList, DragOutcome};
mod preview;

/// Side of the catcher window, in physical pixels.
const CATCHER_SIDE: i32 = 48;
/// Side of the window the drag on this computer starts from. The pointer is
/// usually moving when the press is sent, so the window reaches a few steps of it
/// in every direction.
const STARTER_SIDE: i32 = 96;
/// How long the starting press may take to reach that window.
const PRESS_WAIT: Duration = Duration::from_secs(5);
/// How often the drag loop is woken to look at the cancel mark.
const LOOP_TICK_MS: u32 = 100;

fn per_monitor_aware() {
    // SAFETY: plain call for this thread.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn send(inputs: &[INPUT]) {
    // SAFETY: valid INPUT structures with their size.
    unsafe {
        SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn mouse_input(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_MARK,
            },
        },
    }
}

fn key_input(scan: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: flags | KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: INJECTED_MARK,
            },
        },
    }
}

/// The primary (logical left) button is physically down.
pub fn primary_down() -> bool {
    // SAFETY: plain calls.
    unsafe {
        let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        let vk = if swapped { VK_RBUTTON } else { VK_LBUTTON };
        (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0
    }
}

fn cursor() -> Option<POINT> {
    let mut p = POINT::default();
    // SAFETY: valid out pointer.
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| p)
}

/// Pumps this thread's messages for up to `ms`.
pub(super) fn pump(ms: u32) {
    let end = Instant::now() + Duration::from_millis(ms as u64);
    loop {
        let mut msg = MSG::default();
        // SAFETY: a message loop on this thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        // SAFETY: waits for messages or the time.
        unsafe {
            MsgWaitForMultipleObjects(None, false, left.as_millis().min(50) as u32, QS_ALLINPUT);
        }
    }
}

/// Keep the edge clear of an opaque square during file detection. Alpha
/// zero would make a layered window miss OLE hit tests entirely.
pub(super) fn quiet_surface(hwnd: HWND) {
    use ::windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW,
        WS_EX_LAYERED,
    };
    // SAFETY: this window is ours and has not been shown yet.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
    }
}

/// Registers a window class once (per name) with a plain window procedure.
fn class(name: PCWSTR, brush: Option<HBRUSH>) -> bool {
    unsafe extern "system" fn proc_(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        // SAFETY: the default handling.
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    // SAFETY: plain calls; a second registration of the same name just fails.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return false;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: module.into(),
            lpszClassName: name,
            hbrBackground: brush.unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        true
    }
}

/// A topmost window that never takes the focus, `side` pixels square, centred on
/// `at` and kept on that monitor.
#[cfg(test)]
fn popup(name: PCWSTR, at: POINT, side: i32) -> Option<HWND> {
    popup_with(name, at, side, |_| {})
}

/// A non-activating popup with `before_show` run on the window before it is shown.
pub(super) fn popup_with(
    name: PCWSTR,
    at: POINT,
    side: i32,
    before_show: impl FnOnce(HWND),
) -> Option<HWND> {
    // SAFETY: plain calls.
    unsafe {
        let mon = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let r = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: at.x - side,
                top: at.y - side,
                right: at.x + side,
                bottom: at.y + side,
            }
        };
        let x = (at.x - side / 2).clamp(r.left, (r.right - side).max(r.left));
        let y = (at.y - side / 2).clamp(r.top, (r.bottom - side).max(r.top));
        let module = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            name,
            w!(""),
            WS_POPUP,
            x,
            y,
            side,
            side,
            None,
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        before_show(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, side, side, SWP_NOACTIVATE);
        Some(hwnd)
    }
}

// ------------------------------------------------------------------ the catcher

#[implement(IDropTarget)]
struct Catcher {
    got: Arc<Mutex<Option<Catch>>>,
    /// The drag here has left the catcher or dropped on it (it takes nothing).
    over: Arc<AtomicBool>,
    /// Where files handed out one by one are saved first.
    spool: PathBuf,
}

/// The bytes of a memory block a data object handed out.
///
/// # Safety
/// `h` must be a valid movable memory handle (or null).
pub(super) unsafe fn hglobal_bytes(h: HGLOBAL, most: usize) -> Option<Vec<u8>> {
    if h.is_invalid() {
        return None;
    }
    // SAFETY: the caller's handle; read while locked, within its size.
    unsafe {
        let n = GlobalSize(h);
        let p = GlobalLock(h);
        if p.is_null() {
            return None;
        }
        let out = (n <= most).then(|| std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec());
        let _ = GlobalUnlock(h);
        out
    }
}

/// One entry of a file group descriptor that came from another program.
struct Virtual {
    /// Its place below the folder it is saved in (cleaned parts).
    path: Vec<String>,
    folder: bool,
    /// Its size, when the program said.
    bytes: Option<u64>,
}

/// Reads another program's file group descriptor. Names are untrusted: every
/// part is cleaned, and `.` and `..` can't climb out.
fn parse_descriptor(bytes: &[u8]) -> Result<Vec<Virtual>, String> {
    let head = std::mem::offset_of!(FILEGROUPDESCRIPTORW, fgd);
    let one = std::mem::size_of::<FILEDESCRIPTORW>();
    let bad = || "The program gave a list of files that can't be read.".to_string();
    if bytes.len() < head {
        return Err(bad());
    }
    let count = u32::from_le_bytes(bytes[..4].try_into().map_err(|_| bad())?) as usize;
    if count == 0 || count > drag::MAX_ITEMS || bytes.len() < head + count * one {
        return Err(bad());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: `bytes` holds a whole descriptor at this place (checked above);
        // it is plain data, read unaligned.
        let fd = unsafe {
            std::ptr::read_unaligned(bytes.as_ptr().add(head + i * one).cast::<FILEDESCRIPTORW>())
        };
        let name = { fd.cFileName };
        let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..end]);
        let path: Vec<String> = name
            .split(['\\', '/'])
            .filter(|c| !c.is_empty() && *c != "." && *c != "..")
            .map(drag::clean_part)
            .collect();
        if path.is_empty() || path.len() > drag::MAX_DEPTH + 1 {
            return Err(bad());
        }
        let flags = { fd.dwFlags };
        let folder = flags & FD_ATTRIBUTES.0 as u32 != 0 && { fd.dwFileAttributes }
            & FILE_ATTRIBUTE_DIRECTORY.0
            != 0;
        let (high, low) = (fd.nFileSizeHigh, fd.nFileSizeLow);
        let bytes =
            (flags & FD_FILESIZE.0 as u32 != 0).then(|| (u64::from(high) << 32) | u64::from(low));
        out.push(Virtual {
            path,
            folder,
            bytes,
        });
    }
    Ok(out)
}

/// Files a program hands out one by one instead of as paths on a disk (a mail's
/// attachment, files inside a zip folder, a download from a browser): saved below
/// `dir`, so they can travel like any other files. `Ok(None)`: `data` holds no
/// such files. At most `most` bytes and about `wait` long; `Err` is the plain
/// sentence why not.
pub(crate) fn spool_virtual_files(
    data: &IDataObject,
    dir: &Path,
    most: u64,
    wait: Duration,
) -> Result<Option<Vec<PathBuf>>, String> {
    use std::io::Write;
    let too_big = || {
        format!(
            "Those files come straight out of a program, and together they are more than {} can be carried that way. Save them to a folder first, then copy or drag them from there.",
            crate::clip::size_text(most)
        )
    };
    let failed = |what: &str| {
        format!(
            "The program the files come from didn't hand them over ({what}). Save them to a folder first, then copy or drag them from there."
        )
    };
    let fmt = FORMATETC {
        cfFormat: format_id(w!("FileGroupDescriptorW")),
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: COM calls on a data object we were handed; every medium is released.
    let list = unsafe {
        if data.QueryGetData(&fmt) != S_OK {
            return Ok(None);
        }
        let Ok(mut medium) = data.GetData(&fmt) else {
            return Ok(None);
        };
        let bytes = hglobal_bytes(medium.u.hGlobal, 64 * 1024 * 1024);
        ReleaseStgMedium(&mut medium);
        parse_descriptor(&bytes.ok_or_else(|| failed("no list"))?)?
    };
    let known: u64 = list
        .iter()
        .filter_map(|v| v.bytes)
        .fold(0, u64::saturating_add);
    if known > most {
        return Err(too_big());
    }
    let start = Instant::now();
    let mut total: u64 = 0;
    let mut tops: Vec<PathBuf> = Vec::new();
    let cf_contents = format_id(w!("FileContents"));
    std::fs::create_dir_all(dir).map_err(|e| failed(&e.to_string()))?;
    for (i, v) in list.iter().enumerate() {
        let to = v.path.iter().fold(dir.to_path_buf(), |p, c| p.join(c));
        let top = dir.join(&v.path[0]);
        if !tops.contains(&top) {
            tops.push(top);
        }
        if v.folder {
            std::fs::create_dir_all(&to).map_err(|e| failed(&e.to_string()))?;
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| failed(&e.to_string()))?;
        }
        let fmt = FORMATETC {
            cfFormat: cf_contents,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: i as i32,
            tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32,
        };
        let mut out = std::fs::File::create(&to).map_err(|e| failed(&e.to_string()))?;
        // SAFETY: COM calls on the handed data object and its stream; the medium
        // is released on every path.
        unsafe {
            let mut medium = data
                .GetData(&fmt)
                .map_err(|_| failed("a file was missing"))?;
            let r = (|| -> Result<(), String> {
                if medium.tymed == TYMED_ISTREAM.0 as u32 {
                    let stream = (*medium.u.pstm)
                        .clone()
                        .ok_or_else(|| failed("no stream"))?;
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        let mut n = 0u32;
                        let hr =
                            stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n));
                        if hr.is_err() {
                            return Err(failed("reading stopped"));
                        }
                        if n == 0 {
                            return Ok(());
                        }
                        total += u64::from(n);
                        if total > most {
                            return Err(too_big());
                        }
                        if start.elapsed() > wait {
                            return Err(failed("it took too long"));
                        }
                        out.write_all(&buf[..n as usize])
                            .map_err(|e| failed(&e.to_string()))?;
                    }
                } else if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                    let left = usize::try_from(most - total).unwrap_or(usize::MAX);
                    let mut bytes = hglobal_bytes(medium.u.hGlobal, left).ok_or_else(too_big)?;
                    // The block may be bigger than the file it holds.
                    if let Some(size) = v.bytes
                        && (size as usize) < bytes.len()
                    {
                        bytes.truncate(size as usize);
                    }
                    total += bytes.len() as u64;
                    out.write_all(&bytes).map_err(|e| failed(&e.to_string()))
                } else {
                    Err(failed("a kind of file this can't read"))
                }
            })();
            ReleaseStgMedium(&mut medium);
            r?;
        }
    }
    Ok((!tops.is_empty()).then_some(tops))
}

pub(super) fn files_of(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: COM calls on a data object we were handed; the medium is released.
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let hdrop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        let mut out = Vec::new();
        for i in 0..n.min(drag::MAX_ITEMS as u32) {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
            if got > 0 {
                out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
            }
        }
        ReleaseStgMedium(&mut medium);
        (!out.is_empty()).then_some(out)
    }
}

#[derive(Clone, Copy)]
enum AddressFormat {
    Wide,
    Mozilla,
    Narrow,
    UriList,
}

fn web_payload(bytes: &[u8], format: AddressFormat) -> Option<String> {
    use AddressFormat::*;
    let text = match format {
        Wide | Mozilla => {
            let units: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes(*p))
                .take_while(|&n| n != 0)
                .collect();
            String::from_utf16(&units).ok()?
        }
        Narrow | UriList => {
            let bytes = bytes.split(|&v| v == 0).next()?;
            if matches!(format, Narrow) && !bytes.is_ascii() {
                return None;
            }
            std::str::from_utf8(bytes).ok()?.to_owned()
        }
    };
    let address = match format {
        // The second line of a Firefox URL is the title, never an address.
        Mozilla => text.lines().next()?,
        UriList => {
            let mut urls = text
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#'));
            let url = urls.next()?;
            if urls.next().is_some() {
                return None;
            }
            url
        }
        _ => &text,
    };
    crate::website::checked(address)
}

fn website_of(data: &IDataObject) -> Option<String> {
    // Read only explicitly advertised web drag formats, never generic text.
    for (name, kind) in [
        (w!("UniformResourceLocatorW"), AddressFormat::Wide),
        (w!("text/x-moz-url"), AddressFormat::Mozilla),
        (w!("text/uri-list"), AddressFormat::UriList),
        (w!("UniformResourceLocator"), AddressFormat::Narrow),
    ] {
        let fmt = FORMATETC {
            cfFormat: format_id(name),
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: the drag owns this medium until ReleaseStgMedium.
        let bytes = unsafe {
            let Ok(mut medium) = data.GetData(&fmt) else {
                continue;
            };
            let bytes = hglobal_bytes(medium.u.hGlobal, 32768);
            ReleaseStgMedium(&mut medium);
            bytes
        };
        let Some(bytes) = bytes else {
            continue;
        };
        if let Some(value) = web_payload(&bytes, kind) {
            return Some(value);
        }
    }
    None
}

#[test]
fn web_formats_carry_a_single_url_and_leave_titles_behind() {
    use AddressFormat::*;
    let site = "https://example.org/a%20b?x=1&z=2#page";
    let wide = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    for (bytes, kind) in [
        (wide(&format!("{site}\0")), Wide),
        (wide(&format!("{site}\r\nTab title\0")), Mozilla),
        (format!("# title\r\n{site}\r\n").into_bytes(), UriList),
        (format!("{site}\0").into_bytes(), Narrow),
    ] {
        assert_eq!(web_payload(&bytes, kind).as_deref(), Some(site));
    }
    assert!(web_payload(b"https://example.org/a\nhttps://example.org/b", UriList).is_none());
    assert!(web_payload(b"file:///private", Narrow).is_none());
    assert!(web_payload(&wide("javascript:none\nTitle"), Mozilla).is_none());
    assert!(web_payload(&wide("https://name:secret@example.org"), Wide).is_none());
}

impl IDropTarget_Impl for Catcher_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let already = self.got.lock().unwrap_or_else(|p| p.into_inner()).is_some();
        if let Some(d) = pdataobj.as_ref()
            && !already
        {
            // Paths on a disk; else files the program hands out one by one, saved
            // first (the drag waits here for that).
            let found = match files_of(d) {
                Some(paths) => Some(Catch::Files(paths)),
                None if let Some(url) = website_of(d) => Some(Catch::Website(url)),
                None => match spool_virtual_files(
                    d,
                    &self.spool,
                    crate::clip::MAX_DRAG_SPOOL_BYTES,
                    crate::clip::DRAG_SPOOL_WAIT,
                ) {
                    Ok(Some(paths)) => Some(Catch::Files(paths)),
                    Ok(None) => None,
                    Err(why) => Some(Catch::Refused(why)),
                },
            };
            if let Some(f) = found {
                *self.got.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
            }
        }
        if !pdweffect.is_null() {
            // SAFETY: the caller's out value.
            unsafe { *pdweffect = DROPEFFECT_NONE };
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if !pdweffect.is_null() {
            // SAFETY: the caller's out value.
            unsafe { *pdweffect = DROPEFFECT_NONE };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.over.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn Drop(
        &self,
        _pdataobj: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.over.store(true, Ordering::SeqCst);
        if !pdweffect.is_null() {
            // SAFETY: the caller's out value.
            unsafe { *pdweffect = DROPEFFECT_NONE };
        }
        Ok(())
    }
}

/// Wiggles the pointer by a pixel and back, so a drag loop looks at what is under
/// it again (it only does so when the pointer moves).
fn wiggle() {
    send(&[
        mouse_input(0, 1, MOUSEEVENTF_MOVE),
        mouse_input(0, -1, MOUSEEVENTF_MOVE),
    ]);
}

fn run_catcher(at: POINT, wait: Duration, spool: PathBuf) -> Catch {
    per_monitor_aware();
    // SAFETY: OLE on this thread, undone at the end.
    if unsafe { OleInitialize(None) }.is_err() {
        return Catch::Nothing;
    }
    if let Some(url) = super::tab::address()
        && primary_down()
    {
        // End the browser's tear-off gesture and keep the original tab.
        send(&[
            key_input(0x01, false),
            key_input(0x01, true),
            mouse_input(0, 0, MOUSEEVENTF_LEFTUP),
        ]);
        // SAFETY: balanced with this thread's OleInitialize above.
        unsafe {
            OleUninitialize();
        }
        return Catch::Website(url);
    }
    let name = w!("EvaniLinkDragCatcher");
    class(name, None);
    let got = Arc::new(Mutex::new(None));
    let over = Arc::new(AtomicBool::new(false));
    let mut result = Catch::Nothing;
    if let Some(hwnd) = popup_with(name, at, CATCHER_SIDE, quiet_surface) {
        let target: IDropTarget = Catcher {
            got: got.clone(),
            over: over.clone(),
            spool,
        }
        .into();
        // SAFETY: the window is ours, on this OLE thread.
        let registered = unsafe { RegisterDragDrop(hwnd, &target) }.is_ok();
        if registered {
            let end = Instant::now() + wait;
            while Instant::now() < end {
                wiggle();
                pump(40);
                if got.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
                    break;
                }
            }
            result = got
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
                .unwrap_or(Catch::Nothing);
            if matches!(result, Catch::Files(_) | Catch::Website(_)) {
                // End the drag here: the button goes up over the catcher, which
                // takes nothing (the real release will go to the other computer).
                send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
                let end = Instant::now() + Duration::from_millis(300);
                while !over.load(Ordering::SeqCst) && Instant::now() < end {
                    pump(20);
                }
                if !over.load(Ordering::SeqCst) {
                    // The drag didn't notice: Esc ends it.
                    send(&[key_input(0x01, false), key_input(0x01, true)]);
                    pump(60);
                }
            }
            // SAFETY: registered above.
            let _ = unsafe { RevokeDragDrop(hwnd) };
        }
        // SAFETY: our window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    // SAFETY: matches OleInitialize.
    unsafe { OleUninitialize() };
    result
}

// ------------------------------------------------------------------ pictures

/// The shell's picture of `path`, at most 96 x 96, as straight-alpha RGBA.
fn shell_icon(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: COM on this thread for the call, undone at the end; the bitmap is
    // deleted.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let r = (|| {
            let f: IShellItemImageFactory =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
            let bmp = f
                .GetImage(SIZE { cx: 96, cy: 96 }, SIIGBF_RESIZETOFIT)
                .ok()?;
            let r = bitmap_rgba(bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            r
        })();
        if init {
            CoUninitialize();
        }
        r
    }
}

/// A 32-bit bitmap's pixels as straight-alpha RGBA (the shell hands out
/// premultiplied ones).
fn bitmap_rgba(bmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: plain GDI calls on a bitmap we own; buffers have the sizes given.
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(bmp.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut c_void),
        ) == 0
        {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 256 || h > 256 {
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(
            dc,
            bmp,
            0,
            h as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        if lines != h {
            return None;
        }
        let rgba = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = p[3] as u32;
                let un = |c: u8| {
                    (c as u32 * 255 + a / 2)
                        .checked_div(a)
                        .map_or(0, |v| v.min(255) as u8)
                };
                [un(p[2]), un(p[1]), un(p[0]), p[3]]
            })
            .collect();
        Some((w as u32, h as u32, rgba))
    }
}

/// A top-down 32-bit bitmap with premultiplied pixels, filled by `fill` (BGRA).
fn dib(w: i32, h: i32, fill: impl FnOnce(&mut [u8], HBITMAP)) -> Option<HBITMAP> {
    // SAFETY: the section's bits are w*h*4 bytes, written only inside `fill`.
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            return None;
        }
        let px = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w * h * 4) as usize);
        px.fill(0);
        fill(px, bmp);
        Some(bmp)
    }
}

/// The drag image: the first item's own picture, or a stock file or folder.
fn drag_bitmap(list: &DragList) -> Option<(HBITMAP, i32, i32)> {
    if let Some((w, h, rgba)) = list
        .icon_png
        .as_deref()
        .and_then(super::validated_thumbnail)
        .and_then(|p| super::decode_png(&p).ok())
        .filter(|(w, h, _)| *w > 0 && *h > 0 && *w <= 256 && *h <= 256)
    {
        let (w, h) = (w as i32, h as i32);
        let bmp = dib(w, h, |px, _| {
            for (d, s) in px
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(rgba.as_chunks::<4>().0)
            {
                let a = s[3] as u32;
                let pre = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                d.copy_from_slice(&[pre(s[2]), pre(s[1]), pre(s[0]), s[3]]);
            }
        })?;
        return Some((bmp, w, h));
    }
    stock_bitmap(list.items.first().is_some_and(|i| i.folder))
}

fn stock_bitmap(folder: bool) -> Option<(HBITMAP, i32, i32)> {
    let side = 64;
    // SAFETY: plain shell and GDI calls; the icon and the DC are freed.
    unsafe {
        let mut info = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        let id = if folder { SIID_FOLDER } else { SIID_DOCNOASSOC };
        SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON, &mut info).ok()?;
        let icon = info.hIcon;
        let bmp = dib(side, side, |_, bmp| {
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            let _ = DrawIconEx(dc, 0, 0, icon, side, side, 0, None, DI_NORMAL);
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
        });
        let _ = DestroyIcon(icon);
        Some((bmp?, side, side))
    }
}

fn set_drag_image(data: &IDataObject, list: &DragList) {
    // SAFETY: COM calls on this OLE thread; the bitmap goes to the helper when it
    // takes it and is deleted otherwise.
    unsafe {
        let Ok(helper) = CoCreateInstance::<_, IDragSourceHelper>(
            &CLSID_DragDropHelper,
            None,
            CLSCTX_INPROC_SERVER,
        ) else {
            return;
        };
        if let Ok(h2) = helper.cast::<IDragSourceHelper2>() {
            let _ = h2.SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT.0 as u32);
        }
        let Some((bmp, w, h)) = drag_bitmap(list) else {
            return;
        };
        let img = SHDRAGIMAGE {
            sizeDragImage: SIZE { cx: w, cy: h },
            ptOffset: POINT { x: w / 2, y: h / 2 },
            hbmpDragImage: bmp,
            crColorKey: COLORREF(0xFFFF_FFFF),
        };
        if helper.InitializeFromBitmap(&img, data).is_err() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
    }
}

// ------------------------------------------------------------------ elevation

fn token_elevated(process: HANDLE) -> Option<bool> {
    // SAFETY: plain calls; the token handle is closed.
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut tok).ok()?;
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let r = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut e as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(tok);
        r.ok()?;
        Some(e.TokenIsElevated != 0)
    }
}

/// The window under `at` belongs to a program running as administrator while
/// this one doesn't (Windows then keeps drops from this program out).
fn elevated_window_at(at: POINT) -> bool {
    // SAFETY: plain calls; the process handle is closed.
    unsafe {
        if token_elevated(GetCurrentProcess()) == Some(true) {
            return false;
        }
        let hwnd = WindowFromPoint(at);
        if hwnd.is_invalid() {
            return false;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let mut pid = 0u32;
        GetWindowThreadProcessId(if root.is_invalid() { hwnd } else { root }, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let r = token_elevated(h);
        let _ = CloseHandle(h);
        r == Some(true)
    }
}

// ------------------------------------------------------------------ the drop source

/// What the data object, its streams and the drag thread share.
struct Shared {
    list: DragList,
    descs: Vec<drag::Descriptor>,
    open: OpenFile,
    cf_descriptor: u16,
    cf_contents: u16,
    cf_effect: u16,
    /// Formats the shell put on the object (the drag image's), as bytes.
    stored: Mutex<HashMap<u16, Vec<u8>>>,
    async_mode: AtomicBool,
    in_op: AtomicBool,
    started: AtomicBool,
    /// The copying program said it is done (with this result and effect).
    ended: Mutex<Option<HRESULT>>,
    end_effects: AtomicU32,
    /// Milliseconds since `born` of the last call from the copying program.
    last_call_ms: AtomicU64,
    born: Instant,
    /// Files read to their end, and the bytes handed out.
    files_done: Mutex<HashSet<u32>>,
    bytes: AtomicU64,
    thread_id: AtomicU32,
    /// Set once a program reads a file or starts its copy (a paste began).
    used: Arc<AtomicBool>,
    /// File streams handed out and not yet let go of.
    streams: AtomicU32,
    /// The data object itself was let go of by everyone.
    released: AtomicBool,
}

impl Shared {
    /// For a checked list, on the OLE thread that will hand the object out (the
    /// thread woken when the copying program says it is done).
    fn new(list: DragList, open: OpenFile) -> Arc<Shared> {
        Shared::new_with(list, open, Arc::new(AtomicBool::new(false)))
    }

    /// [`Shared::new`], telling `used` when a program starts copying from it.
    fn new_with(list: DragList, open: OpenFile, used: Arc<AtomicBool>) -> Arc<Shared> {
        // SAFETY: plain call.
        let thread_id = unsafe { GetCurrentThreadId() };
        Arc::new(Shared {
            descs: drag::descriptors(&list),
            list,
            open,
            cf_descriptor: format_id(w!("FileGroupDescriptorW")),
            cf_contents: format_id(w!("FileContents")),
            cf_effect: format_id(w!("Preferred DropEffect")),
            stored: Mutex::new(HashMap::new()),
            async_mode: AtomicBool::new(true),
            in_op: AtomicBool::new(false),
            started: AtomicBool::new(false),
            ended: Mutex::new(None),
            end_effects: AtomicU32::new(0),
            last_call_ms: AtomicU64::new(0),
            born: Instant::now(),
            files_done: Mutex::new(HashSet::new()),
            bytes: AtomicU64::new(0),
            thread_id: AtomicU32::new(thread_id),
            used,
            streams: AtomicU32::new(0),
            released: AtomicBool::new(false),
        })
    }

    /// The copying program said it is done.
    fn ended(&self) -> Option<HRESULT> {
        *self.ended.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn touch(&self) {
        self.last_call_ms
            .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_call_ms.load(Ordering::Relaxed));
        self.born.elapsed().saturating_sub(last)
    }

    fn wake(&self) {
        let t = self.thread_id.load(Ordering::Relaxed);
        if t != 0 {
            // SAFETY: posting to the drag thread's queue.
            let _ = unsafe { PostThreadMessageW(t, WM_NULL, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Wakes the drag loop so it asks again (and sees the cancel): a key and a
    /// move posted to the window holding the mouse for it.
    fn wake_drag(&self) {
        use ::windows::Win32::UI::{
            Input::KeyboardAndMouse::VK_ESCAPE,
            WindowsAndMessaging::{
                GUITHREADINFO, GetGUIThreadInfo, PostMessageW, WM_KEYDOWN, WM_MOUSEMOVE,
            },
        };
        let t = self.thread_id.load(Ordering::Relaxed);
        let mut gi = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: plain calls; posting to the drag thread's own capture window.
        unsafe {
            if t != 0 && GetGUIThreadInfo(t, &mut gi).is_ok() && !gi.hwndCapture.is_invalid() {
                let _ = PostMessageW(
                    Some(gi.hwndCapture),
                    WM_KEYDOWN,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0),
                );
                let _ = PostMessageW(
                    Some(gi.hwndCapture),
                    WM_MOUSEMOVE,
                    WPARAM(MK_LBUTTON.0 as usize),
                    LPARAM(0),
                );
            }
        }
        self.wake();
    }
}

pub(super) fn hglobal_of(bytes: &[u8]) -> windows::core::Result<HGLOBAL> {
    // SAFETY: a fresh block of the right size, written while locked.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
        let p = GlobalLock(h);
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return Err(E_FAIL.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

fn hglobal_medium(h: HGLOBAL) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: h },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// The file group descriptor: every item with its name, size (both halves) and
/// time, and the shell's own progress window asked for.
fn descriptor_bytes(descs: &[drag::Descriptor]) -> Vec<u8> {
    let head = std::mem::offset_of!(FILEGROUPDESCRIPTORW, fgd);
    let one = std::mem::size_of::<FILEDESCRIPTORW>();
    let mut out = vec![0u8; head + one * descs.len()];
    out[..4].copy_from_slice(&(descs.len() as u32).to_le_bytes());
    for (i, d) in descs.iter().enumerate() {
        let mut fd = FILEDESCRIPTORW {
            dwFlags: (FD_ATTRIBUTES.0 | FD_FILESIZE.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32,
            dwFileAttributes: if d.folder {
                FILE_ATTRIBUTE_DIRECTORY.0
            } else {
                FILE_ATTRIBUTE_NORMAL.0
            },
            ..Default::default()
        };
        let (hi, lo) = d.size_parts();
        fd.nFileSizeHigh = hi;
        fd.nFileSizeLow = lo;
        if let Some(ms) = d.modified_unix_ms {
            let ft = drag::unix_ms_to_filetime(ms);
            fd.ftLastWriteTime = FILETIME {
                dwLowDateTime: ft as u32,
                dwHighDateTime: (ft >> 32) as u32,
            };
            fd.dwFlags |= FD_WRITESTIME.0 as u32;
        }
        let mut name = [0u16; 260];
        let n = d.name.len().min(name.len() - 1);
        name[..n].copy_from_slice(&d.name[..n]);
        fd.cFileName = name;
        let at = head + i * one;
        // SAFETY: `out` holds `one` bytes at `at`; the struct is plain data.
        unsafe {
            std::ptr::write_unaligned(out.as_mut_ptr().add(at).cast::<FILEDESCRIPTORW>(), fd);
        }
    }
    out
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct DragData {
    s: Arc<Shared>,
}

impl Drop for DragData {
    fn drop(&mut self) {
        self.s.released.store(true, Ordering::SeqCst);
        self.s.wake();
    }
}

fn fmt_of(p: *const FORMATETC) -> windows::core::Result<FORMATETC> {
    // SAFETY: the caller's pointer, checked for null.
    unsafe { p.as_ref() }
        .copied()
        .ok_or_else(|| E_POINTER.into())
}

impl DragData_Impl {
    fn check(&self, f: &FORMATETC) -> HRESULT {
        let s = &self.s;
        let hg = f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        if f.cfFormat == s.cf_descriptor || f.cfFormat == s.cf_effect {
            return if hg { S_OK } else { DV_E_TYMED };
        }
        if f.cfFormat == s.cf_contents {
            if f.tymed & TYMED_ISTREAM.0 as u32 == 0 {
                return DV_E_TYMED;
            }
            let ok = usize::try_from(f.lindex)
                .ok()
                .and_then(|i| s.list.items.get(i))
                .is_some_and(|it| !it.folder);
            return if ok { S_OK } else { DV_E_LINDEX };
        }
        let stored = s
            .stored
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&f.cfFormat);
        if stored {
            return if hg { S_OK } else { DV_E_TYMED };
        }
        DV_E_FORMATETC
    }
}

impl IDataObject_Impl for DragData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        let f = fmt_of(pformatetcin)?;
        let s = &self.s;
        s.touch();
        self.check(&f).ok()?;
        if f.cfFormat == s.cf_descriptor {
            return Ok(hglobal_medium(hglobal_of(&descriptor_bytes(&s.descs))?));
        }
        if f.cfFormat == s.cf_effect {
            return Ok(hglobal_medium(hglobal_of(
                &DROPEFFECT_COPY.0.to_le_bytes(),
            )?));
        }
        if f.cfFormat == s.cf_contents {
            let index = f.lindex as u32;
            let size = s.list.items[index as usize].bytes;
            if size == 0 {
                // Nothing to read: handing it out is copying it.
                s.files_done
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(index);
            }
            s.used.store(true, Ordering::SeqCst);
            let stream: IStream = FileStream::new(s.clone(), index, size, 0).into();
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }
        let bytes = s
            .stored
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&f.cfFormat)
            .cloned()
            .ok_or(windows::core::Error::from(DV_E_FORMATETC))?;
        Ok(hglobal_medium(hglobal_of(&bytes)?))
    }

    fn GetDataHere(&self, _f: *const FORMATETC, _m: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        match fmt_of(pformatetc) {
            Ok(f) => self.check(&f),
            Err(e) => e.code(),
        }
    }

    fn GetCanonicalFormatEtc(&self, _i: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if !out.is_null() {
            // SAFETY: the caller's out value.
            unsafe { (*out).ptd = std::ptr::null_mut() };
        }
        windows::Win32::Foundation::DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> windows::core::Result<()> {
        let f = fmt_of(pformatetc)?;
        if pmedium.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the caller's medium; HGLOBAL contents are copied while locked, and
        // when we own it (`frelease`) it is released.
        unsafe {
            let m = &*pmedium;
            if m.tymed != TYMED_HGLOBAL.0 as u32 {
                return Err(DV_E_TYMED.into());
            }
            let h = m.u.hGlobal;
            let n = GlobalSize(h);
            let p = GlobalLock(h);
            if p.is_null() || n > 16 * 1024 * 1024 {
                if !p.is_null() {
                    let _ = GlobalUnlock(h);
                }
                return Err(E_FAIL.into());
            }
            let bytes = std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec();
            let _ = GlobalUnlock(h);
            self.s
                .stored
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(f.cfFormat, bytes);
            if frelease.as_bool() {
                ReleaseStgMedium(pmedium as *mut STGMEDIUM);
            }
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dir: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dir != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let s = &self.s;
        let fe = |cf: u16, tymed: u32, lindex: i32| FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex,
            tymed,
        };
        let mut v = vec![
            fe(s.cf_descriptor, TYMED_HGLOBAL.0 as u32, -1),
            fe(s.cf_contents, TYMED_ISTREAM.0 as u32, -1),
            fe(s.cf_effect, TYMED_HGLOBAL.0 as u32, -1),
        ];
        for cf in s.stored.lock().unwrap_or_else(|p| p.into_inner()).keys() {
            v.push(fe(*cf, TYMED_HGLOBAL.0 as u32, -1));
        }
        // SAFETY: the shell's standard enumerator copies the array.
        unsafe { SHCreateStdEnumFmtEtc(&v) }
    }

    fn DAdvise(
        &self,
        _f: *const FORMATETC,
        _a: u32,
        _s: Ref<IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _c: u32) -> windows::core::Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for DragData_Impl {
    fn SetAsyncMode(&self, f: BOOL) -> windows::core::Result<()> {
        self.s.async_mode.store(f.as_bool(), Ordering::SeqCst);
        Ok(())
    }

    fn GetAsyncMode(&self) -> windows::core::Result<BOOL> {
        Ok(self.s.async_mode.load(Ordering::SeqCst).into())
    }

    fn StartOperation(&self, _b: Ref<IBindCtx>) -> windows::core::Result<()> {
        self.s.touch();
        self.s.used.store(true, Ordering::SeqCst);
        self.s.started.store(true, Ordering::SeqCst);
        self.s.in_op.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn InOperation(&self) -> windows::core::Result<BOOL> {
        Ok(self.s.in_op.load(Ordering::SeqCst).into())
    }

    fn EndOperation(
        &self,
        hr: HRESULT,
        _b: Ref<IBindCtx>,
        effects: u32,
    ) -> windows::core::Result<()> {
        self.s.end_effects.store(effects, Ordering::SeqCst);
        self.s.in_op.store(false, Ordering::SeqCst);
        *self.s.ended.lock().unwrap_or_else(|p| p.into_inner()) = Some(hr);
        self.s.wake();
        Ok(())
    }
}

/// What the thread that put promised files on the clipboard watches (see
/// [`promise_object`]).
pub(super) struct PromiseState(Arc<Shared>);

impl PromiseState {
    /// Everyone has let go of the data object (the clipboard holds something
    /// else and no program is pasting from it).
    pub(super) fn released(&self) -> bool {
        self.0.released.load(Ordering::SeqCst)
    }

    /// File streams a pasting program still holds.
    pub(super) fn streams(&self) -> u32 {
        self.0.streams.load(Ordering::SeqCst)
    }

    /// How long no program has asked it for anything.
    pub(super) fn idle_for(&self) -> Duration {
        self.0.idle_for()
    }
}

/// The data object for copied files that are still on another computer (the
/// clipboard's file promise): the same virtual files a drag hands out (a file
/// group descriptor with sizes and the shell's own progress window, one stream per
/// file read from the link on demand, "copy" as the preferred effect), plus the
/// `extra` formats as plain bytes (this computer's mark). No `CF_HDROP`: File
/// Explorer would prefer it and wait for every file to be here first. Call it on
/// the OLE thread that hands the object to `OleSetClipboard`.
pub(super) fn promise_object(
    list: DragList,
    open: OpenFile,
    used: Arc<AtomicBool>,
    extra: Vec<(u16, Vec<u8>)>,
) -> (IDataObject, PromiseState) {
    let s = Shared::new_with(list, open, used);
    s.stored
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .extend(extra);
    let data: IDataObject = DragData { s: s.clone() }.into();
    (data, PromiseState(s))
}

struct StreamState {
    pos: u64,
    pipe: Option<Arc<Pipe>>,
}

/// One dragged file, read from the link as the copying program asks.
#[implement(IStream)]
struct FileStream {
    s: Arc<Shared>,
    index: u32,
    size: u64,
    st: Mutex<StreamState>,
}

impl FileStream {
    fn new(s: Arc<Shared>, index: u32, size: u64, pos: u64) -> FileStream {
        s.streams.fetch_add(1, Ordering::SeqCst);
        FileStream {
            s,
            index,
            size,
            st: Mutex::new(StreamState { pos, pipe: None }),
        }
    }
}

impl Drop for FileStream {
    fn drop(&mut self) {
        self.s.streams.fetch_sub(1, Ordering::SeqCst);
        self.s.wake();
        if let Some(p) = self
            .st
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .pipe
            .take()
        {
            p.cancel();
        }
    }
}

impl ISequentialStream_Impl for FileStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        self.s.touch();
        if !pcbread.is_null() {
            // SAFETY: the caller's out value.
            unsafe { *pcbread = 0 };
        }
        if pv.is_null() {
            return E_POINTER;
        }
        let mut st = self.st.lock().unwrap_or_else(|p| p.into_inner());
        let left = self.size.saturating_sub(st.pos);
        let want = (cb as u64).min(left) as usize;
        if want == 0 {
            return if cb == 0 { S_OK } else { S_FALSE };
        }
        if st.pipe.is_none() {
            st.pipe = Some((self.s.open)(self.index, st.pos));
        }
        let pipe = st.pipe.clone().expect("opened above");
        // SAFETY: the caller's buffer holds `cb` bytes; `want <= cb`.
        let buf = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), want) };
        match pipe.read_full(buf, drag::READ_IDLE, drag::READ_HARD) {
            Ok(n) => {
                st.pos += n as u64;
                self.s.bytes.fetch_add(n as u64, Ordering::Relaxed);
                if st.pos >= self.size {
                    self.s
                        .files_done
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(self.index);
                }
                if !pcbread.is_null() {
                    // SAFETY: the caller's out value.
                    unsafe { *pcbread = n as u32 };
                }
                self.s.touch();
                if n as u32 == cb { S_OK } else { S_FALSE }
            }
            Err(_) => {
                st.pipe = None;
                pipe.cancel();
                // Read as a cancel: the copy engine stops quietly and removes its
                // partial file (the reason reaches both computers' windows).
                HRESULT::from_win32(windows::Win32::Foundation::ERROR_CANCELLED.0)
            }
        }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, _w: *mut u32) -> HRESULT {
        windows::Win32::Foundation::STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for FileStream_Impl {
    fn Seek(&self, mv: i64, origin: STREAM_SEEK, newpos: *mut u64) -> windows::core::Result<()> {
        self.s.touch();
        let mut st = self.st.lock().unwrap_or_else(|p| p.into_inner());
        let base = match origin {
            STREAM_SEEK_SET => 0i128,
            STREAM_SEEK_CUR => st.pos as i128,
            STREAM_SEEK_END => self.size as i128,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let to = base + mv as i128;
        if to < 0 || to > self.size as i128 {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        let to = to as u64;
        if to != st.pos {
            // A new place: the next read opens the file there.
            if let Some(p) = st.pipe.take() {
                p.cancel();
            }
            st.pos = to;
        }
        if !newpos.is_null() {
            // SAFETY: the caller's out value.
            unsafe { *newpos = to };
        }
        Ok(())
    }

    fn SetSize(&self, _n: u64) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn CopyTo(
        &self,
        pstm: Ref<IStream>,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> windows::core::Result<()> {
        let to = pstm.as_ref().ok_or(windows::core::Error::from(E_POINTER))?;
        let mut buf = vec![0u8; 64 * 1024];
        let (mut read, mut written) = (0u64, 0u64);
        while read < cb {
            let want = (cb - read).min(buf.len() as u64) as u32;
            let mut n = 0u32;
            let hr = ISequentialStream_Impl::Read(self, buf.as_mut_ptr().cast(), want, &mut n);
            hr.ok()?;
            if n == 0 {
                break;
            }
            read += n as u64;
            let mut w = 0u32;
            // SAFETY: writing our buffer into the caller's stream.
            unsafe { to.Write(buf.as_ptr().cast(), n, Some(&mut w)) }.ok()?;
            written += w as u64;
            if n < want {
                break;
            }
        }
        // SAFETY: the caller's out values, when given.
        unsafe {
            if !pcbread.is_null() {
                *pcbread = read;
            }
            if !pcbwritten.is_null() {
                *pcbwritten = written;
            }
        }
        Ok(())
    }

    fn Commit(&self, _f: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _o: u64, _c: u64, _t: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _o: u64, _c: u64, _t: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, flag: &STATFLAG) -> windows::core::Result<()> {
        self.s.touch();
        if pstatstg.is_null() {
            return Err(E_POINTER.into());
        }
        let mut stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size,
            ..Default::default()
        };
        if *flag != STATFLAG_NONAME {
            // The item's own name (its last part), handed over in COM memory.
            let name: Vec<u16> = self.s.list.items[self.index as usize]
                .path
                .last()
                .map(|n| n.encode_utf16().chain([0]).collect())
                .unwrap_or_else(|| vec![0]);
            // SAFETY: a fresh block of the right size; the caller frees it.
            unsafe {
                let p = CoTaskMemAlloc(name.len() * 2).cast::<u16>();
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(name.as_ptr(), p, name.len());
                    stat.pwcsName = PWSTR(p);
                }
            }
        }
        // SAFETY: the caller's out value.
        unsafe { *pstatstg = stat };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        let pos = self.st.lock().unwrap_or_else(|p| p.into_inner()).pos;
        Ok(FileStream::new(self.s.clone(), self.index, self.size, pos).into())
    }
}

#[implement(IDropSource)]
struct Source {
    token: Arc<DragToken>,
    preview: Option<HWND>,
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let left = keys.0 & MK_LBUTTON.0 != 0;
        let right = keys.0 & ::windows::Win32::System::SystemServices::MK_RBUTTON.0 != 0;
        match drag::query_continue(escape.as_bool(), left, right, self.token.cancelled()) {
            Continue::Go => S_OK,
            Continue::Drop => DRAGDROP_S_DROP,
            Continue::Cancel => DRAGDROP_S_CANCEL,
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        if let Some(window) = self.preview {
            preview::Preview::follow(window);
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

pub(super) fn format_id(name: PCWSTR) -> u16 {
    // SAFETY: plain call with a constant name.
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

/// Hands `data` to the shell's own drop target of the folder `dir`: what letting
/// go of it over that folder's window does, and what Paste does with the
/// clipboard's object. Copy only. Returns the effect the shell answers; with
/// virtual files the copy itself then runs on, reading the streams (see
/// [`Shared::ended`]).
pub(super) fn drop_on_folder(data: &IDataObject, dir: &Path) -> windows::core::Result<DROPEFFECT> {
    // SAFETY: COM calls on this OLE thread with our own objects.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None)?;
        let target: IDropTarget = item.BindToHandler(None, &BHID_SFUIObject)?;
        let at = POINTL::default();
        let mut effect = DROPEFFECT_COPY;
        target.DragEnter(data, MK_LBUTTON, at, &mut effect)?;
        if effect == DROPEFFECT_NONE {
            let _ = target.DragLeave();
            return Ok(DROPEFFECT_NONE);
        }
        let mut effect = DROPEFFECT_COPY;
        target.Drop(data, MODIFIERKEYS_FLAGS(0), at, &mut effect)?;
        Ok(effect)
    }
}

/// The window the drag's press landed on. Windows sends every mouse message to
/// the thread of the window a button went down on, until the button is up again,
/// and the drag loop lives on exactly that. So this window stays (hidden, out of
/// the drop's way) for as long as the drag loop runs: in 0.6.4 it was destroyed
/// before the loop started, the mouse then went to whatever was under the
/// pointer, and the loop never saw the button come up, so nothing was ever
/// dropped. (The owner's own file drag keeps its window too.)
struct Starter(HWND);

impl Drop for Starter {
    fn drop(&mut self) {
        // SAFETY: our window, on the thread that made it.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// Presses the left button on a small window of ours under the pointer, so the
/// press lands nowhere else, then hides that window. `None`: the press never
/// arrived. The pointer may be moving (the other computer's mouse keeps dragging),
/// so the window is wider than one step of it, and all but see-through.
fn press_here(token: &DragToken) -> Option<Starter> {
    let name = w!("EvaniLinkDragStart");
    class(name, None);
    let at = cursor()?;
    let starter = Starter(popup_with(name, at, STARTER_SIDE, quiet_surface)?);
    let hwnd = starter.0;
    send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTDOWN)]);
    let end = Instant::now() + PRESS_WAIT;
    let mut pressed = false;
    while Instant::now() < end && !token.cancelled() {
        let mut msg = MSG::default();
        // SAFETY: a message loop on this thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_LBUTTONDOWN && msg.hwnd == hwnd {
                    pressed = true;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if pressed {
            break;
        }
        // SAFETY: waits for messages or the time.
        unsafe { MsgWaitForMultipleObjects(None, false, 20, QS_ALLINPUT) };
    }
    if !pressed {
        return None;
    }
    // Out of the way, so the drop can land right here too; kept until the drag
    // loop is over (see `Starter`).
    // SAFETY: our window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    Some(starter)
}

fn run_drop(start: DropStart) -> DragOutcome {
    per_monitor_aware();
    let DropStart {
        list,
        token,
        open,
        events,
        downloads,
    } = start;
    // SAFETY: OLE on this thread, undone below.
    if unsafe { OleInitialize(None) }.is_err() {
        return DragOutcome::Failed("drag and drop couldn't start on this computer.".into());
    }
    let s = Shared::new(list, open);
    {
        let s2 = s.clone();
        token.set_nudge(Some(Box::new(move || s2.wake_drag())));
    }
    let outcome = (|| {
        let Some(starter) = press_here(&token) else {
            // The press never arrived: let go of it, in case it lands later.
            send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
            return if token.cancelled() {
                DragOutcome::Cancelled
            } else {
                DragOutcome::Failed("the drag couldn't start here.".into())
            };
        };
        token.set_dragging();
        let preview = preview::Preview::show(&s.list);
        token.set_preview_visible(preview.is_some());
        events(DropEvent::Pressed);
        if token.cancelled() {
            return DragOutcome::Cancelled;
        }
        let data: IDataObject = DragData { s: s.clone() }.into();
        let source: IDropSource = Source {
            token: token.clone(),
            preview: preview.as_ref().map(|v| v.0),
        }
        .into();
        if preview.is_none() {
            set_drag_image(&data, &s.list);
        }
        // SAFETY: a thread timer so the drag loop wakes and asks again.
        let timer = unsafe { SetTimer(None, 0, LOOP_TICK_MS, None) };
        let mut effect = DROPEFFECT_NONE;
        // SAFETY: OLE's drag loop on this thread with our objects.
        let hr = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
        drop(preview);
        // SAFETY: the timer made above.
        let _ = unsafe { KillTimer(None, timer) };
        // The button is up: the window the press landed on has done its work.
        drop(starter);
        if hr == DRAGDROP_S_CANCEL {
            return DragOutcome::Cancelled;
        }
        if hr != DRAGDROP_S_DROP {
            return DragOutcome::Failed(format!(
                "Windows couldn't carry the drag on here (code {:#010x}).",
                hr.0
            ));
        }
        token.set_dropped();
        let mut to_downloads = false;
        if effect == DROPEFFECT_NONE && !s.started.load(Ordering::SeqCst) {
            // Let go where nothing takes files (or on a program running as
            // administrator, which a normal program can't drop on).
            let refused = || {
                if cursor().is_some_and(elevated_window_at) {
                    DragOutcome::Elevated
                } else {
                    DragOutcome::NotTaken
                }
            };
            let Some(dir) = downloads else {
                return refused();
            };
            // The owner's rule: with no clear target, the files go to Downloads.
            if let Some(free) = super::free_space(&dir)
                && free < s.list.total_bytes
            {
                return DragOutcome::Failed(format!(
                    "there isn't enough free space in the Downloads folder ({} needed, {} free).",
                    crate::clip::size_text(s.list.total_bytes),
                    crate::clip::size_text(free)
                ));
            }
            match drop_on_folder(&data, &dir) {
                Ok(e) if e != DROPEFFECT_NONE || s.started.load(Ordering::SeqCst) => {
                    to_downloads = true;
                }
                _ => return refused(),
            }
        }
        events(DropEvent::Dropped);
        // The copying program reads on: serve it until it says it is done, goes
        // quiet, or everything is cancelled.
        s.touch();
        while s.started.load(Ordering::SeqCst) && s.ended().is_none() {
            if s.idle_for() > drag::COPY_IDLE {
                return DragOutcome::Failed("the copy stopped asking for the files.".into());
            }
            pump(200);
        }
        let ended = s.ended();
        let files = s.files_done.lock().unwrap_or_else(|p| p.into_inner()).len() as u32;
        let bytes = s.bytes.load(Ordering::Relaxed);
        let effects = s.end_effects.load(Ordering::SeqCst);
        let all = s.list.items.iter().filter(|i| !i.folder).count() as u32;
        let stopped = ended.is_some_and(|hr| hr.is_err() || effects == 0);
        if token.cancelled() && files < all {
            // The link went (or the other computer called it off) while it copied.
            return DragOutcome::Failed(format!(
                "the copy stopped before every file had arrived ({files} of {all} did)."
            ));
        }
        match () {
            _ if stopped && files == 0 => DragOutcome::Cancelled,
            _ if files == 0 && s.list.total_bytes > 0 => DragOutcome::NotTaken,
            _ if to_downloads => DragOutcome::Downloads { files, bytes },
            _ => DragOutcome::Copied { files, bytes },
        }
    })();
    token.set_nudge(None);
    token.set_done();
    // SAFETY: matches OleInitialize.
    unsafe { OleUninitialize() };
    outcome
}

/// File drags on Windows.
#[derive(Debug, Default)]
pub struct OleDrag;

impl OleDrag {
    pub fn new() -> OleDrag {
        OleDrag
    }
}

impl FileDrag for OleDrag {
    fn tab_drag(&self) -> bool {
        super::tab::active() || super::tab::pending()
    }
    fn open_website(&self, address: &str) -> bool {
        crate::website::open(address)
    }
    fn preview_website(&self, host: &str) -> Option<Box<dyn Send + Sync>> {
        preview::website(host)
    }
    fn supported(&self) -> bool {
        true
    }

    fn left_down(&self) -> bool {
        primary_down()
    }

    fn other_button_down(&self) -> bool {
        use ::windows::Win32::UI::Input::KeyboardAndMouse::{VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2};
        // SAFETY: plain calls.
        unsafe {
            let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
            let secondary = if swapped { VK_LBUTTON } else { VK_RBUTTON };
            [secondary, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
                .iter()
                .any(|vk| (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0)
        }
    }

    fn catch(&self, at: (i32, i32), wait: Duration, spool: &Path) -> Catch {
        let p = POINT { x: at.0, y: at.1 };
        let spool = spool.to_path_buf();
        std::thread::Builder::new()
            .name("evani-drag-catcher".into())
            .spawn(move || {
                // Its window must answer Windows' drag messages at once (link-qos).
                link_qos::keep_thread_quick(link_qos::Role::Window);
                run_catcher(p, wait, spool)
            })
            .ok()
            .and_then(|t| t.join().ok())
            .unwrap_or(Catch::Nothing)
    }

    fn icon(&self, path: &Path) -> Option<(u32, u32, Vec<u8>)> {
        shell_icon(path)
    }

    fn start(&self, start: DropStart) -> Result<(), String> {
        let events = start.events.clone();
        std::thread::Builder::new()
            .name("evani-drag-drop".into())
            .spawn(move || {
                // The drop source answers Windows' drag loop (link-qos).
                link_qos::keep_thread_quick(link_qos::Role::Window);
                let o = run_drop(start);
                events(DropEvent::Ended(o));
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::DragItem;

    #[test]
    fn descriptor_bytes_lay_out_like_the_shell_expects() {
        let list = DragList {
            drag: 1,
            items: vec![
                DragItem {
                    path: vec!["Big".into()],
                    bytes: 0,
                    folder: true,
                    modified_unix_ms: None,
                },
                DragItem {
                    path: vec!["Big".into(), "film.mov".into()],
                    bytes: (5u64 << 32) + 7,
                    folder: false,
                    modified_unix_ms: Some(1_700_000_000_000),
                },
            ],
            total_bytes: (5u64 << 32) + 7,
            icon_png: None,
        };
        let b = descriptor_bytes(&drag::descriptors(&list));
        let one = std::mem::size_of::<FILEDESCRIPTORW>();
        assert_eq!(b.len(), 4 + 2 * one);
        assert_eq!(u32::from_le_bytes(b[..4].try_into().unwrap()), 2);
        // SAFETY: reading back what was written, unaligned.
        let (d0, d1) = unsafe {
            (
                std::ptr::read_unaligned(b.as_ptr().add(4).cast::<FILEDESCRIPTORW>()),
                std::ptr::read_unaligned(b.as_ptr().add(4 + one).cast::<FILEDESCRIPTORW>()),
            )
        };
        let attrs = { d0.dwFileAttributes };
        assert_eq!(attrs, FILE_ATTRIBUTE_DIRECTORY.0);
        let (hi, lo, flags) = ({ d1.nFileSizeHigh }, { d1.nFileSizeLow }, { d1.dwFlags });
        assert_eq!((hi, lo), (5, 7));
        assert!(flags & FD_PROGRESSUI.0 as u32 != 0);
        assert!(flags & FD_FILESIZE.0 as u32 != 0);
        assert!(flags & FD_WRITESTIME.0 as u32 != 0);
        let name = { d1.cFileName };
        let end = name.iter().position(|c| *c == 0).unwrap();
        assert_eq!(String::from_utf16_lossy(&name[..end]), "Big\\film.mov");
    }
}

/// The real OLE objects against the real Windows shell, on a hidden desktop of
/// another window station (see `tests/support/hidden.rs`): never the owner's
/// desktop, mouse, keyboard or clipboard.
#[cfg(test)]
pub(crate) mod real {
    use super::*;
    use crate::platform::hidden;
    use crate::proto::DragItem;
    use ::windows::Win32::Graphics::Gdi::CreateSolidBrush;

    /// Bytes that differ from file to file and from place to place.
    pub(crate) fn pattern(seed: u8, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8)
            .collect()
    }

    /// A list with a file, a folder, a bigger file and an empty file inside it,
    /// and what each file holds.
    pub(crate) fn sample() -> (DragList, Vec<Option<Vec<u8>>>) {
        let files: Vec<(Vec<&str>, Option<Vec<u8>>)> = vec![
            (vec!["hello.txt"], Some(b"Hello from the other PC".to_vec())),
            (vec!["Photos"], None),
            (
                vec!["Photos", "big.bin"],
                Some(pattern(7, 3 * 1024 * 1024 + 5)),
            ),
            (vec!["Photos", "empty.txt"], Some(Vec::new())),
            (vec!["Photos", "2024"], None),
            (vec!["Photos", "2024", "a.jpg"], Some(pattern(9, 70_000))),
        ];
        let mut total = 0u64;
        let items = files
            .iter()
            .map(|(path, data)| {
                let bytes = data.as_ref().map_or(0, |d| d.len() as u64);
                total += bytes;
                DragItem {
                    path: path.iter().map(|s| s.to_string()).collect(),
                    bytes,
                    folder: data.is_none(),
                    modified_unix_ms: Some(1_700_000_000_000),
                }
            })
            .collect();
        let list = DragList {
            drag: 1,
            items,
            total_bytes: total,
            icon_png: None,
        };
        drag::check_list(&list).unwrap();
        (list, files.into_iter().map(|(_, d)| d).collect())
    }

    /// Serves `data` the way the link does: a pipe per read, filled from another
    /// thread.
    pub(crate) fn opener(data: Vec<Option<Vec<u8>>>) -> OpenFile {
        let data = Arc::new(data);
        Arc::new(move |index: u32, offset: u64| {
            let bytes = data
                .get(index as usize)
                .cloned()
                .flatten()
                .unwrap_or_default();
            let from = (offset as usize).min(bytes.len());
            let pipe = Pipe::new((bytes.len() - from) as u64, drag::READ_AHEAD);
            let p = pipe.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    for chunk in bytes[from..].chunks(64 * 1024) {
                        if p.push(chunk).await.is_err() {
                            return;
                        }
                    }
                    p.finish(Ok(()));
                });
            });
            pipe
        })
    }

    /// Pumps this thread's messages until the copy the shell started says it is
    /// done (or `limit` passes). A drop the shell did at once is done already.
    fn serve_until_done(s: &Shared, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while s.started.load(Ordering::SeqCst) && s.ended().is_none() {
            if Instant::now() >= end {
                return false;
            }
            pump(50);
        }
        true
    }

    /// Every file under `dir`, by its path below it.
    pub(crate) fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
                    out.push((rel, std::fs::read(&p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    /// What `sample` should leave in a folder.
    pub(crate) fn expected(list: &DragList, data: &[Option<Vec<u8>>]) -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<_> = list
            .items
            .iter()
            .zip(data)
            .filter_map(|(it, d)| Some((it.path.join("\\"), d.clone()?)))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn our_virtual_files_dropped_on_a_real_folder_are_copied_whole() {
        hidden::run(
            concat!(
                module_path!(),
                "::our_virtual_files_dropped_on_a_real_folder_are_copied_whole"
            ),
            Duration::from_secs(90),
            || {
                // SAFETY: OLE on this thread for the test.
                unsafe { OleInitialize(None) }.unwrap();
                let dir = tempfile::tempdir().unwrap();
                let (list, data) = sample();
                let want = expected(&list, &data);
                let s = Shared::new(list, opener(data));
                let obj: IDataObject = DragData { s: s.clone() }.into();
                let effect = drop_on_folder(&obj, dir.path()).expect("the folder takes the drop");
                println!(
                    "effect {:?}, async copy started: {}",
                    effect,
                    s.started.load(Ordering::SeqCst)
                );
                assert!(
                    serve_until_done(&s, Duration::from_secs(60)),
                    "the shell's copy never said it was done"
                );
                println!(
                    "ended {:?}, effects {}",
                    s.ended(),
                    s.end_effects.load(Ordering::SeqCst)
                );
                let got = tree(dir.path());
                let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
                println!("in the folder: {names:?}");
                assert_eq!(
                    names,
                    want.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()
                );
                for ((name, a), (_, b)) in got.iter().zip(&want) {
                    assert_eq!(
                        blake3::hash(a),
                        blake3::hash(b),
                        "{name} differs from what was sent"
                    );
                }
                assert!(dir.path().join("Photos").join("2024").is_dir());
                drop(obj);
                // SAFETY: matches OleInitialize.
                unsafe { OleUninitialize() };
            },
        );
    }

    /// What the catcher learns when a drag comes over it, with the real objects.
    /// Files a program hands out one by one (our own virtual files stand in for a
    /// mail's attachments) are saved first and caught as files on this disk; a
    /// real file dragged out of the shell is caught as the path it has; and more
    /// than can be carried that way is refused in plain words.
    #[test]
    fn the_catcher_saves_files_a_program_hands_out_one_by_one() {
        hidden::run(
            concat!(
                module_path!(),
                "::the_catcher_saves_files_a_program_hands_out_one_by_one"
            ),
            Duration::from_secs(90),
            || {
                use ::windows::Win32::UI::Shell::BHID_DataObject;
                // SAFETY: OLE on this thread for the test.
                unsafe { OleInitialize(None) }.unwrap();
                let dir = tempfile::tempdir().unwrap();
                // The drag enters the catcher, as OLE's drag loop tells it.
                let enter = |obj: &IDataObject, spool: &Path| -> Option<Catch> {
                    let got = Arc::new(Mutex::new(None));
                    let target: IDropTarget = Catcher {
                        got: got.clone(),
                        over: Arc::new(AtomicBool::new(false)),
                        spool: spool.to_path_buf(),
                    }
                    .into();
                    let mut effect = DROPEFFECT_COPY;
                    // SAFETY: our own drop target, called the way OLE calls it.
                    unsafe { target.DragEnter(obj, MK_LBUTTON, POINTL::default(), &mut effect) }
                        .unwrap();
                    assert_eq!(effect, DROPEFFECT_NONE, "the catcher takes nothing itself");
                    got.lock().unwrap().take()
                };

                // Files handed out one by one: saved, then caught as files here.
                let (list, data) = sample();
                let want = expected(&list, &data);
                let obj: IDataObject = DragData {
                    s: Shared::new(list, opener(data)),
                }
                .into();
                let spool = dir.path().join("spool");
                assert_eq!(
                    enter(&obj, &spool),
                    Some(Catch::Files(vec![
                        spool.join("hello.txt"),
                        spool.join("Photos")
                    ]))
                );
                let got = tree(&spool);
                assert_eq!(
                    got.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
                    want.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()
                );
                for ((name, a), (_, b)) in got.iter().zip(&want) {
                    assert_eq!(blake3::hash(a), blake3::hash(b), "{name} was saved wrong");
                }
                assert!(spool.join("Photos").join("2024").is_dir());
                drop(obj);

                // A real file dragged out of the shell: its path, nothing saved.
                let file = dir.path().join("on this disk.txt");
                std::fs::write(&file, b"a real file").unwrap();
                // SAFETY: shell calls on this OLE thread.
                let real: IDataObject = unsafe {
                    let item: IShellItem =
                        SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None)
                            .unwrap();
                    item.BindToHandler(None, &BHID_DataObject).unwrap()
                };
                let unused = dir.path().join("unused");
                let Some(Catch::Files(caught)) = enter(&real, &unused) else {
                    panic!("a real file's drag wasn't caught as a file");
                };
                // (The shell spells the folder's name out in full.)
                let same = |p: &PathBuf| std::fs::canonicalize(p).unwrap();
                assert_eq!(caught.iter().map(same).collect::<Vec<_>>(), [same(&file)]);
                assert!(!unused.exists(), "nothing is saved for a file on a disk");
                drop(real);

                // More than is carried this way: said, and nothing is read.
                let huge = DragList {
                    drag: 2,
                    items: vec![DragItem {
                        path: vec!["film.mov".into()],
                        bytes: crate::clip::MAX_DRAG_SPOOL_BYTES + 1,
                        folder: false,
                        modified_unix_ms: None,
                    }],
                    total_bytes: crate::clip::MAX_DRAG_SPOOL_BYTES + 1,
                    icon_png: None,
                };
                let opened = Arc::new(AtomicBool::new(false));
                let o2 = opened.clone();
                let open: OpenFile = Arc::new(move |_, _| {
                    o2.store(true, Ordering::SeqCst);
                    let p = Pipe::new(0, 1);
                    p.finish(Err("not read in this test".into()));
                    p
                });
                let obj: IDataObject = DragData {
                    s: Shared::new(huge, open),
                }
                .into();
                let too_big = dir.path().join("too big");
                let Some(Catch::Refused(why)) = enter(&obj, &too_big) else {
                    panic!("a drag that is too big wasn't refused");
                };
                assert!(why.contains("Save them to a folder first"), "{why}");
                assert!(!opened.load(Ordering::SeqCst), "no file was read");
                drop(obj);
                // SAFETY: matches OleInitialize.
                unsafe { OleUninitialize() };
            },
        );
    }

    // -------------------------------------------------------------- real input
    //
    // The tests below move and press the mouse for real, so they run only inside
    // Windows Sandbox (a throwaway Windows with its own mouse, keyboard, desktop
    // and clipboard): `node link/scripts/sandbox-input-test.mjs`. Anywhere else
    // they do nothing.

    /// True only inside Windows Sandbox, when the Sandbox test asked for it.
    pub(crate) fn in_sandbox() -> bool {
        let asked = std::env::var("EVANI_LINK_SANDBOX_TEST").as_deref() == Ok("1");
        let sandbox_user =
            std::env::var("USERNAME").is_ok_and(|u| u.eq_ignore_ascii_case("WDAGUtilityAccount"));
        if !(asked && sandbox_user) {
            eprintln!("skipped: real mouse input is only ever sent inside Windows Sandbox");
        }
        asked && sandbox_user
    }

    fn set_cursor(x: i32, y: i32) {
        use ::windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
        // SAFETY: plain call (inside Windows Sandbox only).
        unsafe { SetCursorPos(x, y) }.expect("the pointer moves");
    }

    /// Stops unless this is Windows Sandbox: real input is sent nowhere else.
    fn assert_sandbox() {
        assert!(
            in_sandbox(),
            "real mouse and keyboard input is only ever sent inside Windows Sandbox"
        );
    }

    /// Opens `folder` in File Explorer and puts its window where a test can reach
    /// it. Returns the window and its place on the screen.
    pub(crate) fn open_in_file_explorer(folder: &Path) -> (HWND, RECT) {
        use ::windows::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, GetWindowRect, GetWindowTextW, SWP_NOZORDER, SWP_SHOWWINDOW,
        };
        assert_sandbox();
        per_monitor_aware();
        let name = folder
            .file_name()
            .expect("a folder with a name")
            .to_string_lossy()
            .into_owned();
        // (It hands the folder to the running File Explorer and ends at once.)
        let _ = std::process::Command::new("explorer.exe")
            .arg(folder)
            .status()
            .expect("File Explorer opens the folder");
        let end = Instant::now() + Duration::from_secs(30);
        let hwnd = 'found: loop {
            let mut after: Option<HWND> = None;
            // SAFETY: plain calls; the title's buffer is ours.
            unsafe {
                while let Ok(h) = FindWindowExW(None, after, w!("CabinetWClass"), PCWSTR::null()) {
                    let mut title = [0u16; 512];
                    let n = GetWindowTextW(h, &mut title).max(0) as usize;
                    if String::from_utf16_lossy(&title[..n]).contains(&name) {
                        break 'found h;
                    }
                    after = Some(h);
                }
            }
            assert!(
                Instant::now() < end,
                "no File Explorer window showing {name} appeared"
            );
            std::thread::sleep(Duration::from_millis(200));
        };
        // Its first layout takes a moment.
        std::thread::sleep(Duration::from_secs(3));
        // SAFETY: plain calls on the window found above.
        let rect = unsafe {
            let _ = SetWindowPos(hwnd, None, 60, 60, 900, 600, SWP_NOZORDER | SWP_SHOWWINDOW);
            std::thread::sleep(Duration::from_millis(500));
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).unwrap();
            r
        };
        println!("File Explorer window at {rect:?}");
        (hwnd, rect)
    }

    /// Asks a window opened by a test to close.
    pub(crate) fn close_window(hwnd: HWND) {
        use ::windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        // SAFETY: plain call.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    /// A real click of the left button at a place on the screen.
    pub(crate) fn click_at(x: i32, y: i32) {
        assert_sandbox();
        set_cursor(x, y);
        std::thread::sleep(Duration::from_millis(250));
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTDOWN)]);
        std::thread::sleep(Duration::from_millis(60));
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
    }

    /// Ctrl+V on the real keyboard (scan codes, as a person's keys arrive).
    pub(crate) fn press_ctrl_v() {
        assert_sandbox();
        for (scan, up) in [(0x1D, false), (0x2F, false), (0x2F, true), (0x1D, true)] {
            send(&[key_input(scan, up)]);
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Moves the pointer the way the other computer's mouse does: small relative
    /// steps, injected.
    fn drag_about(steps: i32, dx: i32, dy: i32) {
        for _ in 0..steps {
            send(&[mouse_input(dx, dy, MOUSEEVENTF_MOVE)]);
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn start_drop_here(
        list: DragList,
        data: Vec<Option<Vec<u8>>>,
        downloads: Option<PathBuf>,
    ) -> (Arc<DragToken>, std::sync::mpsc::Receiver<DropEvent>) {
        let token = DragToken::new();
        let (tx, rx) = std::sync::mpsc::channel();
        OleDrag::new()
            .start(DropStart {
                list,
                token: token.clone(),
                open: opener(data),
                events: Arc::new(move |e| {
                    println!("drop event: {e:?}");
                    let _ = tx.send(e);
                }),
                downloads,
            })
            .expect("the drag thread starts");
        (token, rx)
    }

    /// Waits for the drag's end, letting go of the button if it never comes.
    fn outcome_of(rx: &std::sync::mpsc::Receiver<DropEvent>, limit: Duration) -> DragOutcome {
        let end = Instant::now() + limit;
        loop {
            match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(DropEvent::Ended(o)) => return o,
                Ok(_) => {}
                Err(_) => {
                    send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
                    panic!("the drag never ended");
                }
            }
        }
    }

    fn assert_copied(dir: &Path, want: &[(String, Vec<u8>)]) {
        for (name, bytes) in want {
            let p = dir.join(name);
            let got =
                std::fs::read(&p).unwrap_or_else(|e| panic!("{} is missing: {e}", p.display()));
            assert_eq!(
                blake3::hash(&got),
                blake3::hash(bytes),
                "{name} differs from what was sent"
            );
        }
    }

    fn screen_centre() -> (i32, i32) {
        use ::windows::Win32::UI::WindowsAndMessaging::{SM_CXSCREEN, SM_CYSCREEN};
        // SAFETY: plain calls.
        unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN) / 2,
                GetSystemMetrics(SM_CYSCREEN) / 2,
            )
        }
    }

    /// The receiving half for real: the drag starts under the pointer over the
    /// desktop, the pointer moves, the button goes up, and Windows copies the
    /// files to the Desktop folder.
    #[test]
    #[ignore = "real mouse input: only inside Windows Sandbox (scripts/sandbox-input-test.mjs)"]
    fn sandbox_a_drag_let_go_over_the_desktop_copies_the_files_there() {
        if !in_sandbox() {
            return;
        }
        per_monitor_aware();
        let desktop = PathBuf::from(std::env::var("USERPROFILE").unwrap()).join("Desktop");
        let (mut list, data) = sample();
        list.icon_png = Some(
            crate::platform::encode_png(96, 96, &[26, 176, 238, 255].repeat(96 * 96)).unwrap(),
        );
        let want = expected(&list, &data);
        let (cx, cy) = screen_centre();
        set_cursor(cx + 100, cy - 200);
        std::thread::sleep(Duration::from_millis(300));
        // The pointer keeps moving while the drag starts, as it does when the
        // other computer's mouse is dragging.
        let moving = std::thread::spawn(|| drag_about(60, 3, 2));
        std::thread::sleep(Duration::from_millis(100));
        let (_token, rx) = start_drop_here(list, data, None);
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(DropEvent::Pressed) => {}
            other => {
                send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
                panic!("the drag didn't start under the pointer: {other:?}");
            }
        }
        moving.join().unwrap();
        let before = preview::check_test_image();
        drag_about(20, 4, 3);
        std::thread::sleep(Duration::from_millis(300));
        let after = preview::check_test_image();
        assert_ne!(
            before, after,
            "The actual Windows drag thumbnail stayed behind."
        );
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
        let outcome = outcome_of(&rx, Duration::from_secs(60));
        preview::check_test_gone();
        println!("outcome: {outcome:?}");
        assert!(
            matches!(outcome, DragOutcome::Copied { files: 4, .. }),
            "expected the four files copied, got {outcome:?}"
        );
        assert_copied(&desktop, &want);
    }

    /// The same into a File Explorer window showing a folder.
    #[test]
    #[ignore = "real mouse input: only inside Windows Sandbox (scripts/sandbox-input-test.mjs)"]
    fn sandbox_a_drag_let_go_in_a_file_explorer_window_copies_the_files_there() {
        use ::windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetWindowRect, SWP_NOZORDER, SWP_SHOWWINDOW,
        };
        if !in_sandbox() {
            return;
        }
        per_monitor_aware();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Evani drop test");
        std::fs::create_dir_all(&folder).unwrap();
        // (It hands the folder to the running File Explorer and ends at once.)
        let _ = std::process::Command::new("explorer.exe")
            .arg(&folder)
            .status()
            .expect("File Explorer opens the folder");
        let end = Instant::now() + Duration::from_secs(30);
        let hwnd = loop {
            // SAFETY: plain call.
            if let Ok(h) = unsafe { FindWindowW(w!("CabinetWClass"), PCWSTR::null()) } {
                break h;
            }
            assert!(Instant::now() < end, "no File Explorer window appeared");
            std::thread::sleep(Duration::from_millis(200));
        };
        // Its first layout takes a moment.
        std::thread::sleep(Duration::from_secs(3));
        // SAFETY: plain calls on the window found above.
        let rect = unsafe {
            let _ = SetWindowPos(hwnd, None, 60, 60, 900, 600, SWP_NOZORDER | SWP_SHOWWINDOW);
            std::thread::sleep(Duration::from_millis(500));
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).unwrap();
            r
        };
        println!("File Explorer window at {rect:?}");
        let (list, data) = sample();
        let want = expected(&list, &data);
        // The files pane: right of the navigation pane, below the toolbars.
        set_cursor(
            rect.left + (rect.right - rect.left) * 2 / 3,
            rect.top + (rect.bottom - rect.top) * 2 / 3,
        );
        std::thread::sleep(Duration::from_millis(300));
        let (_token, rx) = start_drop_here(list, data, None);
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(DropEvent::Pressed) => {}
            other => {
                send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
                panic!("the drag didn't start under the pointer: {other:?}");
            }
        }
        drag_about(12, -3, -2);
        std::thread::sleep(Duration::from_millis(400));
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
        let outcome = outcome_of(&rx, Duration::from_secs(60));
        println!("outcome: {outcome:?}");
        assert!(
            matches!(outcome, DragOutcome::Copied { files: 4, .. }),
            "expected the four files copied, got {outcome:?}"
        );
        assert_copied(&folder, &want);
    }

    /// Let go over a window that takes no files: the files go to the Downloads
    /// folder (here a folder of the test's own), the owner's rule for a drop with
    /// no clear target.
    #[test]
    #[ignore = "real mouse input: only inside Windows Sandbox (scripts/sandbox-input-test.mjs)"]
    fn sandbox_a_drag_let_go_on_nothing_goes_to_downloads() {
        if !in_sandbox() {
            return;
        }
        per_monitor_aware();
        let dir = tempfile::tempdir().unwrap();
        let downloads = dir.path().join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let (cx, cy) = screen_centre();
        // A plain window that is no drop target, kept open by its own thread.
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let window = std::thread::spawn(move || {
            per_monitor_aware();
            let name = w!("EvaniLinkTestTakesNothing");
            // SAFETY: a window on this thread for the test.
            unsafe {
                class(name, Some(CreateSolidBrush(COLORREF(0x0040_4040))));
                let hwnd = popup(name, POINT { x: cx, y: cy }, 360).unwrap();
                while stop_rx.try_recv().is_err() {
                    pump(50);
                }
                let _ = DestroyWindow(hwnd);
            }
        });
        std::thread::sleep(Duration::from_millis(700));
        set_cursor(cx - 40, cy - 40);
        std::thread::sleep(Duration::from_millis(300));
        let (list, data) = sample();
        let want = expected(&list, &data);
        let (_token, rx) = start_drop_here(list, data, Some(downloads.clone()));
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(DropEvent::Pressed) => {}
            other => {
                send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
                panic!("the drag didn't start under the pointer: {other:?}");
            }
        }
        drag_about(15, 3, 3);
        std::thread::sleep(Duration::from_millis(300));
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
        let outcome = outcome_of(&rx, Duration::from_secs(60));
        println!("outcome: {outcome:?}");
        let _ = stop_tx.send(());
        let _ = window.join();
        assert!(
            matches!(outcome, DragOutcome::Downloads { files: 4, .. }),
            "expected the four files in Downloads, got {outcome:?}"
        );
        assert_copied(&downloads, &want);
    }

    /// A stand-in for the program a file is dragged from: a window that starts a
    /// real OLE drag of `file` (the shell's own data object) when it is pressed.
    /// Sends how its drag ended.
    fn drag_source_window(
        file: PathBuf,
        at: (i32, i32),
    ) -> std::sync::mpsc::Receiver<(HRESULT, DROPEFFECT)> {
        use ::windows::Win32::UI::Shell::BHID_DataObject;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            per_monitor_aware();
            // SAFETY: OLE and a window on this thread, for the test.
            unsafe {
                OleInitialize(None).unwrap();
                let name = w!("EvaniLinkTestDragSource");
                class(name, Some(CreateSolidBrush(COLORREF(0x0080_8000))));
                let hwnd = popup(name, POINT { x: at.0, y: at.1 }, 160).unwrap();
                let item: IShellItem =
                    SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None).unwrap();
                let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
                let source: IDropSource = Source {
                    token: DragToken::new(),
                    preview: None,
                }
                .into();
                let end = Instant::now() + Duration::from_secs(20);
                'wait: while Instant::now() < end {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        if msg.message == WM_LBUTTONDOWN && msg.hwnd == hwnd {
                            println!("source: pressed; its drag starts");
                            let mut effect = DROPEFFECT_NONE;
                            let hr = DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect);
                            println!("source: its drag ended {hr:?} {effect:?}");
                            let _ = tx.send((hr, effect));
                            break 'wait;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    MsgWaitForMultipleObjects(None, false, 20, QS_ALLINPUT);
                }
                let _ = DestroyWindow(hwnd);
                OleUninitialize();
            }
        });
        rx
    }

    /// The sending half for real: a real OLE drag of a real file is going on; the
    /// catcher comes up under the pointer, learns the file and ends that drag.
    #[test]
    #[ignore = "real mouse input: only inside Windows Sandbox (scripts/sandbox-input-test.mjs)"]
    fn sandbox_the_catcher_learns_the_files_of_a_real_drag_and_ends_it() {
        if !in_sandbox() {
            return;
        }
        per_monitor_aware();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dragged.txt");
        std::fs::write(&file, b"dragged across").unwrap();
        let (cx, cy) = screen_centre();
        let at = (cx - 250, cy);
        let ended = drag_source_window(file.clone(), at);
        std::thread::sleep(Duration::from_millis(800));
        set_cursor(at.0, at.1);
        std::thread::sleep(Duration::from_millis(200));
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTDOWN)]);
        std::thread::sleep(Duration::from_millis(200));
        // Dragged out of its window, towards "the edge".
        drag_about(30, 6, 0);
        let here = cursor().unwrap();
        println!(
            "the pointer is at {},{}; the catcher goes out",
            here.x, here.y
        );
        let spool = dir.path().join("spool");
        let caught = OleDrag::new().catch((here.x, here.y), drag::CATCH_WAIT, &spool);
        println!("caught: {caught:?}");
        let source_end = ended.recv_timeout(Duration::from_secs(3));
        // The real button "is still held" by the person: let go of it now.
        send(&[mouse_input(0, 0, MOUSEEVENTF_LEFTUP)]);
        assert_eq!(
            caught,
            Catch::Files(vec![file]),
            "the catcher didn't learn the dragged file"
        );
        let (hr, effect) = source_end.expect("the drag on this computer was not ended");
        assert!(
            hr == DRAGDROP_S_CANCEL || (hr == DRAGDROP_S_DROP && effect == DROPEFFECT_NONE),
            "the drag here should have ended without a copy: {hr:?} {effect:?}"
        );
    }
}
