//! Windows: capture with low-level hooks, injection with `SendInput`.
//!
//! Capture (Microsoft's rules for low-level hooks): both hooks live on one thread of
//! their own with a message loop. The hook procedures only read two flags, queue the
//! event and return at once, so they never come near the system's time limit. A
//! watchdog compares the system's own "last input" time with the last event the
//! hooks saw; if input keeps arriving and the hooks hear nothing (Windows removes a
//! slow hook without a word), it installs them again.
//!
//! Injection: keys as hardware scan codes (so every keyboard layout types what the
//! other computer's key means), relative mouse moves, the wheel and the five
//! buttons. Every injected event carries [`INJECTED_MARK`], and the hooks pass
//! those straight on, so injection is never captured again.
//!
//! Snap: a window event hook on its own thread marks when a window move or resize
//! starts and ends (out of context, never this program's own windows; the hook
//! only sets a flag). [`HookSource`]'s `moving_window` adds the foreground thread's
//! own "in move/size" state as a second opinion and clears a mark left over when
//! the left button is up ([`crate::drag::gate`]).
//!
//! Limits (Windows' UIPI rule): input can't be injected into windows of programs
//! running as administrator, nor onto the lock screen or a secure desktop (sign-in,
//! administrator prompts). [`SendInputSink::blocked`] checks the input desktop
//! before injecting.
//!
//! Desktop switches: while a secure desktop (an administrator prompt, the lock
//! screen, Ctrl+Alt+Delete) has the input, the low-level hooks are never called,
//! so releases and pointer moves happen unseen. Windows' switch event
//! (`EVENT_SYSTEM_DESKTOPSWITCH`) and a look at the input desktop every 250 ms
//! report each switch as [`Captured::Desktop`], and the service resyncs.

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use ::windows::Win32::{
    Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    System::{
        DataExchange::GetClipboardSequenceNumber,
        LibraryLoader::GetModuleHandleW,
        RemoteDesktop::{
            WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW,
            WTSQuerySessionInformationW, WTSSessionInfoEx,
        },
        StationsAndDesktops::{
            CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW,
            OpenInputDesktop, UOI_NAME,
        },
        Threading::GetCurrentThreadId,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
            SetThreadDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetKeyboardLayout, GetLastInputInfo, HKL, INPUT, INPUT_0,
            INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
            KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, LASTINPUTINFO, MOUSE_EVENT_FLAGS,
            MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
            MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
            MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
            VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
            VkKeyScanExW,
        },
        WindowsAndMessaging::{
            CallNextHookEx, EVENT_SYSTEM_DESKTOPSWITCH, GetCursorPos, GetForegroundWindow,
            GetMessageW, GetWindowThreadProcessId, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG,
            MSLLHOOKSTRUCT, PostThreadMessageW, SetCursorPos, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP,
            WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
            WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
            WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
        },
    },
};
use tokio::sync::mpsc;

use super::*;
use crate::altgr::{AltGrInjector, KeyboardState};
use crate::keys::{to_windows, windows_hook_key};
use crate::layout::{Monitor, Rect};

/// Posted to the hook thread: install the hooks again.
const WM_POINTER_OWNER: u32 = WM_APP + 0x46;
const WM_REINSTALL: u32 = WM_APP + 0x45;
/// The watchdog's look interval (a `GetLastInputInfo` call, cheap), how far the
/// hooks may lag behind real input before they count as dropped, and the least time
/// between two re-installs. A hook Windows removed (`LowLevelHooksTimeout`, at most
/// one second by default) is back within about `WATCHDOG_LAG_MS + WATCHDOG_EVERY`
/// of the user's next key or mouse move.
const WATCHDOG_EVERY: Duration = Duration::from_millis(250);
const WATCHDOG_LAG_MS: u32 = 900;
const WATCHDOG_KICK_EVERY: Duration = Duration::from_secs(3);

/// Windows' last input time is newer than the last event the hooks saw by more than
/// [`WATCHDOG_LAG_MS`]: input is arriving and the hooks hear nothing, so Windows
/// dropped them. Both are `GetTickCount` values (wrapping); "newer" means less than
/// half the range ahead.
fn hooks_look_dropped(last_input: u32, last_seen_by_hooks: u32) -> bool {
    let lag = last_input.wrapping_sub(last_seen_by_hooks);
    lag < u32::MAX / 2 && lag > WATCHDOG_LAG_MS
}
/// How often the input desktop is looked at (besides Windows' own switch event).
const DESK_EVERY: Duration = Duration::from_millis(250);

/// Runs `f` with this thread per-monitor DPI aware (physical pixels).
fn dpi_aware<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: plain Win32 calls on this thread; the old context is put back.
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let r = f();
    if !old.is_invalid() {
        // SAFETY: as above.
        unsafe { SetThreadDpiAwarenessContext(old) };
    }
    r
}

/// Every monitor, in physical pixels, with its scale.
pub fn screens() -> Screens {
    unsafe extern "system" fn each(
        h: HMONITOR,
        _dc: HDC,
        _r: *mut RECT,
        data: LPARAM,
    ) -> ::windows::core::BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the whole call.
        let out = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `mi` is a valid MONITORINFO with its size set.
        if unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
            let r = mi.rcMonitor;
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY: valid monitor handle and out pointers.
            let scale =
                if unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_ok() {
                    dx as f32 / 96.0
                } else {
                    1.0
                };
            out.push(Monitor {
                rect: Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
                scale,
            });
        }
        true.into()
    }
    let mut v: Vec<Monitor> = Vec::new();
    dpi_aware(|| {
        // SAFETY: the callback only touches `v` through the pointer, during the call.
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
        }
    });
    if v.is_empty() {
        return Screens::single(1920, 1080);
    }
    Screens { monitors: v }
}

/// The pointer on the hook thread (already per-monitor aware: no switching).
fn hook_cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: valid out pointer.
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

fn cursor_pos() -> Option<(i32, i32)> {
    dpi_aware(|| {
        let mut p = POINT::default();
        // SAFETY: valid out pointer.
        unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
    })
}

fn set_cursor(x: i32, y: i32) {
    dpi_aware(|| {
        // SAFETY: plain call.
        let _ = unsafe { SetCursorPos(x, y) };
    });
}

fn tick_ms() -> u32 {
    // SAFETY: plain call.
    unsafe { ::windows::Win32::System::SystemInformation::GetTickCount() }
}

