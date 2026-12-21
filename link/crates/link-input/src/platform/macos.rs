//! macOS: capture with a `CGEventTap`, injection with `CGEvent` posts (Servo's
//! core-graphics bindings). The native guard is exercised on Apple silicon CI.
//!
//! - The tap needs the Accessibility permission. It is asked for only when the
//!   owner turns sharing on. A watchdog looks every 500 ms; if the permission is
//!   taken away while the tap runs (which can freeze all input on some systems),
//!   it tears the tap down at once and reports [`Captured::Lost`].
//! - The system disables a tap that answers too slowly; the tap turns itself back
//!   on when told so.
//! - When sending to another computer, only the physical deltas travel.
//!   The native cursor guard also handles a background app losing
//!   disassociation after the session tap has already filtered a move.
//! - Events this computer posts carry [`INJECTED_MARK`] in their user-data field;
//!   the tap passes them on.
//! - Locks and missing permissions stop control. In a normal unlocked
//!   app using Secure Keyboard Entry only mouse control is available.
//! - Lag (0.6.10, a tester's Mac and PC): a cursor warp makes macOS ignore the
//!   Mac's own mouse for about a quarter of a second unless the mouse is attached
//!   to the cursor again straight after, so every warp here is followed by that
//!   (unless the pointer is held for another computer), and the suppression
//!   interval is set to zero. Injecting no longer asks the window server on every
//!   move where the pointer is, which displays there are and whether the screen
//!   is locked: the position injected last is remembered (moved by something else
//!   meanwhile, such as an app that re-centres the pointer, the next move starts
//!   from Link's own track, as in other shared-mouse tools), the displays for
//!   250 ms, the lock and permission state for 200 ms for moves only (key presses,
//!   clicks and entries ask live). The tap's thread runs at the user-interactive
//!   priority, and while the shared mouse is in use (and 10 s after) the process
//!   holds a latency-critical activity, so App Nap and timer coalescing can't slow
//!   input down.

use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use core_foundation::{
    base::TCFType,
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    runloop::{CFRunLoop, kCFRunLoopCommonModes},
    string::{CFString, CFStringRef},
};
use core_graphics::{
    display::CGDisplay,
    event::{
        CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions,
        CGEventTapPlacement, CGEventType, CGMouseButton, CallbackResult, EventField,
        ScrollEventUnit,
    },
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::CGPoint,
};
use tokio::sync::mpsc;

use super::*;
use crate::keys::{from_mac, to_mac};
use crate::layout::{Monitor, Rect};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn el_hardware_left() -> bool;
    fn el_regular_app_on_console() -> bool;
    fn el_tab_button(down: bool, x: i32, y: i32);
    fn el_park(hide: bool);
    fn el_cursor_hold(x: i32, y: i32);
    fn el_cursor_return(land: bool, x: i32, y: i32);
    fn el_pointer_warp(x: i32, y: i32);
    fn el_cursor_visibility() -> i32;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

unsafe extern "C" {
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
}

/// Sets the quiet time after this program's warps and posts to zero. The call
/// (`CGSetLocalEventsSuppressionInterval`) is deprecated, so it is looked up at
/// run time: were a later macOS to drop it, the program still starts.
fn no_quiet_time() {
    // `RTLD_DEFAULT` on macOS: ((void *)-2).
    let any = std::ptr::without_provenance_mut::<c_void>(usize::MAX - 1);
    // SAFETY: a NUL-terminated name; the symbol, when found, has the documented
    // signature `CGError (CFTimeInterval)`.
    unsafe {
        let f = dlsym(any, c"CGSetLocalEventsSuppressionInterval".as_ptr());
        if !f.is_null() {
            let f = std::mem::transmute::<*mut c_void, extern "C" fn(f64) -> i32>(f);
            f(0.0);
        }
    }
}

/// `QOS_CLASS_USER_INTERACTIVE` (sys/qos.h).
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
/// `NSActivityUserInitiatedAllowingIdleSystemSleep | NSActivityLatencyCritical`.
const ACTIVITY_OPTIONS: u64 = (0x00FF_FFFF & !(1u64 << 20)) | 0xFF_0000_0000;

// A former receiver wakes on its own first physical movement. It never
// uses the active sender's position guard.
static PARKED: AtomicBool = AtomicBool::new(false);

