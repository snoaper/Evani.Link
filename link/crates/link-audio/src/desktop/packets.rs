//! Convert the playback endpoint's mix packets on the capture thread. Keep this
//! separate from COM so the Windows packet semantics can be tested on any host.
use super::{Event, Stereo, mpsc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Encoding {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Encoding {
    pub(super) fn from_bits(float: bool, bits: u16) -> Option<Self> {
        match (float, bits) {
            (false, 8) => Some(Self::U8),
            (false, 16) => Some(Self::I16),
            (false, 24) => Some(Self::I24),
            (false, 32) => Some(Self::I32),
            (true, 32) => Some(Self::F32),
            (true, 64) => Some(Self::F64),
            _ => None,
        }
    }

    fn width(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    // Only called on exact-width chunks. Packed 24-bit values use sign extension.
    fn decode(self, b: &[u8]) -> f32 {
        let v = match self {
            Self::U8 => (b[0] as f32 - 128.) / 128.,
            Self::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.,
            Self::I24 => i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 2147483648.,
            Self::I32 => i32::from_le_bytes(b.try_into().unwrap()) as f32 / 2147483648.,
            Self::F32 => f32::from_le_bytes(b.try_into().unwrap()),
            Self::F64 => f64::from_le_bytes(b.try_into().unwrap()) as f32,
        };
        if v.is_finite() { v } else { 0. }
    }
}

pub(super) struct Packets {
    encoding: Encoding,
    converter: Stereo,
    scratch: Vec<f32>,
}

impl Packets {
    pub(super) fn new(
        tx: mpsc::Sender<Event>,
        encoding: Encoding,
        channels: usize,
        rate: u32,
        stride: usize,
    ) -> Option<Self> {
        if !(1..=64).contains(&channels)
            || !(8000..=384000).contains(&rate)
            || stride != channels * encoding.width()
        {
            return None;
        }
        Some(Self {
            encoding,
            converter: Stereo::new(tx, channels, rate),
            scratch: Vec::new(),
        })
    }

    // None is an explicitly silent packet. Windows need not supply any buffer
    // for it. A discontinuity is a warning, not a lost endpoint. Never throw
    // away the good audio in that same packet.
    pub(super) fn push(&mut self, frames: usize, data: Option<&[u8]>, gap: bool) -> bool {
        if frames == 0 || frames > self.converter.rate as usize {
            return false;
        }
        let count = frames * self.converter.channels;
        self.scratch.clear();
        match data {
            None => self.scratch.resize(count, 0.),
            Some(bytes) => {
                let width = self.encoding.width();
                if bytes.len() != count * width {
                    return false;
                }
                self.scratch
                    .extend(bytes.chunks_exact(width).map(|p| self.encoding.decode(p)));
            }
        }
        if gap {
            self.converter.prev = None;
            self.converter.gap = true;
        }
        self.converter.push(&self.scratch, |s| s);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{RATE, sample};
    use link_screen::sound::{FRAMES, PCM_BYTES};

    #[test]
    fn loopback_startup_discontinuity_keeps_first_packet_and_stream() {
        let (tx, mut rx) = mpsc::channel(10);
        let mut packets = Packets::new(tx, Encoding::F32, 2, RATE, 8).unwrap();
        let data = [0.25f32.to_le_bytes(), (-0.5f32).to_le_bytes()]
            .concat()
            .repeat(FRAMES / 2);
        // Two 10 ms render periods per 20 ms network record.
        for i in 0..8 {
            assert!(packets.push(FRAMES / 2, Some(&data), i == 0 || i == 5));
        }
        for i in 0..4 {
            let Event::Samples { gap, pcm, .. } = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(gap, i == 0 || i == 2);
            assert_eq!(pcm.len(), PCM_BYTES);
            for f in pcm.as_chunks::<4>().0 {
                assert_eq!(&f[..2], &sample(0.25));
                assert_eq!(&f[2..], &sample(-0.5));
            }
        }
    }

    #[test]
    fn silent_flags_ignore_memory_and_following_sound_resumes() {
        let (tx, mut rx) = mpsc::channel(4);
        let mut p = Packets::new(tx, Encoding::I16, 1, RATE, 2).unwrap();
        for silent in [false, true, false] {
            let d = 8192i16.to_le_bytes().repeat(FRAMES);
            assert!(p.push(FRAMES, (!silent).then_some(d.as_slice()), false));
            let Event::Samples { pcm, .. } = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(pcm.iter().all(|v| *v == 0), silent);
            assert_eq!(&pcm[..2], &pcm[2..4]);
        }
    }

    #[test]
    fn endpoint_formats_reject_misalignment_and_handle_integer_signs() {
        for (float, bits, b) in [
            (false, 8, vec![64]),
            (false, 16, vec![0, 192]),
            (false, 24, vec![0, 0, 192]),
            (false, 32, vec![0, 0, 0, 192]),
            (true, 32, (-0.5f32).to_le_bytes().to_vec()),
            (true, 64, (-0.5f64).to_le_bytes().to_vec()),
        ] {
            let fmt = Encoding::from_bits(float, bits).unwrap();
            assert_eq!(fmt.decode(&b), -0.5);
            assert_eq!(fmt.width(), b.len());
        }
        assert_eq!(Encoding::F32.decode(&f32::NAN.to_le_bytes()), 0.);
        assert!(Encoding::from_bits(true, 24).is_none());
        let (tx, _) = mpsc::channel(1);
        assert!(Packets::new(tx.clone(), Encoding::F32, 2, RATE, 4).is_none());
        let mut p = Packets::new(tx, Encoding::F32, 2, RATE, 8).unwrap();
        assert!(!p.push(3, Some(&[0; 23]), false));
        assert!(!p.push(usize::MAX, None, false));
    }
}