/// What the hook procedures read and write. Shared with the service side.
struct HookShared {
    desk_keyboard: AtomicBool,
    local_motion: AtomicU32,
    grabbing: AtomicBool,
    parked: AtomicBool,
    pin_x: AtomicI32,
    pin_y: AtomicI32,
    pass_up: Mutex<Vec<Key>>,
    /// The switch hotkeys kept from the app in front while not grabbing, and the
    /// keys whose release must be kept back with them.
    filter: Mutex<crate::hotkey::SwitchFilter>,
    out: Mutex<Option<mpsc::UnboundedSender<Captured>>>,
    /// GetTickCount of the last event the hooks saw (ours included).
    last_event: AtomicU32,
    /// The input desktop last reported ([`desk_code`]).
    desk: AtomicU8,
}

fn desk_code(d: Desk) -> u8 {
    match d {
        Desk::Normal => 0,
        Desk::Secure => 1,
        Desk::Locked => 2,
    }
}

/// Looks at the input desktop and reports a change (from the switch event on
/// the hook thread, or the watchdog's regular look).
fn check_desk(s: &HookShared) {
    let d = input_desk();
    let old = s.desk.swap(desk_code(d), Ordering::SeqCst);
    if old != desk_code(d) {
        tracing::info!(
            "{}",
            match d {
                Desk::Normal =>
                    "The normal desktop is back; the keyboard and mouse watch resynced.",
                Desk::Secure => "An administrator prompt (a secure screen) is up on this computer.",
                Desk::Locked => "This computer's lock screen is up.",
            }
        );
        // The hooks heard nothing over there: don't take the silence for a
        // dropped watch.
        s.last_event.store(tick_ms(), Ordering::Relaxed);
        send(s, Captured::Desktop(d));
    }
}

unsafe extern "system" fn desk_switch_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if event != EVENT_SYSTEM_DESKTOPSWITCH {
        return;
    }
    CTX.with(|c| {
        if let Some(s) = c.borrow().as_ref() {
            check_desk(s);
        }
    });
}

thread_local! {
    /// The hook thread's view of [`HookShared`] (low-level hooks are called on the
    /// thread that installed them).
    static CTX: RefCell<Option<Arc<HookShared>>> = const { RefCell::new(None) };
}

fn send(s: &HookShared, ev: Captured) {
    if let Some(tx) = s.out.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        let _ = tx.send(ev);
    }
}

// A tiny non-activating window owns the cursor while it is parked. Do
// not change the user's system cursor scheme or another app's ShowCursor count.
// This also takes the pointer off a splitter or window border under the pin.
thread_local! {
    static SHIELD: std::cell::Cell<Option<HWND>> = const { std::cell::Cell::new(None) };
}

