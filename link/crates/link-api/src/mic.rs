//! Microphone sharing in the local API (`/v1/mic`; `link/docs/API.md` section 12, 0.6.4).
//!
//! Both halves are in one answer:
//! - this PC's microphone: lent to the paired PCs "Allow peripherals" is on for, and the PC
//!   listening now, if any;
//! - other PCs' microphones here: the paired PCs on the home network that lend theirs to this
//!   PC, to listen to inside Evani.App (`GET /v1/mic/sources/{id}/stream`).
//!
//! The sound is 48 kHz mono, signed 16-bit little-endian, in 20 ms records, on the screen
//! stream's record framing. Call apps can select Evani.Link Microphone after setup.
//! The audio stays on the home network. Link never records it.

use serde::{Deserialize, Serialize};

use crate::screen::ScreenPeer;

/// The `Content-Type` of a microphone stream.
pub const MIC_STREAM_TYPE: &str = "application/x-evani-audio";

/// The record kind of a sound record (JSON records are kind 1, as in a screen stream).
pub const RECORD_AUDIO: u8 = 3;

/// Bytes of a sound record before the sound itself (kind byte included): kind, flags, seq,
/// pts_us, captured_unix_ms.
pub const AUDIO_HEADER_LEN: usize = 26;

/// Flags bit 0: sound was lost or dropped just before this record.
pub const AUDIO_FLAG_GAP: u8 = 1;

/// Local choices for call apps. Hardware IDs are never published to peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhysicalMic {
    pub id: String,
    pub name: String,
    pub system_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MicPreferences {
    /// None preserves the physical system input for grants made by older builds.
    #[serde(default)]
    pub input: Option<String>,
    /// Gate outgoing sound at its source, before it crosses the network.
    pub follow: bool,
    /// Also feed the chosen physical mic to local call apps on demand. Only
    /// set after an explicit choice on a computer with the native input.
    #[serde(default)]
    pub local: bool,
    /// Where the mouse is plugged in. None means this computer.
    #[serde(default)]
    pub mouse: Option<crate::DeviceId>,
    /// Paired computer used by this machine's Evani.Link Microphone.
    #[serde(default)]
    pub receive: Option<crate::DeviceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MicSetup {
    pub inputs: Vec<PhysicalMic>,
    pub preferences: MicPreferences,
    pub installed: bool,
    pub can_install: bool,
    pub live: bool,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfigureMic {
    /// Doesn't grant any peer permission to listen.
    Choose {
        input: String,
        follow: bool,
        mouse: Option<crate::DeviceId>,
    },
    /// Use one paired computer for calls here, or stop when source is null.
    Receive { source: Option<crate::DeviceId> },
}

/// A local audio output. IDs are local to the receiver and never advertised to peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioOutput {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListenRequest {
    pub output: String,
}

/// `GET /v1/mic` and `PUT /v1/mic` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicState {
    /// This PC's microphone is lent (to the paired PCs "Allow peripherals" is on for, and not
    /// stopped here).
    pub sharing: bool,
    /// The paired PC listening to this PC's microphone now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_use_by: Option<ScreenPeer>,
    /// This PC's microphone in a plain sentence.
    pub text: String,
    /// The paired PCs on the home network that lend this PC their microphone now.
    #[serde(default)]
    pub sources: Vec<ScreenPeer>,
}

impl MicState {
    /// This PC's half, with its plain sentence.
    pub fn new(sharing: bool, in_use_by: Option<ScreenPeer>) -> MicState {
        let text = match (sharing, &in_use_by) {
            (false, _) => "Off. Your other PC can't use this PC's microphone.".to_string(),
            (true, None) => {
                "On. Your other PC can listen to this microphone inside Evani on this network. A notice shows whenever it does."
                    .to_string()
            }
            (true, Some(p)) => format!("{} is listening to this microphone.", p.name),
        };
        MicState {
            sharing,
            in_use_by,
            text,
            sources: Vec::new(),
        }
    }
}

/// `PUT /v1/mic` body: `{"sharing": false}` is the lending PC's Stop; `true` lends it again
/// (only to the PCs "Allow peripherals" is on for).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MicRequest {
    pub sharing: bool,
}

/// A sound record: 4-byte big-endian length, then kind 3, flags, seq, pts_us and
/// captured_unix_ms (big-endian), then the samples (s16le at 48 kHz, mono for a microphone or stereo for screen sound).
pub fn audio_record(
    gap: bool,
    seq: u64,
    pts_us: u64,
    captured_unix_ms: u64,
    pcm: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + AUDIO_HEADER_LEN + pcm.len());
    out.extend_from_slice(&((AUDIO_HEADER_LEN + pcm.len()) as u32).to_be_bytes());
    out.push(RECORD_AUDIO);
    out.push(if gap { AUDIO_FLAG_GAP } else { 0 });
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&pts_us.to_be_bytes());
    out.extend_from_slice(&captured_unix_ms.to_be_bytes());
    out.extend_from_slice(pcm);
    out
}

