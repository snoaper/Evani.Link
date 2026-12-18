//! Read the default Windows playback endpoint with shared WASAPI loopback.
//! A render device can be silent for minutes. We keep the subscription alive
//! without opening an input, making a test sound or changing system defaults.
use super::{
    Event, mpsc,
    packets::{Encoding, Packets},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ptr, slice,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::{
        Audio::{self as audio, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator},
        KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE},
        Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
    },
    System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    },
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: this worker successfully initialized COM and owns all clients.
        unsafe { CoUninitialize() };
    }
}

struct MixFormat(*mut audio::WAVEFORMATEX);
impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: GetMixFormat returns a CoTaskMem allocation owned by us.
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

impl MixFormat {
    fn packets(&self, tx: mpsc::Sender<Event>) -> Result<(Packets, usize)> {
        ensure!(!self.0.is_null(), "no Windows playback format");
        // SAFETY: GetMixFormat provided the base header. Use by-value copies
        // because WAVEFORMATEX and WAVEFORMATEXTENSIBLE are packed.
        let fmt = unsafe { self.0.read_unaligned() };
        let float = match fmt.wFormatTag as u32 {
            audio::WAVE_FORMAT_PCM => false,
            WAVE_FORMAT_IEEE_FLOAT => true,
            WAVE_FORMAT_EXTENSIBLE => {
                let extra =
                    size_of::<audio::WAVEFORMATEXTENSIBLE>() - size_of::<audio::WAVEFORMATEX>();
                ensure!(
                    usize::from(fmt.cbSize) >= extra,
                    "short Windows playback format"
                );
                // SAFETY: the extension above covers the complete subformat.
                let ext = unsafe {
                    self.0
                        .cast::<audio::WAVEFORMATEXTENSIBLE>()
                        .read_unaligned()
                };
                let subtype = ext.SubFormat;
                if subtype == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                    true
                } else if subtype == KSDATAFORMAT_SUBTYPE_PCM {
                    false
                } else {
                    bail!("unsupported playback encoding")
                }
            }
            _ => bail!("unsupported playback format"),
        };
        let encoding = Encoding::from_bits(float, fmt.wBitsPerSample)
            .context("unsupported speaker sample width")?;
        let stride = usize::from(fmt.nBlockAlign);
        let channels = usize::from(fmt.nChannels);
        let rate = fmt.nSamplesPerSec;
        let packets = Packets::new(tx, encoding, channels, rate, stride)
            .context("invalid playback channel layout")?;
        tracing::debug!(rate, channels, ?encoding, "Windows playback mix");
        Ok((packets, stride))
    }
}

fn default_device(devices: &IMMDeviceEnumerator) -> Result<(IMMDevice, Vec<u16>)> {
    // SAFETY: use only the default render endpoint on this COM worker. The
    // owned UTF-16 id is compared locally on route changes and never logged.
    unsafe {
        let device = devices
            .GetDefaultAudioEndpoint(audio::eRender, audio::eConsole)
            .context("no default playback device")?;
        let name = device.GetId().context("playback endpoint is unavailable")?;
        ensure!(!name.is_null(), "missing playback endpoint ID");
        let id = name.as_wide().to_vec();
        CoTaskMemFree(Some(name.0.cast()));
        Ok((device, id))
    }
}

struct Session {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    packets: Packets,
    stride: usize,
    capacity: u32,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: Start succeeded on this thread. Release the capture client
        // before the owning audio client, both before COM uninitialization.
        let _ = unsafe { self.client.Stop() };
    }
}