fn close_shield() {
    use ::windows::Win32::UI::WindowsAndMessaging::*;
    if let Some(hwnd) = SHIELD.take() {
        // SAFETY: the owning thread restores its own cursor before destruction.
        unsafe {
            if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                SetCursor(Some(arrow));
            }
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn update_shield(s: &HookShared) {
    use ::windows::{Win32::UI::WindowsAndMessaging::*, core::w};
    unsafe extern "system" fn shield_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_SETCURSOR {
            // SAFETY: this window is the cursor's owner.
            unsafe {
                SetCursor(None);
            }
            return LRESULT(1);
        }
        // SAFETY: pass the message on unchanged.
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    close_shield();
    if !(s.grabbing.load(Ordering::Acquire) || s.parked.load(Ordering::Acquire)) {
        return;
    }
    let Some((x, y)) = hook_cursor() else { return };
    let name = w!("EvaniLinkParkedPointer");
    // SAFETY: one class per process, one popup per hook thread. Layered
    // windows with alpha zero would pass hit tests through to the resize grip.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(shield_proc),
            hInstance: module.into(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = super::windows_drag::popup_with(
            name,
            POINT { x, y },
            10,
            super::windows_drag::quiet_surface,
        );
        if hwnd.is_some() {
            SHIELD.set(hwnd);
            SetCursor(None);
        }
    }
}

/// Mouse hook: returns true to swallow.
fn on_mouse(s: &HookShared, msg: u32, m: &MSLLHOOKSTRUCT) -> bool {
    let grabbing = s.grabbing.load(Ordering::Acquire);
    if !grabbing && s.parked.swap(false, Ordering::AcqRel) {
        update_shield(s);
    }
    let wheel = (m.mouseData >> 16) as u16 as i16 as i32;
    let xbutton = if (m.mouseData >> 16) & 0xFFFF == 2 {
        Button::Forward
    } else {
        Button::Back
    };
    let ev = match msg {
        WM_MOUSEMOVE => {
            let pos = (m.pt.x, m.pt.y);
            let delta = {
                // From where the pointer really is (swallowed moves leave it
                // there). That is the pin, unless input went past the hooks (an
                // administrator prompt, an elevated window under the pointer):
                // then measuring from the pin would send the same big jump with
                // every move.
                let (fx, fy) = hook_cursor().unwrap_or((
                    s.pin_x.load(Ordering::Relaxed),
                    s.pin_y.load(Ordering::Relaxed),
                ));
                let movement = (pos.0 - fx, pos.1 - fy);
                (grabbing || movement != (0, 0)).then_some(movement)
            };
            Captured::Move { pos, delta }
        }
        WM_LBUTTONDOWN => Captured::Button {
            button: Button::Left,
            down: true,
        },
        WM_LBUTTONUP => Captured::Button {
            button: Button::Left,
            down: false,
        },
        WM_RBUTTONDOWN => Captured::Button {
            button: Button::Right,
            down: true,
        },
        WM_RBUTTONUP => Captured::Button {
            button: Button::Right,
            down: false,
        },
        WM_MBUTTONDOWN => Captured::Button {
            button: Button::Middle,
            down: true,
        },
        WM_MBUTTONUP => Captured::Button {
            button: Button::Middle,
            down: false,
        },
        WM_XBUTTONDOWN => Captured::Button {
            button: xbutton,
            down: true,
        },
        WM_XBUTTONUP => Captured::Button {
            button: xbutton,
            down: false,
        },
        WM_MOUSEWHEEL => Captured::Wheel { dx: 0, dy: wheel },
        WM_MOUSEHWHEEL => Captured::Wheel { dx: wheel, dy: 0 },
        _ => return grabbing,
    };
    // Physical button-up also clears the one-catch-per-press gate.
    if grabbing || matches!(ev, Captured::Move { .. } | Captured::Button { .. }) {
        send(s, ev);
    }
    grabbing
}

/// Keyboard hook: returns true to swallow.
fn on_key(s: &HookShared, msg: u32, k: &KBDLLHOOKSTRUCT) -> bool {
    let down = match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return false,
    };
    let extended = k.flags.0 & LLKHF_EXTENDED.0 != 0;
    let Some(key) = windows_hook_key(k.scanCode as u16, extended, k.vkCode) else {
        return s.grabbing.load(Ordering::Relaxed);
    };
    if s.desk_keyboard.load(Ordering::Acquire)
        && s.parked.load(Ordering::Acquire)
        && !s.grabbing.load(Ordering::Acquire)
    {
        send(s, Captured::DeskKey { key, down });
        return true;
    }
    send(s, Captured::Key { key, down });
    if !s.grabbing.load(Ordering::Relaxed) {
        return swallow_switch(s, key, down);
    }
    if !down {
        let mut p = s.pass_up.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(i) = p.iter().position(|x| *x == key) {
            // Held from before the crossing: its release belongs here.
            p.remove(i);
            return false;
        }
    }
    true
}

fn pressed(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: plain call; the high bit says the key is down now.
    (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0
}

/// While not grabbing: keeps a switch hotkey (and its key's release) from the app
/// in front ([`crate::hotkey::SwitchFilter`]). Exact modifiers, as Windows itself
/// sees them: AltGr is Ctrl+Alt here, so it never matches an Alt+Shift hotkey.
/// A kept-back hotkey presses the mask key at once (from inside the hook, so it
/// reaches the system before the modifiers are let go): Windows then never reads
/// Alt+Shift as "switch the input language", Ctrl+Shift as "switch the layout",
/// Alt as "open the menu bar" or Win as "open Start".
fn swallow_switch(s: &HookShared, key: Key, down: bool) -> bool {
    use crate::hotkey::{KeyVerdict, Mods};
    let mods = if down {
        Mods {
            ctrl: pressed(VK_CONTROL),
            shift: pressed(VK_SHIFT),
            alt: pressed(VK_MENU),
            meta: pressed(VK_LWIN) || pressed(VK_RWIN),
        }
    } else {
        Mods::default()
    };
    let verdict = s
        .filter
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .on_key(key, down, mods);
    match verdict {
        KeyVerdict::Pass => false,
        KeyVerdict::Swallow => true,
        KeyVerdict::SwallowAndMask => {
            inject_mask();
            true
        }
    }
}

/// The mask key's virtual key code: unassigned in Windows, so no keyboard has it
/// and no program reacts to it.
const MASK_VK: u16 = 0xE8;

/// Presses and lets go of the mask key ([`Key::MASK`]), marked as ours so our own
/// hook lets it through.
fn inject_mask() {
    let ki = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(MASK_VK),
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: INJECTED_MARK,
            },
        },
    };
    send_inputs(&[ki(false), ki(true)]);
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_MOUSE_LL with code >= 0, lparam points at an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let swallow = CTX.with(|c| {
            let c = c.borrow();
            let Some(s) = c.as_ref() else { return false };
            s.last_event.store(tick_ms(), Ordering::Relaxed);
            if matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_LBUTTONUP) {
                // A physical press forwarded to the other computer is not
                // a press on a tab underneath this computer's hidden cursor.
                let here = m.dwExtraInfo == INJECTED_MARK || !s.grabbing.load(Ordering::Acquire);
                super::tab::button(here && wparam.0 as u32 == WM_LBUTTONDOWN, m.pt);
            }
            if m.dwExtraInfo == INJECTED_MARK {
                return false;
            }
            // Mouse ownership can change without a network event when the
            // owner presses the hardware selector. Ignore SendInput and the
            // zero-delta notification generated by a position correction.
            if !s.grabbing.load(Ordering::Acquire)
                && m.flags & ::windows::Win32::UI::WindowsAndMessaging::LLMHF_INJECTED == 0
            {
                match wparam.0 as u32 {
                    WM_MOUSEMOVE if hook_cursor().is_some_and(|p| p != (m.pt.x, m.pt.y)) => {
                        s.local_motion.fetch_add(1, Ordering::Relaxed);
                    }
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL => {
                        s.local_motion.fetch_add(3, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            on_mouse(s, wparam.0 as u32, m)
        });
        if swallow {
            return LRESULT(1);
        }
    }
    // SAFETY: passing the event on, as the hook rules require.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL with code >= 0, lparam points at a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let swallow = CTX.with(|c| {
            let c = c.borrow();
            let Some(s) = c.as_ref() else { return false };
            s.last_event.store(tick_ms(), Ordering::Relaxed);
            if k.dwExtraInfo == INJECTED_MARK {
                return false;
            }
            on_key(s, wparam.0 as u32, k)
        });
        if swallow {
            return LRESULT(1);
        }
    }
    // SAFETY: as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn install() -> Result<(HHOOK, HHOOK), String> {
    // SAFETY: hooks installed on this thread with procedures of the right type.
    unsafe {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)
            .map_err(|e| e.to_string())?;
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), Some(module.into()), 0) {
            Ok(k) => Ok((m, k)),
            Err(e) => {
                let _ = UnhookWindowsHookEx(m);
                Err(e.to_string())
            }
        }
    }
}

fn uninstall(h: (HHOOK, HHOOK)) {
    // SAFETY: hooks this thread installed.
    unsafe {
        let _ = UnhookWindowsHookEx(h.0);
        let _ = UnhookWindowsHookEx(h.1);
    }
}

struct Running {
    thread_id: u32,
    thread: std::thread::JoinHandle<()>,
    stop_watchdog: Arc<AtomicBool>,
    move_size: Option<(u32, std::thread::JoinHandle<()>)>,
}

/// A window is being moved or resized (set by the window event hook).
static MOVING: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn move_size_event(
    _hook: ::windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    _hwnd: ::windows::Win32::Foundation::HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    use ::windows::Win32::UI::WindowsAndMessaging::{
        EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART,
    };
    // Only a flag: never block the hook.
    if event == EVENT_SYSTEM_MOVESIZESTART {
        MOVING.store(true, Ordering::Relaxed);
    } else if event == EVENT_SYSTEM_MOVESIZEEND {
        MOVING.store(false, Ordering::Relaxed);
    }
}

