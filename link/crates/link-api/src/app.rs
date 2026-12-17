//! App messages and app files between two Evani.Apps (0.6.0; `link/docs/API.md`
//! section 9, Evani.App's "Sync with…").
//!
//! Evani.Link carries these for the app and never reads them: a message body is an
//! opaque UTF-8 string, a file is a plain file the app put in its `out` folder. The
//! receiving agent stamps `from` with the pinned key of the link the data came in
//! on; nothing the sender writes names a computer or a path.
//!
//! Every request here is checked by its `validate()` before the agent sees it:
//! channel names, IDs and file names come from a strict allow-list, sizes from fixed
//! limits.

use serde::{Deserialize, Serialize};

use crate::error::{ApiError, ErrorKind};
use crate::types::{AppId, DeviceId, Sha256Hex};

pub use link_proto::app::{MAX_APP_BODY, MAX_CHANNEL_LEN, valid_channel};

/// Largest JSON-escaped size of one body: a body of quotes or line breaks doubles
/// when written into JSON; one with other control characters grows six times, so it
/// is refused. This keeps one message always inside a `GET` answer.
pub const MAX_APP_BODY_JSON: usize = 2 * MAX_APP_BODY;
/// Messages waiting in the outbox for one (computer, channel).
pub const MAX_OUTBOX_MESSAGES: usize = 4096;
/// Bytes of bodies waiting in the outbox for one (computer, channel).
pub const MAX_OUTBOX_BYTES: u64 = 64 << 20;
/// Messages kept in one channel's inbox until the app acknowledges them.
pub const MAX_INBOX_MESSAGES: usize = 16_384;
/// Bytes of bodies kept in one channel's inbox.
pub const MAX_INBOX_BYTES: u64 = 256 << 20;
/// Bytes of message bodies on this computer, all channels together (in and out).
pub const MAX_MESSAGE_BYTES_TOTAL: u64 = 1 << 30;
/// Bytes of bodies in all inboxes together: what paired computers send can never
/// take more, so this computer's own app keeps at least 256 MiB to post with.
pub const MAX_INBOX_BYTES_TOTAL: u64 = 768 << 20;
/// Channels on this computer.
pub const MAX_CHANNELS: usize = 16;
/// An arriving message opens a new channel only while fewer than this many exist
/// (the rest are kept for this computer's own app).
pub const MAX_PEER_OPENED_CHANNELS: usize = 8;
/// Messages one channel's inbox takes while no app on this computer has read it
/// (0.6.2): an app reads a channel when it fetches, acknowledges or sends messages
/// on it. Until then a paired computer can't fill this disk with messages nothing
/// here reads; more are refused with [`NOT_READ_HERE`] and wait on the sending
/// computer (the sender is told `Later`).
pub const MAX_UNREAD_MESSAGES: usize = 64;
/// Bytes of bodies one such channel's inbox takes (with at most
/// [`MAX_PEER_OPENED_CHANNELS`] channels, 8 MiB in all).
pub const MAX_UNREAD_BYTES: u64 = 1 << 20;
/// The refusal code for a message past [`MAX_UNREAD_MESSAGES`] or
/// [`MAX_UNREAD_BYTES`] on a channel no app on this computer has read.
pub const NOT_READ_HERE: &str = "not_read_here";
/// `GET /v1/app/messages` requests held open with `wait_ms` at once; more answer at
/// once, as with `wait_ms=0`, so held requests never use up the pipe's connections.
pub const MAX_HELD_WAITS: usize = 8;
/// Message IDs remembered per (computer, channel) to drop repeats, at most (and
/// at most for the retention period).
pub const MAX_REMEMBERED_IDS: usize = 65_536;
/// `GET /v1/app/messages`: bodies in one answer stay under this (as JSON).
pub const MAX_PAGE_BYTES: usize = 768 << 10;
/// `GET /v1/app/messages`: most messages in one answer.
pub const MAX_PAGE_MESSAGES: u32 = 500;
/// `GET /v1/app/messages`: longest `wait_ms`; more counts as this.
pub const MAX_WAIT_MS: u64 = 25_000;
/// Largest app file.
pub const MAX_APP_FILE: u64 = 4 << 30;
/// Open expectations per channel.
pub const MAX_EXPECTATIONS: usize = 64;
/// Expected and received (not yet deleted) file bytes per channel.
pub const MAX_CHANNEL_FILE_BYTES: u64 = 16 << 30;
/// How long an expectation lasts.
pub const EXPECTATION_SECS: u64 = 24 * 3600;
/// Free disk kept beyond an app file or message (the transfer headroom).
pub const APP_HEADROOM_BYTES: u64 = 1 << 30;
/// Messages a second one paired computer may deliver here (sustained, and burst).
pub const INCOMING_PER_SEC: u32 = 100;
pub const INCOMING_BURST: u32 = 400;

