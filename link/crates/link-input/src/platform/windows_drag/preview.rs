//! Incoming virtual files need a visible drag image even when a target
//! does not implement Explorer's optional IDropTargetHelper interface.
use super::*;
use ::windows::Win32::{
    Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION},
    UI::WindowsAndMessaging::{
        SWP_NOSIZE, SWP_SHOWWINDOW, ULW_ALPHA, UpdateLayeredWindow, WS_EX_LAYERED,
        WS_EX_TRANSPARENT,
    },
};

const SIDE: i32 = 112;
const IMAGE: i32 = 96;
const OFFSET: i32 = 18;
const FILE: SIZE = SIZE { cx: SIDE, cy: SIDE };
const WEBSITE: SIZE = SIZE { cx: 248, cy: 62 };

fn location(at: POINT, bounds: RECT, size: SIZE) -> POINT {
    let x = if at.x + OFFSET + size.cx <= bounds.right {
        at.x + OFFSET
    } else {
        at.x - OFFSET - size.cx
    };
    POINT {
        x: x.clamp(bounds.left, (bounds.right - size.cx).max(bounds.left)),
        y: (at.y - 12).clamp(bounds.top, (bounds.bottom - size.cy).max(bounds.top)),
    }
}

fn position(size: SIZE) -> Option<POINT> {
    let at = cursor()?;
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the drag thread is DPI-aware and mi is a sized out parameter.
    unsafe {
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut mi)
            .as_bool()
            .then(|| location(at, mi.rcMonitor, size))
    }
}

/// A rounded dark frame around the actual PNG and a small copy badge.
/// UpdateLayeredWindow expects premultiplied BGRA, including at the edges.
fn paint(pixels: &mut [u8], w: u32, h: u32, rgba: &[u8]) {
    let w = w as i32;
    let h = h as i32;
    let max = w.max(h);
    let dw = (w * IMAGE / max).max(1);
    let dh = (h * IMAGE / max).max(1);
    let ox = (SIDE - dw) / 2;
    let oy = (SIDE - dh) / 2;
    let circle = |x: i32, y: i32| x * x + y * y;
    for (i, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = i as i32 % SIDE;
        let y = i as i32 / SIDE;
        let corner = |v: i32| v - v.clamp(13, SIDE - 14);
        if circle(corner(x), corner(y)) > 13 * 13 {
            p.fill(0);
            continue;
        }
        let mut color = [35, 31, 28, 226];
        if (ox..ox + dw).contains(&x) && (oy..oy + dh).contains(&y) {
            let at = (((y - oy) * h / dh) * w + (x - ox) * w / dw) as usize * 4;
            let source = &rgba[at..at + 4];
            let a = u32::from(source[3]);
            for k in 0..3 {
                color[k] = ((u32::from(source[2 - k]) * a + u32::from(color[k]) * (255 - a) + 127)
                    / 255) as u8;
            }
            color[3] = (a + (226 * (255 - a) + 127) / 255) as u8;
        }
        let (u, v) = (x - (SIDE - 15), y - (SIDE - 15));
        if circle(u, v) <= 12 * 12 {
            color = if circle(u, v) > 10 * 10
                || (u.abs() <= 1 && v.abs() <= 6)
                || (v.abs() <= 1 && u.abs() <= 6)
            {
                [255, 255, 255, 255]
            } else {
                [71, 141, 16, 255]
            };
        }
        p.copy_from_slice(&color);
    }
}

fn picture(list: &DragList) -> Option<(u32, u32, Vec<u8>)> {
    if let Some((w, h, bytes)) = list
        .icon_png
        .as_deref()
        .and_then(super::super::validated_thumbnail)
        .and_then(|png| super::super::decode_png(&png).ok())
        && bytes.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
    {
        return Some((w, h, bytes));
    }
    let (bmp, _, _) = stock_bitmap(list.items.first().is_some_and(|v| v.folder))?;
    let image = bitmap_rgba(bmp);
    // SAFETY: stock_bitmap created this unselected bitmap for this call.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bmp.0));
    }
    image
}

/// The creating thread owns this non-activating window for the drag only.
pub(super) struct Preview(pub HWND);

impl Preview {
    pub(super) fn show(list: &DragList) -> Option<Self> {
        let (w, h, rgba) = picture(list)?;
        Self::layer(w!("EvaniLinkIncomingFile"), FILE, |buffer, _| {
            paint(buffer, w, h, &rgba)
        })
    }

