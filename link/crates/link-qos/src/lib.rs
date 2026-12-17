//! Evani.Link stays quick on a busy PC.
//!
//! Why (the whole-screen freezes of 16-17 Nov 2026, `docs/FREEZE-2026-11.md`):
//! Windows slows down programs it thinks are in the background ("efficiency mode":
//! EcoQoS, power throttling), and WebView2 drops the page process of a hidden window
//! to the idle priority class with efficiency mode on. When every core is busy with
//! below-normal work (builds, AI models), such a thread waits seconds between turns
//! of a few microseconds. When the screen compositor (DWM) waits on it at that
//! moment, the whole screen stops while sound and input go on.
//!
//! What this crate gives:
//! - [`keep_process_quick`]: this program never runs in efficiency mode.
//! - [`keep_thread_quick`]: a hook, window or capture thread gets its priority and
//!   never runs in efficiency mode.
//! - [`ChildGuard`]: the processes this program started (the tray's WebView2
//!   processes) never sink below this program's priority class (at most normal) or
//!   into efficiency mode; each correction is reported.
//! - [`Pinger`] and `pump` (Windows only): a watchdog for threads that must answer quickly; a log
//!   line when one is late. It never records what a thread was doing: no keys, no
//!   content, only how late it was.
//! - [`off`]: `EVANI_LINK_QOS=off` turns all of it off (the stress test's "before"
//!   run, or if it ever misbehaves on some PC).
//!
//! Everything is a no-op on macOS and Linux.

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;

/// The environment variable that turns this crate off: `EVANI_LINK_QOS=off`.
pub const OFF_ENV: &str = "EVANI_LINK_QOS";

/// True when `EVANI_LINK_QOS=off`: no tuning, no guard (the old behaviour).
pub fn off() -> bool {
    std::env::var(OFF_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// A process's priority class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Idle,
    BelowNormal,
    Normal,
    AboveNormal,
    High,
    Realtime,
    Unknown,
}

impl Class {
    /// Lowest first. Unknown counts as normal (never "fixed").
    pub fn rank(self) -> u8 {
        match self {
            Class::Idle => 0,
            Class::BelowNormal => 1,
            Class::Normal | Class::Unknown => 2,
            Class::AboveNormal => 3,
            Class::High => 4,
            Class::Realtime => 5,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Class::Idle => "idle priority",
            Class::BelowNormal => "below-normal priority",
            Class::Normal => "normal priority",
            Class::AboveNormal => "above-normal priority",
            Class::High => "high priority",
            Class::Realtime => "realtime priority",
            Class::Unknown => "unknown priority",
        }
    }

    /// The lower of two classes.
    pub fn min(self, other: Class) -> Class {
        if other.rank() < self.rank() {
            other
        } else {
            self
        }
    }
}

/// Whether Windows may slow a process down ("efficiency mode", EcoQoS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Efficiency {
    /// Slowed down now.
    On,
    /// Windows decides by itself (it turns it on for programs it thinks are in the
    /// background).
    Auto,
    /// Never: the program asked for full speed.
    Off,
}

/// How fast Windows lets a process run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Speed {
    pub class: Class,
    pub efficiency: Efficiency,
}

impl Speed {
    /// At least `floor` and never in efficiency mode.
    pub fn quick(&self, floor: Class) -> bool {
        self.class.rank() >= floor.rank() && self.efficiency == Efficiency::Off
    }
}

impl fmt::Display for Speed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let eff = match self.efficiency {
            Efficiency::On => "efficiency mode on",
            Efficiency::Auto => "efficiency mode up to Windows",
            Efficiency::Off => "efficiency mode off",
        };
        write!(f, "{}, {eff}", self.class.words())
    }
}

/// What a thread does, for [`keep_thread_quick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Low-level keyboard and mouse hooks: Windows waits for them on every key and
    /// pointer move. Time-critical: their callbacks only read flags and queue.
    Input,
    /// A thread that owns a window or a window-event hook and must answer Windows'
    /// messages at once. Highest priority in its class.
    Window,
    /// Screen capture (it holds the desktop-duplication frame). Highest priority.
    Capture,
    /// A program's main window thread (the tray's event loop): above normal.
    Ui,
}

