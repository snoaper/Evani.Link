//! Test stand-ins: a source the test feeds, a sink that records, a clipboard in
//! memory. Nothing here touches the real mouse, keyboard or clipboard.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::*;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the test sees of a [`SyntheticSource`].
#[derive(Debug, Default)]
pub struct SourceLog {
    pub desk_keyboard: bool,
    pub local_motion: u32,
    pub hardware_left: Option<bool>,
    pub accessibility: Option<bool>,
    pub permission_requests: usize,
    pub attempts: usize,
    pub started: bool,
    pub parked: bool,
    pub grab: Option<Grab>,
    pub grabs: Vec<Option<Grab>>,
    pub warps: Vec<(i32, i32)>,
    pub pointer: (i32, i32),
    /// The hotkeys the service asked to keep from the app in front.
    pub swallow: Vec<crate::hotkey::Hotkey>,
    /// The keyboard shortcuts this computer's system would have read from the
    /// keys capture let through (and the mask keys it pressed): whether Alt+Shift
    /// switched the input language, Alt opened the menu bar ...
    pub system: crate::hotkey::ShortcutModel,
    /// Every key the system saw, in order (`Key::MASK` for the mask key).
    pub seen: Vec<(Key, bool)>,
    /// Keys physically held on this test keyboard.
    pub physical: Vec<Key>,
    filter: crate::hotkey::SwitchFilter,
    pass_up: Vec<Key>,
}

/// A capture source fed by the test.
#[derive(Clone)]
pub struct SyntheticSource {
    screens: Screens,
    /// "A window is being moved or resized" (the Snap gate's answer).
    pub moving: Arc<std::sync::atomic::AtomicBool>,
    out: Arc<Mutex<Option<mpsc::UnboundedSender<Captured>>>>,
    pub log: Arc<Mutex<SourceLog>>,
}

impl SyntheticSource {
    pub fn new(screens: Screens) -> SyntheticSource {
        SyntheticSource {
            screens,
            moving: Arc::default(),
            out: Arc::new(Mutex::new(None)),
            log: Arc::new(Mutex::new(SourceLog::default())),
        }
    }

    /// Feeds one event, as the hook would. False when capture isn't running.
    /// Keys go through the same switch filter as Windows' hook, and what the
    /// system would see of them goes into [`SourceLog::system`].
    pub fn feed(&self, mut ev: Captured) -> bool {
        if let Captured::Move { pos, .. } = ev {
            let mut l = lock(&self.log);
            if l.grab.is_none() {
                l.parked = false;
                l.pointer = self.screens.clamp(pos.0, pos.1);
            }
        }
        if let Captured::Key { key, down } = ev {
            let mut l = lock(&self.log);
            let mods = crate::hotkey::Mods::of(l.physical.iter().copied());
            if down {
                if !l.physical.contains(&key) {
                    l.physical.push(key);
                }
            } else {
                l.physical.retain(|k| *k != key);
            }
            use crate::hotkey::KeyVerdict;
            let verdict = if l.desk_keyboard && l.parked && l.grab.is_none() {
                ev = Captured::DeskKey { key, down };
                KeyVerdict::Swallow
            } else if l.grab.is_some() {
                match l.pass_up.iter().position(|k| *k == key) {
                    Some(i) if !down => {
                        l.pass_up.remove(i);
                        KeyVerdict::Pass
                    }
                    _ => KeyVerdict::Swallow,
                }
            } else {
                l.filter.on_key(key, down, mods)
            };
            match verdict {
                KeyVerdict::Pass => {
                    l.system.key(key, down);
                    l.seen.push((key, down));
                }
                KeyVerdict::Swallow => {}
                KeyVerdict::SwallowAndMask => {
                    l.system.mask();
                    l.seen.push((Key::MASK, true));
                    l.seen.push((Key::MASK, false));
                }
            }
        }
        lock(&self.out)
            .as_ref()
            .is_some_and(|tx| tx.send(ev).is_ok())
    }

