//! Edge can tear a tab into a native window instead of starting an OLE
//! drag. Remember only whether the live press began on a browser tab.
//! Do not sample the address until that gesture pushes through a Link edge.
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering},
    mpsc::{SyncSender, sync_channel},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, POINT},
        System::{Com::*, Threading::*, Variant::VARIANT},
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::PWSTR,
};

static WORKER: OnceLock<SyncSender<(u32, POINT)>> = OnceLock::new();
static PRESS: AtomicU32 = AtomicU32::new(0);
static TAB: AtomicU32 = AtomicU32::new(0);
static PROCESS: AtomicU32 = AtomicU32::new(0);

pub(super) fn start() {
    WORKER.get_or_init(|| {
        let (tx, rx) = sync_channel::<(u32, POINT)>(1);
        let _ = std::thread::Builder::new()
            .name("evani-tab".into())
            .spawn(move || {
                // SAFETY: this dedicated thread owns and releases its UIA clients.
                unsafe {
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                        return;
                    }
                    while let Ok((id, point)) = rx.recv() {
                        let root = GetAncestor(WindowFromPoint(point), GA_ROOT);
                        let Some(pid) = browser_process(root) else {
                            continue;
                        };
                        let Ok(uia) = CoCreateInstance::<_, IUIAutomation>(
                            &CUIAutomation,
                            None,
                            CLSCTX_INPROC_SERVER,
                        ) else {
                            continue;
                        };
                        let (Ok(mut item), Ok(walker)) =
                            (uia.ElementFromPoint(point), uia.ControlViewWalker())
                        else {
                            continue;
                        };
                        for _ in 0..8 {
                            let Ok(kind) = item.CurrentControlType() else {
                                break;
                            };
                            if kind == UIA_DocumentControlTypeId {
                                break;
                            }
                            if kind == UIA_TabItemControlTypeId {
                                // Document tabs (ARIA widgets) are not browser tabs.
                                let mut parent = item;
                                for _ in 0..15 {
                                    let Ok(next) = walker.GetParentElement(&parent) else {
                                        break;
                                    };
                                    if next.CurrentControlType().ok()
                                        == Some(UIA_DocumentControlTypeId)
                                    {
                                        break;
                                    }
                                    if next.CurrentNativeWindowHandle().ok() == Some(root) {
                                        if PRESS.load(Ordering::Acquire) == id {
                                            PROCESS.store(pid, Ordering::Relaxed);
                                            TAB.store(id, Ordering::Release);
                                        }
                                        break;
                                    }
                                    parent = next;
                                }
                                break;
                            }
                            let Ok(next) = walker.GetParentElement(&item) else {
                                break;
                            };
                            item = next;
                        }
                    }
                    CoUninitialize();
                }
            });
        tx
    });
}

// Never wait or invoke UI Automation in the low-level hook.
pub(super) fn button(down: bool, pt: POINT) {
    let id = PRESS.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    TAB.store(0, Ordering::Release);
    if down && let Some(tx) = WORKER.get() {
        let _ = tx.try_send((id, pt));
    }
}
pub(super) fn active() -> bool {
    let tab = TAB.load(Ordering::Acquire);
    tab != 0 && tab == PRESS.load(Ordering::Acquire)
}

