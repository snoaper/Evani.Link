//! Screens and edges: where the other computer is (left, right, above, below), when
//! the pointer has been pushed through the shared edge, and where it comes in on the
//! other side.
//!
//! Coordinates are each system's own desktop coordinates: physical pixels on
//! Windows (the capture and injection threads are per-monitor DPI aware) and points
//! on macOS. Each monitor carries its scale, so "how far past the edge" is measured
//! in the same logical units on every monitor. Crossing positions travel as a
//! fraction along the shared edge of the whole desktop (0 at the top or left, 1 at
//! the bottom or right), so two computers with different sizes, scales and monitor
//! counts still line up: the pointer leaves one third of the way down and comes in
//! one third of the way down.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Where the other computer sits, seen from this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    #[default]
    Right,
    Above,
    Below,
}

impl Side {
    /// The side this computer is on, seen from the other one.
    pub fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Above => Side::Below,
            Side::Below => Side::Above,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Above => "above",
            Side::Below => "below",
        }
    }

    pub fn parse(s: &str) -> Option<Side> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "left" => Side::Left,
            "right" => Side::Right,
            "above" | "top" | "up" => Side::Above,
            "below" | "bottom" | "down" => Side::Below,
            _ => return None,
        })
    }

    fn horizontal(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }

    /// Parking must never move the Mac cursor along the edge. On a
    /// horizontal handoff this preserves the physical row, even if the
    /// next HID report includes part of the cursor warp.
    pub(crate) fn aligned_pin(self, from: (i32, i32), monitor: Rect) -> (i32, i32) {
        let centre = monitor.center();
        let point = monitor.clamp(from.0, from.1);
        if self.horizontal() {
            (centre.0, point.1)
        } else {
            (point.0, centre.1)
        }
    }

    pub(crate) fn is_pin_move(self, from: (i32, i32), pin: (i32, i32), delta: (i32, i32)) -> bool {
        let (expected, observed) = if self.horizontal() {
            (pin.0.saturating_sub(from.0), delta.0)
        } else {
            (pin.1.saturating_sub(from.1), delta.1)
        };
        // The last physical sample is often coalesced with the warp.
        // Only a move nearly the full distance in the correct direction
        // can be that warp. Real advances and small reversals still pass.
        let distance = expected.unsigned_abs();
        distance >= 128 && observed.abs_diff(expected) <= (distance / 12).clamp(12, 120)
    }
}

/// A rectangle; `right` and `bottom` are exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

/// One monitor: its place on the desktop and its scale (1.0 = 96 dpi on Windows;
/// always 1.0 on macOS, whose coordinates are already points).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Monitor {
    pub rect: Rect,
    pub scale: f32,
}

/// Every monitor of one computer.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Screens {
    pub monitors: Vec<Monitor>,
}

impl Screens {
    pub fn single(w: i32, h: i32) -> Screens {
        Screens {
            monitors: vec![Monitor {
                rect: Rect::new(0, 0, w, h),
                scale: 1.0,
            }],
        }
    }

    /// The box around every monitor.
    pub fn bounds(&self) -> Rect {
        let Some(first) = self.monitors.first() else {
            return Rect::new(0, 0, 1, 1);
        };
        let (mut l, mut t, mut r, mut b) = (
            first.rect.x,
            first.rect.y,
            first.rect.right(),
            first.rect.bottom(),
        );
        for m in &self.monitors[1..] {
            l = l.min(m.rect.x);
            t = t.min(m.rect.y);
            r = r.max(m.rect.right());
            b = b.max(m.rect.bottom());
        }
        Rect::new(l, t, (r - l).max(1), (b - t).max(1))
    }

