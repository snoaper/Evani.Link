//! The watching side: ask a paired computer whether it shares its screen, tell it
//! this one started or stopped sharing, and watch its screen.

use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use link_proto::{
    StreamKind,
    frame::{decode, encode, read_frame, write_frame},
};

use crate::proto::*;

/// How long a look at one computer may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The most a watch takes from its stream in one read.
const READ_AT_ONCE: usize = 256 * 1024;

async fn open(
    conn: &Connection,
    kind: StreamKind,
    first: &ScreenRequest,
) -> anyhow::Result<(SendStream, RecvStream)> {
    let (mut send, recv) = conn.open_bi().await?;
    let _ = send.set_priority(kind.priority());
    send.write_all(&[kind as u8]).await?;
    write_frame(&mut send, first, MAX_MSG).await?;
    Ok((send, recv))
}

/// The answer to "are you sharing?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeAnswer {
    Status(ShareStatus),
    Refused {
        reason: RefuseReason,
        message: String,
    },
}

/// Asks the other computer whether it shares its screen.
pub async fn probe(conn: &Connection) -> anyhow::Result<ProbeAnswer> {
    probe_on(conn, StreamKind::Screen).await
}

/// Asks the other computer whether it shares what `kind` carries: its screen
/// ([`StreamKind::Screen`]) or its camera ([`StreamKind::Camera`]).
pub async fn probe_on(conn: &Connection, kind: StreamKind) -> anyhow::Result<ProbeAnswer> {
    let fut = async {
        let (mut send, mut recv) = open(conn, kind, &ScreenRequest::Probe).await?;
        let _ = send.finish();
        let reply: ScreenReply = read_frame(&mut recv, MAX_MSG).await?;
        Ok(match reply {
            ScreenReply::Status(s) => ProbeAnswer::Status(s),
            ScreenReply::Refused { reason, message } => ProbeAnswer::Refused { reason, message },
            other => anyhow::bail!("unexpected answer {other:?}"),
        })
    };
    tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow::anyhow!("no answer in time"))?
}

/// Tells the other computer this one started or stopped sharing.
pub async fn announce(conn: &Connection, status: &ShareStatus) -> anyhow::Result<()> {
    announce_on(conn, StreamKind::Screen, status).await
}

/// Tells the other computer this one started or stopped sharing what `kind` carries.
pub async fn announce_on(
    conn: &Connection,
    kind: StreamKind,
    status: &ShareStatus,
) -> anyhow::Result<()> {
    let fut = async {
        let (mut send, mut recv) =
            open(conn, kind, &ScreenRequest::Announce(status.clone())).await?;
        let _ = send.finish();
        // Wait for the other side to finish its half, so the message was read.
        let _ = recv.read_to_end(1024).await;
        anyhow::Ok(())
    };
    tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow::anyhow!("no answer in time"))?
}

/// Pictures are coming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec_string: String,
}

/// Why watching didn't start.
#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    /// The other computer said no; the message says why in plain words.
    #[error("{message}")]
    Refused {
        reason: RefuseReason,
        message: String,
    },
    #[error("the screen stream failed: {0}")]
    Failed(String),
}

/// What [`Watching::next`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Picture(FrameHeader, Vec<u8>),
    Ended { reason: EndReason, message: String },
}

/// Pictures from another computer's screen.
pub struct Watching {
    pub started: Started,
    send: SendStream,
    recv: RecvStream,
    done: bool,
    /// Read from the stream and not handed out yet. A `next` that is dropped
    /// half-way through a picture (another arm of a `select!` won) loses nothing.
    inbox: Vec<u8>,
    /// A picture read whole, kept until its acknowledgement is written.
    ready: Option<WatchEvent>,
    /// Still to write: acknowledgements and key picture requests, whole messages.
    outbox: Vec<u8>,
}

