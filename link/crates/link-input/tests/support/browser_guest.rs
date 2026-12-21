//! Mac Bluetooth in a disposable Windows guest. An emulated Mac controls
//! an actual Edge window over Link, tears off a tab, and receives it back.
use super::*;
use link_input::{
    InputSink, Os,
    platform::{
        windows::{HookSource, SendInputSink},
        windows_drag::OleDrag,
    },
    proto::Button,
};
use std::{
    io::{Read, Write},
    net::TcpListener,
};
use windows::Win32::{
    System::{Com::*, Variant::VARIANT},
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

struct TestBrowser(std::process::Child);
impl Drop for TestBrowser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn local_mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32) {
    assert!(edge::in_guest());
    let event = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    // SAFETY: this test is explicitly gated to the isolated Windows guest.
    // An unmarked event follows the physical mouse path through the real hook.
    assert_eq!(
        unsafe { SendInput(&[event], std::mem::size_of::<INPUT>() as i32) },
        1
    );
}

fn stage(name: &str) {
    eprintln!("Tab handoff test: {name}");
    // Keep progress visible in the isolated guest even if a native dialog
    // holds a browser window open after an assertion.
    if edge::in_guest() {
        let _ = std::fs::write(r"C:\evani\out\tab-stage.txt", name);
    }
}

fn test_page() -> (String, Arc<AtomicU64>) {
    let submissions = Arc::new(AtomicU64::new(0));
    let count = submissions.clone();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let address = format!(
        "http://{}/work%20item?first=a&second=b#detail",
        socket.local_addr().unwrap()
    );
    std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            let Ok((mut client, _)) = socket.accept() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            client
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut data = [0; 2048];
            let n = client.read(&mut data).unwrap_or_default();
            if data[..n].starts_with(b"POST /clicked HTTP/") {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = client.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                continue;
            }
            if !data[..n].starts_with(b"GET /work%20item?first=a&second=b HTTP/") {
                continue;
            }
            let page = "<!doctype html><title>Link tab source</title><form id='detail' method='post' action='/clicked'><button>Link primary test</button></form>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: default-src 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
                page.len()
            );
            let _ = client.write_all(response.as_bytes());
        }
    });
    (address, submissions)
}

fn find_tab() -> (i32, i32) {
    find_control(UIA_TabItemControlTypeId.0, "Link tab source")
}