    fn layer(name: PCWSTR, size: SIZE, paint: impl FnOnce(&mut [u8], HBITMAP)) -> Option<Self> {
        let at = position(size)?;
        class(name, None);
        // SAFETY: the thread owns the window and both GDI objects. The
        // bitmap remains selected only while UpdateLayeredWindow copies it.
        unsafe {
            let window = Self(
                CreateWindowExW(
                    WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOPMOST
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT,
                    name,
                    w!(""),
                    WS_POPUP,
                    at.x,
                    at.y,
                    size.cx,
                    size.cy,
                    None,
                    None,
                    Some(GetModuleHandleW(None).ok()?.into()),
                    None,
                )
                .ok()?,
            );
            let bitmap = dib(size.cx, size.cy, paint)?;
            let dc = CreateCompatibleDC(None);
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            let origin = POINT::default();
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let painted = UpdateLayeredWindow(
                window.0,
                None,
                Some(&at),
                Some(&size),
                Some(dc),
                Some(&origin),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(dc, previous);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            painted.ok()?;
            SetWindowPos(
                window.0,
                Some(HWND_TOPMOST),
                at.x,
                at.y,
                size.cx,
                size.cy,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .ok()?;
            Some(window)
        }
    }

    pub(super) fn follow(window: HWND) {
        Self::move_layer(window, FILE);
    }

    fn move_layer(window: HWND, size: SIZE) {
        if let Some(at) = position(size) {
            // SAFETY: called on the window's creating thread.
            unsafe {
                let _ = SetWindowPos(
                    window,
                    Some(HWND_TOPMOST),
                    at.x,
                    at.y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE,
                );
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // SAFETY: only the creating thread owns this handle.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

// Unlike a file drop, a tab has no Explorer data object or OLE drag loop.
// Its own window lives exactly as long as the pending handoff's sender.
pub(super) fn website(host: &str) -> Option<Box<dyn Send + Sync>> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let host = host.to_owned();
    std::thread::Builder::new()
        .name("evani-web-badge".into())
        .spawn(move || {
            per_monitor_aware();
            let held = || rx.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty);
            if !held() {
                return;
            }
            let Some(window) =
                Preview::layer(w!("EvaniLinkIncomingSite"), WEBSITE, |pixels, bmp| {
                    website_pixels(pixels, bmp, &host)
                })
            else {
                return;
            };
            while held() {
                Preview::move_layer(window.0, WEBSITE);
                pump(16);
            }
        })
        .ok()?;
    Some(Box::new(tx))
}

fn website_pixels(pixels: &mut [u8], bitmap: HBITMAP, host: &str) {
    use ::windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DT_END_ELLIPSIS,
        DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW, FW_NORMAL, FW_SEMIBOLD, GdiFlush,
        OUT_DEFAULT_PRECIS, SetBkMode, SetTextColor, TRANSPARENT,
    };
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = i as i32 % WEBSITE.cx;
        let y = i as i32 / WEBSITE.cx;
        let (dx, dy) = (
            x - x.clamp(13, WEBSITE.cx - 14),
            y - y.clamp(13, WEBSITE.cy - 14),
        );
        if dx * dx + dy * dy > 13 * 13 {
            continue;
        }
        // A small globe. Only local drawing operations, no favicon requests.
        let (u, v) = ((x - 27) as f32, (y - 31) as f32);
        let r = u.hypot(v);
        let line = (r - 13.)
            .abs()
            .min(((u * 2.15).hypot(v) - 13.).abs() / 1.6)
            .min(v.abs())
            .min((v.abs() - 7.).abs());
        let ink = (1.45 - line).clamp(0., 1.) * (14.3 - r).clamp(0., 1.);
        pixel.copy_from_slice(&[
            (47. + 208. * ink) as u8,
            (28. + 166. * ink) as u8,
            (17. + 88. * ink) as u8,
            255,
        ]);
    }
    // SAFETY: this DIB and the fonts are selected only into our temporary
    // memory DC. Flush before restoring the alpha byte GDI does not maintain.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return;
        }
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        SetBkMode(dc, TRANSPARENT);
        for (text, top, size, weight, color) in [
            (host, 9, 16, FW_SEMIBOLD, 0x00ffffff),
            (
                "Release to open  ·  Esc cancels",
                31,
                13,
                FW_NORMAL,
                0x00f5d9c7,
            ),
        ] {
            let font = CreateFontW(
                -size,
                0,
                0,
                0,
                weight.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            if font.0.is_null() {
                continue;
            }
            let prev = SelectObject(dc, HGDIOBJ(font.0));
            let mut r = RECT {
                left: 51,
                top,
                right: WEBSITE.cx - 12,
                bottom: top + 21,
            };
            let mut text: Vec<u16> = text.encode_utf16().collect();
            SetTextColor(dc, COLORREF(color));
            DrawTextW(
                dc,
                &mut text,
                &mut r,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            SelectObject(dc, prev);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        let _ = GdiFlush();
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
    }
    for row in pixels.as_chunks_mut::<{ WEBSITE.cx as usize * 4 }>().0 {
        for p in row[48 * 4..(WEBSITE.cx as usize - 10) * 4]
            .as_chunks_mut::<4>()
            .0
        {
            p[3] = 255;
        }
    }
}

#[cfg(test)]
pub(super) fn check_test_image() -> (i32, i32) {
    use ::windows::Win32::{
        Graphics::Gdi::{BitBlt, CAPTUREBLT, GetPixel, SRCCOPY},
        UI::WindowsAndMessaging::{FindWindowW, GetWindowRect, IsWindowVisible},
    };
    assert!(super::real::in_sandbox());
    // Read one centre pixel of our synthetic test tile only, inside Sandbox.
    // SAFETY: all handles are local to the test and released after the read.
    unsafe {
        let handle = FindWindowW(w!("EvaniLinkIncomingFile"), PCWSTR::null()).unwrap();
        assert!(IsWindowVisible(handle).as_bool());
        let mut r = RECT::default();
        GetWindowRect(handle, &mut r).unwrap();
        assert_eq!((r.right - r.left, r.bottom - r.top), (SIDE, SIDE));
        let p = position(FILE).unwrap();
        assert_eq!((r.left, r.top), (p.x, p.y));
        let point = POINT {
            x: r.left + SIDE / 2,
            y: r.top + SIDE / 2,
        };
        assert_ne!(
            WindowFromPoint(point),
            handle,
            "Thumbnail intercepted the drop."
        );
        let screen = GetDC(None);
        let sample = CreateCompatibleDC(Some(screen));
        let bitmap = dib(1, 1, |_, _| {}).unwrap();
        let old = SelectObject(sample, HGDIOBJ(bitmap.0));
        BitBlt(
            sample,
            0,
            0,
            1,
            1,
            Some(screen),
            point.x,
            point.y,
            SRCCOPY | CAPTUREBLT,
        )
        .unwrap();
        let pixel = GetPixel(sample, 0, 0);
        SelectObject(sample, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(sample);
        ReleaseDC(None, screen);
        println!(
            "Drag image at {},{} pixel RGB #{:06x}",
            r.left, r.top, pixel.0
        );
        assert_eq!(pixel, COLORREF(26 | (176 << 8) | (238 << 16)));
        (r.left, r.top)
    }
}

#[cfg(test)]
pub(super) fn check_test_gone() {
    use ::windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    assert!(super::real::in_sandbox());
    // SAFETY: read-only lookup in Windows Sandbox.
    assert!(unsafe { FindWindowW(w!("EvaniLinkIncomingFile"), PCWSTR::null()) }.is_err());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "real click-through windows in isolated Windows Sandbox only"]
    fn sandbox_website_badge_follows_the_mouse_and_closes_without_clicks() {
        use ::windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetForegroundWindow, GetSystemMetrics, GetWindowRect, IsWindowVisible,
            SM_CXSCREEN, SetCursorPos,
        };
        if !super::super::real::in_sandbox() {
            return;
        }
        per_monitor_aware();
        // SAFETY: this is a disposable Sandbox desktop with no personal windows.
        unsafe {
            let before = GetForegroundWindow();
            let width = GetSystemMetrics(SM_CXSCREEN);
            let badge = website("example.org").unwrap();
            for x in [2, width - 3] {
                SetCursorPos(x, 130).unwrap();
                let end = Instant::now() + Duration::from_secs(3);
                loop {
                    pump(35);
                    assert!(Instant::now() < end, "waiting for website badge at {x}");
                    let Ok(hwnd) = FindWindowW(w!("EvaniLinkIncomingSite"), PCWSTR::null()) else {
                        continue;
                    };
                    let mut r = RECT::default();
                    GetWindowRect(hwnd, &mut r).unwrap();
                    let p = position(WEBSITE).unwrap();
                    if r.left != p.x || r.top != p.y || !IsWindowVisible(hwnd).as_bool() {
                        continue;
                    }
                    assert_eq!(
                        (r.right - r.left, r.bottom - r.top),
                        (WEBSITE.cx, WEBSITE.cy)
                    );
                    assert!(r.left >= 0 && r.right <= width && (r.left > x || r.right <= x));
                    assert_ne!(
                        WindowFromPoint(POINT {
                            x: p.x + 24,
                            y: p.y + 24
                        }),
                        hwnd
                    );
                    assert_eq!(GetForegroundWindow(), before);
                    eprintln!(
                        "Tab preview at {},{} follows x={x} without taking focus.",
                        p.x, p.y
                    );
                    break;
                }
            }
            drop(badge);
            pump(120);
            assert!(FindWindowW(w!("EvaniLinkIncomingSite"), PCWSTR::null()).is_err());
        }
    }

    #[test]
    fn preview_shows_source_colours_and_never_covers_the_drop_point() {
        let mut surface = vec![0; (SIDE * SIDE * 4) as usize];
        paint(&mut surface, 2, 1, &[3, 56, 238, 255, 215, 80, 40, 255]);
        let pixel = |x, y| {
            let at = ((y * SIDE + x) * 4) as usize;
            &surface[at..at + 4]
        };
        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(30, 55), [238, 56, 3, 255]);
        assert_eq!(pixel(82, 55), [40, 80, 215, 255]);
        for offset in [-3440, 0, 3440] {
            let r = RECT {
                left: offset,
                top: -120,
                right: offset + 3440,
                bottom: 1320,
            };
            for x in 0..3440 {
                let p = POINT {
                    x: x + offset,
                    y: if x % 2 == 0 { -120 } else { 1319 },
                };
                let at = location(p, r, FILE);
                assert!(
                    at.x >= r.left
                        && at.x + SIDE <= r.right
                        && at.y >= r.top
                        && at.y + SIDE <= r.bottom
                );
                assert!(p.x < at.x || p.x >= at.x + SIDE);
            }
        }
    }
}
