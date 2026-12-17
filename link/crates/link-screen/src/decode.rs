//! Pictures from a camera share back to pictures (0.6.4): the PC whose call app uses the
//! other PC's camera decodes its pictures here and hands each one to the virtual camera.
//!
//! | Pictures | Decoder |
//! |---|---|
//! | H.264 | Windows' own Media Foundation H.264 decoder: on the graphics card (DXVA through Direct3D 11) where it can, else on the processor. Part of Windows; Evani.Link ships no H.264 code |
//! | JPEG (picture mode) | Windows' own image decoder (WIC) |
//!
//! There is no video library of Evani.Link's own, for decoding either (the owner, 19 Nov
//! 2026). A PC without Windows' H.264 decoder (a Windows "N" edition without its Media
//! Feature Pack) asks for pictures instead: [`h264_available`].
//!
//! Nothing is kept: each picture is handed on at once and the next one replaces it.

/// The largest picture side either decoder hands on (a camera share asks for 1280 x 720).
pub const MAX_SIDE: usize = 4096;

/// One decoded H.264 picture, NV12: the Y plane, then U and V interleaved at half height,
/// both `stride` bytes a row (tightly packed: `stride` is `width` rounded up to even).
#[derive(Debug, Default, Clone)]
pub struct Nv12 {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub uv: Vec<u8>,
    pub stride: usize,
}

/// One decoded JPEG picture: BGRA, `stride` bytes a row (`width` x 4).
#[derive(Debug, Default, Clone)]
pub struct Bgra {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    pub stride: usize,
}

/// Whether this PC can decode H.264 (Windows' own decoder opens); looked up once. When it
/// can't, a camera watch asks for pictures (JPEG) instead.
pub fn h264_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        #[cfg(windows)]
        {
            match win::MfDecoder::open(false) {
                Ok(_) => true,
                Err(e) => {
                    tracing::info!("camera: Windows' H.264 decoder isn't here ({e:#}); pictures");
                    false
                }
            }
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

/// An H.264 decoder for one stream of pictures (Annex B, as the encoders send them).
pub struct H264Decoder {
    #[cfg(windows)]
    dec: win::MfDecoder,
    out: Nv12,
}

impl std::fmt::Debug for H264Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H264Decoder")
            .field("on_graphics_card", &self.on_graphics_card())
            .finish()
    }
}

impl H264Decoder {
    /// Opens Windows' H.264 decoder: on the graphics card if it can, else on the processor.
    pub fn new() -> anyhow::Result<H264Decoder> {
        #[cfg(windows)]
        {
            let dec = match win::MfDecoder::open(true) {
                Ok(d) => d,
                Err(e) => {
                    tracing::info!("camera: decoding on the processor ({e:#})");
                    win::MfDecoder::open(false)?
                }
            };
            Ok(H264Decoder {
                dec,
                out: Nv12::default(),
            })
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("H.264 pictures can't be decoded on this computer; use JPEG")
        }
    }

    /// Windows' H.264 decoder on the processor (tests: the fallback's own path).
    #[cfg(all(test, windows))]
    fn on_processor() -> anyhow::Result<H264Decoder> {
        Ok(H264Decoder {
            dec: win::MfDecoder::open(false)?,
            out: Nv12::default(),
        })
    }

