//! Screen sharing in the local API (`/v1/screen/...`; `link/docs/API.md` section 6).
//!
//! The shapes of "Share this screen", the list of paired computers sharing their
//! screen, and the binary picture stream (`application/x-evani-screen`) a web view
//! or Electron window can show with WebCodecs (H.264) or as images (JPEG).

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::types::DeviceId;

/// Content type of `GET /v1/screen/sources/{id}/stream`.
pub const SCREEN_STREAM_TYPE: &str = "application/x-evani-screen";

/// Record kinds in the picture stream.
pub const RECORD_JSON: u8 = 1;
pub const RECORD_PICTURE: u8 = 2;
/// Bytes of a picture record before the picture itself (kind byte included).
pub const PICTURE_HEADER_LEN: usize = 30;
/// Largest record a client should accept.
pub const MAX_RECORD: usize = 32 * 1024 * 1024;

/// A computer in the screen-sharing shapes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenPeer {
    pub id: DeviceId,
    pub name: String,
}

/// The picture quality this computer shares its screen at (the Screens tab).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenQuality {
    /// Sharp text and smooth motion: the whole screen at 60 a second (the default).
    #[default]
    Best,
    /// Up to 2560 x 1440 at about half the bitrate.
    Balanced,
    /// Up to 1920 x 1080 and a small bitrate: pictures leave sooner.
    LowDelay,
}

/// Local sender feedback. Absence of an entry means no active sound request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundStatus {
    Opening,
    Quiet,
    Sending,
    Unavailable,
}

/// `GET /v1/screen/share` and `PUT /v1/screen/share` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareState {
    /// Simple Home selections, relative to this computer. Absence preserves
    /// the independent Advanced controls on existing installations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_here: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microphone_here: Option<bool>,
    /// The live, saved peer has reported the complementary choices.
    #[serde(default)]
    pub audio_confirmed: bool,
    /// Named local-network connection explicitly remembered by this owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconnect_to: Option<ScreenPeer>,
    #[serde(default)]
    pub reconnect_screen: bool,
    #[serde(default)]
    pub reconnect_sound: bool,
    #[serde(default)]
    pub reconnect_speaker: bool,
    /// "Share this screen" is on. Always off when the agent starts.
    pub sharing: bool,
    /// Explicitly include speaker audio with this screen session.
    #[serde(default)]
    pub sound: bool,
    /// Independent speaker destination for this session, off at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_to: Option<ScreenPeer>,
    /// Keyed by the paired computer's local device ID. No samples or levels.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sound_status: std::collections::BTreeMap<String, SoundStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_to: Option<ScreenPeer>,
    /// The computers watching this screen now.
    pub watchers: Vec<ScreenPeer>,
    pub text: String,
    /// The picture quality (kept across restarts).
    #[serde(default)]
    pub quality: ScreenQuality,
    /// The graphics card's encoder this computer shares with, as "NVIDIA (…)", or
    /// `None`: it has none that works now, and sends pictures (picture mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// From 0.6.3: one short plain line for this computer's card while it shares in
    /// picture mode (no graphics card video encoder, or it stopped for a moment), such
    /// as "Using picture mode: this computer has no video chip support". Absent while the
    /// card's encoder is used, and from older agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture_mode: Option<String>,
}

impl ShareState {
    pub fn new(sharing: bool, watchers: Vec<ScreenPeer>) -> ShareState {
        let text = match (sharing, watchers.as_slice()) {
            (false, _) => "This screen isn't shared.".to_string(),
            (true, []) => {
                "Sharing this screen with your paired computers on this network.".to_string()
            }
            (true, [one]) => format!("{} is watching this screen.", one.name),
            (true, many) => format!("{} computers are watching this screen.", many.len()),
        };
        ShareState {
            output_here: None,
            microphone_here: None,
            audio_confirmed: false,
            sharing,
            reconnect_to: None,
            reconnect_screen: false,
            reconnect_sound: false,
            reconnect_speaker: false,
            sound: false,
            sound_to: None,
            sound_status: Default::default(),
            screen_to: None,
            watchers,
            text,
            quality: ScreenQuality::default(),
            encoder: None,
            picture_mode: None,
        }
    }

