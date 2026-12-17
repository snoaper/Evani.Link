//! Windows: the picture stays on the graphics card from capture to encoder.
//!
//! | Step | How |
//! |---|---|
//! | capture | DXGI Desktop Duplication: the desktop's texture is copied on the card (no read-back to memory) |
//! | pointer | drawn with GDI on a GDI-compatible copy of that texture, only while a pointer shows |
//! | scale, BGRA to NV12 | the card's video processor (BT.709, limited range) |
//! | encode | [`crate::encode::nvenc`] reads the NV12 texture |
//!
//! Test sources ([`Source::TestPattern`]) are put together on the card too (a base
//! picture uploaded once, scrolled with texture copies, two small uploads a
//! picture), so a measurement of this path is not a measurement of the test
//! pattern's own processor loops. Any other source (a test picture, GDI capture, a
//! screen on a different card than the encoder's) is uploaded each picture.
//!
//! Everything here is made and used on the picture thread only.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use windows::Win32::{
    Foundation::{HMODULE, RECT},
    Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
        Direct3D11::*,
        Dxgi::{
            Common::{
                DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL,
                DXGI_SAMPLE_DESC,
            },
            CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
            DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
            IDXGIOutputDuplication, IDXGIResource, IDXGISurface1,
        },
    },
    System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo},
};
use windows::core::Interface;

use super::{Capturer, Frame, Source, Strip, draw_bars, pattern_block, pattern_shift, unix_us};
use crate::encode::{Encoded, nvenc::Nvenc};

pub const VENDOR_NVIDIA: u32 = 0x10DE;

/// A Direct3D 11 device on one graphics card, with its video processor.
pub struct Card {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    pub vendor: u32,
    pub name: String,
}

fn adapters(f: &IDXGIFactory1) -> Vec<(IDXGIAdapter1, u32, String)> {
    let mut out = Vec::new();
    for i in 0.. {
        // SAFETY: COM enumeration; ends with an error after the last adapter.
        let Ok(a) = (unsafe { f.EnumAdapters1(i) }) else {
            break;
        };
        // SAFETY: plain COM getter.
        if let Ok(d) = unsafe { a.GetDesc1() } {
            let len = d.Description.iter().position(|c| *c == 0).unwrap_or(0);
            out.push((
                a,
                d.VendorId,
                String::from_utf16_lossy(&d.Description[..len]),
            ));
        }
    }
    out
}

/// Whether an NVIDIA card on this computer takes an encoder session: opens one on
/// each NVIDIA card in turn and closes it at once (see [`Nvenc`]; no picture is made).
pub fn nvidia_session_opens() -> Result<(), String> {
    // SAFETY: COM calls with checked results.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("no graphics factory: {e}"))?;
    let mut last = "no NVIDIA graphics card".to_string();
    for (adapter, vendor, name) in adapters(&factory) {
        if vendor != VENDOR_NVIDIA {
            continue;
        }
        let tried = Card::on(&adapter, vendor, name.clone())
            .map_err(|e| format!("{name}: {e:#}"))
            .and_then(|card| crate::encode::nvenc::session_opens(&card.device));
        match tried {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Card {
    fn on(adapter: &IDXGIAdapter1, vendor: u32, name: String) -> anyhow::Result<Card> {
        // SAFETY: COM calls with checked results.
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.context("no Direct3D device")?;
            let context = context.context("no Direct3D context")?;
            // The encoder uses this device from its own threads.
            if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            Ok(Card {
                vdev: device.cast()?,
                vctx: context.cast()?,
                device,
                context,
                vendor,
                name,
            })
        }
    }

    fn texture(
        &self,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        misc: u32,
    ) -> anyhow::Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc,
        };
        let mut tex = None;
        // SAFETY: a plain texture description; the result is checked.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
        tex.context("no texture")
    }
}

fn full_box(x0: usize, x1: usize, y0: usize, y1: usize) -> D3D11_BOX {
    D3D11_BOX {
        left: x0 as u32,
        top: y0 as u32,
        front: 0,
        right: x1 as u32,
        bottom: y1 as u32,
        back: 1,
    }
}

