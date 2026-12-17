//! App messages between two Evani.Apps (0.6.0, `link/docs/API.md` section 9).
//!
//! The sending computer opens one two-way stream ([`crate::StreamKind::App`]) per
//! delivery round and sends its queued messages one by one, oldest first, each as an
//! [`AppFrame::Msg`]; the receiving computer answers each with an [`AppFrame::Ack`]
//! once the message is on its disk (or why it can't take it now). Frames use
//! [`crate::write_frame`] with [`MAX_APP_FRAME`].
//!
//! Evani.Link never reads a body: it is an opaque UTF-8 string the app wrote.

use serde::{Deserialize, Serialize};

/// Largest body of one app message, in bytes.
pub const MAX_APP_BODY: usize = 262_144;

/// Largest frame on an app stream: one message with the largest body, its channel
/// and the numbers around it.
pub const MAX_APP_FRAME: usize = MAX_APP_BODY + 1024;

/// Longest channel name.
pub const MAX_CHANNEL_LEN: usize = 32;

/// True for a channel name of the form `[a-z0-9][a-z0-9._-]{0,31}` (never `.` or
/// `..` and never anything a file system reads as a path).
pub fn valid_channel(c: &str) -> bool {
    let b = c.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_CHANNEL_LEN
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|&x| x.is_ascii_lowercase() || x.is_ascii_digit() || matches!(x, b'.' | b'_' | b'-'))
        // A trailing dot or space is dropped by Windows, so "a." and "a" would clash.
        && !c.ends_with('.')
        && !reserved_on_windows(c)
}

/// Windows device names (`con`, `nul`, `com1` ...), also with an extension
/// (`nul.sync`): never a folder name there.
fn reserved_on_windows(c: &str) -> bool {
    let stem = c.split('.').next().unwrap_or(c);
    matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

/// One frame on an app stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppFrame {
    /// Sender to receiver: one message. `seq` is the sender's own number for this
    /// (receiver, channel), growing by one per message posted.
    Msg {
        channel: String,
        id: [u8; 16],
        seq: u64,
        sent_unix_ms: u64,
        body: String,
    },
    /// Receiver to sender: what became of the message with this `seq`.
    Ack { seq: u64, outcome: AppAck },
}

/// The receiver's answer to one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppAck {
    /// On the receiver's disk now.
    Stored,
    /// The receiver already holds (or held) this id: nothing changed.
    Duplicate,
    /// The receiver can't take it now (its inbox or disk is full, or it is taking
    /// messages too fast): keep it and send it again later.
    Later,
    /// The receiver never takes it (a bad channel or body): drop it.
    Refused,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_names() {
        for ok in [
            "evani.sync",
            "a",
            "0",
            "a-b_c.d",
            &"a".repeat(32),
            "com",
            "console",
            "nulx",
        ] {
            assert!(valid_channel(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "-a",
            "_a",
            ".a",
            "A",
            "a/b",
            "a\\b",
            "a:b",
            "a b",
            "a.",
            "é",
            &"a".repeat(33),
            "con\0",
            "a..",
            "evani.sync/../x",
            "con",
            "nul.sync",
            "com1",
            "lpt9.x",
            "aux",
        ] {
            assert!(!valid_channel(bad), "{bad:?}");
        }
    }

    #[test]
    fn largest_message_fits_a_frame() {
        let f = AppFrame::Msg {
            channel: "a".repeat(MAX_CHANNEL_LEN),
            id: [0xff; 16],
            seq: u64::MAX,
            sent_unix_ms: u64::MAX,
            body: "\u{10FFFF}".repeat(MAX_APP_BODY / 4),
        };
        assert!(crate::frame::encode(&f, MAX_APP_FRAME).is_ok());
    }
}