    /// A move by (dx, dy) from where the pointer is: while grabbed, the pin stays;
    /// otherwise the position moves (past the edge, as a raw hook reports it).
    pub fn move_by(&self, dx: i32, dy: i32) -> bool {
        let (pos, grabbed) = {
            let l = lock(&self.log);
            match &l.grab {
                Some(g) => ((g.pin.0 + dx, g.pin.1 + dy), true),
                None => ((l.pointer.0 + dx, l.pointer.1 + dy), false),
            }
        };
        let _ = grabbed;
        self.feed(Captured::Move {
            pos,
            delta: Some((dx, dy)),
        })
    }

    pub fn key(&self, key: Key, down: bool) -> bool {
        self.feed(Captured::Key { key, down })
    }

    pub fn grabbed(&self) -> bool {
        lock(&self.log).grab.is_some()
    }

    pub fn pointer(&self) -> (i32, i32) {
        lock(&self.log).pointer
    }

    pub fn running(&self) -> bool {
        lock(&self.out).is_some()
    }
}

impl InputSource for SyntheticSource {
    fn desk_keyboard(&self, enabled: bool) {
        lock(&self.log).desk_keyboard = enabled;
    }
    fn local_motion(&self) -> u32 {
        lock(&self.log).local_motion
    }
    fn hardware_left(&self) -> Option<bool> {
        lock(&self.log).hardware_left
    }
    fn accessibility_trusted(&self) -> Option<bool> {
        lock(&self.log).accessibility
    }
    fn request_accessibility(&self) {
        lock(&self.log).permission_requests += 1;
    }
    fn start(&self, out: mpsc::UnboundedSender<Captured>) -> Result<(), SourceError> {
        {
            let mut l = lock(&self.log);
            l.attempts += 1;
            if l.accessibility == Some(false) {
                return Err(SourceError::NeedsPermission);
            }
        }
        *lock(&self.out) = Some(out);
        lock(&self.log).started = true;
        Ok(())
    }

    fn stop(&self) {
        self.desk_keyboard(false);
        *lock(&self.out) = None;
    }

    fn set_grab(&self, grab: Option<Grab>) {
        let mut l = lock(&self.log);
        if let Some(g) = &grab {
            l.pointer = g.pin;
            l.pass_up = g.pass_up.clone();
            l.filter.grabbed();
        } else {
            l.pass_up.clear();
        }
        l.grab = grab.clone();
        l.grabs.push(grab);
    }

    fn park(&self, parked: bool) {
        lock(&self.log).parked = parked;
    }
    fn parked(&self) -> bool {
        lock(&self.log).parked
    }

    fn warp(&self, x: i32, y: i32) {
        let mut l = lock(&self.log);
        l.pointer = (x, y);
        l.warps.push((x, y));
    }

    fn screens(&self) -> Screens {
        self.screens.clone()
    }

    fn moving_window(&self) -> bool {
        self.moving.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn set_swallow(&self, keys: Vec<crate::hotkey::Hotkey>) {
        let mut l = lock(&self.log);
        l.filter.set(keys.clone());
        l.swallow = keys;
    }
}

/// One injected event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Injected {
    Key(Key, bool),
    Button(Button, bool),
    Move(i32, i32),
    Wheel(i32, i32),
    Warp(i32, i32),
}

/// A button injected (up or down) and where the pointer was at that moment.
pub type ButtonSpot = (Button, bool, (i32, i32));

/// A sink that records what it was asked to inject and keeps a pretend pointer.
///
/// Like Windows, it drops what it is asked to inject while [`RecordingSink::set_blocked`]
/// says a screen is in the way (into [`RecordingSink::dropped`]), so a test sees
/// what really reached the desktop.
#[derive(Clone)]
pub struct RecordingSink {
    screens: Screens,
    pub events: Arc<Mutex<Vec<Injected>>>,
    /// What was asked for while blocked, and thrown away.
    pub dropped: Arc<Mutex<Vec<Injected>>>,
    pointer: Arc<Mutex<(i32, i32)>>,
    blocked: Arc<Mutex<Option<Blocked>>>,
    desk: Arc<Mutex<Desk>>,
    /// Pressing this key panics (a fault inside the injecting code, for tests).
    panic_on: Arc<Mutex<Option<Key>>>,
    /// How long each pointer move takes to inject (a busy computer, for tests).
    move_cost: Arc<Mutex<std::time::Duration>>,
    /// Each button injected, with where the pointer was at that moment.
    pub button_spots: Arc<Mutex<Vec<ButtonSpot>>>,
}

