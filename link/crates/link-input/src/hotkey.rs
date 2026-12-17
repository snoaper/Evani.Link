//! The release hotkey (default Ctrl+Alt+Esc) and the keys that are never sent.
//!
//! The hotkey works on both computers: on the controlling one it takes the mouse and
//! keyboard back at once; on the controlled one (its own keyboard) it stops the
//! other computer's control. It is never forwarded.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::keys::{Key, Modifier};

/// The default release hotkey.
pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+Esc";

/// A hotkey: modifiers plus one key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
    pub key: Key,
}

impl Default for Hotkey {
    fn default() -> Self {
        Hotkey::parse(DEFAULT_HOTKEY).expect("the default hotkey parses")
    }
}

impl Hotkey {
    /// Reads "Ctrl+Alt+Esc", "ctrl + shift + F12", "Cmd+Option+Esc" (Cmd and Win are
    /// Meta, Option is Alt). It needs at least two modifiers, so ordinary typing
    /// never matches it by accident.
    pub fn parse(s: &str) -> Result<Hotkey, String> {
        let mut h = Hotkey {
            ctrl: false,
            shift: false,
            alt: false,
            meta: false,
            key: Key(0),
        };
        let mut key = None;
        for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => h.ctrl = true,
                "shift" => h.shift = true,
                "alt" | "option" | "opt" => h.alt = true,
                "meta" | "win" | "windows" | "cmd" | "command" | "super" => h.meta = true,
                _ => {
                    if key.is_some() {
                        return Err(format!(
                            "\"{s}\" has more than one key. Use modifiers and one key, like Ctrl+Alt+Esc."
                        ));
                    }
                    key = Some(Key::parse(part).ok_or_else(|| {
                        format!("\"{part}\" isn't a key name Evani.Link knows. Try Esc, F12 or a letter.")
                    })?);
                }
            }
        }
        let Some(k) = key else {
            return Err(format!(
                "\"{s}\" has no key. Use modifiers and one key, like Ctrl+Alt+Esc."
            ));
        };
        if k.modifier().is_some() {
            return Err("The last part must be a key, not Ctrl, Alt, Shift or Win.".into());
        }
        h.key = k;
        let mods = [h.ctrl, h.shift, h.alt, h.meta]
            .iter()
            .filter(|b| **b)
            .count();
        if mods < 2 {
            return Err(
                "Use at least two of Ctrl, Alt, Shift and Win, so normal typing never triggers it."
                    .into(),
            );
        }
        if h.ctrl && h.alt && !h.shift && !h.meta && k == Key::DELETE {
            return Err("Ctrl+Alt+Delete belongs to Windows and can't be used.".into());
        }
        Ok(h)
    }

    /// The hotkey as people read it.
    pub fn text(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.meta {
            parts.push("Win".to_string());
        }
        parts.push(self.key.name());
        parts.join("+")
    }

    /// Whether a key going down, with these modifiers held, is this hotkey. Extra
    /// modifiers held as well still count: it is the way out, and a modifier
    /// stuck down (or held for a shortcut on the other PC) must not block it.
    pub fn matches(&self, key: Key, held: &Held) -> bool {
        key == self.key
            && (!self.ctrl || held.has(Modifier::Ctrl))
            && (!self.shift || held.has(Modifier::Shift))
            && (!self.alt || held.has(Modifier::Alt))
            && (!self.meta || held.has(Modifier::Meta))
    }
}

/// The keys held down, as seen by whoever tracks them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    keys: BTreeSet<Key>,
}

impl Held {
    pub fn press(&mut self, k: Key) -> bool {
        self.keys.insert(k)
    }

    pub fn release(&mut self, k: Key) -> bool {
        self.keys.remove(&k)
    }

    pub fn contains(&self, k: Key) -> bool {
        self.keys.contains(&k)
    }

    /// Whether a real `m` is held. AltGr is not Ctrl+Alt here: its made-up Ctrl
    /// ([`Key::ALTGR_CTRL`]) is no Ctrl, and the right Alt that comes with it is
    /// no Alt. So Ctrl+Alt+Esc is the hotkey and AltGr+Esc is not.
    pub fn has(&self, m: Modifier) -> bool {
        let altgr = self.altgr();
        self.keys
            .iter()
            .any(|k| k.modifier() == Some(m) && !(altgr && *k == Key::RIGHT_ALT))
    }

    /// AltGr is held (Windows' made-up Ctrl and right Alt together).
    pub fn altgr(&self) -> bool {
        self.keys.contains(&Key::ALTGR_CTRL) && self.keys.contains(&Key::RIGHT_ALT)
    }

