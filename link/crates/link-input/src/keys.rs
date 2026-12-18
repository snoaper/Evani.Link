//! Keys on the link: USB HID usage codes (page 7), the same on every computer.
//!
//! Windows captures and injects set-1 scan codes ([`to_windows`], [`from_windows`]);
//! macOS uses its virtual key codes ([`to_mac`], [`from_mac`]). The tables are our
//! own, written from the USB HID usage tables and the two systems' public key-code
//! lists.
//!
//! Between a Mac and a Windows PC, Ctrl and Command (the Windows key) are swapped by
//! default ([`remap_between`]), so Ctrl+C on the Windows keyboard copies on the Mac
//! and Command+C on the Mac keyboard copies on Windows.

use serde::{Deserialize, Serialize};

/// A key, as its USB HID usage code (keyboard page).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Key(pub u16);

impl Key {
    pub const A: Key = Key(0x04);
    pub const S: Key = Key(0x16);
    pub const FOUR: Key = Key(0x21);
    pub const PRINT_SCREEN: Key = Key(0x46);
    pub const C: Key = Key(0x06);
    pub const V: Key = Key(0x19);
    pub const X: Key = Key(0x1B);
    pub const ENTER: Key = Key(0x28);
    pub const ESCAPE: Key = Key(0x29);
    pub const BACKSPACE: Key = Key(0x2A);
    pub const TAB: Key = Key(0x2B);
    pub const SPACE: Key = Key(0x2C);
    pub const DELETE: Key = Key(0x4C);
    pub const KP_DECIMAL: Key = Key(0x63);
    pub const LEFT_CTRL: Key = Key(0xE0);
    pub const LEFT_SHIFT: Key = Key(0xE1);
    pub const LEFT_ALT: Key = Key(0xE2);
    pub const LEFT_META: Key = Key(0xE3);
    pub const RIGHT_CTRL: Key = Key(0xE4);
    pub const RIGHT_SHIFT: Key = Key(0xE5);
    pub const RIGHT_ALT: Key = Key(0xE6);
    pub const RIGHT_META: Key = Key(0xE7);
    /// Not a real key: the left Ctrl that Windows makes up and sends just before
    /// right Alt when the keyboard layout has AltGr (Danish, German ...). Capture
    /// reports it so the hotkey and Ctrl+Alt+Delete checks can tell AltGr from a
    /// real Ctrl+Alt, but it never goes on the link (the other computer makes its
    /// own, see [`crate::altgr`]). Outside the HID keyboard page, so it can't clash.
    pub const ALTGR_CTRL: Key = Key(0x2E0);
    /// Not a real key: the "mask" key (Windows virtual key 0xE8, which no keyboard
    /// has and no program uses). Pressed and let go between modifiers and their
    /// release, it makes the system see "another key in between", so letting go
    /// of Alt+Shift (or Ctrl+Shift) doesn't switch the input language or
    /// keyboard layout, Alt alone doesn't open the menu bar, and Win alone doesn't
    /// open Start (0.5.3). Sent on the link only by switch hotkeys; an older
    /// Evani.Link can't type it and skips it. Outside the HID keyboard page.
    pub const MASK: Key = Key(0x2E8);

    /// Keys that only this computer's own checks see; never sent or injected.
    pub fn is_local_only(self) -> bool {
        self == Key::ALTGR_CTRL
    }

    /// The modifier this key is, if any.
    pub fn modifier(self) -> Option<Modifier> {
        Some(match self.0 {
            0xE0 | 0xE4 => Modifier::Ctrl,
            0xE1 | 0xE5 => Modifier::Shift,
            0xE2 | 0xE6 => Modifier::Alt,
            0xE3 | 0xE7 => Modifier::Meta,
            _ => return None,
        })
    }