fn find_control(kind: i32, name: &str) -> (i32, i32) {
    assert!(edge::in_guest());
    // SAFETY: this thread owns its COM client. Only the named test controls
    // in the disposable Edge profile are eligible.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let client =
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .unwrap();
        let condition = client
            .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind))
            .unwrap();
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(300));
            let Ok(root) = client.ElementFromHandle(GetForegroundWindow()) else {
                continue;
            };
            let Ok(items) = root.FindAll(TreeScope_Descendants, &condition) else {
                continue;
            };
            for i in 0..items.Length().unwrap_or_default() {
                let Ok(tab) = items.GetElement(i) else {
                    continue;
                };
                if !tab
                    .CurrentName()
                    .unwrap_or_default()
                    .to_string()
                    .contains(name)
                {
                    continue;
                }
                let r = tab.CurrentBoundingRectangle().unwrap();
                if r.right > r.left && r.bottom > r.top {
                    return ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                }
            }
        }
        panic!("Edge did not show {name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "real native tab and hooks on the disposable Windows Sandbox desktop only"]
async fn sandbox_edge_tab_returns_to_the_mouse_owner_through_link() {
    assert!(edge::in_guest(), "requires Windows Sandbox");
    stage("starting loopback endpoints");
    let ea = tokio::time::timeout(Duration::from_secs(12), endpoint())
        .await
        .unwrap();
    let eb = tokio::time::timeout(Duration::from_secs(12), endpoint())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let shelf: Shelf = Arc::default();
    let a = make("Mac", eb.id(), shelf.clone(), dir.path().join("a"));
    let sink = Arc::new(SendInputSink::new());
    let windows = System {
        source: Arc::new(HookSource::new()),
        sink: sink.clone(),
        clipboard: Arc::new(MemoryClipboard::default()),
        drag: Arc::new(OleDrag::new()),
    };
    let b = make_with_system(
        "PC",
        ea.id(),
        shelf,
        dir.path().join("b"),
        sink.screens(),
        Some(windows),
    );
    stage("connecting endpoints");
    let p = tokio::time::timeout(Duration::from_secs(15), connect_pair(ea, eb, dir, a, b))
        .await
        .unwrap();
    let mut cfg = p.a.svc.config();
    cfg.os = Os::Mac;
    p.a.svc.set_config(cfg);
    let mut cfg = p.b.svc.config();
    cfg.os = Os::Windows;
    p.b.svc.set_config(cfg);
    stage("starting the guest mouse listener");
    turn_on(&p);
    until("ready", 5000, || {
        peer_state(&p.a.svc) == Some(PeerState::Ready)
    })
    .await;
    stage("loading the local test tab");
    let temp = tempfile::tempdir().unwrap();
    let (url, submissions) = test_page();
    let _browser = TestBrowser(
        edge::sandbox_browser(&temp.path().join("guard"))
            .arg(format!("--user-data-dir={}", temp.path().display()))
            .args([url.as_str(), "about:blank"])
            .spawn()
            .unwrap(),
    );
    let tab = std::thread::spawn(find_tab).join().unwrap();
    stage("controlling Windows with the paired mouse");
    cross(&p).await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    sink.warp(tab.0, tab.1);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let press = |down| {
        p.a.source.feed(Captured::Button {
            button: Button::Left,
            down,
        })
    };
    stage("testing real Edge clicks from the Mac");
    press(true);
    press(false);
    let button =
        std::thread::spawn(|| find_control(UIA_ButtonControlTypeId.0, "Link primary test"))
            .join()
            .unwrap();
    sink.warp(button.0, button.1);
    tokio::time::sleep(Duration::from_millis(120)).await;
    for (i, delay) in [0, 420, 40].into_iter().enumerate() {
        press(true);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            assert_eq!(submissions.load(Ordering::SeqCst), i as u64);
        }
        press(false);
        until("Edge received the paired click", 2500, || {
            submissions.load(Ordering::SeqCst) == i as u64 + 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(p.a.source.grabbed());
    }
    assert_eq!(submissions.load(Ordering::SeqCst), 3);
    assert_eq!(sink.primary_totals(), Some((4, 4, 0)));
    println!("Edge submitted one local form per remote left click, only on release.");
    sink.warp(tab.0, tab.1);
    tokio::time::sleep(Duration::from_millis(120)).await;
    stage("tearing off the tab");
    press(true);
    tokio::time::sleep(Duration::from_millis(130)).await;
    for i in 0..90 {
        if !p.a.source.grabbed() {
            break;
        }
        p.a.source.move_by(-16, if i < 8 { 16 } else { 0 });
        tokio::time::sleep(Duration::from_millis(17)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    println!(
        "Dragged native Edge tab from {tab:?}, Windows cursor {:?}, controller grabbed {}, return badge {:?}",
        sink.cursor(),
        p.a.source.grabbed(),
        p.a.drag.website_badge.lock().unwrap()
    );
    assert!(p.a.drag.opened.lock().unwrap().is_empty());
    let badge = p.a.drag.website_badge.lock().unwrap().clone();
    stage("releasing on the controller");
    press(false);
    tokio::time::sleep(Duration::from_millis(350)).await;
    stage("checking the returned website");
    assert_eq!(badge.as_deref(), Some("127.0.0.1"));
    assert!(!p.a.source.grabbed());
    assert_eq!(p.a.drag.opened.lock().unwrap().as_slice(), [url.as_str()]);
    assert!(p.a.drag.website_badge.lock().unwrap().is_none());
    println!("A paired mouse picked up a loaded Edge tab. Exact URL delivered once on release.");

    // Now switch to the Windows mouse and use the exact same tab. This
    // exercises the other sender, receiver and button release paths.
    stage("switching to the Windows mouse");
    let mut cfg = p.b.svc.config();
    cfg.layout = vec![(p.b.host.peer, Side::Left)];
    p.b.svc.set_config(cfg);
    until("ready for Windows mouse", 5000, || {
        peer_state(&p.b.svc) == Some(PeerState::Ready)
    })
    .await;
    local_mouse(MOUSEEVENTF_MOVE, 4, 0);
    let tab = std::thread::spawn(find_tab).join().unwrap();
    sink.warp(tab.0, tab.1);
    tokio::time::sleep(Duration::from_millis(130)).await;
    local_mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    for i in 0..85 {
        if p.a.drag.website_badge.lock().unwrap().is_some() {
            break;
        }
        local_mouse(MOUSEEVENTF_MOVE, -16, if i < 8 { 16 } else { 0 });
        tokio::time::sleep(Duration::from_millis(18)).await;
    }
    let badge = p.a.drag.website_badge.lock().unwrap().clone();
    let prior = p.a.drag.opened.lock().unwrap().len();
    local_mouse(MOUSEEVENTF_LEFTUP, 0, 0);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(prior, 1);
    assert_eq!(badge.as_deref(), Some("127.0.0.1"));
    assert_eq!(
        p.a.drag.opened.lock().unwrap().as_slice(),
        [url.as_str(), url.as_str()]
    );
    assert!(p.a.drag.website_badge.lock().unwrap().is_none());
    p.b.svc.release();
    stage("verified");
    println!("The Windows mouse dragged the same tab. Exact URL delivered once on release.");
}