enum Feed {
    Desktop {
        output: IDXGIOutput1,
        dup: IDXGIOutputDuplication,
        origin: (i32, i32),
        have: bool,
        /// The pointer as last drawn: (shown, x, y, which cursor).
        pointer: (bool, i32, i32, isize),
        /// A GDI-compatible copy the pointer is drawn on.
        work: Option<(ID3D11Texture2D, IDXGISurface1)>,
    },
    Pattern {
        base: ID3D11Texture2D,
        strip: Strip,
        white: Vec<u8>,
        started: Instant,
        n: u64,
    },
    Cpu(Box<dyn Capturer>),
}

/// What one [`GpuSource::grab`] found.
pub struct Grab {
    /// The picture (or the pointer on it) changed since the last grab.
    pub changed: bool,
    /// How long ago the screen showed this picture (zero when not known).
    pub age: Duration,
}

/// A source of pictures as BGRA textures on a [`Card`].
pub struct GpuSource {
    pub card: Card,
    feed: Feed,
    pub width: u32,
    pub height: u32,
    clean: ID3D11Texture2D,
    use_work: bool,
}

impl GpuSource {
    /// Opens `source` on the NVIDIA card: the one that drives the main display
    /// when it is NVIDIA (the screen then never leaves the card), else the first
    /// NVIDIA card (the screen is read back and uploaded).
    pub fn open(source: &Source) -> anyhow::Result<GpuSource> {
        super::windows::dpi_aware();
        // SAFETY: COM calls with checked results.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let all = adapters(&factory);
            let nvidia = || {
                all.iter()
                    .find(|(_, v, _)| *v == VENDOR_NVIDIA)
                    .ok_or_else(|| anyhow!("no NVIDIA graphics card"))
                    .and_then(|(a, v, n)| Card::on(a, *v, n.clone()))
            };
            match source {
                Source::Screen => {
                    let (adapter, output, rect) = super::windows::main_output(&factory)?;
                    let desc = adapter.GetDesc1()?;
                    let (w, h) = (
                        (rect.right - rect.left) as u32,
                        (rect.bottom - rect.top) as u32,
                    );
                    if desc.VendorId != VENDOR_NVIDIA {
                        let card = nvidia()?;
                        let cap = super::windows::open()?;
                        let clean = card.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
                        return Ok(GpuSource {
                            card,
                            feed: Feed::Cpu(cap),
                            width: w,
                            height: h,
                            clean,
                            use_work: false,
                        });
                    }
                    let name = all
                        .iter()
                        .find(|(_, v, _)| *v == VENDOR_NVIDIA)
                        .map(|(_, _, n)| n.clone())
                        .unwrap_or_default();
                    let card = Card::on(&adapter, desc.VendorId, name)?;
                    let dup = output.DuplicateOutput(&card.device)?;
                    // The picture of a game matters more than the game's own next frame
                    // waiting a moment: ask the card to run this device's work first.
                    if let Ok(d) = card.device.cast::<IDXGIDevice>() {
                        let _ = d.SetGPUThreadPriority(7);
                    }
                    let clean = card.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
                    let work = card
                        .texture(
                            w,
                            h,
                            DXGI_FORMAT_B8G8R8A8_UNORM,
                            D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32,
                        )
                        .ok()
                        .and_then(|t| t.cast::<IDXGISurface1>().ok().map(|s| (t, s)));
                    Ok(GpuSource {
                        card,
                        feed: Feed::Desktop {
                            output,
                            dup,
                            origin: (rect.left, rect.top),
                            have: false,
                            pointer: (false, 0, 0, 0),
                            work,
                        },
                        width: w,
                        height: h,
                        clean,
                        use_work: false,
                    })
                }
                Source::TestPattern { width, height } => {
                    let card = nvidia()?;
                    let (w, h) = (*width & !1, *height & !1);
                    let mut f = Frame::new(w, h);
                    draw_bars(&mut f, 0);
                    let base = card.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
                    card.context.UpdateSubresource(
                        &base,
                        0,
                        None,
                        f.data.as_ptr() as *const _,
                        f.stride as u32,
                        0,
                    );
                    let clean = card.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
                    let bs = pattern_block(0, w, h).2;
                    Ok(GpuSource {
                        card,
                        feed: Feed::Pattern {
                            base,
                            strip: Strip::new(w),
                            white: vec![255; bs * bs * 4],
                            started: Instant::now(),
                            n: 0,
                        },
                        width: w,
                        height: h,
                        clean,
                        use_work: false,
                    })
                }
                other => {
                    let card = nvidia()?;
                    let mut cap = super::open(other)?;
                    let (w, h) = {
                        let f = cap.capture()?;
                        (f.width, f.height)
                    };
                    let clean = card.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
                    Ok(GpuSource {
                        card,
                        feed: Feed::Cpu(cap),
                        width: w,
                        height: h,
                        clean,
                        use_work: false,
                    })
                }
            }
        }
    }

    /// How the pictures are captured (for the log).
    pub fn method(&self) -> &'static str {
        match &self.feed {
            Feed::Desktop { .. } => "DXGI Desktop Duplication, kept on the graphics card",
            Feed::Pattern { .. } => "test pattern on the graphics card",
            Feed::Cpu(_) => "captured in memory, uploaded to the graphics card",
        }
    }

    /// The texture that holds the newest picture.
    pub fn current(&self) -> &ID3D11Texture2D {
        match &self.feed {
            Feed::Desktop {
                work: Some((t, _)), ..
            } if self.use_work => t,
            _ => &self.clean,
        }
    }

    /// Brings the picture up to date, waiting up to `wait` for the screen to change.
    pub fn grab(&mut self, wait: Duration) -> anyhow::Result<Grab> {
        let (w, h) = (self.width as usize, self.height as usize);
        let ctx = &self.card.context;
        match &mut self.feed {
            Feed::Cpu(cap) => {
                let f = cap.capture()?;
                anyhow::ensure!(
                    (f.width, f.height) == (self.width, self.height),
                    "the screen's size changed"
                );
                // SAFETY: the frame holds `stride * height` bytes.
                unsafe {
                    ctx.UpdateSubresource(
                        &self.clean,
                        0,
                        None,
                        f.data.as_ptr() as *const _,
                        f.stride as u32,
                        0,
                    );
                }
                Ok(Grab {
                    changed: true,
                    age: Duration::ZERO,
                })
            }
            Feed::Pattern {
                base,
                strip,
                white,
                started,
                n,
            } => {
                *n += 1;
                let shift = pattern_shift(started.elapsed().as_millis(), self.width);
                let (bx, by, bs) = pattern_block(*n, self.width, self.height);
                strip.draw(*n, unix_us() / 1000);
                let (sw, sh) = (strip.frame.width as usize, strip.frame.height as usize);
                // SAFETY: copies inside the two textures' bounds; the uploads read
                // buffers of exactly the box sizes given.
                unsafe {
                    ctx.CopySubresourceRegion(
                        &self.clean,
                        0,
                        0,
                        0,
                        0,
                        &*base,
                        0,
                        Some(&full_box(shift, w, 0, h)),
                    );
                    if shift > 0 {
                        ctx.CopySubresourceRegion(
                            &self.clean,
                            0,
                            (w - shift) as u32,
                            0,
                            0,
                            &*base,
                            0,
                            Some(&full_box(0, shift, 0, h)),
                        );
                    }
                    ctx.UpdateSubresource(
                        &self.clean,
                        0,
                        Some(&full_box(bx, bx + bs, by, by + bs)),
                        white.as_ptr() as *const _,
                        (bs * 4) as u32,
                        0,
                    );
                    ctx.UpdateSubresource(
                        &self.clean,
                        0,
                        Some(&full_box(0, sw, h - sh, h)),
                        strip.frame.data.as_ptr() as *const _,
                        strip.frame.stride as u32,
                        0,
                    );
                }
                Ok(Grab {
                    changed: true,
                    age: Duration::ZERO,
                })
            }
            Feed::Desktop {
                output,
                dup,
                origin,
                have,
                pointer,
                work,
            } => {
                let wait_ms = if *have {
                    wait.as_millis().min(500) as u32
                } else {
                    500
                };
                let mut image_changed = false;
                let mut age = Duration::ZERO;
                // SAFETY: COM calls; the frame is released on every path after acquiring.
                unsafe {
                    let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                    let mut res: Option<IDXGIResource> = None;
                    match dup.AcquireNextFrame(wait_ms, &mut info, &mut res) {
                        Ok(()) => {
                            if (info.LastPresentTime != 0 || !*have)
                                && let Some(tex) =
                                    res.as_ref().and_then(|r| r.cast::<ID3D11Texture2D>().ok())
                            {
                                ctx.CopyResource(&self.clean, &tex);
                                *have = true;
                                image_changed = true;
                                age = since_qpc(info.LastPresentTime);
                            }
                            drop(res);
                            let _ = dup.ReleaseFrame();
                        }
                        Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                        Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                            // A mode change, a secure desktop or a full-screen switch.
                            *dup = output
                                .DuplicateOutput(&self.card.device)
                                .context("The screen changed and can't be captured again yet.")?;
                            let r = output.GetDesc()?.DesktopCoordinates;
                            anyhow::ensure!(
                                ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
                                    == (self.width, self.height),
                                "the screen's size changed"
                            );
                            *origin = (r.left, r.top);
                            *have = false;
                            bail!("The screen changed; capturing it again.");
                        }
                        Err(e) => bail!("The screen can't be captured: {e}"),
                    }
                }
                if !*have {
                    bail!("The screen hasn't shown a picture yet.");
                }
                let now = pointer_now();
                let changed = image_changed || now != *pointer;
                if changed {
                    *pointer = now;
                    self.use_work = false;
                    if let (true, Some((tex, surface))) = (now.0, work.as_ref()) {
                        // SAFETY: a copy between two textures of one size, then GDI
                        // drawing on the surface's own DC, released before use.
                        unsafe {
                            ctx.CopyResource(tex, &self.clean);
                            if let Ok(dc) = surface.GetDC(false) {
                                super::windows::draw_pointer(dc, *origin);
                                let _ = surface.ReleaseDC(None);
                                self.use_work = true;
                            }
                        }
                    }
                }
                Ok(Grab { changed, age })
            }
        }
    }
}