    /// The plain name used in hotkeys ("Esc", "F12", "A").
    pub fn name(self) -> String {
        if let Some((n, _)) = NAMES.iter().find(|(_, k)| *k == self.0) {
            return (*n).to_string();
        }
        match self.0 {
            0x04..=0x1D => ((b'A' + (self.0 - 0x04) as u8) as char).to_string(),
            0x1E..=0x26 => ((b'1' + (self.0 - 0x1E) as u8) as char).to_string(),
            0x27 => "0".into(),
            0x3A..=0x45 => format!("F{}", self.0 - 0x3A + 1),
            0x68..=0x73 => format!("F{}", self.0 - 0x68 + 13),
            _ => format!("Key{:02X}", self.0),
        }
    }

    /// Reads a key name as [`Key::name`] writes it (any case).
    pub fn parse(s: &str) -> Option<Key> {
        let t = s.trim();
        let up = t.to_ascii_uppercase();
        if let Some((_, k)) = NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(t)) {
            return Some(Key(*k));
        }
        match up.as_str() {
            "ESCAPE" => return Some(Key::ESCAPE),
            "RETURN" => return Some(Key::ENTER),
            "DEL" => return Some(Key::DELETE),
            _ => {}
        }
        let b = up.as_bytes();
        if b.len() == 1 {
            return match b[0] {
                c @ b'A'..=b'Z' => Some(Key(0x04 + u16::from(c - b'A'))),
                b'0' => Some(Key(0x27)),
                c @ b'1'..=b'9' => Some(Key(0x1E + u16::from(c - b'1'))),
                _ => None,
            };
        }
        if let Some(n) = up.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
            return match n {
                1..=12 => Some(Key(0x3A + n - 1)),
                13..=24 => Some(Key(0x68 + n - 13)),
                _ => None,
            };
        }
        None
    }
}

/// Named keys for hotkeys and messages.
const NAMES: &[(&str, u16)] = &[
    ("Enter", 0x28),
    ("Esc", 0x29),
    ("Backspace", 0x2A),
    ("Tab", 0x2B),
    ("Space", 0x2C),
    ("Insert", 0x49),
    ("Home", 0x4A),
    ("PageUp", 0x4B),
    ("Delete", 0x4C),
    ("End", 0x4D),
    ("PageDown", 0x4E),
    ("Right", 0x4F),
    ("Left", 0x50),
    ("Down", 0x51),
    ("Up", 0x52),
    ("Pause", 0x48),
    ("ScrollLock", 0x47),
];

/// A modifier, either side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    /// The Windows key, or Command on a Mac.
    Meta,
}

/// Which system a computer runs, for key mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Os {
    Windows,
    Mac,
    Other,
}

impl Os {
    pub fn this() -> Os {
        Os::from_name(std::env::consts::OS)
    }

    pub fn from_name(s: &str) -> Os {
        match s {
            "windows" => Os::Windows,
            "macos" | "mac" => Os::Mac,
            _ => Os::Other,
        }
    }
}

/// Swaps Ctrl and Meta (Command / the Windows key) when exactly one side is a Mac
/// and `swap` is on. Applied by the controlling computer, so everything on the link
/// is already in the controlled computer's terms.
pub fn remap_between(key: Key, from: Os, to: Os, swap: bool) -> Key {
    if !swap || (from == Os::Mac) == (to == Os::Mac) {
        return key;
    }
    match key {
        Key::LEFT_CTRL => Key::LEFT_META,
        Key::LEFT_META => Key::LEFT_CTRL,
        Key::RIGHT_CTRL => Key::RIGHT_META,
        Key::RIGHT_META => Key::RIGHT_CTRL,
        k => k,
    }
}