fn release_hold(s: &TapShared, landing: Option<(i32, i32)>) {
    let _owner = s.ownership.lock().unwrap_or_else(|e| e.into_inner());
    let (x, y) = landing.unwrap_or_default();
    // SAFETY: invalidate the position guard, restore local motion, place
    // the cursor and reveal it, all before physical events pass through.
    unsafe { el_cursor_return(landing.is_some(), x, y) };
    s.grabbing.store(false, Ordering::Release);
    s.pass_up.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn warp_to(x: i32, y: i32) {
    // SAFETY: the guard rejects unrelated warps while this Mac is sending.
    unsafe { el_pointer_warp(x, y) };
}

/// The latency-critical activity while the shared mouse is in use (the raw
/// `Retained` pointer) and when it was last used.
static NAP: Mutex<Option<(usize, Instant)>> = Mutex::new(None);
/// The activity ends after this long without use.
const IN_USE_IDLE: Duration = Duration::from_secs(10);

/// The shared mouse or keyboard is in use here (this Mac controls another
/// computer, or is controlled): keeps App Nap and timer coalescing off this
/// process until [`IN_USE_IDLE`] passes without use.
fn in_use() {
    let mut nap = NAP.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, last)) = nap.as_mut() {
        *last = Instant::now();
        return;
    }
    let Some(activity) = begin_activity() else {
        return;
    };
    *nap = Some((
        objc2::rc::Retained::into_raw(activity) as usize,
        Instant::now(),
    ));
    drop(nap);
    let watcher = std::thread::Builder::new()
        .name("evani-input-nap".into())
        .spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(2));
                if end_nap_if(|last| last.elapsed() >= IN_USE_IDLE) {
                    return;
                }
            }
        });
    if watcher.is_err() {
        end_nap_if(|_| true);
    }
}

/// Ends the activity when `idle` says so (or when there is none); true when
/// none is held any more.
fn end_nap_if(idle: impl Fn(Instant) -> bool) -> bool {
    let mut nap = NAP.lock().unwrap_or_else(|p| p.into_inner());
    match *nap {
        None => true,
        Some((raw, last)) if idle(last) => {
            *nap = None;
            // SAFETY: the pointer `in_use` took from the `Retained` the activity
            // came in, given back exactly once (the slot is emptied above).
            if let Some(a) =
                unsafe { objc2::rc::Retained::from_raw(raw as *mut objc2::runtime::AnyObject) }
            {
                end_activity(a);
            }
            true
        }
        Some(_) => false,
    }
}

/// Keeps App Nap and timer coalescing off this process. Ended with
/// [`end_activity`].
fn begin_activity() -> Option<objc2::rc::Retained<objc2::runtime::AnyObject>> {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: documented Foundation calls with valid arguments; the reason is a
        // NUL-terminated static string.
        unsafe {
            let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
            if info.is_null() {
                return None;
            }
            let reason: *mut AnyObject = msg_send![
                class!(NSString),
                stringWithUTF8String: c"Evani.Link shared keyboard and mouse".as_ptr()
            ];
            if reason.is_null() {
                return None;
            }
            let activity: Option<Retained<AnyObject>> = msg_send![
                info,
                beginActivityWithOptions: ACTIVITY_OPTIONS,
                reason: reason
            ];
            activity
        }
    })
}

fn end_activity(activity: objc2::rc::Retained<objc2::runtime::AnyObject>) {
    use objc2::{class, msg_send, runtime::AnyObject};
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the activity `begin_activity` returned, ended once.
        unsafe {
            let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
            if !info.is_null() {
                let _: () = msg_send![info, endActivity: &*activity];
            }
        }
    });
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopStop(rl: *mut c_void);
}

const PERMISSION_EVERY: Duration = Duration::from_millis(500);

fn trusted() -> bool {
    // SAFETY: plain call.
    unsafe { AXIsProcessTrusted() }
}

/// Asks macOS to show its Accessibility prompt (only when sharing is turned on).
fn ask_for_permission() -> bool {
    // SAFETY: ApplicationServices exports an immutable system CFString.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let dict =
        CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    // SAFETY: a valid dictionary for the call's duration.
    unsafe { AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef()) }
}

fn screen_locked() -> bool {
    // SAFETY: the dictionary is ours (Copy rule) and wrapped to be released.
    unsafe {
        let d = CGSessionCopyCurrentDictionary();
        if d.is_null() {
            return false;
        }
        let dict: CFDictionary = CFDictionary::wrap_under_create_rule(d);
        let key = CFString::new("CGSSessionScreenIsLocked");
        dict.find(key.as_CFTypeRef()).is_some()
    }
}

/// Every display, in points (scale 1: macOS coordinates are already points).
pub fn screens() -> Screens {
    let ids = CGDisplay::active_displays().unwrap_or_default();
    let monitors: Vec<Monitor> = ids
        .into_iter()
        .map(|id| {
            let b = CGDisplay::new(id).bounds();
            Monitor {
                rect: Rect::new(
                    b.origin.x.round() as i32,
                    b.origin.y.round() as i32,
                    b.size.width.round() as i32,
                    b.size.height.round() as i32,
                ),
                scale: 1.0,
            }
        })
        .collect();
    if monitors.is_empty() {
        Screens::single(1440, 900)
    } else {
        Screens { monitors }
    }
}

fn source() -> Option<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()
}

fn pointer() -> Option<(i32, i32)> {
    let e = CGEvent::new(source()?).ok()?;
    let p = e.location();
    Some((p.x.round() as i32, p.y.round() as i32))
}

// A HID filter can suppress the corresponding session event. Keep both
// halves of every click together on the session tap, including during a
// browser drag. Only movement must be stopped before the local cursor moves.
const EARLY_MOTION: [CGEventType; 4] = [
    CGEventType::MouseMoved,
    CGEventType::LeftMouseDragged,
    CGEventType::RightMouseDragged,
    CGEventType::OtherMouseDragged,
];

