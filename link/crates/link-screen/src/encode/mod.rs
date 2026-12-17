//! Picture encoders.
//!
//! | Codec | Where | How |
//! |---|---|---|
//! | H.264 | Windows, with a graphics card that has an H.264 encoder | the card's own encoder: NVIDIA's called directly ([`nvenc`]), or any card's (NVIDIA NVENC, AMD, Intel Quick Sync) through Media Foundation ([`mf`]; part of Windows and the driver, no SDK, hardware encoders only), High profile, low latency, Annex-B |
//! | JPEG | everywhere | `jpeg-encoder` (pure Rust, MIT OR Apache-2.0), one picture at a time: **picture mode** |
//!
//! There is no software H.264 encoder (taken out on the owner's word, 19 Nov 2026). A computer
//! whose card has no H.264 encoder, or whose encoder doesn't open or stops part way,
//! sends pictures (JPEG) instead: picture mode. Every viewer since 0.1 shows JPEG, so
//! older computers watch a computer in picture mode as before.
//!
//! Each encoder has quality steps ([`STEPS`]): step 0 is the best; the sender
//! moves down a step when the link or the viewer can't keep up and back up when
//! they can (see `share.rs`).

mod jpeg;
#[cfg(windows)]
pub mod mf;
#[cfg(windows)]
pub mod nvenc;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::capture::Frame;
use crate::proto::Codec;

/// How many quality steps every encoder has.
pub const STEPS: usize = 5;

/// One encoded picture.
#[derive(Debug, Clone)]
pub struct Encoded {
    pub data: Vec<u8>,
    /// A key picture (always true for JPEG).
    pub key: bool,
}

/// Turns BGRA pictures of one fixed size into encoded pictures.
pub trait VideoEncoder: Send {
    fn codec(&self) -> Codec;
    /// The WebCodecs codec string (H.264), or "" (JPEG).
    fn codec_string(&self) -> String;
    /// Encodes one picture of the size the encoder was made for. `None`: the
    /// encoder chose to skip this picture (nothing changed, or the rate is held).
    fn encode(&mut self, frame: &Frame) -> anyhow::Result<Option<Encoded>>;
    /// The next picture will be a key picture.
    fn force_key(&mut self);
    /// Sets the quality step (0 best .. [`STEPS`] - 1 smallest).
    fn set_step(&mut self, step: usize);
}

/// The codecs this computer can send now, best first: H.264 only while its graphics
/// card's encoder is there and hasn't failed lately; JPEG (picture mode) always.
pub fn available() -> Vec<Codec> {
    if hardware_h264().is_some() {
        vec![Codec::H264, Codec::Jpeg]
    } else {
        vec![Codec::Jpeg]
    }
}

/// Test hook: set to act as a computer whose graphics card has no H.264 encoder
/// (picture mode). It can only take the card away, never add anything.
pub const NO_HARDWARE_ENV: &str = "EVANI_LINK_TEST_NO_HW_ENCODER";

/// How long the card's encoder is left alone after it failed to open or stopped
/// part way: new watches in that time are in picture mode.
pub const LOST_FOR: Duration = Duration::from_secs(60);

/// Whether the graphics card's encoder failed lately (see [`LOST_FOR`]).
#[derive(Debug)]
pub(crate) struct Lost(AtomicU64);

/// This program's.
pub(crate) static LOST: Lost = Lost::new();

impl Lost {
    pub(crate) const fn new() -> Lost {
        Lost(AtomicU64::new(0))
    }

    /// Milliseconds on the monotonic clock since this program first asked (a
    /// clock change or a sleep of the wall clock can't shorten or stretch the window).
    fn now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    /// The card's encoder failed: picture mode for the next [`LOST_FOR`].
    pub(crate) fn lose(&self, why: &str) {
        tracing::warn!(
            "screen: the graphics card's encoder failed ({why}); picture mode for the next {} s",
            LOST_FOR.as_secs()
        );
        self.lose_for(LOST_FOR);
    }

    fn lose_for(&self, window: Duration) {
        // One past the start so 0 always means "never failed".
        self.0.store(
            Self::now_ms() + window.as_millis() as u64 + 1,
            Ordering::Relaxed,
        );
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.0.load(Ordering::Relaxed) > Self::now_ms()
    }
}