impl RecordingSink {
    pub fn new(screens: Screens) -> RecordingSink {
        RecordingSink {
            screens,
            events: Arc::new(Mutex::new(Vec::new())),
            dropped: Arc::new(Mutex::new(Vec::new())),
            pointer: Arc::new(Mutex::new((0, 0))),
            blocked: Arc::new(Mutex::new(None)),
            desk: Arc::new(Mutex::new(Desk::Normal)),
            panic_on: Arc::new(Mutex::new(None)),
            move_cost: Arc::new(Mutex::new(std::time::Duration::ZERO)),
            button_spots: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// From now on each pointer move takes this long to inject (as on a busy computer).
    pub fn set_move_cost(&self, d: std::time::Duration) {
        *lock(&self.move_cost) = d;
    }

    /// From now on, pressing `key` panics (`None`: nothing does).
    pub fn panic_on_press(&self, key: Option<Key>) {
        *lock(&self.panic_on) = key;
    }

    /// Which screen gets the input (a prompt, the lock screen, the desktop).
    pub fn set_desk(&self, d: Desk) {
        *lock(&self.desk) = d;
    }

    pub fn dropped(&self) -> Vec<Injected> {
        lock(&self.dropped).clone()
    }

    fn push(&self, e: Injected) {
        let blocked = *lock(&self.blocked);
        if blocked.is_some()
            && (blocked != Some(Blocked::SecureInput) || matches!(e, Injected::Key(..)))
        {
            lock(&self.dropped).push(e);
        } else {
            lock(&self.events).push(e);
        }
    }

    pub fn take(&self) -> Vec<Injected> {
        std::mem::take(&mut *lock(&self.events))
    }

    pub fn events(&self) -> Vec<Injected> {
        lock(&self.events).clone()
    }

    pub fn set_blocked(&self, b: Option<Blocked>) {
        *lock(&self.blocked) = b;
    }

    pub fn pointer(&self) -> (i32, i32) {
        *lock(&self.pointer)
    }

    /// Keys pressed and not released yet.
    pub fn held_keys(&self) -> Vec<Key> {
        let mut held = Vec::new();
        for e in lock(&self.events).iter() {
            match e {
                Injected::Key(k, true) if !held.contains(k) => held.push(*k),
                Injected::Key(k, false) => held.retain(|h| h != k),
                _ => {}
            }
        }
        held
    }
}

impl InputSink for RecordingSink {
    fn key(&self, key: Key, down: bool) {
        if down && *lock(&self.panic_on) == Some(key) {
            panic!("forced fault pressing {key:?}");
        }
        self.push(Injected::Key(key, down));
    }
    fn button(&self, button: Button, down: bool) {
        let at = *lock(&self.pointer);
        lock(&self.button_spots).push((button, down, at));
        self.push(Injected::Button(button, down));
    }
    fn move_by(&self, dx: i32, dy: i32) {
        let cost = *lock(&self.move_cost);
        if !cost.is_zero() {
            std::thread::sleep(cost);
        }
        {
            let mut p = lock(&self.pointer);
            *p = self.screens.clamp(p.0 + dx, p.1 + dy);
        }
        self.push(Injected::Move(dx, dy));
    }
    fn wheel(&self, dx: i32, dy: i32) {
        self.push(Injected::Wheel(dx, dy));
    }
    fn warp(&self, x: i32, y: i32) {
        *lock(&self.pointer) = (x, y);
        self.push(Injected::Warp(x, y));
    }
    fn desk(&self) -> Desk {
        *lock(&self.desk)
    }
    fn cursor(&self) -> Option<(i32, i32)> {
        Some(*lock(&self.pointer))
    }
    fn screens(&self) -> Screens {
        self.screens.clone()
    }
    fn blocked(&self) -> Option<Blocked> {
        *lock(&self.blocked)
    }
}

/// A clipboard in memory. The test "copies" with [`MemoryClipboard::copy`].
#[derive(Clone, Default)]
pub struct MemoryClipboard {
    inner: Arc<Mutex<MemoryClip>>,
    pub writes: Arc<Mutex<Vec<ClipContent>>>,
    /// Tell of every change at once, like Windows' listener (else it is polled).
    pub listens: Arc<std::sync::atomic::AtomicBool>,
    /// Take copied files as a promise, like Windows (else they are staged).
    pub takes_promises: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Default)]
struct MemoryClip {
    count: u64,
    content: Option<ClipContent>,
    /// What is there now was put there by this computer itself (the mark).
    ours: bool,
    /// Something no computer carries was copied, with the sentence about it.
    unknown: Option<String>,
    promise: Option<Arc<FilePromise>>,
    wake: Option<ClipWake>,
}

impl MemoryClipboard {
    fn changed(&self, f: impl FnOnce(&mut MemoryClip)) {
        let wake = {
            let mut i = lock(&self.inner);
            i.count += 1;
            i.content = None;
            i.ours = false;
            i.unknown = None;
            i.promise = None;
            f(&mut i);
            i.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }

    /// The user copied something.
    pub fn copy(&self, c: ClipContent) {
        self.changed(|i| i.content = Some(c));
    }

    /// The user copied something no computer carries (a kind of its own).
    pub fn copy_unknown(&self, why: &str) {
        self.changed(|i| i.unknown = Some(why.to_string()));
    }

    pub fn content(&self) -> Option<ClipContent> {
        lock(&self.inner).content.clone()
    }

    /// The files promised on this clipboard now.
    pub fn promised(&self) -> Option<Arc<FilePromise>> {
        lock(&self.inner).promise.clone()
    }

    /// Pastes the promised files into `dest` the way a program does: every file
    /// read through the link to its end. Blocking.
    pub fn paste_promise_into(&self, dest: &std::path::Path) -> Result<(u32, u64), String> {
        use crate::drag::{READ_HARD, READ_IDLE};
        let p = self.promised().ok_or("no files are promised here")?;
        p.used.store(true, std::sync::atomic::Ordering::SeqCst);
        let (mut files, mut bytes) = (0u32, 0u64);
        for (i, it) in p.list.items.iter().enumerate() {
            let to = it.path.iter().fold(dest.to_path_buf(), |d, c| d.join(c));
            if it.folder {
                std::fs::create_dir_all(&to).map_err(|e| e.to_string())?;
                continue;
            }
            let pipe = (p.open)(i as u32, 0);
            let mut out = std::fs::File::create(&to).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                match pipe.read_full(&mut buf, READ_IDLE, READ_HARD) {
                    Ok(0) => break,
                    Ok(n) => {
                        std::io::Write::write_all(&mut out, &buf[..n])
                            .map_err(|e| e.to_string())?;
                        bytes += n as u64;
                    }
                    Err(e) => {
                        drop(out);
                        let _ = std::fs::remove_file(&to);
                        return Err(e.to_string());
                    }
                }
            }
            files += 1;
        }
        Ok((files, bytes))
    }
}

impl ClipboardStore for MemoryClipboard {
    fn change_count(&self) -> u64 {
        lock(&self.inner).count
    }
    fn read(&self) -> ClipRead {
        let i = lock(&self.inner);
        if i.ours {
            return ClipRead::Ours;
        }
        match &i.content {
            Some(c) => ClipRead::Content(c.clone()),
            None => ClipRead::Nothing(i.unknown.clone()),
        }
    }
    fn write(&self, content: &ClipContent) -> Result<(), String> {
        lock(&self.writes).push(content.clone());
        self.changed(|i| {
            i.content = Some(content.clone());
            i.ours = true;
        });
        Ok(())
    }
    fn watch(&self, wake: ClipWake) -> bool {
        if !self.listens.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        lock(&self.inner).wake = Some(wake);
        true
    }
    fn unwatch(&self) {
        lock(&self.inner).wake = None;
    }
    fn is_ours(&self) -> bool {
        lock(&self.inner).ours
    }
    fn promises(&self) -> bool {
        self.takes_promises
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    fn promise(&self, files: FilePromise) -> Result<(), String> {
        if !self.promises() {
            return Err("no promises here".into());
        }
        self.changed(|i| {
            i.promise = Some(Arc::new(files));
            i.ours = true;
        });
        Ok(())
    }
}

/// Capture on a system without support: it always says so.
pub struct Unsupported;

impl InputSource for Unsupported {
    fn start(&self, _out: mpsc::UnboundedSender<Captured>) -> Result<(), SourceError> {
        Err(SourceError::Unsupported)
    }
    fn stop(&self) {}
    fn set_grab(&self, _grab: Option<Grab>) {}
    fn warp(&self, _x: i32, _y: i32) {}
    fn screens(&self) -> Screens {
        Screens::single(1920, 1080)
    }
}

/// File drags for tests: the catcher hands out what the test put there, and a
/// started drop waits for the test to drop it (reading every file through the
/// link like the copying program would) or cancel it.
#[derive(Clone, Default)]
pub struct SyntheticDrag {
    pub direct: Arc<std::sync::atomic::AtomicBool>,
    pub website: Arc<Mutex<Option<String>>>,
    pub website_badge: Arc<Mutex<Option<String>>>,
    pub opened: Arc<Mutex<Vec<String>>>,
    /// What the next catch finds (taken by it).
    pub next_catch: Arc<Mutex<Option<Vec<std::path::PathBuf>>>>,
    /// The left button, as `left_down` reports it.
    pub left: Arc<std::sync::atomic::AtomicBool>,
    pub catches: Arc<std::sync::atomic::AtomicUsize>,
    started: Arc<Mutex<Option<crate::drag::DropStart>>>,
    pub starts: Arc<std::sync::atomic::AtomicUsize>,
}

impl SyntheticDrag {
    fn take_start(&self) -> Option<crate::drag::DropStart> {
        lock(&self.started).take()
    }