    /// The pictures are decoded on the graphics card.
    pub fn on_graphics_card(&self) -> bool {
        #[cfg(windows)]
        {
            self.dec.hardware
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Decodes one picture. `Ok(None)` while the decoder still waits for more, such as the
    /// first key picture. An error asks for a key picture; after one on the graphics card the
    /// decoder carries on on the processor.
    pub fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<&Nv12>> {
        #[cfg(windows)]
        {
            match self.dec.decode(data, &mut self.out) {
                Ok(true) => Ok(Some(&self.out)),
                Ok(false) => Ok(None),
                Err(e) if self.dec.hardware => {
                    tracing::warn!(
                        "camera: the graphics card's decoder stopped ({e:#}); on the processor now"
                    );
                    self.dec = win::MfDecoder::open(false)?;
                    Err(e)
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (data, &mut self.out);
            anyhow::bail!("H.264 pictures can't be decoded on this computer")
        }
    }
}

/// A JPEG decoder (picture mode): each picture stands alone.
pub struct JpegDecoder {
    #[cfg(windows)]
    factory: windows::Win32::Graphics::Imaging::IWICImagingFactory,
    out: Bgra,
}

impl std::fmt::Debug for JpegDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JpegDecoder")
    }
}

impl JpegDecoder {
    pub fn new() -> anyhow::Result<JpegDecoder> {
        #[cfg(windows)]
        {
            Ok(JpegDecoder {
                factory: win::wic_factory()?,
                out: Bgra::default(),
            })
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("JPEG pictures can't be decoded on this computer yet")
        }
    }

    /// Decodes one JPEG picture to BGRA.
    pub fn decode(&mut self, data: &[u8]) -> anyhow::Result<&Bgra> {
        #[cfg(windows)]
        {
            win::decode_jpeg(&self.factory, data, &mut self.out)?;
            Ok(&self.out)
        }
        #[cfg(not(windows))]
        {
            let _ = (data, &mut self.out);
            anyhow::bail!("JPEG pictures can't be decoded on this computer yet")
        }
    }
}

#[cfg(windows)]
mod win {
    use std::mem::ManuallyDrop;

    use anyhow::{Context, anyhow};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11CreateDevice, ID3D11Multithread, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::Interface;

    use super::{Bgra, MAX_SIDE, Nv12};
    use crate::encode::mf::{com_init, mf_init};

    /// The decoder's output as it is now: the NV12 surface's size, its row length, and the
    /// part of it that is the picture.
    #[derive(Debug, Clone, Copy, Default)]
    struct Layout {
        /// The surface's rows (may be more than the picture's: 1080 is coded as 1088).
        height: usize,
        /// Bytes a row in a plain memory buffer.
        stride: usize,
        /// The picture inside the surface.
        crop: (usize, usize, usize, usize),
    }

    pub(super) struct MfDecoder {
        mft: IMFTransform,
        /// Kept while the decoder runs on the graphics card.
        _manager: Option<IMFDXGIDeviceManager>,
        pub(super) hardware: bool,
        layout: Option<Layout>,
        n: i64,
    }

    impl Drop for MfDecoder {
        fn drop(&mut self) {
            // SAFETY: ends the stream; the decoder is released with its last reference.
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            }
        }
    }

    /// A Direct3D 11 device for video decoding, behind Media Foundation's device manager.
    fn d3d_manager() -> anyhow::Result<IMFDXGIDeviceManager> {
        // SAFETY: COM calls with checked results, on objects owned here.
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("no Direct3D 11 video device")?;
            let device = device.context("no Direct3D device")?;
            let context = context.context("no Direct3D context")?;
            // The decoder uses the device from its own threads.
            let mt: ID3D11Multithread = context.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("no device manager")?;
            manager.ResetDevice(&device, token)?;
            Ok(manager)
        }
    }

    impl MfDecoder {
        /// Opens Windows' H.264 decoder; `hardware`: on the graphics card or not at all.
        pub(super) fn open(hardware: bool) -> anyhow::Result<MfDecoder> {
            mf_init()?;
            com_init();
            // SAFETY: COM calls with checked results, on objects owned here.
            unsafe {
                let mft: IMFTransform =
                    CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                        .context("Windows' H.264 decoder isn't installed")?;
                let attrs = mft.GetAttributes()?;
                // Every picture out as soon as it is in (no reordering wait).
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                let mut manager = None;
                if hardware {
                    anyhow::ensure!(
                        attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 1,
                        "the decoder can't use the graphics card"
                    );
                    let m = d3d_manager()?;
                    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize)
                        .context("the graphics card's decoder didn't open")?;
                    manager = Some(m);
                }
                let inp = MFCreateMediaType()?;
                inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                mft.SetInputType(0, &inp, 0)
                    .context("the decoder refused H.264")?;
                let mut dec = MfDecoder {
                    mft,
                    _manager: manager,
                    hardware,
                    layout: None,
                    n: 0,
                };
                dec.choose_output()?;
                dec.mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                dec.mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
                Ok(dec)
            }
        }