fn pointer_now() -> (bool, i32, i32, isize) {
    let mut ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain Win32 call filling a structure of the size given.
    if unsafe { GetCursorInfo(&mut ci) }.is_err()
        || ci.flags != CURSOR_SHOWING
        || ci.hCursor.is_invalid()
    {
        return (false, 0, 0, 0);
    }
    (
        true,
        ci.ptScreenPos.x,
        ci.ptScreenPos.y,
        ci.hCursor.0 as isize,
    )
}

/// How long ago a performance-counter time (as Desktop Duplication gives) was.
fn since_qpc(then: i64) -> Duration {
    let (mut now, mut freq) = (0i64, 0i64);
    // SAFETY: plain Win32 calls writing two numbers.
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    if then <= 0 || freq <= 0 || now <= then {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(((now - then) as f64 / freq as f64).min(1.0))
}

/// Scales BGRA textures to one NV12 texture on the card's video processor.
pub struct Converter {
    enumerator: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    pub out: ID3D11Texture2D,
    out_view: ID3D11VideoProcessorOutputView,
    /// Input views by texture.
    views: Vec<(usize, ID3D11VideoProcessorInputView)>,
}

impl Converter {
    pub fn new(card: &Card, src: (u32, u32), out: (u32, u32), fps: u32) -> anyhow::Result<Self> {
        let rate = DXGI_RATIONAL {
            Numerator: fps.max(1),
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: src.0,
            InputHeight: src.1,
            OutputFrameRate: rate,
            OutputWidth: out.0,
            OutputHeight: out.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: COM calls with checked results.
        unsafe {
            let enumerator = card.vdev.CreateVideoProcessorEnumerator(&desc)?;
            let vp = card.vdev.CreateVideoProcessor(&enumerator, 0)?;
            let tex = card.texture(out.0, out.1, DXGI_FORMAT_NV12, 0)?;
            let vd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut out_view = None;
            card.vdev.CreateVideoProcessorOutputView(
                &tex,
                &enumerator,
                &vd,
                Some(&mut out_view),
            )?;
            let v = &card.vctx;
            // RGB, full range in; BT.709, limited range (16 to 235) out.
            v.VideoProcessorSetStreamColorSpace(
                &vp,
                0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 },
            );
            v.VideoProcessorSetOutputColorSpace(
                &vp,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: (1 << 2) | (1 << 4),
                },
            );
            v.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // No "enhancements" by the driver: the picture as it is.
            v.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            let full = |w: u32, h: u32| RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };
            v.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&full(src.0, src.1)));
            v.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&full(out.0, out.1)));
            v.VideoProcessorSetOutputTargetRect(&vp, true, Some(&full(out.0, out.1)));
            Ok(Converter {
                enumerator,
                vp,
                out: tex,
                out_view: out_view.context("no output view")?,
                views: Vec::new(),
            })
        }
    }

    /// Scales and converts `input` into [`Converter::out`].
    pub fn convert(&mut self, card: &Card, input: &ID3D11Texture2D) -> anyhow::Result<()> {
        let key = input.as_raw() as usize;
        if !self.views.iter().any(|(k, _)| *k == key) {
            let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            // SAFETY: COM call with a checked result.
            unsafe {
                card.vdev.CreateVideoProcessorInputView(
                    input,
                    &self.enumerator,
                    &vd,
                    Some(&mut view),
                )?;
            }
            self.views.push((key, view.context("no input view")?));
        }
        let view = &self.views.iter().find(|(k, _)| *k == key).unwrap().1;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(view.clone())),
            ..Default::default()
        };
        // SAFETY: one enabled stream with a live input view; the extra reference the
        // stream holds is dropped right after.
        unsafe {
            let r = card.vctx.VideoProcessorBlt(
                &self.vp,
                &self.out_view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r?;
        }
        Ok(())
    }
}