fn channel_error() -> ApiError {
    ApiError::bad_request(
        "That isn't a valid channel name. Use 1 to 32 small letters, digits, '.', '_' or \
         '-', starting with a letter or digit (for example evani.sync).",
    )
}

/// Checks a channel name ([`valid_channel`]).
pub fn check_channel(c: &str) -> Result<(), ApiError> {
    if valid_channel(c) {
        Ok(())
    } else {
        Err(channel_error())
    }
}

/// True for a plain file name inside the `out` folder: no folder parts, no drive,
/// no stream, no device name, nothing hidden or relative.
pub fn valid_file_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0] != b'.'
        && b.iter()
            .all(|&x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'_' | b'-'))
        && !name.ends_with('.')
        && !name.contains("..")
        && valid_channel_like_stem(name)
}

/// Device names (`con`, `nul.txt` ...) are refused as file names too.
fn valid_channel_like_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    !reserved
}

fn too_large(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorKind::TooLarge, "too_large", message)
}

/// The other computer, as an answer names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPeer {
    pub id: DeviceId,
    pub name: String,
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// `POST /v1/app/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppMessageRequest {
    pub to: DeviceId,
    pub channel: String,
    pub id: AppId,
    pub body: String,
}

impl AppMessageRequest {
    pub fn validate(&self) -> Result<(), ApiError> {
        check_channel(&self.channel)?;
        if self.body.len() > MAX_APP_BODY {
            return Err(too_large(format!(
                "That message is {} bytes; one message may hold at most {MAX_APP_BODY} bytes. \
                 Send bigger things as an app file.",
                self.body.len()
            )));
        }
        let json = serde_json::to_string(&self.body)
            .map(|s| s.len())
            .unwrap_or(usize::MAX);
        if json > MAX_APP_BODY_JSON + 2 {
            return Err(too_large(
                "That message has too many control characters: written as JSON it would be \
                 more than twice its size. Escape them first.",
            ));
        }
        Ok(())
    }
}

/// Where a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppMessageState {
    /// The other computer has stored it.
    Delivered,
    /// Waiting in this computer's outbox; it goes by itself.
    Queued,
}

/// The answer to `POST /v1/app/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMessagePosted {
    pub id: AppId,
    pub to: AppPeer,
    pub state: AppMessageState,
    pub text: String,
}

/// `GET /v1/app/messages?channel=&after=&limit=&wait_ms=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMessagesQuery {
    pub channel: String,
    pub after: u64,
    pub limit: u32,
    pub wait_ms: u64,
}

impl AppMessagesQuery {
    /// Reads the query string. `channel` is required; `limit` is 1 to 500
    /// (default 100); `wait_ms` above 25,000 counts as 25,000.
    pub fn parse(query: Option<&str>) -> Result<Self, ApiError> {
        let mut channel = None;
        let mut q = AppMessagesQuery {
            channel: String::new(),
            after: 0,
            limit: 100,
            wait_ms: 0,
        };
        let num = |v: &str, what: &str| -> Result<u64, ApiError> {
            v.parse::<u64>()
                .map_err(|_| ApiError::bad_request(format!("\"{what}\" must be a whole number.")))
        };
        for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k {
                "channel" => channel = Some(v.to_string()),
                "after" if !v.is_empty() => q.after = num(v, "after")?,
                "limit" if !v.is_empty() => {
                    let l = num(v, "limit")?;
                    if !(1..=u64::from(MAX_PAGE_MESSAGES)).contains(&l) {
                        return Err(ApiError::bad_request(
                            "\"limit\" must be a whole number from 1 to 500.",
                        ));
                    }
                    q.limit = l as u32;
                }
                "wait_ms" if !v.is_empty() => q.wait_ms = num(v, "wait_ms")?.min(MAX_WAIT_MS),
                _ => {}
            }
        }
        q.channel = channel.ok_or_else(|| {
            ApiError::bad_request("Say which channel to read: add ?channel=evani.sync.")
        })?;
        check_channel(&q.channel)?;
        Ok(q)
    }

    /// The query string for this query (client side).
    pub fn to_query(&self) -> String {
        format!(
            "channel={}&after={}&limit={}&wait_ms={}",
            self.channel, self.after, self.limit, self.wait_ms
        )
    }
}

