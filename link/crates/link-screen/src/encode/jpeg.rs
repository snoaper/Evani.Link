//! JPEG: every picture stands alone, so any viewer can show any picture.

use jpeg_encoder::{ColorType, Encoder};

use super::{Encoded, STEPS, VideoEncoder};
use crate::capture::Frame;
use crate::proto::Codec;

const QUALITY: [u8; STEPS] = [80, 70, 60, 50, 40];

pub struct JpegEncoder {
    width: u32,
    height: u32,
    step: usize,
    packed: Vec<u8>,
}

impl JpegEncoder {
    pub fn new(width: u32, height: u32) -> JpegEncoder {
        JpegEncoder {
            width,
            height,
            step: 0,
            packed: Vec::new(),
        }
    }
}

impl VideoEncoder for JpegEncoder {
    fn codec(&self) -> Codec {
        Codec::Jpeg
    }

    fn codec_string(&self) -> String {
        String::new()
    }

    fn encode(&mut self, frame: &Frame) -> anyhow::Result<Option<Encoded>> {
        anyhow::ensure!(
            frame.width == self.width && frame.height == self.height,
            "picture size changed"
        );
        let (w, h) = (self.width as usize, self.height as usize);
        // The encoder wants rows without padding.
        let data: &[u8] = if frame.stride == w * 4 {
            &frame.data[..w * h * 4]
        } else {
            self.packed.clear();
            for y in 0..self.height {
                self.packed.extend_from_slice(frame.row(y));
            }
            &self.packed
        };
        let mut out = Vec::with_capacity(w * h / 4);
        let enc = Encoder::new(&mut out, QUALITY[self.step]);
        enc.encode(data, self.width as u16, self.height as u16, ColorType::Bgra)?;
        Ok(Some(Encoded {
            data: out,
            key: true,
        }))
    }

    fn force_key(&mut self) {}

    fn set_step(&mut self, step: usize) {
        self.step = step.min(STEPS - 1);
    }
}