/// One picture from [`GpuPipeline::next`].
pub struct GpuPicture {
    pub picture: Encoded,
    /// When the screen showed it (Unix microseconds on this computer's clock).
    pub captured_unix_us: u64,
    /// From then until it was handed to the encoder, and the encode itself.
    pub capture: Duration,
    pub encode: Duration,
    /// Nothing changed on the screen: the last picture again.
    pub repeat: bool,
}

/// Capture, conversion and NVIDIA's encoder, all on one card.
pub struct GpuPipeline {
    src: GpuSource,
    conv: Converter,
    enc: Nvenc,
    input: usize,
    converted: bool,
    pub out: (u32, u32),
    pub fps: u32,
}

// SAFETY: made, used and dropped on the picture thread only (it moves there once,
// before first use); the device is multithread-protected for the encoder's threads.
unsafe impl Send for GpuPipeline {}

impl GpuPipeline {
    /// `plan` gets the screen's size and says the size to send, pictures a second
    /// and bits a second.
    pub fn open(
        source: &Source,
        plan: impl FnOnce(u32, u32) -> (u32, u32, u32, u32),
    ) -> anyhow::Result<GpuPipeline> {
        let src = GpuSource::open(source)?;
        let (w, h, fps, bitrate) = plan(src.width, src.height);
        let conv = Converter::new(&src.card, (src.width, src.height), (w, h), fps)?;
        let mut enc = Nvenc::new(&src.card.device, w, h, fps, bitrate)?;
        let input = enc.register(&conv.out)?;
        Ok(GpuPipeline {
            src,
            conv,
            enc,
            input,
            converted: false,
            out: (w, h),
            fps,
        })
    }

