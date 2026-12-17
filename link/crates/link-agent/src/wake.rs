//! Wake signals (plan 1.1 robustness 3, BUILD-PLAN M3 check 10).
//!
//! A wake can show up as several notices: "resumed by the user", "resumed
//! automatically", a jump of the wall clock, a timer tick that arrives far too
//! late, and a network change once the adapter is back. Each of them alone means
//! "the links may be dead: check them again". Together they are still one wake, so
//! every signal within [`WAKE_MERGE`] of a reconnect pass joins that pass instead of
//! starting another one. Going to sleep starts afresh: the next signal after a
//! suspend always gives a pass.

use std::time::{Duration, Instant, SystemTime};

use crate::os_events::OsEvent;

/// Signals within this time of a reconnect pass join it.
pub const WAKE_MERGE: Duration = Duration::from_secs(10);

/// How often the clock watcher ticks.
pub const CLOCK_TICK: Duration = Duration::from_secs(5);

/// A tick this much later than planned, or a wall clock that moved this much more
/// (or less) than the steady clock, is a wake signal.
pub const CLOCK_SLACK: Duration = Duration::from_secs(20);

/// True for the notices that start (or join) a reconnect pass.
pub fn is_wake_signal(ev: OsEvent) -> bool {
    matches!(
        ev,
        OsEvent::Resume | OsEvent::NetworkChanged | OsEvent::ClockJump | OsEvent::LateTick
    )
}

/// Turns a stream of wake signals into reconnect passes.
#[derive(Debug, Clone)]
pub struct WakeMerger {
    window: Duration,
    last_pass: Option<Instant>,
    passes: u32,
    merged: u32,
}

impl WakeMerger {
    pub fn new(window: Duration) -> Self {
        WakeMerger {
            window,
            last_pass: None,
            passes: 0,
            merged: 0,
        }
    }

    /// The computer is going to sleep: the next wake signal is a new wake.
    pub fn suspended(&mut self) {
        self.last_pass = None;
    }

    /// A wake signal arrived at `now`: true if it starts a reconnect pass, false if
    /// it joins the one that just ran.
    pub fn signal(&mut self, now: Instant) -> bool {
        match self.last_pass {
            Some(t) if now.saturating_duration_since(t) < self.window => {
                self.merged += 1;
                false
            }
            _ => {
                self.last_pass = Some(now);
                self.passes += 1;
                true
            }
        }
    }

    /// Reconnect passes so far, and signals merged into them.
    pub fn counts(&self) -> (u32, u32) {
        (self.passes, self.merged)
    }
}

/// One reading of both clocks.
#[derive(Debug, Clone, Copy)]
pub struct ClockReading {
    pub steady: Instant,
    pub wall: SystemTime,
}

impl ClockReading {
    pub fn now() -> Self {
        ClockReading {
            steady: Instant::now(),
            wall: SystemTime::now(),
        }
    }
}

/// Compares two readings `tick` apart (as planned): a late tick or a clock jump,
/// if either is past [`CLOCK_SLACK`]. A late tick wins when both are true.
pub fn clock_signal(prev: ClockReading, now: ClockReading, tick: Duration) -> Option<OsEvent> {
    let steady = now.steady.saturating_duration_since(prev.steady);
    if steady > tick + CLOCK_SLACK {
        return Some(OsEvent::LateTick);
    }
    let wall_secs = match now.wall.duration_since(prev.wall) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    };
    if (wall_secs - steady.as_secs_f64()).abs() > CLOCK_SLACK.as_secs_f64() {
        return Some(OsEvent::ClockJump);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M3 check 10 (the merge window): each signal alone gives one pass; five
    /// within the window give one; a suspend starts afresh.
    #[test]
    fn m3_check10_signals_merge_into_one_pass_per_wake() {
        let mut m = WakeMerger::new(WAKE_MERGE);
        let t0 = Instant::now();
        // Five signals within 10 s: one pass.
        assert!(m.signal(t0));
        for s in 1..5u64 {
            assert!(
                !m.signal(t0 + Duration::from_secs(2 * s)),
                "signal {s} joins"
            );
        }
        assert_eq!(m.counts(), (1, 4));
        // Past the window: a new pass.
        assert!(m.signal(t0 + Duration::from_secs(11)));
        // A suspend in between: the wake after it is always a pass.
        m.suspended();
        assert!(m.signal(t0 + Duration::from_secs(12)));
        assert_eq!(m.counts(), (3, 4));
    }

    #[test]
    fn m3_check10_clock_jump_and_late_tick_are_seen() {
        let t = Instant::now();
        let w = SystemTime::now();
        let prev = ClockReading { steady: t, wall: w };
        let tick = CLOCK_TICK;
        // On time: nothing.
        let ok = ClockReading {
            steady: t + tick,
            wall: w + tick,
        };
        assert_eq!(clock_signal(prev, ok, tick), None);
        // A little late (busy computer): nothing.
        let busy = ClockReading {
            steady: t + tick + Duration::from_secs(5),
            wall: w + tick + Duration::from_secs(5),
        };
        assert_eq!(clock_signal(prev, busy, tick), None);
        // The steady clock moved 40 s for a 5 s tick: a late tick.
        let late = ClockReading {
            steady: t + Duration::from_secs(45),
            wall: w + Duration::from_secs(45),
        };
        assert_eq!(clock_signal(prev, late, tick), Some(OsEvent::LateTick));
        // The wall clock jumped an hour forward, or a minute back: a clock jump.
        let fwd = ClockReading {
            steady: t + tick,
            wall: w + Duration::from_secs(3600),
        };
        assert_eq!(clock_signal(prev, fwd, tick), Some(OsEvent::ClockJump));
        let back = ClockReading {
            steady: t + tick,
            wall: w - Duration::from_secs(60),
        };
        assert_eq!(clock_signal(prev, back, tick), Some(OsEvent::ClockJump));
    }

    #[test]
    fn only_wake_notices_are_wake_signals() {
        for ev in [
            OsEvent::Resume,
            OsEvent::NetworkChanged,
            OsEvent::ClockJump,
            OsEvent::LateTick,
        ] {
            assert!(is_wake_signal(ev), "{ev:?}");
        }
        for ev in [
            OsEvent::Suspend,
            OsEvent::DisplayOff,
            OsEvent::DisplayOn,
            OsEvent::SessionEnding,
        ] {
            assert!(!is_wake_signal(ev), "{ev:?}");
        }
    }
}