/// HID usage → Windows set-1 scan code. Extended keys carry 0xE0 in the high byte.
const WIN: &[(u16, u16)] = &[
    (0x04, 0x1E),
    (0x05, 0x30),
    (0x06, 0x2E),
    (0x07, 0x20),
    (0x08, 0x12),
    (0x09, 0x21),
    (0x0A, 0x22),
    (0x0B, 0x23),
    (0x0C, 0x17),
    (0x0D, 0x24),
    (0x0E, 0x25),
    (0x0F, 0x26),
    (0x10, 0x32),
    (0x11, 0x31),
    (0x12, 0x18),
    (0x13, 0x19),
    (0x14, 0x10),
    (0x15, 0x13),
    (0x16, 0x1F),
    (0x17, 0x14),
    (0x18, 0x16),
    (0x19, 0x2F),
    (0x1A, 0x11),
    (0x1B, 0x2D),
    (0x1C, 0x15),
    (0x1D, 0x2C),
    (0x1E, 0x02),
    (0x1F, 0x03),
    (0x20, 0x04),
    (0x21, 0x05),
    (0x22, 0x06),
    (0x23, 0x07),
    (0x24, 0x08),
    (0x25, 0x09),
    (0x26, 0x0A),
    (0x27, 0x0B),
    (0x28, 0x1C),
    (0x29, 0x01),
    (0x2A, 0x0E),
    (0x2B, 0x0F),
    (0x2C, 0x39),
    (0x2D, 0x0C),
    (0x2E, 0x0D),
    (0x2F, 0x1A),
    (0x30, 0x1B),
    (0x31, 0x2B),
    (0x33, 0x27),
    (0x34, 0x28),
    (0x35, 0x29),
    (0x36, 0x33),
    (0x37, 0x34),
    (0x38, 0x35),
    (0x39, 0x3A),
    (0x3A, 0x3B),
    (0x3B, 0x3C),
    (0x3C, 0x3D),
    (0x3D, 0x3E),
    (0x3E, 0x3F),
    (0x3F, 0x40),
    (0x40, 0x41),
    (0x41, 0x42),
    (0x42, 0x43),
    (0x43, 0x44),
    (0x44, 0x57),
    (0x45, 0x58),
    (0x46, 0xE037),
    (0x47, 0x46),
    (0x48, 0xE046),
    (0x49, 0xE052),
    (0x4A, 0xE047),
    (0x4B, 0xE049),
    (0x4C, 0xE053),
    (0x4D, 0xE04F),
    (0x4E, 0xE051),
    (0x4F, 0xE04D),
    (0x50, 0xE04B),
    (0x51, 0xE050),
    (0x52, 0xE048),
    (0x53, 0x45),
    (0x54, 0xE035),
    (0x55, 0x37),
    (0x56, 0x4A),
    (0x57, 0x4E),
    (0x58, 0xE01C),
    (0x59, 0x4F),
    (0x5A, 0x50),
    (0x5B, 0x51),
    (0x5C, 0x4B),
    (0x5D, 0x4C),
    (0x5E, 0x4D),
    (0x5F, 0x47),
    (0x60, 0x48),
    (0x61, 0x49),
    (0x62, 0x52),
    (0x63, 0x53),
    (0x64, 0x56),
    (0x65, 0xE05D),
    (0x67, 0x59),
    (0x68, 0x64),
    (0x69, 0x65),
    (0x6A, 0x66),
    (0x6B, 0x67),
    (0x6C, 0x68),
    (0x6D, 0x69),
    (0x6E, 0x6A),
    (0x6F, 0x6B),
    (0x70, 0x6C),
    (0x71, 0x6D),
    (0x72, 0x6E),
    (0x73, 0x76),
    (0x7F, 0xE020),
    (0x80, 0xE030),
    (0x81, 0xE02E),
    (0x87, 0x73),
    (0x88, 0x70),
    (0x89, 0x7D),
    (0x8A, 0x79),
    (0x8B, 0x7B),
    (0xE0, 0x1D),
    (0xE1, 0x2A),
    (0xE2, 0x38),
    (0xE3, 0xE05B),
    (0xE4, 0xE01D),
    (0xE5, 0x36),
    (0xE6, 0xE038),
    (0xE7, 0xE05C),
];

