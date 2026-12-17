//! One picture maker for every way pictures travel: capture, scaling and encoding
//! behind one call.
//!
//! | Maker | When | How |
//! |---|---|---|
//! | on the graphics card | Windows, H.264, an NVIDIA card whose driver can be called directly | [`crate::capture::gpu::GpuPipeline`]: the picture never leaves the card (about 2 to 3 ms a picture) |
//! | in memory | everything else | the screen is read into memory, scaled there, then encoded by the card through Media Foundation (AMD, Intel, NVIDIA), or as JPEG pictures on the processor (picture mode) |
//!
//! H.264 is only ever made on the graphics card. A watch that asked for H.264 on a
//! computer whose card has no encoder, or whose encoder doesn't open, is in picture
//! mode from its start (its `Started` says JPEG). A card encoder that stops part way
//! ends the watch with [`Next::Restart`]; the viewer starts the next one at once,
//! and that one is in picture mode ([`encode::LOST_FOR`]).
//!
//! A maker is opened, used and dropped on the picture thread.

use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    time::{Duration, Instant},
};

use crate::{
    capture::{self, Frame, Source},
    encode,
    proto::{Codec, WatchRequest},
    quality::Quality,
};

/// The share of the full bitrate at each quality step (0 = best).
pub const STEP_SHARE: [f64; encode::STEPS] = [1.0, 0.7, 0.5, 0.35, 0.25];

/// One finished picture.
#[derive(Debug, Clone)]
pub struct Made {
    pub data: Vec<u8>,
    pub key: bool,
    /// When the screen showed it (Unix microseconds on this computer's clock).
    pub captured_unix_us: u64,
    /// From then until the encoder had it, and the encode itself.
    pub capture: Duration,
    pub encode: Duration,
    /// Nothing changed on the screen: the last picture again.
    pub repeat: bool,
}

/// What a maker makes.
#[derive(Debug, Clone)]
pub struct MakerInfo {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// For H.264, the WebCodecs codec string; empty for JPEG.
    pub codec_string: String,
    /// The screen's own size.
    pub screen: (u32, u32),
    /// The pictures are encoded by the graphics card.
    pub hardware: bool,
    /// The encoder in plain words, for the log and the viewer's readout.
    pub encoder: String,
    /// How the screen is captured, for the log.
    pub capture: &'static str,
}

/// What [`PictureMaker::next`] gives.
pub enum Next {
    Picture(Made),
    /// The encoder kept this one back; ask again at the next turn.
    Nothing,
    /// This maker can't go on as it is (the screen's size changed, the card's
    /// encoder was lost): end this watch; the viewer starts a new one at once.
    Restart(String),
}

/// Capture, scaling and encoding behind one call.
pub trait PictureMaker: Send {
    fn info(&self) -> &MakerInfo;
    /// The next picture: waits up to `wait` for the screen to change (makers that
    /// can), then gives the last picture again. An error is a passing failure (a
    /// secure desktop, a mode change): try again shortly.
    fn next(&mut self, wait: Duration, force_key: bool) -> anyhow::Result<Next>;
    /// Sets the quality step (0 best .. [`encode::STEPS`] - 1 smallest).
    fn set_step(&mut self, step: usize);
}

/// The size and rate for a watch: the watcher's wish, capped by this computer's
/// quality choice (and by picture mode's limits when there is no hardware encoder).
pub fn plan(
    codec: Codec,
    req: &WatchRequest,
    quality: Quality,
    hardware: bool,
    screen: (u32, u32),
) -> (u32, u32, u32) {
    // JPEG is made on the processor: picture mode's caps.
    let caps = quality.caps(hardware && codec == Codec::H264);
    let (w, h) = capture::fit(
        screen.0,
        screen.1,
        req.max_width.min(caps.max_width),
        req.max_height.min(caps.max_height),
    );
    (w, h, req.max_fps.min(caps.max_fps).max(1))
}

/// Opens the best maker this computer has for `codec`.
pub fn open(
    source: &Source,
    codec: Codec,
    req: &WatchRequest,
    quality: Quality,
) -> anyhow::Result<Box<dyn PictureMaker>> {
    // A camera goes the in-memory way (it is opened once, by the capture thread).
    #[cfg(windows)]
    if codec == Codec::H264 && !source.is_camera() {
        match gpu::open(source, req, quality) {
            Ok(Some(m)) => return Ok(Box::new(m)),
            Ok(None) => {}
            Err(e) => tracing::warn!(
                "screen: the all-on-the-card path didn't open, using the in-memory one: {e:#}"
            ),
        }
    }
    open_in_memory(source, codec, req, quality)
}

