//! Messages on the link, protocol 1: the spike's wire format, byte for byte (copied from
//! `spike/connection-test/src/wire.rs`). The `diag` commands and the M1 interop test use it;
//! the product speaks protocol 2 ([`crate::msg`]).
//!
//! Each message is a 4-byte big-endian length followed by a postcard-encoded
//! body. Bodies over [`MAX_FRAME`] are refused before anything is allocated.

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest control message accepted. Control messages are tiny; file bytes
/// travel on their own stream, never inside a message.
pub const MAX_FRAME: usize = 64 * 1024;

/// First message each side sends once the path check has passed (SPEC 3.1 step 4).
/// The account proof, Premium claim and open-to-jobs state of the full spec are
/// left out of the spike.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub app_version: String,
    pub os: String,
    pub arch: String,
    pub device_name: String,
}

impl Hello {
    /// Hello for this computer, with the given app version.
    pub fn local(app_version: &str, device_name: &str) -> Self {
        Self {
            protocol: crate::v1::PROTOCOL_VERSION,
            app_version: app_version.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            device_name: device_name.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Msg {
    Hello(Hello),
    /// What is about to be sent: one file, its size and its BLAKE3 hash.
    TransferManifest {
        name: String,
        size: u64,
        blake3: [u8; 32],
    },
    /// The receiver's verdict, with the hash it computed itself.
    TransferComplete {
        ok: bool,
        size: u64,
        blake3: [u8; 32],
    },
    /// Closing, with a reason.
    Goodbye {
        reason: String,
    },
    // Pairing messages (`crate::pairing`). New variants go last, so the
    // numbers postcard gives the ones above stay the same.
    /// Pairing step 1: versions only, nothing about the computer yet.
    PairVersion {
        protocol: u32,
        app_version: String,
    },
    /// Pairing step 2: this side's SPAKE2 message.
    PairKey {
        spake2: Vec<u8>,
    },
    /// Pairing step 3: proof that this side derived the same key from the code.
    PairConfirm {
        mac: [u8; 32],
    },
    /// Pairing step 5: this side has saved the other one in its list.
    PairDone,
}

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &Msg) -> anyhow::Result<()> {
    let body = postcard::to_allocvec(msg)?;
    anyhow::ensure!(body.len() <= MAX_FRAME, "message too large");
    let len = u32::try_from(body.len())?;
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> anyhow::Result<Msg> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    anyhow::ensure!(len <= MAX_FRAME, "message too large ({len} bytes)");
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body)?)
}

/// Outcome of comparing the two `Hello` messages (SPEC 3.1 step 7, 3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionCheck {
    Same,
    /// Message protocol differs: the two builds cannot talk at all.
    ProtocolMismatch {
        ours: u32,
        theirs: u32,
    },
    /// App versions differ: refuse, as the spec's same-version rule asks.
    AppMismatch {
        ours: String,
        theirs: String,
    },
}

pub fn check_versions(ours: &Hello, theirs: &Hello) -> VersionCheck {
    compare_versions(
        (ours.protocol, &ours.app_version),
        (theirs.protocol, &theirs.app_version),
    )
}

/// The same check from bare (protocol, app version) pairs, for pairing, where
/// versions are compared before anything else about the computer is sent.
pub fn compare_versions(ours: (u32, &str), theirs: (u32, &str)) -> VersionCheck {
    if ours.0 != theirs.0 {
        return VersionCheck::ProtocolMismatch {
            ours: ours.0,
            theirs: theirs.0,
        };
    }
    if ours.1 != theirs.1 {
        return VersionCheck::AppMismatch {
            ours: ours.1.to_string(),
            theirs: theirs.1.to_string(),
        };
    }
    VersionCheck::Same
}

impl VersionCheck {
    /// Plain words for the person at this computer. `None` when versions match.
    pub fn message(&self, other_name: &str) -> Option<String> {
        match self {
            VersionCheck::Same => None,
            VersionCheck::AppMismatch { ours, theirs } => Some(format!(
                "Not connected: this computer runs Evani.Link {ours} and {other_name} runs {theirs}. \
                 Both computers must run the same version. Update the older one, then try again."
            )),
            VersionCheck::ProtocolMismatch { ours, theirs } => Some(format!(
                "Not connected: this computer speaks link protocol {ours} and {other_name} speaks {theirs}. \
                 Both computers must run the same version of Evani.Link."
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_round_trip() {
        let msgs = vec![
            Msg::Hello(Hello::local("1.2.3", "Omen 16")),
            Msg::TransferManifest {
                name: "test.bin".into(),
                size: 8 << 20,
                blake3: [9; 32],
            },
            Msg::TransferComplete {
                ok: true,
                size: 8 << 20,
                blake3: [9; 32],
            },
            Msg::Goodbye {
                reason: "done".into(),
            },
        ];
        let mut buf = Vec::new();
        for m in &msgs {
            write_msg(&mut buf, m).await.unwrap();
        }
        let mut r = &buf[..];
        for m in &msgs {
            assert_eq!(&read_msg(&mut r).await.unwrap(), m);
        }
    }

    #[tokio::test]
    async fn pairing_messages_round_trip_after_the_old_ones() {
        let msgs = vec![
            Msg::PairVersion {
                protocol: 1,
                app_version: "0.1.0".into(),
            },
            Msg::PairKey {
                spake2: vec![7; 33],
            },
            Msg::PairConfirm { mac: [3; 32] },
            Msg::PairDone,
        ];
        let mut buf = Vec::new();
        for m in &msgs {
            write_msg(&mut buf, m).await.unwrap();
        }
        let mut r = &buf[..];
        for m in &msgs {
            assert_eq!(&read_msg(&mut r).await.unwrap(), m);
        }
        // The existing messages keep their numbers on the wire: Hello is still 0.
        let hello = postcard::to_allocvec(&Msg::Hello(Hello::local("1", "A"))).unwrap();
        assert_eq!(hello[0], 0);
        assert_eq!(
            compare_versions((1, "0.1.0"), (1, "0.2.0")),
            VersionCheck::AppMismatch {
                ours: "0.1.0".into(),
                theirs: "0.2.0".into()
            }
        );
    }

    #[tokio::test]
    async fn refuses_oversized_frame() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&((MAX_FRAME as u32) + 1).to_be_bytes());
        let mut r = &buf[..];
        let err = read_msg(&mut r).await.unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn same_version_passes() {
        let a = Hello::local("0.1.0", "A");
        let b = Hello::local("0.1.0", "B");
        assert_eq!(check_versions(&a, &b), VersionCheck::Same);
        assert_eq!(check_versions(&a, &b).message("B"), None);
    }

    #[test]
    fn different_version_refuses_in_plain_words() {
        let a = Hello::local("0.1.0", "A");
        let b = Hello::local("0.2.0", "B");
        let c = check_versions(&a, &b);
        assert!(matches!(c, VersionCheck::AppMismatch { .. }));
        let msg = c.message("the other computer").unwrap();
        assert!(msg.contains("0.1.0") && msg.contains("0.2.0"), "{msg}");
        assert!(msg.contains("must run the same version"), "{msg}");
    }

    #[test]
    fn protocol_mismatch_wins_over_app_version() {
        let a = Hello::local("0.1.0", "A");
        let mut b = Hello::local("0.2.0", "B");
        b.protocol = 99;
        assert!(matches!(
            check_versions(&a, &b),
            VersionCheck::ProtocolMismatch { .. }
        ));
    }
}
