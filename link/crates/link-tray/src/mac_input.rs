//! A foreground-only choice for apps such as dictation that use the Mac's
//! default input. No output controls, recording, arbitrary device ID setter,
//! startup changes, automatic fallback, or remote API for changing defaults.
use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};
use std::{ffi::c_void, ptr, sync::Mutex};

const MIC_UID: &str = "app.evani.link.microphone.v1";
const SYSTEM: u32 = 1;
const INPUT: [u8; 4] = *b"dIn ";
const CHANGED: &str = "The Mac input changed. Check the current microphone and try again.";
const UNAVAILABLE: &str = "Check your Mac’s input in System Settings → Sound → Input.";

#[derive(serde::Serialize, Debug, PartialEq)]
pub struct Status {
    current: u32,
    name: String,
    selected: bool,
    restore: Option<String>,
}

#[derive(Clone, Debug)]
struct Item {
    id: u32,
    uid: String,
    name: String,
}

trait Devices {
    fn current(&self) -> Option<Item>;
    fn find(&self, uid: &str) -> Option<Item>;
    fn choose(&self, item: &Item) -> bool;
}

#[derive(Default)]
pub struct Choice(Mutex<Option<String>>);

impl Choice {
    pub fn status(&self) -> Result<Status, String> {
        self.run(&Hardware, None)
    }
    pub fn change(&self, expected: u32, restore: bool) -> Result<Status, String> {
        self.run(&Hardware, Some((expected, restore)))
    }
    fn run(&self, devices: &impl Devices, request: Option<(u32, bool)>) -> Result<Status, String> {
        let mut original = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut current = devices.current().ok_or(UNAVAILABLE)?;
        if current.uid != MIC_UID {
            // A manual change outside Link supersedes our old undo action.
            *original = None;
        }
        if let Some((expected, restore)) = request {
            if current.id != expected || (current.uid == MIC_UID) != restore {
                return Err(CHANGED.into());
            }
            let uid = if restore {
                original.as_deref().ok_or(CHANGED)?
            } else {
                MIC_UID
            };
            let target = devices
                .find(uid)
                .ok_or("That microphone is disconnected.")?;
            if !devices
                .current()
                .is_some_and(|x| x.id == expected && x.uid == current.uid)
            {
                return Err(CHANGED.into());
            }
            if target.uid != uid || !devices.choose(&target) {
                return Err(UNAVAILABLE.into());
            }
            let previous = current;
            current = devices.current().ok_or(UNAVAILABLE)?;
            if current.uid != target.uid {
                return Err(CHANGED.into());
            }
            *original = (!restore).then_some(previous.uid);
        }
        Ok(Status {
            current: current.id,
            selected: current.uid == MIC_UID,
            name: current.name,
            restore: original
                .as_deref()
                .and_then(|uid| devices.find(uid))
                .map(|d| d.name),
        })
    }
}

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

impl Address {
    fn new(selector: [u8; 4], scope: [u8; 4]) -> Self {
        Self {
            selector: u32::from_be_bytes(selector),
            scope: u32::from_be_bytes(scope),
            element: 0,
        }
    }
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        id: u32,
        address: &Address,
        qualifier_bytes: u32,
        qualifier: *const c_void,
        size: &mut u32,
        out: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        id: u32,
        address: &Address,
        qualifier_bytes: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> i32;
}

struct Hardware;

impl Hardware {
    fn number(id: u32, selector: [u8; 4], scope: [u8; 4], uid: Option<&CFString>) -> Option<u32> {
        let address = Address::new(selector, scope);
        let mut out = 0u32;
        let mut n = 4;
        let value: CFStringRef = uid.map_or(ptr::null(), |s| s.as_concrete_TypeRef());
        let (size, q) = if uid.is_some() {
            (
                size_of::<CFStringRef>() as u32,
                ptr::from_ref(&value).cast(),
            )
        } else {
            (0, ptr::null())
        };
        // SAFETY: all number selectors below return a single UInt32. The optional
        // UID qualifier remains alive for this synchronous Core Audio lookup.
        let result = unsafe {
            AudioObjectGetPropertyData(
                id,
                &address,
                size,
                q,
                &mut n,
                ptr::from_mut(&mut out).cast(),
            )
        };
        (result == 0 && n == 4 && out != 0).then_some(out)
    }
    fn text(id: u32, selector: [u8; 4]) -> Option<String> {
        let address = Address::new(selector, *b"glob");
        let mut out: CFStringRef = ptr::null();
        let mut n = size_of::<CFStringRef>() as u32;
        // SAFETY: device UID and name return owned CFString references to
        // be released once. Size and status are checked before wrapping.
        unsafe {
            if AudioObjectGetPropertyData(
                id,
                &address,
                0,
                ptr::null(),
                &mut n,
                ptr::from_mut(&mut out).cast(),
            ) != 0
                || n as usize != size_of::<CFStringRef>()
                || out.is_null()
            {
                return None;
            }
            Some(CFString::wrap_under_create_rule(out).to_string())
        }
    }
    fn item(id: u32) -> Option<Item> {
        Some(Item {
            id,
            uid: Self::text(id, *b"uid ")?,
            name: Self::text(id, *b"lnam").unwrap_or_else(|| "Mac microphone".into()),
        })
    }
}

