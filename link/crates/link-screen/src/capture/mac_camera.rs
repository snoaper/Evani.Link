//! AVFoundation capture. Requesting access is separate from opening hardware.
use super::{CAMERA_BLOCKED, CAMERA_BUSY, Capturer, Frame};
use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn evani_media_access(video: bool, request: bool) -> i32;
    fn evani_camera_open(error: *mut i32) -> *mut c_void;
    fn evani_camera_read(
        handle: *mut c_void,
        dst: *mut u8,
        capacity: usize,
        width: *mut u32,
        height: *mut u32,
    ) -> bool;
    fn evani_camera_close(handle: *mut c_void);
}

pub fn media_authorized(video: bool) -> bool {
    // SAFETY: value arguments only. Never asks or opens the device.
    unsafe { evani_media_access(video, false) == 1 }
}

/// The local owner explicitly enabled this device. Run on a blocking thread.
pub fn request_media_access(video: bool) -> Result<(), String> {
    // SAFETY: value arguments only. AVFoundation owns the completion handler.
    match unsafe { evani_media_access(video, true) } {
        1 => Ok(()),
        -1 => Err("The permission request timed out. Check System Settings and try again.".into()),
        _ if video => Err(CAMERA_BLOCKED.into()),
        _ => Err("Allow Evani.Link in System Settings > Privacy & Security > Microphone on the Mac that is sharing.".into()),
    }
}

struct Camera {
    handle: NonNull<c_void>,
    frame: Frame,
}

// SAFETY: used by a single capture thread. The Objective-C delegate serializes
// access to its retained pixel buffer. No Rust memory escapes the read call.
unsafe impl Send for Camera {}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: the unique retained handle is consumed exactly once.
        unsafe { evani_camera_close(self.handle.as_ptr()) };
    }
}

pub(super) fn open() -> anyhow::Result<Box<dyn Capturer>> {
    let mut error = 0;
    // SAFETY: a valid out parameter. Null results have no resources to release.
    let handle = NonNull::new(unsafe { evani_camera_open(&mut error) }).ok_or_else(|| {
        anyhow::anyhow!(
            "{}",
            match error {
                1 => CAMERA_BLOCKED,
                2 => "No built-in or connected physical camera was found on this Mac.",
                3 => CAMERA_BUSY,
                _ => "This camera cannot provide a supported video size.",
            }
        )
    })?;
    Ok(Box::new(Camera {
        handle,
        frame: Frame::new(1280, 720),
    }))
}

impl Capturer for Camera {
    fn method(&self) -> &'static str {
        "AVFoundation camera"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        let f = &mut self.frame;
        if !media_authorized(true) {
            anyhow::bail!(CAMERA_BLOCKED);
        }
        // SAFETY: the handle is live and exclusively owned. The bridge checks
        // width, height, pitch and capacity before copying exactly w*h*4 bytes.
        let ok = unsafe {
            evani_camera_read(
                self.handle.as_ptr(),
                f.data.as_mut_ptr(),
                f.data.capacity(),
                &mut f.width,
                &mut f.height,
            )
        };
        anyhow::ensure!(
            ok && (1..=1280).contains(&f.width) && (1..=720).contains(&f.height),
            "The Mac camera stopped sending pictures."
        );
        f.stride = f.width as usize * 4;
        let size = f.stride * f.height as usize;
        anyhow::ensure!(
            size <= f.data.capacity(),
            "Unexpected Mac camera frame size."
        );
        // SAFETY: only successful reads reach here. Every byte in this range
        // has just been initialized by the synchronous copy above.
        unsafe { f.data.set_len(size) };
        Ok(f)
    }
}