    pub fn screen(&self) -> (u32, u32) {
        (self.src.width, self.src.height)
    }

    pub fn method(&self) -> &'static str {
        self.src.method()
    }

    pub fn card_name(&self) -> &str {
        &self.src.card.name
    }

    pub fn codec_string(&self) -> String {
        self.enc.codec_string()
    }

    pub fn set_bitrate(&mut self, bitrate: u32) {
        self.enc.set_bitrate(bitrate);
    }

    /// Waits up to `wait` for the screen to change, then encodes the picture (the
    /// last one again when nothing changed).
    pub fn next(&mut self, wait: Duration, force_key: bool) -> anyhow::Result<GpuPicture> {
        let g = self.src.grab(wait)?;
        let t1 = Instant::now();
        let captured_unix_us = unix_us().saturating_sub(g.age.as_micros() as u64);
        if g.changed || !self.converted {
            self.conv.convert(&self.src.card, self.src.current())?;
            self.converted = true;
        }
        // SAFETY: plain COM call: sends the queued copies and the conversion to the card.
        unsafe { self.src.card.context.Flush() };
        let t2 = Instant::now();
        let picture = self.enc.encode(self.input, force_key)?;
        Ok(GpuPicture {
            picture,
            captured_unix_us,
            capture: g.age + (t2 - t1),
            encode: t2.elapsed(),
            repeat: !g.changed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::mf::nal_types;

    /// Runs only where NVIDIA's encoder can be called directly (skips elsewhere).
    #[test]
    fn test_pattern_is_encoded_on_the_card() {
        let _one_at_a_time = crate::encode::card_test_lock();
        if let Err(why) = crate::encode::nvenc::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let source = Source::TestPattern {
            width: 1920,
            height: 1080,
        };
        let mut p = match GpuPipeline::open(&source, |w, h| (w, h, 60, 12_000_000)) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("skipped: no NVIDIA card took the session ({e:#})");
                return;
            }
        };
        assert_eq!(p.out, (1920, 1080));
        let mut sizes = Vec::new();
        let mut enc = Duration::ZERO;
        let mut cap = Duration::ZERO;
        for i in 0..120 {
            let g = p.next(Duration::ZERO, i == 60).expect("a picture");
            if i == 0 || i == 60 {
                assert!(g.picture.key, "picture {i} is a key picture");
                assert!(nal_types(&g.picture.data).contains(&7), "with its SPS");
            } else {
                assert!(!g.picture.key, "picture {i} is not a key picture");
            }
            assert_eq!(&g.picture.data[..3], &[0, 0, 0], "Annex-B");
            sizes.push(g.picture.data.len());
            enc += g.encode;
            cap += g.capture;
        }
        let avg = sizes.iter().sum::<usize>() / sizes.len();
        eprintln!(
            "{} on {}: 1920x1080, capture+convert {:.2} ms, encode {:.2} ms a picture; {avg} bytes a picture ({} kbit/s at 60)",
            p.method(),
            p.card_name(),
            cap.as_secs_f64() * 1000.0 / 120.0,
            enc.as_secs_f64() * 1000.0 / 120.0,
            avg * 8 * 60 / 1000
        );
        // Constant bitrate with a one-picture buffer: no picture is far over its share.
        let share = 12_000_000 / 60 / 8;
        assert!(
            sizes.iter().skip(1).all(|s| *s < share * 3),
            "pictures stay near {share} bytes: max {}",
            sizes.iter().max().unwrap()
        );
        p.set_bitrate(6_000_000);
        let after: usize = (0..30)
            .map(|_| p.next(Duration::ZERO, false).unwrap().picture.data.len())
            .sum();
        eprintln!("after halving the bitrate: {} bytes a picture", after / 30);
    }
}