/// This program never runs in efficiency mode (its priority class is left as the
/// program that started it chose). Returns how it was if that changed.
pub fn keep_process_quick() -> Result<Option<Speed>, String> {
    if off() {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        windows::keep_process_quick()
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// Gives the calling thread its role's priority and takes it out of efficiency mode.
/// False when Windows refused (or on other systems, or when [`off`]).
pub fn keep_thread_quick(role: Role) -> bool {
    if off() {
        return false;
    }
    #[cfg(windows)]
    {
        windows::keep_thread_quick(role)
    }
    #[cfg(not(windows))]
    {
        let _ = role;
        false
    }
}

/// How fast Windows lets process `pid` run now (None: can't be read).
pub fn speed_of(pid: u32) -> Option<Speed> {
    #[cfg(windows)]
    {
        windows::speed_of(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// One process the guard had to correct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixed {
    pub pid: u32,
    pub name: String,
    pub before: Speed,
    pub after: Speed,
}

/// One look by the guard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    /// Processes started by this program (and by those, and so on).
    pub children: Vec<(u32, String, Option<Speed>)>,
    /// The ones that had sunk and were brought back.
    pub fixed: Vec<Fixed>,
    /// The ones that couldn't be corrected, each said once: pid, name, why.
    pub failed: Vec<(u32, String, String)>,
}

impl Sweep {
    /// One plain log line for what was corrected or couldn't be.
    pub fn line(&self) -> Option<String> {
        if self.fixed.is_empty() && self.failed.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        for f in &self.fixed {
            parts.push(format!(
                "{} ({}) was at {}, now {}",
                f.name, f.pid, f.before, f.after
            ));
        }
        for (pid, name, why) in &self.failed {
            parts.push(format!("{name} ({pid}) couldn't be kept quick: {why}"));
        }
        Some(format!(
            "Kept the window's helper processes at full speed: {}",
            parts.join("; ")
        ))
    }
}

/// Keeps the processes this program started at full speed (see the crate notes).
pub struct ChildGuard {
    #[cfg(windows)]
    inner: windows::Guard,
}

impl Default for ChildGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildGuard {
    pub fn new() -> ChildGuard {
        ChildGuard {
            #[cfg(windows)]
            inner: windows::Guard::new(),
        }
    }

    /// A full look: every process this program started (and those started, and
    /// so on) that sank below this program's class (at most normal) or into
    /// efficiency mode is brought back.
    pub fn sweep(&mut self) -> Sweep {
        if off() {
            return Sweep::default();
        }
        #[cfg(windows)]
        {
            self.inner.sweep()
        }
        #[cfg(not(windows))]
        {
            Sweep::default()
        }
    }

    /// The same for the processes the last full look found only: a few calls
    /// each, cheap enough to run several times a second.
    pub fn recheck(&mut self) -> Sweep {
        if off() {
            return Sweep::default();
        }
        #[cfg(windows)]
        {
            self.inner.recheck()
        }
        #[cfg(not(windows))]
        {
            Sweep::default()
        }
    }
}

/// How often the guard looks at the processes it knows.
pub const GUARD_QUICK: Duration = Duration::from_millis(200);
/// How often it looks for new ones (a full list of the PC's processes).
pub const GUARD_FULL: Duration = Duration::from_secs(2);

/// Runs a [`ChildGuard`] on a thread of its own for the life of the program: a
/// quick look every [`GUARD_QUICK`], a full one every [`GUARD_FULL`]; `report` sees
/// each look.
pub fn start_child_guard(
    mut report: impl FnMut(&Sweep) + Send + 'static,
) -> Option<std::thread::JoinHandle<()>> {
    if off() || !cfg!(windows) {
        return None;
    }
    std::thread::Builder::new()
        .name("evani-qos-guard".into())
        .spawn(move || {
            keep_thread_quick(Role::Window);
            let mut guard = ChildGuard::new();
            let mut last_full: Option<Instant> = None;
            loop {
                let s = if last_full.is_none_or(|t| t.elapsed() >= GUARD_FULL) {
                    last_full = Some(Instant::now());
                    guard.sweep()
                } else {
                    guard.recheck()
                };
                report(&s);
                std::thread::sleep(GUARD_QUICK);
            }
        })
        .ok()
}

// ------------------------------------------------------------------ watchdog

/// The delay above which a thread counts as late (and a line is logged).
pub const LATE: Duration = Duration::from_millis(250);
/// At most one line per thread this often (with how many late answers since).
pub const REPORT_EVERY: Duration = Duration::from_secs(30);
/// Delays kept for [`Pinger::stats`] (the stress test).
const KEEP_SAMPLES: usize = 100_000;

/// Delays measured by a [`Pinger`], in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub count: usize,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} answers, median {:.1} ms, 99th percentile {:.1} ms, worst {:.1} ms",
            self.count, self.p50_ms, self.p99_ms, self.max_ms
        )
    }
}