fn session_events() -> Vec<CGEventType> {
    let mut events = EARLY_MOTION.to_vec();
    events.extend([
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::ScrollWheel,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ]);
    events
}

/// Shared between the tap callback and the service side.
struct TapShared {
    desk_keyboard: AtomicBool,
    local_motion: AtomicU32,
    ownership: Mutex<()>,
    grabbing: AtomicBool,
    pin_x: AtomicI32,
    pin_y: AtomicI32,
    pass_up: Mutex<Vec<Key>>,
    out: Mutex<Option<mpsc::UnboundedSender<Captured>>>,
    /// The tap's mach port (to turn it back on) and the tap thread's run loop.
    port: AtomicUsize,
    run_loop: AtomicUsize,
    stop: AtomicBool,
    /// Modifier keys held (Mac key codes), to tell press from release.
    mods: Mutex<HashSet<u16>>,
}

fn emit(s: &TapShared, ev: Captured) {
    if let Some(tx) = s.out.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        let _ = tx.send(ev);
    }
}

fn modifier_flag(code: u16) -> Option<CGEventFlags> {
    Some(match code {
        0x38 | 0x3C => CGEventFlags::CGEventFlagShift,
        0x3B | 0x3E => CGEventFlags::CGEventFlagControl,
        0x3A | 0x3D => CGEventFlags::CGEventFlagAlternate,
        0x37 | 0x36 => CGEventFlags::CGEventFlagCommand,
        0x39 => CGEventFlags::CGEventFlagAlphaShift,
        _ => return None,
    })
}

fn on_event(s: &TapShared, ty: CGEventType, e: &CGEvent) -> CallbackResult {
    if matches!(
        ty,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        let port = s.port.load(Ordering::Relaxed);
        if port != 0 && !s.stop.load(Ordering::Relaxed) {
            // SAFETY: the tap's own port, alive while the tap runs.
            unsafe { CGEventTapEnable(port as *mut c_void, true) };
        }
        return CallbackResult::Keep;
    }
    let injected =
        e.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == INJECTED_MARK as i64;
    let grabbing = s.grabbing.load(Ordering::Acquire);
    if matches!(ty, CGEventType::LeftMouseDown | CGEventType::LeftMouseUp)
        && (injected || !grabbing || matches!(ty, CGEventType::LeftMouseUp))
    {
        let p = e.location();
        // SAFETY: queues coordinates only. Track a press from either physical
        // mouse, including a press injected by a paired Windows controller.
        unsafe {
            el_tab_button(
                matches!(ty, CGEventType::LeftMouseDown),
                p.x.round() as i32,
                p.y.round() as i32,
            )
        };
    }
    if injected {
        return CallbackResult::Keep;
    }
    if !grabbing
        && e.get_integer_value_field(EventField::EVENT_SOURCE_STATE_ID)
            == CGEventSourceStateID::HIDSystemState as i64
    {
        match ty {
            CGEventType::MouseMoved
            | CGEventType::LeftMouseDragged
            | CGEventType::RightMouseDragged
            | CGEventType::OtherMouseDragged
                if e.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X) != 0
                    || e.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y) != 0 =>
            {
                s.local_motion.fetch_add(1, Ordering::Relaxed);
            }
            CGEventType::LeftMouseDown
            | CGEventType::OtherMouseDown
            | CGEventType::RightMouseDown
            | CGEventType::ScrollWheel => {
                s.local_motion.fetch_add(3, Ordering::Relaxed);
            }
            _ => {}
        }
    }
    if !grabbing
        && matches!(
            ty,
            CGEventType::MouseMoved
                | CGEventType::LeftMouseDown
                | CGEventType::RightMouseDown
                | CGEventType::OtherMouseDown
                | CGEventType::ScrollWheel
        )
        && PARKED.swap(false, Ordering::AcqRel)
    {
        // SAFETY: this only reveals an idle receiver.
        unsafe { el_park(false) };
    }
    if grabbing {
        in_use();
    }
    let desk_key =
        !grabbing && PARKED.load(Ordering::Acquire) && s.desk_keyboard.load(Ordering::Acquire);
    let keep_or_drop = |grab: bool| {
        if grab {
            CallbackResult::Drop
        } else {
            CallbackResult::Keep
        }
    };
    let loc = e.location();
    let pos = (loc.x.round() as i32, loc.y.round() as i32);
    match ty {
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => {
            let dx = e.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X) as i32;
            let dy = e.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y) as i32;
            let pos = if grabbing {
                let pin = (
                    s.pin_x.load(Ordering::Relaxed),
                    s.pin_y.load(Ordering::Relaxed),
                );
                // Keep the original deltas for the peer. Neither the local
                // position nor local movement should track them. The native
                // guard independently repairs movement applied after the tap.
                e.set_location(CGPoint::new(f64::from(pin.0), f64::from(pin.1)));
                e.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, 0);
                e.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, 0);
                (pin.0.saturating_add(dx), pin.1.saturating_add(dy))
            } else {
                pos
            };
            emit(
                s,
                Captured::Move {
                    pos,
                    delta: Some((dx, dy)),
                },
            );
            keep_or_drop(grabbing)
        }
        CGEventType::LeftMouseDown
        | CGEventType::LeftMouseUp
        | CGEventType::RightMouseDown
        | CGEventType::RightMouseUp
        | CGEventType::OtherMouseDown
        | CGEventType::OtherMouseUp => {
            {
                let down = matches!(
                    ty,
                    CGEventType::LeftMouseDown
                        | CGEventType::RightMouseDown
                        | CGEventType::OtherMouseDown
                );
                let button = match ty {
                    CGEventType::LeftMouseDown | CGEventType::LeftMouseUp => Button::Left,
                    CGEventType::RightMouseDown | CGEventType::RightMouseUp => Button::Right,
                    _ => match e.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER) {
                        3 => Button::Back,
                        4 => Button::Forward,
                        _ => Button::Middle,
                    },
                };
                emit(s, Captured::Button { button, down });
            }
            keep_or_drop(grabbing)
        }
        CGEventType::ScrollWheel => {
            if grabbing {
                let dy = e.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1);
                let dx = e.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2);
                emit(
                    s,
                    Captured::Wheel {
                        dx: (dx * 120) as i32,
                        dy: (dy * 120) as i32,
                    },
                );
            }
            keep_or_drop(grabbing)
        }
        CGEventType::KeyDown | CGEventType::KeyUp => {
            let code = e.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
            let down = matches!(ty, CGEventType::KeyDown);
            let Some(key) = from_mac(code) else {
                return keep_or_drop(grabbing);
            };
            if desk_key {
                emit(s, Captured::DeskKey { key, down });
                return CallbackResult::Drop;
            }
            emit(s, Captured::Key { key, down });
            if grabbing && !down {
                let mut p = s.pass_up.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(i) = p.iter().position(|x| *x == key) {
                    p.remove(i);
                    return CallbackResult::Keep;
                }
            }
            keep_or_drop(grabbing)
        }
        CGEventType::FlagsChanged => {
            let code = e.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
            let (Some(key), Some(flag)) = (from_mac(code), modifier_flag(code)) else {
                return keep_or_drop(grabbing);
            };
            let set = e.get_flags().contains(flag);
            let down = {
                let mut m = s.mods.lock().unwrap_or_else(|p| p.into_inner());
                // Flag gone, or the same key seen down twice (a toggle): up.
                if !set || m.contains(&code) {
                    m.remove(&code);
                    false
                } else {
                    m.insert(code);
                    true
                }
            };
            if desk_key {
                emit(s, Captured::DeskKey { key, down });
                return CallbackResult::Drop;
            }
            emit(s, Captured::Key { key, down });
            keep_or_drop(grabbing)
        }
        _ => CallbackResult::Keep,
    }
}