/// [`picture_mode`] on a computer without a graphics card H.264 encoder.
pub const PICTURE_MODE_NO_CHIP: &str =
    "Using picture mode: this computer has no video chip support";
/// [`picture_mode`] for a minute after the card's encoder failed.
pub const PICTURE_MODE_LOST: &str =
    "Using picture mode: this computer's video chip stopped for a moment";

/// Why this computer sends pictures instead of video, as one short plain line for
/// its card, or `None` while its graphics card's encoder can be used.
pub fn picture_mode() -> Option<&'static str> {
    if hardware_h264().is_some() {
        None
    } else if LOST.is_lost() {
        Some(PICTURE_MODE_LOST)
    } else {
        Some(PICTURE_MODE_NO_CHIP)
    }
}

/// Test hook: set to leave NVIDIA's direct encoder alone and use the card's encoder
/// through Media Foundation (to measure one against the other).
pub const NO_DIRECT_ENV: &str = "EVANI_LINK_TEST_NO_DIRECT_ENCODER";

/// The two ways to a graphics card's encoder don't mix in one program.
///
/// Seen on NVIDIA's driver 621.24 (RTX 4060 Ti), every time it was tried: while
/// NVIDIA's encoder is open through Media Foundation, a direct session in the same
/// program is refused ("invalid version"); and once a direct session and then one
/// through Media Foundation have been used, a new direct session is refused too and
/// the one through Media Foundation turns slow (seconds for a few pictures, once
/// over a minute). Two direct sessions at once are fine, and so are two through
/// Media Foundation.
///
/// So a program stays on the way its first session opened on, for as long as it
/// runs: the other way is refused here, before the driver is asked, and the caller
/// takes the next maker down (in the end picture mode).
#[cfg(windows)]
pub(crate) mod route {
    use std::sync::Mutex;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Route {
        /// NVIDIA's encoder called directly ([`super::nvenc`]).
        Direct,
        /// Any card's encoder through Media Foundation ([`super::mf`]).
        Windows,
    }

    #[derive(Debug, Default)]
    struct State {
        /// The way this program stays on, once a session opened on it.
        fixed: Option<Route>,
        /// Sessions open or opening on each way.
        direct: u32,
        windows: u32,
    }

    /// Which way to the card's encoder a program uses.
    #[derive(Debug)]
    pub(crate) struct Routes(Mutex<State>);

    /// This program's.
    pub(crate) static ROUTES: Routes = Routes::new();

    /// A session's place on its way; given back when dropped (keep it as the last
    /// field of a session, so the driver's objects go first).
    #[derive(Debug)]
    pub(crate) struct Place(&'static Routes, Route);

    impl Routes {
        pub(crate) const fn new() -> Routes {
            Routes(Mutex::new(State {
                fixed: None,
                direct: 0,
                windows: 0,
            }))
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.0.lock().unwrap_or_else(|p| p.into_inner())
        }

        /// Takes a place on `route`, before a session is opened on it. `None` when
        /// this program is on the other way, or a session is opening there now.
        pub(crate) fn enter(&'static self, route: Route) -> Option<Place> {
            let mut s = self.lock();
            let other_busy = match route {
                Route::Direct => s.windows > 0,
                Route::Windows => s.direct > 0,
            };
            if other_busy || s.fixed.is_some_and(|f| f != route) {
                return None;
            }
            match route {
                Route::Direct => s.direct += 1,
                Route::Windows => s.windows += 1,
            }
            Some(Place(self, route))
        }

        /// The way this program stays on, if a session has opened yet.
        pub(crate) fn fixed(&self) -> Option<Route> {
            self.lock().fixed
        }
    }

    impl Place {
        /// The driver took the session: this program stays on this way.
        pub(crate) fn opened(&self) {
            self.0.lock().fixed.get_or_insert(self.1);
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let mut s = self.0.lock();
            match self.1 {
                Route::Direct => s.direct = s.direct.saturating_sub(1),
                Route::Windows => s.windows = s.windows.saturating_sub(1),
            }
        }
    }
}

/// Tests in this program that open the card's encoder take this first, so they run
/// one after the other.
#[cfg(test)]
pub(crate) fn card_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// How long a "no" from the card's encoder probe is believed before it is asked again
/// (a driver update, a freed session). A "yes" is kept for the life of the program.
#[cfg(windows)]
const PROBE_NO_FOR: Duration = Duration::from_secs(600);

/// An answer kept for a while: a yes for good, a no until `no_for` has passed.
#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct Probe {
    last: std::sync::Mutex<Option<(Instant, Result<(), String>)>>,
}

