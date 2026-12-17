//! AltGr between two computers.
//!
//! On a Windows keyboard layout with AltGr (Danish, German, ...) the AltGr key is
//! right Alt, and Windows makes up a left Ctrl just before it (and lets it go just
//! before right Alt goes up): to Windows, AltGr is Ctrl+Alt. The low-level hook
//! sees that made-up Ctrl with a "made up" bit in its scan code (0x21D);
//! [`crate::keys::from_windows`] reports it as [`Key::ALTGR_CTRL`].
//!
//! - The controlling computer keeps the made-up Ctrl to itself: its hotkey and
//!   Ctrl+Alt+Delete checks see it (so AltGr+Esc is not Ctrl+Alt+Esc), but only the
//!   right Alt goes on the link. A Mac on the other end then gets right Option,
//!   which is what types @ there; the wire format is unchanged.
//! - The controlled Windows computer makes its own: when it injects right Alt and
//!   its own active layout has AltGr, it adds a left Ctrl (unless one is down
//!   already, for instance because Windows made one up itself) and lets it go with
//!   right Alt. Every way a key is let go (the key itself, the held-keys snapshot,
//!   release-on-silence, the end of the session) goes through right Alt's release,
//!   so the Ctrl never stays down.
//!
//! Characters come out as the controlled computer's own layout types them; nothing
//! is converted between layouts. Nothing here logs keys.

use crate::keys::Key;

/// What the injector asks of the system.
pub trait KeyboardState {
    /// The active keyboard layout on this computer has AltGr.
    fn layout_has_altgr(&mut self) -> bool;
    /// Left Ctrl is down right now (as the system sees it).
    fn left_ctrl_down(&mut self) -> bool;
    /// Injects one key.
    fn inject(&mut self, key: Key, down: bool);
}

/// Turns keys from the link into the keys to inject, adding AltGr's Ctrl where
/// this computer's layout needs it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AltGrInjector {
    /// We pressed left Ctrl for AltGr and still owe its release.
    added_ctrl: bool,
}

impl AltGrInjector {
    /// Whether a made-up left Ctrl is down right now.
    pub fn holds_ctrl(&self) -> bool {
        self.added_ctrl
    }