impl Session {
    fn open(device: &IMMDevice, tx: &mpsc::Sender<Event>) -> Result<Self> {
        // SAFETY: the endpoint is a render device. The native mix description
        // remains alive until Initialize returns. No exclusive or mic access.
        unsafe {
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .context("activate loopback")?;
            let format = MixFormat(client.GetMixFormat().context("read playback mix")?);
            let (packets, stride) = format.packets(tx.clone())?;
            client
                .Initialize(
                    audio::AUDCLNT_SHAREMODE_SHARED,
                    audio::AUDCLNT_STREAMFLAGS_LOOPBACK,
                    1_000_000,
                    0,
                    format.0,
                    None,
                )
                .context("initialize shared playback loopback")?;
            let capacity = client.GetBufferSize().context("read loopback capacity")?;
            ensure!(
                (1..=384_000).contains(&capacity),
                "invalid loopback capacity"
            );
            let capture: IAudioCaptureClient =
                client.GetService().context("open playback capture")?;
            client.Start().context("start playback capture")?;
            Ok(Self {
                capture,
                client,
                packets,
                stride,
                capacity,
            })
        }
    }

    fn drain_one(&mut self, reopened: bool) -> Result<bool> {
        // SAFETY: all packet calls stay on this worker. The slice below is
        // consumed before ReleaseBuffer. A silent packet needs no pointer.
        unsafe {
            if self
                .capture
                .GetNextPacketSize()
                .context("read next packet size")?
                == 0
            {
                return Ok(false);
            }
            let mut data = ptr::null_mut();
            let (mut frames, mut flags) = (0, 0);
            self.capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                .context("read playback packet")?;
            // AUDCLNT_S_BUFFER_EMPTY is a success code with zero frames.
            if frames == 0 {
                return Ok(false);
            }
            let silent = flags & audio::AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let gap =
                reopened || flags & audio::AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
            let valid = frames <= self.capacity && (silent || !data.is_null()) && {
                let count = frames as usize;
                let bytes = if silent {
                    None
                } else {
                    Some(slice::from_raw_parts(data, count * self.stride))
                };
                self.packets.push(count, bytes, gap)
            };
            self.capture
                .ReleaseBuffer(frames)
                .context("release playback packet")?;
            ensure!(valid, "malformed playback packet");
            Ok(true)
        }
    }
}

fn stream(tx: &mpsc::Sender<Event>, stop: &AtomicBool, started: &mut bool) -> Result<()> {
    // SAFETY: COM is initialized on the dedicated capture thread.
    let devices: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&audio::MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("enumerate playback devices")?;
    let (device, id) = default_device(&devices)?;
    let mut session = Session::open(&device, tx)?;
    let mut reopened = *started;
    if !*started {
        // Opening is acknowledged only after IAudioClient::Start succeeded.
        tx.try_send(Event::Ready)
            .map_err(|_| anyhow::anyhow!("listener closed at startup"))?;
        *started = true;
    }
    let mut check = Instant::now();
    while !stop.load(Ordering::Acquire) && !tx.is_closed() {
        if check.elapsed() >= Duration::from_millis(500) {
            check = Instant::now();
            if default_device(&devices)?.1 != id {
                bail!("default playback device changed")
            }
        }
        if session.drain_one(reopened)? {
            reopened = false;
        } else {
            thread::sleep(Duration::from_millis(4));
        }
    }
    Ok(())
}

pub(super) fn run(tx: &mpsc::Sender<Event>, stop: &AtomicBool) {
    // SAFETY: this is a fresh OS thread. Every successful init, including
    // S_FALSE, has a matching uninitialize after the last COM object drops.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        tracing::warn!(code = e.code().0, "Could not initialize Windows audio");
        return;
    }
    let _apartment = Apartment;
    let mut attempts = 0;
    let mut started = false;
    loop {
        if stop.load(Ordering::Acquire) || tx.is_closed() {
            return;
        }
        let start = Instant::now();
        match stream(tx, stop, &mut started) {
            Ok(()) => return,
            Err(e) => {
                if start.elapsed() > Duration::from_secs(5) {
                    attempts = 0;
                }
                attempts += 1;
                tracing::warn!(attempts, error=%format_args!("{e:#}"), "Windows playback capture interrupted");
                if attempts >= 4 {
                    return;
                }
                for _ in 0..(10 << attempts) {
                    if stop.load(Ordering::Acquire) || tx.is_closed() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}