/// One message in this computer's inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMessage {
    /// This computer's own number for the channel: from 1, never reused.
    pub seq: u64,
    /// The pinned key of the link it came in on.
    pub from: AppPeer,
    pub channel: String,
    pub id: AppId,
    pub body: String,
    pub sent_unix_ms: u64,
    pub received_unix_ms: u64,
}

/// The answer to `GET /v1/app/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMessagePage {
    pub messages: Vec<AppMessage>,
    /// The largest `seq` in this answer, or `after` when it is empty.
    pub next: u64,
    /// More are waiting: ask again with `after=next`.
    pub more: bool,
}

/// `POST /v1/app/messages/ack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppAckRequest {
    pub channel: String,
    pub up_to: u64,
}

impl AppAckRequest {
    pub fn validate(&self) -> Result<(), ApiError> {
        check_channel(&self.channel)
    }
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// `PUT /v1/app/files/expected/{id}` (the receiving computer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppFileExpect {
    pub from: DeviceId,
    pub channel: String,
    pub size: u64,
    pub sha256: Sha256Hex,
}

impl AppFileExpect {
    pub fn validate(&self) -> Result<(), ApiError> {
        check_channel(&self.channel)?;
        if self.size > MAX_APP_FILE {
            return Err(too_large(
                "That file is bigger than 4 GiB, the most one app file may be.",
            ));
        }
        Ok(())
    }
}

/// The answer to `PUT /v1/app/files/expected/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppExpected {
    pub ok: bool,
    pub expires_unix: u64,
}

/// `POST /v1/app/files` (the sending computer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppFileRequest {
    pub to: DeviceId,
    pub channel: String,
    pub id: AppId,
    /// A plain file name inside `<settings folder>\app\<channel>\out\`.
    pub file: String,
    pub size: u64,
    pub sha256: Sha256Hex,
}

