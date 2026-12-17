//! Offers in flight (SPEC 4.4; BUILD-PLAN M7 "reservation held 60 s; an offer
//! unanswered for 30 s counts as declined; offers rate-limited per peer").
//!
//! - [`OfferClock`]: the requester's 30 s timer per offer → `no_reply`.
//! - [`RateLimiter`]: a token bucket per peer, so one computer can't flood another
//!   with offers (excess offers are declined `busy`).
//! - [`Ledger`]: what this computer's own jobs hold, across every peer: the
//!   resources reserved for 60 s after `JobAccept`, the running jobs, and the queue
//!   with its positions and wait estimates for `JobQueued`. One per computer,
//!   shared by the engines of all its peers ([`SharedLedger`]).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use link_proto::{JobId, JobOffer, JobSize, Requirements};
use tokio::time::Instant;

use crate::checks::LoadNow;

/// SPEC 4.4: resources are reserved for 60 s after `JobAccept`.
pub const RESERVATION: Duration = Duration::from_secs(60);
/// SPEC 4.4: an offer with no reply in 30 s counts as declined.
pub const OFFER_TIMEOUT: Duration = Duration::from_secs(30);

/// The requester's timers for offers waiting for a reply.
#[derive(Debug, Default)]
pub struct OfferClock {
    sent: HashMap<JobId, Instant>,
}

impl OfferClock {
    pub fn start(&mut self, job: JobId, now: Instant) {
        self.sent.insert(job, now);
    }

    /// The offer was answered (accepted, queued or declined).
    pub fn answered(&mut self, job: JobId) {
        self.sent.remove(&job);
    }

    pub fn is_waiting(&self, job: JobId) -> bool {
        self.sent.contains_key(&job)
    }

    /// Offers unanswered for `timeout`; they are removed from the clock.
    pub fn expired(&mut self, now: Instant, timeout: Duration) -> Vec<JobId> {
        let out: Vec<JobId> = self
            .sent
            .iter()
            .filter(|(_, at)| now.saturating_duration_since(**at) >= timeout)
            .map(|(j, _)| *j)
            .collect();
        for j in &out {
            self.sent.remove(j);
        }
        out
    }
}

/// A token bucket: `burst` offers at once, then one every `every`.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    burst: u32,
    every: Duration,
    tokens: f64,
    last: Option<Instant>,
}

impl RateLimiter {
    /// The default: 10 offers at once, then one every 6 s (10 a minute).
    pub fn per_peer() -> Self {
        Self::new(10, Duration::from_secs(6))
    }

    pub fn new(burst: u32, every: Duration) -> Self {
        RateLimiter {
            burst: burst.max(1),
            every: every.max(Duration::from_millis(1)),
            tokens: f64::from(burst.max(1)),
            last: None,
        }
    }

