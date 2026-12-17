//! Windows capture: DXGI Desktop Duplication of the main display, with GDI
//! (`BitBlt`) as the fallback (remote sessions, drivers without duplication). The
//! mouse pointer is drawn into each picture with `DrawIconEx`.
//!
//! Runs on the capture thread only; the thread is made per-monitor DPI aware so
//! sizes and the pointer position are real pixels.

use std::ffi::c_void;

use anyhow::{Context, anyhow};
use windows::Win32::{
    Foundation::{HMODULE, POINT, RECT},
    Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
        Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
            D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        },
        Dxgi::{
            Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
            DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
            IDXGIOutputDuplication, IDXGIResource,
        },
        Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
            CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ,
            ReleaseDC, SRCCOPY, SelectObject,
        },
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo,
            GetSystemMetrics, ICONINFO, SM_CXSCREEN, SM_CYSCREEN,
        },
    },
};
use windows::core::Interface;

use super::{Capturer, Frame};

/// Opens the best capture this computer allows.
pub fn open() -> anyhow::Result<Box<dyn Capturer>> {
    dpi_aware();
    match Dxgi::new() {
        Ok(d) => Ok(Box::new(d)),
        Err(e) => {
            tracing::info!("Desktop Duplication is not available ({e:#}); using GDI capture.");
            Ok(Box::new(Gdi::new()?))
        }
    }
}

/// The main display's size in real pixels.
pub fn screen_size() -> Option<(u32, u32)> {
    dpi_aware();
    // SAFETY: plain Win32 call.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    (w > 0 && h > 0).then_some((w as u32, h as u32))
}

pub(super) fn dpi_aware() {
    // SAFETY: changes only this thread's DPI awareness.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// A GDI memory picture the size of the screen: where pictures are put together and
/// the pointer is drawn.
struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    frame: Frame,
}

// SAFETY: the canvas is made, used and dropped on the capture thread only; it moves
// to that thread before first use, and GDI objects are not tied to a thread.
unsafe impl Send for Canvas {}

impl Canvas {
    fn new(width: u32, height: u32) -> anyhow::Result<Canvas> {
        // SAFETY: Win32 calls with checked results; the bitmap's memory lives until
        // `Drop` deletes the bitmap.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(anyhow!("CreateCompatibleDC failed"));
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    // Negative: top row first.
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                other => {
                    let _ = DeleteDC(dc);
                    return Err(anyhow!("CreateDIBSection failed: {other:?}"));
                }
            };
            let old = SelectObject(dc, bmp.into());
            Ok(Canvas {
                dc,
                bmp,
                old,
                bits: bits as *mut u8,
                frame: Frame::new(width, height),
            })
        }
    }

    fn bytes(&self) -> usize {
        self.frame.stride * self.frame.height as usize
    }

    /// Draws the pointer (if shown) with `origin` as the screen position of the
    /// canvas's top-left corner, then copies the canvas into the frame.
    fn finish(&mut self, origin: (i32, i32)) -> &Frame {
        draw_pointer(self.dc, origin);
        // SAFETY: `bits` points at `bytes()` bytes owned by the DIB section.
        let src = unsafe { std::slice::from_raw_parts(self.bits, self.bytes()) };
        self.frame.data.copy_from_slice(src);
        &self.frame
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: undoes `new` in reverse order.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub(super) fn draw_pointer(dc: HDC, origin: (i32, i32)) {
    // SAFETY: Win32 calls on a valid DC; the icon's bitmaps are deleted after use.
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING || ci.hCursor.is_invalid()
        {
            return;
        }
        let mut ii = ICONINFO::default();
        let (hx, hy) = if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask.into());
            }
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor.into());
            }
            (ii.xHotspot as i32, ii.yHotspot as i32)
        } else {
            (0, 0)
        };
        let POINT { x, y } = ci.ptScreenPos;
        let _ = DrawIconEx(
            dc,
            x - origin.0 - hx,
            y - origin.1 - hy,
            ci.hCursor.into(),
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
    }
}

/// GDI capture: `BitBlt` from the screen.
struct Gdi {
    canvas: Canvas,
}

impl Gdi {
    fn new() -> anyhow::Result<Gdi> {
        let (w, h) = screen_size().context("The screen's size can't be read.")?;
        Ok(Gdi {
            canvas: Canvas::new(w, h)?,
        })
    }
}

impl Capturer for Gdi {
    fn method(&self) -> &'static str {
        "GDI"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        let (w, h) = (self.canvas.frame.width, self.canvas.frame.height);
        // SAFETY: Win32 calls; the screen DC is released before returning.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(anyhow!("The screen can't be read (no screen DC)."));
            }
            let r = BitBlt(
                self.canvas.dc,
                0,
                0,
                w as i32,
                h as i32,
                Some(screen),
                0,
                0,
                SRCCOPY | CAPTUREBLT,
            );
            ReleaseDC(None, screen);
            r.context("The screen can't be read right now (it may be locked).")?;
        }
        Ok(self.canvas.finish((0, 0)))
    }
}

/// DXGI Desktop Duplication of the output at the desktop's top-left corner (the
/// main display), on the graphics card that drives it.
struct Dxgi {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    desktop: RECT,
    canvas: Canvas,
    /// The last picture without the pointer (the canvas gets the pointer drawn on).
    clean: Vec<u8>,
    /// A picture was captured at least once (until then a timeout has nothing to repeat).
    have: bool,
}

