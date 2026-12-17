//! Pointer pacing and the stuck-key safety net.
//!
//! - [`Merger`] (controlling side): moves are merged and sent at most once every
//!   8 ms, each with the running total and a new sequence number.
//! - [`Applier`] (controlled side): applies a newer total as one relative move and
//!   drops anything older.
//! - [`Guard`] (controlled side): remembers what it pressed, lets go of anything the
//!   other side no longer holds (the 250 ms snapshot), and of everything after about
//!   a second of silence or when the link drops.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use crate::keys::Key;
use crate::proto::{Button, MoveState};

/// How often pointer moves are sent at most.
pub const MOVE_PERIOD: Duration = Duration::from_millis(8);
/// How often the held keys are repeated while in control.
pub const HELD_PERIOD: Duration = Duration::from_millis(250);
/// Silence after which the controlled side lets go of every key and button.
pub const SILENCE_RELEASE: Duration = Duration::from_millis(1000);
/// Silence after which the controlled side ends the control altogether.
pub const SILENCE_END: Duration = Duration::from_secs(5);

/// Merges pointer moves (controlling side).
#[derive(Debug, Clone)]
pub struct Merger {
    period: Duration,
    state: MoveState,
    sent: MoveState,
    last_sent: Option<Instant>,
}

impl Merger {
    pub fn new(period: Duration) -> Merger {
        Merger {
            period,
            state: MoveState::default(),
            sent: MoveState::default(),
            last_sent: None,
        }
    }

    /// Starts again (the pointer just came in): totals from zero, the sequence
    /// number keeps growing.
    pub fn restart(&mut self) -> MoveState {
        let seq = self.state.seq.wrapping_add(1);
        self.state = MoveState { seq, x: 0, y: 0 };
        self.sent = self.state;
        self.last_sent = None;
        self.state
    }

    fn pending(&self) -> bool {
        self.state.x != self.sent.x || self.state.y != self.sent.y
    }

    fn take(&mut self, now: Instant) -> MoveState {
        self.state.seq = self.state.seq.wrapping_add(1);
        self.sent = self.state;
        self.last_sent = Some(now);
        self.state
    }

    /// Adds a move. Returns what to send now, or `None` when it waits for the
    /// next slot (see [`Merger::deadline`]).
    pub fn add(&mut self, dx: i32, dy: i32, now: Instant) -> Option<MoveState> {
        self.state.x = self.state.x.wrapping_add(dx);
        self.state.y = self.state.y.wrapping_add(dy);
        if !self.pending() {
            return None;
        }
        match self.last_sent {
            Some(t) if now < t + self.period => None,
            _ => Some(self.take(now)),
        }
    }

    /// When the waiting moves are due, if any wait.
    pub fn deadline(&self) -> Option<Instant> {
        if !self.pending() {
            return None;
        }
        Some(
            self.last_sent
                .map(|t| t + self.period)
                .unwrap_or_else(Instant::now),
        )
    }

    /// The waiting moves, if their slot has come.
    pub fn due(&mut self, now: Instant) -> Option<MoveState> {
        match self.deadline() {
            Some(d) if now >= d => Some(self.take(now)),
            _ => None,
        }
    }

    /// Everything now (before a click, so it lands where the pointer is).
    pub fn flush(&mut self, now: Instant) -> Option<MoveState> {
        self.pending().then(|| self.take(now))
    }

    /// The newest total (already numbered), for snapshots.
    pub fn sent(&self) -> MoveState {
        self.sent
    }
}

/// Applies totals (controlled side).
#[derive(Debug, Clone, Default)]
pub struct Applier {
    last: Option<MoveState>,
}

fn newer(a: u32, than: u32) -> bool {
    (a.wrapping_sub(than) as i32) > 0
}

/// The newer of two totals (by sequence number). Totals are running sums, so the
/// newest one alone says where the pointer should be: totals that queued up while
/// this computer was busy injecting are folded into it instead of being applied
/// one by one, which kept the pointer ever further behind on a slow computer.
pub fn newest(a: MoveState, b: MoveState) -> MoveState {
    if newer(b.seq, a.seq) { b } else { a }
}

impl Applier {
    /// The pointer came in: totals restart from `at`.
    pub fn restart(&mut self, at: MoveState) {
        self.last = Some(at);
    }

