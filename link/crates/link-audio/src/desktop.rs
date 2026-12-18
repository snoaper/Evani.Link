//! Speaker audio while a paired computer is watching an explicitly shared
//! screen. This module never enumerates, selects, or opens a microphone.
#[cfg(any(target_os = "macos", feature = "isolated-desktop-test", test))]
use link_screen::sound::FRAMES;
use link_screen::sound::PCM_BYTES;
#[cfg(any(windows, feature = "isolated-desktop-test", test))]
use link_screen::sound::RATE;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

pub enum Event {
    Ready,
    Samples {
        pcm: Vec<u8>,
        captured_unix_ms: u64,
        gap: bool,
    },
    Failed,
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    pub events: mpsc::Receiver<Event>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Device creation and destruction must stay off the link executor.
pub fn start(pattern: bool) -> io::Result<Capture> {
    let stop = Arc::new(AtomicBool::new(false));
    let quit = stop.clone();
    let (tx, events) = mpsc::channel(6);
    thread::Builder::new()
        .name("screen-sound".into())
        .spawn(move || {
            if pattern {
                // Generated screens can never open a real device.
                #[cfg(feature = "isolated-desktop-test")]
                pattern_loop(&tx, &quit);
            } else {
                run(&tx, &quit);
            }
            if !quit.load(Ordering::Acquire) {
                let _ = tx.try_send(Event::Failed);
            }
        })?;
    Ok(Capture { stop, events })
}

fn sample(x: f32) -> [u8; 2] {
    ((x.clamp(-1., 1.) * i16::MAX as f32).round() as i16).to_le_bytes()
}

#[cfg(any(windows, target_os = "macos", feature = "isolated-desktop-test", test))]
fn post(tx: &mpsc::Sender<Event>, pcm: Vec<u8>, gap: bool) -> bool {
    debug_assert_eq!(pcm.len(), PCM_BYTES);
    let captured_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    tx.try_send(Event::Samples {
        pcm,
        captured_unix_ms,
        gap,
    })
    .is_err()
}

#[cfg(feature = "isolated-desktop-test")]
fn pattern_loop(tx: &mpsc::Sender<Event>, stop: &AtomicBool) {
    let _ = tx.try_send(Event::Ready);
    let mut gap = false;
    let mut i = 0u32;
    while !stop.load(Ordering::Acquire) && !tx.is_closed() {
        let mut pcm = Vec::with_capacity(PCM_BYTES);
        for _ in 0..FRAMES {
            let phase = std::f32::consts::TAU * i as f32 / RATE as f32;
            pcm.extend(sample((phase * 400.).sin() * 0.16));
            pcm.extend(sample((phase * 800.).sin() * 0.08));
            i = (i + 1) % RATE;
        }
        gap = post(tx, pcm, gap);
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "macos")]
fn run(tx: &mpsc::Sender<Event>, stop: &AtomicBool) {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn evani_sound_start() -> *mut c_void;
        fn evani_sound_read(sink: *mut c_void, block: *mut f32) -> i32;
        fn evani_sound_stop(sink: *mut c_void);
    }
    // SAFETY: this worker alone owns the retained ScreenCaptureKit sink.
    // The sample callback keeps only its native ring and no Rust references.
    let sink = unsafe { evani_sound_start() };
    if sink.is_null() {
        return;
    }
    let _ = tx.try_send(Event::Ready);
    let mut buf = [0f32; FRAMES * 2];
    let mut gap = false;
    while !stop.load(Ordering::Acquire) && !tx.is_closed() {
        // SAFETY: one block is exactly 960 stereo float frames. The native
        // side holds the ring lock while copying, and does not keep buf.
        match unsafe { evani_sound_read(sink, buf.as_mut_ptr()) } {
            0 => thread::sleep(Duration::from_millis(4)),
            n @ (1 | 2) => {
                let mut pcm = Vec::with_capacity(PCM_BYTES);
                for x in buf {
                    pcm.extend(sample(x));
                }
                gap = post(tx, pcm, gap || n == 2);
            }
            _ => break,
        }
    }
    // SAFETY: exactly balances evani_sound_start, after the last read.
    unsafe {
        evani_sound_stop(sink);
    }
}

// WASAPI can deliver a surround output mix at the device's sample rate.
// Convert that mix to 48 kHz stereo without folding left and right together.
#[cfg(any(windows, test))]
struct Stereo {
    tx: mpsc::Sender<Event>,
    channels: usize,
    rate: u32,
    phase: u32,
    prev: Option<[f32; 2]>,
    pcm: Vec<u8>,
    gap: bool,
}

