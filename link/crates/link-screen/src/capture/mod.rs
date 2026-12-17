//! Screen capture: the operating system's own capture, or a synthetic test pattern.
//!
//! | Source | Windows | macOS |
//! |---|---|---|
//! | [`Source::Screen`] | DXGI Desktop Duplication on the main display (GDI as the fallback), with the mouse pointer drawn in | ScreenCaptureKit (`SCScreenshotManager`, macOS 14 or later) |
//! | [`Source::TestPattern`] | moving colour bars and a counter (tests; nothing real is captured) | same |
//!
//! Pictures are BGRA, 4 bytes a pixel, top row first.

#[cfg(windows)]
pub mod camera;
#[cfg(windows)]
pub mod gpu;
#[cfg(target_os = "macos")]
mod mac_camera;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use mac_camera::{media_authorized, request_media_access};
#[cfg(windows)]
mod windows;

use std::time::Instant;

/// One captured picture, BGRA (4 bytes a pixel), top row first.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Bytes from the start of one row to the next.
    pub stride: usize,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Frame {
        let stride = width as usize * 4;
        Frame {
            width,
            height,
            stride,
            data: vec![0; stride * height as usize],
        }
    }

    /// One row's pixels.
    pub fn row(&self, y: u32) -> &[u8] {
        let start = y as usize * self.stride;
        &self.data[start..start + self.width as usize * 4]
    }
}

/// Where pictures come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// This computer's main display.
    Screen,
    /// This computer's physical camera on Windows and macOS.
    Camera,
    /// A synthetic moving pattern in place of the camera (tests; nothing real is captured).
    TestCamera { width: u32, height: u32 },
    /// A synthetic moving pattern of this size (tests and demos; captures nothing).
    TestPattern { width: u32, height: u32 },
    /// A picture from a file (raw BGRA, `width` x `height`), made to move: its
    /// right half scrolls and a block sweeps along the bottom. For measuring how
    /// sharp small text arrives (tests; captures nothing).
    TestImage {
        path: std::path::PathBuf,
        width: u32,
        height: u32,
    },
}

/// The start of the plain sentence when Windows' camera privacy settings refused the camera.
#[cfg(target_os = "macos")]
pub const CAMERA_BLOCKED: &str =
    "Allow Evani.Link in System Settings > Privacy & Security > Camera on the Mac that is sharing.";
#[cfg(not(target_os = "macos"))]
pub const CAMERA_BLOCKED: &str = "Windows' camera privacy settings on this PC blocked Evani.Link from using the camera. Turn on camera access for desktop apps in Windows Settings › Privacy & security › Camera.";
/// The sentence when another app holds the camera.
pub const CAMERA_BUSY: &str = "The camera is in use by another app on this PC.";

impl Source {
    /// The camera, or its test stand-in.
    pub fn is_camera(&self) -> bool {
        matches!(self, Source::Camera | Source::TestCamera { .. })
    }