    /// One key from the link.
    pub fn key(&mut self, sys: &mut dyn KeyboardState, key: Key, down: bool) {
        if key.is_local_only() {
            return;
        }
        match (key, down) {
            (Key::RIGHT_ALT, true) => {
                sys.inject(Key::RIGHT_ALT, true);
                // Held keys repeat: one Ctrl is enough. Checked after right Alt is
                // in, so a Ctrl Windows made up itself is never doubled.
                if !self.added_ctrl && sys.layout_has_altgr() && !sys.left_ctrl_down() {
                    sys.inject(Key::LEFT_CTRL, true);
                    self.added_ctrl = true;
                }
            }
            (Key::RIGHT_ALT, false) => {
                // Windows' own order: the Ctrl goes up first.
                if std::mem::take(&mut self.added_ctrl) {
                    sys.inject(Key::LEFT_CTRL, false);
                }
                sys.inject(Key::RIGHT_ALT, false);
            }
            (Key::LEFT_CTRL, _) => {
                // A real left Ctrl from the other keyboard takes it over: its own
                // release lets it go, and we don't let go of it under it.
                self.added_ctrl = false;
                sys.inject(key, down);
            }
            _ => sys.inject(key, down),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::{Held, Hotkey, is_secure_attention};
    use crate::keys::{from_windows, to_windows};

    /// A pretend Windows: the keys it holds, its layout, and optionally the habit
    /// of making up the left Ctrl itself when right Alt is injected.
    #[derive(Default)]
    struct FakeWindows {
        altgr_layout: bool,
        makes_up_ctrl: bool,
        down: Vec<Key>,
        log: Vec<(Key, bool)>,
        /// The keys held when each other key went down (what it typed with).
        typed_with: Vec<(Key, Vec<Key>)>,
    }

    impl FakeWindows {
        fn set(&mut self, k: Key, down: bool) {
            if down {
                if !self.down.contains(&k) {
                    self.down.push(k);
                }
            } else {
                self.down.retain(|x| *x != k);
            }
        }
        fn ctrl_count(&self, down: bool) -> usize {
            self.log
                .iter()
                .filter(|(k, d)| *k == Key::LEFT_CTRL && *d == down)
                .count()
        }
    }

    impl KeyboardState for FakeWindows {
        fn layout_has_altgr(&mut self) -> bool {
            self.altgr_layout
        }
        fn left_ctrl_down(&mut self) -> bool {
            self.down.contains(&Key::LEFT_CTRL)
        }
        fn inject(&mut self, key: Key, down: bool) {
            // What SendInput gets must be a key Windows has a scan code for, with
            // the extended flag where it belongs.
            let scan = to_windows(key).expect("only real keys are injected");
            if key == Key::RIGHT_ALT {
                assert_eq!(scan, 0xE038, "right Alt keeps its extended flag");
            }
            if key == Key::RIGHT_ALT && self.makes_up_ctrl && self.altgr_layout {
                if down {
                    self.set(Key::LEFT_CTRL, true);
                } else {
                    self.set(Key::LEFT_CTRL, false);
                }
            }
            if down && key.modifier().is_none() {
                let mut held = self.down.clone();
                held.sort();
                self.typed_with.push((key, held));
            }
            self.log.push((key, down));
            self.set(key, down);
        }
    }

    const TWO: Key = Key(0x1F);
    const SEVEN: Key = Key(0x24);
    const E: Key = Key(0x08);

    /// The hook's view of AltGr+`key` on a Danish keyboard, as (scan, extended, down).
    fn hook_altgr(key: Key) -> Vec<(u16, bool, bool)> {
        let s = to_windows(key).unwrap();
        vec![
            (0x21D, false, true),
            (0x38, true, true),
            (s & 0xFF, s & 0xE000 != 0, true),
            (s & 0xFF, s & 0xE000 != 0, false),
            (0x21D, false, false),
            (0x38, true, false),
        ]
    }

    /// Capture → wire → inject, as the service does it: the controlling side tracks
    /// what is held and sends everything but local-only keys; the controlled side
    /// injects through the AltGr injector.
    fn through(events: &[(u16, bool, bool)], remote: &mut FakeWindows) -> (Vec<(Key, bool)>, Held) {
        let mut local = Held::default();
        let mut wire = Vec::new();
        let mut inj = AltGrInjector::default();
        let hotkey = Hotkey::default();
        for &(scan, ext, down) in events {
            let key = from_windows(scan, ext).expect("a key the hook knows");
            assert!(
                !(down && hotkey.matches(key, &local)),
                "AltGr typing is never the hotkey"
            );
            assert!(!(down && is_secure_attention(key, &local)));
            if down {
                local.press(key);
            } else {
                local.release(key);
            }
            if key.is_local_only() {
                continue;
            }
            wire.push((key, down));
            inj.key(remote, key, down);
        }
        assert!(!inj.holds_ctrl());
        (wire, local)
    }

    #[test]
    fn altgr_characters_type_with_ctrl_and_alt_held_and_nothing_sticks() {
        for makes_up_ctrl in [false, true] {
            for key in [TWO, SEVEN, E] {
                let mut remote = FakeWindows {
                    altgr_layout: true,
                    makes_up_ctrl,
                    ..Default::default()
                };
                let (wire, local) = through(&hook_altgr(key), &mut remote);
                // Only right Alt and the key travel; the made-up Ctrl stays home.
                assert_eq!(
                    wire,
                    vec![
                        (Key::RIGHT_ALT, true),
                        (key, true),
                        (key, false),
                        (Key::RIGHT_ALT, false)
                    ]
                );
                // On the remote, the key went down with Ctrl and right Alt held:
                // AltGr, which the remote's own Danish layout turns into @, { or €.
                let mut want = vec![Key::LEFT_CTRL, Key::RIGHT_ALT];
                want.sort();
                assert_eq!(remote.typed_with, vec![(key, want)]);
                // One Ctrl, never doubled; everything let go afterwards.
                let expected_ctrl = usize::from(!makes_up_ctrl);
                assert_eq!(remote.ctrl_count(true), expected_ctrl);
                assert_eq!(remote.ctrl_count(false), expected_ctrl);
                assert!(remote.down.is_empty(), "stuck: {:?}", remote.down);
                assert!(local.is_empty());
            }
        }
    }

    #[test]
    fn a_held_altgr_repeats_without_adding_more_ctrl() {
        let mut remote = FakeWindows {
            altgr_layout: true,
            ..Default::default()
        };
        let mut inj = AltGrInjector::default();
        for _ in 0..5 {
            inj.key(&mut remote, Key::RIGHT_ALT, true);
        }
        inj.key(&mut remote, TWO, true);
        inj.key(&mut remote, TWO, false);
        inj.key(&mut remote, Key::RIGHT_ALT, false);
        assert_eq!(remote.ctrl_count(true), 1);
        assert!(remote.down.is_empty());
    }

    #[test]
    fn without_altgr_on_the_remote_right_alt_is_a_plain_alt() {
        // A remote with a US layout: right Alt is Alt there, no Ctrl added.
        let mut remote = FakeWindows::default();
        let (_, _) = through(&hook_altgr(TWO), &mut remote);
        assert_eq!(remote.ctrl_count(true), 0);
        assert_eq!(remote.typed_with, vec![(TWO, vec![Key::RIGHT_ALT])]);
        assert!(remote.down.is_empty());
    }

    #[test]
    fn plain_alt_shortcuts_are_unchanged() {
        let mut remote = FakeWindows {
            altgr_layout: true,
            ..Default::default()
        };
        let mut inj = AltGrInjector::default();
        // Alt+Tab, Alt+F4 and an Alt menu with the left Alt.
        for k in [Key::TAB, Key(0x3D), Key(0x09)] {
            inj.key(&mut remote, Key::LEFT_ALT, true);
            inj.key(&mut remote, k, true);
            inj.key(&mut remote, k, false);
            inj.key(&mut remote, Key::LEFT_ALT, false);
        }
        assert_eq!(remote.ctrl_count(true), 0, "left Alt never gets a Ctrl");
        assert!(
            remote
                .typed_with
                .iter()
                .all(|(_, h)| h == &vec![Key::LEFT_ALT])
        );
        // A real Ctrl+Alt shortcut with right Alt keeps the user's own Ctrl.
        inj.key(&mut remote, Key::LEFT_CTRL, true);
        inj.key(&mut remote, Key::RIGHT_ALT, true);
        inj.key(&mut remote, Key::C, true);
        inj.key(&mut remote, Key::C, false);
        inj.key(&mut remote, Key::RIGHT_ALT, false);
        assert!(
            remote.down.contains(&Key::LEFT_CTRL),
            "the user's Ctrl stays"
        );
        inj.key(&mut remote, Key::LEFT_CTRL, false);
        assert!(remote.down.is_empty());
    }

    #[test]
    fn letting_go_of_right_alt_any_way_lets_go_of_the_added_ctrl() {
        // The held-keys snapshot, release-on-silence and the end of a session all
        // release keys one by one through the sink: right Alt's release is enough.
        let mut remote = FakeWindows {
            altgr_layout: true,
            ..Default::default()
        };
        let mut inj = AltGrInjector::default();
        inj.key(&mut remote, Key::RIGHT_ALT, true);
        assert!(inj.holds_ctrl());
        inj.key(&mut remote, Key::RIGHT_ALT, false);
        assert!(!inj.holds_ctrl());
        assert!(remote.down.is_empty());
        // A real left Ctrl let go in the middle takes the added one with it, and
        // right Alt's release then adds no second release.
        inj.key(&mut remote, Key::RIGHT_ALT, true);
        inj.key(&mut remote, Key::LEFT_CTRL, true);
        inj.key(&mut remote, Key::LEFT_CTRL, false);
        inj.key(&mut remote, Key::RIGHT_ALT, false);
        assert_eq!(remote.ctrl_count(false), 2);
        assert!(remote.down.is_empty());
    }

    /// A pretend Danish Windows layout: what a key types with the modifiers held
    /// when it went down (Windows reads any Ctrl plus any Alt as AltGr).
    fn danish(key: Key, held: &[Key]) -> Option<char> {
        let shift = held.contains(&Key::LEFT_SHIFT) || held.contains(&Key::RIGHT_SHIFT);
        let ctrl = held.contains(&Key::LEFT_CTRL) || held.contains(&Key::RIGHT_CTRL);
        let alt = held.contains(&Key::LEFT_ALT) || held.contains(&Key::RIGHT_ALT);
        let altgr = ctrl && alt;
        let scan = to_windows(key)? & 0xFF;
        Some(match (scan, shift, altgr) {
            (0x34, false, false) => '.',
            (0x34, true, false) => ':',
            (0x56, false, false) => '<',
            (0x56, true, false) => '>',
            (0x56, false, true) => '\\',
            (0x03, false, true) => '@',
            (0x05, false, true) => '$',
            (0x06, false, true) => '€',
            (0x08, false, true) => '{',
            (0x0B, false, true) => '}',
            (0x0D, false, true) => '|',
            (0x12, false, true) => '€',
            (0x03, false, false) => '2',
            _ => return None,
        })
    }

    /// The hook's view of a key pressed with modifiers (as scan, extended), held
    /// in order and let go in reverse, as on a real keyboard.
    fn hook_combo(mods: &[(u16, bool)], scan: u16) -> Vec<(u16, bool, bool)> {
        let mut v: Vec<(u16, bool, bool)> = mods.iter().map(|&(s, e)| (s, e, true)).collect();
        v.push((scan, false, true));
        v.push((scan, false, false));
        v.extend(mods.iter().rev().map(|&(s, e)| (s, e, false)));
        v
    }

    /// Modifiers held, as the hook reports them: (scan, extended).
    type Mods = &'static [(u16, bool)];

    #[test]
    fn danish_characters_come_out_as_the_remote_types_them() {
        // Windows' AltGr: its made-up left Ctrl, then right Alt (extended).
        let altgr: Mods = &[(0x21D, false), (0x38, true)];
        let lshift: Mods = &[(0x2A, false)];
        // Right Shift, as Windows sometimes reports it: with the extended flag.
        let rshift_ext: Mods = &[(0x36, true)];
        let rshift: Mods = &[(0x36, false)];
        let cases: &[(Mods, u16, char)] = &[
            (lshift, 0x34, ':'),
            (rshift, 0x34, ':'),
            (rshift_ext, 0x34, ':'),
            (altgr, 0x56, '\\'),
            (altgr, 0x03, '@'),
            (altgr, 0x08, '{'),
            (altgr, 0x0B, '}'),
            (altgr, 0x05, '$'),
            (altgr, 0x12, '€'),
            (altgr, 0x06, '€'),
            (altgr, 0x0D, '|'),
            (&[], 0x56, '<'),
            (lshift, 0x56, '>'),
            (rshift_ext, 0x56, '>'),
        ];
        for makes_up_ctrl in [false, true] {
            for (mods, scan, want) in cases {
                let mut remote = FakeWindows {
                    altgr_layout: true,
                    makes_up_ctrl,
                    ..Default::default()
                };
                let (_, local) = through(&hook_combo(mods, *scan), &mut remote);
                let typed: Vec<char> = remote
                    .typed_with
                    .iter()
                    .filter_map(|(k, held)| danish(*k, held))
                    .collect();
                assert_eq!(typed, vec![*want], "scan {scan:#x} with {mods:?}");
                assert!(remote.down.is_empty(), "stuck: {:?}", remote.down);
                assert!(local.is_empty());
            }
        }
    }

    #[test]
    fn local_only_keys_are_never_injected() {
        let mut remote = FakeWindows::default();
        let mut inj = AltGrInjector::default();
        inj.key(&mut remote, Key::ALTGR_CTRL, true);
        inj.key(&mut remote, Key::ALTGR_CTRL, false);
        assert!(remote.log.is_empty());
    }
}
