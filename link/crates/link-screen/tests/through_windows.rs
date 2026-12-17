//! The graphics card's encoder through Media Foundation (what AMD and Intel cards
//! use, and NVIDIA ones when the direct way is closed), in a test program of its
//! own: a program stays on the way to the card's encoder that it first opened
//! (`encode::route`), and the other test programs of this crate open NVIDIA's
//! encoder directly.
//!
//! | Test | Checks |
//! |---|---|
//! | `the_cards_encoder_makes_key_pictures_when_asked` | the encoder itself: a key picture first with its settings, other pictures after it, a key picture again when asked |
//! | `the_in_memory_maker_uses_the_cards_encoder` | the in-memory picture maker with that encoder: pictures come, a key picture first, each with its own capture time |
//!
//! Both skip on a computer with no hardware H.264 encoder, and only synthetic test
//! pictures are encoded.

#![cfg(windows)]

use std::{
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use link_screen::{
    Codec, Quality, Source, WatchRequest,
    capture::{Capturer, TestPattern},
    encode::{
        self, VideoEncoder,
        mf::{MfEncoder, hardware, nal_types},
    },
    make::{self, Next},
};

/// One at a time: both use the same card.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

#[test]
fn the_cards_encoder_makes_key_pictures_when_asked() {
    let _lock = one_at_a_time();
    let Some(hw) = hardware() else {
        eprintln!("no hardware H.264 encoder here: skipped");
        return;
    };
    eprintln!("hardware encoder: {} ({})", hw.name, hw.vendor);
    let mut p = TestPattern::new(1280, 720);
    let mut e = MfEncoder::new(1280, 720, 60, 8_000_000).expect("opens");
    let mut got = Vec::new();
    for _ in 0..30 {
        if let Some(x) = e.encode(p.capture().unwrap()).unwrap() {
            got.push(x);
        }
    }
    assert!(got.len() >= 25, "pictures out: {}", got.len());
    assert!(got[0].key, "the first is a key picture");
    assert!(nal_types(&got[0].data).contains(&7), "with its SPS");
    assert!(got.iter().skip(1).any(|g| !g.key));
    e.force_key();
    let mut key = false;
    for _ in 0..10 {
        if let Some(x) = e.encode(p.capture().unwrap()).unwrap() {
            key |= x.key;
        }
    }
    assert!(key, "a key picture when asked");
}

#[test]
fn the_in_memory_maker_uses_the_cards_encoder() {
    let _lock = one_at_a_time();
    if encode::hardware_h264().is_none() {
        eprintln!("no hardware H.264 encoder here: skipped");
        return;
    }
    let source = Source::TestPattern {
        width: 640,
        height: 360,
    };
    let req = WatchRequest {
        codecs: vec![Codec::H264],
        max_fps: 30,
        max_width: 1920,
        max_height: 1080,
    };
    let mut m = make::open_in_memory(&source, Codec::H264, &req, Quality::Best).unwrap();
    eprintln!("in-memory maker: {}", m.info().encoder);
    assert!(m.info().hardware, "{}", m.info().encoder);
    assert!(m.info().encoder.contains("through Windows"));
    let mut pictures = Vec::new();
    for _ in 0..20 {
        if let Next::Picture(p) = m.next(Duration::ZERO, false).unwrap() {
            pictures.push(p);
        }
    }
    assert!(pictures.len() >= 10, "pictures out: {}", pictures.len());
    assert!(pictures[0].key, "the first picture is a key picture");
    assert!(pictures.iter().skip(1).any(|p| !p.key));
    // Each picture carries its own capture time, in order.
    assert!(
        pictures
            .windows(2)
            .all(|w| w[1].captured_unix_us >= w[0].captured_unix_us)
    );
    // A smaller quality step, then a key picture when asked.
    m.set_step(2);
    let mut key = false;
    for i in 0..10 {
        if let Next::Picture(p) = m.next(Duration::ZERO, i == 0).unwrap() {
            key |= p.key;
        }
    }
    assert!(key, "a key picture when asked");
}
