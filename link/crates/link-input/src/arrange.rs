//! One shared arrangement for two paired computers: where each sits next to the
//! other, as the owner last saved it on either of them.
//!
//! Each computer keeps, for each paired computer, *where that computer sits seen
//! from here* and a [`Stamp`]: a version counter, the save time and the computer
//! that saved it. When the two link up, and on every save while they are linked,
//! they swap their records ([`LayoutSync`], on the input stream as
//! [`crate::proto::Open::Layout`]) and both apply the same rule ([`merge`]): the
//! newest save wins, and the loser takes the winner's record mirrored (if B is to
//! the right of A, then seen from B, A is to the left).
//!
//! "Newest" is the higher version first (each save is one more than the newest
//! version this computer has seen for the pair, so a computer with a wrong clock
//! still wins with a save made after the other's), then the later save time, then
//! the larger computer ID, so both computers always pick the same record. An older
//! Evani.Link doesn't know the message: it drops the stream and nothing is synced.

use serde::{Deserialize, Serialize};

use crate::layout::{Screens, Side};

/// The version of the layout message.
pub const LAYOUT_PROTOCOL: u16 = 1;
/// Most monitors sent for one computer.
pub const MAX_MONITORS: usize = 16;
/// Longest computer name kept in a stamp.
pub const MAX_NAME: usize = 128;

/// Who saved an arrangement, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// One more than the newest version seen for this pair at the time of saving.
    pub version: u64,
    /// The saving computer's clock, Unix milliseconds (only a tie-break).
    pub saved_unix_ms: u64,
    /// The saving computer's ID (its Iroh endpoint ID).
    pub by: [u8; 32],
    /// The saving computer's name, for "Last saved ... on <name>".
    pub by_name: String,
}

impl Stamp {
    /// The sort key: version, then time, then computer ID.
    fn key(&self) -> (u64, u64, [u8; 32]) {
        (self.version, self.saved_unix_ms, self.by)
    }

    /// Whether `self` is newer than `other` under the shared rule.
    pub fn newer_than(&self, other: &Stamp) -> bool {
        self.key() > other.key()
    }

    /// The stamp for a new save on computer `by`, after `last` (the newest stamp
    /// this computer has for the pair).
    pub fn next(last: Option<&Stamp>, saved_unix_ms: u64, by: [u8; 32], by_name: &str) -> Stamp {
        Stamp {
            version: last.map_or(0, |s| s.version).saturating_add(1),
            saved_unix_ms,
            by,
            by_name: by_name.chars().take(MAX_NAME).collect(),
        }
    }
}

/// One computer's saved arrangement for a pair: where the *other* computer sits,
/// seen from the computer that holds the record (`None`: not next to it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairLayout {
    pub side: Option<Side>,
    pub stamp: Stamp,
}

impl PairLayout {
    /// The same arrangement seen from the other computer.
    pub fn mirrored(&self) -> PairLayout {
        PairLayout {
            side: self.side.map(Side::opposite),
            stamp: self.stamp.clone(),
        }
    }
}

/// What two computers swap: the sender's name and monitors, and its record for
/// the receiver (where the receiver sits, seen from the sender), if it has one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutSync {
    pub protocol: u16,
    pub name: String,
    /// The sender's monitors, so the receiver can draw them.
    pub screens: Screens,
    /// `None`: this computer has never saved or received an arrangement for the pair.
    pub pair: Option<PairLayout>,
}

impl LayoutSync {
    /// Keeps the message small: at most [`MAX_MONITORS`] monitors, a short name.
    pub fn trimmed(mut self) -> LayoutSync {
        self.screens.monitors.truncate(MAX_MONITORS);
        self.name = self.name.chars().take(MAX_NAME).collect();
        if let Some(p) = &mut self.pair {
            p.stamp.by_name = p.stamp.by_name.chars().take(MAX_NAME).collect();
        }
        self
    }
}

/// What a computer does after the swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merge {
    /// Its own record is the newest (or both are the same): keep it.
    Keep,
    /// The other computer's record is newer: save this one (already mirrored).
    Adopt(PairLayout),
}