    /// The list of the drag waiting to be dropped.
    pub fn pending(&self) -> Option<crate::proto::DragList> {
        lock(&self.started).as_ref().map(|s| s.list.clone())
    }

    /// The native press has happened but the service notification is delayed.
    pub fn press_before_notification(&self) -> bool {
        let g = lock(&self.started);
        let Some(s) = g.as_ref() else {
            return false;
        };
        s.token.set_dragging();
        true
    }

    /// The drag loop starts (the button goes down here).
    pub fn press(&self) -> bool {
        let g = lock(&self.started);
        let Some(s) = g.as_ref() else { return false };
        s.token.set_dragging();
        (s.events)(crate::drag::DropEvent::Pressed);
        true
    }

    /// Whether the waiting drag was cancelled (and if so, ends it as cancelled).
    pub fn cancelled(&self) -> bool {
        let cancelled = lock(&self.started)
            .as_ref()
            .is_some_and(|s| s.token.cancelled());
        if cancelled && let Some(s) = self.take_start() {
            s.token.set_done();
            (s.events)(crate::drag::DropEvent::Ended(
                crate::proto::DragOutcome::Cancelled,
            ));
        }
        cancelled
    }

    /// Drops into `dest` and copies every file there the way the copying program
    /// does: one stream per file, read to its end. A failed copy removes its
    /// partial file, as the program does. Blocking.
    pub fn drop_into(&self, dest: &std::path::Path) -> Result<(u32, u64), String> {
        use crate::drag::DropEvent;
        use crate::proto::DragOutcome;
        let s = self.take_start().ok_or("nothing to drop")?;
        s.token.set_dropped();
        (s.events)(DropEvent::Dropped);
        let result = Self::copy_all(&s, dest, false);
        s.token.set_done();
        let outcome = match &result {
            Ok((files, bytes)) => DragOutcome::Copied {
                files: *files,
                bytes: *bytes,
            },
            Err(e) => DragOutcome::Failed(e.clone()),
        };
        (s.events)(DropEvent::Ended(outcome));
        result
    }