/// Stats of a set of delays in microseconds.
pub fn stats_of(samples_us: &[u64]) -> Stats {
    if samples_us.is_empty() {
        return Stats::default();
    }
    let mut v = samples_us.to_vec();
    v.sort_unstable();
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize] as f64 / 1000.0;
    Stats {
        count: v.len(),
        p50_ms: at(0.5),
        p99_ms: at(0.99),
        max_ms: *v.last().unwrap_or(&0) as f64 / 1000.0,
    }
}

#[derive(Default)]
struct PingState {
    next: u64,
    out: Option<(u64, Instant)>,
    stuck_said: bool,
    late_count: u32,
    worst_late: Duration,
    last_line: Option<Instant>,
    samples: Vec<u64>,
}

/// Measures how quickly one thread (or page) answers: the watchdog [`send`]s a
/// ping, the thread calls [`answered`], and [`check`] gives a log line when it was
/// late. One ping is out at a time, so a stuck thread never piles them up.
///
/// [`send`]: Pinger::send
/// [`answered`]: Pinger::answered
/// [`check`]: Pinger::check
pub struct Pinger {
    what: String,
    limit: Duration,
    state: Mutex<PingState>,
}

impl Pinger {
    /// `what` names the thread in the log line ("The keyboard and mouse thread").
    pub fn new(what: impl Into<String>, limit: Duration) -> Pinger {
        Pinger {
            what: what.into(),
            limit,
            state: Mutex::new(PingState::default()),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, PingState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The next ping's number, or None while the last one is unanswered.
    pub fn send(&self) -> Option<u64> {
        self.send_at(Instant::now())
    }

    fn send_at(&self, now: Instant) -> Option<u64> {
        let mut s = self.st();
        if s.out.is_some() {
            return None;
        }
        s.next += 1;
        let n = s.next;
        s.out = Some((n, now));
        Some(n)
    }

    /// The ping couldn't be delivered (the thread is gone): forget it.
    pub fn cancel(&self, seq: u64) {
        let mut s = self.st();
        if s.out.is_some_and(|(n, _)| n == seq) {
            s.out = None;
        }
    }

    /// Forgets a ping that has waited longer than `after` (a page that will never
    /// answer, e.g. one being closed), so pinging can go on. True if one was dropped.
    pub fn give_up_after(&self, after: Duration) -> bool {
        let mut s = self.st();
        if s.out.is_some_and(|(_, at)| at.elapsed() > after) {
            s.out = None;
            s.stuck_said = false;
            return true;
        }
        false
    }

    /// The thread answered ping `seq`: how long it took (None for a stale number).
    pub fn answered(&self, seq: u64) -> Option<Duration> {
        self.answered_at(seq, Instant::now())
    }

    fn answered_at(&self, seq: u64, now: Instant) -> Option<Duration> {
        let mut s = self.st();
        let (n, at) = s.out?;
        if n != seq {
            return None;
        }
        s.out = None;
        s.stuck_said = false;
        let d = now.saturating_duration_since(at);
        if s.samples.len() < KEEP_SAMPLES {
            s.samples.push(d.as_micros() as u64);
        }
        if d > self.limit {
            s.late_count += 1;
            s.worst_late = s.worst_late.max(d);
        }
        Some(d)
    }

    /// A line for the log when the thread was late since the last line, or still
    /// hasn't answered after the limit. At most one line per [`REPORT_EVERY`].
    pub fn check(&self) -> Option<String> {
        self.check_at(Instant::now())
    }

    fn check_at(&self, now: Instant) -> Option<String> {
        let mut s = self.st();
        let due = s
            .last_line
            .is_none_or(|t| now.saturating_duration_since(t) >= REPORT_EVERY);
        if !due {
            return None;
        }
        if let Some((_, at)) = s.out {
            let waited = now.saturating_duration_since(at);
            if waited > self.limit && !s.stuck_said {
                s.stuck_said = true;
                s.last_line = Some(now);
                return Some(format!(
                    "{} hasn't answered for {} ms (a busy PC is starving it)",
                    self.what,
                    waited.as_millis()
                ));
            }
        }
        if s.late_count > 0 {
            let line = if s.late_count == 1 {
                format!(
                    "{} answered {} ms late",
                    self.what,
                    s.worst_late.as_millis()
                )
            } else {
                format!(
                    "{} answered late {} times, the worst {} ms late",
                    self.what,
                    s.late_count,
                    s.worst_late.as_millis()
                )
            };
            s.late_count = 0;
            s.worst_late = Duration::ZERO;
            s.last_line = Some(now);
            return Some(line);
        }
        None
    }

    /// Every delay measured so far.
    pub fn stats(&self) -> Stats {
        stats_of(&self.st().samples)
    }
}

/// Threads with a Windows message loop, watched by one shared watchdog thread:
/// the thread calls [`pump::watch_this_thread`] before its loop and
/// [`pump::answer`] on each message; a line goes to the log (or the sink set with
/// [`pump::set_report`]) when it answers more than [`LATE`] late. Windows only.
#[cfg(windows)]
pub mod pump {
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use super::{LATE, Pinger};

    /// The ping message posted to watched threads (`WM_APP + 0x3A1`).
    pub const WM_PING: u32 = 0x8000 + 0x3A1;
    /// How often each watched thread is pinged.
    pub const EVERY: Duration = Duration::from_secs(1);

    type Sink = Box<dyn Fn(&str) + Send + Sync>;

    struct Watch {
        thread_id: u32,
        pinger: Arc<Pinger>,
    }

    fn registry() -> &'static Mutex<Vec<Watch>> {
        static R: OnceLock<Mutex<Vec<Watch>>> = OnceLock::new();
        R.get_or_init(|| Mutex::new(Vec::new()))
    }

    fn sink() -> &'static OnceLock<Sink> {
        static S: OnceLock<Sink> = OnceLock::new();
        &S
    }