    /// `pattern` or `pattern:WxH` gives the test pattern, `image:WxH:<file>` a
    /// test picture from a raw BGRA file (the test hook `EVANI_LINK_TEST_SCREEN`);
    /// anything else is the real screen.
    pub fn from_hook(value: Option<&str>) -> Source {
        if let Some(rest) = value.map(str::trim).and_then(|v| v.strip_prefix("image:"))
            && let Some((size, path)) = rest.split_once(':')
            && let Some((w, h)) = size.split_once('x')
            && let (Ok(width), Ok(height)) = (w.parse::<u32>(), h.parse::<u32>())
        {
            return Source::TestImage {
                path: path.into(),
                width,
                height,
            };
        }
        let Some(v) = value.map(str::trim).filter(|v| v.starts_with("pattern")) else {
            return Source::Screen;
        };
        let (w, h) = v
            .strip_prefix("pattern:")
            .and_then(|s| s.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .unwrap_or((1280, 720));
        Source::TestPattern {
            width: w,
            height: h,
        }
    }
}

/// Something that captures pictures, one call at a time, on its own thread.
pub trait Capturer: Send {
    /// Which capture method is in use (for the log).
    fn method(&self) -> &'static str;
    /// The next picture. It may be the same as the last one when nothing changed.
    fn capture(&mut self) -> anyhow::Result<&Frame>;
}

/// Opens a capturer for the source. Errors are plain sentences.
pub fn open(source: &Source) -> anyhow::Result<Box<dyn Capturer>> {
    match source {
        Source::TestPattern { width, height } => Ok(Box::new(TestPattern::new(*width, *height))),
        Source::TestImage {
            path,
            width,
            height,
        } => Ok(Box::new(TestImage::open(path, *width, *height)?)),
        Source::Screen => open_screen(),
        Source::TestCamera { width, height } => Ok(Box::new(TestPattern::new(*width, *height))),
        #[cfg(windows)]
        Source::Camera => Ok(Box::new(camera::open()?)),
        #[cfg(target_os = "macos")]
        Source::Camera => mac_camera::open(),
        #[cfg(not(any(windows, target_os = "macos")))]
        Source::Camera => anyhow::bail!("Camera sharing requires Windows or macOS."),
    }
}

#[cfg(windows)]
fn open_screen() -> anyhow::Result<Box<dyn Capturer>> {
    windows::open()
}

#[cfg(target_os = "macos")]
fn open_screen() -> anyhow::Result<Box<dyn Capturer>> {
    macos::open()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn open_screen() -> anyhow::Result<Box<dyn Capturer>> {
    anyhow::bail!("Screen sharing works on Windows and macOS only.")
}

/// The size of the main display, if it can be told without capturing.
pub fn screen_size(source: &Source) -> Option<(u32, u32)> {
    match source {
        Source::TestPattern { width, height } => Some((*width, *height)),
        Source::TestImage { width, height, .. } => Some((*width, *height)),
        Source::TestCamera { width, height } => Some((*width, *height)),
        Source::Camera => None,
        #[cfg(windows)]
        Source::Screen => windows::screen_size(),
        #[cfg(not(windows))]
        Source::Screen => None,
    }
}

/// Moving colour bars, a sweeping block and a binary counter: every picture differs,
/// so a receiver can see that the pictures keep coming.
pub struct TestPattern {
    frame: Frame,
    n: u64,
    started: Instant,
}

impl TestPattern {
    pub fn new(width: u32, height: u32) -> TestPattern {
        let (width, height) = (width.clamp(16, 7680) & !1, height.clamp(16, 4320) & !1);
        TestPattern {
            frame: Frame::new(width, height),
            n: 0,
            started: Instant::now(),
        }
    }

    /// How many pictures were made.
    pub fn count(&self) -> u64 {
        self.n
    }
}

const BARS: [[u8; 3]; 8] = [
    [235, 235, 235],
    [16, 235, 235],
    [235, 235, 16],
    [16, 235, 16],
    [235, 16, 235],
    [16, 16, 235],
    [235, 16, 16],
    [16, 16, 16],
];

/// The test pattern's colour bars, moved `shift` pixels to the left, darker toward
/// the bottom. Fills the whole picture.
pub fn draw_bars(f: &mut Frame, shift: usize) {
    let (w, h) = (f.width as usize, f.height as usize);
    let stride = f.stride;
    let bar_w = w.div_ceil(BARS.len()).max(1);
    for y in 0..h {
        let row = &mut f.data[y * stride..y * stride + w * 4];
        for x in 0..w {
            let c = BARS[((x + shift) % w) / bar_w % BARS.len()];
            let shade = (y * 255 / h.max(1)) as u8 / 4;
            let px = &mut row[x * 4..x * 4 + 4];
            px[0] = c[2].saturating_sub(shade);
            px[1] = c[1].saturating_sub(shade);
            px[2] = c[0].saturating_sub(shade);
            px[3] = 255;
        }
    }
}

/// How far the test pattern's bars have moved after `elapsed_ms`: 125 pixels a second.
pub fn pattern_shift(elapsed_ms: u128, width: u32) -> usize {
    (elapsed_ms as usize / 8) % (width as usize).max(1)
}

/// Where the test pattern's sweeping white block is in picture `n`: (x, y, side).
pub fn pattern_block(n: u64, width: u32, height: u32) -> (usize, usize, usize) {
    let (w, h) = (width as usize, height as usize);
    let bs = (h / 6).max(4);
    let bx = (n as usize * 7) % w.saturating_sub(bs).max(1);
    (bx, h / 2 - bs / 2, bs)
}

/// Squares in the stamp row: the low 32 bits of the time the picture was made.
pub const STAMP_BITS: usize = 32;

/// The side of one square of the test pattern's two rows of squares.
pub fn stamp_cell(width: u32) -> usize {
    (width as usize / 40).max(2)
}

/// The two rows of black and white squares at the bottom-left corner of the test
/// pattern. Top row: when the picture was made (Unix milliseconds, the low 32 bits,
/// lowest first), so a measuring tool can read the delay from capture to shown off
/// the decoded picture itself. Bottom row: the picture's number (16 bits).
pub struct Strip {
    pub cell: usize,
    pub frame: Frame,
}

impl Strip {
    pub fn new(width: u32) -> Strip {
        let cell = stamp_cell(width);
        Strip {
            cell,
            frame: Frame::new((STAMP_BITS * cell) as u32, (2 * cell) as u32),
        }
    }

    pub fn draw(&mut self, n: u64, unix_ms: u64) {
        let cs = self.cell;
        for bit in 0..STAMP_BITS {
            let shade = |on: bool| if on { [255, 255, 255] } else { [0, 0, 0] };
            fill(
                &mut self.frame,
                bit * cs,
                0,
                cs,
                cs,
                shade((unix_ms >> bit) & 1 == 1),
            );
            fill(
                &mut self.frame,
                bit * cs,
                cs,
                cs,
                cs,
                shade(bit < 16 && (n >> bit) & 1 == 1),
            );
        }
    }
}

/// Reads a test pattern's stamp back from a picture `f` in which one square is
/// `cell` pixels wide and high: (the low 32 bits of the capture time in
/// milliseconds, the picture's number).
pub fn read_stamp(f: &Frame, cell: f64) -> (u32, u16) {
    let lit = |col: usize, row_from_bottom: f64| -> bool {
        let x = (((col as f64 + 0.5) * cell) as usize).min(f.width as usize - 1);
        let y = (f.height as f64 - row_from_bottom * cell).max(0.0) as usize;
        let i = y.min(f.height as usize - 1) * f.stride + x * 4;
        (f.data[i] as u32 + f.data[i + 1] as u32 + f.data[i + 2] as u32) > 384
    };
    let (mut ms, mut n) = (0u32, 0u16);
    for bit in 0..STAMP_BITS {
        if lit(bit, 1.5) {
            ms |= 1 << bit;
        }
        if bit < 16 && lit(bit, 0.5) {
            n |= 1 << bit;
        }
    }
    (ms, n)
}

pub(crate) fn unix_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

impl Capturer for TestPattern {
    fn method(&self) -> &'static str {
        "test pattern"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        self.n += 1;
        let (w, h) = (self.frame.width, self.frame.height);
        let shift = pattern_shift(self.started.elapsed().as_millis(), w);
        draw_bars(&mut self.frame, shift);
        // A white block sweeping across the middle.
        let (bx, by, bs) = pattern_block(self.n, w, h);
        fill(&mut self.frame, bx, by, bs, bs, [255, 255, 255]);
        // The stamp and the counter at the bottom-left corner.
        let mut strip = Strip::new(w);
        strip.draw(self.n, unix_us() / 1000);
        let y0 = h as usize - strip.frame.height as usize;
        for y in 0..strip.frame.height as usize {
            let src = strip.frame.row(y as u32);
            let at = (y0 + y) * self.frame.stride;
            self.frame.data[at..at + src.len()].copy_from_slice(src);
        }
        Ok(&self.frame)
    }
}

/// A still picture made to move (see [`Source::TestImage`]): the left half stays
/// still (its small text shows how sharp pictures arrive), the right half scrolls
/// up 240 pixels a second and colour bars sweep along the bottom at 1400 a second.
pub struct TestImage {
    base: Vec<u8>,
    frame: Frame,
    started: Instant,
}

impl TestImage {
    pub fn open(path: &std::path::Path, width: u32, height: u32) -> anyhow::Result<TestImage> {
        let base = std::fs::read(path)?;
        anyhow::ensure!(
            base.len() == width as usize * height as usize * 4 && width >= 16 && height >= 16,
            "the test picture isn't {width}x{height} BGRA"
        );
        Ok(TestImage {
            base,
            frame: Frame::new(width, height),
            started: Instant::now(),
        })
    }
}

impl Capturer for TestImage {
    fn method(&self) -> &'static str {
        "test picture"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        let (w, h) = (self.frame.width as usize, self.frame.height as usize);
        let t = self.started.elapsed().as_secs_f64();
        let scroll = (t * 240.0) as usize % h;
        let half = (w / 2) * 4;
        for y in 0..h {
            let dst = &mut self.frame.data[y * w * 4..(y + 1) * w * 4];
            dst[..half].copy_from_slice(&self.base[y * w * 4..y * w * 4 + half]);
            let sy = (y + scroll) % h;
            dst[half..].copy_from_slice(&self.base[sy * w * 4 + half..(sy + 1) * w * 4]);
        }
        let (bw, bh) = ((w / 6).max(8), (h / 5).max(8));
        let bx = (t * 1400.0) as usize % (w - bw).max(1);
        let by = h - bh - h / 20;
        for (i, c) in BARS.iter().enumerate() {
            let x0 = bx + i * bw / BARS.len();
            fill(&mut self.frame, x0, by, bw / BARS.len() + 1, bh, *c);
        }
        Ok(&self.frame)
    }
}

