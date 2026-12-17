//! Is the other computer still there? (BUILD-PLAN M2, plan 1.1 robustness 1.)
//!
//! Each side keeps its own silence timer for each link. Anything received on the
//! connection resets it: a control message, or data on any job, transfer or update
//! stream. So a long transfer, or a control stream stuck behind bulk data for a
//! moment, never looks like a dead link, and neither side depends on the other's
//! keep-alive to prove its own view.
//!
//! The tracker is pure: the caller passes the time and the connection's count of
//! received stream frames, so tests drive it with a fake clock.

use std::time::Duration;
use tokio::time::Instant;

/// The silence timer of one link.
#[derive(Debug, Clone)]
pub struct Liveness {
    last_heard: Instant,
    /// Stream frames received on the connection when last checked.
    seen_frames: u64,
    silence: Duration,
}

impl Liveness {
    pub fn new(now: Instant, frames: u64, silence: Duration) -> Self {
        Liveness {
            last_heard: now,
            seen_frames: frames,
            silence,
        }
    }

    /// A control message arrived.
    pub fn heard(&mut self, now: Instant) {
        self.last_heard = now;
    }

    /// Looks at the connection's received stream-frame count: any new frame on
    /// any stream counts as hearing from the other side.
    pub fn observe(&mut self, now: Instant, frames: u64) {
        if frames != self.seen_frames {
            self.seen_frames = frames;
            self.last_heard = now;
        }
    }

    /// True once nothing at all was received for longer than the silence limit.
    pub fn is_silent(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_heard) > self.silence
    }

    pub fn silent_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_heard)
    }
}

/// The hard limit of the handshake (SPEC 3.1, from the control stream to `ready`
/// or `update needed`): after it the connection closes with `handshake_timeout`.
pub const HANDSHAKE_LIMIT: Duration = Duration::from_secs(30);

/// The plain sentence for `handshake_timeout`.
pub fn handshake_timeout_sentence(name: &str) -> String {
    format!(
        "{name} answered but didn't finish connecting within 30 seconds, so the connection \
         was closed. Evani.Link tries again by itself."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    /// BUILD-PLAN M2 check 10 (paused clock): a peer that sends only transfer data
    /// and no keep-alive for 40 s keeps the link alive; a peer that sends nothing
    /// is silent at 15 s (plus or minus 1 s).
    #[tokio::test(start_paused = true)]
    async fn m2_check10_transfer_data_alone_keeps_the_link_alive() {
        let start = Instant::now();
        let mut l = Liveness::new(start, 0, S(15));
        let mut frames = 0;
        // 40 s of transfer-stream frames, checked at each 5 s keep-alive tick.
        for _ in 0..8 {
            tokio::time::advance(S(5)).await;
            frames += 100; // stream frames on a transfer stream, no control message
            l.observe(Instant::now(), frames);
            assert!(!l.is_silent(Instant::now()));
        }
        assert_eq!(Instant::now() - start, S(40));
    }

    #[tokio::test(start_paused = true)]
    async fn m2_check10_total_silence_is_noticed_at_15_s() {
        let mut l = Liveness::new(Instant::now(), 7, S(15));
        let start = Instant::now();
        // Ticks every 5 s: at 5, 10, 15 s still fine; the 20 s tick sees silence.
        // With a 1 s tick (the plan's tolerance) it is seen at 16 s.
        let mut noticed = None;
        for _ in 0..30 {
            tokio::time::advance(S(1)).await;
            l.observe(Instant::now(), 7); // nothing new
            if l.is_silent(Instant::now()) {
                noticed = Some(Instant::now() - start);
                break;
            }
        }
        let at = noticed.expect("silence noticed");
        assert!(at >= S(14) && at <= S(16), "{at:?}");
    }

    /// Each side's timer works alone: muting one side changes nothing in the
    /// other's tracker, which only looks at what it received.
    #[tokio::test(start_paused = true)]
    async fn m2_check10_each_side_has_its_own_timer() {
        let t0 = Instant::now();
        let mut a = Liveness::new(t0, 0, S(15)); // A's view of B
        let mut b = Liveness::new(t0, 0, S(15)); // B's view of A
        let (mut a_rx, b_rx) = (0u64, 0u64);
        // B is muted (sends nothing); A keeps sending, so B keeps hearing A.
        for _ in 0..6 {
            tokio::time::advance(S(5)).await;
            // A hears nothing from muted B (a_rx unchanged).
            b.heard(Instant::now()); // B hears A's keep-alive
            a.observe(Instant::now(), a_rx);
            b.observe(Instant::now(), b_rx);
        }
        assert!(a.is_silent(Instant::now()), "A sees B silent");
        assert!(!b.is_silent(Instant::now()), "B's view is unchanged by A's");
        a_rx += 1;
        a.observe(Instant::now(), a_rx);
        assert!(!a.is_silent(Instant::now()));
    }

    #[test]
    fn handshake_sentence_is_plain() {
        let s = handshake_timeout_sentence("Omen 16");
        assert!(s.starts_with("Omen 16 "));
        assert!(!s.contains('_') && s.len() < 200);
    }
}
