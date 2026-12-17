//! The microphone, or a test tone: 20 ms chunks of 48 kHz mono, handed to the sharing loop.
//!
//! The real microphone is opened through cpal (Apache-2.0): WASAPI on Windows, Core Audio on
//! macOS. It is opened only while a paired computer listens, and closed (Windows' microphone
//! light off) when the [`Capture`] is dropped. Whatever the device gives (any rate, any number
//! of channels, any sample format) is mixed down to one channel and resampled to 48 kHz here.
//! Nothing is recorded or saved: each chunk is sent and forgotten.
//!
//! Windows' (and later macOS') microphone privacy settings stay in charge: when they refuse,
//! the error says so plainly ([`CaptureError::Blocked`]) and nothing works around it.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tokio::sync::mpsc;

use crate::proto::{FRAME_SAMPLES, SAMPLE_RATE};

/// What is lent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicSource {
    /// This computer's default microphone.
    Microphone,
    /// A specific physical input. Never substitute another if disconnected.
    Selected(String),
    /// A sine tone made here (tests): no microphone is ever opened.
    TestTone { hz: u32 },
}

impl MicSource {
    pub fn is_microphone(&self) -> bool {
        !matches!(self, MicSource::TestTone { .. })
    }
}

/// One 20 ms chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// [`FRAME_SAMPLES`] samples.
    pub samples: Vec<i16>,
    pub captured_unix_ms: u64,
    /// Chunks were dropped before this one (the sharing loop fell behind).
    pub gap: bool,
}

/// What the capture hands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Captured {
    Frame(Frame),
    /// The microphone stopped working (unplugged, taken away by Windows' privacy settings).
    Failed(CaptureError),
}

/// Why the microphone can't be used. The sentences are for the person on the other PC.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    /// Windows' microphone privacy settings don't let Evani.Link use it.
    #[error("{0}")]
    Blocked(String),
    /// Another app holds the microphone on its own.
    #[error("{0}")]
    Busy(String),
    /// No microphone, or it failed.
    #[error("{0}")]
    Failed(String),
}

/// The plain sentence for a privacy refusal.
#[cfg(target_os = "macos")]
pub const BLOCKED_TEXT: &str = "Allow Evani.Link in System Settings > Privacy & Security > Microphone on the Mac that is sharing.";
#[cfg(not(target_os = "macos"))]
pub const BLOCKED_TEXT: &str = "Windows' microphone privacy settings don't let Evani.Link use the microphone. On that PC, open Settings, Privacy & security, Microphone, and turn on \"Let desktop apps access your microphone\".";

/// The plain sentence when another app holds the microphone on its own.
pub const BUSY_TEXT: &str = "Another app is using the microphone on its own right now.";

/// The plain sentence with no microphone.
pub const NO_MIC_TEXT: &str = "This PC has no microphone.";

/// Chunks that may wait for the sharing loop (100 ms): older ones are dropped, so a slow
/// network never builds a delay.
pub const QUEUE: usize = 5;

/// A running capture. Dropping it closes the microphone.
pub struct Capture {
    stop: Arc<AtomicBool>,
    /// The device's own name ("Microphone (Realtek Audio)"), or the tone's.
    pub device: String,
}