/// Capture through an event tap.
pub struct TapSource {
    shared: Arc<TapShared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for TapSource {
    fn default() -> Self {
        Self::new()
    }
}

impl TapSource {
    pub fn new() -> TapSource {
        TapSource {
            shared: Arc::new(TapShared {
                desk_keyboard: AtomicBool::new(false),
                local_motion: AtomicU32::new(0),
                ownership: Mutex::new(()),
                grabbing: AtomicBool::new(false),
                pin_x: AtomicI32::new(0),
                pin_y: AtomicI32::new(0),
                pass_up: Mutex::new(Vec::new()),
                out: Mutex::new(None),
                port: AtomicUsize::new(0),
                run_loop: AtomicUsize::new(0),
                stop: AtomicBool::new(false),
                mods: Mutex::new(HashSet::new()),
            }),
            thread: Mutex::new(None),
        }
    }

    fn tear_down(shared: &TapShared) {
        shared.desk_keyboard.store(false, Ordering::Release);
        shared.stop.store(true, Ordering::Relaxed);
        PARKED.store(false, Ordering::Release);
        release_hold(shared, None);
        let port = shared.port.swap(0, Ordering::Relaxed);
        if port != 0 {
            // SAFETY: the tap's port; turning it off stops it filtering at once.
            unsafe { CGEventTapEnable(port as *mut c_void, false) };
        }
        let rl = shared.run_loop.swap(0, Ordering::Relaxed);
        if rl != 0 {
            // SAFETY: the tap thread's run loop; stopping is thread-safe.
            unsafe { CFRunLoopStop(rl as *mut c_void) };
        }
    }
}

impl InputSource for TapSource {
    fn desk_keyboard(&self, enabled: bool) {
        self.shared.desk_keyboard.store(enabled, Ordering::Release);
    }
    fn local_motion(&self) -> u32 {
        self.shared.local_motion.load(Ordering::Relaxed)
    }
    fn hardware_left(&self) -> Option<bool> {
        // SAFETY: read-only HID button state, never the clipboard or keyboard.
        Some(unsafe { el_hardware_left() })
    }
    fn accessibility_trusted(&self) -> Option<bool> {
        Some(trusted())
    }

