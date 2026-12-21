//! Monitor the remote PC on the saved local speakers or system output. This
//! device is independent of Link Microphone and never changes the default.
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) const HZ: u32 = 48_000;
pub(super) const SAMPLES: usize = 960;
const CAPACITY: usize = SAMPLES * 5;

#[cfg(target_os = "macos")]
#[path = "mac_speakers.rs"]
mod mac;

struct Buffer {
    samples: VecDeque<[f32; 2]>,
    phase: u32,
    playing: bool,
    last: Option<u64>,
}

impl Buffer {
    fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(CAPACITY),
            phase: 0,
            playing: false,
            last: None,
        }
    }

    fn push(&mut self, frame: &link_api::mic::AudioRecord) {
        if frame.pcm.len() != SAMPLES * 4 {
            return;
        }
        if frame.gap || self.last.and_then(|n| n.checked_add(1)) != Some(frame.seq) {
            self.samples.clear();
            self.phase = 0;
            self.playing = false;
        }
        self.last = Some(frame.seq);
        let excess = (self.samples.len() + SAMPLES).saturating_sub(CAPACITY);
        self.samples.drain(..excess);
        self.samples
            .extend(frame.pcm.as_chunks::<4>().0.iter().map(|p| {
                [
                    i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.,
                    i16::from_le_bytes([p[2], p[3]]) as f32 / 32768.,
                ]
            }));
        self.playing |= self.samples.len() >= SAMPLES * 2;
    }

    fn next(&mut self, hz: u32) -> [f32; 2] {
        if !self.playing || self.samples.is_empty() {
            self.playing = false;
            return [0.; 2];
        }
        let a = self.samples[0];
        let b = self.samples.get(1).copied().unwrap_or(a);
        let t = self.phase as f32 / hz as f32;
        self.phase += HZ;
        while self.phase >= hz {
            self.phase -= hz;
            self.samples.pop_front();
        }
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    }
}

pub(super) struct Player {
    frames: Arc<Mutex<Buffer>>,
    failed: Arc<AtomicBool>,
    #[cfg(windows)]
    _stream: cpal::Stream,
    #[cfg(windows)]
    default_output: Option<(cpal::DeviceId, std::time::Instant)>,
    #[cfg(target_os = "macos")]
    queue: mac::Queue,
}

impl Player {
    #[cfg(target_os = "macos")]
    pub(super) fn open(output: Option<&str>) -> Option<Self> {
        let frames = Arc::new(Mutex::new(Buffer::new()));
        let failed = Arc::new(AtomicBool::new(false));
        let queue = mac::Queue::open(output, frames.clone(), failed.clone())?;
        Some(Self {
            frames,
            failed,
            queue,
        })
    }

    #[cfg(windows)]
    pub(super) fn open(output: Option<&str>) -> Option<Self> {
        use cpal::{
            SampleFormat as F,
            traits::{DeviceTrait, HostTrait, StreamTrait},
        };
        let host = cpal::default_host();
        // An unplugged headset must not silently route to other speakers.
        let dev = match output {
            Some(id) => host
                .output_devices()
                .ok()?
                .find(|d| d.id().is_ok_and(|v| v.to_string() == id))?,
            None => host.default_output_device()?,
        };
        let config = dev.default_output_config().ok()?;
        if config.channels() == 0 || !(8000..=384000).contains(&config.sample_rate()) {
            return None;
        }
        let frames = Arc::new(Mutex::new(Buffer::new()));
        let failed = Arc::new(AtomicBool::new(false));
        macro_rules! play {
            ($t:ty) => {
                build::<$t>(&dev, config.config(), frames.clone(), failed.clone())
            };
        }
        let stream = match config.sample_format() {
            F::F32 => play!(f32),
            F::F64 => play!(f64),
            F::I16 => play!(i16),
            F::I32 => play!(i32),
            F::U16 => play!(u16),
            _ => return None,
        }
        .ok()?;
        stream.play().ok()?;
        Some(Self {
            frames,
            failed,
            _stream: stream,
            default_output: if output.is_none() {
                Some((dev.id().ok()?, std::time::Instant::now()))
            } else {
                None
            },
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub(super) fn open(_output: Option<&str>) -> Option<Self> {
        None
    }

    pub(super) fn healthy(&mut self) -> bool {
        #[cfg(windows)]
        if let Some((id, checked)) = &mut self.default_output
            && checked.elapsed() >= std::time::Duration::from_secs(2)
        {
            use cpal::traits::{DeviceTrait, HostTrait};
            *checked = std::time::Instant::now();
            if cpal::default_host()
                .default_output_device()
                .and_then(|d| d.id().ok())
                .as_ref()
                != Some(id)
            {
                return false;
            }
        }
        #[cfg(target_os = "macos")]
        if !self.queue.healthy() {
            return false;
        }
        !self.failed.load(Ordering::Acquire)
    }

    pub(super) fn push(&self, frame: &link_api::mic::AudioRecord) -> bool {
        if frame.pcm.len() != SAMPLES * 4 {
            return false;
        }
        self.frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(frame);
        true
    }
}

#[cfg(windows)]
fn build<T>(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    frames: Arc<Mutex<Buffer>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    use cpal::traits::DeviceTrait;
    let hz = config.sample_rate;
    let channels = config.channels as usize;
    dev.build_output_stream::<T, _, _>(
        config,
        move |samples, _| {
            samples.fill(T::EQUILIBRIUM);
            let Ok(mut buffer) = frames.try_lock() else {
                return;
            };
            for dest in samples.chunks_exact_mut(channels) {
                let [l, r] = buffer.next(hz);
                if channels == 1 {
                    dest[0] = T::from_sample((l + r) * 0.5);
                } else {
                    dest[0] = T::from_sample(l);
                    dest[1] = T::from_sample(r);
                }
            }
        },
        move |error| {
            // Recoverable audio callbacks leave the playback stream alive.
            if !matches!(
                error.kind(),
                cpal::ErrorKind::Xrun
                    | cpal::ErrorKind::RealtimeDenied
                    | cpal::ErrorKind::DeviceChanged
            ) {
                failed.store(true, Ordering::Release);
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn block(seq: u64) -> link_api::mic::AudioRecord {
        link_api::mic::AudioRecord {
            seq,
            pts_us: 0,
            captured_unix_ms: 0,
            gap: false,
            pcm: [0, 64, 0, 224].repeat(SAMPLES),
        }
    }
    #[test]
    fn stereo_survives_output_rate_changes_and_a_missing_block_discards_old_sound() {
        for hz in [44100, 48000, 96000] {
            let mut b = Buffer::new();
            b.push(&block(1));
            assert_eq!(b.next(hz), [0., 0.]);
            b.push(&block(2));
            for _ in 0..hz / 50 {
                assert_eq!(b.next(hz), [0.5, -0.25]);
            }
            assert_eq!(b.samples.len(), SAMPLES);
            b.push(&block(4));
            assert_eq!(b.next(hz), [0., 0.]);
            for i in 5..=100 {
                b.push(&block(i));
            }
            assert_eq!(b.samples.len(), CAPACITY);
            assert_eq!(b.next(hz), [0.5, -0.25]);
        }
    }
}
