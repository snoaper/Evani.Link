//! Finder starts outbound drags. For inbound drags Link owns the thumbnail
//! until the real local or paired mouse button is released.
use super::promise;
use crate::{
    drag::{Catch, DropEvent, DropStart, FileDrag},
    proto::DragOutcome,
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

unsafe extern "C" {
    fn el_pump() -> bool;
    fn el_button(n: u32) -> bool;
    fn el_tab_address(dst: *mut c_char, capacity: usize) -> u64;
    fn el_take_tab(sequence: u64) -> bool;
    fn el_site_badge(host: *const c_char) -> *mut c_void;
    fn el_close_site_badge(handle: *mut c_void);
    fn el_catch(x: i32, y: i32, wait_ms: u32, dst: *mut u8, capacity: usize) -> usize;
    fn el_icon(path: *const c_char, dst: *mut u8, capacity: usize) -> usize;
    fn el_preview(
        image: *const u8,
        len: usize,
        name: *const c_char,
        count: usize,
        folder: bool,
    ) -> *mut c_void;
    fn el_finish_preview(
        handle: *mut c_void,
        commit: bool,
        x: i32,
        y: i32,
        out: *mut c_char,
        cap: usize,
    ) -> i32;
}

pub fn pump() -> bool {
    // SAFETY: el_pump verifies the current thread is main before touching AppKit.
    unsafe { el_pump() }
}

pub struct MacDrag;
impl FileDrag for MacDrag {
    fn open_website(&self, address: &str) -> bool {
        crate::website::open(address)
    }
    fn preview_website(&self, host: &str) -> Option<Box<dyn Send + Sync>> {
        let host = CString::new(host).ok()?;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("evani-web-badge".into())
            .spawn(move || {
                if rx.try_recv() != Err(std::sync::mpsc::TryRecvError::Empty) {
                    return;
                }
                // SAFETY: native functions dispatch AppKit work to the main queue.
                // This worker owns and releases the retained badge exactly once.
                let handle = unsafe { el_site_badge(host.as_ptr()) };
                if !handle.is_null() {
                    let _ = rx.recv();
                    unsafe { el_close_site_badge(handle) };
                }
            })
            .ok()?;
        Some(Box::new(tx))
    }
    fn supported(&self) -> bool {
        true
    }
    fn left_down(&self) -> bool {
        // SAFETY: plain Core Graphics queries.
        unsafe { el_button(0) }
    }
    fn other_button_down(&self) -> bool {
        // SAFETY: valid Core Graphics button indices.
        (1..=4).any(|n| unsafe { el_button(n) })
    }
    fn catch(&self, at: (i32, i32), wait: Duration, _: &Path) -> Catch {
        let mut address = [0u8; 8193];
        // SAFETY: the lookup is bounded by the supplied size. The native
        // commit verifies this exact press and browser are still active.
        let sequence = unsafe { el_tab_address(address.as_mut_ptr().cast(), address.len()) };
        if sequence != 0
            && let Ok(raw) = CStr::from_bytes_until_nul(&address)
            && let Some(url) = raw.to_str().ok().and_then(crate::website::checked)
            && unsafe { el_take_tab(sequence) }
        {
            return Catch::Website(url);
        }
        let mut bytes = vec![0; 4 * 1024 * 1024];
        // SAFETY: the native call bounds the copy, retains no pointer to bytes.
        let n = unsafe {
            el_catch(
                at.0,
                at.1,
                wait.as_millis() as u32,
                bytes.as_mut_ptr(),
                bytes.len(),
            )
        };
        if n == 0 {
            return Catch::Nothing;
        }
        let Some(data) = bytes.get(..n) else {
            return Catch::Refused("Too many files in this drag.".into());
        };
        if let Ok(url) = serde_json::from_slice::<String>(data) {
            return Catch::Website(url);
        }
        let paths = serde_json::from_slice::<Vec<PathBuf>>(data).unwrap_or_default();
        if paths.is_empty() || paths.iter().any(|p| !p.is_absolute()) {
            return Catch::Nothing;
        }
        Catch::Files(paths)
    }
    fn icon(&self, path: &Path) -> Option<(u32, u32, Vec<u8>)> {
        let p = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut bytes = vec![0; 256 * 1024];
        // SAFETY: both buffers are live for the duration of this bounded call.
        let n = unsafe { el_icon(p.as_ptr(), bytes.as_mut_ptr(), bytes.len()) };
        super::decode_png(bytes.get(..n)?).ok()
    }
    fn pointer_drop(&self) -> bool {
        true
    }

    fn start(&self, start: DropStart) -> Result<(), String> {
        std::thread::Builder::new()
            .name("evani-mac-drop".into())
            .spawn(move || {
                let outcome = run_preview(&start);
                start.token.set_done();
                (start.events)(DropEvent::Ended(outcome));
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

fn run_preview(start: &DropStart) -> DragOutcome {
    let mut roots = start.list.items.iter().filter(|item| item.path.len() == 1);
    let Some(first) = roots.next() else {
        return DragOutcome::NotTaken;
    };
    let Ok(name) = CString::new(first.path[0].as_str()) else {
        return DragOutcome::NotTaken;
    };
    let image = start
        .list
        .icon_png
        .as_deref()
        .and_then(super::validated_thumbnail)
        .unwrap_or_default();
    if start.token.cancelled() {
        return DragOutcome::Cancelled;
    }
    // SAFETY: the main queue copies both live buffers before this call
    // returns. No native object retains a Rust pointer.
    let handle = unsafe {
        el_preview(
            image.as_ptr(),
            image.len(),
            name.as_ptr(),
            1 + roots.count(),
            first.folder,
        )
    };
    if handle.is_null() {
        return DragOutcome::Failed("The Mac couldn't display the incoming file preview.".into());
    }
    start.token.set_dragging();
    (start.events)(DropEvent::Pressed);
    let point = start.token.wait_release(crate::drag::SERVE_IDLE);
    let (x, y) = point.unwrap_or_default();
    let mut out = vec![0u8; 4096];
    // SAFETY: the sole owner of handle consumes it here. The native side
    // dismisses the preview on every path and bounds its copy to out.len().
    let result = unsafe {
        el_finish_preview(
            handle,
            point.is_some(),
            x,
            y,
            out.as_mut_ptr().cast(),
            out.len(),
        )
    };
    if point.is_none() || start.token.cancelled() {
        return DragOutcome::Cancelled;
    }
    if result == 0 {
        return DragOutcome::Failed(
            "Release on the Mac desktop, in an open Finder folder or on Copy to Desktop.".into(),
        );
    }
    let Some(path) = CStr::from_bytes_until_nul(&out)
        .ok()
        .map(|s| Path::new(std::ffi::OsStr::from_bytes(s.to_bytes())))
        .filter(|p| p.is_absolute() && result == 1)
    else {
        return DragOutcome::Failed("The Mac couldn't identify the drop folder.".into());
    };
    (start.events)(DropEvent::Dropped);
    match promise::copy_items(start, path) {
        Ok(()) => DragOutcome::Copied {
            files: start.list.items.iter().filter(|i| !i.folder).count() as u32,
            bytes: start.list.total_bytes,
        },
        Err(_) if start.token.cancelled() => DragOutcome::Cancelled,
        Err(message) => DragOutcome::Failed(message),
    }
}