/// Starts the move/size watch thread; returns its thread ID (for quitting it).
fn start_move_size_watch() -> Option<(u32, std::thread::JoinHandle<()>)> {
    use ::windows::Win32::UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, WINEVENT_OUTOFCONTEXT,
            WINEVENT_SKIPOWNPROCESS,
        },
    };
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    let t = std::thread::Builder::new()
        .name("evani-input-movesize".into())
        .spawn(move || {
            // Answers Windows at once even on a busy PC (link-qos).
            link_qos::keep_thread_quick(link_qos::Role::Window);
            let _watch = link_qos::pump::watch_this_thread("The window-move watch thread");
            // SAFETY: an out-of-context hook on this thread, with a message loop,
            // removed before the thread ends.
            unsafe {
                let hook = SetWinEventHook(
                    EVENT_SYSTEM_MOVESIZESTART,
                    EVENT_SYSTEM_MOVESIZEEND,
                    None,
                    Some(move_size_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                let _ = tx.send(GetCurrentThreadId());
                if hook.is_invalid() {
                    return;
                }
                let mut msg = MSG::default();
                loop {
                    let r = GetMessageW(&mut msg, None, 0, 0);
                    if r.0 <= 0 || msg.message == WM_QUIT {
                        break;
                    }
                    if link_qos::pump::answer(msg.message, msg.wParam.0) {
                        continue;
                    }
                    ::windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
                }
                let _ = UnhookWinEvent(hook);
                MOVING.store(false, Ordering::Relaxed);
            }
        })
        .ok()?;
    let id = rx.recv_timeout(Duration::from_secs(5)).ok()?;
    Some((id, t))
}

/// The foreground window's thread is moving or resizing a window.
fn foreground_in_move_size() -> bool {
    use ::windows::Win32::UI::WindowsAndMessaging::{
        GUI_INMOVESIZE, GUITHREADINFO, GetGUIThreadInfo,
    };
    let mut gi = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid out pointer with its size set; thread 0 is the foreground one.
    unsafe { GetGUIThreadInfo(0, &mut gi) }.is_ok() && gi.flags.0 & GUI_INMOVESIZE.0 != 0
}

/// Capture through low-level hooks.
pub struct HookSource {
    shared: Arc<HookShared>,
    running: Mutex<Option<Running>>,
}

impl Default for HookSource {
    fn default() -> Self {
        Self::new()
    }
}

impl HookSource {
    fn sync_shield(&self) {
        if let Some(r) = self
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            // SAFETY: only the hook thread owns the parking window.
            unsafe {
                let _ = PostThreadMessageW(r.thread_id, WM_POINTER_OWNER, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn new() -> HookSource {
        HookSource {
            shared: Arc::new(HookShared {
                desk_keyboard: AtomicBool::new(false),
                local_motion: AtomicU32::new(0),
                grabbing: AtomicBool::new(false),
                parked: AtomicBool::new(false),
                pin_x: AtomicI32::new(0),
                pin_y: AtomicI32::new(0),
                pass_up: Mutex::new(Vec::new()),
                filter: Mutex::new(crate::hotkey::SwitchFilter::default()),
                out: Mutex::new(None),
                last_event: AtomicU32::new(0),
                desk: AtomicU8::new(0),
            }),
            running: Mutex::new(None),
        }
    }
}

impl InputSource for HookSource {
    fn desk_keyboard(&self, enabled: bool) {
        self.shared.desk_keyboard.store(enabled, Ordering::Release);
    }
    fn local_motion(&self) -> u32 {
        self.shared.local_motion.load(Ordering::Relaxed)
    }
    fn start(&self, out: mpsc::UnboundedSender<Captured>) -> Result<(), SourceError> {
        super::tab::start();
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(r) = running.as_ref() {
            if !r.thread.is_finished() {
                return Ok(());
            }
            // The watch stopped by itself (Windows refused it back): start afresh.
            if let Some(r) = running.take() {
                r.stop_watchdog.store(true, Ordering::Relaxed);
                let _ = r.thread.join();
            }
        }
        *self.shared.out.lock().unwrap_or_else(|p| p.into_inner()) = Some(out);
        self.shared.last_event.store(tick_ms(), Ordering::Relaxed);
        self.shared
            .desk
            .store(desk_code(input_desk()), Ordering::SeqCst);
        let shared = self.shared.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u32, String>>();
        let thread = std::thread::Builder::new()
            .name("evani-input-hooks".into())
            .spawn(move || {
                // Windows waits for these hooks on every key and pointer move: this
                // thread runs time-critical and never in efficiency mode, so a busy
                // PC can't starve it (link-qos; the 16 Nov 2026 freezes).
                link_qos::keep_thread_quick(link_qos::Role::Input);
                let _watch = link_qos::pump::watch_this_thread("The keyboard and mouse thread");
                // SAFETY: plain call; this thread stays per-monitor aware.
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
                CTX.with(|c| *c.borrow_mut() = Some(shared.clone()));
                let mut hooks = match install() {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // Windows' own "the input desktop switched" event, on this thread
                // (it has the message loop out-of-context events need).
                // SAFETY: a procedure of the right type; unhooked below.
                let desk_hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_DESKTOPSWITCH,
                        EVENT_SYSTEM_DESKTOPSWITCH,
                        None,
                        Some(desk_switch_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                // SAFETY: plain call.
                let _ = ready_tx.send(Ok(unsafe { GetCurrentThreadId() }));
                let mut msg = MSG::default();
                loop {
                    // SAFETY: a message loop on this thread.
                    let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if r.0 <= 0 || msg.message == WM_QUIT {
                        break;
                    }
                    if link_qos::pump::answer(msg.message, msg.wParam.0) {
                        continue;
                    }
                    if msg.message == WM_POINTER_OWNER {
                        update_shield(&shared);
                        continue;
                    }
                    if !msg.hwnd.is_invalid() {
                        // SAFETY: this is the hook thread's own message loop.
                        unsafe { ::windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg); }
                        continue;
                    }
                    if msg.message == WM_REINSTALL {
                        uninstall(hooks);
                        match install() {
                            Ok(h) => {
                                hooks = h;
                                // A count only: never what was typed or moved.
                                crate::counters::count_watch_restored();
                                tracing::info!(
                                    "Windows had dropped the keyboard and mouse watch; it is back (dropped {} time(s) since this program started).",
                                    crate::counters::watch_restored() + crate::counters::watch_lost()
                                );
                                shared.last_event.store(tick_ms(), Ordering::Relaxed);
                            }
                            Err(e) => {
                                crate::counters::count_watch_lost();
                                tracing::warn!(
                                    "The keyboard and mouse watch couldn't come back: {e}"
                                );
                                send(&shared, Captured::Lost(LostReason::Failed));
                                break;
                            }
                        }
                    }
                }
                close_shield();
                uninstall(hooks);
                if !desk_hook.is_invalid() {
                    // SAFETY: the hook made above.
                    let _ = unsafe { UnhookWinEvent(desk_hook) };
                }
                CTX.with(|c| *c.borrow_mut() = None);
            })
            .map_err(|e| SourceError::Failed(e.to_string()))?;
        let thread_id = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(id)) => id,
            Ok(Err(e)) => return Err(SourceError::Failed(e)),
            Err(_) => return Err(SourceError::Failed("the watch didn't start".into())),
        };
        // The watchdog.
        let stop_watchdog = Arc::new(AtomicBool::new(false));
        {
            let stop = stop_watchdog.clone();
            let shared = self.shared.clone();
            std::thread::Builder::new()
                .name("evani-input-watchdog".into())
                .spawn(move || {
                    let mut last_kick = Instant::now()
                        .checked_sub(WATCHDOG_KICK_EVERY * 2)
                        .unwrap_or_else(Instant::now);
                    let mut last_look = Instant::now();
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(DESK_EVERY);
                        // The input desktop, in case Windows' event was missed.
                        check_desk(&shared);
                        if last_look.elapsed() < WATCHDOG_EVERY {
                            continue;
                        }
                        last_look = Instant::now();
                        let mut lii = LASTINPUTINFO {
                            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
                            dwTime: 0,
                        };
                        // SAFETY: valid out pointer with its size set.
                        if !unsafe { GetLastInputInfo(&mut lii) }.as_bool() {
                            continue;
                        }
                        // On a secure screen the hooks hear nothing by design:
                        // that's not a dropped watch.
                        if shared.desk.load(Ordering::SeqCst) != desk_code(Desk::Normal) {
                            continue;
                        }
                        let seen = shared.last_event.load(Ordering::Relaxed);
                        // Input happened that the hooks never saw.
                        if hooks_look_dropped(lii.dwTime, seen)
                            && last_kick.elapsed() > WATCHDOG_KICK_EVERY
                        {
                            last_kick = Instant::now();
                            // SAFETY: posting to the hook thread's queue.
                            let _ = unsafe {
                                PostThreadMessageW(thread_id, WM_REINSTALL, WPARAM(0), LPARAM(0))
                            };
                        }
                    }
                })
                .map_err(|e| SourceError::Failed(e.to_string()))?;
        }
        *running = Some(Running {
            thread_id,
            thread,
            stop_watchdog,
            move_size: start_move_size_watch(),
        });
        Ok(())
    }

    fn stop(&self) {
        self.desk_keyboard(false);
        self.shared.parked.store(false, Ordering::Release);
        self.set_grab(None);
        *self.shared.out.lock().unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(r) = self
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            r.stop_watchdog.store(true, Ordering::Relaxed);
            // SAFETY: posting to the hook thread's queue.
            let _ = unsafe { PostThreadMessageW(r.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = r.thread.join();
            if let Some((id, t)) = r.move_size {
                // SAFETY: posting to the watch thread's queue.
                let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
                let _ = t.join();
            }
        }
        super::tab::button(false, POINT::default());
    }

    fn set_grab(&self, grab: Option<Grab>) {
        match grab {
            Some(g) => {
                *self
                    .shared
                    .pass_up
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = g.pass_up;
                self.shared.pin_x.store(g.pin.0, Ordering::Relaxed);
                self.shared.pin_y.store(g.pin.1, Ordering::Relaxed);
                // A switch hotkey's key is in `pass_up` now; its release goes here.
                self.shared
                    .filter
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .grabbed();
                self.shared.parked.store(false, Ordering::Release);
                self.shared.grabbing.store(true, Ordering::Release);
                set_cursor(g.pin.0, g.pin.1);
            }
            None => {
                self.shared.grabbing.store(false, Ordering::Release);
                self.shared
                    .pass_up
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clear();
            }
        }
        self.sync_shield();
    }

    fn visible(&self) -> Option<bool> {
        use ::windows::Win32::UI::WindowsAndMessaging::{
            CURSOR_SHOWING, CURSORINFO, GetCursorInfo,
        };
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: a sized output struct; no change to the user's cursor.
        unsafe { GetCursorInfo(&mut info) }
            .ok()
            .map(|_| info.flags.0 & CURSOR_SHOWING.0 != 0)
    }

    fn park(&self, parked: bool) {
        self.shared.parked.store(parked, Ordering::Release);
        self.sync_shield();
    }

    fn parked(&self) -> bool {
        self.shared.parked.load(Ordering::Acquire)
    }

    fn warp(&self, x: i32, y: i32) {
        set_cursor(x, y);
    }

    fn screens(&self) -> Screens {
        screens()
    }

    fn moving_window(&self) -> bool {
        let left = super::windows_drag::primary_down();
        let hook = MOVING.load(Ordering::Relaxed);
        let in_move_size = left && !hook && foreground_in_move_size();
        let g = crate::drag::gate(hook, in_move_size, left);
        if g.clear_stale {
            MOVING.store(false, Ordering::Relaxed);
        }
        g.block
    }

    fn set_swallow(&self, keys: Vec<crate::hotkey::Hotkey>) {
        self.shared
            .filter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set(keys);
    }
}

fn send_inputs(inputs: &[INPUT]) -> u32 {
    // SAFETY: valid INPUT structures with their size.
    unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_MARK,
            },
        },
    }
}