    pub fn keys(&self) -> Vec<Key> {
        self.keys.iter().copied().collect()
    }

    pub fn clear(&mut self) -> Vec<Key> {
        std::mem::take(&mut self.keys).into_iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// The modifiers as the system itself sees them while a key goes down (Windows'
/// `GetAsyncKeyState`): there AltGr *is* Ctrl+Alt, so an Alt+Shift hotkey never
/// matches while AltGr is held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Mods {
    /// From the keys held (AltGr's made-up Ctrl counts as Ctrl, as on Windows).
    pub fn of(keys: impl IntoIterator<Item = Key>) -> Mods {
        let mut m = Mods::default();
        for k in keys {
            if k == Key::ALTGR_CTRL {
                m.ctrl = true;
            }
            match k.modifier() {
                Some(Modifier::Ctrl) => m.ctrl = true,
                Some(Modifier::Shift) => m.shift = true,
                Some(Modifier::Alt) => m.alt = true,
                Some(Modifier::Meta) => m.meta = true,
                None => {}
            }
        }
        m
    }

    /// Exactly the hotkey's modifiers, no more and no fewer.
    pub fn exactly(&self, h: &Hotkey) -> bool {
        h.ctrl == self.ctrl && h.shift == self.shift && h.alt == self.alt && h.meta == self.meta
    }
}

/// What capture does with one key while this computer's mouse and keyboard work
/// here (not grabbed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyVerdict {
    /// The system and the app in front get it as usual.
    Pass,
    /// Kept from them.
    Swallow,
    /// Kept from them, and the mask key ([`Key::MASK`]) pressed and let go now:
    /// the system saw the hotkey's modifiers go down but never sees its key, so
    /// without the mask, letting go of Alt+Shift would switch the input language
    /// (Ctrl+Shift the keyboard layout), Alt alone would open the menu bar, and
    /// Win alone the Start menu.
    SwallowAndMask,
}

/// Keeps the switch hotkeys from the app in front (0.5.0; on the home network
/// too since 0.5.3), the same on every system: Windows' hook and the test source
/// both use it, so the tests see exactly what the system would.
#[derive(Debug, Clone, Default)]
pub struct SwitchFilter {
    keys: Vec<Hotkey>,
    /// Keys whose press was kept back: their release is kept back too.
    swallowed: Vec<Key>,
}

impl SwitchFilter {
    pub fn set(&mut self, keys: Vec<Hotkey>) {
        self.keys = keys;
    }

    pub fn keys(&self) -> &[Hotkey] {
        &self.keys
    }

    /// Grabbing started: what was kept back is the grab's business now (its
    /// key is in `pass_up`, and its release goes to this computer).
    pub fn grabbed(&mut self) {
        self.swallowed.clear();
    }

    /// One key while not grabbing. Exact modifiers only, so AltGr (Ctrl+Alt to
    /// the system) never matches an Alt+Shift hotkey, and nothing else typed is
    /// touched.
    pub fn on_key(&mut self, key: Key, down: bool, mods: Mods) -> KeyVerdict {
        if !down {
            if let Some(i) = self.swallowed.iter().position(|k| *k == key) {
                self.swallowed.remove(i);
                return KeyVerdict::Swallow;
            }
            return KeyVerdict::Pass;
        }
        if self.keys.is_empty() || key.modifier().is_some() || key.is_local_only() {
            return KeyVerdict::Pass;
        }
        if !self.keys.iter().any(|h| h.key == key && mods.exactly(h)) {
            return KeyVerdict::Pass;
        }
        if self.swallowed.contains(&key) {
            // The key repeating while held: kept back, masked once already.
            return KeyVerdict::Swallow;
        }
        self.swallowed.push(key);
        KeyVerdict::SwallowAndMask
    }
}

/// A model of the keyboard shortcuts Windows reads from the keys *it* sees
/// (what capture let through, and what was injected), for the tests: left
/// Alt+Shift switches the input language and Ctrl+Shift the keyboard layout when
/// the second modifier is let go with no other key pressed in between; Alt
/// pressed and let go alone opens the menu bar. The rule the mask key relies on:
/// any other key pressed in between cancels them.
#[derive(Debug, Clone, Default)]
pub struct ShortcutModel {
    down: BTreeSet<Key>,
    /// Alt+Shift (or Ctrl+Shift) went down with nothing else in between.
    lang_armed: bool,
    layout_armed: bool,
    /// Alt went down alone, nothing since.
    menu_armed: bool,
    /// How many times the input language switched.
    pub language_switches: u32,
    pub layout_switches: u32,
    /// How many times the menu bar opened.
    pub menus: u32,
}