/// The in-memory maker, whatever else this computer has: the screen read into
/// memory, then the card's encoder through Media Foundation, else the processor.
pub fn open_in_memory(
    source: &Source,
    codec: Codec,
    req: &WatchRequest,
    quality: Quality,
) -> anyhow::Result<Box<dyn PictureMaker>> {
    Ok(Box::new(CpuMaker::open(source, codec, req, quality)?))
}

// ---- in memory ----

/// One picture from the capture thread.
struct Shot {
    frame: Frame,
    captured_unix_us: u64,
    /// When the capture began, and how long capture and scaling took.
    at: Instant,
    took: Duration,
}

/// The screen read into memory and scaled on its own thread, so the next picture is
/// captured while the last one is still being encoded.
struct CpuMaker {
    info: MakerInfo,
    enc: Box<dyn encode::VideoEncoder>,
    want: SyncSender<Instant>,
    got: Receiver<anyhow::Result<Shot>>,
    /// A capture was asked for and not collected yet.
    pending: bool,
    /// How long a capture takes (smoothed).
    cost: Duration,
    interval: Duration,
    first: bool,
    /// Capture times of the pictures the encoder holds (some hand a picture back
    /// one call later).
    times: VecDeque<u64>,
    /// The card's encoder failed this many times in a row.
    card_errors: u32,
    /// Where a lost card is written down (this program's, or a test's own).
    lost: &'static encode::Lost,
}

/// After this many failed pictures in a row the card's encoder counts as lost: the
/// watch starts again at once, in picture mode.
const CARD_ERRORS: u32 = 3;

impl CpuMaker {
    fn open(
        source: &Source,
        codec: Codec,
        req: &WatchRequest,
        quality: Quality,
    ) -> anyhow::Result<CpuMaker> {
        CpuMaker::open_in(source, codec, req, quality, &encode::LOST)
    }

    /// [`CpuMaker::open`], with the card's failures written down in `lost`.
    fn open_in(
        source: &Source,
        codec: Codec,
        req: &WatchRequest,
        quality: Quality,
        lost: &'static encode::Lost,
    ) -> anyhow::Result<CpuMaker> {
        // The capturer lives on its own thread from the start.
        let (want, want_rx) = sync_channel::<Instant>(1);
        let (got_tx, got) = sync_channel::<anyhow::Result<Shot>>(1);
        let (size_tx, size_rx) = sync_channel::<anyhow::Result<(u32, u32, &'static str)>>(1);
        let (out_tx, out_rx) = sync_channel::<(u32, u32)>(1);
        let source = source.clone();
        std::thread::Builder::new()
            .name("evani-screen-capture".into())
            .spawn(move || capture_thread(source, size_tx, out_rx, want_rx, got_tx))?;
        let (sw, sh, method) = size_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("the capture thread stopped"))??;
        // H.264 only on the graphics card; else picture mode (JPEG), when the watcher
        // shows it. There is no software H.264 encoder.
        let mut codec = codec;
        let mut card = None;
        if codec == Codec::H264 {
            let name = encode::hardware_h264_in(lost);
            let (w, h, fps) = plan(codec, req, quality, true, (sw, sh));
            card = name.as_ref().and_then(|name| {
                encode::new_hardware_h264(w, h, fps, quality.bitrate(w, h, fps))
                    .map(|e| (name.clone(), e, (w, h, fps)))
            });
            if card.is_none() {
                if name.is_some() {
                    // The card said it had one, and it didn't open.
                    lost.lose("it didn't open");
                }
                anyhow::ensure!(
                    req.codecs.contains(&Codec::Jpeg),
                    "this computer's graphics card can't make video, and this viewer can't show pictures"
                );
                tracing::info!(
                    "screen: {}",
                    if lost.is_lost() {
                        encode::PICTURE_MODE_LOST
                    } else {
                        encode::PICTURE_MODE_NO_CHIP
                    }
                );
                codec = Codec::Jpeg;
            }
        }
        let (hardware, encoder, enc, (w, h, fps)) = match card {
            Some((name, e, size)) => (true, format!("{name}, through Windows"), e, size),
            None => {
                let (w, h, fps) = plan(Codec::Jpeg, req, quality, false, (sw, sh));
                let e = encode::new_encoder(Codec::Jpeg, w, h, fps)?;
                (false, "JPEG on the processor".to_string(), e, (w, h, fps))
            }
        };
        out_tx
            .send((w, h))
            .map_err(|_| anyhow::anyhow!("the capture thread stopped"))?;
        Ok(CpuMaker {
            info: MakerInfo {
                codec,
                width: w,
                height: h,
                fps,
                codec_string: enc.codec_string(),
                screen: (sw, sh),
                hardware,
                encoder,
                capture: method,
            },
            enc,
            want,
            got,
            pending: false,
            cost: Duration::from_millis(4),
            interval: Duration::from_secs_f64(1.0 / fps as f64),
            first: true,
            times: VecDeque::new(),
            card_errors: 0,
            lost,
        })
    }