    fn monitor_at(&self, x: i32, y: i32) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.rect.contains(x, y))
    }

    /// The monitor nearest a point (the one under it when there is one).
    pub fn nearest(&self, x: i32, y: i32) -> Option<&Monitor> {
        self.monitor_at(x, y).or_else(|| {
            self.monitors.iter().min_by_key(|m| {
                let dx = (m.rect.x - x).max(0).max(x - (m.rect.right() - 1));
                let dy = (m.rect.y - y).max(0).max(y - (m.rect.bottom() - 1));
                i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy)
            })
        })
    }

    /// The middle of the first (main) monitor.
    pub fn center(&self) -> (i32, i32) {
        match self.monitors.first() {
            Some(m) => (m.rect.x + m.rect.w / 2, m.rect.y + m.rect.h / 2),
            None => (0, 0),
        }
    }

    /// Clamps a point onto the nearest monitor.
    pub fn clamp(&self, x: i32, y: i32) -> (i32, i32) {
        match self.nearest(x, y) {
            Some(m) => (
                x.clamp(m.rect.x, m.rect.right() - 1),
                y.clamp(m.rect.y, m.rect.bottom() - 1),
            ),
            None => (x, y),
        }
    }

    /// Whether a point is on the outer edge of the desktop towards `side`: on a
    /// monitor's last row or column on that side, with no other monitor beyond it.
    /// A point already past every monitor (a capture that reports the position
    /// before the system clamps it) counts too.
    pub fn at_edge(&self, x: i32, y: i32, side: Side) -> Option<&Monitor> {
        let m = self.nearest(x, y)?;
        let r = m.rect;
        let (on_edge, beyond) = match side {
            Side::Left => (x <= r.x, (r.x - 1, y.clamp(r.y, r.bottom() - 1))),
            Side::Right => (
                x >= r.right() - 1,
                (r.right(), y.clamp(r.y, r.bottom() - 1)),
            ),
            Side::Above => (y <= r.y, (x.clamp(r.x, r.right() - 1), r.y - 1)),
            Side::Below => (
                y >= r.bottom() - 1,
                (x.clamp(r.x, r.right() - 1), r.bottom()),
            ),
        };
        (on_edge && self.monitor_at(beyond.0, beyond.1).is_none()).then_some(m)
    }

    /// How far a point is along the desktop's edge towards `side`: 0.0 to 1.0.
    pub fn fraction(&self, x: i32, y: i32, side: Side) -> f32 {
        let b = self.bounds();
        let f = if side.horizontal() {
            (y - b.y) as f32 / (b.h - 1).max(1) as f32
        } else {
            (x - b.x) as f32 / (b.w - 1).max(1) as f32
        };
        f.clamp(0.0, 1.0)
    }

    /// Where the pointer comes in on this desktop when it arrives through its edge
    /// on `side` at `fraction`: on the outer edge's monitor at that height (or
    /// width), `inset` logical pixels inside, so it does not count as pushing back at
    /// once.
    pub fn entry_point(&self, side: Side, fraction: f32, inset: f32) -> (i32, i32) {
        let b = self.bounds();
        let f = fraction.clamp(0.0, 1.0);
        let along = if side.horizontal() {
            b.y + (f * (b.h - 1) as f32).round() as i32
        } else {
            b.x + (f * (b.w - 1) as f32).round() as i32
        };
        // The outermost monitor on that side that spans this height (or width);
        // else the one nearest to it.
        let spans = |m: &&Monitor| {
            if side.horizontal() {
                along >= m.rect.y && along < m.rect.bottom()
            } else {
                along >= m.rect.x && along < m.rect.right()
            }
        };
        let outer_key = |m: &Monitor| match side {
            Side::Left => -m.rect.x,
            Side::Right => m.rect.right(),
            Side::Above => -m.rect.y,
            Side::Below => m.rect.bottom(),
        };
        let m = self
            .monitors
            .iter()
            .filter(spans)
            .max_by_key(|m| outer_key(m))
            .or_else(|| {
                self.monitors.iter().min_by_key(|m| {
                    if side.horizontal() {
                        (m.rect.y - along).max(along - m.rect.bottom() + 1).max(0)
                    } else {
                        (m.rect.x - along).max(along - m.rect.right() + 1).max(0)
                    }
                })
            });
        let Some(m) = m else { return (0, 0) };
        let r = m.rect;
        let ins = (inset * m.scale).round() as i32;
        let along_x = along.clamp(r.x, r.right() - 1);
        let along_y = along.clamp(r.y, r.bottom() - 1);
        match side {
            Side::Left => ((r.x + ins).min(r.right() - 1), along_y),
            Side::Right => ((r.right() - 1 - ins).max(r.x), along_y),
            Side::Above => (along_x, (r.y + ins).min(r.bottom() - 1)),
            Side::Below => (along_x, (r.bottom() - 1 - ins).max(r.y)),
        }
    }

    /// The main monitor: the one at (0, 0) on Windows (where the desktop's
    /// origin is), else the first. Its index in [`Screens::monitors`].
    pub fn main_index(&self) -> usize {
        self.monitors
            .iter()
            .position(|m| m.rect.contains(0, 0))
            .unwrap_or(0)
    }
}

