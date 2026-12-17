//! Keeping the computer awake while it runs a job for a peer on mains power
//! (BUILD-PLAN M3 "Keep awake", used by M7; SPEC 8.1 "Staying awake for a job",
//! SPEC 9.1 "A power request keeps the laptop awake while a job runs").
//!
//! - Windows: `PowerCreateRequest` + `PowerSetRequest(PowerRequestSystemRequired)`.
//!   It shows in `powercfg /requests` under SYSTEM with the reason text (M3 check 7).
//! - macOS: `IOPMAssertionCreateWithName(PreventUserIdleSystemSleep)`; it shows in
//!   `pmset -g assertions`.
//!
//! It only stops *idle* sleep: closing the lid or choosing Sleep still sleeps.
//! Released when the [`KeepAwake`] value drops. The setting
//! `keep_awake_for_jobs` (see [`crate::settings`]) turns it off: use
//! [`KeepAwake::acquire_if`].

/// Problems asking the system to stay awake. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum KeepAwakeError {
    #[error("Evani.Link couldn't ask the computer to stay awake: {0}")]
    Os(String),
    #[error("Keeping the computer awake isn't supported on this system.")]
    Unsupported,
}

/// An active keep-awake request. Dropping it lets the computer sleep again.
#[derive(Debug)]
pub struct KeepAwake {
    _inner: imp::Request,
}

/// The reason text the system shows while a job runs.
pub fn job_reason(peer_name: &str) -> String {
    format!("Evani.Link is running a job for {peer_name}.")
}

impl KeepAwake {
    /// Asks the system not to sleep from idleness until this value drops.
    pub fn acquire(reason: &str) -> Result<Self, KeepAwakeError> {
        Ok(KeepAwake {
            _inner: imp::acquire(reason)?,
        })
    }

    /// As [`KeepAwake::acquire`], but only when the setting is on.
    pub fn acquire_if(enabled: bool, reason: &str) -> Result<Option<Self>, KeepAwakeError> {
        if enabled {
            Self::acquire(reason).map(Some)
        } else {
            Ok(None)
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE},
            System::{
                Power::{
                    PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired,
                    PowerSetRequest,
                },
                SystemServices::POWER_REQUEST_CONTEXT_VERSION,
                Threading::{
                    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
                },
            },
        },
        core::PWSTR,
    };

    use super::KeepAwakeError;

    #[derive(Debug)]
    pub(super) struct Request {
        handle: HANDLE,
        _reason: Vec<u16>,
    }
    // SAFETY: a power request handle is a kernel object reference usable from any
    // thread; the reason buffer is owned and never changed.
    unsafe impl Send for Request {}
    // SAFETY: as above.
    unsafe impl Sync for Request {}

    pub(super) fn acquire(reason: &str) -> Result<Request, KeepAwakeError> {
        let mut wide: Vec<u16> = reason.encode_utf16().chain(std::iter::once(0)).collect();
        let ctx = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(wide.as_mut_ptr()),
            },
        };
        // SAFETY: `ctx` and the string it points to live across the call.
        let handle =
            unsafe { PowerCreateRequest(&ctx) }.map_err(|e| KeepAwakeError::Os(e.message()))?;
        // SAFETY: `handle` is the request just made.
        if let Err(e) = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) } {
            // SAFETY: closes the request we own.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(KeepAwakeError::Os(e.message()));
        }
        Ok(Request {
            handle,
            _reason: wide,
        })
    }

    impl Drop for Request {
        fn drop(&mut self) {
            // SAFETY: the request was set in `acquire`; cleared and closed once here.
            unsafe {
                let _ = PowerClearRequest(self.handle, PowerRequestSystemRequired);
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::KeepAwakeError;
    use crate::sys_macos::{
        CfString, IOPMAssertionCreateWithName, IOPMAssertionID, IOPMAssertionRelease,
        kIOPMAssertionLevelOn,
    };

    #[derive(Debug)]
    pub(super) struct Request {
        id: IOPMAssertionID,
    }

    pub(super) fn acquire(reason: &str) -> Result<Request, KeepAwakeError> {
        let kind = CfString::new("PreventUserIdleSystemSleep")
            .ok_or_else(|| KeepAwakeError::Os("the request type can't be made".into()))?;
        let name = CfString::new(reason)
            .ok_or_else(|| KeepAwakeError::Os("the reason text can't be made".into()))?;
        let mut id: IOPMAssertionID = 0;
        // SAFETY: both CFStrings live across the call; `id` is written on success.
        let r = unsafe {
            IOPMAssertionCreateWithName(kind.get(), kIOPMAssertionLevelOn, name.get(), &mut id)
        };
        if r != 0 {
            return Err(KeepAwakeError::Os(format!("IOKit error {r:#x}")));
        }
        Ok(Request { id })
    }

    impl Drop for Request {
        fn drop(&mut self) {
            // SAFETY: releases the assertion made in `acquire`, once.
            unsafe {
                IOPMAssertionRelease(self.id);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::KeepAwakeError;

    #[derive(Debug)]
    pub(super) struct Request;

    pub(super) fn acquire(_reason: &str) -> Result<Request, KeepAwakeError> {
        Err(KeepAwakeError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_turns_it_off() {
        assert!(KeepAwake::acquire_if(false, "test").unwrap().is_none());
    }

    #[test]
    fn job_reason_is_a_sentence() {
        assert_eq!(
            job_reason("Omen 16"),
            "Evani.Link is running a job for Omen 16."
        );
    }

    /// Takes and releases a real power request (it only blocks idle sleep for the
    /// moment the test runs; it never puts this PC to sleep).
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn request_is_taken_and_released() {
        let k = KeepAwake::acquire("Evani.Link test: keep-awake request").unwrap();
        drop(k);
        let again = KeepAwake::acquire_if(true, "Evani.Link test: again").unwrap();
        assert!(again.is_some());
    }
}
