//! H.264 on the graphics card, through Windows' own Media Foundation: the
//! hardware encoder the card's driver registers (NVIDIA's NVENC, AMD's AMF, Intel's
//! Quick Sync). No extra SDK or download: Media Foundation is part of Windows, and
//! the encoder is the driver's. Only hardware encoders are listed (Windows' own
//! software H.264 encoder is never asked for). If none opens, the screen goes out in
//! picture mode (JPEG; see `encode`).
//!
//! Set for screen sharing: High profile, no B pictures, low-latency mode (every
//! picture leaves as soon as it is encoded), constant bitrate that can change while
//! it runs (the quality steps), a key picture every 2 s or when asked. Annex-B
//! output, the SPS and PPS in front of every key picture.
//!
//! H.264 patents: the encoder is the graphics driver's own, licensed with the
//! card; Evani.Link ships no H.264 encoder code for it.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface, PWSTR};

use super::{Encoded, STEPS, VideoEncoder};
use crate::capture::Frame;
use crate::proto::Codec;

/// The share of the bitrate at each quality step (step 0 is the chosen quality's own).
const STEP_SHARE: [f64; STEPS] = [1.0, 0.7, 0.5, 0.35, 0.25];

/// How long one picture may wait for the encoder before it is skipped.
const INPUT_WAIT: Duration = Duration::from_millis(250);
/// How long to wait for a picture's encoded bytes before handing back nothing
/// (they come with the next picture).
const OUTPUT_WAIT: Duration = Duration::from_millis(80);

pub(crate) fn com_init() {
    // SAFETY: plain COM start-up for this thread; "already started" is fine.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

pub(crate) fn mf_init() -> anyhow::Result<()> {
    static STARTED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    STARTED
        .get_or_init(|| {
            com_init();
            // SAFETY: Media Foundation start-up, once per process (never shut down).
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|e| e.to_string())
        })
        .clone()
        .map_err(|e| anyhow!("Media Foundation didn't start: {e}"))
}

fn var_u32(v: u32) -> VARIANT {
    let mut x = VARIANT::default();
    // SAFETY: writing the plain-number arm of a zeroed VARIANT.
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_UI4;
        (*x.Anonymous.Anonymous).Anonymous.ulVal = v;
    }
    x
}

fn var_bool(v: bool) -> VARIANT {
    let mut x = VARIANT::default();
    // SAFETY: as above, the boolean arm.
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_BOOL;
        (*x.Anonymous.Anonymous).Anonymous.boolVal =
            windows::Win32::Foundation::VARIANT_BOOL(if v { -1 } else { 0 });
    }
    x
}

/// A hardware H.264 encoder this computer has: its vendor and name.
#[derive(Debug, Clone)]
pub struct HardwareEncoder {
    pub vendor: String,
    pub name: String,
}

/// Vendors in our order: NVIDIA, AMD, Intel, then anything else.
fn vendor_rank(v: &str) -> u8 {
    match v.to_ascii_uppercase().as_str() {
        "VEN_10DE" => 0,
        "VEN_1002" | "VEN_1022" => 1,
        "VEN_8086" => 2,
        _ => 3,
    }
}

pub fn vendor_name(v: &str) -> &'static str {
    match vendor_rank(v) {
        0 => "NVIDIA",
        1 => "AMD",
        2 => "Intel",
        _ => "the graphics card",
    }
}