fn fill(f: &mut Frame, x0: usize, y0: usize, w: usize, h: usize, rgb: [u8; 3]) {
    let (fw, fh) = (f.width as usize, f.height as usize);
    for y in y0..(y0 + h).min(fh) {
        for x in x0..(x0 + w).min(fw) {
            let i = y * f.stride + x * 4;
            f.data[i] = rgb[2];
            f.data[i + 1] = rgb[1];
            f.data[i + 2] = rgb[0];
            f.data[i + 3] = 255;
        }
    }
}

/// The size a picture is sent at: the screen scaled down (never up) to fit
/// `max_w` x `max_h`, keeping its shape, with even sides (H.264 needs them).
pub fn fit(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (width, height) = (width.max(2), height.max(2));
    let scale = f64::min(
        1.0,
        f64::min(max_w as f64 / width as f64, max_h as f64 / height as f64),
    );
    let w = ((width as f64 * scale).round() as u32).max(2) & !1;
    let h = ((height as f64 * scale).round() as u32).max(2) & !1;
    (w, h)
}

/// Scales `src` into `dst` (already sized), averaging 2 x 2 source pixels around
/// each sample. With equal sizes it is a plain copy.
pub fn scale_into(src: &Frame, dst: &mut Frame) {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let (dw, dh) = (dst.width as usize, dst.height as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    if sw == dw && sh == dh {
        for y in 0..dh {
            let s = &src.data[y * src.stride..y * src.stride + dw * 4];
            dst.data[y * dst.stride..y * dst.stride + dw * 4].copy_from_slice(s);
        }
        return;
    }
    // 16.16 fixed point steps.
    let step_x = ((sw as u64) << 16) / dw as u64;
    let step_y = ((sh as u64) << 16) / dh as u64;
    for y in 0..dh {
        let sy = ((y as u64 * step_y) >> 16) as usize;
        let sy2 = (sy + 1).min(sh - 1);
        let r0 = &src.data[sy * src.stride..];
        let r1 = &src.data[sy2 * src.stride..];
        let out = &mut dst.data[y * dst.stride..y * dst.stride + dw * 4];
        for x in 0..dw {
            let sx = ((x as u64 * step_x) >> 16) as usize;
            let sx2 = (sx + 1).min(sw - 1);
            let (a, b) = (sx * 4, sx2 * 4);
            for c in 0..4 {
                let sum = r0[a + c] as u32 + r0[b + c] as u32 + r1[a + c] as u32 + r1[b + c] as u32;
                out[x * 4 + c] = (sum / 4) as u8;
            }
        }
    }
}

/// Never route Evani.Link, OBS or another known virtual output back to the
/// sender as the local camera. Older OBS filters predate Windows' virtual API.
#[cfg(any(windows, test))]
fn windows_virtual_camera(name: &str, link: &str) -> bool {
    let name = name.to_ascii_lowercase();
    link.to_ascii_lowercase().contains("vcamdevapi")
        || [
            "virtual camera",
            "virtual webcam",
            "obs-camera",
            "evani.link camera",
        ]
        .iter()
        .any(|label| name.contains(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_cameras_are_never_shared() {
        assert!(windows_virtual_camera(
            "Desk camera Windows Virtual Camera",
            r"\\?\SWD#VCAMDEVAPI#..."
        ));
        assert!(windows_virtual_camera("Anything", r"\\?\swd#vcamdevapi#x"));
        for name in [
            "OBS Virtual Camera",
            "OBS-Camera",
            "OBS-Camera2",
            "Virtual Webcam",
            "Evani.Link Camera",
        ] {
            assert!(windows_virtual_camera(name, "software device"));
        }
        assert!(!windows_virtual_camera(
            "Integrated Camera",
            r"\\?\USB#VID_04F2&PID_B6DD#..."
        ));
    }

    #[test]
    fn pattern_changes_every_picture() {
        let mut p = TestPattern::new(320, 180);
        let a = p.capture().unwrap().data.clone();
        let b = p.capture().unwrap().data.clone();
        assert_eq!(a.len(), 320 * 180 * 4);
        assert_ne!(a, b);
        assert_eq!(p.count(), 2);
    }

    #[test]
    fn fit_scales_down_keeps_shape_and_even_sides() {
        assert_eq!(fit(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(fit(1280, 720, 1920, 1080), (1280, 720));
        assert_eq!(fit(2560, 1600, 1920, 1080), (1728, 1080));
        let (w, h) = fit(1365, 767, 1920, 1080);
        assert_eq!((w % 2, h % 2), (0, 0));
    }

    #[test]
    fn scaling_halves_a_picture() {
        let mut p = TestPattern::new(640, 360);
        let src = p.capture().unwrap().clone();
        let mut dst = Frame::new(320, 180);
        scale_into(&src, &mut dst);
        assert!(dst.data.iter().any(|b| *b != 0));
        assert_eq!(dst.row(0).len(), 320 * 4);
    }

    #[test]
    fn hook_values() {
        assert_eq!(Source::from_hook(None), Source::Screen);
        assert_eq!(
            Source::from_hook(Some("pattern")),
            Source::TestPattern {
                width: 1280,
                height: 720
            }
        );
        assert_eq!(
            Source::from_hook(Some("pattern:640x360")),
            Source::TestPattern {
                width: 640,
                height: 360
            }
        );
    }
}