/// Injection through `SendInput`.
pub struct SendInputSink {
    // Aggregate results only. Never record locations, times or local clicks.
    primary_down: AtomicU32,
    primary_up: AtomicU32,
    primary_rejected: AtomicU32,
    /// The input desktop, looked at most every 200 ms.
    blocked_cache: Mutex<(Option<Instant>, Desk)>,
    /// AltGr's left Ctrl, made here for this computer's own layout.
    altgr: Mutex<AltGrInjector>,
    /// The last keyboard layout looked at, and whether it has AltGr.
    layout: Mutex<Option<(usize, bool)>>,
}

impl Default for SendInputSink {
    fn default() -> Self {
        Self::new()
    }
}

impl SendInputSink {
    pub fn new() -> SendInputSink {
        SendInputSink {
            primary_down: AtomicU32::new(0),
            primary_up: AtomicU32::new(0),
            primary_rejected: AtomicU32::new(0),
            blocked_cache: Mutex::new((None, Desk::Normal)),
            altgr: Mutex::new(AltGrInjector::default()),
            layout: Mutex::new(None),
        }
    }
}

/// Whether this session is locked (the lock screen is up). `None` when Windows
/// doesn't say.
pub fn session_locked() -> Option<bool> {
    let mut buf = ::windows::core::PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: the buffer comes from the call and is freed below; it holds a
    // WTSINFOEXW when the call succeeds and `bytes` says it is big enough.
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        )
        .ok()?;
        let out = if buf.is_null() || (bytes as usize) < std::mem::size_of::<WTSINFOEXW>() {
            None
        } else {
            let info = &*(buf.0 as *const WTSINFOEXW);
            if info.Level != 1 {
                None
            } else {
                // WTS_SESSIONSTATE_LOCK is 0, WTS_SESSIONSTATE_UNLOCK is 1.
                match info.Data.WTSInfoExLevel1.SessionFlags {
                    0 => Some(true),
                    1 => Some(false),
                    _ => None,
                }
            }
        };
        WTSFreeMemory(buf.0.cast());
        out
    }
}

