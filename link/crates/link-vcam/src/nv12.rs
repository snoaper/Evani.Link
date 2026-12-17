//! Pictures in the camera's one format: 1280 x 720 NV12 (a full-size Y plane, then interleaved
//! U and V at half size), BT.601 studio range, as the virtual camera reads them. Decoded H.264
//! pictures (NV12 or I420) go in as they are; picture-mode pictures (BGRA) are converted.

use crate::wire::{FRAME_BYTES, HEIGHT, WIDTH};

const W: usize = WIDTH as usize;
const H: usize = HEIGHT as usize;

/// A black picture.
pub fn black() -> Vec<u8> {
    let mut v = vec![16u8; FRAME_BYTES];
    v[W * H..].fill(128);
    v
}

/// Where a `w` x `h` picture goes inside 1280 x 720, keeping its shape: (x, y, width, height),
/// all even. A picture of exactly that size fills it.
pub fn fit_box(w: usize, h: usize) -> (usize, usize, usize, usize) {
    if w == 0 || h == 0 {
        return (0, 0, 0, 0);
    }
    let scale = f64::min(W as f64 / w as f64, H as f64 / h as f64);
    let bw = (((w as f64 * scale).round() as usize).min(W)) & !1;
    let bh = (((h as f64 * scale).round() as usize).min(H)) & !1;
    (((W - bw) / 2) & !1, ((H - bh) / 2) & !1, bw, bh)
}

/// Where a `w` x `h` picture goes in the frame, and which picture point each frame point takes
/// (nearest, 16.16 fixed point).
struct Fit {
    w: usize,
    h: usize,
    bx: usize,
    by: usize,
    bw: usize,
    bh: usize,
    sx: u64,
    sy: u64,
}

impl Fit {
    fn new(w: usize, h: usize) -> Option<Fit> {
        let (bx, by, bw, bh) = fit_box(w, h);
        if bw == 0 || bh == 0 {
            return None;
        }
        Some(Fit {
            w,
            h,
            bx,
            by,
            bw,
            bh,
            sx: ((w as u64) << 16) / bw as u64,
            sy: ((h as u64) << 16) / bh as u64,
        })
    }

    /// The picture column for frame column `dx` of the box.
    fn col(&self, dx: usize) -> usize {
        (((dx as u64 * self.sx) >> 16) as usize).min(self.w - 1)
    }

    /// The picture row for frame row `dy` of the box.
    fn row(&self, dy: usize) -> usize {
        (((dy as u64 * self.sy) >> 16) as usize).min(self.h - 1)
    }

    /// Fills the box's part of the Y plane, taking each point from `y` (rows `y_stride` apart).
    fn luma(&self, y: &[u8], y_stride: usize, yp: &mut [u8]) {
        for dy in 0..self.bh {
            let row = &y[self.row(dy) * y_stride..];
            let at = (self.by + dy) * W + self.bx;
            for (dx, px) in yp[at..at + self.bw].iter_mut().enumerate() {
                *px = row[self.col(dx)];
            }
        }
    }

    /// Fills the box's part of the UV plane: `uv(chroma column, chroma row)` gives (U, V).
    fn chroma(&self, uvp: &mut [u8], uv: impl Fn(usize, usize) -> (u8, u8)) {
        let (cw, ch) = (self.w.div_ceil(2), self.h.div_ceil(2));
        for dy in 0..self.bh / 2 {
            let src_y = (self.row(2 * dy) / 2).min(ch - 1);
            let at = (self.by / 2 + dy) * W + self.bx;
            let dst = &mut uvp[at..at + self.bw];
            for dx in 0..self.bw / 2 {
                let (u, v) = uv((self.col(2 * dx) / 2).min(cw - 1), src_y);
                dst[2 * dx] = u;
                dst[2 * dx + 1] = v;
            }
        }
    }
}

