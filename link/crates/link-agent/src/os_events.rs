//! Sleep, wake, screen, network and end-of-session notices, on one channel
//! (BUILD-PLAN M3 "Sleep and wake", "Session end", check 3; SPEC 8.1, 9.1, 9.2).
//!
//! | Event | Windows | macOS |
//! |---|---|---|
//! | [`OsEvent::Suspend`], [`OsEvent::Resume`] | `PowerRegisterSuspendResumeNotification` (a callback, no window) | `IORegisterForSystemPower`; will-sleep is answered with `IOAllowPowerChange` within [`SUSPEND_GRACE`] |
//! | [`OsEvent::DisplayOff`], [`OsEvent::DisplayOn`] | `PowerSettingRegisterNotification(GUID_CONSOLE_DISPLAY_STATE)` | not sent (see below) |
//! | [`OsEvent::NetworkChanged`] | `NotifyIpInterfaceChange` and `NotifyUnicastIpAddressChange` | the interface address list, checked every 2 s |
//! | [`OsEvent::SessionEnding`] | a hidden window that receives `WM_QUERYENDSESSION` / `WM_ENDSESSION` | `SIGTERM` (launchd sends it at sign-out and on `bootout`) |
//!
//! Notes:
//! - **Windows window.** The plan says a message-only window, but Windows doesn't
//!   send end-of-session messages to message-only (`HWND_MESSAGE`) windows: they
//!   receive no broadcasts. So it is a top-level window that is never shown
//!   (`WS_EX_TOOLWINDOW`, no `WS_VISIBLE`): no taskbar button, nothing on screen.
//!   The same messages arrive when an installer or updater uses the Restart Manager
//!   to close the agent, so that path shuts down cleanly too.
//! - **Giving the agent a moment.** On a will-sleep or end-of-session notice the
//!   callback waits (up to [`SUSPEND_GRACE`] or [`SESSION_END_GRACE`]) until the agent
//!   calls [`OsEvents::suspend_handled`] or [`OsEvents::session_end_handled`], so
//!   `Goodbye (sleeping)` can go out before the system sleeps (SPEC 8.1).
//! - **Network changes** come in bursts; they are reported once the network has been
//!   quiet for [`NETWORK_SETTLE`].
//! - **macOS fallbacks.** The network watch reads the interface addresses
//!   (`getifaddrs`) every 2 s instead of Network.framework's `nw_path_monitor`, which
//!   needs Objective-C blocks; the plan allows this fallback. Screen on/off is not
//!   reported on macOS: a Mac keeps its network while only the screen sleeps, and link
//!   silence is the backstop (SPEC 9.1). Both are [Mac] follow-ups for T2.
//! - **Testing.** [`Simulator`] feeds the same platform callbacks the system calls
//!   (the `--simulate-sleep` flag uses it), so tests run the real code paths without
//!   ever sleeping this PC.

use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

/// One notice from the operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OsEvent {
    /// The computer is about to sleep (send `Goodbye (sleeping)`, stop transfers at
    /// a chunk boundary, save journals).
    Suspend,
    /// The computer woke (treat every connection as dead; rediscover every peer).
    Resume,
    /// The screen turned off (on Modern Standby laptops the network may go soon).
    DisplayOff,
    DisplayOn,
    /// Network interfaces or addresses changed (rediscover, re-gather addresses).
    NetworkChanged,
    /// The wall clock moved far more (or less) than the steady clock between two
    /// ticks (a wake the system did not announce, robustness 3).
    ClockJump,
    /// A timer tick arrived far too late (the computer was asleep or frozen).
    LateTick,
    /// The user is signing out, the computer is shutting down, or an installer asked
    /// the agent to close: shut down cleanly now.
    SessionEnding,
}

impl OsEvent {
    /// A short name for log fields.
    pub fn tag(&self) -> &'static str {
        match self {
            OsEvent::Suspend => "suspend",
            OsEvent::Resume => "resume",
            OsEvent::DisplayOff => "display_off",
            OsEvent::DisplayOn => "display_on",
            OsEvent::NetworkChanged => "network_changed",
            OsEvent::ClockJump => "clock_jump",
            OsEvent::LateTick => "late_tick",
            OsEvent::SessionEnding => "session_ending",
        }
    }

    /// A plain sentence for the log.
    pub fn sentence(&self) -> &'static str {
        match self {
            OsEvent::Suspend => "The computer is going to sleep.",
            OsEvent::Resume => "The computer woke up.",
            OsEvent::DisplayOff => "The screen turned off.",
            OsEvent::DisplayOn => "The screen turned on.",
            OsEvent::NetworkChanged => "The network changed.",
            OsEvent::ClockJump => "The computer's clock jumped.",
            OsEvent::LateTick => "A timer ran far too late (the computer was probably asleep).",
            OsEvent::SessionEnding => {
                "The user is signing out, the computer is shutting down, or Evani.Link was asked to close."
            }
        }
    }
}

/// How long a will-sleep notice waits for the agent before letting the system sleep.
pub const SUSPEND_GRACE: Duration = Duration::from_millis(1500);
/// How long an end-of-session notice waits for the agent's clean shutdown. Windows
/// may end the process soon after `WM_ENDSESSION` returns.
pub const SESSION_END_GRACE: Duration = Duration::from_secs(5);
/// Quiet time before a burst of network changes is reported as one.
pub const NETWORK_SETTLE: Duration = Duration::from_millis(1500);
/// A second wake notice within this time of the first is the same wake (Windows
/// sends both "resume automatic" and "resume suspend").
const RESUME_DEDUPE: Duration = Duration::from_secs(5);