    /// The relative move to make for this total, or `None` when it is old.
    pub fn apply(&mut self, s: MoveState) -> Option<(i32, i32)> {
        let last = self.last?;
        if !newer(s.seq, last.seq) {
            return None;
        }
        self.last = Some(s);
        let d = (s.x.wrapping_sub(last.x), s.y.wrapping_sub(last.y));
        (d != (0, 0)).then_some(d)
    }

    pub fn active(&self) -> bool {
        self.last.is_some()
    }

    pub fn stop(&mut self) {
        self.last = None;
    }
}

/// One thing the guard wants let go of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    Key(Key),
    Button(Button),
}

/// What the controlled side pressed for the other computer (controlled side).
#[derive(Debug, Clone)]
pub struct Guard {
    keys: BTreeSet<Key>,
    buttons: u8,
    heard: Instant,
    released_for_silence: bool,
}

impl Guard {
    pub fn new(now: Instant) -> Guard {
        Guard {
            keys: BTreeSet::new(),
            buttons: 0,
            heard: now,
            released_for_silence: false,
        }
    }

    /// Something arrived from the controlling computer.
    pub fn heard(&mut self, now: Instant) {
        self.heard = now;
        self.released_for_silence = false;
    }

    pub fn key(&mut self, k: Key, down: bool) {
        if down {
            self.keys.insert(k);
        } else {
            self.keys.remove(&k);
        }
    }

    /// Whether this key is held for the other computer.
    pub fn holds(&self, k: Key) -> bool {
        self.keys.contains(&k)
    }

    pub fn button(&mut self, b: Button, down: bool) {
        if down {
            self.buttons |= b.bit();
        } else {
            self.buttons &= !b.bit();
        }
    }

    pub fn holds_button(&self, b: Button) -> bool {
        self.buttons & b.bit() != 0
    }

    /// The other side's snapshot: let go of anything not in it.
    pub fn snapshot(&mut self, keys: &[Key], buttons: u8) -> Vec<Release> {
        let mut out = Vec::new();
        let gone: Vec<Key> = self
            .keys
            .iter()
            .copied()
            .filter(|k| !keys.contains(k))
            .collect();
        for k in gone {
            self.keys.remove(&k);
            out.push(Release::Key(k));
        }
        for b in Button::ALL {
            if self.buttons & b.bit() != 0 && buttons & b.bit() == 0 {
                self.buttons &= !b.bit();
                out.push(Release::Button(b));
            }
        }
        out
    }

    /// Let go of everything (silence, link drop, leave, lock, hotkey).
    pub fn release_all(&mut self) -> Vec<Release> {
        let mut out: Vec<Release> = std::mem::take(&mut self.keys)
            .into_iter()
            .rev()
            .map(Release::Key)
            .collect();
        for b in Button::ALL {
            if self.buttons & b.bit() != 0 {
                out.push(Release::Button(b));
            }
        }
        self.buttons = 0;
        out
    }

    /// After [`SILENCE_RELEASE`] of silence, everything once.
    pub fn check_silence(&mut self, now: Instant) -> Vec<Release> {
        if self.released_for_silence || now.duration_since(self.heard) < SILENCE_RELEASE {
            return Vec::new();
        }
        self.released_for_silence = true;
        self.release_all()
    }