    /// The same, with the quality and the encoder in use.
    pub fn with_quality(mut self, quality: ScreenQuality, encoder: Option<String>) -> ShareState {
        self.quality = quality;
        self.encoder = encoder;
        self
    }

    /// The same, with the picture-mode line (`None`: the card's encoder is used).
    pub fn with_picture_mode(mut self, line: Option<String>) -> ShareState {
        self.picture_mode = line;
        self
    }
}

/// `PUT /v1/screen/share` body. `quality`, when given, also sets the picture
/// quality (watchers' pictures restart at the new quality).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareRequest {
    /// Only a named, direct home share may be remembered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconnect: Option<bool>,
    /// Home starts a narrow picture share. Omit to keep the current scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DeviceId>,
    pub sharing: bool,
    /// Omit for a picture-only start or an unchanged running session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<ScreenQuality>,
}

/// A named paired computer may play this PC's sound without its picture.
/// `null` stops this grant and never changes screen sharing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeakerRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<HomeAudioChoice>,
    pub to: Option<DeviceId>,
    /// A temporary route following the physical mouse never changes the
    /// owner's separate, remembered speaker selection.
    #[serde(default)]
    pub temporary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAudioChoice {
    pub peer: DeviceId,
    pub device: HomeAudioDevice,
    /// true selects this computer, false selects the named peer.
    pub here: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeAudioDevice {
    Output,
    Microphone,
}

/// One paired computer that shares its screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSource {
    pub peer: ScreenPeer,
    /// Its screen's size in pixels (0 when it didn't say).
    pub width: u32,
    pub height: u32,
    /// Encodings it can send, best first: `h264`, `jpeg`.
    pub codecs: Vec<String>,
    /// "Omen 16 · 1920 × 1080".
    pub text: String,
}

impl ScreenSource {
    pub fn new(peer: ScreenPeer, width: u32, height: u32, codecs: Vec<String>) -> ScreenSource {
        let text = if width > 0 && height > 0 {
            format!("{} \u{b7} {width} \u{d7} {height}", peer.name)
        } else {
            peer.name.clone()
        };
        ScreenSource {
            peer,
            width,
            height,
            codecs,
            text,
        }
    }
}

/// `GET /v1/screen/sources` answer, and the `screen_sources` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSources {
    /// Paired computers sharing their screen now.
    pub sources: Vec<ScreenSource>,
    /// How many linked computers on this network were asked.
    pub looked_at: u32,
    pub checked_unix_ms: u64,
    pub text: String,
}

/// What the panel says when no computer shares its screen.
pub const NO_SOURCES_TEXT: &str = "No Evani PC is sharing its screen right now. Open Evani on the \
     other PC and turn on Share this screen, then press Look again.";

impl ScreenSources {
    pub fn new(sources: Vec<ScreenSource>, looked_at: u32, checked_unix_ms: u64) -> ScreenSources {
        let text = match sources.len() {
            0 => NO_SOURCES_TEXT.to_string(),
            1 => format!("{} is sharing its screen.", sources[0].peer.name),
            n => format!("{n} computers are sharing their screens."),
        };
        ScreenSources {
            sources,
            looked_at,
            checked_unix_ms,
            text,
        }
    }
}

/// `POST /v1/screen/sources/{id}/key` answer: the sharing computer was asked for a
/// key picture (it comes on the stream, as a picture record with the key flag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyAsked {
    pub asked: bool,
}

/// The query of `GET /v1/screen/sources/{id}/stream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamQuery {
    /// Encodings the viewer can show, best first (`codec=h264,jpeg`).
    pub codecs: Vec<String>,
    pub max_fps: u32,
    pub max_width: u32,
    pub max_height: u32,
}