impl AppFileRequest {
    pub fn validate(&self) -> Result<(), ApiError> {
        check_channel(&self.channel)?;
        if !valid_file_name(&self.file) {
            return Err(ApiError::bad_request(
                "\"file\" must be a plain file name in the channel's out folder: letters, \
                 digits, '.', '_' or '-', no folders.",
            ));
        }
        if self.size > MAX_APP_FILE {
            return Err(too_large(
                "That file is bigger than 4 GiB, the most one app file may be.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppFileDirection {
    Sent,
    Received,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppFileState {
    Queued,
    Sending,
    Receiving,
    Done,
    Failed,
    Cancelled,
}

impl AppFileState {
    /// True once nothing more will happen to it.
    pub fn is_end(self) -> bool {
        matches!(
            self,
            AppFileState::Done | AppFileState::Failed | AppFileState::Cancelled
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppFailCode {
    NotExpected,
    NoSpace,
    SourceChanged,
    Checksum,
    Lost,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppFileFailed {
    pub code: AppFailCode,
    pub message: String,
}

/// One app file, sent or received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppFile {
    pub id: AppId,
    pub channel: String,
    pub direction: AppFileDirection,
    pub peer: AppPeer,
    pub size: u64,
    pub sha256: Sha256Hex,
    pub bytes_done: u64,
    pub state: AppFileState,
    pub state_text: String,
    /// Only on a received file that is `done`: where the agent put it.
    pub path: Option<String>,
    pub failed: Option<AppFileFailed>,
    pub created_unix: u64,
    pub updated_unix: u64,
}

/// `GET /v1/app/files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppFileList {
    pub files: Vec<AppFile>,
}

/// Reads `GET /v1/app/files?channel=` (the channel is optional).
pub fn parse_files_query(query: Option<&str>) -> Result<Option<String>, ApiError> {
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == "channel" && !v.is_empty() {
            check_channel(v)?;
            return Ok(Some(v.to_string()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev() -> DeviceId {
        DeviceId::from_bytes(&[0xa1; 32])
    }

    #[test]
    fn file_names_are_plain() {
        for ok in ["7b7b.bundle", "a", "snap-1_2.tar.zst", "con1.txt", "nul0"] {
            assert!(valid_file_name(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "..\\x",
            "a/b",
            "a\\b",
            "c:x",
            "c:",
            "a:b",
            ".hidden",
            "a.",
            "x..y",
            "con",
            "NUL.txt",
            "com1",
            "LPT9.log",
            "a b",
            "é",
            "a\0",
            "aux.bundle",
            &"a".repeat(129),
        ] {
            assert!(!valid_file_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn message_requests_are_checked() {
        let mut r = AppMessageRequest {
            to: dev(),
            channel: "evani.sync".into(),
            id: AppId::from_bytes(&[1; 16]),
            body: "x".repeat(MAX_APP_BODY),
        };
        r.validate().unwrap();
        r.body.push('x');
        assert_eq!(r.validate().unwrap_err().code, "too_large");
        r.body = "\"".repeat(MAX_APP_BODY);
        r.validate().unwrap();
        r.body = "\u{1}".repeat(MAX_APP_BODY / 2);
        assert_eq!(r.validate().unwrap_err().code, "too_large");
        r.body = String::new();
        r.channel = "../evil".into();
        assert_eq!(r.validate().unwrap_err().code, "bad_request");
        // Unknown fields and bad IDs are refused when the JSON is read.
        let extra = r#"{"to":"a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
            "channel":"evani.sync","id":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","body":"","from":"x"}"#;
        assert!(serde_json::from_str::<AppMessageRequest>(extra).is_err());
        let bad_id = r#"{"to":"a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
            "channel":"evani.sync","id":"../../../../etc/passwd0000000000","body":""}"#;
        assert!(serde_json::from_str::<AppMessageRequest>(bad_id).is_err());
    }

    #[test]
    fn message_queries() {
        let q = AppMessagesQuery::parse(Some("channel=evani.sync&after=5&limit=10&wait_ms=99999"))
            .unwrap();
        assert_eq!(
            (q.channel.as_str(), q.after, q.limit, q.wait_ms),
            ("evani.sync", 5, 10, MAX_WAIT_MS)
        );
        let d = AppMessagesQuery::parse(Some("channel=a")).unwrap();
        assert_eq!((d.after, d.limit, d.wait_ms), (0, 100, 0));
        assert!(AppMessagesQuery::parse(None).is_err());
        assert!(AppMessagesQuery::parse(Some("channel=A")).is_err());
        assert!(AppMessagesQuery::parse(Some("channel=a&limit=0")).is_err());
        assert!(AppMessagesQuery::parse(Some("channel=a&limit=501")).is_err());
        assert!(AppMessagesQuery::parse(Some("channel=a&after=-1")).is_err());
        assert!(AppMessagesQuery::parse(Some("channel=..%2F")).is_err());
        assert_eq!(AppMessagesQuery::parse(Some(&q.to_query())).unwrap(), q);
    }

    #[test]
    fn file_requests_are_checked() {
        let mut f = AppFileRequest {
            to: dev(),
            channel: "evani.sync".into(),
            id: AppId::from_bytes(&[7; 16]),
            file: "7b7b.bundle".into(),
            size: MAX_APP_FILE,
            sha256: Sha256Hex::from_bytes(&[9; 32]),
        };
        f.validate().unwrap();
        f.size += 1;
        assert_eq!(f.validate().unwrap_err().code, "too_large");
        f.size = 1;
        f.file = "..\\..\\api-token".into();
        assert_eq!(f.validate().unwrap_err().code, "bad_request");
        let e = AppFileExpect {
            from: dev(),
            channel: "evani.sync".into(),
            size: MAX_APP_FILE + 1,
            sha256: Sha256Hex::from_bytes(&[9; 32]),
        };
        assert_eq!(e.validate().unwrap_err().code, "too_large");
        assert_eq!(
            parse_files_query(Some("channel=evani.sync"))
                .unwrap()
                .as_deref(),
            Some("evani.sync")
        );
        assert_eq!(parse_files_query(None).unwrap(), None);
        assert!(parse_files_query(Some("channel=a/b")).is_err());
    }
}
