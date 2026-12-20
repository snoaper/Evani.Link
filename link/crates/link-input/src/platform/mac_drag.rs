//! AppKit delivers Finder URLs and requests promised files on drop. It owns
//! the opaque context until the native session and its last promise finish.
use super::promise;
use crate::{
    drag::{Catch, DropEvent, DropStart, FileDrag},
    proto::DragOutcome,
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static DRAGGING: AtomicBool = AtomicBool::new(false);
pub(super) fn dragging() -> bool {
    DRAGGING.load(Ordering::Acquire)
}

unsafe extern "C" {
    fn el_pump() -> bool;
    fn el_button(n: u32) -> bool;
    fn el_catch(x: i32, y: i32, wait_ms: u32, dst: *mut u8, capacity: usize) -> usize;
    fn el_icon(path: *const c_char, dst: *mut u8, capacity: usize) -> usize;
    fn el_start(ctx: *mut c_void, manifest: *const u8, size: usize, image: *const u8, len: usize);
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
    fn start(&self, start: DropStart) -> Result<(), String> {
        let items: Vec<_> = start
            .list
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.path.len() == 1)
            .map(
                |(i, item)| serde_json::json!({"index":i,"name":item.path[0],"folder":item.folder}),
            )
            .collect();
        let data = serde_json::to_vec(&items).map_err(|e| e.to_string())?;
        let image = start
            .list
            .icon_png
            .as_deref()
            .and_then(super::validated_thumbnail)
            .unwrap_or_default();
        let ctx = Box::into_raw(Box::new(start)).cast();
        // SAFETY: the bridge copies the two buffers synchronously, then owns
        // this box and calls el_finish exactly once, after all writes.
        unsafe { el_start(ctx, data.as_ptr(), data.len(), image.as_ptr(), image.len()) }
        Ok(())
    }
}

// SAFETY for the native exports below: the only caller is native/drag.m.
// It keeps the context alive through every operation and serializes completion.
#[unsafe(no_mangle)]
unsafe extern "C" fn el_cancelled(ctx: *const DropStart) -> bool {
    unsafe { &*ctx }.token.cancelled()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn el_pressed(ctx: *const DropStart) {
    let drag = unsafe { &*ctx };
    DRAGGING.store(true, Ordering::Release);
    drag.token.set_dragging();
    (drag.events)(DropEvent::Pressed);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn el_released(ctx: *const DropStart, accepted: bool) {
    DRAGGING.store(false, Ordering::Release);
    let drag = unsafe { &*ctx };
    if accepted && !drag.token.cancelled() {
        drag.token.set_dropped();
        (drag.events)(DropEvent::Dropped);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn el_write(ctx: *const DropStart, index: usize, path: *const c_char) -> bool {
    if path.is_null() {
        return false;
    }
    let path = unsafe { CStr::from_ptr(path) };
    let dest = Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()));
    let s = unsafe { &*ctx };
    if !dest.is_absolute() || s.token.cancelled() {
        return false;
    }
    s.token.set_dropped();
    promise::write_root(s, index, dest).is_ok()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn el_finish(ctx: *mut DropStart, result: i32) {
    let s = unsafe { Box::from_raw(ctx) };
    let outcome = match result {
        1 => DragOutcome::Copied {
            files: s.list.items.iter().filter(|i| !i.folder).count() as u32,
            bytes: s.list.total_bytes,
        },
        0 => DragOutcome::Cancelled,
        _ => DragOutcome::Failed(
            "Finder couldn't finish the drop. Check the destination and try again.".into(),
        ),
    };
    s.token.set_done();
    (s.events)(DropEvent::Ended(outcome));
}