/// Problems starting the watchers. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum OsEventsError {
    #[error("Evani.Link couldn't start watching for sleep, wake and network changes: {0}")]
    Os(String),
    #[error(
        "Evani.Link couldn't start watching for system events because it started the wrong way."
    )]
    NoRuntime,
}

/// A counter the agent bumps when it has handled an event a callback waits on.
struct Ack {
    generation: Mutex<u64>,
    cv: Condvar,
}

impl Ack {
    fn new() -> Self {
        Ack {
            generation: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn current(&self) -> u64 {
        *self.generation.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until the counter moves past `seen`, at most `limit`. True if it did.
    fn wait_past(&self, seen: u64, limit: Duration) -> bool {
        let g = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        match self
            .cv
            .wait_timeout_while(g, limit, |gen_now| *gen_now == seen)
        {
            Ok((_, r)) => !r.timed_out(),
            Err(_) => false,
        }
    }

    fn done(&self) {
        let mut g = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.wrapping_add(1);
        self.cv.notify_all();
    }
}

/// State shared by the platform callbacks, the simulator and [`OsEvents`].
pub(crate) struct Shared {
    tx: mpsc::UnboundedSender<OsEvent>,
    asleep: AtomicBool,
    last_resume: Mutex<Option<Instant>>,
    /// 0 unknown, 1 off, 2 on.
    display: AtomicU8,
    suspend_ack: Ack,
    session_ack: Ack,
    net_ping: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Dropped to stop the clock watcher.
    clock_stop: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Shared {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<OsEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let s = Shared {
            tx,
            asleep: AtomicBool::new(false),
            last_resume: Mutex::new(None),
            display: AtomicU8::new(0),
            suspend_ack: Ack::new(),
            session_ack: Ack::new(),
            net_ping: Mutex::new(None),
            clock_stop: Mutex::new(None),
        };
        (Arc::new(s), rx)
    }

    fn emit(&self, ev: OsEvent) {
        // The receiver is gone only while the agent shuts down.
        let _ = self.tx.send(ev);
    }

    /// The system is about to sleep. Waits up to [`SUSPEND_GRACE`] for the agent.
    pub(crate) fn on_suspend(&self) {
        self.asleep.store(true, Ordering::SeqCst);
        let seen = self.suspend_ack.current();
        self.emit(OsEvent::Suspend);
        self.suspend_ack.wait_past(seen, SUSPEND_GRACE);
    }

    /// The system woke. Reported once per wake.
    pub(crate) fn on_resume(&self) {
        let was_asleep = self.asleep.swap(false, Ordering::SeqCst);
        let now = Instant::now();
        let mut last = self.last_resume.lock().unwrap_or_else(|e| e.into_inner());
        if !was_asleep && last.is_some_and(|t| now.duration_since(t) < RESUME_DEDUPE) {
            return;
        }
        *last = Some(now);
        drop(last);
        self.emit(OsEvent::Resume);
    }

    /// The screen state. Only changes are reported; the first reading is not.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn on_display(&self, on: bool) {
        let v = if on { 2 } else { 1 };
        let prev = self.display.swap(v, Ordering::SeqCst);
        if prev != 0 && prev != v {
            self.emit(if on {
                OsEvent::DisplayOn
            } else {
                OsEvent::DisplayOff
            });
        }
    }

    /// Something about the network changed; reported after [`NETWORK_SETTLE`].
    pub(crate) fn on_network(&self) {
        let ping = self.net_ping.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = ping.as_ref() {
            let _ = tx.send(());
        }
    }

    /// The session ends. Waits up to [`SESSION_END_GRACE`] for the clean shutdown.
    pub(crate) fn on_session_end(&self) {
        let seen = self.session_ack.current();
        self.emit(OsEvent::SessionEnding);
        self.session_ack.wait_past(seen, SESSION_END_GRACE);
    }
}

/// Starts the thread that turns bursts of network notices into one event.
fn start_network_settler(shared: &Arc<Shared>) -> Option<JoinHandle<()>> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let sh = shared.clone();
    let t = std::thread::Builder::new()
        .name("evani-net-settle".into())
        .spawn(move || {
            use std::sync::mpsc::RecvTimeoutError;
            while rx.recv().is_ok() {
                loop {
                    match rx.recv_timeout(NETWORK_SETTLE) {
                        Ok(()) => continue,
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                sh.emit(OsEvent::NetworkChanged);
            }
        })
        .ok()?;
    *shared.net_ping.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    Some(t)
}

/// Starts the thread that notices a clock jump or a late tick (robustness 3): a
/// wake the system did not announce. Silent while the computer is asleep.
fn start_clock_watcher(shared: &Arc<Shared>) -> Option<JoinHandle<()>> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let sh = shared.clone();
    let t = std::thread::Builder::new()
        .name("evani-clock-watch".into())
        .spawn(move || {
            use std::sync::mpsc::RecvTimeoutError;
            let tick = crate::wake::CLOCK_TICK;
            let mut prev = crate::wake::ClockReading::now();
            loop {
                match rx.recv_timeout(tick) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
                let now = crate::wake::ClockReading::now();
                if !sh.asleep.load(Ordering::SeqCst)
                    && let Some(ev) = crate::wake::clock_signal(prev, now, tick)
                {
                    sh.emit(ev);
                }
                prev = now;
            }
        })
        .ok()?;
    *shared.clock_stop.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    Some(t)
}

/// The receiving end of the operating-system notices. Dropping it stops watching.
pub struct OsEvents {
    rx: mpsc::UnboundedReceiver<OsEvent>,
    shared: Arc<Shared>,
    platform: Option<platform::Watcher>,
    settler: Option<JoinHandle<()>>,
    clock: Option<JoinHandle<()>>,
    #[cfg(unix)]
    signal_task: Option<tokio::task::JoinHandle<()>>,
}

impl OsEvents {
    /// Starts every watcher this system has. On macOS and other Unix systems it must
    /// be called inside a Tokio runtime (for `SIGTERM`). A watcher that can't start
    /// is logged and skipped; only a missing runtime is an error.
    pub fn start() -> Result<Self, OsEventsError> {
        let (shared, rx) = Shared::new();
        let settler = start_network_settler(&shared);
        let clock = start_clock_watcher(&shared);
        #[cfg(unix)]
        let signal_task = {
            use tokio::signal::unix::{SignalKind, signal};
            let handle =
                tokio::runtime::Handle::try_current().map_err(|_| OsEventsError::NoRuntime)?;
            let mut term = {
                let _guard = handle.enter();
                signal(SignalKind::terminate()).map_err(|e| OsEventsError::Os(e.to_string()))?
            };
            let sh = shared.clone();
            Some(handle.spawn(async move {
                while term.recv().await.is_some() {
                    sh.emit(OsEvent::SessionEnding);
                }
            }))
        };
        let platform = match platform::start(&shared) {
            Ok(w) => Some(w),
            Err(e) => {
                tracing::warn!("{e}");
                None
            }
        };
        Ok(OsEvents {
            rx,
            shared,
            platform,
            settler,
            clock,
            #[cfg(unix)]
            signal_task,
        })
    }

    /// The next notice. `None` only if every sender is gone.
    pub async fn recv(&mut self) -> Option<OsEvent> {
        self.rx.recv().await
    }

    /// The next notice if one is waiting.
    pub fn try_recv(&mut self) -> Option<OsEvent> {
        self.rx.try_recv().ok()
    }

    /// A handle that injects notices through the real platform callbacks.
    pub fn simulator(&self) -> Simulator {
        Simulator {
            shared: self.shared.clone(),
            #[cfg(windows)]
            window: self.platform.as_ref().and_then(|p| p.session_window()),
        }
    }

    /// The agent finished handling [`OsEvent::Suspend`]: the system may sleep now.
    pub fn suspend_handled(&self) {
        self.shared.suspend_ack.done();
    }

    /// The agent finished its clean shutdown after [`OsEvent::SessionEnding`].
    pub fn session_end_handled(&self) {
        self.shared.session_ack.done();
    }
}

impl Drop for OsEvents {
    fn drop(&mut self) {
        self.platform = None;
        // Closing the ping channel ends the settler thread.
        self.shared
            .net_ping
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(t) = self.settler.take() {
            let _ = t.join();
        }
        self.shared
            .clock_stop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(t) = self.clock.take() {
            let _ = t.join();
        }
        #[cfg(unix)]
        if let Some(t) = self.signal_task.take() {
            t.abort();
        }
    }
}

/// Injects notices through the same callbacks the system calls (tests and the
/// `--simulate-sleep` flag). The `inject_*` calls block like the system's own calls
/// (up to the grace times); call them from a thread, not from the agent's event loop.
#[derive(Clone)]
pub struct Simulator {
    shared: Arc<Shared>,
    #[cfg(windows)]
    window: Option<isize>,
}

impl Simulator {
    /// As if the system announced sleep.
    pub fn inject_suspend(&self) {
        platform::simulate_suspend(&self.shared);
    }

    /// As if the system announced it woke.
    pub fn inject_resume(&self) {
        platform::simulate_resume(&self.shared);
    }

    /// As if a network interface changed.
    pub fn inject_network_change(&self) {
        platform::simulate_network(&self.shared);
    }

    /// As if the clock watcher saw the wall clock jump (M3 check 10).
    pub fn inject_clock_jump(&self) {
        self.shared.emit(OsEvent::ClockJump);
    }

    /// As if the clock watcher saw a tick more than 20 s late (M3 check 10).
    pub fn inject_late_tick(&self) {
        self.shared.emit(OsEvent::LateTick);
    }

    /// As if the session ended. On Windows this sends `WM_ENDSESSION` to the real
    /// hidden window (never signs anyone out).
    pub fn inject_session_end(&self) {
        #[cfg(windows)]
        if let Some(hwnd) = self.window {
            platform::send_end_session(hwnd);
            return;
        }
        self.shared.on_session_end();
    }

    /// Suspend, wait `asleep_for`, then resume (BUILD-PLAN M3 check 3). Never puts
    /// the computer to sleep.
    pub async fn simulate_sleep(&self, asleep_for: Duration) {
        let s = self.clone();
        let _ = tokio::task::spawn_blocking(move || s.inject_suspend()).await;
        tokio::time::sleep(asleep_for).await;
        let s = self.clone();
        let _ = tokio::task::spawn_blocking(move || s.inject_resume()).await;
    }
}

#[cfg(windows)]
mod platform {
    use std::{cell::RefCell, ffi::c_void, sync::Arc, thread::JoinHandle};

    use windows::{
        Win32::{
            Foundation::{
                ERROR_CLASS_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LPARAM,
                LRESULT, WIN32_ERROR, WPARAM,
            },
            NetworkManagement::IpHelper::{
                CancelMibChangeNotify2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE,
                MIB_UNICASTIPADDRESS_ROW, NotifyIpInterfaceChange, NotifyUnicastIpAddressChange,
            },
            Networking::WinSock::AF_UNSPEC,
            System::{
                LibraryLoader::GetModuleHandleW,
                Power::{
                    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, POWERBROADCAST_SETTING,
                    PowerRegisterSuspendResumeNotification, PowerSettingRegisterNotification,
                    PowerSettingUnregisterNotification, PowerUnregisterSuspendResumeNotification,
                },
                SystemServices::GUID_CONSOLE_DISPLAY_STATE,
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DEVICE_NOTIFY_CALLBACK, DefWindowProcW, DestroyWindow,
                DispatchMessageW, ENDSESSION_LOGOFF, GetMessageW, MSG, PBT_APMRESUMEAUTOMATIC,
                PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, PostMessageW,
                PostQuitMessage, RegisterClassW, SendMessageW, TranslateMessage, WINDOW_STYLE,
                WM_CLOSE, WM_DESTROY, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
                WS_EX_TOOLWINDOW,
            },
        },
        core::w,
    };

    use super::{OsEventsError, Shared};

    fn os_err(what: &str, e: WIN32_ERROR) -> OsEventsError {
        OsEventsError::Os(format!(
            "{what}: {}",
            std::io::Error::from_raw_os_error(e.0 as i32)
        ))
    }

    /// The system's power callback: sleep, wake and the screen state.
    pub(super) unsafe extern "system" fn power_callback(
        context: *const c_void,
        kind: u32,
        setting: *const c_void,
    ) -> u32 {
        if context.is_null() {
            return 0;
        }
        // SAFETY: `context` is a pointer to a `Shared` kept alive for the process
        // (see `start`) or by the simulator's Arc.
        let shared = unsafe { &*(context as *const Shared) };
        match kind {
            PBT_APMSUSPEND => shared.on_suspend(),
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => shared.on_resume(),
            PBT_POWERSETTINGCHANGE if !setting.is_null() => {
                // SAFETY: for this message `setting` points to a POWERBROADCAST_SETTING.
                let s = unsafe { &*(setting as *const POWERBROADCAST_SETTING) };
                if s.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && s.DataLength >= 1 {
                    match s.Data[0] {
                        0 => shared.on_display(false),
                        1 => shared.on_display(true),
                        _ => {} // 2 = dimmed: not a change that matters.
                    }
                }
            }
            _ => {}
        }
        0
    }

    unsafe extern "system" fn ip_interface_callback(
        context: *const c_void,
        _row: *const MIB_IPINTERFACE_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        if !context.is_null() {
            // SAFETY: as in `power_callback`.
            unsafe { &*(context as *const Shared) }.on_network();
        }
    }

    unsafe extern "system" fn ip_address_callback(
        context: *const c_void,
        _row: *const MIB_UNICASTIPADDRESS_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        if !context.is_null() {
            // SAFETY: as in `power_callback`.
            unsafe { &*(context as *const Shared) }.on_network();
        }
    }

    /// Every registration, undone on drop.
    pub(super) struct Watcher {
        power: isize,
        display: isize,
        ip_iface: isize,
        ip_addr: isize,
        window: Option<WindowThread>,
    }

    impl Watcher {
        pub(super) fn session_window(&self) -> Option<isize> {
            self.window.as_ref().map(|w| w.hwnd)
        }
    }

    pub(super) fn start(shared: &Arc<Shared>) -> Result<Watcher, OsEventsError> {
        // One reference and the subscribe block are kept for the life of the process:
        // Windows may still be inside a callback while we unregister, so they are
        // never freed. A few dozen bytes per agent.
        let ctx: *const Shared = Arc::into_raw(shared.clone());
        let params: &'static mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS =
            Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(power_callback),
                Context: ctx as *mut c_void,
            }));
        let recipient = HANDLE(std::ptr::from_mut(params).cast());
        let mut w = Watcher {
            power: 0,
            display: 0,
            ip_iface: 0,
            ip_addr: 0,
            window: None,
        };