/// HID usage → macOS virtual key code.
const MAC: &[(u16, u16)] = &[
    (0x04, 0x00),
    (0x05, 0x0B),
    (0x06, 0x08),
    (0x07, 0x02),
    (0x08, 0x0E),
    (0x09, 0x03),
    (0x0A, 0x05),
    (0x0B, 0x04),
    (0x0C, 0x22),
    (0x0D, 0x26),
    (0x0E, 0x28),
    (0x0F, 0x25),
    (0x10, 0x2E),
    (0x11, 0x2D),
    (0x12, 0x1F),
    (0x13, 0x23),
    (0x14, 0x0C),
    (0x15, 0x0F),
    (0x16, 0x01),
    (0x17, 0x11),
    (0x18, 0x20),
    (0x19, 0x09),
    (0x1A, 0x0D),
    (0x1B, 0x07),
    (0x1C, 0x10),
    (0x1D, 0x06),
    (0x1E, 0x12),
    (0x1F, 0x13),
    (0x20, 0x14),
    (0x21, 0x15),
    (0x22, 0x17),
    (0x23, 0x16),
    (0x24, 0x1A),
    (0x25, 0x1C),
    (0x26, 0x19),
    (0x27, 0x1D),
    (0x28, 0x24),
    (0x29, 0x35),
    (0x2A, 0x33),
    (0x2B, 0x30),
    (0x2C, 0x31),
    (0x2D, 0x1B),
    (0x2E, 0x18),
    (0x2F, 0x21),
    (0x30, 0x1E),
    (0x31, 0x2A),
    (0x33, 0x29),
    (0x34, 0x27),
    (0x35, 0x32),
    (0x36, 0x2B),
    (0x37, 0x2F),
    (0x38, 0x2C),
    (0x39, 0x39),
    (0x3A, 0x7A),
    (0x3B, 0x78),
    (0x3C, 0x63),
    (0x3D, 0x76),
    (0x3E, 0x60),
    (0x3F, 0x61),
    (0x40, 0x62),
    (0x41, 0x64),
    (0x42, 0x65),
    (0x43, 0x6D),
    (0x44, 0x67),
    (0x45, 0x6F),
    (0x49, 0x72),
    (0x4A, 0x73),
    (0x4B, 0x74),
    (0x4C, 0x75),
    (0x4D, 0x77),
    (0x4E, 0x79),
    (0x4F, 0x7C),
    (0x50, 0x7B),
    (0x51, 0x7D),
    (0x52, 0x7E),
    (0x53, 0x47),
    (0x54, 0x4B),
    (0x55, 0x43),
    (0x56, 0x4E),
    (0x57, 0x45),
    (0x58, 0x4C),
    (0x59, 0x53),
    (0x5A, 0x54),
    (0x5B, 0x55),
    (0x5C, 0x56),
    (0x5D, 0x57),
    (0x5E, 0x58),
    (0x5F, 0x59),
    (0x60, 0x5B),
    (0x61, 0x5C),
    (0x62, 0x52),
    (0x63, 0x41),
    (0x64, 0x0A),
    (0x65, 0x6E),
    (0x67, 0x51),
    (0x68, 0x69),
    (0x69, 0x6B),
    (0x6A, 0x71),
    (0x6B, 0x6A),
    (0x6C, 0x40),
    (0x6D, 0x4F),
    (0x6E, 0x50),
    (0x6F, 0x5A),
    (0x7F, 0x4A),
    (0x80, 0x48),
    (0x81, 0x49),
    (0x87, 0x5E),
    (0x89, 0x5D),
    (0x90, 0x68),
    (0x91, 0x66),
    (0xE0, 0x3B),
    (0xE1, 0x38),
    (0xE2, 0x3A),
    (0xE3, 0x37),
    (0xE4, 0x3E),
    (0xE5, 0x3C),
    (0xE6, 0x3D),
    (0xE7, 0x36),
];

/// The Windows scan code (0xE0xx for an extended key) of a key.
pub fn to_windows(k: Key) -> Option<u16> {
    WIN.iter().find(|(h, _)| *h == k.0).map(|(_, s)| *s)
}

/// Windows marks keys it makes up itself with this bit in the hook's scan code; the
/// only one it makes up on its own is AltGr's left Ctrl (0x21D).
const WIN_SIMULATED: u16 = 0x200;