#[cfg(any(windows, test))]
impl Probe {
    pub(crate) const fn new() -> Probe {
        Probe {
            last: std::sync::Mutex::new(None),
        }
    }

    /// The kept answer, or `ask`'s (which is then kept).
    pub(crate) fn get(
        &self,
        no_for: Duration,
        ask: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, answer)) = last.as_ref()
            && (answer.is_ok() || at.elapsed() < no_for)
        {
            return answer.clone();
        }
        let answer = ask();
        *last = Some((Instant::now(), answer.clone()));
        answer
    }
}

/// NVIDIA's encoder can be used directly here: its library loads and a card takes a
/// session (asked once and kept, see [`Probe`]), so a card with no encoder is picture
/// mode, not tried again at every watch.
#[cfg(windows)]
pub(crate) fn nvenc_opens() -> Result<(), String> {
    static PROBE: Probe = Probe::new();
    nvenc::available()?;
    // Not while a session is opening on the other way: the driver would refuse the probe
    // too (see `route`), and that says nothing about the card. Believe the library then.
    let Some(_place) = route::ROUTES.enter(route::Route::Direct) else {
        return Ok(());
    };
    PROBE.get(PROBE_NO_FOR, crate::capture::gpu::nvidia_session_opens)
}

/// The graphics card's H.264 encoder this computer has, as "NVIDIA (name)", if any;
/// `None` too while it is left alone after a failure ([`LOST_FOR`]).
pub fn hardware_h264() -> Option<String> {
    hardware_h264_in(&LOST)
}