    /// Reads every file of the drag through the link into `dest`. With
    /// `free_names`, a dragged item whose name is taken there gets "name (2)".
    fn copy_all(
        s: &crate::drag::DropStart,
        dest: &std::path::Path,
        free_names: bool,
    ) -> Result<(u32, u64), String> {
        use crate::drag::{READ_HARD, READ_IDLE};
        let mut tops: std::collections::HashMap<String, String> = Default::default();
        let (mut files, mut bytes) = (0u32, 0u64);
        for (i, it) in s.list.items.iter().enumerate() {
            let mut path = it.path.clone();
            if free_names && let Some(top) = path.first_mut() {
                let free = tops.entry(top.clone()).or_insert_with(|| {
                    crate::clip::free_name(dest, top)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| top.clone())
                });
                *top = free.clone();
            }
            let to = path.iter().fold(dest.to_path_buf(), |p, c| p.join(c));
            if it.folder {
                let _ = std::fs::create_dir_all(&to);
                continue;
            }
            let pipe = (s.open)(i as u32, 0);
            let mut out = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match pipe.read_full(&mut buf, READ_IDLE, READ_HARD) {
                    Ok(0) => break,
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(e) => {
                        let _ = std::fs::remove_file(&to);
                        return Err(e.to_string());
                    }
                }
            }
            std::fs::write(&to, &out).map_err(|e| e.to_string())?;
            files += 1;
            bytes += out.len() as u64;
        }
        Ok((files, bytes))
    }