        let mut h: *mut c_void = std::ptr::null_mut();
        // SAFETY: `recipient` points to a subscribe block that lives forever.
        let r = unsafe {
            PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, recipient, &mut h)
        };
        if r != ERROR_SUCCESS {
            return Err(os_err("sleep and wake notices", r));
        }
        w.power = h as isize;

        let mut h: *mut c_void = std::ptr::null_mut();
        // SAFETY: as above; the GUID is a constant.
        let r = unsafe {
            PowerSettingRegisterNotification(
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_CALLBACK,
                recipient,
                &mut h,
            )
        };
        if r == ERROR_SUCCESS {
            w.display = h as isize;
        } else {
            tracing::warn!("{}", os_err("screen on and off notices", r));
        }

        let mut h = HANDLE::default();
        // SAFETY: the context outlives the registration (see above).
        let r = unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(ip_interface_callback),
                Some(ctx.cast()),
                false,
                &mut h,
            )
        };
        if r == ERROR_SUCCESS {
            w.ip_iface = h.0 as isize;
        } else {
            tracing::warn!("{}", os_err("network interface notices", r));
        }

        let mut h = HANDLE::default();
        // SAFETY: as above.
        let r = unsafe {
            NotifyUnicastIpAddressChange(
                AF_UNSPEC,
                Some(ip_address_callback),
                Some(ctx.cast()),
                false,
                &mut h,
            )
        };
        if r == ERROR_SUCCESS {
            w.ip_addr = h.0 as isize;
        } else {
            tracing::warn!("{}", os_err("network address notices", r));
        }

        match WindowThread::start(shared.clone()) {
            Ok(t) => w.window = Some(t),
            Err(e) => tracing::warn!("{e}"),
        }
        Ok(w)
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            // SAFETY: each handle came from its registration call and is undone once.
            unsafe {
                if self.power != 0 {
                    let _ = PowerUnregisterSuspendResumeNotification(HPOWERNOTIFY(self.power));
                }
                if self.display != 0 {
                    let _ = PowerSettingUnregisterNotification(HPOWERNOTIFY(self.display));
                }
                if self.ip_iface != 0 {
                    let _ = CancelMibChangeNotify2(HANDLE(self.ip_iface as *mut c_void));
                }
                if self.ip_addr != 0 {
                    let _ = CancelMibChangeNotify2(HANDLE(self.ip_addr as *mut c_void));
                }
            }
            self.window = None;
        }
    }

    thread_local! {
        static WINDOW_SHARED: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
    }

    /// The hidden window's thread and message loop.
    struct WindowThread {
        hwnd: isize,
        thread: Option<JoinHandle<()>>,
    }

    impl WindowThread {
        fn start(shared: Arc<Shared>) -> Result<Self, OsEventsError> {
            let (tx, rx) = std::sync::mpsc::channel::<Result<isize, String>>();
            let thread = std::thread::Builder::new()
                .name("evani-session-window".into())
                .spawn(move || {
                    // Windows waits for this window's answer at sign-out and on
                    // broadcasts: keep it quick on a busy PC (link-qos).
                    link_qos::keep_thread_quick(link_qos::Role::Window);
                    WINDOW_SHARED.with(|s| *s.borrow_mut() = Some(shared));
                    // SAFETY: plain window creation on this thread.
                    let hwnd = match unsafe { create_window() } {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    };
                    let _ = tx.send(Ok(hwnd.0 as isize));
                    let _watch =
                        link_qos::pump::watch_this_thread("The agent's session window thread");
                    let mut msg = MSG::default();
                    loop {
                        // SAFETY: standard message loop on the window's own thread.
                        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                        if r.0 <= 0 {
                            break;
                        }
                        if link_qos::pump::answer(msg.message, msg.wParam.0) {
                            continue;
                        }
                        // SAFETY: `msg` was filled by GetMessageW.
                        unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    WINDOW_SHARED.with(|s| *s.borrow_mut() = None);
                })
                .map_err(|e| OsEventsError::Os(format!("the session window thread: {e}")))?;
            let hwnd = rx
                .recv()
                .map_err(|_| OsEventsError::Os("the session window thread ended".into()))?
                .map_err(|e| OsEventsError::Os(format!("the session window: {e}")))?;
            Ok(WindowThread {
                hwnd,
                thread: Some(thread),
            })
        }
    }

    impl Drop for WindowThread {
        fn drop(&mut self) {
            // SAFETY: posting to our own window; harmless if it is already gone.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut c_void)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Makes the hidden top-level window. Windows sends the end-of-session messages
    /// to top-level windows only, not to message-only ones.
    unsafe fn create_window() -> Result<HWND, String> {
        // SAFETY: plain Win32 calls with constant strings.
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.message())?;
            let class = w!("EvaniLinkAgentSessionWindow");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                let e = GetLastError();
                if e != ERROR_CLASS_ALREADY_EXISTS {
                    return Err(std::io::Error::from_raw_os_error(e.0 as i32).to_string());
                }
            }
            // No WS_VISIBLE: never shown. WS_EX_TOOLWINDOW: no taskbar button.
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                w!("Evani.Link"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| e.message())
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            // Never block sign-out: nothing here needs the user's attention.
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    let shared = WINDOW_SHARED.with(|s| s.borrow().clone());
                    if let Some(sh) = shared {
                        sh.on_session_end();
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                // SAFETY: destroying our own window on its own thread.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: default handling for everything else.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// Sends `WM_ENDSESSION` (log-off) to the hidden window, as Windows would.
    pub(super) fn send_end_session(hwnd: isize) {
        // SAFETY: a synchronous message to our own window from another thread.
        unsafe {
            SendMessageW(
                HWND(hwnd as *mut c_void),
                WM_ENDSESSION,
                Some(WPARAM(1)),
                Some(LPARAM(ENDSESSION_LOGOFF as isize)),
            );
        }
    }

    pub(super) fn simulate_suspend(shared: &Arc<Shared>) {
        // SAFETY: the real callback, with a live `Shared` as its context.
        unsafe {
            power_callback(Arc::as_ptr(shared).cast(), PBT_APMSUSPEND, std::ptr::null());
        }
    }

    pub(super) fn simulate_resume(shared: &Arc<Shared>) {
        // SAFETY: as above.
        unsafe {
            power_callback(
                Arc::as_ptr(shared).cast(),
                PBT_APMRESUMEAUTOMATIC,
                std::ptr::null(),
            );
        }
    }

    pub(super) fn simulate_network(shared: &Arc<Shared>) {
        // SAFETY: the real callback; it ignores the row and type.
        unsafe {
            ip_interface_callback(
                Arc::as_ptr(shared).cast(),
                std::ptr::null(),
                MIB_NOTIFICATION_TYPE(0),
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{
        ffi::c_void,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU32, Ordering},
        },
        thread::JoinHandle,
    };

    use super::{OsEventsError, Shared, unix_net::AddrWatcher};
    use crate::sys_macos::{
        CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRunInMode, IO_MESSAGE_CAN_SYSTEM_SLEEP,
        IO_MESSAGE_SYSTEM_HAS_POWERED_ON, IO_MESSAGE_SYSTEM_WILL_SLEEP, IOAllowPowerChange,
        IODeregisterForSystemPower, IONotificationPortDestroy, IONotificationPortGetRunLoopSource,
        IONotificationPortRef, IORegisterForSystemPower, IOServiceClose, io_connect_t, io_object_t,
        io_service_t, kCFRunLoopDefaultMode,
    };

    struct PowerCtx {
        shared: Arc<Shared>,
        root_port: AtomicU32,
    }

    pub(super) struct Watcher {
        stop: Arc<AtomicBool>,
        power_thread: Option<JoinHandle<()>>,
        _addr: Option<AddrWatcher>,
    }

    pub(super) fn start(shared: &Arc<Shared>) -> Result<Watcher, OsEventsError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (sh, st) = (shared.clone(), stop.clone());
        let power_thread = std::thread::Builder::new()
            .name("evani-power".into())
            .spawn(move || power_thread(sh, st, tx))
            .map_err(|e| OsEventsError::Os(format!("the power thread: {e}")))?;
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("Evani.Link can't watch for sleep and wake: {e}"),
            Err(_) => tracing::warn!("Evani.Link can't watch for sleep and wake."),
        }
        Ok(Watcher {
            stop,
            power_thread: Some(power_thread),
            _addr: AddrWatcher::start(shared.clone()),
        })
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.power_thread.take() {
                let _ = t.join();
            }
        }
    }

    fn power_thread(
        shared: Arc<Shared>,
        stop: Arc<AtomicBool>,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) {
        let ctx = Box::into_raw(Box::new(PowerCtx {
            shared,
            root_port: AtomicU32::new(0),
        }));
        let mut port: IONotificationPortRef = std::ptr::null_mut();
        let mut notifier: io_object_t = 0;
        // SAFETY: `ctx` stays valid until after deregistration below; callbacks run
        // only on this thread's run loop.
        let root = unsafe {
            IORegisterForSystemPower(ctx.cast(), &mut port, power_callback, &mut notifier)
        };
        if root == 0 {
            let _ = ready.send(Err("IORegisterForSystemPower failed".into()));
            // SAFETY: never registered; we still own `ctx`.
            drop(unsafe { Box::from_raw(ctx) });
            return;
        }
        // SAFETY: `ctx` is valid; no callback can run before the loop starts.
        unsafe {
            (*ctx).root_port.store(root, Ordering::SeqCst);
            CFRunLoopAddSource(
                CFRunLoopGetCurrent(),
                IONotificationPortGetRunLoopSource(port),
                kCFRunLoopDefaultMode,
            );
        }
        let _ = ready.send(Ok(()));
        while !stop.load(Ordering::SeqCst) {
            // SAFETY: runs this thread's own run loop for up to a second.
            let r = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0) };
            if r == 1 {
                // kCFRunLoopRunFinished: no sources (should not happen); don't spin.
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        // SAFETY: undo the registration on the thread that made it, then free `ctx`.
        unsafe {
            IODeregisterForSystemPower(&mut notifier);
            IOServiceClose(root);
            IONotificationPortDestroy(port);
            drop(Box::from_raw(ctx));
        }
    }

    unsafe extern "C" fn power_callback(
        refcon: *mut c_void,
        _service: io_service_t,
        message_type: u32,
        argument: *mut c_void,
    ) {
        if refcon.is_null() {
            return;
        }
        // SAFETY: `refcon` is the PowerCtx made in `power_thread`, alive while the
        // run loop runs.
        let ctx = unsafe { &*(refcon as *const PowerCtx) };
        let port = ctx.root_port.load(Ordering::SeqCst);
        handle_power_message(&ctx.shared, message_type, Some((port, argument as isize)));
    }

    /// Turns an IOKit power message into events. `answer` is the port and
    /// notification ID to acknowledge; `None` when simulated.
    fn handle_power_message(shared: &Shared, message: u32, answer: Option<(io_connect_t, isize)>) {
        let allow = |answer: Option<(io_connect_t, isize)>| {
            if let Some((port, id)) = answer
                && port != 0
            {
                // SAFETY: acknowledges the notification IOKit just sent us.
                unsafe {
                    IOAllowPowerChange(port, id);
                }
            }
        };
        match message {
            // Idle sleep may happen: we don't object (keep-awake is a separate assertion).
            IO_MESSAGE_CAN_SYSTEM_SLEEP => allow(answer),
            IO_MESSAGE_SYSTEM_WILL_SLEEP => {
                shared.on_suspend();
                allow(answer);
            }
            IO_MESSAGE_SYSTEM_HAS_POWERED_ON => shared.on_resume(),
            _ => {}
        }
    }

    pub(super) fn simulate_suspend(shared: &Arc<Shared>) {
        handle_power_message(shared, IO_MESSAGE_SYSTEM_WILL_SLEEP, None);
    }

    pub(super) fn simulate_resume(shared: &Arc<Shared>) {
        handle_power_message(shared, IO_MESSAGE_SYSTEM_HAS_POWERED_ON, None);
    }

    pub(super) fn simulate_network(shared: &Arc<Shared>) {
        shared.on_network();
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use std::sync::Arc;

    use super::{OsEventsError, Shared, unix_net::AddrWatcher};

    /// Other Unix systems: network changes only; sleep and wake come from link
    /// silence (SPEC 9.1).
    pub(super) struct Watcher {
        _addr: Option<AddrWatcher>,
    }

    pub(super) fn start(shared: &Arc<Shared>) -> Result<Watcher, OsEventsError> {
        Ok(Watcher {
            _addr: AddrWatcher::start(shared.clone()),
        })
    }

    pub(super) fn simulate_suspend(shared: &Arc<Shared>) {
        shared.on_suspend();
    }

    pub(super) fn simulate_resume(shared: &Arc<Shared>) {
        shared.on_resume();
    }

    pub(super) fn simulate_network(shared: &Arc<Shared>) {
        shared.on_network();
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use std::sync::Arc;

    use super::{OsEventsError, Shared};

    pub(super) struct Watcher;

    pub(super) fn start(_shared: &Arc<Shared>) -> Result<Watcher, OsEventsError> {
        Ok(Watcher)
    }

    pub(super) fn simulate_suspend(shared: &Arc<Shared>) {
        shared.on_suspend();
    }

    pub(super) fn simulate_resume(shared: &Arc<Shared>) {
        shared.on_resume();
    }

    pub(super) fn simulate_network(shared: &Arc<Shared>) {
        shared.on_network();
    }
}

/// The interface-address watch (macOS fallback, and other Unix systems).
#[cfg(unix)]
mod unix_net {
    use std::{
        collections::BTreeSet,
        ffi::CStr,
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        sync::{Arc, mpsc},
        thread::JoinHandle,
        time::Duration,
    };

    use super::Shared;

    const POLL: Duration = Duration::from_secs(2);

    pub(super) struct AddrWatcher {
        stop: Option<mpsc::Sender<()>>,
        thread: Option<JoinHandle<()>>,
    }

    impl AddrWatcher {
        pub(super) fn start(shared: Arc<Shared>) -> Option<Self> {
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let thread = std::thread::Builder::new()
                .name("evani-net-watch".into())
                .spawn(move || {
                    let mut last = snapshot();
                    while let Err(mpsc::RecvTimeoutError::Timeout) = stop_rx.recv_timeout(POLL) {
                        let now = snapshot();
                        if now != last {
                            last = now;
                            shared.on_network();
                        }
                    }
                })
                .ok()?;
            Some(AddrWatcher {
                stop: Some(stop_tx),
                thread: Some(thread),
            })
        }
    }

    impl Drop for AddrWatcher {
        fn drop(&mut self) {
            self.stop.take();
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// The up, non-loopback interfaces and their addresses.
    fn snapshot() -> BTreeSet<(String, IpAddr)> {
        let mut out = BTreeSet::new();
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: getifaddrs fills `head` with a list we free below.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: `cur` is a node of the list getifaddrs returned.
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            let flags = ifa.ifa_flags as libc::c_int;
            if flags & libc::IFF_UP == 0 || flags & libc::IFF_LOOPBACK != 0 {
                continue;
            }
            // SAFETY: a NUL-terminated name owned by the list.
            let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `ifa_addr` is non-null and points to a sockaddr.
            let family = libc::c_int::from(unsafe { (*ifa.ifa_addr).sa_family });
            let ip = if family == libc::AF_INET {
                // SAFETY: the family says this is a sockaddr_in.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)))
            } else if family == libc::AF_INET6 {
                // SAFETY: the family says this is a sockaddr_in6.
                let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr))
            } else {
                continue;
            };
            out.insert((name, ip));
        }
        // SAFETY: frees the list from getifaddrs, once.
        unsafe { libc::freeifaddrs(head) };
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collects events until `want` is seen, skipping unrelated real ones (the
    /// network on this PC may change while tests run).
    async fn next_of(ev: &mut OsEvents, want: &[OsEvent]) -> OsEvent {
        loop {
            let e = tokio::time::timeout(Duration::from_secs(10), ev.recv())
                .await
                .expect("an event within 10 s")
                .expect("channel open");
            if want.contains(&e) {
                return e;
            }
        }
    }

    /// BUILD-PLAN M3 check 3 (library half): the simulated sleep goes through the
    /// platform's real power callback and comes out as Suspend, then Resume. The
    /// agent's acknowledgement releases the callback early. The agent-process half
    /// (`--simulate-sleep`) is in `tests/agent_process.rs`; the loopback peer seeing
    /// `Goodbye (sleeping)` is added by the lead after M2.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn check3_simulated_sleep_emits_suspend_then_resume() {
        let mut ev = OsEvents::start().unwrap();
        let sim = ev.simulator();
        let run = tokio::spawn(async move { sim.simulate_sleep(Duration::from_millis(300)).await });
        let pair = [OsEvent::Suspend, OsEvent::Resume];
        let first = next_of(&mut ev, &pair).await;
        assert_eq!(first, OsEvent::Suspend);
        let acked_at = Instant::now();
        ev.suspend_handled();
        let second = next_of(&mut ev, &pair).await;
        assert_eq!(second, OsEvent::Resume);
        run.await.unwrap();
        assert!(
            acked_at.elapsed() < SUSPEND_GRACE + Duration::from_secs(5),
            "the acknowledgement released the callback"
        );
    }

    #[test]
    fn one_wake_is_reported_once() {
        let (sh, mut rx) = Shared::new();
        sh.asleep.store(true, Ordering::SeqCst);
        sh.on_resume(); // "resume automatic"
        sh.on_resume(); // "resume suspend", moments later
        assert_eq!(rx.try_recv().ok(), Some(OsEvent::Resume));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn acknowledged_suspend_returns_without_waiting_the_grace() {
        let (sh, mut rx) = Shared::new();
        let sh2 = sh.clone();
        let t = std::thread::spawn(move || {
            let start = Instant::now();
            sh2.on_suspend();
            start.elapsed()
        });
        // Wait for the event, then acknowledge.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(e) = rx.try_recv() {
                assert_eq!(e, OsEvent::Suspend);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        sh.suspend_ack.done();
        let waited = t.join().unwrap();
        assert!(waited < SUSPEND_GRACE, "{waited:?}");
    }

    #[test]
    fn network_bursts_are_reported_once() {
        let (sh, mut rx) = Shared::new();
        let settler = start_network_settler(&sh).unwrap();
        for _ in 0..20 {
            sh.on_network();
        }
        // Generous limits: this PC is often busy with builds.
        let deadline = Instant::now() + Duration::from_secs(15);
        let first = loop {
            if let Ok(e) = rx.try_recv() {
                break Some(e);
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(first, Some(OsEvent::NetworkChanged));
        std::thread::sleep(NETWORK_SETTLE * 2);
        assert!(rx.try_recv().is_err(), "one event for the burst");
        sh.net_ping.lock().unwrap().take();
        settler.join().unwrap();
    }

    #[test]
    fn screen_changes_only_after_the_first_reading() {
        let (sh, mut rx) = Shared::new();
        sh.on_display(true); // the first reading at registration
        assert!(rx.try_recv().is_err());
        sh.on_display(false);
        sh.on_display(false);
        sh.on_display(true);
        assert_eq!(rx.try_recv().ok(), Some(OsEvent::DisplayOff));
        assert_eq!(rx.try_recv().ok(), Some(OsEvent::DisplayOn));
        assert!(rx.try_recv().is_err());
    }

    /// The real Windows power callback reads the screen state the way Windows
    /// delivers it (a POWERBROADCAST_SETTING for GUID_CONSOLE_DISPLAY_STATE).
    #[cfg(windows)]
    #[test]
    fn windows_power_callback_reads_the_screen_state() {
        use windows::Win32::{
            System::{Power::POWERBROADCAST_SETTING, SystemServices::GUID_CONSOLE_DISPLAY_STATE},
            UI::WindowsAndMessaging::PBT_POWERSETTINGCHANGE,
        };
        let (sh, mut rx) = Shared::new();
        let send = |v: u8| {
            let s = POWERBROADCAST_SETTING {
                PowerSetting: GUID_CONSOLE_DISPLAY_STATE,
                DataLength: 1,
                Data: [v],
            };
            // SAFETY: a valid context and setting, as Windows would pass them.
            unsafe {
                platform::power_callback(
                    Arc::as_ptr(&sh).cast(),
                    PBT_POWERSETTINGCHANGE,
                    (&raw const s).cast(),
                );
            }
        };
        send(1);
        send(0);
        send(2); // dimmed: ignored
        send(1);
        assert_eq!(rx.try_recv().ok(), Some(OsEvent::DisplayOff));
        assert_eq!(rx.try_recv().ok(), Some(OsEvent::DisplayOn));
        assert!(rx.try_recv().is_err());
    }

    /// The hidden window receives WM_ENDSESSION (sent to it directly; nobody signs
    /// out) and the agent sees SessionEnding; its acknowledgement lets the window
    /// procedure return.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn windows_end_of_session_message_reaches_the_channel() {
        let mut ev = OsEvents::start().unwrap();
        let sim = ev.simulator();
        assert!(sim.window.is_some(), "the hidden window exists");
        let t = std::thread::spawn(move || {
            let start = Instant::now();
            sim.inject_session_end();
            start.elapsed()
        });
        let e = next_of(&mut ev, &[OsEvent::SessionEnding]).await;
        assert_eq!(e, OsEvent::SessionEnding);
        ev.session_end_handled();
        let waited = t.join().unwrap();
        assert!(waited < SESSION_END_GRACE, "{waited:?}");
    }
}
