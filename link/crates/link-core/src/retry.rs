//! When to try a lost link again (BUILD-PLAN M2, plan 1.1 robustness 2).
//!
//! After a link is lost the session dials again at once, then on a schedule that
//! starts fast and backs off: every 1 s for the first 5 minutes of the outage,
//! every 5 s for the next 5 minutes, every 10 s for the next 10 minutes, then every
//! 30 s for as long as it takes. Each wait gets up to 20 % random jitter so many
//! computers that lost the same router do not dial in step. A success resets it.
//! A peer that said `Goodbye (sleeping)` or `Goodbye (quitting)` starts on the slow
//! part: it will dial us itself when it is back.
//!
//! The numbers are our own choice (idea source only, see BUILD-PLAN 8.3).

use std::time::Duration;

/// One stretch of the schedule: try every `every`, for `lasts` of the outage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phase {
    pub every: Duration,
    pub lasts: Duration,
}

/// The whole schedule. [`RetryPlan::default`] is the product's.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryPlan {
    /// The fast phases, in order.
    pub phases: Vec<Phase>,
    /// The wait after the last phase, forever.
    pub cap: Duration,
    /// Largest share of a wait added or taken away at random (0.2 = 20 %).
    pub jitter: f64,
    /// How many phases a slow start skips (sleeping or quitting peers).
    pub slow_skips: usize,
}

impl Default for RetryPlan {
    fn default() -> Self {
        let p = |every: u64, lasts: u64| Phase {
            every: Duration::from_secs(every),
            lasts: Duration::from_secs(lasts),
        };
        RetryPlan {
            phases: vec![p(1, 5 * 60), p(5, 5 * 60), p(10, 10 * 60)],
            cap: Duration::from_secs(30),
            jitter: 0.2,
            slow_skips: 1,
        }
    }
}

impl RetryPlan {
    /// A plan with no fast phases: at once, then every `cap` (tests).
    pub fn every(cap: Duration) -> Self {
        RetryPlan {
            phases: Vec::new(),
            cap,
            jitter: 0.0,
            slow_skips: 0,
        }
    }

    /// The wait between attempts (before jitter) at `since_outage` into an outage.
    /// `slow`: the peer said it was going to sleep or quitting.
    pub fn interval_at(&self, since_outage: Duration, slow: bool) -> Duration {
        let skip = if slow { self.slow_skips } else { 0 };
        let mut start = Duration::ZERO;
        for ph in self.phases.iter().skip(skip) {
            let end = start + ph.lasts;
            if since_outage < end {
                return ph.every;
            }
            start = end;
        }
        self.cap
    }

    /// The wait before the next attempt, with jitter. `unit` is a random number in
    /// `0.0..=1.0`; 0.5 gives the plain interval.
    pub fn delay(&self, since_outage: Duration, slow: bool, unit: f64) -> Duration {
        let base = self.interval_at(since_outage, slow);
        let unit = unit.clamp(0.0, 1.0);
        let factor = 1.0 + self.jitter * (2.0 * unit - 1.0);
        base.mul_f64(factor.max(0.0))
    }

    /// The longest wait this plan can give (cap plus jitter).
    pub fn longest(&self) -> Duration {
        self.cap.mul_f64(1.0 + self.jitter)
    }
}

/// A random number in `0.0..=1.0` for the jitter.
pub fn random_unit() -> f64 {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        return 0.5;
    }
    f64::from(u32::from_le_bytes(b)) / f64::from(u32::MAX)
}

/// At most this many dials are in flight at once, across every peer.
pub const MAX_DIALS_IN_FLIGHT: usize = 4;

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    /// The attempt times of one outage, simulated with a fake clock: each attempt
    /// fails at once and the next waits `delay`.
    fn attempt_times(plan: &RetryPlan, slow: bool, until: Duration, unit: f64) -> Vec<Duration> {
        let mut t = Duration::ZERO;
        let mut out = vec![t];
        while t < until {
            t += plan.delay(t, slow, unit);
            out.push(t);
        }
        out
    }

    /// BUILD-PLAN M2 check 12: 0 s, then about every 1 s until 5 minutes, then
    /// 5 s, 10 s, 30 s.
    #[test]
    fn m2_check12_schedule_is_fast_then_backs_off_to_the_cap() {
        let plan = RetryPlan::default();
        let times = attempt_times(&plan, false, S(40 * 60), 0.5);
        assert_eq!(times[0], Duration::ZERO, "the first attempt is at once");
        let gaps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
        for (i, g) in gaps.iter().enumerate() {
            let at = times[i];
            let want = if at < S(300) {
                S(1)
            } else if at < S(600) {
                S(5)
            } else if at < S(1200) {
                S(10)
            } else {
                S(30)
            };
            assert_eq!(*g, want, "gap after the attempt at {at:?}");
        }
        // About 300 attempts in the first 5 minutes.
        let first5 = times.iter().filter(|t| **t < S(300)).count();
        assert!((299..=301).contains(&first5), "{first5}");
        // The cap is 30 s, never more (before jitter).
        assert_eq!(plan.interval_at(S(24 * 3600), false), S(30));
    }

    #[test]
    fn m2_check12_jitter_stays_within_20_percent() {
        let plan = RetryPlan::default();
        for at in [S(0), S(200), S(400), S(900), S(5000)] {
            let base = plan.interval_at(at, false);
            for i in 0..=100 {
                let d = plan.delay(at, false, f64::from(i) / 100.0);
                assert!(
                    d >= base.mul_f64(0.8) && d <= base.mul_f64(1.2),
                    "{at:?}: {d:?}"
                );
            }
        }
        // Real random numbers too.
        for _ in 0..1000 {
            let u = random_unit();
            assert!((0.0..=1.0).contains(&u));
            let d = plan.delay(S(10), false, u);
            assert!(d >= Duration::from_millis(800) && d <= Duration::from_millis(1200));
        }
        assert_eq!(plan.longest(), S(36));
    }

    #[test]
    fn m2_check12_a_sleeping_peer_starts_on_the_slow_phase() {
        let plan = RetryPlan::default();
        assert_eq!(plan.interval_at(S(0), true), S(5));
        assert_eq!(plan.interval_at(S(299), true), S(5));
        assert_eq!(plan.interval_at(S(300), true), S(10));
        assert_eq!(plan.interval_at(S(900), true), S(30));
        // An updating peer keeps the fast phase (slow = false).
        assert_eq!(plan.interval_at(S(0), false), S(1));
    }

    #[test]
    fn every_plan_is_flat() {
        let plan = RetryPlan::every(S(3));
        assert_eq!(plan.interval_at(S(0), false), S(3));
        assert_eq!(plan.delay(S(100), true, 0.0), S(3));
    }
}
