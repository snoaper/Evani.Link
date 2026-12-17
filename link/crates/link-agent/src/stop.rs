//! Asking a running agent to stop, before the local API exists (BUILD-PLAN M3:
//! "`uninstall` stops the agent"; the M9 updater and the M12a uninstaller use it too).
//!
//! - Windows: a named event `Local\evani-link-stop-<instance id>`. The agent creates
//!   it at start and waits on it; [`request_stop`] opens and sets it.
//! - macOS and other Unix systems: `SIGTERM` to the process ID in the heartbeat file,
//!   sent only while the one-agent lock is held, so a recycled process ID is never
//!   signalled. The agent treats `SIGTERM` as the end of the session
//!   ([`crate::os_events`]), which is also what launchd sends.
//!
//! Once M4 lands, the CLI may prefer an API call; this stays as the fallback for a
//! hung API and for the updater.

use std::time::{Duration, Instant};

use crate::{paths::AgentDirs, single_instance::InstanceLock};

/// Outcome of [`request_stop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRequest {
    /// No agent runs with this settings folder.
    NotRunning,
    /// The agent was asked to stop.
    Sent,
}

/// Problems asking the agent to stop. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum StopError {
    #[error("Evani.Link couldn't ask the running agent to stop: {0}")]
    Os(String),
    #[error(
        "Evani.Link is running but hasn't said which process it is yet. Try again in a few seconds."
    )]
    NoHeartbeat,
}

/// The Windows event name for a settings folder.
pub fn event_name(dirs: &AgentDirs) -> String {
    format!("Local\\evani-link-stop-{}", dirs.instance_id())
}

/// Asks the agent that uses `dirs` to stop cleanly. Returns at once; use
/// [`wait_for_exit`] to wait for it.
pub fn request_stop(dirs: &AgentDirs) -> Result<StopRequest, StopError> {
    if !InstanceLock::is_held(dirs) {
        return Ok(StopRequest::NotRunning);
    }
    imp::request(dirs)
}

