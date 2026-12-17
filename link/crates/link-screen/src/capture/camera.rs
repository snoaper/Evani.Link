//! This PC's camera, through Media Foundation, for "Let my other PC use this PC's camera".
//!
//! Opened only while a paired PC is watching (the picture thread opens it when a watch starts
//! and drops it when the watch ends), so the camera light is on for the shortest time. Never
//! one of Windows' virtual cameras (Evani.Link's own included): a PC can't loop its own picture.
//! Windows' camera privacy settings stay in charge: a refusal is reported in plain words
//! ([`super::CAMERA_BLOCKED`]), never worked around. Nothing is kept: each picture is handed to
//! the encoder and the next one replaces it.

use anyhow::{Context, anyhow};
use windows::{
    Win32::{
        Media::MediaFoundation::{
            IMF2DBuffer, IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSourceReader,
            MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_FRAME_RATE,
            MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
            MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
            MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFCreateAttributes,
            MFCreateMediaType, MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources,
            MFMediaType_Video, MFSTARTUP_FULL, MFShutdown, MFStartup, MFVideoFormat_RGB32,
        },
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::PWSTR,
};

use super::{CAMERA_BLOCKED, CAMERA_BUSY, Capturer, Frame};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// A camera Windows made up (a virtual camera): never shared.
pub(crate) fn is_virtual(name: &str, link: &str) -> bool {
    let l = link.to_ascii_lowercase();
    l.contains("vcamdevapi") || name.to_ascii_lowercase().contains("windows virtual camera")
}

/// The native size to ask for: 1280 x 720 if the camera has it, else the smallest above it,
/// else the largest below; a rate of at least 25 a second when there is one.
pub(crate) fn pick(modes: &[(u32, u32, f64)]) -> Option<usize> {
    let score = |&(w, h, fps): &(u32, u32, f64)| -> (u8, u8, i64) {
        let rate = u8::from(fps < 25.0);
        let (px, want) = (w as i64 * h as i64, 1280i64 * 720);
        if w == 1280 && h == 720 {
            (0, rate, 0)
        } else if px >= want {
            (1, rate, px - want)
        } else {
            (2, rate, want - px)
        }
    };
    (0..modes.len()).min_by_key(|&i| score(&modes[i]))
}

fn string(a: &IMFActivate, key: &windows::core::GUID) -> String {
    let mut p = PWSTR::null();
    let mut n = 0u32;
    // SAFETY: an attribute read; the string is freed with CoTaskMemFree.
    unsafe {
        if a.GetAllocatedString(key, &mut p, &mut n).is_err() || p.is_null() {
            return String::new();
        }
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn plain_error(e: &windows::core::Error) -> anyhow::Error {
    match e.code().0 as u32 {
        // E_ACCESSDENIED: Windows' camera privacy settings said no.
        0x8007_0005 => anyhow!("{CAMERA_BLOCKED}"),
        // The camera is held by another app (MF_E_HW_MFT_FAILED_START_STREAMING, sharing violation).
        0xC00D_3704 | 0x8007_0020 | 0xC00D_3EA3 => anyhow!("{CAMERA_BUSY}"),
        _ => anyhow!(
            "the camera couldn't be opened ({:#010x})",
            e.code().0 as u32
        ),
    }
}

pub struct CameraCapture {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    frame: Frame,
    com: bool,
}

// SAFETY: made, used and dropped on the capture thread only (it moves there once, before
// first use); Media Foundation was started multithreaded there.
unsafe impl Send for CameraCapture {}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        // SAFETY: the source is ours; stopping it turns the camera (and its light) off now.
        unsafe {
            let _ = self.source.Shutdown();
            let _ = MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

pub fn open() -> anyhow::Result<CameraCapture> {
    // SAFETY: COM and Media Foundation calls with checked results; ended in Drop (or below on
    // failure).
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        MFStartup(MF_VERSION, MFSTARTUP_FULL).context("Media Foundation didn't start")?;
        let r = open_inner();
        match r {
            Ok((reader, source, w, h)) => Ok(CameraCapture {
                reader,
                source,
                frame: Frame::new(w, h),
                com,
            }),
            Err(e) => {
                let _ = MFShutdown();
                if com {
                    CoUninitialize();
                }
                Err(e)
            }
        }
    }
}

unsafe fn open_inner() -> anyhow::Result<(IMFSourceReader, IMFMediaSource, u32, u32)> {
    // SAFETY: the caller started COM and Media Foundation; every result is checked.
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.context("no attributes")?;
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut list, &mut count)?;
        let devices: Vec<Option<IMFActivate>> =
            (0..count as usize).map(|i| (*list.add(i)).take()).collect();
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        let chosen = devices.into_iter().flatten().find(|a| {
            let (name, link) = (
                string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
                string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK),
            );
            !is_virtual(&name, &link)
        });
        let Some(act) = chosen else {
            anyhow::bail!("this PC has no camera");
        };
        let source: IMFMediaSource = act.ActivateObject().map_err(|e| plain_error(&e))?;
        let mut rattrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut rattrs, 1)?;
        let rattrs = rattrs.context("no attributes")?;
        rattrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = match MFCreateSourceReaderFromMediaSource(&source, &rattrs) {
            Ok(r) => r,
            Err(e) => {
                let _ = source.Shutdown();
                return Err(plain_error(&e));
            }
        };
        // The camera's own modes; the one nearest 1280 x 720.
        let mut natives: Vec<(IMFMediaType, (u32, u32, f64))> = Vec::new();
        for i in 0..256 {
            let Ok(t) = reader.GetNativeMediaType(STREAM, i) else {
                break;
            };
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let rate = t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
            let (w, h) = ((size >> 32) as u32, size as u32);
            let (num, den) = ((rate >> 32) as u32, (rate as u32).max(1));
            natives.push((t, (w, h, num as f64 / den as f64)));
        }
        let modes: Vec<(u32, u32, f64)> = natives.iter().map(|(_, m)| *m).collect();
        let Some(i) = pick(&modes) else {
            let _ = source.Shutdown();
            anyhow::bail!("the camera offers no picture size");
        };
        let (w, h, _) = modes[i];
        let set = reader.SetCurrentMediaType(STREAM, None, &natives[i].0);
        // Pictures as BGRA, converted by Windows (it decodes MJPEG cameras too).
        let out: IMFMediaType = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        if let Err(e) = set.and_then(|_| reader.SetCurrentMediaType(STREAM, None, &out)) {
            let _ = source.Shutdown();
            return Err(plain_error(&e));
        }
        reader.SetStreamSelection(STREAM, true)?;
        Ok((reader, source, w & !1, h & !1))
    }
}