/// Puts a decoded I420 picture (three planes with their strides) into `out` (1280 x 720 NV12),
/// scaled to fit with black bars where the shapes differ. Planes that are too short for their
/// size and stride are refused (`false`) and `out` is left black.
#[allow(clippy::too_many_arguments)]
pub fn from_i420(
    w: usize,
    h: usize,
    y: &[u8],
    y_stride: usize,
    u: &[u8],
    v: &[u8],
    uv_stride: usize,
    out: &mut Vec<u8>,
) -> bool {
    out.clear();
    out.extend_from_slice(&black());
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let enough = w >= 2
        && h >= 2
        && y_stride >= w
        && uv_stride >= cw
        && y.len() >= y_stride * (h - 1) + w
        && u.len() >= uv_stride * (ch - 1) + cw
        && v.len() >= uv_stride * (ch - 1) + cw;
    let Some(fit) = Fit::new(w, h).filter(|_| enough) else {
        return false;
    };
    let (yp, uvp) = out.split_at_mut(W * H);
    fit.luma(y, y_stride, yp);
    fit.chroma(uvp, |x, r| (u[r * uv_stride + x], v[r * uv_stride + x]));
    true
}

/// Puts a decoded NV12 picture (a Y plane, then U and V interleaved, with their strides) into
/// `out` (1280 x 720 NV12), scaled to fit with black bars where the shapes differ. Planes that
/// are too short for their size and stride are refused (`false`) and `out` is left black.
pub fn from_nv12(
    w: usize,
    h: usize,
    y: &[u8],
    y_stride: usize,
    uv: &[u8],
    uv_stride: usize,
    out: &mut Vec<u8>,
) -> bool {
    out.clear();
    out.extend_from_slice(&black());
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let enough = w >= 2
        && h >= 2
        && y_stride >= w
        && uv_stride >= 2 * cw
        && y.len() >= y_stride * (h - 1) + w
        && uv.len() >= uv_stride * (ch - 1) + 2 * cw;
    let Some(fit) = Fit::new(w, h).filter(|_| enough) else {
        return false;
    };
    let (yp, uvp) = out.split_at_mut(W * H);
    fit.luma(y, y_stride, yp);
    fit.chroma(uvp, |x, r| {
        let at = r * uv_stride + 2 * x;
        (uv[at], uv[at + 1])
    });
    true
}

/// BT.601 studio range, as the virtual camera reads its pictures: (Y, U, V) for one colour.
fn yuv(r: i32, g: i32, b: i32) -> (u8, u8, u8) {
    let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    (
        y.clamp(16, 235) as u8,
        u.clamp(16, 240) as u8,
        v.clamp(16, 240) as u8,
    )
}

/// Puts a decoded BGRA picture (picture mode: JPEG; `stride` bytes a row) into `out` (1280 x
/// 720 NV12, BT.601 studio range), scaled to fit with black bars where the shapes differ. A
/// picture too short for its size and stride is refused (`false`) and `out` is left black.
pub fn from_bgra(w: usize, h: usize, data: &[u8], stride: usize, out: &mut Vec<u8>) -> bool {
    out.clear();
    out.extend_from_slice(&black());
    let enough = w >= 2 && h >= 2 && stride >= 4 * w && data.len() >= stride * (h - 1) + 4 * w;
    let Some(fit) = Fit::new(w, h).filter(|_| enough) else {
        return false;
    };
    let (yp, uvp) = out.split_at_mut(W * H);
    let px = |x: usize, y: usize| {
        let at = y * stride + 4 * x;
        (data[at + 2] as i32, data[at + 1] as i32, data[at] as i32)
    };
    for dy in 0..fit.bh {
        let sy = fit.row(dy);
        let at = (fit.by + dy) * W + fit.bx;
        for (dx, o) in yp[at..at + fit.bw].iter_mut().enumerate() {
            let (r, g, b) = px(fit.col(dx), sy);
            *o = yuv(r, g, b).0;
        }
    }
    // Each U and V from the four picture points under its 2 x 2 frame block.
    for dy in 0..fit.bh / 2 {
        let (r0, r1) = (fit.row(2 * dy), fit.row(2 * dy + 1));
        let at = (fit.by / 2 + dy) * W + fit.bx;
        let dst = &mut uvp[at..at + fit.bw];
        for dx in 0..fit.bw / 2 {
            let (c0, c1) = (fit.col(2 * dx), fit.col(2 * dx + 1));
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (x, y) in [(c0, r0), (c1, r0), (c0, r1), (c1, r1)] {
                let p = px(x, y);
                (r, g, b) = (r + p.0, g + p.1, b + p.2);
            }
            let (_, u, v) = yuv((r + 2) / 4, (g + 2) / 4, (b + 2) / 4);
            dst[2 * dx] = u;
            dst[2 * dx + 1] = v;
        }
    }
    true
}