/// Waits until no agent holds the lock for `dirs`, up to `timeout`. True if it
/// stopped. The agent deletes its heartbeat file before it lets the lock go.
pub fn wait_for_exit(dirs: &AgentDirs, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if !InstanceLock::is_held(dirs) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The agent's side: resolves when someone calls [`request_stop`].
pub struct StopListener {
    inner: imp::Listener,
}

impl StopListener {
    /// Starts listening. Call once, after taking the one-agent lock.
    pub fn start(dirs: &AgentDirs) -> Result<Self, StopError> {
        Ok(StopListener {
            inner: imp::Listener::start(dirs)?,
        })
    }

    /// Waits for a stop request. On macOS and other Unix systems a stop request is a
    /// `SIGTERM`, which arrives as [`crate::OsEvent::SessionEnding`] instead, so this
    /// never resolves there.
    pub async fn requested(&mut self) {
        self.inner.requested().await
    }
}

#[cfg(windows)]
mod imp {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::JoinHandle,
    };

    use tokio::sync::oneshot;
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
            System::Threading::{
                CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, ResetEvent, SetEvent,
                WaitForSingleObject,
            },
        },
        core::HSTRING,
    };

    use super::{StopError, StopRequest, event_name};
    use crate::paths::AgentDirs;

    struct EventHandle(HANDLE);
    // SAFETY: an event handle is a kernel object reference usable from any thread.
    unsafe impl Send for EventHandle {}
    // SAFETY: as above; SetEvent and waits are thread-safe.
    unsafe impl Sync for EventHandle {}
    impl Drop for EventHandle {
        fn drop(&mut self) {
            // SAFETY: closed once, by its only owner.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub(super) fn request(dirs: &AgentDirs) -> Result<StopRequest, StopError> {
        let name = HSTRING::from(event_name(dirs));
        // SAFETY: plain Win32 calls; the handle is closed by EventHandle.
        let h = match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &name) } {
            Ok(h) => EventHandle(h),
            // The lock is held but the event isn't made yet: the agent is starting.
            Err(_) => return Err(StopError::NoHeartbeat),
        };
        // SAFETY: valid event handle with modify rights.
        unsafe { SetEvent(h.0) }.map_err(|e| StopError::Os(e.message()))?;
        Ok(StopRequest::Sent)
    }

    pub(super) struct Listener {
        event: Arc<EventHandle>,
        closing: Arc<AtomicBool>,
        rx: Option<oneshot::Receiver<()>>,
        thread: Option<JoinHandle<()>>,
    }

    impl Listener {
        pub(super) fn start(dirs: &AgentDirs) -> Result<Self, StopError> {
            let name = HSTRING::from(event_name(dirs));
            // Manual reset, not set. If an old event of the same name is still open
            // somewhere (a stop request from before), clear it so it can't stop us.
            // SAFETY: plain Win32 calls with a valid name.
            let event = unsafe { CreateEventW(None, true, false, &name) }
                .map(EventHandle)
                .map_err(|e| StopError::Os(e.message()))?;
            // SAFETY: valid event handle we own.
            unsafe { ResetEvent(event.0) }.map_err(|e| StopError::Os(e.message()))?;
            let event = Arc::new(event);
            let closing = Arc::new(AtomicBool::new(false));
            let (tx, rx) = oneshot::channel();
            let (ev, cl) = (event.clone(), closing.clone());
            let thread = std::thread::Builder::new()
                .name("evani-stop-listener".into())
                .spawn(move || {
                    // SAFETY: the handle stays open while `ev` lives.
                    let r = unsafe { WaitForSingleObject(ev.0, INFINITE) };
                    if r == WAIT_OBJECT_0 && !cl.load(Ordering::SeqCst) {
                        let _ = tx.send(());
                    }
                })
                .map_err(|e| StopError::Os(e.to_string()))?;
            Ok(Listener {
                event,
                closing,
                rx: Some(rx),
                thread: Some(thread),
            })
        }

        pub(super) async fn requested(&mut self) {
            match self.rx.as_mut() {
                Some(rx) => {
                    if rx.await.is_err() {
                        // The listener thread ended without a request: never resolve.
                        self.rx = None;
                        std::future::pending::<()>().await
                    }
                }
                None => std::future::pending::<()>().await,
            }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            self.closing.store(true, Ordering::SeqCst);
            // Wake the waiting thread so it can end.
            // SAFETY: valid event handle we own.
            unsafe {
                let _ = SetEvent(self.event.0);
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::{StopError, StopRequest};
    use crate::{heartbeat, paths::AgentDirs, process};

    pub(super) fn request(dirs: &AgentDirs) -> Result<StopRequest, StopError> {
        let hb = heartbeat::read(&dirs.heartbeat_file())
            .map_err(|e| StopError::Os(e.to_string()))?
            .ok_or(StopError::NoHeartbeat)?;
        if !process::pid_alive(hb.pid) {
            return Err(StopError::NoHeartbeat);
        }
        let pid = libc::pid_t::try_from(hb.pid).map_err(|_| StopError::NoHeartbeat)?;
        // SAFETY: sends SIGTERM to the agent's process; the lock check above makes
        // sure an agent for this folder is running.
        let r = unsafe { libc::kill(pid, libc::SIGTERM) };
        if r != 0 {
            return Err(StopError::Os(std::io::Error::last_os_error().to_string()));
        }
        Ok(StopRequest::Sent)
    }

    pub(super) struct Listener;

    impl Listener {
        pub(super) fn start(_dirs: &AgentDirs) -> Result<Self, StopError> {
            Ok(Listener)
        }

        pub(super) async fn requested(&mut self) {
            std::future::pending::<()>().await
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::{StopError, StopRequest};
    use crate::paths::AgentDirs;

    pub(super) fn request(_dirs: &AgentDirs) -> Result<StopRequest, StopError> {
        Ok(StopRequest::NotRunning)
    }

    pub(super) struct Listener;

    impl Listener {
        pub(super) fn start(_dirs: &AgentDirs) -> Result<Self, StopError> {
            Ok(Listener)
        }

        pub(super) async fn requested(&mut self) {
            std::future::pending::<()>().await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::test_dir;

    #[test]
    fn stopping_when_nothing_runs_says_so() {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        assert_eq!(request_stop(&d).unwrap(), StopRequest::NotRunning);
        assert!(wait_for_exit(&d, Duration::from_millis(10)));
    }

    /// The in-process round trip of the Windows stop event: the listener resolves
    /// after `request_stop`.
    #[cfg(windows)]
    #[tokio::test]
    async fn stop_event_reaches_the_listener() {
        let t = test_dir();
        let d = AgentDirs::under(t.path());
        d.create_all().unwrap();
        let _lock = InstanceLock::acquire(&d).unwrap();
        let mut l = StopListener::start(&d).unwrap();
        assert_eq!(request_stop(&d).unwrap(), StopRequest::Sent);
        tokio::time::timeout(Duration::from_secs(5), l.requested())
            .await
            .expect("stop request arrives");
    }
}