impl Rect {
    /// The middle.
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    /// Clamps a point into this rectangle.
    pub fn clamp(&self, x: i32, y: i32) -> (i32, i32) {
        (
            x.clamp(self.x, self.right().max(self.x + 1) - 1),
            y.clamp(self.y, self.bottom().max(self.y + 1) - 1),
        )
    }
}

/// Where a full-screen view of another computer goes on this one (0.5.3): the
/// monitor `monitor` (an index into [`Screens::monitors`]) when asked for, else
/// the monitor under the pointer (the one the owner is looking at), else the
/// main one. Returns its index, the monitor, and where this computer's pointer
/// waits meanwhile (it comes back there): where it is when that is on the
/// monitor, else the monitor's middle.
pub fn view_place(
    screens: &Screens,
    monitor: Option<usize>,
    pointer: Option<(i32, i32)>,
) -> Result<(usize, Monitor, (i32, i32)), String> {
    let fallback = Monitor {
        rect: Rect::new(0, 0, 1920, 1080),
        scale: 1.0,
    };
    let index = match monitor {
        Some(i) => {
            if i >= screens.monitors.len() {
                return Err(format!(
                    "This PC has {} monitor{}; there is no monitor {}.",
                    screens.monitors.len(),
                    if screens.monitors.len() == 1 { "" } else { "s" },
                    i + 1
                ));
            }
            i
        }
        None => match pointer {
            Some((x, y)) => {
                let (cx, cy) = screens.clamp(x, y);
                screens
                    .monitors
                    .iter()
                    .position(|m| m.rect.contains(cx, cy))
                    .unwrap_or_else(|| screens.main_index())
            }
            None => screens.main_index(),
        },
    };
    let m = screens.monitors.get(index).copied().unwrap_or(fallback);
    let pin = match pointer {
        Some((x, y)) if m.rect.contains(x, y) => (x, y),
        Some((x, y)) if monitor.is_none() => m.rect.clamp(x, y),
        _ => m.rect.center(),
    };
    Ok((index, m, pin))
}

/// How eager edge crossing is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeRules {
    /// Logical pixels the pointer must be pushed past the edge (a small resistance,
    /// so brushing the edge does not switch computers).
    pub push: f32,
    /// After coming back, the edge ignores pushes for this long.
    pub cooldown: Duration,
    /// Logical pixels at each end of the edge that never cross (the corners stay
    /// usable for the system's own hot corners and Start button).
    pub corner: f32,
    /// How far a move event counts when the system only reports the clamped
    /// position (no overshoot): pressing against the edge for a few events crosses.
    pub step: f32,
    /// Where the pointer comes in, logical pixels inside the other edge.
    pub inset: f32,
}

impl Default for EdgeRules {
    fn default() -> Self {
        EdgeRules {
            // Approximately one centimetre at 96 logical pixels/inch.
            push: 38.0,
            cooldown: Duration::from_millis(150),
            corner: 6.0,
            step: 4.0,
            // Clear thin resize borders on both sides of the handoff.
            inset: 16.0,
        }
    }
}

/// The first few reports can straddle the warp of the sending mouse to
/// its hidden centre. Keep the receiver's position in screen units during
/// that transition, then go back to normal motion for the rest of the trip.
pub(crate) struct Arrival {
    until: Instant,
    at: (i32, i32),
    side: Side,
    monitor: Rect,
}

impl Arrival {
    pub fn new(now: Instant, at: (i32, i32), side: Side, screens: &Screens) -> Option<Self> {
        let monitor = screens.nearest(at.0, at.1)?.rect;
        Some(Self {
            until: now + Duration::from_millis(65),
            at,
            side,
            monitor,
        })
    }