impl Drop for Capture {
    fn drop(&mut self) {
        // The capture thread sees it within 20 ms and lets the device go.
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Names and stable endpoint IDs stay on this computer. Enumeration never
/// opens an input or changes the system default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub id: String,
    pub name: String,
    pub system_default: bool,
}

#[cfg(any(windows, target_os = "macos"))]
pub fn inputs() -> Result<Vec<Input>, String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|d| d.id().ok());
    let mut list: Vec<_> = host
        .input_devices()
        .map_err(|e| e.to_string())?
        .filter(physical_input)
        .filter_map(|d| {
            let uid = d.id().ok()?;
            Some(Input {
                name: d.description().ok()?.name().to_string(),
                system_default: default.as_ref() == Some(&uid),
                id: uid.to_string(),
            })
        })
        .collect();
    list.sort_by(|a, b| {
        b.system_default
            .cmp(&a.system_default)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(list)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn inputs() -> Result<Vec<Input>, String> {
    Ok(Vec::new())
}

#[cfg(any(windows, target_os = "macos"))]
fn selected_device(id: Option<&str>) -> Option<cpal::Device> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    match id {
        None => host.default_input_device(),
        Some(id) => host
            .input_devices()
            .ok()?
            .find(|d| d.id().is_ok_and(|uid| uid.to_string() == id) && physical_input(d)),
    }
}

/// Whether `source` can be lent at all: the test tone always; the microphone when this computer
/// has a default one. Only the device list is read (on a thread of its own): nothing is opened,
/// and Windows' microphone light stays off.
pub fn has_microphone(source: &MicSource) -> bool {
    match source {
        MicSource::TestTone { .. } => true,
        MicSource::Selected(id) => inputs().is_ok_and(|list| list.iter().any(|d| &d.id == id)),
        MicSource::Microphone => std::thread::Builder::new()
            .name("evani-mic-look".into())
            .spawn(default_input_present)
            .ok()
            .and_then(|t| t.join().ok())
            .unwrap_or(false),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn default_input_present() -> bool {
    use cpal::traits::HostTrait;
    cpal::default_host()
        .default_input_device()
        .as_ref()
        .is_some_and(physical_input)
}

// Do not send the received PC's audio back as if it were this computer's
// microphone. Some WASAPI drivers describe cables as ordinary microphones.
#[cfg(any(windows, target_os = "macos"))]
fn physical_input(device: &cpal::Device) -> bool {
    use cpal::traits::DeviceTrait;
    device.description().is_ok_and(|d| {
        d.device_type() != cpal::DeviceType::Virtual
            && !matches!(
                d.interface_type(),
                cpal::InterfaceType::Virtual | cpal::InterfaceType::Aggregate
            )
            && !is_cable(d.name())
    })
}

#[cfg(any(windows, target_os = "macos", test))]
fn is_cable(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "blackhole",
        "vb-audio",
        "vb-cable",
        "cable output",
        "virtual audio cable",
        "loopback audio",
        "stereo mix",
        "what u hear",
        "evani.link microphone",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn default_input_present() -> bool {
    false
}

/// Starts capturing `source` into `tx` ([`QUEUE`] long is plenty). Returns once the
/// microphone is open (or why it can't be).
pub fn start(source: &MicSource, tx: mpsc::Sender<Captured>) -> Result<Capture, CaptureError> {
    let stop = Arc::new(AtomicBool::new(false));
    match source {
        MicSource::TestTone { hz } => {
            let hz = (*hz).clamp(20, 20_000);
            let s = stop.clone();
            std::thread::Builder::new()
                .name("evani-mic-tone".into())
                .spawn(move || tone_loop(hz, tx, s))
                .map_err(|e| CaptureError::Failed(format!("The test tone didn't start ({e}).")))?;
            Ok(Capture {
                stop,
                device: format!("Test tone ({hz} Hz)"),
            })
        }
        MicSource::Microphone => open_microphone(tx, stop, None),
        MicSource::Selected(id) => open_microphone(tx, stop, Some(id.clone())),
    }
}

/// The test tone, paced in real time like a microphone.
fn tone_loop(hz: u32, tx: mpsc::Sender<Captured>, stop: Arc<AtomicBool>) {
    let began = Instant::now();
    let step = std::f64::consts::TAU * hz as f64 / SAMPLE_RATE as f64;
    let mut phase = 0.0f64;
    let mut n: u64 = 0;
    let mut gap = false;
    while !stop.load(Ordering::SeqCst) && !tx.is_closed() {
        let samples: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|_| {
                let v = (phase.sin() * 0.25 * i16::MAX as f64) as i16;
                phase = (phase + step) % std::f64::consts::TAU;
                v
            })
            .collect();
        let frame = Frame {
            samples,
            captured_unix_ms: unix_ms(),
            gap,
        };
        gap = tx.try_send(Captured::Frame(frame)).is_err();
        n += 1;
        let due = began + Duration::from_millis(20 * n);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
}

/// Mixes any device format down to 48 kHz mono, in 20 ms chunks.
pub(crate) struct Converter {
    channels: usize,
    /// Input samples per output sample (1.0 at 48 kHz).
    step: f64,
    pos: f64,
    prev: Option<f32>,
    /// The channels of the input sample being put together.
    acc: f32,
    acc_n: usize,
    frame: Vec<i16>,
    gap: bool,
    tx: mpsc::Sender<Captured>,
}

impl Converter {
    pub(crate) fn new(rate: u32, channels: usize, tx: mpsc::Sender<Captured>) -> Converter {
        Converter {
            channels: channels.max(1),
            step: rate.max(1) as f64 / SAMPLE_RATE as f64,
            pos: 0.0,
            prev: None,
            acc: 0.0,
            acc_n: 0,
            frame: Vec::with_capacity(FRAME_SAMPLES),
            gap: false,
            tx,
        }
    }

    /// Interleaved samples, -1.0 to 1.0.
    pub(crate) fn push(&mut self, samples: impl Iterator<Item = f32>) {
        for s in samples {
            self.acc += s;
            self.acc_n += 1;
            if self.acc_n == self.channels {
                let mono = self.acc / self.channels as f32;
                self.acc = 0.0;
                self.acc_n = 0;
                self.resample(mono);
            }
        }
    }

    /// Linear resampling: one output every `step` input samples.
    fn resample(&mut self, x: f32) {
        let Some(prev) = self.prev else {
            self.prev = Some(x);
            return;
        };
        while self.pos < 1.0 {
            let y = prev + (x - prev) * self.pos as f32;
            self.out(y);
            self.pos += self.step;
        }
        self.pos -= 1.0;
        self.prev = Some(x);
    }

    fn out(&mut self, y: f32) {
        let v = (y.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        self.frame.push(v);
        if self.frame.len() == FRAME_SAMPLES {
            let samples = std::mem::replace(&mut self.frame, Vec::with_capacity(FRAME_SAMPLES));
            let f = Frame {
                samples,
                captured_unix_ms: unix_ms(),
                gap: self.gap,
            };
            // Full: this chunk is dropped and the next says so.
            self.gap = self.tx.try_send(Captured::Frame(f)).is_err();
        }
    }
}

/// What a device error means, in plain words.
#[cfg(any(windows, target_os = "macos"))]
fn plain(e: &cpal::Error) -> CaptureError {
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    match e.kind() {
        cpal::ErrorKind::PermissionDenied => CaptureError::Blocked(BLOCKED_TEXT.into()),
        cpal::ErrorKind::DeviceBusy => CaptureError::Busy(BUSY_TEXT.into()),
        // WASAPI's E_ACCESSDENIED (privacy settings) arrives as a backend error.
        _ if lower.contains("access is denied")
            || lower.contains("os error 5)")
            || lower.contains("0x80070005") =>
        {
            CaptureError::Blocked(BLOCKED_TEXT.into())
        }
        cpal::ErrorKind::DeviceNotAvailable => CaptureError::Failed(NO_MIC_TEXT.into()),
        _ => CaptureError::Failed(format!("The microphone can't be used right now ({text}).")),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn open_microphone(
    tx: mpsc::Sender<Captured>,
    stop: Arc<AtomicBool>,
    selected: Option<String>,
) -> Result<Capture, CaptureError> {
    // A remote request cannot make a privacy dialog appear on the lending Mac.
    #[cfg(target_os = "macos")]
    if !link_screen::capture::media_authorized(false) {
        return Err(CaptureError::Blocked(BLOCKED_TEXT.into()));
    }
    // The device lives on a thread of its own for as long as the capture runs (cpal's
    // streams aren't moved between threads on every platform).
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<String, CaptureError>>(1);
    let s = stop.clone();
    std::thread::Builder::new()
        .name("evani-mic".into())
        .spawn(move || mic_thread(tx, s, ready_tx, selected))
        .map_err(|e| CaptureError::Failed(format!("The microphone didn't start ({e}).")))?;
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(device)) => Ok(Capture { stop, device }),
        Ok(Err(e)) => {
            stop.store(true, Ordering::SeqCst);
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            Err(CaptureError::Failed(
                "The microphone didn't answer in time.".into(),
            ))
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn mic_thread(
    tx: mpsc::Sender<Captured>,
    stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::SyncSender<Result<String, CaptureError>>,
    selected: Option<String>,
) {
    use cpal::traits::{DeviceTrait, StreamTrait};
    let Some(device) = selected_device(selected.as_deref()) else {
        let message = if selected.is_some() {
            "The selected microphone is disconnected. Reconnect it or choose another microphone."
        } else {
            NO_MIC_TEXT
        };
        let _ = ready.send(Err(CaptureError::Failed(message.into())));
        return;
    };
    if !physical_input(&device) {
        let _ = ready.send(Err(CaptureError::Failed(
            "Select a physical microphone as the system input on the sharing computer.".into(),
        )));
        return;
    }
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "Microphone".into());
    let config = match device.default_input_config() {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(plain(&e)));
            return;
        }
    };
    let failed = Arc::new(std::sync::Mutex::new(None::<CaptureError>));
    let conv = Converter::new(config.sample_rate(), config.channels() as usize, tx.clone());
    let cfg = config.config();
    let on_error = {
        let failed = failed.clone();
        move |e: cpal::Error| {
            // Stop on a default route change. A new endpoint may be a loopback cable.
            *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(plain(&e));
        }
    };
    use cpal::SampleFormat as F;
    let built = match config.sample_format() {
        F::F32 => build::<f32>(&device, cfg, conv, on_error),
        F::I16 => build::<i16>(&device, cfg, conv, on_error),
        F::I32 => build::<i32>(&device, cfg, conv, on_error),
        F::U16 => build::<u16>(&device, cfg, conv, on_error),
        F::F64 => build::<f64>(&device, cfg, conv, on_error),
        F::I8 => build::<i8>(&device, cfg, conv, on_error),
        F::U8 => build::<u8>(&device, cfg, conv, on_error),
        other => {
            let _ = ready.send(Err(CaptureError::Failed(format!(
                "The microphone gives sound in a form Evani.Link can't read ({other:?})."
            ))));
            return;
        }
    };
    let stream = match built.and_then(|s| s.play().map(|_| s)) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(plain(&e)));
            return;
        }
    };
    tracing::info!("microphone: open ({name})");
    let _ = ready.send(Ok(name));
    while !stop.load(Ordering::SeqCst) && !tx.is_closed() {
        if let Some(e) = failed.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = tx.try_send(Captured::Failed(e));
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
    tracing::info!("microphone: closed");
}

#[cfg(any(windows, target_os = "macos"))]
fn build<T>(
    device: &cpal::Device,
    cfg: cpal::StreamConfig,
    mut conv: Converter,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    use cpal::traits::DeviceTrait;
    device.build_input_stream::<T, _, _>(
        cfg,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            conv.push(
                data.iter()
                    .map(|s| <f32 as cpal::FromSample<T>>::from_sample_(*s)),
            );
        },
        on_error,
        None,
    )
}

/// No microphone off Windows and macOS (Evani.Link runs on those two only).
#[cfg(not(any(windows, target_os = "macos")))]
fn open_microphone(
    _tx: mpsc::Sender<Captured>,
    _stop: Arc<AtomicBool>,
    _selected: Option<String>,
) -> Result<Capture, CaptureError> {
    Err(CaptureError::Failed(NO_MIC_TEXT.into()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_known_loopback_inputs_without_opening_a_device() {
        for name in [
            "Evani.Link Microphone",
            "BlackHole 2ch",
            "CABLE Output (VB-Audio Virtual Cable)",
            "STEREO MIX",
            "Loopback Audio",
        ] {
            assert!(super::is_cable(name));
        }
        for name in [
            "MacBook Pro Microphone",
            "Microphone (Realtek Audio)",
            "USB Mic",
        ] {
            assert!(!super::is_cable(name));
        }
    }

    use super::*;

    fn frames(rx: &mut mpsc::Receiver<Captured>) -> Vec<Frame> {
        let mut out = Vec::new();
        while let Ok(Captured::Frame(f)) = rx.try_recv() {
            out.push(f);
        }
        out
    }

    #[test]
    fn a_48k_mono_device_passes_through() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut c = Converter::new(48_000, 1, tx);
        c.push((0..(FRAME_SAMPLES * 2 + 1)).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }));
        let f = frames(&mut rx);
        assert_eq!(f.len(), 2);
        assert!(f.iter().all(|f| f.samples.len() == FRAME_SAMPLES && !f.gap));
        assert_eq!(f[0].samples[0], (0.5 * i16::MAX as f32) as i16);
        assert_eq!(f[0].samples[1], (-0.5 * i16::MAX as f32) as i16);
    }

    #[test]
    fn stereo_44k1_becomes_48k_mono() {
        let (tx, mut rx) = mpsc::channel(64);
        let mut c = Converter::new(44_100, 2, tx);
        // One second of stereo: left 0.4, right 0.2 -> mono 0.3.
        c.push((0..44_100 * 2).map(|i| if i % 2 == 0 { 0.4 } else { 0.2 }));
        let f = frames(&mut rx);
        // 48 000 samples a second make 50 chunks (the last may still be filling).
        assert!((49..=50).contains(&f.len()), "{}", f.len());
        let want = (0.3 * i16::MAX as f32) as i16;
        assert!(
            f.iter()
                .flat_map(|f| f.samples.iter())
                .all(|s| (s - want).abs() <= 1)
        );
    }

    #[test]
    fn a_full_queue_drops_and_marks_the_gap() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut c = Converter::new(48_000, 1, tx);
        c.push((0..FRAME_SAMPLES * 3 + 1).map(|_| 0.0));
        let first = frames(&mut rx);
        assert_eq!(first.len(), 1);
        assert!(!first[0].gap);
        c.push((0..FRAME_SAMPLES).map(|_| 0.0));
        let next = frames(&mut rx);
        assert_eq!(next.len(), 1);
        assert!(next[0].gap, "the chunk after dropped ones says so");
    }

    #[test]
    fn the_test_tone_opens_no_microphone_and_is_paced() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, mut rx) = mpsc::channel(QUEUE);
            let cap = start(&MicSource::TestTone { hz: 440 }, tx).unwrap();
            assert!(cap.device.contains("440"));
            let t0 = Instant::now();
            let mut n = 0;
            while n < 10 {
                match rx.recv().await {
                    Some(Captured::Frame(f)) => {
                        assert_eq!(f.samples.len(), FRAME_SAMPLES);
                        assert!(f.samples.iter().any(|s| *s != 0));
                        n += 1;
                    }
                    other => panic!("{other:?}"),
                }
            }
            // Ten 20 ms chunks take about 180 ms (the first comes at once).
            assert!(
                t0.elapsed() >= Duration::from_millis(150),
                "{:?}",
                t0.elapsed()
            );
            drop(cap);
        });
    }
}