    /// Where the late lines go (default: a `tracing` warning). Set once, early.
    pub fn set_report(f: impl Fn(&str) + Send + Sync + 'static) {
        let _ = sink().set(Box::new(f));
    }

    fn say(line: &str) {
        match sink().get() {
            Some(f) => f(line),
            None => tracing::warn!("{line}"),
        }
    }

    /// While alive, the thread that made it is watched.
    pub struct Watched {
        thread_id: u32,
        pinger: Arc<Pinger>,
    }

    impl Watched {
        pub fn pinger(&self) -> &Arc<Pinger> {
            &self.pinger
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            let mut r = registry().lock().unwrap_or_else(|p| p.into_inner());
            r.retain(|w| w.thread_id != self.thread_id);
        }
    }

    /// Watch the calling thread (it must run a message loop that calls [`answer`]).
    /// `what` names it in the log line, e.g. "The keyboard and mouse thread".
    pub fn watch_this_thread(what: &str) -> Option<Watched> {
        if super::off() || !cfg!(windows) {
            return None;
        }
        #[cfg(windows)]
        {
            let thread_id = super::windows::this_thread_with_queue();
            let pinger = Arc::new(Pinger::new(what, LATE));
            registry()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(Watch {
                    thread_id,
                    pinger: pinger.clone(),
                });
            start_watchdog();
            Some(Watched { thread_id, pinger })
        }
        #[cfg(not(windows))]
        {
            let _ = what;
            None
        }
    }

    /// In the message loop: true when the message was a ping (now answered; don't
    /// dispatch it).
    pub fn answer(message: u32, wparam: usize) -> bool {
        if message != WM_PING {
            return false;
        }
        #[cfg(windows)]
        {
            let me = super::windows::this_thread_id();
            let pinger = registry()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .find(|w| w.thread_id == me)
                .map(|w| w.pinger.clone());
            if let Some(p) = pinger {
                p.answered(wparam as u64);
            }
        }
        #[cfg(not(windows))]
        let _ = wparam;
        true
    }