impl Default for StreamQuery {
    fn default() -> Self {
        StreamQuery {
            codecs: vec!["h264".into(), "jpeg".into()],
            max_fps: 30,
            max_width: 1920,
            max_height: 1080,
        }
    }
}

impl StreamQuery {
    /// Reads `codec`, `max_fps`, `max_width` and `max_height` from a query string.
    pub fn parse(query: Option<&str>) -> Result<StreamQuery, ApiError> {
        let mut q = StreamQuery::default();
        for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let num = |lo: u32, hi: u32| -> Result<u32, ApiError> {
                v.parse::<u32>()
                    .ok()
                    .filter(|n| (lo..=hi).contains(n))
                    .ok_or_else(|| {
                        ApiError::bad_request(format!(
                            "\"{k}\" must be a whole number from {lo} to {hi}."
                        ))
                    })
            };
            match k {
                "codec" => {
                    let list: Vec<String> = v
                        .split([',', '+', ' '])
                        .map(|c| c.trim().to_ascii_lowercase())
                        .filter(|c| !c.is_empty())
                        .collect();
                    if list.is_empty() || list.iter().any(|c| c != "h264" && c != "jpeg") {
                        return Err(ApiError::bad_request(
                            "\"codec\" must be h264, jpeg or both (h264,jpeg).",
                        ));
                    }
                    q.codecs = list;
                }
                "max_fps" => q.max_fps = num(1, 60)?,
                "max_width" => q.max_width = num(160, 7680)?,
                "max_height" => q.max_height = num(120, 4320)?,
                _ => {}
            }
        }
        Ok(q)
    }

    /// The query string for these values.
    pub fn to_query(&self) -> String {
        format!(
            "codec={}&max_fps={}&max_width={}&max_height={}",
            self.codecs.join(","),
            self.max_fps,
            self.max_width,
            self.max_height
        )
    }
}

/// One picture's details in the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureHeader {
    /// A key picture: a decoder can start here (always true for JPEG).
    pub key: bool,
    pub width: u16,
    pub height: u16,
    /// Always going up. On the link's own stream there is never a gap; on a screen
    /// connection (0.4.0 on) a gap means pictures were given up on the way, and the
    /// picture after a gap is a key picture.
    pub seq: u64,
    /// Microseconds since the first picture (use as the WebCodecs timestamp).
    pub pts_us: u64,
    /// Unix milliseconds on the sharing computer's clock when the screen was captured.
    pub captured_unix_ms: u64,
}

/// One record of the picture stream.
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenRecord {
    /// `started` or `ended` (see API.md).
    Json(serde_json::Value),
    Picture(PictureHeader, Vec<u8>),
}

/// A JSON record: 4-byte big-endian length, kind 1, the JSON text.
pub fn json_record(value: &serde_json::Value) -> Vec<u8> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut out = Vec::with_capacity(5 + body.len());
    out.extend_from_slice(&((body.len() + 1) as u32).to_be_bytes());
    out.push(RECORD_JSON);
    out.extend_from_slice(&body);
    out
}