unsafe fn string_attr(a: &IMFActivate, key: &GUID) -> String {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: the string is allocated by Media Foundation and freed here.
    unsafe {
        if a.GetAllocatedString(key, &mut p, &mut len).is_err() || p.is_null() {
            return String::new();
        }
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The hardware H.264 encoders, best first.
fn hardware_activates() -> anyhow::Result<Vec<(IMFActivate, HardwareEncoder)>> {
    mf_init()?;
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: Media Foundation fills a COM-allocated array of `n` activates; each is
    // taken out and the array freed.
    let mut out = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(&input),
            Some(&output),
            &mut list,
            &mut n,
        )?;
        let mut out = Vec::new();
        if !list.is_null() {
            for slot in std::slice::from_raw_parts_mut(list, n as usize) {
                if let Some(a) = slot.take() {
                    let vendor = string_attr(&a, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute);
                    let name = string_attr(&a, &MFT_FRIENDLY_NAME_Attribute);
                    out.push((a, HardwareEncoder { vendor, name }));
                }
            }
            CoTaskMemFree(Some(list as *const _));
        }
        out
    };
    out.sort_by_key(|(_, h)| vendor_rank(&h.vendor));
    Ok(out)
}

/// The best hardware H.264 encoder here, if any (looked up once).
pub fn hardware() -> Option<HardwareEncoder> {
    static FOUND: std::sync::OnceLock<Option<HardwareEncoder>> = std::sync::OnceLock::new();
    FOUND
        .get_or_init(|| match hardware_activates() {
            Ok(v) => v.into_iter().next().map(|(_, h)| h),
            Err(e) => {
                tracing::info!("screen: no hardware H.264 encoder ({e:#})");
                None
            }
        })
        .clone()
}

pub struct MfEncoder {
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    step: usize,
    activate: IMFActivate,
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    codec_api: Option<ICodecAPI>,
    need_input: u32,
    ready: VecDeque<Encoded>,
    seq_header: Vec<u8>,
    nv12: Vec<u8>,
    n: i64,
    key_next: bool,
    pub info: HardwareEncoder,
    /// This session's place on the way through Windows (last: given back after
    /// the encoder's own objects).
    _place: super::route::Place,
}

// SAFETY: made on the picture thread and then used only on the encoder thread, one
// call at a time; the objects live in the multithreaded COM apartment.
unsafe impl Send for MfEncoder {}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        // SAFETY: ends the stream and releases the driver's encoder.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

fn level_for(width: u32, height: u32, fps: u32) -> u32 {
    let mbs = width.div_ceil(16) as u64 * height.div_ceil(16) as u64;
    let per_sec = mbs * fps as u64;
    if mbs <= 8_192 && per_sec <= 522_240 {
        42 // up to 1920 x 1080 at 60
    } else if mbs <= 22_080 && per_sec <= 983_040 {
        51 // up to 2560 x 1600 at 60
    } else {
        52 // up to 4K at 60
    }
}

/// The level byte of the WebCodecs codec string (0x2A is level 4.2) for a size and rate.
pub fn level_idc(width: u32, height: u32, fps: u32) -> u8 {
    match level_for(width, height, fps) {
        42 => 0x2A,
        51 => 0x33,
        _ => 0x34,
    }
}