    fn request_accessibility(&self) {
        if !trusted() {
            ask_for_permission();
        }
    }

    fn start(&self, out: mpsc::UnboundedSender<Captured>) -> Result<(), SourceError> {
        let mut th = self.thread.lock().unwrap_or_else(|p| p.into_inner());
        if !trusted() {
            return Err(SourceError::NeedsPermission);
        }
        if th.as_ref().is_some_and(|t| !t.is_finished()) {
            return if self.shared.stop.load(Ordering::Acquire) {
                Err(SourceError::Failed(
                    "the previous listener is closing".into(),
                ))
            } else {
                Ok(())
            };
        }
        if let Some(old) = th.take() {
            let _ = old.join();
        }
        self.shared
            .mods
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.shared.out.lock().unwrap_or_else(|p| p.into_inner()) = Some(out);
        self.shared.stop.store(false, Ordering::Relaxed);
        let shared = self.shared.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(0);
        let t = std::thread::Builder::new()
            .name("evani-input-tap".into())
            .spawn(move || {
                // SAFETY: a plain call for this thread.
                unsafe {
                    pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
                }
                no_quiet_time();
                let cb_shared = shared.clone();
                let tap = CGEventTap::new(
                    CGEventTapLocation::Session,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    session_events(),
                    move |_proxy, ty, e| on_event(&cb_shared, ty, e),
                );
                let Ok(tap) = tap else {
                    let _ = ready_tx.send(Err("the event tap couldn't be made".into()));
                    return;
                };
                let Ok(src) = tap.mach_port().create_runloop_source(0) else {
                    let _ = ready_tx.send(Err("the event tap couldn't be scheduled".into()));
                    return;
                };
                let rl = CFRunLoop::get_current();
                // SAFETY: the common-modes constant is a static CFString.
                unsafe { rl.add_source(&src, kCFRunLoopCommonModes) };
                shared.port.store(
                    tap.mach_port().as_concrete_TypeRef() as usize,
                    Ordering::Relaxed,
                );
                shared
                    .run_loop
                    .store(rl.as_concrete_TypeRef() as usize, Ordering::Relaxed);
                tap.enable();
                let early_shared = shared.clone();
                let motion_tap = CGEventTap::new(
                    CGEventTapLocation::HID,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    EARLY_MOTION.to_vec(),
                    move |_, ty, e| {
                        if !early_shared.grabbing.load(Ordering::Acquire)
                            || early_shared.stop.load(Ordering::Acquire)
                            || matches!(
                                ty,
                                CGEventType::TapDisabledByTimeout
                                    | CGEventType::TapDisabledByUserInput
                            )
                        {
                            CallbackResult::Keep
                        } else {
                            on_event(&early_shared, ty, e)
                        }
                    },
                )
                .ok();
                let early_source = motion_tap
                    .as_ref()
                    .and_then(|t| t.mach_port().create_runloop_source(0).ok());
                if let (Some(t), Some(source)) = (&motion_tap, &early_source) {
                    // SAFETY: both live until the run loop stops.
                    unsafe { rl.add_source(source, kCFRunLoopCommonModes) };
                    t.enable();
                } else {
                    tracing::debug!("Using the session mouse filter and cursor guard.");
                }
                if ready_tx.send(Ok(())).is_err() {
                    TapSource::tear_down(&shared);
                    return;
                }
                // The permission watchdog.
                let watcher = {
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        while !shared.stop.load(Ordering::Relaxed) {
                            std::thread::sleep(PERMISSION_EVERY);
                            if !trusted() && !shared.stop.load(Ordering::Relaxed) {
                                TapSource::tear_down(&shared);
                                emit(&shared, Captured::Lost(LostReason::PermissionRevoked));
                                return;
                            }
                            if (shared.grabbing.load(Ordering::Acquire)
                                || shared.desk_keyboard.load(Ordering::Acquire))
                                && screen_locked()
                            {
                                // Clear the native hold independently of network tasks.
                                // A late return must not warp the lock screen.
                                shared.desk_keyboard.store(false, Ordering::Release);
                                release_hold(&shared, None);
                                emit(&shared, Captured::Desktop(Desk::Locked));
                            }
                        }
                    })
                };
                CFRunLoop::run_current();
                // A watchdog from an old tap must not tear down its replacement.
                if !shared.stop.swap(true, Ordering::AcqRel) {
                    PARKED.store(false, Ordering::Release);
                    release_hold(&shared, None);
                    emit(&shared, Captured::Lost(LostReason::Failed));
                }
                let _ = watcher.join();
                shared.port.store(0, Ordering::Relaxed);
                shared.run_loop.store(0, Ordering::Relaxed);
                drop(early_source);
                drop(motion_tap);
                drop(tap);
            })
            .map_err(|e| SourceError::Failed(e.to_string()))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                *th = Some(t);
                Ok(())
            }
            Ok(Err(e)) => Err(SourceError::Failed(e)),
            Err(_) => {
                // Keep the handle. A timed-out startup cannot be mistaken for a live tap.
                self.shared.stop.store(true, Ordering::Release);
                *th = Some(t);
                Err(SourceError::Failed("the event tap didn't start".into()))
            }
        }
    }

    fn stop(&self) {
        TapSource::tear_down(&self.shared);
        *self.shared.out.lock().unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(t) = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = t.join();
        }
        // SAFETY: invalidate any press that outlived the event tap.
        unsafe { el_tab_button(false, 0, 0) };
    }

    fn set_grab(&self, grab: Option<Grab>) {
        match grab {
            Some(g) => {
                let _owner = self
                    .shared
                    .ownership
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.shared.stop.load(Ordering::Acquire) {
                    return;
                }
                *self
                    .shared
                    .pass_up
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = g.pass_up;
                self.shared.pin_x.store(g.pin.0, Ordering::Relaxed);
                self.shared.pin_y.store(g.pin.1, Ordering::Relaxed);
                self.shared.grabbing.store(true, Ordering::Release);
                PARKED.store(false, Ordering::Release);
                // SAFETY: one active hold, balanced by release_hold.
                unsafe { el_cursor_hold(g.pin.0, g.pin.1) };
                in_use();
            }
            None => release_hold(&self.shared, None),
        }
    }

    fn finish_grab(&self, point: (i32, i32)) {
        release_hold(&self.shared, Some(point));
    }

    fn visible(&self) -> Option<bool> {
        // SAFETY: read-only Core Graphics query, with a sentinel if unavailable.
        match unsafe { el_cursor_visibility() } {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn park(&self, parked: bool) {
        PARKED.store(parked, Ordering::Release);
        // SAFETY: the idle state never detaches a local mouse.
        unsafe { el_park(parked) };
    }

    fn parked(&self) -> bool {
        PARKED.load(Ordering::Acquire)
    }

    fn warp(&self, x: i32, y: i32) {
        warp_to(x, y);
    }

    fn screens(&self) -> Screens {
        screens()
    }
}

/// Injection through `CGEvent` posts at the HID level.
pub struct PostSink {
    state: Mutex<PostState>,
}

struct PostState {
    flags: CGEventFlags,
    buttons: u8,
    last_click: Option<(Instant, Button, (i32, i32))>,
    clicks: i64,
    /// Where this computer last put the pointer, and when. The window server may
    /// not have handled that post yet, so asking it back could lose the move.
    at: Option<(Instant, (i32, i32))>,
    /// The displays, asked at most every [`SCREENS_EVERY`].
    screens: Option<(Instant, Screens)>,
    /// The lock and permission state, asked at most every [`BLOCKED_EVERY`].
    blocked: Option<(Instant, Option<Blocked>)>,
}

/// How long the position injected last stands for the pointer's own.
const AT_FRESH: Duration = Duration::from_millis(250);
const SCREENS_EVERY: Duration = Duration::from_millis(250);
const BLOCKED_EVERY: Duration = Duration::from_millis(200);

impl Default for PostSink {
    fn default() -> Self {
        Self::new()
    }
}

impl PostSink {
    pub fn new() -> PostSink {
        PostSink {
            state: Mutex::new(PostState {
                flags: CGEventFlags::CGEventFlagNull,
                buttons: 0,
                last_click: None,
                clicks: 1,
                at: None,
                screens: None,
                blocked: None,
            }),
        }
    }

    fn post(&self, e: &CGEvent) {
        in_use();
        e.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, INJECTED_MARK as i64);
        e.post(CGEventTapLocation::HID);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, PostState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl PostState {
    /// Where the pointer is: where it was put last if that was just now, else asked.
    fn here(&self) -> Option<(i32, i32)> {
        match self.at {
            Some((t, p)) if t.elapsed() < AT_FRESH => Some(p),
            _ => pointer(),
        }
    }

    fn screens(&mut self) -> Screens {
        match &self.screens {
            Some((t, s)) if t.elapsed() < SCREENS_EVERY => s.clone(),
            _ => {
                let s = screens();
                self.screens = Some((Instant::now(), s.clone()));
                s
            }
        }
    }
}

fn mouse_types(b: Button) -> (CGEventType, CGEventType, CGEventType, CGMouseButton) {
    match b {
        Button::Left => (
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
            CGMouseButton::Left,
        ),
        Button::Right => (
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
            CGMouseButton::Right,
        ),
        _ => (
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
            CGMouseButton::Center,
        ),
    }
}

fn button_number(b: Button) -> i64 {
    match b {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::Back => 3,
        Button::Forward => 4,
    }
}

impl PostState {
    fn keyboard_event(&mut self, key: Key, down: bool) -> Option<CGEvent> {
        let code = to_mac(key)?;
        if let Some(flag) = modifier_flag(code)
            && flag != CGEventFlags::CGEventFlagAlphaShift
        {
            self.flags.set(flag, down);
        }
        let event = CGEvent::new_keyboard_event(source()?, code, down).ok()?;
        event.set_flags(self.flags);
        Some(event)
    }
}

impl InputSink for PostSink {
    fn key(&self, key: Key, down: bool) {
        let mut st = self.state();
        if let Some(e) = st.keyboard_event(key, down) {
            self.post(&e);
        }
    }

    fn button(&self, button: Button, down: bool) {
        let mut st = self.state();
        let Some(at) = st.here() else { return };
        if down {
            st.buttons |= button.bit();
            // Double and triple clicks: same button, near, within half a second.
            let again = st.last_click.is_some_and(|(t, b, p)| {
                b == button
                    && t.elapsed() < Duration::from_millis(500)
                    && (p.0 - at.0).abs() < 5
                    && (p.1 - at.1).abs() < 5
            });
            st.clicks = if again { (st.clicks + 1).min(3) } else { 1 };
            st.last_click = Some((Instant::now(), button, at));
        } else {
            st.buttons &= !button.bit();
        }
        let (dn, up, _, cg) = mouse_types(button);
        let Some(src) = source() else { return };
        let p = CGPoint::new(f64::from(at.0), f64::from(at.1));
        if let Ok(e) = CGEvent::new_mouse_event(src, if down { dn } else { up }, p, cg) {
            e.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, st.clicks);
            e.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, button_number(button));
            e.set_flags(st.flags);
            self.post(&e);
        }
    }

    fn move_by(&self, dx: i32, dy: i32) {
        let mut st = self.state();
        let Some(at) = st.here() else { return };
        let (x, y) = st
            .screens()
            .clamp(at.0.saturating_add(dx), at.1.saturating_add(dy));
        // While a button is held, moves are drags of that button.
        let held = Button::ALL.into_iter().find(|b| st.buttons & b.bit() != 0);
        let (ty, cg) = match held {
            Some(b) => {
                let (_, _, drag, cg) = mouse_types(b);
                (drag, cg)
            }
            None => (CGEventType::MouseMoved, CGMouseButton::Left),
        };
        let Some(src) = source() else { return };
        if let Ok(e) =
            CGEvent::new_mouse_event(src, ty, CGPoint::new(f64::from(x), f64::from(y)), cg)
        {
            e.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, i64::from(dx));
            e.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, i64::from(dy));
            e.set_flags(st.flags);
            self.post(&e);
            st.at = Some((Instant::now(), (x, y)));
        }
    }

    fn wheel(&self, dx: i32, dy: i32) {
        let Some(src) = source() else { return };
        // 120 units are one line.
        if let Ok(e) =
            CGEvent::new_scroll_event(src, ScrollEventUnit::LINE, 2, dy / 120, dx / 120, 0)
        {
            self.post(&e);
        }
    }

    fn warp(&self, x: i32, y: i32) {
        warp_to(x, y);
        self.state().at = Some((Instant::now(), (x, y)));
    }

    fn cursor(&self) -> Option<(i32, i32)> {
        self.state().here()
    }

    fn live_cursor(&self) -> Option<(i32, i32)> {
        pointer()
    }

    fn screens(&self) -> Screens {
        self.state().screens()
    }

    fn blocked(&self) -> Option<Blocked> {
        let mut st = self.state();
        if let Some((t, b)) = st.blocked
            && t.elapsed() < BLOCKED_EVERY
        {
            return b;
        }
        let b = blocked_now();
        st.blocked = Some((Instant::now(), b));
        b
    }

    /// Key presses, clicks and entries ask live: a password field or the lock
    /// screen that came up a moment ago must already stop them.
    fn blocked_now(&self) -> Option<Blocked> {
        let b = blocked_now();
        self.state().blocked = Some((Instant::now(), b));
        b
    }
}

