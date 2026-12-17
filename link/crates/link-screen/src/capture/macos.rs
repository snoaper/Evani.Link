//! macOS capture: ScreenCaptureKit (`SCScreenshotManager`, macOS 14 or later) of the
//! main display, pointer included, in BGRA at the display's real pixel size.
//!
//! The first capture makes macOS ask the owner for "Screen Recording" permission;
//! until it is given, capture fails with a plain sentence saying where to allow it.

use std::{sync::mpsc, time::Duration};

use anyhow::{Context, anyhow};
use block2::RcBlock;
use objc2::{AnyThread, rc::Retained};
use objc2_core_graphics::{
    CGDataProvider, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGImage, CGMainDisplayID,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCWindow,
};

use super::{Capturer, Frame};

/// `kCVPixelFormatType_32BGRA` ('BGRA').
const PIXEL_BGRA: u32 = 0x4247_5241;
const WAIT: Duration = Duration::from_secs(3);
const NO_PERMISSION: &str = "macOS doesn't allow Evani.Link to see the screen yet. Allow it in \
     System Settings > Privacy & Security > Screen & System Audio Recording, then try again.";

/// Objective-C objects passed between the completion handlers' threads and the
/// capture thread.
struct Sendable<T>(T);
// SAFETY: ScreenCaptureKit's objects are immutable once made and may be used from
// any thread; each value is moved, never shared.
unsafe impl<T> Send for Sendable<T> {}

struct Sck {
    filter: Retained<SCContentFilter>,
    config: Retained<SCStreamConfiguration>,
    frame: Frame,
}

// SAFETY: see `Sendable`; the capturer is used by one thread at a time.
unsafe impl Send for Sck {}

pub fn open() -> anyhow::Result<Box<dyn Capturer>> {
    let display = main_display()?;
    let main = CGMainDisplayID();
    let (w, h) = (
        CGDisplayPixelsWide(main).max(2) as u32 & !1,
        CGDisplayPixelsHigh(main).max(2) as u32 & !1,
    );
    // SAFETY: plain ScreenCaptureKit object set-up.
    let (filter, config) = unsafe {
        let none: Retained<NSArray<SCWindow>> = NSArray::new();
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &display,
            &none,
        );
        let config = SCStreamConfiguration::new();
        config.setWidth(w as usize);
        config.setHeight(h as usize);
        config.setPixelFormat(PIXEL_BGRA);
        config.setShowsCursor(true);
        config.setCapturesAudio(false);
        (filter, config)
    };
    Ok(Box::new(Sck {
        filter,
        config,
        frame: Frame::new(w, h),
    }))
}

/// The display at the desktop's origin (the main display), else the first one.
fn main_display() -> anyhow::Result<Retained<SCDisplay>> {
    let (tx, rx) = mpsc::channel::<Result<Sendable<Retained<SCShareableContent>>, String>>();
    let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        // SAFETY: the pointers are valid for the handler's duration; retaining keeps
        // the content alive after it returns.
        let got = unsafe { Retained::retain(content) };
        let r = match got {
            Some(c) => Ok(Sendable(c)),
            None => Err(if err.is_null() {
                "no shareable content".to_string()
            } else {
                // SAFETY: a non-null NSError for the handler's duration.
                unsafe { (*err).localizedDescription().to_string() }
            }),
        };
        let _ = tx.send(r);
    });
    // SAFETY: the block lives until the handler has run (it is retained by the call).
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    let content = rx
        .recv_timeout(WAIT)
        .map_err(|_| anyhow!("macOS didn't list the displays in time."))?
        .map_err(|e| anyhow!("{NO_PERMISSION} ({e})"))?
        .0;
    // SAFETY: reading the content's display list.
    let displays = unsafe { content.displays() };
    let main = CGMainDisplayID();
    let mut first = None;
    for d in displays.iter() {
        // SAFETY: a property read.
        if unsafe { d.displayID() } == main {
            return Ok(d);
        }
        if first.is_none() {
            first = Some(d);
        }
    }
    first.context("No display is attached.")
}

impl Capturer for Sck {
    fn method(&self) -> &'static str {
        "ScreenCaptureKit"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        let (tx, rx) = mpsc::channel::<Result<Sendable<Vec<u8>>, String>>();
        let (w, h) = (self.frame.width as usize, self.frame.height as usize);
        let block = RcBlock::new(move |image: *mut CGImage, err: *mut NSError| {
            // SAFETY: the image pointer is valid for the handler's duration.
            let img = unsafe { image.as_ref() };
            let r = match img {
                Some(img) => copy_bgra(img, w, h).map(Sendable),
                None => Err(if err.is_null() {
                    "no picture".to_string()
                } else {
                    // SAFETY: a non-null NSError for the handler's duration.
                    unsafe { (*err).localizedDescription().to_string() }
                }),
            };
            let _ = tx.send(r);
        });
        // SAFETY: filter and configuration outlive the call; the block is retained by it.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &self.filter,
                &self.config,
                Some(&block),
            );
        }
        let data = rx
            .recv_timeout(WAIT)
            .map_err(|_| anyhow!("macOS didn't give a picture of the screen in time."))?
            .map_err(|e| anyhow!("{NO_PERMISSION} ({e})"))?
            .0;
        self.frame.data = data;
        Ok(&self.frame)
    }
}

/// The picture's pixels as tightly packed BGRA rows of `w` x `h`.
fn copy_bgra(img: &CGImage, w: usize, h: usize) -> Result<Vec<u8>, String> {
    let (iw, ih) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
    if CGImage::bits_per_pixel(Some(img)) != 32 {
        return Err("the picture isn't 32 bits a pixel".into());
    }
    let row = CGImage::bytes_per_row(Some(img));
    let provider = CGImage::data_provider(Some(img)).ok_or("the picture has no data")?;
    let data = CGDataProvider::data(Some(&provider)).ok_or("the picture's data can't be read")?;
    // SAFETY: the bytes are not changed while this slice lives (we own a copy).
    let bytes = unsafe { data.as_bytes_unchecked() };
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h.min(ih) {
        let n = w.min(iw) * 4;
        let src = &bytes[y * row..y * row + n];
        out[y * w * 4..y * w * 4 + n].copy_from_slice(src);
    }
    Ok(out)
}
