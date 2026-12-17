//! The messages on the pipe between the agent and the camera component. The C++ side is
//! `component/Feed.h`: keep the two the same.
//!
//! Every message is one 32-byte header (little-endian), checked field by field before anything
//! else is read; only a Frame carries bytes after it, and exactly 1280 x 720 NV12 of them.
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | magic `EVCM` |
//! | 4 | 2 | version (1) |
//! | 6 | 2 | kind |
//! | 8 | 4 | width |
//! | 12 | 4 | height |
//! | 16 | 4 | len (bytes that follow) |
//! | 20 | 4 | status |
//! | 24 | 8 | time (Unix microseconds; information only) |

/// The only picture size: 1280 x 720 at 30 a second.
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
pub const FPS: u32 = 30;
/// Bytes of one NV12 picture.
pub const FRAME_BYTES: usize = (WIDTH * HEIGHT * 3 / 2) as usize;
pub const HEADER_BYTES: usize = 32;
const MAGIC: u32 = 0x4D43_5645; // "EVCM"
const VERSION: u16 = 1;

/// What a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Agent to camera: a picture follows.
    Frame = 1,
    /// Agent to camera: what to show when there is no picture.
    Status = 2,
    /// Camera to agent: an app opened the camera.
    Start = 16,
    /// Camera to agent: the camera was closed.
    Stop = 17,
}

/// What the camera shows when no picture comes. The component draws each one itself; no text
/// travels on the pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Pictures follow.
    Live = 0,
    /// "NO SIGNAL": the other PC isn't sending (switched off there, or not linked).
    NoSignal = 1,
    /// "BLOCKED BY WINDOWS CAMERA PRIVACY": Windows' camera privacy setting on the other PC.
    Blocked = 2,
    /// "CAMERA IN USE ON THE OTHER PC".
    Busy = 3,
    /// "CAMERA SWITCHED OFF": the other PC's owner pressed Stop or switched sharing off.
    Off = 4,
}

impl Status {
    fn from_u32(v: u32) -> Option<Status> {
        Some(match v {
            0 => Status::Live,
            1 => Status::NoSignal,
            2 => Status::Blocked,
            3 => Status::Busy,
            4 => Status::Off,
            _ => return None,
        })
    }
}

/// One header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub len: u32,
    pub status: u32,
    pub time_us: u64,
}

impl Header {
    pub fn frame(time_us: u64) -> Header {
        Header {
            kind: Kind::Frame,
            width: WIDTH,
            height: HEIGHT,
            len: FRAME_BYTES as u32,
            status: Status::Live as u32,
            time_us,
        }
    }

    pub fn status(s: Status) -> Header {
        Header {
            kind: Kind::Status,
            width: 0,
            height: 0,
            len: 0,
            status: s as u32,
            time_us: 0,
        }
    }

    pub fn control(kind: Kind) -> Header {
        Header {
            kind,
            width: 0,
            height: 0,
            len: 0,
            status: 0,
            time_us: 0,
        }
    }

    pub fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut b = [0u8; HEADER_BYTES];
        b[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        b[4..6].copy_from_slice(&VERSION.to_le_bytes());
        b[6..8].copy_from_slice(&(self.kind as u16).to_le_bytes());
        b[8..12].copy_from_slice(&self.width.to_le_bytes());
        b[12..16].copy_from_slice(&self.height.to_le_bytes());
        b[16..20].copy_from_slice(&self.len.to_le_bytes());
        b[20..24].copy_from_slice(&self.status.to_le_bytes());
        b[24..32].copy_from_slice(&self.time_us.to_le_bytes());
        b
    }

    fn decode(b: &[u8; HEADER_BYTES]) -> Option<(u16, Header)> {
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        if u32_at(0) != MAGIC || u16::from_le_bytes([b[4], b[5]]) != VERSION {
            return None;
        }
        let kind = u16::from_le_bytes([b[6], b[7]]);
        let k = match kind {
            1 => Kind::Frame,
            2 => Kind::Status,
            16 => Kind::Start,
            17 => Kind::Stop,
            _ => return None,
        };
        let mut t = [0u8; 8];
        t.copy_from_slice(&b[24..32]);
        Some((
            kind,
            Header {
                kind: k,
                width: u32_at(8),
                height: u32_at(12),
                len: u32_at(16),
                status: u32_at(20),
                time_us: u64::from_le_bytes(t),
            },
        ))
    }

    /// A header the camera accepts from the agent (the same rules as `Feed.cpp` `HeaderValid`).
    pub fn from_agent(b: &[u8; HEADER_BYTES]) -> Option<Header> {
        let (_, h) = Header::decode(b)?;
        match h.kind {
            Kind::Frame
                if h.width == WIDTH && h.height == HEIGHT && h.len as usize == FRAME_BYTES =>
            {
                Some(h)
            }
            Kind::Status if h.len == 0 && Status::from_u32(h.status).is_some() => Some(h),
            _ => None,
        }
    }

    /// A header the agent accepts from the camera: Start or Stop, nothing after it.
    pub fn from_camera(b: &[u8; HEADER_BYTES]) -> Option<Kind> {
        let (_, h) = Header::decode(b)?;
        match h.kind {
            Kind::Start | Kind::Stop if h.len == 0 => Some(h.kind),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_statuses_pass_and_nothing_else() {
        let f = Header::frame(7).encode();
        assert_eq!(Header::from_agent(&f).unwrap().kind, Kind::Frame);
        for s in [
            Status::Live,
            Status::NoSignal,
            Status::Blocked,
            Status::Busy,
            Status::Off,
        ] {
            assert!(Header::from_agent(&Header::status(s).encode()).is_some());
        }
        // A wrong size, a wrong length, an unknown status, a wrong magic: refused.
        let mut h = Header::frame(0);
        h.width = 1920;
        assert!(Header::from_agent(&h.encode()).is_none());
        let mut h = Header::frame(0);
        h.len -= 1;
        assert!(Header::from_agent(&h.encode()).is_none());
        let mut h = Header::status(Status::Off);
        h.status = 99;
        assert!(Header::from_agent(&h.encode()).is_none());
        let mut h = Header::status(Status::Off);
        h.len = 4;
        assert!(Header::from_agent(&h.encode()).is_none());
        let mut b = Header::frame(0).encode();
        b[0] ^= 1;
        assert!(Header::from_agent(&b).is_none());
        let mut b = Header::frame(0).encode();
        b[4] = 2;
        assert!(Header::from_agent(&b).is_none());
        // The camera's own messages are not something the agent sends.
        assert!(Header::from_agent(&Header::control(Kind::Start).encode()).is_none());
    }

    #[test]
    fn the_camera_may_only_say_start_and_stop() {
        assert_eq!(
            Header::from_camera(&Header::control(Kind::Start).encode()),
            Some(Kind::Start)
        );
        assert_eq!(
            Header::from_camera(&Header::control(Kind::Stop).encode()),
            Some(Kind::Stop)
        );
        assert_eq!(Header::from_camera(&Header::frame(0).encode()), None);
        let mut h = Header::control(Kind::Start);
        h.len = 10;
        assert_eq!(Header::from_camera(&h.encode()), None);
    }

    #[test]
    fn the_layout_is_fixed() {
        let b = Header::frame(0x0102_0304_0506_0708).encode();
        assert_eq!(&b[0..4], b"EVCM");
        assert_eq!(&b[4..6], &[1, 0]);
        assert_eq!(&b[6..8], &[1, 0]);
        assert_eq!(u32::from_le_bytes(b[8..12].try_into().unwrap()), 1280);
        assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 1_382_400);
        assert_eq!(b[24], 0x08);
    }
}