/// The lock and permission state, asked now.
fn blocked_now() -> Option<Blocked> {
    if !trusted() {
        return Some(Blocked::NoPermission);
    }
    if screen_locked() {
        return Some(Blocked::Locked);
    }
    // SAFETY: both checks are read-only. Only a regular application in
    // the unlocked console session qualifies for pointer-only use.
    if unsafe { IsSecureEventInputEnabled() } {
        return Some(if unsafe { el_regular_app_on_console() } {
            Blocked::SecureInput
        } else {
            Blocked::SecureDesktop
        });
    }
    None
}

// Construct Core Graphics events in memory. Never post keys to the user's desktop.
#[test]
fn region_selector_builds_mac_clipboard_shortcut_and_releases_flags() {
    let sink = PostSink::new();
    let mut state = sink.state();
    let expected = CGEventFlags::CGEventFlagControl
        | CGEventFlags::CGEventFlagCommand
        | CGEventFlags::CGEventFlagShift;
    for chord in [
        [Key::LEFT_CTRL, Key::LEFT_META, Key::LEFT_SHIFT, Key::FOUR],
        [Key::RIGHT_CTRL, Key::RIGHT_SHIFT, Key::LEFT_META, Key::FOUR],
        [Key::LEFT_META, Key::LEFT_SHIFT, Key::LEFT_CTRL, Key::FOUR],
    ] {
        for key in chord {
            let event = state.keyboard_event(key, true).expect("CGEvent");
            if key == Key::FOUR {
                assert_eq!(
                    event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
                    0x15
                );
                assert_eq!(event.get_flags().bits(), expected.bits());
            }
        }
        for key in chord.into_iter().rev() {
            state.keyboard_event(key, false).expect("CGEvent release");
        }
        assert!(state.flags.is_empty());
    }
}

