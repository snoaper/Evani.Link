//! Route received mono PCM to one explicit local output, including a virtual
//! audio cable. Never change the system default or fall back to speakers.
use crate::{FRAME_SAMPLES, PCM_FRAME_BYTES, SAMPLE_RATE};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const CAPACITY: usize = FRAME_SAMPLES * 6;
const START: usize = FRAME_SAMPLES * 2;

#[derive(Default)]
struct Buffer {
    samples: VecDeque<i16>,
    phase: u32,
    playing: bool,
}

impl Buffer {
    fn push(&mut self, pcm: &[u8], gap: bool) {
        if gap {
            self.samples.clear();
            self.playing = false;
            self.phase = 0;
        }
        let excess = (self.samples.len() + pcm.len() / 2).saturating_sub(CAPACITY);
        self.samples.drain(..excess);
        self.samples.extend(
            pcm.as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(i16::from_le_bytes),
        );
        self.playing |= self.samples.len() >= START;
    }

    /// Interpolate between adjacent source samples at the output clock.
    /// No allocations, locks or waits occur here.
    fn next(&mut self, hz: u32) -> f32 {
        if !self.playing || self.samples.len() < 2 {
            self.playing = false;
            return 0.0;
        }
        let a = self.samples[0] as f32;
        let b = self.samples[1] as f32;
        let value = (a + (b - a) * self.phase as f32 / hz as f32) / 32768.0;
        self.phase += SAMPLE_RATE;
        while self.phase >= hz {
            self.phase -= hz;
            self.samples.pop_front();
        }
        value
    }
}

pub struct Output {
    pub id: String,
    pub name: String,
}

pub struct Player {
    buffer: Arc<Mutex<Buffer>>,
    errors: mpsc::Receiver<String>,
    #[cfg(any(windows, target_os = "macos"))]
    _stream: Option<cpal::Stream>,
    #[cfg(feature = "isolated-desktop-test")]
    _keep: Option<mpsc::Sender<String>>,
}

impl Player {
    #[cfg(feature = "isolated-desktop-test")]
    pub fn silent() -> Self {
        let (tx, errors) = mpsc::channel(1);
        Self {
            buffer: Arc::new(Mutex::new(Buffer::default())),
            errors,
            _keep: Some(tx),
            #[cfg(any(windows, target_os = "macos"))]
            _stream: None,
        }
    }

    pub fn push(&self, pcm: &[u8], gap: bool) -> Result<(), String> {
        if pcm.len() != PCM_FRAME_BYTES {
            return Err("Invalid audio frame size.".into());
        }
        self.buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pcm, gap);
        Ok(())
    }

    pub async fn failed(&mut self) -> String {
        self.errors
            .recv()
            .await
            .unwrap_or_else(|| "Audio output disconnected.".into())
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn outputs() -> Result<Vec<Output>, String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let devices = cpal::default_host()
        .output_devices()
        .map_err(|e| e.to_string())?;
    Ok(devices
        .filter_map(|device| {
            Some(Output {
                id: device.id().ok()?.to_string(),
                name: device.description().ok()?.name().to_string(),
            })
        })
        .collect())
}

#[cfg(any(windows, target_os = "macos"))]
pub fn open(id: &str) -> Result<Player, String> {
    use cpal::SampleFormat as F;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host()
        .output_devices()
        .map_err(|e| e.to_string())?
        .find(|d| d.id().is_ok_and(|d| d.to_string() == id))
        .ok_or("That output is unavailable. Choose a connected audio device.")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    if !(8000..=384000).contains(&config.sample_rate()) || config.channels() == 0 {
        return Err(
            "Choose an output with a supported sample rate and at least one channel.".into(),
        );
    }
    let buffer = Arc::new(Mutex::new(Buffer {
        samples: VecDeque::with_capacity(CAPACITY),
        ..Default::default()
    }));
    let (tx, errors) = mpsc::channel(1);
    macro_rules! stream {
        ($sample:ty) => {
            build::<$sample>(&device, config.config(), buffer.clone(), tx)
        };
    }
    let stream = match config.sample_format() {
        F::F32 => stream!(f32),
        F::F64 => stream!(f64),
        F::I16 => stream!(i16),
        F::I32 => stream!(i32),
        F::U16 => stream!(u16),
        _ => return Err("Choose a 16-bit, 32-bit or floating-point audio output.".into()),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Player {
        buffer,
        errors,
        _stream: Some(stream),
        #[cfg(feature = "isolated-desktop-test")]
        _keep: None,
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn build<T>(
    device: &cpal::Device,
    cfg: cpal::StreamConfig,
    buffer: Arc<Mutex<Buffer>>,
    errors: mpsc::Sender<String>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    use cpal::traits::DeviceTrait;
    let hz = cfg.sample_rate;
    let channels = cfg.channels as usize;
    device.build_output_stream::<T, _, _>(
        cfg,
        move |out, _| {
            let Ok(mut q) = buffer.try_lock() else {
                out.fill(T::EQUILIBRIUM);
                return;
            };
            for frame in out.chunks_exact_mut(channels) {
                let value = T::from_sample(q.next(hz));
                // Put mono on the first stereo pair. Other channels stay silent.
                frame.fill(T::EQUILIBRIUM);
                frame[..channels.min(2)].fill(value);
            }
        },
        move |e| {
            let _ = errors.try_send(format!("The selected audio output stopped. {e}"));
        },
        None,
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn outputs() -> Result<Vec<Output>, String> {
    Ok(Vec::new())
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn open(_: &str) -> Result<Player, String> {
    Err("Choose a Mac or Windows computer to listen.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_buffer_resamples_and_stops_on_a_gap() {
        let block = [0u8, 64].repeat(FRAME_SAMPLES);
        for hz in [44100, 48000, 96000] {
            let mut q = Buffer::default();
            q.push(&block, false);
            assert_eq!(q.next(hz), 0.0);
            q.push(&block, false);
            for _ in 0..hz / 50 {
                assert_eq!(q.next(hz), 0.5);
            }
            assert_eq!(q.samples.len(), FRAME_SAMPLES);
            for _ in 0..12 {
                q.push(&block, false);
            }
            assert_eq!(q.samples.len(), CAPACITY);
            q.push(&[0; PCM_FRAME_BYTES], true);
            assert_eq!(q.samples.len(), FRAME_SAMPLES);
            assert_eq!(q.next(hz), 0.0);
        }
    }
}