impl MfEncoder {
    /// Opens the best hardware encoder for `width` x `height` at `fps`, `bitrate` bits a second.
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> anyhow::Result<MfEncoder> {
        anyhow::ensure!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "H.264 needs even picture sides"
        );
        let mut last = anyhow!("no hardware H.264 encoder on this computer");
        for (activate, info) in hardware_activates()? {
            match Self::open(activate, info.clone(), width, height, fps, bitrate) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    tracing::info!("screen: {} ({}) didn't open: {e:#}", info.name, info.vendor);
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn open(
        activate: IMFActivate,
        info: HardwareEncoder,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
    ) -> anyhow::Result<MfEncoder> {
        com_init();
        // Not in a program that uses NVIDIA's encoder directly (see `route`).
        let place = super::route::ROUTES
            .enter(super::route::Route::Windows)
            .context("this program uses the card's encoder directly")?;
        let fps = fps.clamp(1, 120);
        let level = level_for(width, height, fps);
        // SAFETY: COM calls with checked results, on objects owned here.
        unsafe {
            let mft: IMFTransform = activate.ActivateObject()?;
            let attrs = mft.GetAttributes()?;
            anyhow::ensure!(
                attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1,
                "not an asynchronous encoder"
            );
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let events: IMFMediaEventGenerator = mft.cast()?;
            let codec_api: Option<ICodecAPI> = mft.cast().ok();
            if let Some(c) = &codec_api {
                // Before the types: some drivers read these only when the types are set.
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &var_bool(true));
                let _ = c.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &var_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
                );
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &var_u32(bitrate));
                let _ = c.SetValue(&CODECAPI_AVEncMPVGOPSize, &var_u32(fps * 2));
                let _ = c.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &var_u32(0));
                // Quality against speed (0..100): toward speed, so a big screen keeps 60
                // a second; the high bitrate keeps text sharp (70 took ~35 ms a picture at
                // 2560 x 1600 on an RTX 4060 Ti).
                let _ = c.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &var_u32(40));
            }
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_LEVEL, level)?;
            mft.SetOutputType(0, &out, 0)
                .context("the encoder refused the H.264 settings")?;
            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &inp, 0)
                .context("the encoder refused the picture size")?;
            let seq_header = sequence_header(&mft);
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            tracing::info!(
                "screen: H.264 on {} ({}), {width}x{height} at {fps}, {} kbit/s",
                vendor_name(&info.vendor),
                info.name,
                bitrate / 1000
            );
            place.opened();
            Ok(MfEncoder {
                width,
                height,
                fps,
                bitrate,
                step: 0,
                activate,
                mft,
                events,
                codec_api,
                need_input: 0,
                ready: VecDeque::new(),
                seq_header,
                nv12: vec![0; width as usize * height as usize * 3 / 2],
                n: 0,
                key_next: true,
                info,
                _place: place,
            })
        }
    }

    /// Reads the encoder's waiting events: input wanted, output ready, errors.
    fn pump(&mut self) -> anyhow::Result<bool> {
        let mut any = false;
        loop {
            // SAFETY: COM call; a missing event is an expected error code.
            let ev = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(any),
                Err(e) => return Err(e.into()),
            };
            any = true;
            // SAFETY: COM calls on the event just read.
            let kind = unsafe { ev.GetType()? } as i32;
            if kind == METransformNeedInput.0 {
                self.need_input += 1;
            } else if kind == METransformHaveOutput.0 {
                self.take_output()?;
            } else if kind == MEError.0 {
                let status = unsafe { ev.GetStatus() }.unwrap_or_default();
                anyhow::bail!("the graphics card's encoder stopped ({status:?})");
            }
        }
    }

    fn take_output(&mut self) -> anyhow::Result<()> {
        // SAFETY: ProcessOutput with one output buffer; the sample and events the
        // encoder hands back are taken out of the ManuallyDrop fields and dropped.
        unsafe {
            let info = self.mft.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;
            let mine = if provides {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?)?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(mine),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut buf, &mut status);
            let sample = ManuallyDrop::take(&mut buf[0].pSample);
            drop(ManuallyDrop::take(&mut buf[0].pEvents));
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.seq_header = sequence_header(&self.mft);
                    return Ok(());
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let sample = sample.context("the encoder gave no picture")?;
            let mb = sample.ConvertToContiguousBuffer()?;
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            mb.Lock(&mut p, None, Some(&mut len))?;
            let mut data = std::slice::from_raw_parts(p, len as usize).to_vec();
            mb.Unlock()?;
            if data.is_empty() {
                return Ok(());
            }
            let nals = nal_types(&data);
            let key = nals.contains(&5)
                || sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 1;
            if key && !nals.contains(&7) && !self.seq_header.is_empty() {
                let mut with = self.seq_header.clone();
                with.extend_from_slice(&data);
                data = with;
            }
            self.ready.push_back(Encoded { data, key });
        }
        Ok(())
    }

    fn wait_until(
        &mut self,
        limit: Duration,
        done: impl Fn(&MfEncoder) -> bool,
    ) -> anyhow::Result<bool> {
        let until = Instant::now() + limit;
        loop {
            let any = self.pump()?;
            if done(self) {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            if !any {
                std::thread::sleep(Duration::from_micros(300));
            }
        }
    }
}

