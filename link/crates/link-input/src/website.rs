//! Only normal web addresses may cross as website drags. Keep the original
//! path, query and fragment. Never pass an arbitrary URL scheme to a shell.
pub fn checked(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty()
        || v.len() > 8192
        || v.chars()
            .any(|c| c.is_control() || matches!(c, '\\' | '"' | ' '))
    {
        return None;
    }
    let (scheme, tail) = v.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let host = tail.split(['/', '?', '#']).next()?;
    if host.is_empty() || host.contains('@') {
        return None;
    }
    let url = url::Url::parse(v).ok()?;
    if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    Some(url.into())
}

#[cfg(windows)]
pub fn open(value: &str) -> bool {
    use windows::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::HSTRING,
    };
    let Some(url) = checked(value) else {
        return false;
    };
    // SAFETY: a validated HTTP(S) URL and no command arguments or shell text.
    unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(url),
            None,
            None,
            SW_SHOWNORMAL,
        )
        .0 as isize
            > 32
    }
}

#[cfg(target_os = "macos")]
pub fn open(value: &str) -> bool {
    let Some(url) = checked(value) else {
        return false;
    };
    std::process::Command::new("/usr/bin/open")
        .args(["-b", "com.apple.Safari", &url])
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn website_carries_only_web_links() {
    let page = "https://example.org/a%20b?q=one&x=2#section";
    assert_eq!(checked(page).as_deref(), Some(page));
    for url in [
        "file:///tmp/x",
        "mailto:user@example.org",
        "about:blank",
        "data:,x",
        "ms-settings:",
        "https://user:pass@host/",
        "http://@bad",
        "https:///extra/",
        "https://a.org/\r\nhttps://other",
        "http:\\\\example.org",
        "edge://settings",
    ] {
        assert!(checked(url).is_none());
    }
    assert!(checked(&format!("https://example.org/{}", "a".repeat(8192))).is_none());
}