/// The input desktop's name, when this program may open it (the secure
/// desktop of prompts and the lock screen can't be opened by a user program).
fn input_desktop_name() -> Option<String> {
    // SAFETY: plain calls; the handle is closed.
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
        let mut name = [0u16; 64];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            (name.len() * 2) as u32,
            Some(&mut needed),
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        if !ok {
            return None;
        }
        let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        Some(String::from_utf16_lossy(&name[..end]))
    }
}

/// Which screen gets the mouse and keyboard now.
pub fn input_desk() -> Desk {
    match input_desktop_name() {
        Some(n) if n.eq_ignore_ascii_case("Default") => Desk::Normal,
        // A prompt and the lock screen both live on the secure desktop: the
        // session's lock state tells them apart.
        _ => {
            if session_locked() == Some(true) {
                Desk::Locked
            } else {
                Desk::Secure
            }
        }
    }
}

/// The input desktop's state: `None` on the normal desktop.
pub fn desktop_blocked() -> Option<Blocked> {
    match input_desk() {
        Desk::Normal => None,
        Desk::Locked => Some(Blocked::Locked),
        Desk::Secure => Some(Blocked::SecureDesktop),
    }
}

/// Injects one key as its hardware scan code, with the extended flag where the key
/// has one (right Alt, right Ctrl, the arrows ...).
fn inject_key(key: Key, down: bool) {
    let Some(scan) = to_windows(key) else { return };
    let mut flags = KEYEVENTF_SCANCODE;
    if scan & 0xE000 != 0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send_inputs(&[INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan & 0xFF,
                dwFlags: flags | KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: INJECTED_MARK,
            },
        },
    }]);
}

/// Whether a keyboard layout has AltGr: some character on it is typed with
/// Ctrl+Alt (Windows' AltGr). Only asks the layout; types nothing.
fn layout_has_altgr(hkl: HKL) -> bool {
    // Characters that live on AltGr in the layouts that have it (@ { [ \ | ~ $ €),
    // then the rest of printable ASCII for the others.
    const FIRST: [u16; 9] = [0x40, 0x7B, 0x5B, 0x5C, 0x7C, 0x7E, 0x24, 0x7D, 0x20AC];
    FIRST.iter().copied().chain(0x21..0x7F).any(|ch| {
        // SAFETY: plain call with a layout handle the system gave us.
        let r = unsafe { VkKeyScanExW(ch, hkl) };
        // High byte: 1 Shift, 2 Ctrl, 4 Alt. Ctrl+Alt is AltGr.
        r != -1 && (r >> 8) & 0x06 == 0x06
    })
}

/// The keyboard as the AltGr injector sees it: the foreground window's layout.
struct SystemKeys<'a> {
    layout: &'a Mutex<Option<(usize, bool)>>,
}

impl KeyboardState for SystemKeys<'_> {
    fn layout_has_altgr(&mut self) -> bool {
        // SAFETY: plain calls; with no foreground window, thread 0 gives this
        // thread's layout.
        let hkl = unsafe {
            let fg = GetForegroundWindow();
            GetKeyboardLayout(GetWindowThreadProcessId(fg, None))
        };
        let id = hkl.0 as usize;
        let mut cache = self.layout.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((h, has)) = *cache
            && h == id
        {
            return has;
        }
        let has = layout_has_altgr(hkl);
        *cache = Some((id, has));
        has
    }

    fn left_ctrl_down(&mut self) -> bool {
        // SAFETY: plain call.
        (unsafe { GetAsyncKeyState(i32::from(VK_LCONTROL.0)) } as u16) & 0x8000 != 0
    }

    fn inject(&mut self, key: Key, down: bool) {
        inject_key(key, down);
    }
}

impl InputSink for SendInputSink {
    fn key(&self, key: Key, down: bool) {
        if key == Key::MASK {
            // The other computer's switch hotkey: its modifiers were typed here.
            if down {
                inject_mask();
            }
            return;
        }
        let mut sys = SystemKeys {
            layout: &self.layout,
        };
        self.altgr
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .key(&mut sys, key, down);
    }