    #[cfg(windows)]
    fn start_watchdog() {
        static STARTED: OnceLock<()> = OnceLock::new();
        if STARTED.set(()).is_err() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("evani-qos-watchdog".into())
            .spawn(|| {
                super::keep_thread_quick(super::Role::Window);
                loop {
                    std::thread::sleep(EVERY);
                    let watched: Vec<(u32, Arc<Pinger>)> = registry()
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .iter()
                        .map(|w| (w.thread_id, w.pinger.clone()))
                        .collect();
                    for (tid, p) in watched {
                        if let Some(line) = p.check() {
                            say(&line);
                        }
                        if let Some(seq) = p.send()
                            && !super::windows::post_ping(tid, seq)
                        {
                            p.cancel(seq);
                        }
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_ping_out_at_a_time_and_late_answers_are_counted() {
        let p = Pinger::new("The test thread", Duration::from_millis(250));
        let t0 = Instant::now();
        let a = p.send_at(t0).unwrap();
        assert_eq!(p.send_at(t0), None, "no second ping while one is out");
        assert_eq!(
            p.answered_at(a, t0 + Duration::from_millis(10)),
            Some(Duration::from_millis(10))
        );
        assert_eq!(p.check_at(t0 + Duration::from_millis(20)), None, "on time");
        let b = p.send_at(t0 + Duration::from_secs(1)).unwrap();
        assert_eq!(
            p.answered_at(a, t0 + Duration::from_secs(2)),
            None,
            "stale number"
        );
        p.answered_at(b, t0 + Duration::from_millis(1600)).unwrap();
        let line = p.check_at(t0 + Duration::from_secs(2)).unwrap();
        assert_eq!(line, "The test thread answered 600 ms late");
        assert_eq!(p.stats().count, 2);
    }

    #[test]
    fn a_stuck_thread_is_said_once_and_lines_are_rate_limited() {
        let p = Pinger::new("The test thread", Duration::from_millis(250));
        let t0 = Instant::now();
        let a = p.send_at(t0).unwrap();
        assert_eq!(p.check_at(t0 + Duration::from_millis(100)), None);
        let line = p.check_at(t0 + Duration::from_millis(900)).unwrap();
        assert!(line.contains("hasn't answered for 900 ms"), "{line}");
        p.answered_at(a, t0 + Duration::from_secs(3)).unwrap();
        // The late answer waits for the next line slot (30 s after the last line).
        assert_eq!(p.check_at(t0 + Duration::from_secs(4)), None);
        let line = p.check_at(t0 + Duration::from_secs(31)).unwrap();
        assert!(line.contains("answered 3000 ms late"), "{line}");
        assert_eq!(
            p.check_at(t0 + Duration::from_secs(70)),
            None,
            "nothing new"
        );
    }

    #[test]
    fn cancelled_pings_free_the_slot() {
        let p = Pinger::new("x", LATE);
        let a = p.send().unwrap();
        p.cancel(a);
        assert!(p.send().is_some());
    }

    #[test]
    fn stats_and_words() {
        let s = stats_of(&[1000, 2000, 3000, 4000, 100_000]);
        assert_eq!(s.count, 5);
        assert_eq!(s.p50_ms, 3.0);
        assert_eq!(s.max_ms, 100.0);
        let sp = Speed {
            class: Class::Idle,
            efficiency: Efficiency::On,
        };
        assert_eq!(sp.to_string(), "idle priority, efficiency mode on");
        assert!(!sp.quick(Class::Normal));
        let ok = Speed {
            class: Class::Normal,
            efficiency: Efficiency::Off,
        };
        assert!(ok.quick(Class::Normal));
        assert_eq!(Class::Normal.min(Class::High), Class::Normal);
        assert_eq!(Class::Normal.min(Class::Idle), Class::Idle);
    }

    #[test]
    fn sweep_line_is_plain() {
        let mut s = Sweep::default();
        assert_eq!(s.line(), None);
        s.fixed.push(Fixed {
            pid: 7,
            name: "msedgewebview2.exe".into(),
            before: Speed {
                class: Class::Idle,
                efficiency: Efficiency::On,
            },
            after: Speed {
                class: Class::Normal,
                efficiency: Efficiency::Off,
            },
        });
        let l = s.line().unwrap();
        assert!(l.contains("msedgewebview2.exe (7) was at idle priority, efficiency mode on, now normal priority, efficiency mode off"), "{l}");
    }
}
