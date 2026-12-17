//! The agent's one call endpoint. This deliberately cannot open a default
//! playback device, even when the driver disappears in the middle of a call.
use crate::PCM_FRAME_BYTES;

pub const BUNDLED: bool = cfg!(any(
    target_os = "macos",
    all(windows, evani_signed_microphone)
));

#[cfg(windows)]
type Handle = usize;
#[cfg(not(windows))]
type Handle = u32;

#[cfg(any(windows, target_os = "macos"))]
mod native {
    use super::Handle;
    unsafe extern "C" {
        #[cfg(windows)]
        fn evani_mic_close(id: Handle);
        fn evani_mic_device() -> Handle;
        fn evani_mic_running(id: Handle) -> i32;
        fn evani_mic_push(id: Handle, pcm: *const u8, flags: u32) -> i32;
    }

    pub fn find() -> Handle {
        // SAFETY: returns an opaque object ID or zero. No pointers escape.
        unsafe { evani_mic_device() }
    }

    #[cfg(windows)]
    pub fn close(id: Handle) {
        // SAFETY: this is the unique handle from find(), released by Drop.
        unsafe { evani_mic_close(id) }
    }

    pub fn running(id: Handle) -> i32 {
        // SAFETY: each backend checks the ID or handle before reading device state.
        unsafe { evani_mic_running(id) }
    }

    pub fn push(id: Handle, pcm: Option<&[u8; super::PCM_FRAME_BYTES]>, flags: u32) -> bool {
        // SAFETY: exactly one validated s16le frame, copied synchronously by the client.
        unsafe { evani_mic_push(id, pcm.map_or(std::ptr::null(), |f| f.as_ptr()), flags) == 0 }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod native {
    pub fn find() -> u32 {
        0
    }
    pub fn running(_: u32) -> i32 {
        -1
    }
    pub fn push(_: u32, _: Option<&[u8; super::PCM_FRAME_BYTES]>, _: u32) -> bool {
        false
    }
}

/// The actual device handle and whether the agent has scheduled a frame.
pub struct Endpoint {
    id: Handle,
    sent: bool,
}

impl Endpoint {
    pub fn find() -> Option<Self> {
        let id = native::find();
        (id != 0).then_some(Self { id, sent: false })
    }
    #[cfg(feature = "isolated-desktop-test")]
    pub fn isolated() -> Self {
        Self { id: 0, sent: false }
    }

    pub fn reading(&self) -> Result<bool, String> {
        #[cfg(feature = "isolated-desktop-test")]
        if self.id == 0 {
            return Ok(true);
        }
        match native::running(self.id) {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("Evani.Link Microphone is disconnected.".into()),
        }
    }

    pub fn push(&mut self, data: &[u8], gap: bool) -> Result<(), String> {
        let pcm: &[u8; PCM_FRAME_BYTES] =
            data.try_into().map_err(|_| "Invalid microphone frame.")?;
        #[cfg(feature = "isolated-desktop-test")]
        if self.id == 0 {
            return Ok(());
        }
        if !native::push(self.id, Some(pcm), u32::from(gap || !self.sent)) {
            return Err("Evani.Link Microphone stopped accepting sound. Check setup.".into());
        }
        self.sent = true;
        Ok(())
    }

    pub fn mute(&mut self) {
        if self.sent {
            native::push(self.id, None, 2);
            self.sent = false;
        }
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        self.mute();
        #[cfg(windows)]
        native::close(self.id);
    }
}