    fn button(&self, button: Button, down: bool) {
        let (flags, data) = match (button, down) {
            (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (Button::Back, true) => (MOUSEEVENTF_XDOWN, 1),
            (Button::Back, false) => (MOUSEEVENTF_XUP, 1),
            (Button::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
            (Button::Forward, false) => (MOUSEEVENTF_XUP, 2),
        };
        let accepted = send_inputs(&[mouse(0, 0, data, flags)]) == 1;
        if button == Button::Left {
            let count = if !accepted {
                &self.primary_rejected
            } else if down {
                &self.primary_down
            } else {
                &self.primary_up
            };
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn primary_totals(&self) -> Option<(u32, u32, u32)> {
        Some((
            self.primary_down.load(Ordering::Relaxed),
            self.primary_up.load(Ordering::Relaxed),
            self.primary_rejected.load(Ordering::Relaxed),
        ))
    }

    fn move_by(&self, dx: i32, dy: i32) {
        send_inputs(&[mouse(dx, dy, 0, MOUSEEVENTF_MOVE)]);
    }

    fn move_on_entry(&self, _delta: (i32, i32), point: (i32, i32), bounds: crate::layout::Rect) {
        use ::windows::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_VIRTUALDESK,
        };
        let axis = |p: i32, start: i32, span: i32| {
            // Aim at the centre of the pixel's 16-bit bucket, including
            // negative coordinates on monitors left or above the primary.
            (((i64::from(p) - i64::from(start)) * 65536 + 32768) / i64::from(span.max(1)))
                .clamp(0, 65535) as i32
        };
        send_inputs(&[mouse(
            axis(point.0, bounds.x, bounds.w),
            axis(point.1, bounds.y, bounds.h),
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )]);
    }

    fn wheel(&self, dx: i32, dy: i32) {
        let mut v = Vec::new();
        if dy != 0 {
            v.push(mouse(0, 0, dy, MOUSEEVENTF_WHEEL));
        }
        if dx != 0 {
            v.push(mouse(0, 0, dx, MOUSEEVENTF_HWHEEL));
        }
        if !v.is_empty() {
            send_inputs(&v);
        }
    }

    fn warp(&self, x: i32, y: i32) {
        set_cursor(x, y);
    }

    fn cursor(&self) -> Option<(i32, i32)> {
        cursor_pos()
    }

    fn screens(&self) -> Screens {
        screens()
    }

    fn blocked(&self) -> Option<Blocked> {
        match self.desk() {
            Desk::Normal => None,
            Desk::Locked => Some(Blocked::Locked),
            Desk::Secure => Some(Blocked::SecureDesktop),
        }
    }

    fn desk(&self) -> Desk {
        let mut c = self.blocked_cache.lock().unwrap_or_else(|p| p.into_inner());
        if let (Some(t), d) = *c
            && t.elapsed() < Duration::from_millis(200)
        {
            return d;
        }
        let d = input_desk();
        *c = (Some(Instant::now()), d);
        d
    }
}

/// Free space for this user on the drive that holds `dir` (or the nearest folder
/// above it that exists).
pub fn free_space(dir: &std::path::Path) -> Option<u64> {
    use ::windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut at = Some(dir);
    while let Some(d) = at {
        if d.is_dir() {
            let mut free = 0u64;
            // SAFETY: a valid path and out value.
            let ok = unsafe {
                GetDiskFreeSpaceExW(
                    &::windows::core::HSTRING::from(d.as_os_str()),
                    Some(&mut free),
                    None,
                    None,
                )
            };
            return ok.is_ok().then_some(free);
        }
        at = d.parent();
    }
    None
}

/// The clipboard's change number (cheap).
pub fn clipboard_sequence() -> u64 {
    // SAFETY: plain call.
    u64::from(unsafe { GetClipboardSequenceNumber() })
}

#[cfg(test)]
mod watchdog_tests {
    use super::*;

    #[test]
    #[ignore = "real cursor and temporary speed profile, Windows Sandbox only"]
    fn sandbox_mac_entry_at_high_speed_preserves_pixels_at_the_wall() {
        use crate::layout::{Arrival, Side};
        use ::windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETMOUSE, SPI_GETMOUSESPEED, SPI_SETMOUSE, SPI_SETMOUSESPEED,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };
        if !crate::platform::windows_drag::real::in_sandbox() {
            return;
        }
        struct GuestSpeed {
            speed: u32,
            mouse: [i32; 3],
        }
        impl Drop for GuestSpeed {
            fn drop(&mut self) {
                // SAFETY: restore only these two values on the isolated test desktop.
                unsafe {
                    let _ = SystemParametersInfoW(
                        SPI_SETMOUSESPEED,
                        0,
                        Some(self.speed as usize as *mut _),
                        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                    );
                    let _ = SystemParametersInfoW(
                        SPI_SETMOUSE,
                        0,
                        Some(self.mouse.as_mut_ptr().cast()),
                        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                    );
                }
            }
        }
        let mut speed = 0u32;
        let mut mouse = [0i32; 3];
        // SAFETY: sized out pointers, exclusively in the disposable guest.
        unsafe {
            SystemParametersInfoW(
                SPI_GETMOUSESPEED,
                0,
                Some((&mut speed as *mut u32).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .unwrap();
            SystemParametersInfoW(
                SPI_GETMOUSE,
                0,
                Some(mouse.as_mut_ptr().cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .unwrap();
        }
        let _restore = GuestSpeed { speed, mouse };
        let mut enhanced = [6i32, 10, 1];
        // SAFETY: SPI_SETMOUSESPEED takes an integer and SPI_SETMOUSE takes three
        // integers. Neither change is persisted or broadcast.
        unsafe {
            SystemParametersInfoW(
                SPI_SETMOUSESPEED,
                0,
                Some(19usize as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .unwrap();
            SystemParametersInfoW(
                SPI_SETMOUSE,
                0,
                Some(enhanced.as_mut_ptr().cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .unwrap();
        }
        let sink = SendInputSink::new();
        let screen = sink.screens();
        let start = screen.entry_point(Side::Left, 1030. / 1439., 16.);
        sink.warp(start.0, start.1);
        std::thread::sleep(Duration::from_millis(90));
        sink.move_by(50, -28);
        std::thread::sleep(Duration::from_millis(90));
        println!(
            "Accelerated relative sample from {start:?}: {:?}",
            sink.cursor()
        );
        for side in [Side::Left, Side::Right] {
            let dx = if side == Side::Left { 50 } else { -50 };
            for f in [0.09, 0.28, 0.50, 1030. / 1439., 0.88] {
                for dy in [-28, 0, 23, -1030, 1040] {
                    let entry = screen.entry_point(side, f, 16.);
                    sink.warp(entry.0, entry.1);
                    let now = Instant::now();
                    let rule = Arrival::new(now, entry, side, &screen).unwrap();
                    let delta = rule.motion(now, entry, (dx, dy)).unwrap();
                    let target = screen.clamp(entry.0 + delta.0, entry.1 + delta.1);
                    sink.move_on_entry(delta, target, screen.bounds());
                    std::thread::sleep(Duration::from_millis(22));
                    let expected =
                        screen.clamp(entry.0 + dx, entry.1 + if dy.abs() > 1000 { 0 } else { dy });
                    assert_eq!(
                        sink.live_cursor(),
                        Some(expected),
                        "entry {entry:?}, raw ({dx},{dy})"
                    );
                }
            }
        }
        println!("50 high-speed Windows entries matched the intended point exactly.");
    }

    #[test]
    #[ignore = "real cursor, Windows Sandbox only"]
    fn sandbox_repeated_handoffs_keep_the_exact_row_on_both_edges() {
        use crate::layout::Side;
        if !crate::platform::windows_drag::real::in_sandbox() {
            return;
        }
        let hook = HookSource::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        hook.start(tx).unwrap();
        let screens = hook.screens();
        let pin = screens.center();
        let sink = SendInputSink::new();
        for side in [Side::Left, Side::Right] {
            for f in [0.05, 0.3, 0.49, 0.73, 0.95] {
                let expected = screens.entry_point(side, f, 16.);
                hook.set_grab(Some(Grab {
                    pin,
                    pass_up: Vec::new(),
                }));
                std::thread::sleep(Duration::from_millis(55));
                assert_eq!(cursor_pos(), Some(pin));
                hook.finish_grab(expected);
                std::thread::sleep(Duration::from_millis(75));
                assert_eq!(
                    cursor_pos(),
                    Some(expected),
                    "wrong handback at {side:?} {f}"
                );
                sink.warp(pin.0, pin.1);
                sink.warp(expected.0, expected.1);
                std::thread::sleep(Duration::from_millis(50));
                assert_eq!(
                    sink.live_cursor(),
                    Some(expected),
                    "wrong entry at {side:?} {f}"
                );
                let dx = if side == Side::Left { 80 } else { -80 };
                for step in [dx, dx, -dx] {
                    sink.move_by(step, 0);
                }
                std::thread::sleep(Duration::from_millis(55));
                assert_eq!(sink.live_cursor().unwrap().1, expected.1);
            }
        }
        hook.stop();
    }

    #[test]
    #[ignore = "real cursor, Windows Sandbox only"]
    fn sandbox_push_beyond_a_clamped_wall_but_never_skate_along_it() {
        use crate::layout::{Edge, EdgeRules, Side};
        if !crate::platform::windows_drag::real::in_sandbox() {
            return;
        }
        let hook = HookSource::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        hook.start(tx).unwrap();
        let screens = hook.screens();
        let edge_pos = screens.entry_point(Side::Left, 0.5, 0.0);
        hook.warp(edge_pos.0, edge_pos.1);
        std::thread::sleep(Duration::from_millis(100));
        while rx.try_recv().is_ok() {}
        let mut edge = Edge::new(Side::Left, EdgeRules::default());
        let mut step = |dx, dy| {
            let mut input = mouse(dx, dy, 0, MOUSEEVENTF_MOVE);
            input.Anonymous.mi.dwExtraInfo = 0;
            send_inputs(&[input]);
            std::thread::sleep(Duration::from_millis(18));
            while let Ok(event) = rx.try_recv() {
                if let Captured::Move { pos, delta } = event
                    && edge.on_move(Instant::now(), &screens, pos, delta).is_some()
                {
                    return true;
                }
            }
            false
        };
        for _ in 0..20 {
            assert!(!step(0, 3), "sliding along an edge crossed it");
        }
        assert!(!step(-120, 0), "one hard impact crossed the edge");
        assert!(
            (0..24).any(|_| step(-5, 0)),
            "Windows failed to report continued pressure"
        );
        hook.stop();
    }

    #[test]
    #[ignore = "real cursor, Windows Sandbox only"]
    fn sandbox_old_display_hides_cursor_until_real_input_or_entry() {
        use crate::platform::windows_drag::real::in_sandbox;
        if !in_sandbox() {
            return;
        }
        let hook = HookSource::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        hook.start(tx).unwrap();
        let pin = hook.screens().center();
        let wait = |expected| {
            let start = Instant::now();
            while hook.visible() != Some(expected) && start.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(25));
            }
            assert_eq!(hook.visible(), Some(expected));
        };
        hook.set_grab(Some(Grab {
            pin,
            pass_up: vec![],
        }));
        wait(false);
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(cursor_pos(), Some(pin));
        hook.warp(pin.0 + 80, pin.1);
        hook.set_grab(None);
        wait(true);
        hook.park(true);
        wait(false);
        let mut move_input = mouse(12, 0, 0, MOUSEEVENTF_MOVE);
        // SAFETY: this is a MOUSEINPUT, not a keyboard record. The Sandbox's
        // synthetic physical movement has no Link marker.
        move_input.Anonymous.mi.dwExtraInfo = 0;
        send_inputs(&[move_input]);
        wait(true);
        assert!(!hook.parked());
        hook.park(true);
        wait(false);
        hook.stop();
        wait(true);
    }

    /// The watch is "dropped" once real input is newer than anything the hooks saw
    /// by more than the lag limit, and not before (a slow moment is no drop).
    #[test]
    fn input_the_hooks_never_saw_means_windows_dropped_them() {
        assert!(!hooks_look_dropped(10_000, 10_000));
        assert!(!hooks_look_dropped(10_000 + WATCHDOG_LAG_MS, 10_000));
        assert!(hooks_look_dropped(10_000 + WATCHDOG_LAG_MS + 1, 10_000));
        // The hooks are ahead of the system's last input (their own injected
        // events): never a drop.
        assert!(!hooks_look_dropped(10_000, 12_000));
        // GetTickCount wraps every 49 days: still right across the wrap.
        assert!(hooks_look_dropped(500, u32::MAX - 1000));
        assert!(!hooks_look_dropped(100, u32::MAX - 100));
    }

    /// "Promptly": a dropped hook is noticed and put back within about 1.2 s of
    /// the next input, well under the 3 s a person gives a stuck mouse.
    #[test]
    fn a_dropped_watch_is_back_within_about_a_second_and_a_quarter() {
        let worst = u64::from(WATCHDOG_LAG_MS) + WATCHDOG_EVERY.as_millis() as u64;
        assert!(worst <= 1_250, "{worst} ms");
        assert!(
            WATCHDOG_KICK_EVERY >= Duration::from_secs(1),
            "not a re-install storm"
        );
    }
}