/// [`hardware_h264`] with failures written down in `lost`.
pub(crate) fn hardware_h264_in(lost: &Lost) -> Option<String> {
    // Test hook: act as a computer without one.
    if std::env::var_os(NO_HARDWARE_ENV).is_some() || lost.is_lost() {
        return None;
    }
    #[cfg(windows)]
    {
        mf::hardware()
            .map(|h| format!("{} ({})", mf::vendor_name(&h.vendor), h.name))
            .or_else(|| {
                nvenc_opens()
                    .is_ok()
                    .then(|| "NVIDIA (called directly)".to_string())
            })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// H.264 on the graphics card through Media Foundation at `bitrate` bits a second;
/// `None` when this computer has no hardware encoder that opens (then picture mode).
pub fn new_hardware_h264(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
) -> Option<Box<dyn VideoEncoder>> {
    #[cfg(windows)]
    {
        hardware_h264()?;
        match mf::MfEncoder::new(width, height, fps, bitrate) {
            Ok(e) => Some(Box::new(e)),
            Err(e) => {
                tracing::warn!("screen: the graphics card's encoder didn't open: {e:#}");
                None
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (width, height, fps, bitrate);
        None
    }
}

/// The first of the watcher's codecs this computer can make now.
pub fn choose(wanted: &[Codec]) -> Option<Codec> {
    let have = available();
    wanted.iter().copied().find(|c| have.contains(c))
}

/// Makes an encoder for pictures of `width` x `height` (both even) at `fps`: JPEG,
/// or H.264 on the graphics card (an error when this computer has none that opens;
/// there is no software H.264 encoder).
pub fn new_encoder(
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
) -> anyhow::Result<Box<dyn VideoEncoder>> {
    match codec {
        Codec::Jpeg => Ok(Box::new(jpeg::JpegEncoder::new(width, height))),
        Codec::H264 => new_hardware_h264(
            width,
            height,
            fps,
            crate::quality::Quality::Best.bitrate(width, height, fps),
        )
        .ok_or_else(|| {
            anyhow::anyhow!("this computer's graphics card can't make H.264 video; use pictures")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Capturer, TestPattern};

    #[test]
    fn jpeg_pictures_are_jpeg_and_differ() {
        let mut p = TestPattern::new(320, 180);
        let mut e = new_encoder(Codec::Jpeg, 320, 180, 30).unwrap();
        let a = e.encode(p.capture().unwrap()).unwrap().unwrap();
        let b = e.encode(p.capture().unwrap()).unwrap().unwrap();
        assert_eq!(&a.data[..2], &[0xFF, 0xD8], "JPEG start marker");
        assert!(a.key && b.key);
        assert_ne!(a.data, b.data);
        // The same picture at the best and the smallest step.
        let f = p.capture().unwrap().clone();
        let best = e.encode(&f).unwrap().unwrap();
        e.set_step(STEPS - 1);
        let small = e.encode(&f).unwrap().unwrap();
        assert!(
            small.data.len() < best.data.len(),
            "the smallest step is smaller ({} vs {})",
            small.data.len(),
            best.data.len()
        );
    }

    #[test]
    fn without_a_card_encoder_there_is_no_h264_at_all() {
        // The card itself is opened by `make`'s tests (one way per program, see
        // `route`); here only what a computer without one does.
        if hardware_h264().is_some() {
            assert_eq!(available(), vec![Codec::H264, Codec::Jpeg]);
            assert_eq!(picture_mode(), None);
            return;
        }
        assert_eq!(available(), vec![Codec::Jpeg]);
        assert_eq!(choose(&[Codec::H264, Codec::Jpeg]), Some(Codec::Jpeg));
        assert_eq!(choose(&[Codec::H264]), None);
        assert!(new_encoder(Codec::H264, 640, 360, 30).is_err());
        assert!(picture_mode().is_some());
    }

    #[test]
    fn the_lost_window_runs_on_the_monotonic_clock() {
        let l = Lost::new();
        l.lose_for(Duration::from_millis(60));
        assert!(l.is_lost());
        std::thread::sleep(Duration::from_millis(150));
        assert!(!l.is_lost(), "the window ended");
    }

    #[test]
    fn the_card_probe_asks_once_and_a_no_is_asked_again_later() {
        use std::cell::Cell;
        let p = Probe::new();
        let asked = Cell::new(0);
        let no = || {
            asked.set(asked.get() + 1);
            Err("no encoder".to_string())
        };
        assert!(p.get(Duration::from_secs(60), no).is_err());
        assert!(p.get(Duration::from_secs(60), no).is_err());
        assert_eq!(asked.get(), 1, "a no is kept for the window");
        // Past the window it asks again, and a yes is kept for good.
        let yes = || {
            asked.set(asked.get() + 1);
            Ok(())
        };
        assert!(p.get(Duration::ZERO, yes).is_ok());
        assert!(p.get(Duration::ZERO, no).is_ok());
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_failed_card_means_picture_mode_for_a_while() {
        // Its own book, so this program's real one is left alone.
        let l = Lost::new();
        assert!(!l.is_lost());
        l.lose("a test");
        assert!(l.is_lost());
        // The lines a card shows stay short and plain.
        for t in [PICTURE_MODE_NO_CHIP, PICTURE_MODE_LOST] {
            assert!(t.starts_with("Using picture mode: ") && t.len() < 80, "{t}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_program_stays_on_the_way_its_first_session_opened_on() {
        use route::{Route, Routes};
        // Its own book, so this program's real one is left alone.
        let r: &'static Routes = Box::leak(Box::new(Routes::new()));
        // Nothing opened yet: either way may try, one at a time.
        let trying = r.enter(Route::Direct).expect("nothing is open");
        assert!(
            r.enter(Route::Windows).is_none(),
            "not while a direct session is opening"
        );
        // It didn't open (the place is given back without `opened`): the other way may try.
        drop(trying);
        assert_eq!(r.fixed(), None);
        let windows = r.enter(Route::Windows).expect("free again");
        windows.opened();
        assert_eq!(r.fixed(), Some(Route::Windows));
        // From now on only that way, also after its session has gone.
        let second = r
            .enter(Route::Windows)
            .expect("two sessions on one way are fine");
        assert!(r.enter(Route::Direct).is_none());
        drop((windows, second));
        assert!(r.enter(Route::Direct).is_none(), "the way stays");
        assert!(r.enter(Route::Windows).is_some());
    }

    #[test]
    fn choose_takes_the_watchers_order() {
        assert_eq!(choose(&[Codec::Jpeg, Codec::H264]), Some(Codec::Jpeg));
        assert_eq!(choose(&[]), None);
        // Picture mode is always there.
        assert!(available().contains(&Codec::Jpeg));
    }
}