impl Devices for Hardware {
    fn current(&self) -> Option<Item> {
        Self::item(Self::number(SYSTEM, INPUT, *b"glob", None)?)
    }
    fn find(&self, uid: &str) -> Option<Item> {
        let key = CFString::new(uid);
        let id = Self::number(SYSTEM, *b"uidd", *b"glob", Some(&key))?;
        Self::number(id, *b"livn", *b"glob", None)?;
        Self::number(id, *b"dflt", *b"inpt", None)?;
        Self::item(id).filter(|x| x.uid == uid)
    }
    fn choose(&self, item: &Item) -> bool {
        let address = Address::new(INPUT, *b"glob");
        // SAFETY: the only writable selector is the Mac's default input.
        // The value is a hardware ID just resolved by its stable UID above.
        let result = unsafe {
            AudioObjectSetPropertyData(
                SYSTEM,
                &address,
                0,
                ptr::null(),
                4,
                ptr::from_ref(&item.id).cast(),
            )
        };
        if result != 0 {
            return false;
        }
        for _ in 0..20 {
            if Self::number(SYSTEM, INPUT, *b"glob", None) == Some(item.id) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct Fake {
        input: RefCell<Item>,
        original_connected: Cell<bool>,
        writes: RefCell<Vec<String>>,
    }
    fn item(id: u32, uid: &str) -> Item {
        Item {
            id,
            uid: uid.into(),
            name: format!("Mic {id}"),
        }
    }
    impl Default for Fake {
        fn default() -> Self {
            Self {
                input: RefCell::new(item(2, "desk")),
                original_connected: Cell::new(true),
                writes: RefCell::default(),
            }
        }
    }
    impl Devices for Fake {
        fn current(&self) -> Option<Item> {
            Some(self.input.borrow().clone())
        }
        fn find(&self, uid: &str) -> Option<Item> {
            match uid {
                MIC_UID => Some(item(9, MIC_UID)),
                "desk" if self.original_connected.get() => Some(item(2, "desk")),
                _ => None,
            }
        }
        fn choose(&self, target: &Item) -> bool {
            self.writes.borrow_mut().push(target.uid.clone());
            *self.input.borrow_mut() = target.clone();
            true
        }
    }

    #[test]
    fn reading_and_stale_buttons_cannot_change_the_default() {
        let c = Choice::default();
        let d = Fake::default();
        assert_eq!(c.run(&d, None).unwrap().current, 2);
        assert!(c.run(&d, Some((5, false))).is_err());
        assert!(c.run(&d, Some((2, true))).is_err());
        assert!(d.writes.borrow().is_empty());
        assert!(c.run(&d, Some((2, false))).unwrap().selected);
        assert!(c.run(&d, Some((2, false))).is_err());
        assert_eq!(c.run(&d, None).unwrap().restore.as_deref(), Some("Mic 2"));
        assert!(!c.run(&d, Some((9, true))).unwrap().selected);
        assert_eq!(*d.writes.borrow(), [MIC_UID, "desk"]);
    }

    #[test]
    fn disconnected_or_manually_changed_defaults_never_choose_another_mic() {
        let c = Choice::default();
        let d = Fake::default();
        c.run(&d, Some((2, false))).unwrap();
        d.original_connected.set(false);
        assert!(c.run(&d, None).unwrap().restore.is_none());
        assert!(c.run(&d, Some((9, true))).is_err());
        *d.input.borrow_mut() = item(3, "other");
        d.original_connected.set(true);
        assert!(c.run(&d, Some((9, true))).is_err());
        *d.input.borrow_mut() = item(9, MIC_UID);
        assert!(c.run(&d, None).unwrap().restore.is_none());
        assert_eq!(*d.writes.borrow(), [MIC_UID]);
    }

    #[test]
    #[ignore = "Read-only check on a Mac with Evani.Link Microphone already selected"]
    fn installed_default_is_recognised_without_opening_it() {
        let item = Hardware
            .find(MIC_UID)
            .expect("Evani.Link Microphone installed");
        let s = Choice::default().status().unwrap();
        assert!(s.selected);
        assert_eq!(s.current, item.id);
        assert_eq!(s.name, "Evani.Link Microphone");
        assert_eq!(s.restore, None);
    }
}