    pub fn motion(
        &self,
        now: Instant,
        current: (i32, i32),
        delta: (i32, i32),
    ) -> Option<(i32, i32)> {
        if now >= self.until
            || current
                .0
                .abs_diff(self.at.0)
                .max(current.1.abs_diff(self.at.1))
                > 128
        {
            return None;
        }
        let (normal, along, span, extent) = if self.side.horizontal() {
            (delta.0, delta.1, self.monitor.h, self.monitor.w)
        } else {
            (delta.1, delta.0, self.monitor.w, self.monitor.h)
        };
        // A centre warp fed back as mouse input points OUT of the screen
        // by nearly half a display. Consume its sequence but never replay it.
        let backwards = if matches!(self.side, Side::Left | Side::Above) {
            normal < 0
        } else {
            normal > 0
        };
        if backwards && normal.unsigned_abs() > (extent.max(1) as u32 / 4).max(128) {
            return Some((0, 0));
        }
        // A single large sideways discontinuity immediately after entry can
        // send the pointer to a corner. Preserve the inward component. Ordinary
        // diagonal motion and all movement outside this small entry area pass.
        if along.unsigned_abs() > (span.max(1) as u32 / 6).max(96)
            && along.unsigned_abs() > normal.unsigned_abs().saturating_mul(2)
        {
            return Some(if self.side.horizontal() {
                (normal, 0)
            } else {
                (0, normal)
            });
        }
        Some(delta)
    }
}

/// Watches one edge for a push-through.
#[derive(Debug, Clone)]
pub struct Edge {
    pub side: Side,
    pub rules: EdgeRules,
    pushed: f32,
    contact: Option<(Instant, Rect, i32)>,
    // Height (or column) at the start of the current outward push. A hand
    // rarely travels perfectly straight while pushing past the boundary.
    anchor: i32,
    quiet_until: Option<Instant>,
}

impl Edge {
    pub fn new(side: Side, rules: EdgeRules) -> Edge {
        Edge {
            side,
            rules,
            pushed: 0.0,
            contact: None,
            anchor: 0,
            quiet_until: None,
        }
    }

    /// Starts the cooldown (the pointer just came back through this edge).
    pub fn cool_down(&mut self, now: Instant) {
        self.reset();
        self.quiet_until = Some(now + self.rules.cooldown);
    }

    pub fn reset(&mut self) {
        self.contact = None;
        self.pushed = 0.0;
    }