/// One message with its length in front, as `write_frame` sends it.
fn framed(msg: &WatcherMsg) -> anyhow::Result<Vec<u8>> {
    let body = encode(msg, MAX_MSG)?;
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// The next whole message at the front of `inbox`, cut out of it (a picture with
/// its bytes). `None` while more has to arrive first.
fn cut(inbox: &mut Vec<u8>) -> anyhow::Result<Option<WatchEvent>> {
    let Some(len) = inbox.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = u32::from_be_bytes(*len) as usize;
    anyhow::ensure!(len <= MAX_MSG, "message too large ({len} bytes)");
    let Some(body) = inbox.get(4..4 + len) else {
        return Ok(None);
    };
    let reply: ScreenReply = decode(body, MAX_MSG)?;
    match reply {
        ScreenReply::Frame(h) => {
            anyhow::ensure!(h.len as usize <= MAX_PICTURE, "picture too large");
            let end = 4 + len + h.len as usize;
            if inbox.len() < end {
                return Ok(None);
            }
            let data = inbox[4 + len..end].to_vec();
            inbox.drain(..end);
            Ok(Some(WatchEvent::Picture(h, data)))
        }
        ScreenReply::Ended { reason, message } => {
            inbox.drain(..4 + len);
            Ok(Some(WatchEvent::Ended { reason, message }))
        }
        other => anyhow::bail!("unexpected message {other:?}"),
    }
}

/// Asks to watch the other computer's screen.
pub async fn watch(conn: &Connection, req: &WatchRequest) -> Result<Watching, WatchError> {
    let fail = |e: &dyn std::fmt::Display| WatchError::Failed(e.to_string());
    let fut = async {
        let (send, mut recv) = open(conn, StreamKind::Screen, &ScreenRequest::Watch(req.clone()))
            .await
            .map_err(|e| fail(&e))?;
        // Capture and the first encoder can take a moment.
        let reply: ScreenReply =
            tokio::time::timeout(Duration::from_secs(15), read_frame(&mut recv, MAX_MSG))
                .await
                .map_err(|_| WatchError::Failed("no answer in time".into()))?
                .map_err(|e| fail(&e))?;
        match reply {
            ScreenReply::Started {
                codec,
                width,
                height,
                fps,
                codec_string,
            } => Ok(Watching {
                started: Started {
                    codec,
                    width,
                    height,
                    fps,
                    codec_string,
                },
                send,
                recv,
                done: false,
                inbox: Vec::new(),
                ready: None,
                outbox: Vec::new(),
            }),
            ScreenReply::Refused { reason, message } => {
                Err(WatchError::Refused { reason, message })
            }
            other => Err(WatchError::Failed(format!("unexpected answer {other:?}"))),
        }
    };
    tokio::time::timeout(Duration::from_secs(20), fut)
        .await
        .map_err(|_| WatchError::Failed("no answer in time".into()))?
}

impl Watching {
    /// The next picture, acknowledged as soon as it is read (so the other side
    /// sends the next one only once this caller asks again). `None` after the end.
    ///
    /// Dropping this before it answers loses nothing (it can be one arm of a
    /// `select!`): what was read of a picture stays here for the next call.
    pub async fn next(&mut self) -> Option<anyhow::Result<WatchEvent>> {
        if self.done {
            return None;
        }
        let r = self.read_event().await;
        if !matches!(r, Ok(WatchEvent::Picture(..))) {
            self.done = true;
        }
        Some(r)
    }

    async fn read_event(&mut self) -> anyhow::Result<WatchEvent> {
        loop {
            if self.ready.is_none() {
                self.ready = cut(&mut self.inbox)?;
                if let Some(WatchEvent::Picture(h, _)) = &self.ready {
                    self.outbox
                        .extend_from_slice(&framed(&WatcherMsg::Ack { seq: h.seq })?);
                }
            }
            if self.ready.is_some() {
                self.flush().await?;
                if let Some(event) = self.ready.take() {
                    return Ok(event);
                }
            }
            match self.recv.read_chunk(READ_AT_ONCE).await? {
                Some(bytes) => self.inbox.extend_from_slice(&bytes),
                None => anyhow::bail!("the other side closed the stream"),
            }
        }
    }

    /// Writes what is still to be written. Dropped half-way, the rest goes out
    /// with the next call, so a message is never cut short.
    async fn flush(&mut self) -> anyhow::Result<()> {
        while !self.outbox.is_empty() {
            let n = self.send.write(&self.outbox).await?;
            self.outbox.drain(..n);
        }
        Ok(())
    }

    /// Asks for a key picture next (after a decoder restart).
    pub async fn request_key(&mut self) -> anyhow::Result<()> {
        self.outbox
            .extend_from_slice(&framed(&WatcherMsg::KeyPicture)?);
        self.flush().await
    }

    /// Stops watching (the other side stops capturing at once).
    pub async fn stop(mut self) {
        // After whatever was half-written, so the other side reads it as a message.
        if let Ok(stop) = framed(&WatcherMsg::Stop) {
            self.outbox.extend_from_slice(&stop);
        }
        let _ = tokio::time::timeout(Duration::from_secs(1), self.flush()).await;
        let _ = self.send.finish();
        let _ = self.recv.stop(VarInt::from_u32(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_the_wire(reply: &ScreenReply) -> Vec<u8> {
        let body = encode(reply, MAX_MSG).unwrap();
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&body);
        out
    }

    fn header(seq: u64, len: usize) -> FrameHeader {
        FrameHeader {
            seq,
            key: seq == 1,
            pts_us: seq * 16_667,
            captured_unix_ms: 1_763_200_000_000 + seq,
            width: 1920,
            height: 1080,
            len: len as u32,
        }
    }

    #[test]
    fn pictures_that_arrive_in_pieces_are_cut_out_whole() {
        // Two pictures and the end, as the sharing side writes them.
        let first: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let second = vec![7u8; 300];
        let ended = ScreenReply::Ended {
            reason: EndReason::SharingStopped,
            message: "Test PC stopped sharing its screen.".into(),
        };
        let mut wire = on_the_wire(&ScreenReply::Frame(header(1, first.len())));
        wire.extend_from_slice(&first);
        wire.extend_from_slice(&on_the_wire(&ScreenReply::Frame(header(2, second.len()))));
        wire.extend_from_slice(&second);
        wire.extend_from_slice(&on_the_wire(&ended));
        let want = vec![
            WatchEvent::Picture(header(1, first.len()), first.clone()),
            WatchEvent::Picture(header(2, second.len()), second.clone()),
            WatchEvent::Ended {
                reason: EndReason::SharingStopped,
                message: "Test PC stopped sharing its screen.".into(),
            },
        ];
        // However the bytes are split on the way, nothing comes out early or
        // shifted, and nothing is left over.
        for piece in [1usize, 3, 7, 64, 1200, wire.len()] {
            let mut inbox = Vec::new();
            let mut got = Vec::new();
            for part in wire.chunks(piece) {
                inbox.extend_from_slice(part);
                while let Some(event) = cut(&mut inbox).unwrap() {
                    got.push(event);
                }
            }
            assert!(inbox.is_empty(), "pieces of {piece}: bytes left over");
            assert_eq!(got, want, "pieces of {piece}");
        }
    }

    #[test]
    fn a_message_too_large_or_out_of_place_is_refused() {
        let mut inbox = ((MAX_MSG + 1) as u32).to_be_bytes().to_vec();
        assert!(cut(&mut inbox).is_err(), "a message over the limit");
        let mut inbox = on_the_wire(&ScreenReply::Frame(header(1, MAX_PICTURE + 1)));
        assert!(cut(&mut inbox).is_err(), "a picture over the limit");
        let mut inbox = on_the_wire(&ScreenReply::Refused {
            reason: RefuseReason::NotPaired,
            message: String::new(),
        });
        assert!(cut(&mut inbox).is_err(), "a refusal among the pictures");
    }

    #[test]
    fn a_watchers_message_is_framed_as_the_sharing_side_reads_it() {
        for msg in [
            WatcherMsg::Ack { seq: 9 },
            WatcherMsg::KeyPicture,
            WatcherMsg::Stop,
        ] {
            let bytes = framed(&msg).unwrap();
            let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
            assert_eq!(len, bytes.len() - 4);
            let back: WatcherMsg = decode(&bytes[4..], MAX_MSG).unwrap();
            assert_eq!(back, msg);
        }
    }
}