/// A picture record: 4-byte big-endian length, then the 30-byte header (kind 2,
/// flags, width, height, seq, pts_us, captured_unix_ms; big-endian) and the picture.
pub fn picture_record(h: &PictureHeader, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + PICTURE_HEADER_LEN + data.len());
    out.extend_from_slice(&((PICTURE_HEADER_LEN + data.len()) as u32).to_be_bytes());
    out.push(RECORD_PICTURE);
    out.push(u8::from(h.key));
    out.extend_from_slice(&h.width.to_be_bytes());
    out.extend_from_slice(&h.height.to_be_bytes());
    out.extend_from_slice(&h.seq.to_be_bytes());
    out.extend_from_slice(&h.pts_us.to_be_bytes());
    out.extend_from_slice(&h.captured_unix_ms.to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// Reads one record from the start of `buf`. `Ok(None)`: more bytes are needed.
/// Returns the record and how many bytes it used.
pub fn parse_record(buf: &[u8]) -> Result<Option<(ScreenRecord, usize)>, String> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len == 0 || len > MAX_RECORD {
        return Err(format!("bad record length {len}"));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let body = &buf[4..4 + len];
    let rec = match body[0] {
        RECORD_JSON => ScreenRecord::Json(
            serde_json::from_slice(&body[1..]).map_err(|e| format!("bad JSON record: {e}"))?,
        ),
        RECORD_PICTURE => {
            if body.len() < PICTURE_HEADER_LEN {
                return Err("short picture record".into());
            }
            let u64_at = |i: usize| {
                let mut b = [0u8; 8];
                b.copy_from_slice(&body[i..i + 8]);
                u64::from_be_bytes(b)
            };
            let h = PictureHeader {
                key: body[1] & 1 == 1,
                width: u16::from_be_bytes([body[2], body[3]]),
                height: u16::from_be_bytes([body[4], body[5]]),
                seq: u64_at(6),
                pts_us: u64_at(14),
                captured_unix_ms: u64_at(22),
            };
            ScreenRecord::Picture(h, body[PICTURE_HEADER_LEN..].to_vec())
        }
        k => return Err(format!("unknown record kind {k}")),
    };
    Ok(Some((rec, 4 + len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip() {
        let h = PictureHeader {
            key: true,
            width: 1920,
            height: 1080,
            seq: 42,
            pts_us: 1_400_000,
            captured_unix_ms: 1_763_200_000_123,
        };
        let mut buf = picture_record(&h, b"picture");
        buf.extend(json_record(&serde_json::json!({"type": "ended"})));
        let (a, used) = parse_record(&buf).unwrap().unwrap();
        assert_eq!(a, ScreenRecord::Picture(h, b"picture".to_vec()));
        assert_eq!(used, 4 + PICTURE_HEADER_LEN + 7);
        let (b, _) = parse_record(&buf[used..]).unwrap().unwrap();
        assert_eq!(b, ScreenRecord::Json(serde_json::json!({"type": "ended"})));
        assert_eq!(parse_record(&buf[..10]).unwrap(), None);
    }

    #[test]
    fn stream_query() {
        assert_eq!(StreamQuery::parse(None).unwrap(), StreamQuery::default());
        let q = StreamQuery::parse(Some("codec=jpeg&max_fps=15&max_width=1280&max_height=720"))
            .unwrap();
        assert_eq!(q.codecs, vec!["jpeg"]);
        assert_eq!((q.max_fps, q.max_width, q.max_height), (15, 1280, 720));
        assert_eq!(StreamQuery::parse(Some(&q.to_query())).unwrap(), q);
        assert!(StreamQuery::parse(Some("codec=vp9")).is_err());
        assert!(StreamQuery::parse(Some("max_fps=0")).is_err());
    }

    #[test]
    fn plain_words() {
        let id = DeviceId::parse(&"a1".repeat(32)).unwrap();
        let p = ScreenPeer {
            id,
            name: "Omen 16".into(),
        };
        assert_eq!(
            ShareState::new(false, vec![]).text,
            "This screen isn't shared."
        );
        assert_eq!(
            ShareState::new(true, vec![p.clone()]).text,
            "Omen 16 is watching this screen."
        );
        assert_eq!(ScreenSources::new(vec![], 2, 0).text, NO_SOURCES_TEXT);
        assert!(NO_SOURCES_TEXT.contains("Open Evani on the other PC"));
        assert!(NO_SOURCES_TEXT.contains("Look again"));
        let s = ScreenSource::new(p, 1920, 1080, vec!["h264".into()]);
        assert_eq!(s.text, "Omen 16 \u{b7} 1920 \u{d7} 1080");
    }
}