        /// Sets the decoder's NV12 output and reads its layout (again after the stream
        /// changed size).
        fn choose_output(&mut self) -> anyhow::Result<()> {
            // SAFETY: COM calls with checked results.
            unsafe {
                let mut i = 0;
                let t = loop {
                    let t = match self.mft.GetOutputAvailableType(0, i) {
                        Ok(t) => t,
                        Err(e) if e.code() == MF_E_NO_MORE_TYPES => {
                            anyhow::bail!("the decoder gives no NV12 pictures")
                        }
                        Err(e) => return Err(e.into()),
                    };
                    if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                        break t;
                    }
                    i += 1;
                };
                self.mft
                    .SetOutputType(0, &t, 0)
                    .context("the decoder refused NV12")?;
                self.layout = layout_of(&t);
            }
            Ok(())
        }

        /// Feeds one picture and copies out the newest decoded one into `out`; `false` when
        /// none came out.
        pub(super) fn decode(&mut self, data: &[u8], out: &mut Nv12) -> anyhow::Result<bool> {
            anyhow::ensure!(!data.is_empty(), "an empty picture");
            com_init();
            let sample = self.sample(data)?;
            let mut got = false;
            // SAFETY: COM call with a sample owned here.
            match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    // Pictures are waiting to come out first.
                    got |= self.drain(out)?;
                    // SAFETY: as above.
                    unsafe { self.mft.ProcessInput(0, &sample, 0) }
                        .context("the decoder took no picture")?;
                }
                Err(e) => return Err(anyhow!(e).context("the decoder took no picture")),
            }
            got |= self.drain(out)?;
            Ok(got)
        }

        fn sample(&mut self, data: &[u8]) -> anyhow::Result<IMFSample> {
            // SAFETY: COM calls; the buffer gets a copy of the picture.
            unsafe {
                let buf = MFCreateMemoryBuffer(data.len() as u32)?;
                let mut p: *mut u8 = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                buf.Unlock()?;
                buf.SetCurrentLength(data.len() as u32)?;
                let s = MFCreateSample()?;
                s.AddBuffer(&buf)?;
                // A made-up clock (the decoder only keeps the order).
                let dur = 333_333;
                s.SetSampleTime(self.n * dur)?;
                s.SetSampleDuration(dur)?;
                self.n += 1;
                Ok(s)
            }
        }

        /// Takes out every picture the decoder has ready; the newest stays in `out`.
        fn drain(&mut self, out: &mut Nv12) -> anyhow::Result<bool> {
            let mut got = false;
            // A stream that keeps changing its mind is broken: bounded.
            for _ in 0..16 {
                match self.take_output(out)? {
                    Output::Picture => got = true,
                    Output::Changed => self.choose_output()?,
                    Output::NeedMore => return Ok(got),
                }
            }
            Ok(got)
        }

        fn take_output(&mut self, out: &mut Nv12) -> anyhow::Result<Output> {
            // SAFETY: ProcessOutput with one output buffer; the sample and events the decoder
            // hands back are taken out of the ManuallyDrop fields and dropped.
            unsafe {
                let info = self.mft.GetOutputStreamInfo(0)?;
                let provides = info.dwFlags
                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                    != 0;
                let mine = if provides {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1))?)?;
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
                        return Ok(Output::Changed);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(Output::NeedMore);
                    }
                    Err(e) => return Err(anyhow!(e).context("a picture couldn't be decoded")),
                }
                let sample = sample.context("the decoder gave no picture")?;
                let layout = self
                    .layout
                    .context("the decoder's picture size isn't known")?;
                copy_out(&sample, layout, out)?;
                Ok(Output::Picture)
            }
        }
    }

    enum Output {
        Picture,
        Changed,
        NeedMore,
    }

    /// The layout an NV12 output type describes; `None` for a size out of range.
    fn layout_of(t: &IMFMediaType) -> Option<Layout> {
        // SAFETY: COM calls reading plain values and a blob of its own size.
        unsafe {
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            let (width, height) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
            if width == 0 || height == 0 || width > MAX_SIDE + 64 || height > MAX_SIDE + 64 {
                return None;
            }
            let stride = match t.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
                Ok(s) if (s as i32) >= width as i32 => s as i32 as usize,
                _ => width,
            };
            let mut crop = (0, 0, width, height);
            let mut area = [0u8; std::mem::size_of::<MFVideoArea>()];
            for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
                if t.GetBlob(key, &mut area, None).is_ok() {
                    let a: MFVideoArea = std::ptr::read_unaligned(area.as_ptr().cast());
                    let (x, y) = (
                        a.OffsetX.value.max(0) as usize,
                        a.OffsetY.value.max(0) as usize,
                    );
                    let (w, h) = (a.Area.cx.max(0) as usize, a.Area.cy.max(0) as usize);
                    if w >= 2 && h >= 2 && x + w <= width && y + h <= height {
                        crop = (x & !1, y & !1, w, h);
                    }
                    break;
                }
            }
            Some(Layout {
                height,
                stride,
                crop,
            })
        }
    }

    /// The surface height of a picture on the graphics card (its texture's), if it is one.
    fn texture_rows(buf: &IMFMediaBuffer) -> Option<usize> {
        // SAFETY: COM calls; the texture pointer is owned by the `Option` it is written into.
        unsafe {
            let dx: IMFDXGIBuffer = buf.cast().ok()?;
            let mut tex: Option<ID3D11Texture2D> = None;
            dx.GetResource(
                &ID3D11Texture2D::IID,
                (&mut tex as *mut Option<ID3D11Texture2D>).cast(),
            )
            .ok()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex?.GetDesc(&mut desc);
            Some(desc.Height as usize)
        }
    }

    /// Copies the picture part of a decoded NV12 sample into `out`, tightly packed.
    ///
    /// # Safety
    /// `sample` is a sample the decoder just handed back.
    unsafe fn copy_out(sample: &IMFSample, l: Layout, out: &mut Nv12) -> anyhow::Result<()> {
        // SAFETY: the locked memory is read only within the length checked below, and
        // unlocked before returning.
        unsafe {
            let buf = sample.GetBufferByIndex(0)?;
            let (cx, cy, w, h) = l.crop;
            let rows = texture_rows(&buf).unwrap_or(l.height);
            if let Ok(b2) = buf.cast::<IMF2DBuffer2>() {
                let (mut scan0, mut pitch) = (std::ptr::null_mut(), 0i32);
                let (mut start, mut len) = (std::ptr::null_mut(), 0u32);
                b2.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut scan0,
                    &mut pitch,
                    &mut start,
                    &mut len,
                )?;
                let r = (|| {
                    anyhow::ensure!(pitch > 0, "an upside-down picture");
                    anyhow::ensure!(!scan0.is_null(), "the decoder gave no picture memory");
                    // The picture's first row lies inside the locked buffer, or nothing is read.
                    let skip = (scan0 as usize)
                        .checked_sub(start as usize)
                        .filter(|&s| s <= len as usize)
                        .context("the decoder's picture lies outside its buffer")?;
                    let avail = len as usize - skip;
                    let all = std::slice::from_raw_parts(scan0, avail);
                    pack(all, pitch as usize, rows, (cx, cy, w, h), out)
                })();
                let _ = b2.Unlock2D();
                return r;
            }
            let mb = sample.ConvertToContiguousBuffer()?;
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            mb.Lock(&mut p, None, Some(&mut len))?;
            let all = std::slice::from_raw_parts(p, len as usize);
            let r = pack(all, l.stride, rows, (cx, cy, w, h), out);
            let _ = mb.Unlock();
            r
        }
    }

    /// The picture at `crop` out of an NV12 surface (`pitch` bytes a row, its UV plane after
    /// `rows` Y rows), tightly packed into `out`.
    pub(super) fn pack(
        all: &[u8],
        pitch: usize,
        rows: usize,
        (cx, cy, w, h): (usize, usize, usize, usize),
        out: &mut Nv12,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            (2..=MAX_SIDE).contains(&w) && (2..=MAX_SIDE).contains(&h),
            "a picture of {w} x {h}"
        );
        let row = w.div_ceil(2) * 2;
        let (uv_rows, uv_y) = (h.div_ceil(2), cy / 2);
        let need_y = (cy + h - 1) * pitch + cx + row;
        let need_uv = pitch * rows + (uv_y + uv_rows - 1) * pitch + cx + row;
        anyhow::ensure!(
            pitch >= cx + row && rows >= cy + h && all.len() >= need_y.max(need_uv),
            "the decoded picture is shorter than its size"
        );
        out.width = w;
        out.height = h;
        out.stride = row;
        out.y.clear();
        out.uv.clear();
        for r in cy..cy + h {
            out.y
                .extend_from_slice(&all[r * pitch + cx..r * pitch + cx + row]);
        }
        let uv = &all[pitch * rows..];
        for r in uv_y..uv_y + uv_rows {
            out.uv
                .extend_from_slice(&uv[r * pitch + cx..r * pitch + cx + row]);
        }
        Ok(())
    }

    pub(super) fn wic_factory() -> anyhow::Result<IWICImagingFactory> {
        com_init();
        // SAFETY: COM creation with a checked result.
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .context("Windows' image decoder didn't start")
    }

    pub(super) fn decode_jpeg(
        factory: &IWICImagingFactory,
        data: &[u8],
        out: &mut Bgra,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(!data.is_empty(), "an empty picture");
        com_init();
        // SAFETY: COM calls with checked results; the stream reads `data`, which outlives
        // every object made from it here.
        unsafe {
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(data)?;
            let dec = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .context("not a picture")?;
            anyhow::ensure!(
                dec.GetContainerFormat().ok() == Some(GUID_ContainerFormatJpeg),
                "not a JPEG picture"
            );
            let frame = dec.GetFrame(0)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h)?;
            let (w, h) = (w as usize, h as usize);
            anyhow::ensure!(
                (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h),
                "a picture of {w} x {h}"
            );
            let conv = factory.CreateFormatConverter()?;
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            out.width = w;
            out.height = h;
            out.stride = w * 4;
            out.data.clear();
            out.data.resize(w * h * 4, 0);
            conv.CopyPixels(std::ptr::null(), out.stride as u32, &mut out.data)
                .context("the picture couldn't be read")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::{Codec, Quality, Source, WatchRequest, make};

    #[cfg(windows)]
    fn camera_request(codec: Codec) -> WatchRequest {
        WatchRequest {
            codecs: vec![codec],
            max_fps: 30,
            max_width: 1280,
            max_height: 720,
        }
    }

    #[cfg(windows)]
    const CAMERA: Source = Source::TestCamera {
        width: 1280,
        height: 720,
    };

    /// Pictures from the camera's test stand-in, encoded the way a camera share encodes them
    /// (on the graphics card), decode back at their size and keep changing (nothing real is
    /// captured). Skipped on a PC without a card encoder or Windows' decoder.
    #[cfg(windows)]
    #[test]
    fn camera_pictures_decode_back() {
        let _card = crate::encode::card_test_lock();
        if !h264_available() {
            eprintln!("skipped: no H.264 decoder in Windows here");
            return;
        }
        let req = camera_request(Codec::H264);
        let Ok(mut maker) = make::open_in_memory(&CAMERA, Codec::H264, &req, Quality::default())
        else {
            eprintln!("skipped: no graphics card encoder here");
            return;
        };
        if maker.info().codec != Codec::H264 || !maker.info().hardware {
            eprintln!("skipped: no graphics card encoder here");
            return;
        }
        // The usual decoder (the graphics card's where it opens) and the processor fallback,
        // fed the same pictures.
        let mut decs = [
            H264Decoder::new().unwrap(),
            H264Decoder::on_processor().unwrap(),
        ];
        eprintln!(
            "decoding on the graphics card: {}",
            decs[0].on_graphics_card()
        );
        assert!(!decs[1].on_graphics_card());
        let mut sums = [Vec::new(), Vec::new()];
        for i in 0..40 {
            let next = maker
                .next(std::time::Duration::from_millis(35), i == 0)
                .expect("a picture");
            let make::Next::Picture(made) = next else {
                continue;
            };
            for (dec, sums) in decs.iter_mut().zip(sums.iter_mut()) {
                if let Some(p) = dec.decode(&made.data).unwrap() {
                    assert_eq!((p.width, p.height), (1280, 720));
                    assert_eq!(p.stride, 1280);
                    assert_eq!(p.y.len(), 1280 * 720);
                    assert_eq!(p.uv.len(), 1280 * 360);
                    sums.push(p.y.iter().step_by(97).map(|&b| b as u64).sum::<u64>());
                }
            }
        }
        for (which, sums) in ["usual", "processor"].iter().zip(sums.iter_mut()) {
            assert!(
                sums.len() >= 6,
                "{which}: only {} pictures decoded",
                sums.len()
            );
            sums.dedup();
            assert!(sums.len() > 1, "{which}: the pictures don't change");
        }
    }

    /// Picture mode: the camera's test pictures as JPEG decode back at their size.
    #[cfg(windows)]
    #[test]
    fn camera_pictures_decode_back_as_jpeg() {
        let req = camera_request(Codec::Jpeg);
        let mut maker =
            make::open_in_memory(&CAMERA, Codec::Jpeg, &req, Quality::default()).expect("a maker");
        assert_eq!(maker.info().codec, Codec::Jpeg);
        let mut dec = JpegDecoder::new().unwrap();
        let mut sums = Vec::new();
        for _ in 0..12 {
            let next = maker
                .next(std::time::Duration::from_millis(35), false)
                .expect("a picture");
            let make::Next::Picture(made) = next else {
                continue;
            };
            let p = dec.decode(&made.data).unwrap();
            assert_eq!((p.width, p.height, p.stride), (1280, 720, 1280 * 4));
            assert_eq!(p.data.len(), 1280 * 720 * 4);
            // Not a black or empty picture.
            assert!(p.data.iter().step_by(4).any(|&b| b > 40));
            sums.push(p.data.iter().step_by(101).map(|&b| b as u64).sum::<u64>());
        }
        assert!(sums.len() >= 4, "only {} pictures decoded", sums.len());
        sums.dedup();
        assert!(sums.len() > 1, "the pictures don't change");
    }

    #[cfg(windows)]
    #[test]
    fn junk_is_an_error_or_nothing_never_a_crash() {
        if h264_available() {
            let mut dec = H264Decoder::new().unwrap();
            for junk in [&[][..], &[0, 0, 0, 1, 0x65, 1, 2, 3][..], &[0xff; 64][..]] {
                let _ = dec.decode(junk);
            }
        }
        let mut jpeg = JpegDecoder::new().unwrap();
        for junk in [
            &[][..],
            &[0xff, 0xd8, 0xff, 0xe0, 0, 0][..],
            &[0x42; 300][..],
        ] {
            assert!(jpeg.decode(junk).is_err());
        }
    }

    /// A 1080p surface is coded 1088 rows high: the UV plane starts after all of them, and
    /// only the picture's 1080 rows come out.
    #[cfg(windows)]
    #[test]
    fn a_taller_surface_is_cropped_to_the_picture() {
        let (w, rows, pitch) = (8usize, 6usize, 16usize);
        let mut surface = vec![0u8; pitch * rows * 3 / 2];
        for r in 0..rows {
            surface[r * pitch..r * pitch + w].fill(10 + r as u8);
        }
        for r in 0..rows / 2 {
            let at = pitch * rows + r * pitch;
            surface[at..at + w].fill(100 + r as u8);
        }
        let mut out = Nv12::default();
        win::pack(&surface, pitch, rows, (0, 0, w, 4), &mut out).unwrap();
        assert_eq!((out.width, out.height, out.stride), (8, 4, 8));
        assert_eq!(out.y, [[10u8; 8], [11; 8], [12; 8], [13; 8]].concat());
        assert_eq!(out.uv, [[100u8; 8], [101; 8]].concat());
        // A surface too short for its size is refused, never read past.
        assert!(
            win::pack(
                &surface[..pitch * rows],
                pitch,
                rows,
                (0, 0, w, 4),
                &mut out
            )
            .is_err()
        );
        assert!(win::pack(&surface, pitch, rows, (0, 0, w, 7), &mut out).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn elsewhere_both_decoders_say_no() {
        assert!(!h264_available());
        assert!(H264Decoder::new().is_err());
        assert!(JpegDecoder::new().is_err());
    }
}