/// The key of a Windows scan code (as the low-level hook reports it); `extended` is
/// the LLKHF_EXTENDED flag. AltGr's made-up left Ctrl is [`Key::ALTGR_CTRL`].
pub fn from_windows(scan: u16, extended: bool) -> Option<Key> {
    if scan & WIN_SIMULATED != 0 {
        return (!extended && scan & 0xFF == 0x1D).then_some(Key::ALTGR_CTRL);
    }
    // Right Shift is no extended key, but Windows can report it with the extended
    // flag set; it is still right Shift (else Shift+. would type "." elsewhere).
    if extended && scan & 0xFF == 0x36 {
        return Some(Key::RIGHT_SHIFT);
    }
    let code = if extended {
        0xE000 | (scan & 0xFF)
    } else {
        scan
    };
    WIN.iter().find(|(_, s)| *s == code).map(|(h, _)| Key(*h))
}

/// Some keyboard utilities send only a Windows virtual key, in particular
/// VK_SNAPSHOT. Prefer the actual scan code for ordinary layout-dependent
/// input. Never guess a text character or reinterpret an AltGr marker.
#[cfg(any(windows, test))]
pub(crate) fn windows_hook_key(scan: u16, extended: bool, vk: u32) -> Option<Key> {
    if vk == 0x2C && scan & WIN_SIMULATED == 0 {
        return Some(Key::PRINT_SCREEN);
    }
    if let Some(key) = from_windows(scan, extended) {
        return Some(key);
    }
    // A few keyboards omit the extended flag for the Windows keys.
    match (vk, scan) {
        (0x5B, 0 | 0x5B) => return Some(Key::LEFT_META),
        (0x5C, 0 | 0x5C) => return Some(Key::RIGHT_META),
        _ if scan != 0 => return None,
        _ => {}
    }
    match vk {
        0x10 | 0xA0 => Some(Key::LEFT_SHIFT),
        0xA1 => Some(Key::RIGHT_SHIFT),
        0x11 if extended => Some(Key::RIGHT_CTRL),
        0x11 | 0xA2 => Some(Key::LEFT_CTRL),
        0xA3 => Some(Key::RIGHT_CTRL),
        0x53 => Some(Key::S),
        0x34 => Some(Key::FOUR),
        0x43 => Some(Key::C),
        0x56 => Some(Key::V),
        0x58 => Some(Key::X),
        _ => None,
    }
}

/// The macOS virtual key code of a key.
pub fn to_mac(k: Key) -> Option<u16> {
    MAC.iter().find(|(h, _)| *h == k.0).map(|(_, m)| *m)
}