    /// How long nothing arrived.
    pub fn silent_for(&self, now: Instant) -> Duration {
        now.duration_since(self.heard)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_total_wins_even_across_the_wrap() {
        let s = |seq, x| MoveState { seq, x, y: 0 };
        assert_eq!(newest(s(4, 10), s(5, 12)), s(5, 12));
        assert_eq!(newest(s(5, 12), s(4, 10)), s(5, 12));
        assert_eq!(newest(s(u32::MAX, 1), s(1, 3)), s(1, 3));
        // Folding totals and applying the newest moves as far as applying each.
        let mut one = Applier::default();
        let mut each = Applier::default();
        one.restart(s(0, 0));
        each.restart(s(0, 0));
        let all: Vec<_> = (1..=20).map(|i| s(i, i as i32 * 3)).collect();
        let stepped: i32 = all.iter().filter_map(|t| each.apply(*t)).map(|d| d.0).sum();
        let folded = all.iter().copied().reduce(newest).unwrap();
        assert_eq!(one.apply(folded), Some((stepped, 0)));
    }

    #[test]
    fn moves_merge_to_one_per_slot_and_keep_the_total() {
        let mut m = Merger::new(MOVE_PERIOD);
        let t0 = Instant::now();
        m.restart();
        let first = m.add(3, 0, t0).unwrap();
        assert_eq!((first.x, first.y), (3, 0));
        // 100 more moves inside the slot: nothing sent, all merged.
        for i in 0..100 {
            assert_eq!(m.add(1, 1, t0 + Duration::from_micros(i * 50)), None);
        }
        assert_eq!(m.deadline(), Some(t0 + MOVE_PERIOD));
        assert_eq!(m.due(t0 + Duration::from_millis(7)), None);
        let second = m.due(t0 + MOVE_PERIOD).unwrap();
        assert_eq!((second.x, second.y), (103, 100));
        assert!(second.seq > first.seq);
        assert_eq!(m.deadline(), None);
        // A move that cancels out sends nothing.
        assert_eq!(m.add(0, 0, t0 + Duration::from_millis(30)), None);
    }

    #[test]
    fn sixty_moves_a_frame_become_about_one_datagram_per_8ms() {
        let mut m = Merger::new(MOVE_PERIOD);
        let t0 = Instant::now();
        m.restart();
        let mut sent = 0;
        // 1000 moves per second for one second (a gaming mouse).
        for ms in 0..1000u64 {
            let now = t0 + Duration::from_millis(ms);
            if m.add(1, 0, now).is_some() {
                sent += 1;
            }
            if m.due(now).is_some() {
                sent += 1;
            }
        }
        if m.flush(t0 + Duration::from_secs(1)).is_some() {
            sent += 1;
        }
        assert!((120..=130).contains(&sent), "{sent} datagrams");
        assert_eq!(m.sent().x, 1000);
    }

    #[test]
    fn the_applier_drops_old_and_reordered_totals() {
        let mut m = Merger::new(Duration::ZERO);
        let mut a = Applier::default();
        let t = Instant::now();
        a.restart(m.restart());
        let s1 = m.add(10, 0, t).unwrap();
        let s2 = m.add(5, -5, t).unwrap();
        let s3 = m.add(1, 1, t).unwrap();
        // s2 is lost, s3 arrives before s1.
        assert_eq!(a.apply(s3), Some((16, -4)));
        assert_eq!(a.apply(s1), None);
        assert_eq!(a.apply(s2), None);
        assert_eq!(a.apply(s3), None);
        // Nothing applies before the pointer came in.
        let mut b = Applier::default();
        assert_eq!(b.apply(s3), None);
    }

    #[test]
    fn sequence_numbers_wrap() {
        assert!(newer(0, u32::MAX));
        assert!(newer(5, 3));
        assert!(!newer(3, 5));
        assert!(!newer(3, 3));
    }

    #[test]
    fn snapshots_let_go_of_missed_releases() {
        let t = Instant::now();
        let mut g = Guard::new(t);
        g.key(Key::LEFT_SHIFT, true);
        g.key(Key::A, true);
        g.button(Button::Left, true);
        // The other side no longer holds A or the left button (their "up" was lost).
        let r = g.snapshot(&[Key::LEFT_SHIFT], 0);
        assert_eq!(r, vec![Release::Key(Key::A), Release::Button(Button::Left)]);
        assert!(g.holds(Key::LEFT_SHIFT));
        assert!(g.snapshot(&[Key::LEFT_SHIFT], 0).is_empty());
    }

    #[test]
    fn silence_lets_go_of_everything_once() {
        let t = Instant::now();
        let mut g = Guard::new(t);
        g.key(Key::LEFT_CTRL, true);
        g.button(Button::Right, true);
        assert!(g.check_silence(t + Duration::from_millis(900)).is_empty());
        let r = g.check_silence(t + Duration::from_millis(1001));
        assert_eq!(
            r,
            vec![Release::Key(Key::LEFT_CTRL), Release::Button(Button::Right)]
        );
        assert!(g.is_empty());
        assert!(g.check_silence(t + Duration::from_secs(3)).is_empty());
        // Hearing again re-arms it.
        g.heard(t + Duration::from_secs(3));
        g.key(Key::A, true);
        assert_eq!(
            g.check_silence(t + Duration::from_millis(4100)),
            vec![Release::Key(Key::A)]
        );
    }
}