/// One sound record, read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioRecord {
    pub gap: bool,
    pub seq: u64,
    pub pts_us: u64,
    pub captured_unix_ms: u64,
    pub pcm: Vec<u8>,
}

/// Reads a record body (after its 4-byte length) that starts with [`RECORD_AUDIO`].
pub fn parse_audio(body: &[u8]) -> Option<AudioRecord> {
    if body.len() < AUDIO_HEADER_LEN || body[0] != RECORD_AUDIO {
        return None;
    }
    let u64_at = |i: usize| u64::from_be_bytes(body[i..i + 8].try_into().unwrap_or([0; 8]));
    Some(AudioRecord {
        gap: body[1] & AUDIO_FLAG_GAP != 0,
        seq: u64_at(2),
        pts_us: u64_at(10),
        captured_unix_ms: u64_at(18),
        pcm: body[AUDIO_HEADER_LEN..].to_vec(),
    })
}

/// One record of a microphone stream.
#[derive(Debug, Clone, PartialEq)]
pub enum MicRecord {
    /// `started`, `stalled`, `resumed` or `ended` (see API.md section 12).
    Json(serde_json::Value),
    Audio(AudioRecord),
    /// A record kind this client doesn't know (skip it).
    Other(u8),
}

/// Reads one record from the start of `buf`. `Ok(None)`: more bytes are needed. Returns the
/// record and how many bytes it used.
pub fn parse_mic_record(buf: &[u8]) -> Result<Option<(MicRecord, usize)>, String> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len == 0 || len > crate::screen::MAX_RECORD {
        return Err(format!("bad record length {len}"));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let body = &buf[4..4 + len];
    let rec = match body[0] {
        crate::screen::RECORD_JSON => MicRecord::Json(
            serde_json::from_slice(&body[1..]).map_err(|e| format!("bad JSON record: {e}"))?,
        ),
        RECORD_AUDIO => MicRecord::Audio(parse_audio(body).ok_or("short sound record")?),
        k => MicRecord::Other(k),
    };
    Ok(Some((rec, 4 + len)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DeviceId;

    #[test]
    fn a_stream_of_records_reads_back() {
        let mut buf = crate::screen::json_record(&serde_json::json!({"type": "started"}));
        buf.extend(audio_record(false, 1, 0, 5, &[1, 2, 3, 4]));
        buf.extend_from_slice(&[0, 0, 0, 2, 9, 9]);
        let (a, n) = parse_mic_record(&buf).unwrap().unwrap();
        assert!(matches!(a, MicRecord::Json(ref v) if v["type"] == "started"));
        let (b, m) = parse_mic_record(&buf[n..]).unwrap().unwrap();
        assert!(matches!(b, MicRecord::Audio(ref r) if r.seq == 1 && r.pcm == [1, 2, 3, 4]));
        let (c, _) = parse_mic_record(&buf[n + m..]).unwrap().unwrap();
        assert_eq!(c, MicRecord::Other(9));
        assert_eq!(parse_mic_record(&buf[..3]).unwrap(), None);
    }

    #[test]
    fn records_round_trip() {
        let pcm = vec![7u8; 1920];
        let r = audio_record(true, 9, 180_000, 1_763_200_000_123, &pcm);
        assert_eq!(r.len(), 4 + AUDIO_HEADER_LEN + 1920);
        let len = u32::from_be_bytes(r[..4].try_into().unwrap()) as usize;
        assert_eq!(len, r.len() - 4);
        let back = parse_audio(&r[4..]).unwrap();
        assert_eq!(
            back,
            AudioRecord {
                gap: true,
                seq: 9,
                pts_us: 180_000,
                captured_unix_ms: 1_763_200_000_123,
                pcm
            }
        );
        assert!(parse_audio(&[1, 0, 0]).is_none());
    }

    #[test]
    fn plain_sentences_and_shapes() {
        let omen = ScreenPeer {
            id: DeviceId::parse(&"a1".repeat(32)).unwrap(),
            name: "Omen".into(),
        };
        assert!(MicState::new(false, None).text.starts_with("Off."));
        assert_eq!(
            MicState::new(true, Some(omen.clone())).text,
            "Omen is listening to this microphone."
        );
        let mut s = MicState::new(true, None);
        s.sources = vec![omen];
        let back: MicState = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        let bad: Result<MicRequest, _> = serde_json::from_str(r#"{"sharing":true,"x":1}"#);
        assert!(bad.is_err());
    }
}
