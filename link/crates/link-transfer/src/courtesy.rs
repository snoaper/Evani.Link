//! Courtesy (SPEC 6.4 "Courtesy"; BUILD-PLAN M6): an optional speed limit, and a
//! pause while this computer is on a metered connection.
//!
//! Metered connections are read from the system:
//! - **Windows:** WinRT `Windows.Networking.Connectivity`: the internet
//!   connection profile's cost type is *Fixed* or *Variable*, or it is roaming or
//!   over its data limit.
//! - **macOS:** Network.framework's path monitor: the current path is *expensive*
//!   (a phone hotspot, mobile data) or *constrained* (Low Data Mode).
//! - **Elsewhere,** or before the system has answered: not metered. A caller with
//!   better knowledge can plug in its own [`MeteredCheck`].

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// A shared speed limit in bytes per second (a token bucket that may run into
/// debt, so a 4 MiB chunk still goes at a limit below 4 MiB/s). Covers every
/// transfer of a hub, both directions together.
#[derive(Debug)]
pub struct SpeedLimit {
    rate: AtomicU64,
    bucket: tokio::sync::Mutex<Bucket>,
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

impl SpeedLimit {
    /// `None` or `Some(0)`: no limit.
    pub fn new(bytes_per_sec: Option<u64>) -> Self {
        SpeedLimit {
            rate: AtomicU64::new(bytes_per_sec.unwrap_or(0)),
            bucket: tokio::sync::Mutex::new(Bucket {
                tokens: 0.0,
                last: Instant::now(),
            }),
        }
    }

    /// Changes the limit while transfers run.
    pub fn set(&self, bytes_per_sec: Option<u64>) {
        self.rate
            .store(bytes_per_sec.unwrap_or(0), Ordering::Relaxed);
    }

    pub fn get(&self) -> Option<u64> {
        match self.rate.load(Ordering::Relaxed) {
            0 => None,
            r => Some(r),
        }
    }

