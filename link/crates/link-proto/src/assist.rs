//! One bounded interaction on an explicitly shared desktop. No shell, paths or programs.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Move(Point),
    Click {
        at: Point,
        right: bool,
        double: bool,
    },
    Drag {
        start: Point,
        end: Point,
    },
    Scroll {
        at: Point,
        steps: i16,
    },
    Keys {
        chord: Vec<u16>,
    },
    Text {
        strokes: Vec<(u16, bool)>,
    },
    Offer {
        id: [u8; 16],
        size: u64,
        digest: [u8; 32],
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

pub const CHANNEL: &str = "evani.codex";
pub const MAX_FILE: u64 = 512 * 1024 * 1024;
pub const MAX_TEXT: usize = 256;