    /// Take one token. `false` = over the limit.
    pub fn try_take(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last {
            let dt = now.saturating_duration_since(last).as_secs_f64();
            self.tokens = (self.tokens + dt / self.every.as_secs_f64()).min(f64::from(self.burst));
        }
        self.last = Some(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Fixed room every job gets on top of its inputs, expected result and declared
/// working space: its own small files (a manifest, logs, a tool's settings) must
/// never trip the limit. 0.2.0 gave none, so a 4 GB folder job failed 1 s after it
/// started ("used more disk space than its limit of 4096 MB").
pub const DISK_HEADROOM: u64 = 256 << 20;

/// The disk a job's folder may use on the worker, its inputs included: inputs,
/// expected result and declared working space, plus [`DISK_HEADROOM`] and a
/// twentieth more. The requester's limit, the worker's reservation and the
/// "enough free disk" check all use this one number.
pub fn job_disk_bytes(size: &JobSize, requirements: &Requirements) -> u64 {
    let base = size
        .input_bytes
        .saturating_add(size.result_bytes)
        .saturating_add(requirements.disk_bytes);
    base.saturating_add(DISK_HEADROOM).saturating_add(base / 20)
}

/// What one job holds on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Claim {
    pub ram: u64,
    pub vram: u64,
    pub threads: u32,
    pub disk: u64,
}

impl Claim {
    pub fn of(offer: &JobOffer) -> Self {
        Claim {
            ram: offer.requirements.ram_bytes,
            vram: offer.requirements.vram_bytes,
            threads: offer.requirements.cpu_cores.max(1),
            disk: job_disk_bytes(&offer.size, &offer.requirements),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Reserved until this moment (or for as long as its inputs are on the way).
    Reserved {
        until: Instant,
        sending: bool,
    },
    Running {
        expected_end: Instant,
    },
}

/// A job waiting in this computer's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub peer: String,
    pub job: JobId,
    pub expected_secs: u64,
    pub claim: Claim,
}

/// What this computer's own jobs hold, across all peers.
#[derive(Debug)]
pub struct Ledger {
    pub max_running: u32,
    pub max_queue: u32,
    holds: HashMap<(String, JobId), (Claim, Hold)>,
    queue: VecDeque<Queued>,
}

/// One ledger per computer, shared by the engines of all its peers.
pub type SharedLedger = Arc<Mutex<Ledger>>;

/// A new shared ledger.
pub fn shared_ledger(max_running: u32, max_queue: u32) -> SharedLedger {
    Arc::new(Mutex::new(Ledger::new(max_running, max_queue)))
}

/// Lock a shared ledger. A panic elsewhere while it was held leaves plain data
/// behind, so a poisoned lock is still used.
pub fn lock(l: &SharedLedger) -> MutexGuard<'_, Ledger> {
    l.lock().unwrap_or_else(|p| p.into_inner())
}

impl Ledger {
    pub fn new(max_running: u32, max_queue: u32) -> Self {
        Ledger {
            max_running: max_running.max(1),
            max_queue,
            holds: HashMap::new(),
            queue: VecDeque::new(),
        }
    }

    fn key(peer: &str, job: JobId) -> (String, JobId) {
        (peer.to_string(), job)
    }

    /// The totals the checks need (`queue_wait_secs` is the wait of a new job
    /// joining the end of the queue).
    pub fn load(&self, now: Instant) -> LoadNow {
        let mut l = LoadNow {
            max_running: self.max_running,
            max_queue: self.max_queue,
            queued: self.queue.len() as u32,
            ..LoadNow::default()
        };
        for (claim, hold) in self.holds.values() {
            match hold {
                Hold::Reserved { .. } => l.reserved += 1,
                Hold::Running { .. } => l.running += 1,
            }
            l.ram_held = l.ram_held.saturating_add(claim.ram);
            l.vram_held = l.vram_held.saturating_add(claim.vram);
            l.threads_held = l.threads_held.saturating_add(claim.threads);
            l.disk_held = l.disk_held.saturating_add(claim.disk);
        }
        l.queue_wait_secs = self.wait_before(self.queue.len(), now);
        l
    }

    /// Reserve for a job just accepted (SPEC 4.4, 60 s).
    pub fn reserve(
        &mut self,
        peer: &str,
        job: JobId,
        claim: Claim,
        now: Instant,
        hold_for: Duration,
    ) {
        self.queue.retain(|q| !(q.peer == peer && q.job == job));
        self.holds.insert(
            Self::key(peer, job),
            (
                claim,
                Hold::Reserved {
                    until: now + hold_for,
                    sending: false,
                },
            ),
        );
    }

    /// The job's inputs started to arrive: keep the reservation until they are in.
    pub fn inputs_arriving(&mut self, peer: &str, job: JobId) {
        if let Some((_, Hold::Reserved { sending, .. })) = self.holds.get_mut(&Self::key(peer, job))
        {
            *sending = true;
        }
    }

    /// The job started running.
    pub fn start_running(
        &mut self,
        peer: &str,
        job: JobId,
        claim: Claim,
        expected: Duration,
        now: Instant,
    ) {
        self.queue.retain(|q| !(q.peer == peer && q.job == job));
        self.holds.insert(
            Self::key(peer, job),
            (
                claim,
                Hold::Running {
                    expected_end: now + expected,
                },
            ),
        );
    }

    /// Reservations past their time whose inputs never started (for `peer`).
    pub fn expired_reservations(&self, peer: &str, now: Instant) -> Vec<JobId> {
        self.holds
            .iter()
            .filter(|((p, _), (_, h))| {
                p == peer && matches!(h, Hold::Reserved { until, sending: false } if now >= *until)
            })
            .map(|((_, j), _)| *j)
            .collect()
    }

    /// The job ended, was cancelled or its reservation lapsed. Returns whether it
    /// held anything (so the queue may move).
    pub fn release(&mut self, peer: &str, job: JobId) -> bool {
        self.queue.retain(|q| !(q.peer == peer && q.job == job));
        self.holds.remove(&Self::key(peer, job)).is_some()
    }

    /// Put a job at the end of the queue. Returns its position (1 = next).
    pub fn enqueue(&mut self, q: Queued) -> u32 {
        if let Some(p) = self.position(&q.peer, q.job) {
            return p;
        }
        self.queue.push_back(q);
        self.queue.len() as u32
    }

    /// Position in the queue, 1 = next.
    pub fn position(&self, peer: &str, job: JobId) -> Option<u32> {
        self.queue
            .iter()
            .position(|q| q.peer == peer && q.job == job)
            .map(|i| i as u32 + 1)
    }

    /// The job at the head of the queue.
    pub fn head(&self) -> Option<&Queued> {
        self.queue.front()
    }

    /// Estimated seconds before the job at `index` in the queue (0-based) starts:
    /// the running jobs' expected remaining time, then the jobs ahead of it, spread
    /// over the job slots.
    pub fn wait_before(&self, index: usize, now: Instant) -> u64 {
        let mut slots: Vec<u64> = self
            .holds
            .values()
            .map(|(_, h)| match h {
                Hold::Running { expected_end } => {
                    expected_end.saturating_duration_since(now).as_secs()
                }
                Hold::Reserved { .. } => 0,
            })
            .collect();
        slots.resize(slots.len().max(self.max_running as usize), 0);
        slots.sort_unstable();
        slots.truncate(self.max_running as usize);
        for q in self.queue.iter().take(index) {
            // The earliest free slot takes the next job.
            if let Some(min) = slots.iter_mut().min() {
                *min = min.saturating_add(q.expected_secs);
            }
        }
        slots.into_iter().min().unwrap_or(0)
    }

    /// Position and wait estimate of a queued job, for `JobQueued`.
    pub fn queue_info(&self, peer: &str, job: JobId, now: Instant) -> Option<(u32, u64)> {
        let p = self.position(peer, job)?;
        Some((p, self.wait_before(p as usize - 1, now)))
    }

    pub fn holds(&self, peer: &str, job: JobId) -> bool {
        self.holds.contains_key(&Self::key(peer, job))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(n: u8) -> JobId {
        JobId([n; 16])
    }

    #[test]
    fn offers_unanswered_for_30_s_expire_once() {
        let t0 = Instant::now();
        let mut c = OfferClock::default();
        c.start(j(1), t0);
        c.start(j(2), t0 + Duration::from_secs(10));
        assert!(
            c.expired(t0 + Duration::from_secs(29), OFFER_TIMEOUT)
                .is_empty()
        );
        assert_eq!(
            c.expired(t0 + Duration::from_secs(30), OFFER_TIMEOUT),
            vec![j(1)]
        );
        assert!(
            c.expired(t0 + Duration::from_secs(31), OFFER_TIMEOUT)
                .is_empty(),
            "once"
        );
        c.answered(j(2));
        assert!(
            c.expired(t0 + Duration::from_secs(99), OFFER_TIMEOUT)
                .is_empty()
        );
    }

    /// The owner's 4 GB test: 4 × 1 GiB in, no result size given, no declared
    /// working space. The job's folder may now hold its inputs plus headroom
    /// (`Claim::of` and the free-disk check use this same function).
    #[test]
    fn a_job_gets_disk_headroom_and_the_reservation_matches() {
        let size = JobSize {
            input_bytes: 4 << 30,
            input_files: 4,
            result_bytes: 0,
        };
        let req = Requirements::default();
        let d = job_disk_bytes(&size, &req);
        assert_eq!(d, (4u64 << 30) + DISK_HEADROOM + ((4u64 << 30) / 20));
        assert!(d > (4 << 30) + (1 << 20), "a result and a manifest fit");
        // An empty job still has room for its own small files.
        assert_eq!(
            job_disk_bytes(&JobSize::default(), &Requirements::default()),
            DISK_HEADROOM
        );
    }

    #[test]
    fn rate_limiter_allows_a_burst_then_paces() {
        let t0 = Instant::now();
        let mut r = RateLimiter::new(3, Duration::from_secs(6));
        assert!(r.try_take(t0));
        assert!(r.try_take(t0));
        assert!(r.try_take(t0));
        assert!(!r.try_take(t0), "burst used up");
        assert!(!r.try_take(t0 + Duration::from_secs(5)));
        assert!(
            r.try_take(t0 + Duration::from_secs(7)),
            "one more after 6 s"
        );
        assert!(r.try_take(t0 + Duration::from_secs(100)));
    }

    #[test]
    fn reservation_lapses_after_60_s_unless_inputs_are_arriving() {
        let t0 = Instant::now();
        let mut l = Ledger::new(2, 2);
        let c = Claim {
            ram: 1 << 30,
            vram: 0,
            threads: 2,
            disk: 10,
        };
        l.reserve("A", j(1), c, t0, RESERVATION);
        l.reserve("A", j(2), c, t0, RESERVATION);
        l.inputs_arriving("A", j(2));
        assert_eq!(l.load(t0).reserved, 2);
        assert_eq!(l.load(t0).ram_held, 2 << 30);
        assert!(
            l.expired_reservations("A", t0 + Duration::from_secs(59))
                .is_empty()
        );
        assert_eq!(l.expired_reservations("A", t0 + RESERVATION), vec![j(1)]);
        assert!(
            l.expired_reservations("B", t0 + RESERVATION).is_empty(),
            "per peer"
        );
        assert!(l.release("A", j(1)));
        assert!(!l.release("A", j(1)));
    }

    #[test]
    fn queue_positions_and_estimates() {
        let t0 = Instant::now();
        let mut l = Ledger::new(1, 3);
        let c = Claim::default();
        l.start_running("A", j(1), c, Duration::from_secs(100), t0);
        let q = |n: u8, s: u64| Queued {
            peer: "B".into(),
            job: j(n),
            expected_secs: s,
            claim: c,
        };
        assert_eq!(l.enqueue(q(2, 50)), 1);
        assert_eq!(l.enqueue(q(3, 20)), 2);
        assert_eq!(l.enqueue(q(2, 50)), 1, "a repeat keeps its place");
        assert_eq!(l.queue_info("B", j(2), t0), Some((1, 100)));
        assert_eq!(l.queue_info("B", j(3), t0), Some((2, 150)));
        assert_eq!(l.load(t0).queued, 2);
        assert_eq!(l.load(t0).queue_wait_secs, 170);
        l.release("A", j(1));
        l.reserve("B", j(2), c, t0, RESERVATION);
        assert_eq!(l.position("B", j(3)), Some(1));
        assert_eq!(l.head().map(|h| h.job), Some(j(3)));
    }
}