#[test]
fn mac_clicks_have_one_ordered_session_tap() {
    // Exercise the masks installed at both tap locations. Calling on_event
    // directly would miss a split press/release between the two taps.
    let events = session_events();
    for ty in [
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
    ] {
        assert!(!EARLY_MOTION.iter().any(|e| *e as u32 == ty as u32));
        assert_eq!(events.iter().filter(|e| **e as u32 == ty as u32).count(), 1);
    }
}

// A real Core Graphics event in memory exercises the same filter as the
// physical mouse, without sending input to the user's desktop.
#[test]
fn mac_holding_leftward_motion_keeps_only_the_remote_delta() {
    let source_tap = TapSource::new();
    let tap = &source_tap.shared;
    let (tx, mut rx) = mpsc::unbounded_channel();
    *tap.out.lock().unwrap() = Some(tx);
    tap.pin_x.store(1720, Ordering::Relaxed);
    tap.pin_y.store(720, Ordering::Relaxed);
    tap.grabbing.store(true, Ordering::Release);
    // The local browser's private cleanup must never open the website.
    // The following, real release is forwarded through the same filter.
    let up = CGEvent::new_mouse_event(
        CGEventSource::new(CGEventSourceStateID::Private).unwrap(),
        CGEventType::LeftMouseUp,
        CGPoint::new(1720., 720.),
        CGMouseButton::Left,
    )
    .unwrap();
    up.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, INJECTED_MARK as i64);
    assert!(matches!(
        on_event(tap, CGEventType::LeftMouseUp, &up),
        CallbackResult::Keep
    ));
    assert!(rx.try_recv().is_err());
    for (kind, dx, dy) in [
        (CGEventType::MouseMoved, 60, 8),
        (CGEventType::MouseMoved, -1, 0),
        (CGEventType::MouseMoved, -575, -26),
        (CGEventType::LeftMouseDragged, -20, 1),
        (CGEventType::RightMouseDragged, -8, -2),
        (CGEventType::OtherMouseDragged, -40, 15),
    ] {
        let p = CGPoint::new(f64::from(1720 + dx), f64::from(720 + dy));
        let event =
            CGEvent::new_mouse_event(source().unwrap(), kind, p, CGMouseButton::Left).unwrap();
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx as i64);
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy as i64);
        assert!(matches!(on_event(tap, kind, &event), CallbackResult::Drop));
        let at = event.location();
        assert_eq!((at.x, at.y), (1720., 720.));
        assert_eq!(
            event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X),
            0
        );
        assert_eq!(
            event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y),
            0
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            Captured::Move {
                pos: (1720 + dx, 720 + dy),
                delta: Some((dx, dy))
            }
        );
        assert!(rx.try_recv().is_err());
    }
    for (ty, native, button, down) in [
        (
            CGEventType::LeftMouseDown,
            CGMouseButton::Left,
            Button::Left,
            true,
        ),
        (
            CGEventType::LeftMouseUp,
            CGMouseButton::Left,
            Button::Left,
            false,
        ),
        (
            CGEventType::RightMouseDown,
            CGMouseButton::Right,
            Button::Right,
            true,
        ),
        (
            CGEventType::RightMouseUp,
            CGMouseButton::Right,
            Button::Right,
            false,
        ),
        (
            CGEventType::LeftMouseDown,
            CGMouseButton::Left,
            Button::Left,
            true,
        ),
        (
            CGEventType::LeftMouseUp,
            CGMouseButton::Left,
            Button::Left,
            false,
        ),
    ] {
        let event =
            CGEvent::new_mouse_event(source().unwrap(), ty, CGPoint::new(1720., 720.), native)
                .unwrap();
        assert!(matches!(on_event(tap, ty, &event), CallbackResult::Drop));
        assert_eq!(rx.try_recv().unwrap(), Captured::Button { button, down });
        assert!(rx.try_recv().is_err());
    }
    let ty = CGEventType::MouseMoved;
    let local = CGPoint::new(943., 455.);
    let event =
        CGEvent::new_mouse_event(source().unwrap(), ty, local, CGMouseButton::Left).unwrap();
    event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, INJECTED_MARK as i64);
    assert!(matches!(on_event(tap, ty, &event), CallbackResult::Keep));
    assert!(rx.try_recv().is_err());
    event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, 0);
    event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, -10);
    tap.grabbing.store(false, Ordering::Release);
    assert!(matches!(on_event(tap, ty, &event), CallbackResult::Keep));
    let at = event.location();
    assert_eq!((at.x, at.y), (local.x, local.y));
    assert_eq!(
        event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X),
        -10
    );
}