    /// Waits until `n` more bytes may go.
    pub async fn take(&self, n: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let rate = rate as f64;
        let wait = {
            let mut b = self.bucket.lock().await;
            let now = Instant::now();
            let refill = now.duration_since(b.last).as_secs_f64() * rate;
            // At most one second of burst.
            b.tokens = (b.tokens + refill).min(rate);
            b.last = now;
            b.tokens -= n as f64;
            if b.tokens < 0.0 {
                Duration::from_secs_f64(-b.tokens / rate)
            } else {
                Duration::ZERO
            }
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Whether this computer's connection is metered (data costs money or is capped).
pub trait MeteredCheck: Send + Sync + 'static {
    fn is_metered(&self) -> bool;
}

/// Never metered (tests, or a caller that turned the pause off).
#[derive(Debug, Clone, Copy, Default)]
pub struct NeverMetered;

impl MeteredCheck for NeverMetered {
    fn is_metered(&self) -> bool {
        false
    }
}

/// A switch a caller (or a test) can flip.
#[derive(Debug, Default)]
pub struct MeteredSwitch(AtomicBool);

impl MeteredSwitch {
    pub fn set(&self, metered: bool) {
        self.0.store(metered, Ordering::Relaxed);
    }
}

impl MeteredCheck for MeteredSwitch {
    fn is_metered(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// The system's answer, asked at most every five seconds.
#[derive(Debug)]
pub struct SystemMetered {
    cached: Mutex<Option<(Instant, bool)>>,
}

impl Default for SystemMetered {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemMetered {
    const REFRESH: Duration = Duration::from_secs(5);

    pub fn new() -> Self {
        SystemMetered {
            cached: Mutex::new(None),
        }
    }
}

impl MeteredCheck for SystemMetered {
    fn is_metered(&self) -> bool {
        let mut c = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, value)) = *c
            && at.elapsed() < Self::REFRESH
        {
            return value;
        }
        let value = system_is_metered().unwrap_or(false);
        *c = Some((Instant::now(), value));
        value
    }
}

/// The system's answer, if it gives one.
pub fn system_is_metered() -> Option<bool> {
    platform::query()
}

#[cfg(windows)]
mod platform {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};

    pub fn query() -> Option<bool> {
        // No internet profile at all (offline, or a cable between two laptops):
        // nothing to pay for.
        let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
        let cost = profile.GetConnectionCost().ok()?;
        let kind = cost.NetworkCostType().ok()?;
        let roaming = cost.Roaming().unwrap_or(false);
        let over = cost.OverDataLimit().unwrap_or(false);
        Some(roaming || over || kind == NetworkCostType::Fixed || kind == NetworkCostType::Variable)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    //! Network.framework's path monitor, started once and kept for the life of
    //! the process. Its handler stores whether the current path is expensive or
    //! constrained; until it first runs the answer is unknown.

    use std::{
        ffi::c_void,
        sync::{
            OnceLock,
            atomic::{AtomicU8, Ordering},
        },
    };

    /// 0 unknown, 1 not metered, 2 metered.
    static STATE: AtomicU8 = AtomicU8::new(0);
    static STARTED: OnceLock<()> = OnceLock::new();
    /// `QOS_CLASS_UTILITY`.
    const QOS_CLASS_UTILITY: isize = 0x11;

    #[link(name = "Network", kind = "framework")]
    unsafe extern "C" {
        fn nw_path_monitor_create() -> *mut c_void;
        fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: *mut c_void);
        fn nw_path_monitor_set_update_handler(monitor: *mut c_void, handler: *mut c_void);
        fn nw_path_monitor_start(monitor: *mut c_void);
        fn nw_path_is_expensive(path: *mut c_void) -> bool;
        fn nw_path_is_constrained(path: *mut c_void) -> bool;
    }

    unsafe extern "C" {
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
    }

    fn start() {
        let handler = block2::RcBlock::new(|path: *mut c_void| {
            if path.is_null() {
                return;
            }
            // SAFETY: `path` is the nw_path_t the monitor passes to its handler,
            // valid for the duration of the call.
            let metered = unsafe { nw_path_is_expensive(path) || nw_path_is_constrained(path) };
            STATE.store(if metered { 2 } else { 1 }, Ordering::Relaxed);
        });
        let block: &block2::Block<dyn Fn(*mut c_void)> = &handler;
        let block_ptr = (block as *const block2::Block<dyn Fn(*mut c_void)>)
            .cast_mut()
            .cast::<c_void>();
        // SAFETY: plain C calls into Network.framework and libdispatch with the
        // objects they return. The monitor copies the handler block (Block_copy), so
        // it lives as long as the monitor, which is never released.
        unsafe {
            let monitor = nw_path_monitor_create();
            if monitor.is_null() {
                return;
            }
            let queue = dispatch_get_global_queue(QOS_CLASS_UTILITY, 0);
            if queue.is_null() {
                return;
            }
            nw_path_monitor_set_queue(monitor, queue);
            nw_path_monitor_set_update_handler(monitor, block_ptr);
            nw_path_monitor_start(monitor);
        }
    }

    pub fn query() -> Option<bool> {
        STARTED.get_or_init(start);
        match STATE.load(Ordering::Relaxed) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    pub fn query() -> Option<bool> {
        None
    }
}

/// The hub-wide courtesy settings.
pub(crate) struct Courtesy {
    pub speed: SpeedLimit,
    pub pause_on_metered: AtomicBool,
    pub metered: Arc<dyn MeteredCheck>,
}

impl Courtesy {
    /// The pause sentence when the connection is metered and the pause is on.
    pub fn metered_refusal(&self) -> Option<String> {
        if self.pause_on_metered.load(Ordering::Relaxed) && self.metered.is_metered() {
            Some(
                "Paused: this computer is on a metered connection. The transfer carries on \
                 when it is on an unmetered one."
                    .into(),
            )
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn speed_limit_paces_bytes() {
        let limit = SpeedLimit::new(Some(4_000_000));
        let start = Instant::now();
        // 1 MB at 4 MB/s: three takes of 1 MB after the first run into debt.
        for _ in 0..4 {
            limit.take(1_000_000).await;
        }
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(900),
            "4 MB at 4 MB/s took only {took:?}"
        );
        assert!(took < Duration::from_secs(3), "took {took:?}");
        limit.set(None);
        let start = Instant::now();
        limit.take(100_000_000).await;
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn metered_switch_and_refusal() {
        let switch = Arc::new(MeteredSwitch::default());
        let c = Courtesy {
            speed: SpeedLimit::new(None),
            pause_on_metered: AtomicBool::new(true),
            metered: switch.clone(),
        };
        assert!(c.metered_refusal().is_none());
        switch.set(true);
        assert!(c.metered_refusal().unwrap().contains("metered connection"));
        c.pause_on_metered.store(false, Ordering::Relaxed);
        assert!(c.metered_refusal().is_none());
    }

    #[test]
    fn the_system_answers_without_panicking() {
        // Any answer is fine; on this PC it is usually "not metered".
        let s = SystemMetered::new();
        let first = s.is_metered();
        assert_eq!(first, s.is_metered(), "cached for five seconds");
    }
}