fn browser_process(hwnd: HWND) -> Option<u32> {
    let mut name = [0u16; 64];
    // SAFETY: bounded UTF16 buffers. Only a browser window is eligible.
    unsafe {
        let n = GetClassNameW(hwnd, &mut name);
        if n <= 0 || String::from_utf16_lossy(&name[..n as usize]) != "Chrome_WidgetWin_1" {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        let path = String::from_utf16_lossy(&path[..len as usize]).to_ascii_lowercase();
        (path.ends_with("\\msedge.exe") || path.ends_with("\\chrome.exe")).then_some(pid)
    }
}

/// Called on the catcher's OLE apartment, once at a deliberate crossing.
pub(super) fn address() -> Option<String> {
    if !active() {
        return None;
    }
    // SAFETY: all COM calls stay on the calling thread. Search only native
    // browser toolbars. Never read a document, password or arbitrary edit field.
    unsafe {
        let hwnd = GetForegroundWindow();
        let pid = browser_process(hwnd)?;
        if pid != PROCESS.load(Ordering::Acquire) {
            return None;
        }
        let uia = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .ok()?;
        let root = uia.ElementFromHandle(hwnd).ok()?;
        let toolbar = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ToolBarControlTypeId.0),
            )
            .ok()?;
        let edit = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )
            .ok()?;
        let bars = root.FindAll(TreeScope_Descendants, &toolbar).ok()?;
        let walker = uia.ControlViewWalker().ok()?;
        'bars: for i in 0..bars.Length().ok()?.min(16) {
            let bar = bars.GetElement(i).ok()?;
            let mut parent = bar.clone();
            for level in 0..16 {
                if parent.CurrentControlType().ok()? == UIA_DocumentControlTypeId || level == 15 {
                    continue 'bars;
                }
                if parent.CurrentNativeWindowHandle().ok() == Some(hwnd) {
                    break;
                }
                parent = walker.GetParentElement(&parent).ok()?;
            }
            let Ok(input) = bar.FindFirst(TreeScope_Descendants, &edit) else {
                continue;
            };
            if input.CurrentIsPassword().ok()?.as_bool() {
                continue;
            }
            let key = input.CurrentAccessKey().ok()?.to_string();
            let shortcut = input.CurrentAcceleratorKey().ok()?.to_string();
            let label = input.CurrentName().ok()?.to_string();
            if !key.eq_ignore_ascii_case("ctrl+l")
                && !shortcut.eq_ignore_ascii_case("ctrl+l")
                && !label.eq_ignore_ascii_case("address and search bar")
            {
                continue;
            }
            let value: IUIAutomationValuePattern =
                input.GetCurrentPatternAs(UIA_ValuePatternId).ok()?;
            let url = value.CurrentValue().ok()?.to_string();
            if !active() || GetForegroundWindow() != hwnd {
                return None;
            }
            return crate::website::checked(&url);
        }
    }
    None
}

#[test]
#[ignore = "real Edge window in isolated Windows Sandbox only"]
fn sandbox_edge_tab_carries_the_exact_address() {
    use std::{thread::sleep, time::Duration};
    if !super::windows_drag::real::in_sandbox() {
        return;
    }
    let edge =
        std::path::Path::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe");
    let url = "https://example.org/handoff?first=1&second=2#mac";
    let profile = tempfile::tempdir().unwrap();
    // The Sandbox has no network and an empty disposable browser profile.
    let mut child = std::process::Command::new(edge)
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
            url,
            "about:blank",
        ])
        .spawn()
        .unwrap();
    start();
    // SAFETY: this test is restricted to the disposable Sandbox desktop.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let uia = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .unwrap();
        let tab = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_TabItemControlTypeId.0),
            )
            .unwrap();
        let mut found = false;
        for _ in 0..50 {
            sleep(Duration::from_millis(300));
            let hwnd = GetForegroundWindow();
            if browser_process(hwnd).is_none() {
                continue;
            }
            let Ok(root) = uia.ElementFromHandle(hwnd) else {
                continue;
            };
            let Ok(item) = root.FindFirst(TreeScope_Descendants, &tab) else {
                continue;
            };
            let Ok(r) = item.CurrentBoundingRectangle() else {
                continue;
            };
            if r.right <= r.left || r.bottom <= r.top {
                continue;
            }
            button(
                true,
                POINT {
                    x: (r.left + r.right) / 2,
                    y: (r.top + r.bottom) / 2,
                },
            );
            sleep(Duration::from_millis(220));
            let link = address();
            eprintln!("Edge tab recognized: {}, address: {link:?}", active());
            button(false, POINT::default());
            if link.as_deref() == Some(url) {
                // Now use the real hook, actual Edge tab tear-off and the
                // same edge catcher used during a cross-platform handoff.
                use crate::{
                    InputSink, InputSource,
                    drag::{Catch, FileDrag},
                    proto::Button,
                };
                let hook = super::windows::HookSource::new();
                let sink = super::windows::SendInputSink::new();
                let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                hook.start(tx).unwrap();
                sink.warp((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                sleep(Duration::from_millis(100));
                sink.button(Button::Left, true);
                sleep(Duration::from_millis(160));
                for _ in 0..15 {
                    sink.move_by(-20, 12);
                    sleep(Duration::from_millis(25));
                }
                let pos = sink.cursor().unwrap();
                let catch = super::windows_drag::OleDrag::new().catch(
                    pos,
                    crate::drag::CATCH_WAIT,
                    profile.path(),
                );
                sink.button(Button::Left, false);
                hook.stop();
                eprintln!("Edge drag at {pos:?} -> {catch:?}");
                found = catch == Catch::Website(url.to_string());
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(found, "Edge did not expose the active tab address");
    }
}