impl ShortcutModel {
    fn mods(&self) -> Mods {
        Mods::of(self.down.iter().copied())
    }

    /// A key the system saw.
    pub fn key(&mut self, key: Key, down: bool) {
        if down {
            if !self.down.insert(key) {
                return; // repeat
            }
            let m = self.mods();
            match key.modifier() {
                Some(Modifier::Shift) | Some(Modifier::Alt) | Some(Modifier::Ctrl)
                    if key != Key::ALTGR_CTRL =>
                {
                    let only = |n: usize| self.down.len() == n;
                    self.lang_armed = m.alt && m.shift && !m.ctrl && !m.meta && only(2);
                    self.layout_armed = m.ctrl && m.shift && !m.alt && !m.meta && only(2);
                    self.menu_armed = m.alt && only(1);
                }
                _ => {
                    self.lang_armed = false;
                    self.layout_armed = false;
                    self.menu_armed = false;
                }
            }
        } else {
            if !self.down.remove(&key) {
                return; // a release the system never saw the press of
            }
            match key.modifier() {
                Some(Modifier::Alt) | Some(Modifier::Shift) if self.lang_armed => {
                    self.language_switches += 1;
                }
                Some(Modifier::Ctrl) | Some(Modifier::Shift) if self.layout_armed => {
                    self.layout_switches += 1;
                }
                Some(Modifier::Alt) if self.menu_armed => self.menus += 1,
                _ => {}
            }
            self.lang_armed = false;
            self.layout_armed = false;
            self.menu_armed = false;
        }
    }

    /// The mask key, pressed and let go.
    pub fn mask(&mut self) {
        self.key(Key::MASK, true);
        self.key(Key::MASK, false);
    }
}