    /// Let go where nothing takes files: they go to this computer's Downloads
    /// folder (the owner's rule), under names that are free there, when the
    /// service gave one; else nothing is copied. Blocking.
    pub fn drop_nowhere(&self) -> crate::proto::DragOutcome {
        use crate::drag::DropEvent;
        use crate::proto::DragOutcome;
        let Some(s) = self.take_start() else {
            return DragOutcome::NotTaken;
        };
        let outcome = match s.downloads.clone() {
            None => DragOutcome::NotTaken,
            Some(dir) => {
                s.token.set_dropped();
                (s.events)(DropEvent::Dropped);
                let _ = std::fs::create_dir_all(&dir);
                match Self::copy_all(&s, &dir, true) {
                    Ok((files, bytes)) => DragOutcome::Downloads { files, bytes },
                    Err(e) => DragOutcome::Failed(e),
                }
            }
        };
        s.token.set_done();
        (s.events)(DropEvent::Ended(outcome.clone()));
        outcome
    }

    /// Hands the waiting drag to the test, to drive it by hand (open a file,
    /// read part of it, then lose the link).
    pub fn take_drop(&self) -> Option<crate::drag::DropStart> {
        self.take_start()
    }
}

impl crate::drag::FileDrag for SyntheticDrag {
    fn tab_drag(&self) -> bool {
        lock(&self.website).is_some()
    }
    fn preview_website(&self, host: &str) -> Option<Box<dyn Send + Sync>> {
        struct Badge(Arc<Mutex<Option<String>>>);
        impl Drop for Badge {
            fn drop(&mut self) {
                lock(&self.0).take();
            }
        }
        *lock(&self.website_badge) = Some(host.to_owned());
        Some(Box::new(Badge(self.website_badge.clone())))
    }
    fn pointer_drop(&self) -> bool {
        self.direct.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn open_website(&self, address: &str) -> bool {
        lock(&self.opened).push(address.to_owned());
        true
    }
    fn supported(&self) -> bool {
        true
    }
    fn left_down(&self) -> bool {
        self.left.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn catch(
        &self,
        _at: (i32, i32),
        _wait: std::time::Duration,
        _spool: &std::path::Path,
    ) -> crate::drag::Catch {
        self.catches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(site) = lock(&self.website).take() {
            return crate::drag::Catch::Website(site);
        }
        match lock(&self.next_catch).take() {
            Some(paths) => crate::drag::Catch::Files(paths),
            None => crate::drag::Catch::Nothing,
        }
    }
    fn icon(&self, _path: &std::path::Path) -> Option<(u32, u32, Vec<u8>)> {
        Some((2, 2, vec![255; 16]))
    }
    fn start(&self, start: crate::drag::DropStart) -> Result<(), String> {
        self.starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(old) = lock(&self.started).replace(start) {
            old.token.cancel_all();
        }
        Ok(())
    }
}