    fn shot(&mut self) -> anyhow::Result<Shot> {
        let gone = || anyhow::anyhow!("the capture thread stopped");
        if !self.pending {
            self.want.send(Instant::now()).map_err(|_| gone())?;
        }
        self.pending = false;
        let mut shot = self.got.recv().map_err(|_| gone())??;
        // Captured ahead and then kept waiting (the network was behind): take a new one.
        if shot.at.elapsed() > self.interval * 3 / 2 {
            self.want.send(Instant::now()).map_err(|_| gone())?;
            shot = self.got.recv().map_err(|_| gone())??;
        }
        Ok(shot)
    }
}

fn capture_thread(
    source: Source,
    size: SyncSender<anyhow::Result<(u32, u32, &'static str)>>,
    out: Receiver<(u32, u32)>,
    want: Receiver<Instant>,
    got: SyncSender<anyhow::Result<Shot>>,
) {
    // It holds the desktop-duplication frame between pictures: never let a busy PC
    // starve it (highest priority, never in efficiency mode; link-qos).
    link_qos::keep_thread_quick(link_qos::Role::Capture);
    let mut cap = match capture::open(&source) {
        Ok(c) => c,
        Err(e) => {
            let _ = size.send(Err(e));
            return;
        }
    };
    let first = cap.capture().map(|f| (f.width, f.height));
    let method = cap.method();
    match first {
        Ok((w, h)) => {
            if size.send(Ok((w, h, method))).is_err() {
                return;
            }
        }
        Err(e) => {
            let _ = size.send(Err(e));
            return;
        }
    }
    let Ok((w, h)) = out.recv() else { return };
    while let Ok(not_before) = want.recv() {
        let now = Instant::now();
        if not_before > now {
            std::thread::sleep(not_before - now);
        }
        let at = Instant::now();
        let captured_unix_us = capture::unix_us();
        let shot = cap.capture().map(|f| {
            let frame = if f.width == w && f.height == h {
                f.clone()
            } else {
                let mut scaled = Frame::new(w, h);
                capture::scale_into(f, &mut scaled);
                scaled
            };
            Shot {
                frame,
                captured_unix_us,
                at,
                took: at.elapsed(),
            }
        });
        if got.send(shot).is_err() {
            return;
        }
    }
}

impl PictureMaker for CpuMaker {
    fn info(&self) -> &MakerInfo {
        &self.info
    }

    fn next(&mut self, _wait: Duration, force_key: bool) -> anyhow::Result<Next> {
        let shot = self.shot()?;
        self.cost = (self.cost * 3 + shot.took) / 4;
        // Capture the next picture while this one is encoded, timed to be ready
        // just as the next turn comes.
        let ahead = self
            .interval
            .saturating_sub(self.cost + Duration::from_millis(1));
        if self.want.try_send(Instant::now() + ahead).is_ok() {
            self.pending = true;
        }
        if force_key || self.first {
            self.enc.force_key();
        }
        self.times.push_back(shot.captured_unix_us);
        while self.times.len() > 3 {
            self.times.pop_front();
        }
        let start = Instant::now();
        let capture = start - shot.at;
        let e = match self.enc.encode(&shot.frame) {
            Ok(e) => {
                self.card_errors = 0;
                e
            }
            Err(e) if self.info.hardware => {
                // The card's encoder stopped part way (a driver reset, the card was
                // taken away): after a few tries, picture mode for a while.
                self.card_errors += 1;
                if self.card_errors >= CARD_ERRORS {
                    self.lost.lose(&format!("{e:#}"));
                    return Ok(Next::Restart(
                        "its graphics card stopped making video, so it carries on in picture mode"
                            .into(),
                    ));
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        let Some(e) = e else {
            return Ok(Next::Nothing);
        };
        self.first = false;
        let captured_unix_us = self.times.pop_front().unwrap_or(shot.captured_unix_us);
        Ok(Next::Picture(Made {
            data: e.data,
            key: e.key,
            captured_unix_us,
            capture,
            encode: start.elapsed(),
            repeat: false,
        }))
    }

    fn set_step(&mut self, step: usize) {
        self.enc.set_step(step);
    }
}

// ---- on the graphics card ----

#[cfg(windows)]
mod gpu {
    use std::{
        sync::atomic::{AtomicI32, AtomicU64, Ordering},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use super::{Made, MakerInfo, Next, PictureMaker, STEP_SHARE, plan};
    use crate::{
        capture::{Source, gpu::GpuPipeline},
        encode::{
            self,
            route::{ROUTES, Route},
        },
        proto::{Codec, WatchRequest},
        quality::Quality,
    };

    /// Until when (Unix seconds) the card path is left alone after it failed for good.
    static BROKEN_UNTIL: AtomicU64 = AtomicU64::new(0);

    fn unix_s() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    pub(super) struct GpuMaker {
        p: GpuPipeline,
        info: MakerInfo,
        source: Source,
        bitrate: u32,
        step: usize,
        errors: u32,
        reopens: u32,
        last_reopen: Instant,
        _boost: Option<Boost>,
    }

    /// The card path for H.264, when this computer has it: `Ok(None)` when not.
    pub(super) fn open(
        source: &Source,
        req: &WatchRequest,
        quality: Quality,
    ) -> anyhow::Result<Option<GpuMaker>> {
        if std::env::var_os(encode::NO_HARDWARE_ENV).is_some()
            || encode::LOST.is_lost()
            || std::env::var_os(encode::NO_DIRECT_ENV).is_some()
            || encode::nvenc_opens().is_err()
            || BROKEN_UNTIL.load(Ordering::Relaxed) > unix_s()
            // This program is on the way through Windows already (see `encode::route`).
            || ROUTES.fixed() == Some(Route::Windows)
        {
            return Ok(None);
        }
        let mut bitrate = 0;
        let p = GpuPipeline::open(source, |sw, sh| {
            let (w, h, fps) = plan(Codec::H264, req, quality, true, (sw, sh));
            bitrate = quality.bitrate(w, h, fps);
            (w, h, fps, bitrate)
        })?;
        let info = MakerInfo {
            codec: Codec::H264,
            width: p.out.0,
            height: p.out.1,
            fps: p.fps,
            codec_string: p.codec_string(),
            screen: p.screen(),
            hardware: true,
            encoder: format!("{}, direct", p.card_name()),
            capture: p.method(),
        };
        Ok(Some(GpuMaker {
            p,
            info,
            source: source.clone(),
            bitrate,
            step: 0,
            errors: 0,
            reopens: 0,
            last_reopen: Instant::now(),
            // A game must not starve its own picture; test sources never ask for this.
            _boost: (*source == Source::Screen).then(Boost::new),
        }))
    }

    impl GpuMaker {
        /// Opens the pipeline again at the same size and rate (the card's encoder or
        /// the screen copy was lost). `Err`: the reason this watch must restart.
        fn reopen(&mut self) -> Result<bool, String> {
            let (w, h, fps) = (self.info.width, self.info.height, self.info.fps);
            let bitrate = (self.bitrate as f64 * STEP_SHARE[self.step]) as u32;
            let mut screen = (0, 0);
            let r = GpuPipeline::open(&self.source, |sw, sh| {
                screen = (sw, sh);
                (w, h, fps, bitrate)
            });
            if screen != (0, 0) && screen != self.info.screen {
                return Err("its screen changed size".into());
            }
            match r {
                Ok(p) => {
                    self.p = p;
                    Ok(true)
                }
                Err(e) => {
                    tracing::warn!("screen: the card path didn't reopen: {e:#}");
                    Ok(false)
                }
            }
        }
    }

    impl PictureMaker for GpuMaker {
        fn info(&self) -> &MakerInfo {
            &self.info
        }

        fn next(&mut self, wait: Duration, force_key: bool) -> anyhow::Result<Next> {
            match self.p.next(wait, force_key) {
                Ok(g) => {
                    self.errors = 0;
                    self.reopens = 0;
                    Ok(Next::Picture(Made {
                        data: g.picture.data,
                        key: g.picture.key,
                        captured_unix_us: g.captured_unix_us,
                        capture: g.capture,
                        encode: g.encode,
                        repeat: g.repeat,
                    }))
                }
                Err(e) => {
                    self.errors += 1;
                    if format!("{e:#}").contains("size changed") {
                        return Ok(Next::Restart("its screen changed size".into()));
                    }
                    if self.errors >= 3 && self.last_reopen.elapsed() > Duration::from_millis(500) {
                        self.last_reopen = Instant::now();
                        self.reopens += 1;
                        match self.reopen() {
                            Err(why) => return Ok(Next::Restart(why)),
                            Ok(true) => self.errors = 0,
                            Ok(false) if self.reopens >= 3 => {
                                // The card path is lost for now: the next watch uses
                                // the in-memory one.
                                BROKEN_UNTIL.store(unix_s() + 60, Ordering::Relaxed);
                                return Ok(Next::Restart(
                                    "its graphics card stopped encoding".into(),
                                ));
                            }
                            Ok(false) => {}
                        }
                    }
                    Err(e)
                }
            }
        }

        fn set_step(&mut self, step: usize) {
            let step = step.min(encode::STEPS - 1);
            if step != self.step {
                self.step = step;
                self.p
                    .set_bitrate((self.bitrate as f64 * STEP_SHARE[step]) as u32);
            }
        }
    }

    /// While a real screen is shared from the card, this process's work on the card
    /// goes ahead of a game's (only its own scheduling class; back to normal after).
    struct Boost;

    static BOOSTS: AtomicI32 = AtomicI32::new(0);
    const CLASS_NORMAL: i32 = 2;
    const CLASS_HIGH: i32 = 4;

    #[link(name = "gdi32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn D3DKMTSetProcessSchedulingPriorityClass(process: isize, class: i32) -> i32;
    }

    fn set_class(class: i32) {
        // SAFETY: a documented gdi32 call on this process's own pseudo-handle (-1).
        let st = unsafe { D3DKMTSetProcessSchedulingPriorityClass(-1, class) };
        if st != 0 {
            tracing::debug!("screen: the card's scheduling class stayed as it was ({st:#x})");
        }
    }

    impl Boost {
        fn new() -> Boost {
            if BOOSTS.fetch_add(1, Ordering::SeqCst) == 0 {
                set_class(CLASS_HIGH);
            }
            Boost
        }
    }

    impl Drop for Boost {
        fn drop(&mut self) {
            if BOOSTS.fetch_sub(1, Ordering::SeqCst) == 1 {
                set_class(CLASS_NORMAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(codec: Codec) -> WatchRequest {
        WatchRequest {
            codecs: vec![codec],
            max_fps: 30,
            max_width: 1920,
            max_height: 1080,
        }
    }

    #[test]
    fn the_in_memory_maker_gives_changing_jpeg_pictures() {
        let source = Source::TestPattern {
            width: 320,
            height: 180,
        };
        let mut m = CpuMaker::open(&source, Codec::Jpeg, &req(Codec::Jpeg), Quality::Best).unwrap();
        let i = m.info().clone();
        assert_eq!((i.width, i.height, i.screen), (320, 180, (320, 180)));
        assert!(!i.hardware);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..5 {
            match m.next(Duration::ZERO, false).unwrap() {
                Next::Picture(p) => {
                    assert!(p.key);
                    assert_eq!(&p.data[..2], &[0xFF, 0xD8]);
                    assert!(p.captured_unix_us > 1_600_000_000_000_000);
                    seen.insert(p.data.len() * 31 + p.data[p.data.len() / 2] as usize);
                }
                _ => panic!("a picture every time"),
            }
        }
        assert!(seen.len() > 1, "the pictures change");
    }

    fn both() -> WatchRequest {
        WatchRequest {
            codecs: vec![Codec::H264, Codec::Jpeg],
            ..req(Codec::H264)
        }
    }

    /// A card encoder that makes `left` pictures and then fails every time.
    struct StopsPartWay {
        left: u32,
    }

    impl encode::VideoEncoder for StopsPartWay {
        fn codec(&self) -> Codec {
            Codec::H264
        }
        fn codec_string(&self) -> String {
            "avc1.64002A".into()
        }
        fn encode(&mut self, _: &Frame) -> anyhow::Result<Option<encode::Encoded>> {
            anyhow::ensure!(self.left > 0, "the graphics card was removed (a test)");
            self.left -= 1;
            Ok(Some(encode::Encoded {
                data: vec![0, 0, 0, 1, 0x65, 0x88],
                key: true,
            }))
        }
        fn force_key(&mut self) {}
        fn set_step(&mut self, _: usize) {}
    }

    #[test]
    fn a_card_that_fails_part_way_restarts_the_watch_and_the_next_is_picture_mode() {
        let source = Source::TestPattern {
            width: 320,
            height: 180,
        };
        // Its own book, so this program's real one is left alone.
        let lost: &'static encode::Lost = Box::leak(Box::new(encode::Lost::new()));
        // A watch on the card's encoder (a stand-in that stops after two pictures).
        let mut m = CpuMaker::open_in(&source, Codec::Jpeg, &both(), Quality::Best, lost).unwrap();
        m.enc = Box::new(StopsPartWay { left: 2 });
        m.info.codec = Codec::H264;
        m.info.hardware = true;
        for _ in 0..2 {
            assert!(matches!(
                m.next(Duration::ZERO, false).unwrap(),
                Next::Picture(_)
            ));
        }
        // A passing failure first (the picture loop tries again shortly) ...
        for _ in 1..CARD_ERRORS {
            assert!(m.next(Duration::ZERO, false).is_err());
            assert!(!lost.is_lost());
        }
        // ... then the watch starts again, with the card written down as lost.
        match m.next(Duration::ZERO, false).unwrap() {
            Next::Restart(why) => assert!(why.contains("picture mode"), "{why}"),
            _ => panic!("the watch starts again"),
        }
        assert!(lost.is_lost());
        // The next watch asks for H.264 again and gets pictures, without trying any
        // other video encoder.
        let mut next =
            CpuMaker::open_in(&source, Codec::H264, &both(), Quality::Best, lost).unwrap();
        let i = next.info().clone();
        assert_eq!(i.codec, Codec::Jpeg);
        assert!(!i.hardware);
        assert_eq!(i.encoder, "JPEG on the processor");
        assert_eq!(i.codec_string, "");
        match next.next(Duration::ZERO, false).unwrap() {
            Next::Picture(p) => assert_eq!(&p.data[..2], &[0xFF, 0xD8], "a JPEG picture"),
            _ => panic!("a picture"),
        }
        // A viewer that only shows H.264 is told plainly instead.
        let only_h264 =
            CpuMaker::open_in(&source, Codec::H264, &req(Codec::H264), Quality::Best, lost);
        let err = only_h264
            .err()
            .expect("no H.264 without the card")
            .to_string();
        assert!(err.contains("can't make video"), "{err}");
    }

    #[test]
    fn open_gives_h264_that_starts_with_a_key_picture() {
        let _one_at_a_time = encode::card_test_lock();
        if encode::hardware_h264().is_none() {
            eprintln!("skipped: no graphics card H.264 encoder here");
            return;
        }
        let source = Source::TestPattern {
            width: 640,
            height: 360,
        };
        let mut m = open(&source, Codec::H264, &req(Codec::H264), Quality::Best).unwrap();
        // On the card, and it says which one.
        assert!(m.info().hardware);
        assert_eq!(m.info().codec, Codec::H264);
        assert!(
            !m.info().encoder.contains("processor"),
            "{}",
            m.info().encoder
        );
        eprintln!(
            "maker: {} ({}), {}x{} at {}",
            m.info().encoder,
            m.info().capture,
            m.info().width,
            m.info().height,
            m.info().fps
        );
        let mut first = None;
        for _ in 0..10 {
            if let Next::Picture(p) = m.next(Duration::ZERO, false).unwrap() {
                first = Some(p);
                break;
            }
        }
        let first = first.expect("a first picture");
        assert!(first.key, "the first picture is a key picture");
        assert_eq!(&first.data[..3], &[0, 0, 0], "Annex-B");
        m.set_step(2);
        let mut later = 0;
        for _ in 0..10 {
            if let Next::Picture(p) = m.next(Duration::ZERO, false).unwrap() {
                assert!(!p.key);
                later += 1;
            }
        }
        assert!(later > 0);
        let mut key = false;
        for i in 0..10 {
            if let Next::Picture(p) = m.next(Duration::ZERO, i == 0).unwrap() {
                key |= p.key;
            }
        }
        assert!(key, "a key picture when asked");
    }
}