/// A moving test pattern (tests and the Windows Sandbox check; nothing real): eight bars that
/// move with `n` and a white block whose place encodes `n`.
pub fn test_pattern(n: u64) -> Vec<u8> {
    let mut out = black();
    let bars: [(u8, u8, u8); 8] = [
        (235, 128, 128),
        (210, 16, 146),
        (170, 166, 16),
        (145, 54, 34),
        (106, 202, 222),
        (81, 90, 240),
        (41, 240, 110),
        (16, 128, 128),
    ];
    let shift = (n as usize * 8) % W;
    let bar_w = W / bars.len();
    let (yp, uvp) = out.split_at_mut(W * H);
    for y in 0..H {
        for x in 0..W {
            yp[y * W + x] = bars[((x + shift) % W) / bar_w % 8].0;
        }
    }
    for y in 0..H / 2 {
        for x in 0..W / 2 {
            let b = bars[((2 * x + shift) % W) / bar_w % 8];
            uvp[y * W + 2 * x] = b.1;
            uvp[y * W + 2 * x + 1] = b.2;
        }
    }
    let bs = 80;
    let bx = (n as usize * 13) % (W - bs);
    for y in (H / 2 - bs / 2)..(H / 2 + bs / 2) {
        yp[y * W + bx..y * W + bx + bs].fill(235);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_720p_picture_fills_the_frame() {
        assert_eq!(fit_box(1280, 720), (0, 0, 1280, 720));
        let (x, y, w, h) = fit_box(640, 480);
        assert_eq!((w, h), (960, 720));
        assert_eq!((x, y), (160, 0));
        assert_eq!(fit_box(0, 10), (0, 0, 0, 0));
    }

    #[test]
    fn i420_goes_in_with_bars() {
        let (w, h) = (640usize, 480usize);
        let y = vec![200u8; w * h];
        let u = vec![90u8; w * h / 4];
        let v = vec![170u8; w * h / 4];
        let mut out = Vec::new();
        assert!(from_i420(w, h, &y, w, &u, &v, w / 2, &mut out));
        assert_eq!(out.len(), FRAME_BYTES);
        // Inside the box: the picture; outside: black.
        assert_eq!(out[360 * W + 640], 200);
        assert_eq!(out[360 * W + 10], 16);
        let uv = &out[W * H..];
        assert_eq!(uv[180 * W + 640], 90);
        assert_eq!(uv[180 * W + 641], 170);
        assert_eq!(uv[180 * W + 10], 128);
    }

    #[test]
    fn short_planes_are_refused() {
        let mut out = Vec::new();
        assert!(!from_i420(
            640, 480, &[0; 10], 640, &[0; 10], &[0; 10], 320, &mut out
        ));
        assert_eq!(out, black());
    }

    #[test]
    fn nv12_goes_in_with_bars_and_matches_i420() {
        let (w, h) = (640usize, 480usize);
        // Planes with padding at each row's end, as decoders give them.
        let (ys, uvs) = (w + 64, w + 32);
        let y: Vec<u8> = (0..ys * h).map(|i| (i % ys % 200) as u8 + 20).collect();
        let mut uv = vec![0u8; uvs * h / 2];
        let (mut u, mut v) = (vec![0u8; w / 2 * h / 2], vec![0u8; w / 2 * h / 2]);
        for r in 0..h / 2 {
            for c in 0..w / 2 {
                let (a, b) = ((c % 97) as u8 + 60, (r % 89) as u8 + 100);
                uv[r * uvs + 2 * c] = a;
                uv[r * uvs + 2 * c + 1] = b;
                u[r * w / 2 + c] = a;
                v[r * w / 2 + c] = b;
            }
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        assert!(from_nv12(w, h, &y, ys, &uv, uvs, &mut a));
        assert!(from_i420(w, h, &y, ys, &u, &v, w / 2, &mut b));
        assert_eq!(a.len(), FRAME_BYTES);
        assert_eq!(a, b, "NV12 and I420 of the same picture fit the same way");
        // The bars stay black.
        assert_eq!(a[360 * W + 10], 16);
        assert_eq!(a[W * H + 180 * W + 10], 128);
        // A 720p picture is copied as it is.
        let y = vec![77u8; W * H];
        let uv: Vec<u8> = (0..W * H / 2).map(|i| (i % 7) as u8 + 120).collect();
        assert!(from_nv12(W, H, &y, W, &uv, W, &mut a));
        assert_eq!(&a[..W * H], &y[..]);
        assert_eq!(&a[W * H..], &uv[..]);
    }

    #[test]
    fn bgra_goes_in_as_bt601_studio_range() {
        let (w, h) = (640usize, 480usize);
        let stride = w * 4 + 16;
        let mut data = vec![0u8; stride * h];
        for r in 0..h {
            for c in 0..w {
                let p = &mut data[r * stride + 4 * c..r * stride + 4 * c + 4];
                // White on the left half, pure red on the right.
                p.copy_from_slice(if c < w / 2 {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 255, 255]
                });
            }
        }
        let mut out = Vec::new();
        assert!(from_bgra(w, h, &data, stride, &mut out));
        assert_eq!(out.len(), FRAME_BYTES);
        // 640 x 480 fills 960 x 720 from x = 160; white at x 300, red at x 1000.
        assert_eq!(out[360 * W + 300], 235, "white Y");
        let red_y = out[360 * W + 1000];
        assert!((80..=84).contains(&red_y), "red Y {red_y}");
        let uv = &out[W * H..];
        assert_eq!(
            (uv[180 * W + 300], uv[180 * W + 301]),
            (128, 128),
            "white UV"
        );
        let (ru, rv) = (uv[180 * W + 1000], uv[180 * W + 1001]);
        assert!((88..=92).contains(&ru) && rv == 240, "red U {ru}, V {rv}");
        // The bars stay black.
        assert_eq!(out[360 * W + 10], 16);
        assert_eq!(uv[180 * W + 10], 128);
        // Too short for its size: refused, black.
        assert!(!from_bgra(w, h, &data[..stride * 10], stride, &mut out));
        assert_eq!(out, black());
        assert!(!from_bgra(w, h, &data, w * 2, &mut out));
    }

    #[test]
    fn short_nv12_planes_are_refused() {
        let mut out = Vec::new();
        assert!(!from_nv12(640, 480, &[0; 10], 640, &[0; 10], 640, &mut out));
        assert_eq!(out, black());
        // A UV row narrower than the picture.
        let y = vec![0u8; 640 * 480];
        let uv = vec![0u8; 640 * 240];
        assert!(!from_nv12(640, 480, &y, 640, &uv, 320, &mut out));
        assert!(from_nv12(640, 480, &y, 640, &uv, 640, &mut out));
    }

    #[test]
    fn the_test_pattern_moves() {
        assert_ne!(test_pattern(1), test_pattern(2));
        assert_eq!(test_pattern(3).len(), FRAME_BYTES);
    }
}