impl Capturer for CameraCapture {
    fn method(&self) -> &'static str {
        "camera"
    }

    fn capture(&mut self) -> anyhow::Result<&Frame> {
        // SAFETY: Media Foundation calls on the capture thread; the buffer is unlocked below.
        unsafe {
            for _ in 0..60 {
                let mut flags = 0u32;
                let mut sample = None;
                self.reader
                    .ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
                    .map_err(|e| plain_error(&e))?;
                if flags
                    & (MF_SOURCE_READERF_ERROR.0 as u32 | MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)
                    != 0
                {
                    anyhow::bail!("{CAMERA_BUSY}");
                }
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer()?;
                let (w, h) = (self.frame.width as usize, self.frame.height as usize);
                if let Ok(b2) = windows::core::Interface::cast::<IMF2DBuffer>(&buf) {
                    let mut scan0 = std::ptr::null_mut();
                    let mut pitch = 0i32;
                    b2.Lock2D(&mut scan0, &mut pitch)?;
                    for y in 0..h {
                        let src = scan0.offset(y as isize * pitch as isize);
                        let row = std::slice::from_raw_parts(src, w * 4);
                        let dst = &mut self.frame.data
                            [y * self.frame.stride..y * self.frame.stride + w * 4];
                        dst.copy_from_slice(row);
                    }
                    let _ = b2.Unlock2D();
                } else {
                    let mut p = std::ptr::null_mut();
                    let mut len = 0u32;
                    buf.Lock(&mut p, None, Some(&mut len))?;
                    // RGB32 in one block is bottom-up.
                    let stride = w * 4;
                    if (len as usize) >= stride * h {
                        for y in 0..h {
                            let row =
                                std::slice::from_raw_parts(p.add((h - 1 - y) * stride), stride);
                            self.frame.data[y * self.frame.stride..y * self.frame.stride + stride]
                                .copy_from_slice(row);
                        }
                    }
                    let _ = buf.Unlock();
                }
                for px in self.frame.data.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
                return Ok(&self.frame);
            }
            anyhow::bail!("the camera sent no pictures")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_cameras_are_never_shared() {
        assert!(is_virtual(
            "Desk camera Windows Virtual Camera",
            r"\\?\SWD#VCAMDEVAPI#..."
        ));
        assert!(is_virtual("Anything", r"\\?\swd#vcamdevapi#x"));
        assert!(!is_virtual(
            "Integrated Camera",
            r"\\?\USB#VID_04F2&PID_B6DD#..."
        ));
    }

    #[test]
    fn the_mode_nearest_720p_is_picked() {
        let m = [
            (640, 480, 30.0),
            (1920, 1080, 30.0),
            (1280, 720, 15.0),
            (1280, 720, 30.0),
        ];
        assert_eq!(pick(&m), Some(3));
        let m = [(640, 480, 30.0), (1920, 1080, 30.0), (2560, 1440, 30.0)];
        assert_eq!(pick(&m), Some(1));
        let m = [(320, 240, 30.0), (640, 480, 30.0)];
        assert_eq!(pick(&m), Some(1));
        assert_eq!(pick(&[]), None);
    }
}