/// The SPS and PPS the encoder put in its output type (Annex-B), if any.
fn sequence_header(mft: &IMFTransform) -> Vec<u8> {
    // SAFETY: COM calls reading a blob into a buffer of its own size.
    unsafe {
        let Ok(t) = mft.GetOutputCurrentType(0) else {
            return Vec::new();
        };
        let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
            return Vec::new();
        };
        let mut b = vec![0u8; n as usize];
        if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None)
            .is_err()
        {
            return Vec::new();
        }
        b
    }
}

/// The NAL unit types in an Annex-B buffer.
pub fn nal_types(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            out.push(d[i + 3] & 0x1F);
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

impl VideoEncoder for MfEncoder {
    fn codec(&self) -> Codec {
        Codec::H264
    }

    fn codec_string(&self) -> String {
        // High profile (64 00) at the level set above.
        let level = level_idc(self.width, self.height, self.fps);
        format!("avc1.6400{level:02X}")
    }

    fn encode(&mut self, frame: &Frame) -> anyhow::Result<Option<Encoded>> {
        anyhow::ensure!(
            frame.width == self.width && frame.height == self.height,
            "picture size changed"
        );
        com_init();
        if !self.wait_until(INPUT_WAIT, |e| e.need_input > 0)? {
            // The encoder is busy: skip this picture.
            return Ok(self.ready.pop_front());
        }
        bgra_to_nv12(frame, &mut self.nv12);
        let had = self.ready.len();
        // SAFETY: COM calls; the sample owns a copy of the picture.
        unsafe {
            if std::mem::take(&mut self.key_next)
                && let Some(c) = &self.codec_api
            {
                let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &var_u32(1));
            }
            let buf = MFCreateMemoryBuffer(self.nv12.len() as u32)?;
            let mut p: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(self.nv12.as_ptr(), p, self.nv12.len());
            buf.Unlock()?;
            buf.SetCurrentLength(self.nv12.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            let dur = 10_000_000 / self.fps as i64;
            s.SetSampleTime(self.n * dur)?;
            s.SetSampleDuration(dur)?;
            self.n += 1;
            self.mft.ProcessInput(0, &s, 0)?;
        }
        self.need_input -= 1;
        // Wait for this picture's bytes, or until the encoder asks for the next picture
        // first (some drivers hand a picture back only then: it comes with the next call).
        self.wait_until(OUTPUT_WAIT, |e| e.ready.len() > had || e.need_input > 0)?;
        Ok(self.ready.pop_front())
    }

    fn force_key(&mut self) {
        self.key_next = true;
    }

    fn set_step(&mut self, step: usize) {
        let step = step.min(STEPS - 1);
        if step == self.step {
            return;
        }
        self.step = step;
        let b = (self.bitrate as f64 * STEP_SHARE[step]) as u32;
        if let Some(c) = &self.codec_api {
            // SAFETY: COM call; drivers that can't change it while running keep the old rate.
            if let Err(e) = unsafe { c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &var_u32(b)) } {
                tracing::debug!("screen: the encoder kept its bitrate: {e}");
            }
        }
    }
}

/// BGRA to NV12 (Y, then U and V interleaved at half size), BT.709 limited range,
/// each U and V averaging a 2 x 2 block; split across up to four threads.
pub fn bgra_to_nv12(f: &Frame, out: &mut [u8]) {
    let (w, h) = (f.width as usize, f.height as usize);
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    let pairs = h / 2;
    let per = pairs.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        let mut ys = y_plane.chunks_mut(per * 2 * w);
        let mut uvs = uv_plane.chunks_mut(per * w);
        let mut first = 0;
        while first < pairs {
            let (Some(yc), Some(uvc)) = (ys.next(), uvs.next()) else {
                break;
            };
            let start = first;
            s.spawn(move || convert_rows(f, w, start, yc, uvc));
            first += per;
        }
    });
}