    /// One pointer move. `pos` is where the system says the pointer is (or would
    /// be); `delta` is the move itself, in this desktop's units, when known.
    /// Returns the crossing fraction once the push-through is complete.
    pub fn on_move(
        &mut self,
        now: Instant,
        screens: &Screens,
        pos: (i32, i32),
        delta: Option<(i32, i32)>,
    ) -> Option<f32> {
        if self.quiet_until.is_some_and(|t| now < t) {
            self.reset();
            return None;
        }
        self.quiet_until = None;
        let Some(m) = screens.at_edge(pos.0, pos.1, self.side) else {
            self.reset();
            return None;
        };
        let r = m.rect;
        let scale = m.scale.max(0.1);
        // Corners never cross.
        let corner = (self.rules.corner * scale).round() as i32;
        let (lo, hi, at) = if self.side.horizontal() {
            (r.y, r.bottom() - 1, pos.1)
        } else {
            (r.x, r.right() - 1, pos.0)
        };
        if at < lo + corner || at > hi - corner {
            self.reset();
            return None;
        }
        // A hit is not a push. In particular a whole coalesced move from
        // inside the display, however large, cannot hand the mouse back.
        // Require fresh contact on the same display after a pause.
        let previous = self.contact.replace((now, r, at));
        let Some((_, _, last_at)) = previous.filter(|(t, rect, _)| {
            r == *rect && now.saturating_duration_since(*t) <= Duration::from_millis(280)
        }) else {
            self.anchor = at;
            self.pushed = 0.0;
            return None;
        };
        let outward = match delta {
            Some((dx, dy)) => {
                (match self.side {
                    Side::Left => -(dx as f32),
                    Side::Right => dx as f32,
                    Side::Above => -(dy as f32),
                    Side::Below => dy as f32,
                }) / scale
            }
            // A clamped hook may only report repeated identical positions.
            // Tangential motion never counts as pressure.
            None if at == last_at => self.rules.step,
            None => 0.0,
        };
        if outward <= 0.0 {
            self.pushed = 0.0;
            self.anchor = at;
            if outward < 0.0 {
                self.contact = None;
            }
            return None;
        }
        // A deliberate diagonal or slide can choose a different row. Only
        // absorb drift within the landing inset, in this display's units.
        if at.abs_diff(self.anchor) as f32 > self.rules.inset * scale {
            self.anchor = at;
        }
        // Even a very fast impact needs two further outward reports.
        self.pushed += outward.min(self.rules.push / 2.0);
        if self.pushed >= self.rules.push {
            self.reset();
            let (x, y) = if self.side.horizontal() {
                (pos.0, self.anchor)
            } else {
                (self.anchor, pos.1)
            };
            Some(screens.fraction(x, y, self.side))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three monitors: the main one at (0, 0), one to its left (negative x, as
    /// Windows places it), one to its right and lower.
    fn three_monitors() -> Screens {
        let m = |x, y, w, h| Monitor {
            rect: Rect::new(x, y, w, h),
            scale: 1.0,
        };
        Screens {
            monitors: vec![
                m(-1920, 0, 1920, 1080),
                m(0, 0, 2560, 1440),
                m(2560, 200, 1920, 1080),
            ],
        }
    }

    #[test]
    fn the_view_goes_on_the_monitor_under_the_pointer() {
        let s = three_monitors();
        assert_eq!(s.main_index(), 1, "the one at (0, 0)");
        // Pointer on the left monitor: that one, and the pointer waits where it is.
        let (i, m, pin) = view_place(&s, None, Some((-500, 300))).unwrap();
        assert_eq!((i, m.rect), (0, Rect::new(-1920, 0, 1920, 1080)));
        assert_eq!(pin, (-500, 300));
        // On the right one.
        let (i, _, pin) = view_place(&s, None, Some((3000, 900))).unwrap();
        assert_eq!((i, pin), (2, (3000, 900)));
        // On the main one.
        assert_eq!(view_place(&s, None, Some((100, 100))).unwrap().0, 1);
        // Past the desktop (a raw hook position): the nearest monitor.
        let (i, _, pin) = view_place(&s, None, Some((9000, 900))).unwrap();
        assert_eq!((i, pin), (2, (4479, 900)));
        // No pointer seen yet: the main monitor, the pointer in its middle.
        let (i, _, pin) = view_place(&s, None, None).unwrap();
        assert_eq!((i, pin), (1, (1280, 720)));
        // Asked for one (the API): that one; the pointer moves into it.
        let (i, _, pin) = view_place(&s, Some(2), Some((100, 100))).unwrap();
        assert_eq!((i, pin), (2, (3520, 740)));
        assert!(view_place(&s, Some(3), None).is_err());
        // A laptop: its one screen, whatever.
        let one = Screens::single(1920, 1200);
        assert_eq!(view_place(&one, None, Some((5, 5))).unwrap().0, 0);
        assert_eq!(view_place(&one, None, None).unwrap().2, (960, 600));
    }

    fn two_monitors() -> Screens {
        // A 1920x1080 laptop at 150 % and a 2560x1440 monitor to its right.
        Screens {
            monitors: vec![
                Monitor {
                    rect: Rect::new(0, 0, 1920, 1080),
                    scale: 1.5,
                },
                Monitor {
                    rect: Rect::new(1920, 0, 2560, 1440),
                    scale: 1.0,
                },
            ],
        }
    }

    #[test]
    fn the_inner_edge_between_monitors_is_not_an_outer_edge() {
        let s = two_monitors();
        assert!(s.at_edge(1919, 500, Side::Right).is_none());
        assert!(s.at_edge(4479, 500, Side::Right).is_some());
        assert!(s.at_edge(0, 500, Side::Left).is_some());
        assert!(s.at_edge(1920, 500, Side::Left).is_none());
        // Below the laptop (shorter) there is nothing: its bottom is an outer edge.
        assert!(s.at_edge(100, 1079, Side::Below).is_some());
        assert_eq!(s.bounds(), Rect::new(0, 0, 4480, 1440));
    }

    #[test]
    fn a_push_through_crosses_and_brushing_does_not() {
        let s = Screens::single(1920, 1080);
        let mut e = Edge::new(Side::Right, EdgeRules::default());
        let t = Instant::now();
        // Moving along the edge (no push) never crosses.
        for _ in 0..20 {
            assert_eq!(e.on_move(t, &s, (1919, 500), Some((0, 3))), None);
        }
        // Fast impact, brief pressure, a pause and a reversal all stay home.
        let push = |edge: &mut Edge, time, dx| edge.on_move(time, &s, (1919, 540), Some((dx, 0)));
        e.reset();
        assert_eq!(push(&mut e, t, 500), None);
        assert_eq!(push(&mut e, t, 500), None);
        let t = t + Duration::from_millis(350);
        assert_eq!(push(&mut e, t, 500), None);
        assert_eq!(push(&mut e, t, 19), None);
        assert_eq!(push(&mut e, t, -1), None);
        assert_eq!(push(&mut e, t, 80), None);
        assert_eq!(push(&mut e, t, 19), None);
        assert_eq!(push(&mut e, t, 18), None);
        let f = push(&mut e, t, 1).unwrap();
        assert!((f - 0.5).abs() < 0.01);
    }

    #[test]
    fn clamped_motion_needs_continued_pressure_not_sliding() {
        let s = Screens::single(1920, 1080);
        let mut e = Edge::new(Side::Left, EdgeRules::default());
        let t = Instant::now();
        for y in 270..=300 {
            assert_eq!(e.on_move(t, &s, (0, y), None), None);
        }
        for _ in 0..9 {
            assert_eq!(e.on_move(t, &s, (0, 300), None), None);
        }
        assert!(e.on_move(t, &s, (0, 300), None).is_some());
        assert_eq!(e.on_move(t, &s, (-200, 300), None), None);
    }

    #[test]
    fn corners_and_the_cooldown_never_cross() {
        let s = Screens::single(1920, 1080);
        let mut e = Edge::new(Side::Right, EdgeRules::default());
        let t = Instant::now();
        for _ in 0..10 {
            assert_eq!(e.on_move(t, &s, (1919, 1), Some((30, 0))), None);
        }
        e.cool_down(t);
        for _ in 0..10 {
            assert_eq!(e.on_move(t, &s, (1919, 500), Some((30, 0))), None);
        }
        let later = t + Duration::from_millis(200);
        for _ in 0..2 {
            assert!(e.on_move(later, &s, (1919, 500), Some((30, 0))).is_none());
        }
        assert!(e.on_move(later, &s, (1919, 500), Some((30, 0))).is_some());
    }

    #[test]
    fn the_push_is_measured_in_logical_pixels() {
        let s = two_monitors();
        let mut e = Edge::new(Side::Left, EdgeRules::default());
        let t = Instant::now();
        // Contact + 45 physical pixels at 150% are only 30 logical.
        for _ in 0..4 {
            assert_eq!(e.on_move(t, &s, (0, 500), Some((-15, 0))), None);
        }
        assert!(e.on_move(t, &s, (0, 500), Some((-12, 0))).is_some());
    }

    #[test]
    fn crossing_maps_the_fraction_onto_the_other_desktop() {
        let laptop = Screens::single(1920, 1080);
        let desk = two_monitors();
        // Leaving the laptop's right edge half way down enters the desk's left edge
        // half way down its 1440-pixel height, on its left monitor.
        let f = laptop.fraction(1919, 540, Side::Right);
        let (x, y) = desk.entry_point(Side::Left, f, 2.0);
        assert_eq!((x, y), (3, 720));
        // Entering the desk from the right lands on the right monitor.
        let (x, _) = desk.entry_point(Side::Right, 0.25, 2.0);
        assert_eq!(x, 4477);
        // Below the laptop monitor's height, the desk's left edge is the big
        // monitor's own left edge (nothing is to its left there).
        let (x, y) = desk.entry_point(Side::Left, 0.95, 2.0);
        assert_eq!((x, y), (1922, 1367));
        // Above and below map along the width.
        let (x, y) = laptop.entry_point(Side::Above, 1.0, 0.0);
        assert_eq!((x, y), (1919, 0));
    }

    #[test]
    fn parking_a_mac_at_any_height_cannot_invert_that_height() {
        let screen = Rect::new(0, 0, 3440, 1440);
        for y in 0..1440 {
            for (side, x) in [(Side::Right, 3439), (Side::Left, 0)] {
                let from = (x, y);
                let pin = side.aligned_pin(from, screen);
                assert_eq!(pin, (1720, y));
                assert!(side.is_pin_move(from, pin, (1720 - x, 720 - y)));
                assert!(side.is_pin_move(from, pin, (1720 - x + 20, 0)));
                assert!(!side.is_pin_move(from, pin, (50, 4)));
                assert!(!side.is_pin_move(from, pin, (x - 1720, 0)));
            }
        }
        let monitor = Rect::new(-3440, -110, 3440, 1440);
        let pin = Side::Above.aligned_pin((-2097, -110), monitor);
        assert_eq!(pin, (-2097, 610));
        assert!(Side::Above.is_pin_move((-2097, -110), pin, (0, 720)));
    }

    #[test]
    fn mac_entry_does_not_jump_from_row_1030_to_the_top() {
        let screen = Screens::single(3440, 1440);
        let now = Instant::now();
        let at = (16, 1030);
        let first = Arrival::new(now, at, Side::Left, &screen).unwrap();
        assert_eq!(first.motion(now, at, (50, -1030)), Some((50, 0)));
        assert_eq!(first.motion(now, at, (-1719, -310)), Some((0, 0)));
        assert_eq!(first.motion(now, at, (30, -7)), Some((30, -7)));
        assert_eq!(first.motion(now, at, (350, -300)), Some((350, -300)));
        assert_eq!(first.motion(now, (180, 1030), (12, -520)), None);
        assert_eq!(
            first.motion(now + Duration::from_millis(80), at, (0, -1030)),
            None
        );
        let top = Arrival::new(now, (1200, 16), Side::Above, &screen).unwrap();
        assert_eq!(top.motion(now, (1200, 16), (-1200, 35)), Some((0, 35)));
        assert_eq!(top.motion(now, (1200, 16), (40, -719)), Some((0, 0)));
    }

    #[test]
    fn matching_dining_room_screens_keep_the_contact_row_under_pressure() {
        let screen = Screens::single(3440, 1440);
        let now = Instant::now();
        for side in [Side::Left, Side::Right, Side::Above, Side::Below] {
            let mut gate = Edge::new(side, EdgeRules::default());
            let sign = if matches!(side, Side::Left | Side::Above) {
                -1
            } else {
                1
            };
            let edge = |at| screen.entry_point(side, at, 0.);
            let max = if side.horizontal() { 1439 } else { 3439 };
            for value in 12..=max - 12 {
                let pt = edge(value as f32 / max as f32);
                let mut hit = None;
                for (offset, force) in [(0, 80), (2, 15), (3, 10), (6, 13)] {
                    let at = if side.horizontal() {
                        (pt.0, pt.1 + offset)
                    } else {
                        (pt.0 + offset, pt.1)
                    };
                    let d = if side.horizontal() {
                        (force * sign, 2)
                    } else {
                        (2, force * sign)
                    };
                    hit = gate.on_move(now, &screen, at, Some(d));
                }
                let landing = screen.entry_point(side.opposite(), hit.unwrap(), 16.);
                assert_eq!(
                    if side.horizontal() {
                        landing.1
                    } else {
                        landing.0
                    },
                    value
                );
            }
        }
    }

    #[test]
    fn sliding_selects_a_new_crossing_height() {
        let s = Screens::single(3440, 1440);
        let mut gate = Edge::new(Side::Right, EdgeRules::default());
        let now = Instant::now();
        for (y, dx, dy) in [(300, 90, 0), (302, 8, 2), (750, 0, 448), (751, 19, 1)] {
            assert!(gate.on_move(now, &s, (3439, y), Some((dx, dy))).is_none());
        }
        let f = gate.on_move(now, &s, (3439, 752), Some((19, 1))).unwrap();
        assert_eq!(s.entry_point(Side::Left, f, 16.), (16, 750));
    }

    #[test]
    fn sides_read_and_reverse() {
        for s in [Side::Left, Side::Right, Side::Above, Side::Below] {
            assert_eq!(Side::parse(s.name()), Some(s));
            assert_eq!(s.opposite().opposite(), s);
        }
        assert_eq!(Side::default(), Side::Right);
    }
}