/// Ctrl+Alt+Delete is never forwarded or injected (Windows reserves it, and a
/// remote one could only confuse). True when `key` going down now would make it.
/// AltGr+Delete counts too: Windows reads AltGr as Ctrl+Alt.
pub fn is_secure_attention(key: Key, held: &Held) -> bool {
    (key == Key::DELETE || key == Key::KP_DECIMAL)
        && (held.altgr() || (held.has(Modifier::Ctrl) && held.has(Modifier::Alt)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(keys: &[Key]) -> Held {
        let mut h = Held::default();
        for k in keys {
            h.press(*k);
        }
        h
    }

    #[test]
    fn default_is_ctrl_alt_esc() {
        let h = Hotkey::default();
        assert_eq!(h.text(), "Ctrl+Alt+Esc");
        assert!(h.matches(Key::ESCAPE, &held(&[Key::LEFT_CTRL, Key::RIGHT_ALT])));
        assert!(!h.matches(Key::ESCAPE, &held(&[Key::LEFT_CTRL])));
        // A modifier stuck or held as well never blocks the way out.
        assert!(h.matches(
            Key::ESCAPE,
            &held(&[Key::LEFT_CTRL, Key::LEFT_ALT, Key::LEFT_SHIFT])
        ));
        assert!(!h.matches(Key::A, &held(&[Key::LEFT_CTRL, Key::LEFT_ALT])));
    }

    #[test]
    fn parsing_accepts_mac_words_and_refuses_unsafe_ones() {
        let h = Hotkey::parse("cmd + option + F12").unwrap();
        assert!(h.meta && h.alt && !h.ctrl);
        assert_eq!(h.text(), "Alt+Win+F12");
        assert!(Hotkey::parse("Esc").is_err());
        assert!(Hotkey::parse("Ctrl+Esc").is_err());
        assert!(Hotkey::parse("Ctrl+Alt").is_err());
        assert!(Hotkey::parse("Ctrl+Alt+Delete").is_err());
        assert!(Hotkey::parse("Ctrl+Alt+Banana").is_err());
        assert_eq!(
            Hotkey::parse(&Hotkey::default().text()).unwrap(),
            Hotkey::default()
        );
    }

    /// Feeds keys through the filter as capture would, and hands what the system
    /// would see (let through, plus the mask key) to the shortcut model.
    fn type_through(
        f: &mut SwitchFilter,
        model: &mut ShortcutModel,
        keys: &[(Key, bool)],
    ) -> Vec<KeyVerdict> {
        let mut held: Vec<Key> = Vec::new();
        let mut out = Vec::new();
        for &(k, down) in keys {
            let v = f.on_key(k, down, Mods::of(held.iter().copied()));
            if down {
                held.push(k);
            } else {
                held.retain(|x| *x != k);
            }
            match v {
                KeyVerdict::Pass => model.key(k, down),
                KeyVerdict::Swallow => {}
                KeyVerdict::SwallowAndMask => model.mask(),
            }
            out.push(v);
        }
        out
    }

    fn alt_shift(k: Key) -> Vec<(Key, bool)> {
        vec![
            (Key::LEFT_ALT, true),
            (Key::LEFT_SHIFT, true),
            (k, true),
            (k, false),
            (Key::LEFT_SHIFT, false),
            (Key::LEFT_ALT, false),
        ]
    }

    #[test]
    fn the_model_switches_the_language_on_alt_shift_alone_and_not_with_a_key_between() {
        let mut m = ShortcutModel::default();
        for (k, d) in [
            (Key::LEFT_ALT, true),
            (Key::LEFT_SHIFT, true),
            (Key::LEFT_SHIFT, false),
            (Key::LEFT_ALT, false),
        ] {
            m.key(k, d);
        }
        assert_eq!(m.language_switches, 1, "Alt+Shift alone switches");
        let mut m = ShortcutModel::default();
        for (k, d) in alt_shift(Key::A) {
            m.key(k, d);
        }
        assert_eq!(m.language_switches, 0, "a key between cancels it");
        assert_eq!(m.menus, 0);
        let mut m = ShortcutModel::default();
        m.key(Key::LEFT_ALT, true);
        m.key(Key::LEFT_ALT, false);
        assert_eq!(m.menus, 1, "Alt alone opens the menu bar");
        let mut m = ShortcutModel::default();
        for (k, d) in [
            (Key::LEFT_CTRL, true),
            (Key::LEFT_SHIFT, true),
            (Key::LEFT_SHIFT, false),
            (Key::LEFT_CTRL, false),
        ] {
            m.key(k, d);
        }
        assert_eq!(m.layout_switches, 1, "Ctrl+Shift alone switches the layout");
    }

    #[test]
    fn a_swallowed_alt_shift_hotkey_is_masked_so_the_language_never_switches() {
        let h = Hotkey::parse("Alt+Shift+1").unwrap();
        let one = h.key;
        // Without the mask (what 0.5.0 did): the digit kept back, nothing in its
        // place, and Windows switches the language when Alt+Shift are let go.
        let mut m = ShortcutModel::default();
        let mut held = Vec::new();
        let mut f = SwitchFilter::default();
        f.set(vec![h.clone()]);
        for (k, d) in alt_shift(one) {
            let v = f.on_key(k, d, Mods::of(held.iter().copied()));
            if d {
                held.push(k);
            } else {
                held.retain(|x| *x != k);
            }
            if v == KeyVerdict::Pass {
                m.key(k, d);
            }
        }
        assert_eq!(m.language_switches, 1, "the problem the mask solves");
        // With it: kept back, masked, no switch, no menu.
        let mut m = ShortcutModel::default();
        let mut f = SwitchFilter::default();
        f.set(vec![h.clone()]);
        let v = type_through(&mut f, &mut m, &alt_shift(one));
        assert_eq!(
            v,
            [
                KeyVerdict::Pass,
                KeyVerdict::Pass,
                KeyVerdict::SwallowAndMask,
                KeyVerdict::Swallow,
                KeyVerdict::Pass,
                KeyVerdict::Pass
            ]
        );
        assert_eq!(m.language_switches, 0);
        assert_eq!(m.layout_switches, 0);
        assert_eq!(m.menus, 0);
        // A held digit repeats: kept back, masked once.
        let mut f = SwitchFilter::default();
        f.set(vec![h.clone()]);
        let mods = Mods::of([Key::LEFT_ALT, Key::LEFT_SHIFT]);
        assert_eq!(f.on_key(one, true, mods), KeyVerdict::SwallowAndMask);
        assert_eq!(f.on_key(one, true, mods), KeyVerdict::Swallow);
        assert_eq!(f.on_key(one, false, mods), KeyVerdict::Swallow);
        assert_eq!(f.on_key(one, false, mods), KeyVerdict::Pass);
    }

    #[test]
    fn altgr_and_the_release_hotkey_are_untouched_by_the_switch_filter() {
        let mut f = SwitchFilter::default();
        f.set(vec![
            Hotkey::parse("Alt+Shift+1").unwrap(),
            Hotkey::parse("Alt+Shift+2").unwrap(),
        ]);
        let two = Hotkey::parse("Alt+Shift+2").unwrap().key;
        // AltGr+2 (@ on a Danish keyboard) and AltGr+Shift+2: Windows sees
        // Ctrl+Alt(+Shift), never exactly Alt+Shift.
        let altgr = [Key::ALTGR_CTRL, Key::RIGHT_ALT];
        assert_eq!(f.on_key(two, true, Mods::of(altgr)), KeyVerdict::Pass);
        assert_eq!(f.on_key(two, false, Mods::of(altgr)), KeyVerdict::Pass);
        let altgr_shift = [Key::ALTGR_CTRL, Key::RIGHT_ALT, Key::LEFT_SHIFT];
        assert_eq!(f.on_key(two, true, Mods::of(altgr_shift)), KeyVerdict::Pass);
        // Ctrl+Alt+Esc is never a switch hotkey; plain digits and Shift+digit pass.
        let ctrl_alt = [Key::LEFT_CTRL, Key::LEFT_ALT];
        assert_eq!(
            f.on_key(Key::ESCAPE, true, Mods::of(ctrl_alt)),
            KeyVerdict::Pass
        );
        assert_eq!(f.on_key(two, true, Mods::default()), KeyVerdict::Pass);
        assert_eq!(
            f.on_key(two, true, Mods::of([Key::LEFT_SHIFT])),
            KeyVerdict::Pass
        );
        // Typing AltGr+2 through the model: no language switch, no menu.
        let mut m = ShortcutModel::default();
        type_through(
            &mut f,
            &mut m,
            &[
                (Key::ALTGR_CTRL, true),
                (Key::RIGHT_ALT, true),
                (two, true),
                (two, false),
                (Key::RIGHT_ALT, false),
                (Key::ALTGR_CTRL, false),
            ],
        );
        assert_eq!((m.language_switches, m.menus), (0, 0));
        // The hotkey still matches with either Alt and either Shift.
        let mods = Mods::of([Key::RIGHT_ALT, Key::RIGHT_SHIFT]);
        assert_eq!(f.on_key(two, true, mods), KeyVerdict::SwallowAndMask);
    }

    #[test]
    fn ctrl_alt_delete_is_spotted() {
        assert!(is_secure_attention(
            Key::DELETE,
            &held(&[Key::LEFT_CTRL, Key::LEFT_ALT])
        ));
        assert!(is_secure_attention(
            Key::KP_DECIMAL,
            &held(&[Key::RIGHT_CTRL, Key::RIGHT_ALT])
        ));
        assert!(!is_secure_attention(Key::DELETE, &held(&[Key::LEFT_CTRL])));
        // AltGr+Delete is Ctrl+Alt+Delete to Windows: never sent either.
        assert!(is_secure_attention(
            Key::DELETE,
            &held(&[Key::ALTGR_CTRL, Key::RIGHT_ALT])
        ));
    }

    #[test]
    fn altgr_esc_is_not_the_hotkey_but_ctrl_alt_esc_still_is() {
        let h = Hotkey::default();
        let altgr = held(&[Key::ALTGR_CTRL, Key::RIGHT_ALT]);
        assert!(altgr.altgr());
        assert!(!altgr.has(Modifier::Ctrl));
        assert!(!altgr.has(Modifier::Alt));
        assert!(
            !h.matches(Key::ESCAPE, &altgr),
            "AltGr+Esc must not release"
        );
        // A real Ctrl and Alt (either side, AltGr layouts or not) still release.
        assert!(h.matches(Key::ESCAPE, &held(&[Key::LEFT_CTRL, Key::LEFT_ALT])));
        assert!(h.matches(Key::ESCAPE, &held(&[Key::RIGHT_CTRL, Key::LEFT_ALT])));
        // Right Alt on a layout without AltGr (no made-up Ctrl) is a plain Alt.
        assert!(h.matches(Key::ESCAPE, &held(&[Key::LEFT_CTRL, Key::RIGHT_ALT])));
        // A real Ctrl and a real left Alt held with AltGr: still the way out.
        assert!(h.matches(
            Key::ESCAPE,
            &held(&[
                Key::ALTGR_CTRL,
                Key::RIGHT_ALT,
                Key::LEFT_CTRL,
                Key::LEFT_ALT
            ])
        ));
        // A real Ctrl with AltGr is Ctrl but no Alt: not the hotkey.
        assert!(!h.matches(
            Key::ESCAPE,
            &held(&[Key::ALTGR_CTRL, Key::RIGHT_ALT, Key::LEFT_CTRL])
        ));
    }
}