fn convert_rows(f: &Frame, w: usize, first_pair: usize, y_out: &mut [u8], uv_out: &mut [u8]) {
    let pairs = uv_out.len() / w;
    for p in 0..pairs {
        let y0 = (first_pair + p) * 2;
        for dy in 0..2 {
            let row = &f.data[(y0 + dy) * f.stride..(y0 + dy) * f.stride + w * 4];
            let yo = &mut y_out[(p * 2 + dy) * w..(p * 2 + dy + 1) * w];
            for x in 0..w {
                let (b, g, r) = (
                    row[x * 4] as i32,
                    row[x * 4 + 1] as i32,
                    row[x * 4 + 2] as i32,
                );
                yo[x] = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
            }
        }
        let r0 = &f.data[y0 * f.stride..];
        let r1 = &f.data[(y0 + 1) * f.stride..];
        let uvo = &mut uv_out[p * w..(p + 1) * w];
        for cx in 0..w / 2 {
            let i = cx * 8;
            let b = r0[i] as i32 + r0[i + 4] as i32 + r1[i] as i32 + r1[i + 4] as i32;
            let g = r0[i + 1] as i32 + r0[i + 5] as i32 + r1[i + 1] as i32 + r1[i + 5] as i32;
            let r = r0[i + 2] as i32 + r0[i + 6] as i32 + r1[i + 2] as i32 + r1[i + 6] as i32;
            let u = ((-26 * r - 87 * g + 112 * b + 512) >> 10) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 512) >> 10) + 128;
            uvo[cx * 2] = u.clamp(16, 240) as u8;
            uvo[cx * 2 + 1] = v.clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_gives_the_bt709_limited_range_levels() {
        let (w, h) = (4usize, 2usize);
        let mut f = Frame::new(w as u32, h as u32);
        let mut out = vec![0; w * h * 3 / 2];
        // White: Y about 235, U and V in the middle.
        f.data.fill(255);
        bgra_to_nv12(&f, &mut out);
        assert!(
            (234..=236).contains(&out[0]),
            "white Y ~235, got {}",
            out[0]
        );
        assert!((127..=129).contains(&out[w * h]), "white U ~128");
        assert!((127..=129).contains(&out[w * h + 1]), "white V ~128");
        // Black: Y 16.
        f.data.fill(0);
        bgra_to_nv12(&f, &mut out);
        assert_eq!(out[0], 16);
        // Pure blue on the left half, pure red on the right: U then V, interleaved.
        for y in 0..h {
            for x in 0..w {
                let p = &mut f.data[y * f.stride + x * 4..y * f.stride + x * 4 + 4];
                p.copy_from_slice(if x < w / 2 {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 0, 255, 255]
                });
            }
        }
        bgra_to_nv12(&f, &mut out);
        let (u_blue, v_blue) = (out[w * h], out[w * h + 1]);
        let (u_red, v_red) = (out[w * h + 2], out[w * h + 3]);
        assert!(u_blue > 200 && v_blue < 128, "blue: U {u_blue}, V {v_blue}");
        assert!(v_red > 200 && u_red < 128, "red: U {u_red}, V {v_red}");
    }

    #[test]
    fn nal_types_are_read() {
        let d = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9,
        ];
        assert_eq!(nal_types(&d), vec![7, 8, 5]);
    }

    #[test]
    fn levels_follow_the_picture() {
        assert_eq!(level_for(1920, 1080, 60), 42);
        assert_eq!(level_for(2560, 1600, 60), 51);
        assert_eq!(level_for(3840, 2160, 60), 52);
    }
}