/// The key of a macOS virtual key code.
pub fn from_mac(code: u16) -> Option<Key> {
    MAC.iter().find(|(_, m)| *m == code).map(|(h, _)| Key(*h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_screen_button_handles_scans_and_keyboard_utility_events() {
        assert_eq!(from_windows(0x37, true), Some(Key::PRINT_SCREEN));
        assert_eq!(windows_hook_key(0, false, 0x2C), Some(Key::PRINT_SCREEN));
        assert_eq!(windows_hook_key(0x37, false, 0x2C), Some(Key::PRINT_SCREEN));
        assert_eq!(windows_hook_key(0x37, false, 0x6A), Some(Key(0x55))); // keypad *
        assert_eq!(windows_hook_key(0, false, 0x5B), Some(Key::LEFT_META));
        assert_eq!(windows_hook_key(0, false, 0x5C), Some(Key::RIGHT_META));
        assert_eq!(windows_hook_key(0, false, 0x10), Some(Key::LEFT_SHIFT));
        assert_eq!(windows_hook_key(0, false, 0x53), Some(Key::S));
        assert_eq!(windows_hook_key(0x21D, false, 0x11), Some(Key::ALTGR_CTRL));
        assert_eq!(windows_hook_key(0, false, 0xE7), None);
        assert_eq!(to_mac(Key::FOUR), Some(0x15));
        assert_eq!(to_mac(Key::S), Some(1));
    }

    #[test]
    fn tables_are_one_to_one() {
        for t in [WIN, MAC] {
            for (i, (h, c)) in t.iter().enumerate() {
                for (h2, c2) in &t[i + 1..] {
                    assert_ne!(h, h2, "usage {h:#x} twice");
                    assert_ne!(c, c2, "code {c:#x} twice");
                }
            }
        }
    }

    #[test]
    fn windows_and_mac_round_trip() {
        for (h, _) in WIN {
            let k = Key(*h);
            let s = to_windows(k).unwrap();
            assert_eq!(from_windows(s & 0xFF, s & 0xE000 != 0), Some(k));
        }
        for (h, _) in MAC {
            let k = Key(*h);
            assert_eq!(from_mac(to_mac(k).unwrap()), Some(k));
        }
        assert_eq!(from_windows(0x1E, false), Some(Key::A));
        assert_eq!(from_mac(0x00), Some(Key::A));
        assert_eq!(to_windows(Key::DELETE), Some(0xE053));
    }

    #[test]
    fn altgr_is_right_alt_plus_a_made_up_ctrl_that_never_travels() {
        // What the Windows hook reports for AltGr: left Ctrl with the "made up"
        // bit (0x21D), then right Alt (0x38, extended).
        assert_eq!(from_windows(0x21D, false), Some(Key::ALTGR_CTRL));
        assert_eq!(from_windows(0x38, true), Some(Key::RIGHT_ALT));
        // A real left Ctrl and left Alt stay what they are.
        assert_eq!(from_windows(0x1D, false), Some(Key::LEFT_CTRL));
        assert_eq!(from_windows(0x38, false), Some(Key::LEFT_ALT));
        // Other made-up codes are nothing we know.
        assert_eq!(from_windows(0x238, false), None);
        // It is no modifier of its own, and has no code on either system, so it
        // can never be injected.
        assert!(Key::ALTGR_CTRL.is_local_only());
        assert_eq!(Key::ALTGR_CTRL.modifier(), None);
        assert_eq!(to_windows(Key::ALTGR_CTRL), None);
        assert_eq!(to_mac(Key::ALTGR_CTRL), None);
        // Right Alt keeps its extended flag on the way out.
        assert_eq!(to_windows(Key::RIGHT_ALT), Some(0xE038));
    }

    #[test]
    fn right_shift_counts_even_with_the_extended_flag() {
        assert_eq!(from_windows(0x36, false), Some(Key::RIGHT_SHIFT));
        assert_eq!(from_windows(0x36, true), Some(Key::RIGHT_SHIFT));
        assert_eq!(to_windows(Key::RIGHT_SHIFT), Some(0x36));
        // The ISO key next to left Shift (< > \ on Danish) goes both ways.
        assert_eq!(from_windows(0x56, false), Some(Key(0x64)));
        assert_eq!(to_windows(Key(0x64)), Some(0x56));
    }

    #[test]
    fn ctrl_and_command_swap_only_between_mac_and_windows() {
        use Os::*;
        assert_eq!(
            remap_between(Key::LEFT_CTRL, Windows, Mac, true),
            Key::LEFT_META
        );
        assert_eq!(
            remap_between(Key::LEFT_META, Mac, Windows, true),
            Key::LEFT_CTRL
        );
        assert_eq!(
            remap_between(Key::LEFT_CTRL, Windows, Windows, true),
            Key::LEFT_CTRL
        );
        assert_eq!(
            remap_between(Key::LEFT_CTRL, Windows, Mac, false),
            Key::LEFT_CTRL
        );
        assert_eq!(remap_between(Key::A, Windows, Mac, true), Key::A);
        assert_eq!(
            remap_between(Key::LEFT_ALT, Windows, Mac, true),
            Key::LEFT_ALT
        );
    }

    #[test]
    fn names_round_trip() {
        for k in [
            Key::ESCAPE,
            Key::A,
            Key(0x45),
            Key(0x68),
            Key(0x27),
            Key::DELETE,
        ] {
            assert_eq!(Key::parse(&k.name()), Some(k), "{}", k.name());
        }
        assert_eq!(Key::parse("escape"), Some(Key::ESCAPE));
        assert_eq!(Key::parse("f13"), Some(Key(0x68)));
        assert_eq!(Key::parse("nope"), None);
    }
}
