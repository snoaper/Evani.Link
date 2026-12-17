//! The sharing computer's picture quality: "Best quality" (the default),
//! "Balanced" or "Low delay", in its Screens tab.
//!
//! The choice caps what this computer sends, whatever a viewer asks for: the
//! largest picture, the frame rate and the bitrate. With a hardware H.264 encoder
//! (NVIDIA, AMD or Intel, through Windows' Media Foundation) the screen goes out
//! at its own size up to 4K and 60 pictures a second; in picture mode (JPEG on the
//! processor, when the card has no encoder) at most 1920 x 1080 and 30 a second.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    /// Sharp text and smooth motion: the screen's own size, 60 a second, up to 40 Mbit/s.
    #[default]
    Best,
    /// Up to 2560 x 1440 at 60 a second and about half the bitrate.
    Balanced,
    /// Up to 1920 x 1080 at 60 a second and a small bitrate: each picture leaves sooner.
    LowDelay,
}

/// What a quality allows: the largest picture, pictures a second, bits a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
}

impl Quality {
    pub fn name(self) -> &'static str {
        match self {
            Quality::Best => "best",
            Quality::Balanced => "balanced",
            Quality::LowDelay => "low_delay",
        }
    }

    pub fn from_name(s: &str) -> Option<Quality> {
        match s.trim() {
            "best" => Some(Quality::Best),
            "balanced" => Some(Quality::Balanced),
            "low_delay" => Some(Quality::LowDelay),
            _ => None,
        }
    }

    /// The caps with a hardware encoder (`hardware`) or in picture mode.
    pub fn caps(self, hardware: bool) -> Caps {
        if !hardware {
            return Caps {
                max_width: 1920,
                max_height: 1080,
                max_fps: 30,
            };
        }
        let (max_width, max_height) = match self {
            Quality::Best => (3840, 2160),
            Quality::Balanced => (2560, 1440),
            Quality::LowDelay => (1920, 1080),
        };
        Caps {
            max_width,
            max_height,
            max_fps: 60,
        }
    }

    /// Bits a second for `width` x `height` at `fps` with a hardware encoder: bits
    /// per pixel per picture, within limits that suit a home network.
    pub fn bitrate(self, width: u32, height: u32, fps: u32) -> u32 {
        let (bpp, lo, hi) = match self {
            Quality::Best => (0.16, 8_000_000.0, 40_000_000.0),
            Quality::Balanced => (0.09, 5_000_000.0, 22_000_000.0),
            Quality::LowDelay => (0.05, 3_000_000.0, 10_000_000.0),
        };
        let b = width as f64 * height as f64 * fps.max(1) as f64 * bpp;
        b.clamp(lo, hi) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_is_the_default_and_names_round_trip() {
        assert_eq!(Quality::default(), Quality::Best);
        for q in [Quality::Best, Quality::Balanced, Quality::LowDelay] {
            assert_eq!(Quality::from_name(q.name()), Some(q));
        }
        assert_eq!(Quality::from_name("ultra"), None);
    }

    #[test]
    fn hardware_sends_the_whole_screen_at_60_picture_mode_stays_at_1080p30() {
        let b = Quality::Best.caps(true);
        assert_eq!((b.max_width, b.max_height, b.max_fps), (3840, 2160, 60));
        let s = Quality::Best.caps(false);
        assert_eq!((s.max_width, s.max_height, s.max_fps), (1920, 1080, 30));
        assert_eq!(Quality::LowDelay.caps(true).max_height, 1080);
    }

    #[test]
    fn bitrates_fit_a_home_network() {
        // A 2560 x 1600 laptop screen at 60 a second: about 39 Mbit/s at Best.
        let best = Quality::Best.bitrate(2560, 1600, 60);
        assert!((35_000_000..=40_000_000).contains(&best), "{best}");
        assert!(Quality::Balanced.bitrate(2560, 1440, 60) < best);
        assert!(Quality::LowDelay.bitrate(1920, 1080, 60) <= 10_000_000);
        assert_eq!(Quality::Best.bitrate(320, 180, 30), 8_000_000);
    }
}
