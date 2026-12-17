//! By-hand timings of the processor path, on synthetic pictures only: the real
//! screen is never touched. They print where a picture's time goes on this
//! computer; nothing is asserted beyond "it ran".
//!
//! ```text
//! cargo test -p link-screen --test stages -- --ignored --exact card_encode_trace --nocapture
//! cargo test -p link-screen --test stages -- --ignored --exact full_frame_copy_cost --nocapture
//! ```
//!
//! Sizes come from the environment: `EVANI_LINK_STAGE_SOURCE` (the screen, `WxH`,
//! default 3440x1440), `EVANI_LINK_STAGE_MAX` (the largest picture sent, default
//! 1920x1080), `EVANI_LINK_STAGE_FPS` (default 30), `EVANI_LINK_STAGE_SECONDS`
//! (default 6). The defaults are the owner's stream of 2026-11-15: an ultrawide
//! screen sent as 1920 x 804 at up to 30 a second by the graphics card's encoder.

use std::time::{Duration, Instant};

#[cfg(windows)]
use link_screen::Codec;
#[cfg(windows)]
use link_screen::capture::{Capturer, Frame, TestPattern, fit, scale_into};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[cfg(windows)]
fn size(var: &str, default: (u32, u32)) -> (u32, u32) {
    std::env::var(var)
        .ok()
        .and_then(|v| {
            let (w, h) = v.trim().split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or(default)
}

#[cfg(windows)]
fn number(var: &str, default: u32) -> u32 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// One picture's times through the processor path.
#[cfg(windows)]
struct Row {
    at_ms: f64,
    make_ms: f64,
    scale_ms: f64,
    encode_ms: f64,
    bytes: Option<usize>,
    key: bool,
}

/// The graphics card's H.264 encoder (through Windows) fed at a steady pace, as the picture loop feeds it:
/// a moving test pattern, scaled to the size sent, one picture every 1/fps.
/// Prints each second's pictures and the slowest ones, so a slow-down that starts
/// after the first second shows.
#[cfg(windows)]
#[test]
#[ignore = "timing; run by hand"]
fn card_encode_trace() {
    let (sw, sh) = size("EVANI_LINK_STAGE_SOURCE", (3440, 1440));
    let (mw, mh) = size("EVANI_LINK_STAGE_MAX", (1920, 1080));
    let fps = number("EVANI_LINK_STAGE_FPS", 30).clamp(1, 120);
    let seconds = number("EVANI_LINK_STAGE_SECONDS", 6).clamp(1, 600);
    let (w, h) = fit(sw, sh, mw, mh);
    let mut pattern = TestPattern::new(sw, sh);
    let mut enc = link_screen::encode::new_encoder(Codec::H264, w, h, fps).expect("encoder");
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut scaled = Frame::new(w, h);
    let mut rows: Vec<Row> = Vec::new();
    let t0 = Instant::now();
    let mut next = t0;
    while t0.elapsed() < Duration::from_secs(seconds as u64) {
        let a = Instant::now();
        let src = pattern.capture().expect("pattern");
        let b = Instant::now();
        scale_into(src, &mut scaled);
        let c = Instant::now();
        let out = enc.encode(&scaled).expect("encode");
        let d = Instant::now();
        rows.push(Row {
            at_ms: ms(a - t0),
            make_ms: ms(b - a),
            scale_ms: ms(c - b),
            encode_ms: ms(d - c),
            bytes: out.as_ref().map(|e| e.data.len()),
            key: out.as_ref().is_some_and(|e| e.key),
        });
        // Pace to the frame rate, as the picture loop does.
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    eprintln!(
        "the card's H.264, screen {sw}x{sh} sent as {w}x{h}, asked {fps} a second, {} ms a picture allowed",
        (1000.0 / fps as f64).round()
    );
    eprintln!(
        "second: tried | sent | skipped by the encoder | make pattern ms | scale ms | encode ms avg / max"
    );
    for s in 0..seconds {
        let in_s: Vec<&Row> = rows
            .iter()
            .filter(|r| r.at_ms >= s as f64 * 1000.0 && r.at_ms < (s + 1) as f64 * 1000.0)
            .collect();
        if in_s.is_empty() {
            eprintln!("{s:>2}: none");
            continue;
        }
        let n = in_s.len() as f64;
        let sent = in_s.iter().filter(|r| r.bytes.is_some()).count();
        let avg = |f: fn(&Row) -> f64| in_s.iter().map(|r| f(r)).sum::<f64>() / n;
        let max_enc = in_s.iter().map(|r| r.encode_ms).fold(0.0, f64::max);
        eprintln!(
            "{s:>2}: {:>3} | {sent:>3} | {:>3} | {:>5.1} | {:>5.1} | {:>6.1} / {:>6.1}",
            in_s.len(),
            in_s.len() - sent,
            avg(|r| r.make_ms),
            avg(|r| r.scale_ms),
            avg(|r| r.encode_ms),
            max_enc,
        );
    }
    let total = rows.len();
    let sent = rows.iter().filter(|r| r.bytes.is_some()).count();
    let keys = rows.iter().filter(|r| r.key).count();
    let bytes: usize = rows.iter().filter_map(|r| r.bytes).sum();
    eprintln!(
        "total: {total} tried, {sent} sent ({keys} key), {} skipped by the encoder, {} kbit/s",
        total - sent,
        bytes * 8 / seconds as usize / 1000
    );
    let mut slow: Vec<&Row> = rows.iter().collect();
    slow.sort_by(|a, b| b.encode_ms.total_cmp(&a.encode_ms));
    eprintln!("slowest encodes (at ms: encode ms, bytes):");
    for r in slow.iter().take(8) {
        eprintln!(
            "  {:>7.0}: {:>7.1} ms, {:?}{}",
            r.at_ms,
            r.encode_ms,
            r.bytes,
            if r.key { " key" } else { "" }
        );
    }
    eprintln!(
        "first 45 encodes, ms: {}",
        rows.iter()
            .take(45)
            .map(|r| format!("{:.0}", r.encode_ms))
            .collect::<Vec<_>>()
            .join(" ")
    );
    assert!(total > 0);
}

/// What the Windows screen capture copies on the processor for every picture
/// before any scaling or encoding: the picture read back from the graphics card,
/// then copied twice more (to draw the pointer on, and into the frame handed on).
#[test]
#[ignore = "timing; run by hand"]
fn full_frame_copy_cost() {
    for (w, h) in [(1920u32, 1080u32), (2560, 1600), (3440, 1440), (3840, 2160)] {
        let a = vec![7u8; w as usize * h as usize * 4];
        let mut b = vec![0u8; a.len()];
        let mut c = vec![0u8; a.len()];
        let mut d = vec![0u8; a.len()];
        b.copy_from_slice(&a);
        let n = 30;
        let t = Instant::now();
        for i in 0..n {
            b.copy_from_slice(&a);
            c.copy_from_slice(&b);
            d.copy_from_slice(&c);
            std::hint::black_box(d[i]);
        }
        eprintln!(
            "{w}x{h}: three full-picture copies take {:.1} ms a picture ({} MB each)",
            ms(t.elapsed()) / n as f64,
            a.len() >> 20
        );
    }
}
