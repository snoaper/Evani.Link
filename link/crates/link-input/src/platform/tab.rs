//! Browsers can tear a tab into a native window instead of starting an OLE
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
    core::{Interface, PWSTR},
};

static WORKER: OnceLock<SyncSender<(u32, POINT)>> = OnceLock::new();
static PRESS: AtomicU32 = AtomicU32::new(0);
static TAB: AtomicU32 = AtomicU32::new(0);
static PROCESS: AtomicU32 = AtomicU32::new(0);
static CHECKING: AtomicU32 = AtomicU32::new(0);

struct Probe(u32);
impl Drop for Probe {
    fn drop(&mut self) {
        let _ = CHECKING.compare_exchange(self.0, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

fn automation() -> Option<IUIAutomation> {
    // SAFETY: both callers have initialised their own COM apartment. A busy
    // browser must not hold up the catcher for UIA's multi-second defaults.
    unsafe {
        let api =
            CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .ok()?;
        api.SetConnectionTimeout(250).ok()?;
        api.SetTransactionTimeout(180).ok()?;
        api.cast().ok()
    }
}

pub(super) fn start() {
    WORKER.get_or_init(|| {
        let (tx, rx) = sync_channel::<(u32, POINT)>(1);
        let _ = std::thread::Builder::new()
            .name("evani-tab".into())
            .spawn(move || {
                // SAFETY: this dedicated thread owns and releases its UIA clients.
                unsafe {
                    use windows::Win32::UI::HiDpi::{
                        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
                    };
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                        return;
                    }
                    while let Ok((id, point)) = rx.recv() {
                        let _probe = Probe(id);
                        if id != PRESS.load(Ordering::Acquire) {
                            continue;
                        }
                        let root = GetAncestor(WindowFromPoint(point), GA_ROOT);
                        let Some(pid) = browser_process(root) else {
                            continue;
                        };
                        let Some(uia) = automation() else {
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
    CHECKING.store(0, Ordering::Release);
    if down && let Some(tx) = WORKER.get() {
        CHECKING.store(id, Ordering::Release);
        if tx.try_send((id, pt)).is_err() {
            drop(Probe(id));
        }
    }
}
pub(super) fn active() -> bool {
    let tab = TAB.load(Ordering::Acquire);
    tab != 0 && tab == PRESS.load(Ordering::Acquire)
}
pub(super) fn pending() -> bool {
    let checking = CHECKING.load(Ordering::Acquire);
    checking != 0 && checking == PRESS.load(Ordering::Acquire)
}

fn browser_window(class: &str, path: &str) -> bool {
    let exe = path.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
    match class {
        "Chrome_WidgetWin_1" => matches!(
            exe.as_str(),
            "msedge.exe" | "chrome.exe" | "brave.exe" | "vivaldi.exe" | "opera.exe"
        ),
        "MozillaWindowClass" => exe == "firefox.exe",
        _ => false,
    }
}

fn browser_process(hwnd: HWND) -> Option<u32> {
    let mut name = [0u16; 64];
    // SAFETY: bounded UTF16 buffers. Only a browser window is eligible.
    unsafe {
        let n = GetClassNameW(hwnd, &mut name);
        if n <= 0 {
            return None;
        }
        let class = String::from_utf16_lossy(&name[..n as usize]);
        if !matches!(class.as_str(), "Chrome_WidgetWin_1" | "MozillaWindowClass") {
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
        let path = String::from_utf16_lossy(&path[..len as usize]);
        browser_window(&class, &path).then_some(pid)
    }
}

/// Edge often hides the scheme and a leading www. in the unfocused toolbar.
/// Match that view to the browser's own URL, including its path, query and
/// fragment. Never invent a scheme, upgrade HTTP or infer the missing path.
fn matching_page(display: &str, address: &str) -> Option<String> {
    let address = crate::website::checked(address)?;
    let (scheme, _) = address.split_once("://")?;
    let display = display.trim();
    if display.is_empty()
        || display.len() > 8192
        || display.starts_with(['/', '\\'])
        || display
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | '"'))
    {
        return None;
    }
    let shown = display.replace(' ', "%20");
    for prefix in ["", "www."] {
        let candidate = format!("{scheme}://{prefix}{shown}");
        if crate::website::checked(&candidate).as_deref() == Some(&address) {
            return Some(address);
        }
    }
    None
}

fn complete_address(
    uia: &IUIAutomation,
    root: &IUIAutomationElement,
    display: &str,
) -> Option<String> {
    if let Some(full) = crate::website::checked(display) {
        return Some(full);
    }
    if display.is_empty() || display.len() > 8192 {
        return None;
    }
    // SAFETY: this is the foreground browser and this thread's COM client.
    // In the document-only tree, direct children are top-level documents.
    // Chromium exposes their URL as the Value property. Never read a text
    // range, an embedded frame, the contents of the page or the clipboard.
    unsafe {
        let documents = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_DocumentControlTypeId.0),
            )
            .ok()?;
        let walker = uia.CreateTreeWalker(&documents).ok()?;
        let mut page = walker.GetFirstChildElement(root).ok()?;
        for _ in 0..4 {
            if !page.CurrentIsPassword().ok()?.as_bool()
                && let Ok(value) =
                    page.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(url) = value.CurrentValue()
                && let Some(address) = matching_page(display, &url.to_string())
            {
                return Some(address);
            }
            page = walker.GetNextSiblingElement(&page).ok()?;
        }
    }
    None
}

#[test]
fn address_requires_a_matching_complete_browser_url() {
    for (display, url) in [
        (
            "127.0.0.1:8080/work%20item?first=a&second=b#detail",
            "http://127.0.0.1:8080/work%20item?first=a&second=b#detail",
        ),
        ("example.org", "https://www.example.org/"),
        ("example.org/a b?p=42#x", "https://example.org/a%20b?p=42#x"),
        (
            "example.org/?next=https://other.example/",
            "http://example.org/?next=https://other.example/",
        ),
    ] {
        assert_eq!(matching_page(display, url).as_deref(), Some(url));
    }
    for (display, url) in [
        ("example.org/private", "https://wrong.example/private"),
        ("example.org/a", "https://example.org/b"),
        ("example.org/", "https://example.org/?private=1"),
        ("example.org/#a", "https://example.org/#b"),
        ("example.org", "file:///example.org"),
        ("search phrase", "https://example.org/"),
        ("example.org", "https://name:password@example.org/"),
        ("edge://settings", "https://example.org/"),
    ] {
        assert!(matching_page(display, url).is_none());
    }
}

/// Called on the catcher's OLE apartment, once at a deliberate crossing.
pub(super) fn address() -> Option<String> {
    let gesture = PRESS.load(Ordering::Acquire);
    // A tab can sit almost flush with the edge. Give the worker a bounded
    // chance to finish this press. Never wait on the input hook thread.
    let until = std::time::Instant::now() + std::time::Duration::from_millis(100);
    while gesture != 0
        && CHECKING.load(Ordering::Acquire) == gesture
        && std::time::Instant::now() < until
    {
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    if gesture == 0 || TAB.load(Ordering::Acquire) != gesture || !active() {
        return None;
    }
    // SAFETY: all COM calls stay on the calling thread. Start only from
    // a verified native browser toolbar and its address control.
    unsafe {
        let hwnd = GetForegroundWindow();
        let pid = browser_process(hwnd)?;
        if pid != PROCESS.load(Ordering::Acquire) {
            return None;
        }
        let uia = automation()?;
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
            let Ok(fields) = bar.FindAll(TreeScope_Descendants, &edit) else {
                continue;
            };
            for j in 0..fields.Length().ok()?.min(8) {
                let input = fields.GetElement(j).ok()?;
                if input.CurrentIsPassword().ok()?.as_bool() {
                    continue;
                }
                let id = input.CurrentAutomationId().unwrap_or_default().to_string();
                let class = input.CurrentClassName().unwrap_or_default().to_string();
                let key = input.CurrentAccessKey().unwrap_or_default().to_string();
                let shortcut = input
                    .CurrentAcceleratorKey()
                    .unwrap_or_default()
                    .to_string();
                let label = input.CurrentName().unwrap_or_default().to_string();
                if !key.eq_ignore_ascii_case("ctrl+l")
                    && !shortcut.eq_ignore_ascii_case("ctrl+l")
                    && !label.eq_ignore_ascii_case("address and search bar")
                    && !id.eq_ignore_ascii_case("addressEditBox")
                    && id != "urlbar-input"
                    && class != "OmniboxViewViews"
                {
                    continue;
                }
                let value: IUIAutomationValuePattern =
                    input.GetCurrentPatternAs(UIA_ValuePatternId).ok()?;
                let display = value.CurrentValue().ok()?.to_string();
                let url = complete_address(&uia, &root, &display)?;
                if PRESS.load(Ordering::Acquire) != gesture || GetForegroundWindow() != hwnd {
                    return None;
                }
                return Some(url);
            }
        }
    }
    None
}

#[test]
fn tab_source_requires_the_browser_window_and_process_together() {
    for browser in ["msedge", "chrome", "BRAVE", "opera", "Vivaldi"] {
        assert!(browser_window(
            "Chrome_WidgetWin_1",
            &format!(r"C:\app\{browser}.exe")
        ));
    }
    assert!(browser_window(
        "MozillaWindowClass",
        r"C:\Firefox\firefox.exe"
    ));
    assert!(!browser_window(
        "Chrome_WidgetWin_1",
        r"C:\app\notmsedge.exe"
    ));
    assert!(!browser_window(
        "Chrome_WidgetWin_1",
        r"C:\app\electron.exe"
    ));
    assert!(!browser_window("Notepad", r"C:\app\chrome.exe"));
}

#[cfg(test)]
#[path = "../../tests/support/edge.rs"]
mod edge;
#[cfg(test)]
use edge::sandbox_browser;

#[test]
#[ignore = "real Edge window in isolated Windows Sandbox only"]
fn sandbox_edge_tab_carries_the_exact_address() {
    use std::{thread::sleep, time::Duration};
    if !super::windows_drag::real::in_sandbox() {
        return;
    }
    let active_url = "https://example.org/handoff?first=1&second=2#mac";
    let other_url = "https://example.org/other?from=background#companion";
    let profile = tempfile::tempdir().unwrap();
    // The Sandbox has no network and an empty disposable browser profile.
    let mut child = sandbox_browser(&profile.path().join("guard"))
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .args([active_url, other_url])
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
        // Use the very same window for both drags. This also proves that the
        // first tab didn't disappear when the native tear-off was cancelled.
        let mut count = 0;
        for (background, url) in [(false, active_url), (true, other_url)] {
            for _ in 0..50 {
                sleep(Duration::from_millis(300));
                let hwnd = GetForegroundWindow();
                if browser_process(hwnd).is_none() {
                    continue;
                }
                let Ok(root) = uia.ElementFromHandle(hwnd) else {
                    continue;
                };
                let Ok(items) = root.FindAll(TreeScope_Descendants, &tab) else {
                    continue;
                };
                if items.Length().unwrap_or_default() < 2 {
                    continue;
                }
                let Ok(item) = items.GetElement(0) else {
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
                if link.as_deref() == Some(active_url) {
                    // Now use the real hook, actual Edge tab tear-off and the
                    // same edge catcher used during a cross-platform handoff.
                    use crate::{
                        InputSink, InputSource,
                        drag::{Catch, FileDrag},
                        proto::Button,
                    };
                    let r = if background {
                        let Ok(second) = items.GetElement(1) else {
                            continue;
                        };
                        let Ok(rect) = second.CurrentBoundingRectangle() else {
                            continue;
                        };
                        if rect.right <= rect.left || rect.bottom <= rect.top {
                            continue;
                        }
                        rect
                    } else {
                        r
                    };
                    let hook = super::windows::HookSource::new();
                    let sink = super::windows::SendInputSink::new();
                    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                    hook.start(tx).unwrap();
                    sink.warp((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                    sleep(Duration::from_millis(100));
                    let press = |down| {
                        if background {
                            // Exercise the unmarked mouse path too. This test can
                            // only run inside the disposable sandbox above.
                            use windows::Win32::UI::Input::KeyboardAndMouse::*;
                            let event = INPUT {
                                r#type: INPUT_MOUSE,
                                Anonymous: INPUT_0 {
                                    mi: MOUSEINPUT {
                                        dwFlags: if down {
                                            MOUSEEVENTF_LEFTDOWN
                                        } else {
                                            MOUSEEVENTF_LEFTUP
                                        },
                                        ..Default::default()
                                    },
                                },
                            };
                            assert_eq!(SendInput(&[event], std::mem::size_of::<INPUT>() as i32), 1);
                        } else {
                            sink.button(Button::Left, down);
                        }
                    };
                    press(true);
                    sleep(Duration::from_millis(if background { 55 } else { 160 }));
                    for _ in 0..25 {
                        sink.move_by(-20, 12);
                        sleep(Duration::from_millis(25));
                    }
                    let pos = sink.cursor().unwrap();
                    let catch = super::windows_drag::OleDrag::new().catch(
                        pos,
                        crate::drag::CATCH_WAIT,
                        profile.path(),
                    );
                    press(false);
                    hook.stop();
                    eprintln!("Edge drag at {pos:?} -> {catch:?}");
                    if catch == Catch::Website(url.to_string()) {
                        count += 1;
                    }
                    break;
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            count, 2,
            "Both the active tab and the background tab must carry their own address"
        );
    }
}

#[test]
#[ignore = "Windows Sandbox only, opens a local no-script page in its default browser"]
fn sandbox_website_opens_in_the_registered_browser() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread::sleep,
        time::{Duration, Instant},
    };
    if !super::windows_drag::real::in_sandbox() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let path = "/handoff%20here?first=one&second=two";
    let url = format!(
        "http://{}{path}#exact-fragment",
        listener.local_addr().unwrap()
    );
    let dir = tempfile::tempdir().unwrap();
    // The guest starts with a new default profile. Do not select or change
    // its URL associations. Only the OS gets to open the dropped address.
    let mut child = sandbox_browser(&dir.path().join("guard"))
        .arg("about:blank")
        .spawn()
        .unwrap();
    sleep(Duration::from_secs(4));
    assert!(crate::website::open(&url));
    let (mut requested, mut fragment) = (false, false);
    // A server never receives the #fragment. Only the matching :target rule
    // issues the second request. No script, automation focus or clipboard is
    // needed to prove that the *browser* navigated to the correct section.
    let page = r#"<!doctype html><meta charset="utf-8"><title>Link sandbox</title>
        <style>#exact-fragment:target { background-image:url(/exact-anchor-hit) }</style>
        <div id="exact-fragment">Link</div>"#;
    let end = Instant::now() + Duration::from_secs(18);
    while Instant::now() < end && !(requested && fragment) {
        let Ok((mut client, _)) = listener.accept() else {
            sleep(Duration::from_millis(50));
            continue;
        };
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut bytes = [0; 4096];
        let len = client.read(&mut bytes).unwrap_or_default();
        let request = String::from_utf8_lossy(&bytes[..len]);
        if request.starts_with(&format!("GET {path} HTTP/")) {
            requested = true;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src 'self'\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
                page.len()
            );
            client.write_all(response.as_bytes()).unwrap();
        } else {
            fragment |= requested && request.starts_with("GET /exact-anchor-hit HTTP/");
            let _ = client.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        requested,
        "The registered browser did not request the exact path and query"
    );
    assert!(fragment, "The browser did not reach the matching fragment");
    println!("Registered browser received the exact path, query and fragment.");
}