// SAFETY: made and used on the capture thread only (see `Canvas`); D3D11 devices
// are free-threaded and the duplication is used from one thread at a time.
unsafe impl Send for Dxgi {}

impl Dxgi {
    fn new() -> anyhow::Result<Dxgi> {
        // SAFETY: COM calls with checked results.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let (adapter, output, desktop) = main_output(&factory)?;
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.context("no Direct3D device")?;
            let context = context.context("no Direct3D context")?;
            let dup = output.DuplicateOutput(&device)?;
            let (w, h) = (
                (desktop.right - desktop.left) as u32,
                (desktop.bottom - desktop.top) as u32,
            );
            let staging = staging_texture(&device, w, h)?;
            Ok(Dxgi {
                device,
                context,
                output,
                dup,
                staging,
                desktop,
                canvas: Canvas::new(w, h)?,
                clean: vec![0; w as usize * h as usize * 4],
                have: false,
            })
        }
    }

    /// After a mode change, a secure desktop (UAC, lock screen) or a full-screen
    /// switch the duplication is lost: make a new one.
    fn reopen(&mut self) -> anyhow::Result<()> {
        // SAFETY: COM calls with checked results.
        unsafe {
            let dup = self.output.DuplicateOutput(&self.device)?;
            let desc = self.output.GetDesc()?;
            let r = desc.DesktopCoordinates;
            let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            if (w, h) != (self.canvas.frame.width, self.canvas.frame.height) {
                self.staging = staging_texture(&self.device, w, h)?;
                self.canvas = Canvas::new(w, h)?;
                self.clean = vec![0; w as usize * h as usize * 4];
                self.have = false;
            }
            self.desktop = r;
            self.dup = dup;
        }
        Ok(())
    }

    /// Waits up to `timeout_ms` for a new picture and copies it into the canvas.
    /// `Ok(false)`: nothing changed on the screen.
    fn grab(&mut self, timeout_ms: u32) -> windows::core::Result<bool> {
        // SAFETY: COM calls; the frame is released on every path after acquiring.
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(e) => return Err(e),
            }
            let result = (|| {
                // Only the pointer moved: the picture itself is unchanged.
                if info.LastPresentTime == 0 && self.have {
                    return Ok(true);
                }
                let tex: ID3D11Texture2D = res
                    .as_ref()
                    .ok_or_else(|| windows::core::Error::from_hresult(DXGI_ERROR_ACCESS_LOST))?
                    .cast()?;
                self.context.CopyResource(&self.staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let rows = self.canvas.frame.height as usize;
                let row_bytes = self.canvas.frame.width as usize * 4;
                let pitch = mapped.RowPitch as usize;
                let dst = &mut self.clean;
                let src = mapped.pData as *const u8;
                for y in 0..rows {
                    let s = std::slice::from_raw_parts(src.add(y * pitch), row_bytes);
                    dst[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(s);
                }
                self.context.Unmap(&self.staging, 0);
                self.have = true;
                Ok(true)
            })();
            let _ = self.dup.ReleaseFrame();
            result
        }
    }
}

impl Capturer for Dxgi {
    fn method(&self) -> &'static str {
        "DXGI Desktop Duplication"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        // The first picture may take a moment; later ones return at once when
        // nothing changed (the last picture is sent again, with the pointer moved).
        let wait = if self.have { 0 } else { 500 };
        match self.grab(wait) {
            Ok(_) => {}
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.reopen()
                    .context("The screen changed and can't be captured again yet.")?;
                let _ = self.grab(200);
            }
            Err(e) => return Err(anyhow!("The screen can't be captured: {e}")),
        }
        if !self.have {
            return Err(anyhow!("The screen hasn't shown a picture yet."));
        }
        // SAFETY: `bits` points at `bytes()` bytes owned by the DIB section, the same
        // size as `clean`.
        let canvas =
            unsafe { std::slice::from_raw_parts_mut(self.canvas.bits, self.canvas.bytes()) };
        canvas.copy_from_slice(&self.clean);
        let origin = (self.desktop.left, self.desktop.top);
        Ok(self.canvas.finish(origin))
    }
}

/// The output whose desktop starts at (0, 0) (the main display), and its adapter.
pub(super) unsafe fn main_output(
    f: &IDXGIFactory1,
) -> anyhow::Result<(IDXGIAdapter1, IDXGIOutput1, RECT)> {
    let mut first = None;
    for a in 0.. {
        // SAFETY: COM enumeration; ends with an error after the last adapter.
        let Ok(adapter) = (unsafe { f.EnumAdapters1(a) }) else {
            break;
        };
        for o in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else {
                break;
            };
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let Ok(o1) = output.cast::<IDXGIOutput1>() else {
                continue;
            };
            let r = desc.DesktopCoordinates;
            if r.left == 0 && r.top == 0 {
                return Ok((adapter, o1, r));
            }
            if first.is_none() {
                first = Some((adapter.clone(), o1, r));
            }
        }
    }
    first.ok_or_else(|| anyhow!("No display is attached to the desktop."))
}

unsafe fn staging_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> anyhow::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: a plain texture description; the result is checked.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.context("no staging texture")
}