#[cfg(any(windows, test))]
impl Stereo {
    fn new(tx: mpsc::Sender<Event>, channels: usize, rate: u32) -> Self {
        Self {
            tx,
            channels,
            rate,
            phase: 0,
            prev: None,
            pcm: Vec::with_capacity(PCM_BYTES),
            gap: false,
        }
    }
    fn push<T: Copy>(&mut self, data: &[T], float: impl Fn(T) -> f32) {
        for frame in data.chunks_exact(self.channels) {
            let mut s = [
                float(frame[0]),
                float(frame[usize::from(self.channels > 1)]),
            ];
            // Common WASAPI layouts: FL FR [FC LFE] [BL BR] [SL SR].
            if self.channels >= 6 {
                let center = float(frame[2]) * 0.707;
                for (i, c) in s.iter_mut().enumerate() {
                    *c += center + float(frame[i + 4]) * 0.5;
                    if self.channels >= 8 {
                        *c += float(frame[i + 6]) * 0.5;
                    }
                }
            } else if self.channels == 4 {
                s[0] += float(frame[2]) * 0.5;
                s[1] += float(frame[3]) * 0.5;
            }
            let prev = self.prev.replace(s).unwrap_or(s);
            while self.phase < RATE {
                let t = self.phase as f32 / RATE as f32;
                for i in 0..2 {
                    self.pcm.extend(sample(if self.rate == RATE {
                        s[i]
                    } else {
                        prev[i] + (s[i] - prev[i]) * t
                    }));
                }
                if self.pcm.len() == PCM_BYTES {
                    let block = std::mem::replace(&mut self.pcm, Vec::with_capacity(PCM_BYTES));
                    self.gap = post(&self.tx, block, self.gap);
                }
                self.phase += self.rate;
            }
            self.phase -= RATE;
        }
    }
}

#[cfg(windows)]
fn run(tx: &mpsc::Sender<Event>, stop: &AtomicBool) {
    use cpal::{
        SampleFormat as F,
        traits::{DeviceTrait, HostTrait, StreamTrait},
    };
    let host = cpal::default_host();
    let Some(speakers) = host.default_output_device() else {
        return;
    };
    let Ok(config) = speakers.default_output_config() else {
        return;
    };
    let rate = config.sample_rate();
    let channels = config.channels() as usize;
    if !(8000..=384000).contains(&rate) || !(1..=64).contains(&channels) {
        return;
    }
    let mut mix = Stereo::new(tx.clone(), channels, rate);
    let failed = Arc::new(AtomicBool::new(false));
    let flag = failed.clone();
    // cpal sets AUDCLNT_STREAMFLAGS_LOOPBACK for a render endpoint. Never
    // fall back to the default input, including when a device disappears.
    macro_rules! capture {
        ($ty:ty) => {
            speakers.build_input_stream::<$ty, _, _>(
                config.config(),
                move |data, _| mix.push(data, <f32 as cpal::FromSample<$ty>>::from_sample_),
                move |_| flag.store(true, Ordering::Release),
                None,
            )
        };
    }
    let stream = match config.sample_format() {
        F::F32 => capture!(f32),
        F::F64 => capture!(f64),
        F::I16 => capture!(i16),
        F::I32 => capture!(i32),
        F::U16 => capture!(u16),
        _ => return,
    };
    let Ok(stream) = stream else {
        return;
    };
    if stream.play().is_err() {
        return;
    }
    let _ = tx.try_send(Event::Ready);
    let id = speakers.id().ok();
    let mut ticks = 0u64;
    while !failed.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) && !tx.is_closed() {
        thread::sleep(Duration::from_millis(10));
        ticks += 1;
        if ticks.is_multiple_of(50) && host.default_output_device().and_then(|d| d.id().ok()) != id
        {
            break;
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn run(_: &mpsc::Sender<Event>, _: &AtomicBool) {}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_rates_and_channel_layouts_stay_stereo() {
        for rate in [32000, 44100, 48000, 96000, 192000] {
            let (tx, mut rx) = mpsc::channel(3);
            let mut s = Stereo::new(tx, 2, rate);
            let frames = [0.25, -0.5].repeat(rate as usize / 50);
            for chunk in frames.chunks(14) {
                s.push(chunk, |x| x);
            }
            let Event::Samples { pcm, gap, .. } = rx.try_recv().unwrap() else {
                panic!()
            };
            assert!(!gap);
            assert_eq!(pcm.len(), PCM_BYTES);
            for pair in pcm.as_chunks::<4>().0 {
                assert_eq!(&pair[..2], &sample(0.25));
                assert_eq!(&pair[2..], &sample(-0.5));
            }
            assert!(rx.try_recv().is_err());
        }
    }
    #[test]
    fn surround_dialogue_is_audible_and_device_backpressure_marks_gaps() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut s = Stereo::new(tx, 6, RATE);
        let data = [0., 0., 0.4, 0., 0., 0.].repeat(FRAMES);
        for _ in 0..2 {
            s.push(&data, |x| x);
        }
        let Event::Samples { pcm, gap, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        assert!(!gap);
        assert!(i16::from_le_bytes([pcm[0], pcm[1]]) > 8000);
        assert_eq!(&pcm[..2], &pcm[2..4]);
        s.push(&data, |x| x);
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::Samples { gap: true, .. })
        ));
    }
}
