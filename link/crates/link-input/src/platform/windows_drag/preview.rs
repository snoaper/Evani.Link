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

fn location(at: POINT, bounds: RECT) -> POINT {
    let x = if at.x + OFFSET + SIDE <= bounds.right {
        at.x + OFFSET
    } else {
        at.x - OFFSET - SIDE
    };
    POINT {
        x: x.clamp(bounds.left, (bounds.right - SIDE).max(bounds.left)),
        y: (at.y - 12).clamp(bounds.top, (bounds.bottom - SIDE).max(bounds.top)),
    }
}

fn position() -> Option<POINT> {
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
            .then(|| location(at, mi.rcMonitor))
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
    for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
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
        && bytes.chunks_exact(4).any(|p| p[3] != 0)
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

/// The OLE thread owns this non-activating window for the drag only.
pub(super) struct Preview(pub HWND);

impl Preview {
    pub(super) fn show(list: &DragList) -> Option<Self> {
        let at = position()?;
        let (w, h, rgba) = picture(list)?;
        let name = w!("EvaniLinkIncomingFile");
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
                    SIDE,
                    SIDE,
                    None,
                    None,
                    Some(GetModuleHandleW(None).ok()?.into()),
                    None,
                )
                .ok()?,
            );
            let bitmap = dib(SIDE, SIDE, |buffer, _| paint(buffer, w, h, &rgba))?;
            let dc = CreateCompatibleDC(None);
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            let size = SIZE { cx: SIDE, cy: SIDE };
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
                SIDE,
                SIDE,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .ok()?;
            Some(window)
        }
    }

    pub(super) fn follow(window: HWND) {
        if let Some(at) = position() {
            // SAFETY: called by this window's OLE thread during DoDragDrop.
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

#[cfg(test)]
mod tests {
    use super::*;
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
                let at = location(p, r);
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
        let p = position().unwrap();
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