/// The shared rule. `mine` is this computer's record (where the other computer
/// sits, seen from here); `theirs` is the other computer's record as it sent it
/// (where this computer sits, seen from there). Both computers run this with the
/// arguments swapped and end up with the same arrangement.
pub fn merge(mine: Option<&PairLayout>, theirs: Option<&PairLayout>) -> Merge {
    match (mine, theirs) {
        (_, None) => Merge::Keep,
        (None, Some(t)) => Merge::Adopt(t.mirrored()),
        (Some(m), Some(t)) => {
            if t.stamp.newer_than(&m.stamp) {
                Merge::Adopt(t.mirrored())
            } else {
                Merge::Keep
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; 32] = [0x11; 32];
    const B: [u8; 32] = [0x22; 32];

    fn rec(side: Option<Side>, version: u64, ms: u64, by: [u8; 32], name: &str) -> PairLayout {
        PairLayout {
            side,
            stamp: Stamp {
                version,
                saved_unix_ms: ms,
                by,
                by_name: name.into(),
            },
        }
    }

    /// Runs the rule on both computers and returns their records afterwards.
    fn swap(
        a: Option<PairLayout>,
        b: Option<PairLayout>,
    ) -> (Option<PairLayout>, Option<PairLayout>) {
        let a2 = match merge(a.as_ref(), b.as_ref()) {
            Merge::Keep => a.clone(),
            Merge::Adopt(r) => Some(r),
        };
        let b2 = match merge(b.as_ref(), a.as_ref()) {
            Merge::Keep => b,
            Merge::Adopt(r) => Some(r),
        };
        (a2, b2)
    }

    #[test]
    fn the_newer_version_wins_and_is_mirrored() {
        // A says B is to its right (version 3); B still says A is above it (version 2).
        let a = rec(Some(Side::Right), 3, 1_000, A, "Desk");
        let b = rec(Some(Side::Below), 2, 9_000, B, "Laptop");
        let (a2, b2) = swap(Some(a.clone()), Some(b));
        assert_eq!(a2.as_ref(), Some(&a));
        // On B, A is now to the left, with A's stamp.
        let b2 = b2.unwrap();
        assert_eq!(b2.side, Some(Side::Left));
        assert_eq!(b2.stamp, a.stamp);
    }

    #[test]
    fn a_wrong_clock_does_not_beat_a_newer_version() {
        // B's clock is a year ahead, but A saved after it had seen B's save.
        let b = rec(Some(Side::Left), 4, 2_000_000_000_000, B, "Laptop");
        let a = rec(Some(Side::Above), 5, 1_700_000_000_000, A, "Desk");
        let (a2, b2) = swap(Some(a.clone()), Some(b));
        assert_eq!(a2, Some(a.clone()));
        assert_eq!(b2.unwrap().side, Some(Side::Below));
    }

    #[test]
    fn same_version_goes_to_the_later_save_then_the_larger_id() {
        // Both saved once while apart: the later one wins.
        let a = rec(Some(Side::Right), 7, 5_000, A, "Desk");
        let b = rec(Some(Side::Above), 7, 6_000, B, "Laptop");
        let (a2, b2) = swap(Some(a), Some(b.clone()));
        assert_eq!(a2.as_ref().unwrap().side, Some(Side::Below));
        assert_eq!(a2.as_ref().unwrap().stamp, b.stamp);
        assert_eq!(b2, Some(b));
        // Same version and the same millisecond: the larger ID (B) wins on both.
        let a = rec(Some(Side::Right), 7, 5_000, A, "Desk");
        let b = rec(Some(Side::Above), 7, 5_000, B, "Laptop");
        let (a2, b2) = swap(Some(a.clone()), Some(b.clone()));
        assert_eq!(a2.unwrap().side, Some(Side::Below));
        assert_eq!(b2, Some(b.clone()));
        // And the other way round the result is the same.
        let (b3, a3) = swap(Some(b.clone()), Some(a));
        assert_eq!(b3, Some(b));
        assert_eq!(a3.unwrap().side, Some(Side::Below));
    }

    #[test]
    fn after_the_swap_both_agree_and_a_second_swap_changes_nothing() {
        let cases = [
            (Some(rec(Some(Side::Left), 1, 10, A, "Desk")), None),
            (None, Some(rec(Some(Side::Above), 1, 10, B, "Laptop"))),
            (
                Some(rec(None, 2, 10, A, "Desk")),
                Some(rec(Some(Side::Right), 1, 99, B, "Laptop")),
            ),
        ];
        for (a, b) in cases {
            let (a2, b2) = swap(a, b);
            let (a2, b2) = (a2.unwrap(), b2.unwrap());
            assert_eq!(a2.stamp, b2.stamp);
            assert_eq!(a2.side, b2.side.map(Side::opposite));
            let (a3, b3) = swap(Some(a2.clone()), Some(b2.clone()));
            assert_eq!((a3, b3), (Some(a2), Some(b2)));
        }
    }

    #[test]
    fn mirroring_turns_every_side_round_and_keeps_not_placed() {
        for (s, m) in [
            (Side::Left, Side::Right),
            (Side::Right, Side::Left),
            (Side::Above, Side::Below),
            (Side::Below, Side::Above),
        ] {
            assert_eq!(rec(Some(s), 1, 1, A, "x").mirrored().side, Some(m));
        }
        assert_eq!(rec(None, 1, 1, A, "x").mirrored().side, None);
    }

    #[test]
    fn nothing_from_the_other_side_keeps_ours() {
        // An older Evani.Link sends nothing; a newer one that never saved sends no record.
        let a = rec(Some(Side::Right), 1, 1, A, "Desk");
        assert_eq!(merge(Some(&a), None), Merge::Keep);
        assert_eq!(merge(None, None), Merge::Keep);
    }

    #[test]
    fn a_new_save_beats_everything_seen_so_far() {
        let seen = rec(Some(Side::Right), 9, 50_000, B, "Laptop").stamp;
        // Even with a clock far behind, the next save on A is newer.
        let s = Stamp::next(Some(&seen), 1, A, "Desk");
        assert_eq!(s.version, 10);
        assert!(s.newer_than(&seen));
        assert_eq!(Stamp::next(None, 5, A, "Desk").version, 1);
    }

    #[test]
    fn the_message_fits_a_frame_and_long_names_are_cut() {
        let sync = LayoutSync {
            protocol: LAYOUT_PROTOCOL,
            name: "n".repeat(10_000),
            screens: Screens {
                monitors: vec![Screens::single(3840, 2160).monitors[0]; 100],
            },
            pair: Some(rec(Some(Side::Left), 1, 1, A, &"m".repeat(10_000))),
        }
        .trimmed();
        assert_eq!(sync.screens.monitors.len(), MAX_MONITORS);
        assert_eq!(sync.name.chars().count(), MAX_NAME);
        let open = crate::proto::Open::Layout(sync);
        assert!(link_proto::frame::encode(&open, crate::proto::MAX_MSG).is_ok());
    }
}
