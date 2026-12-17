//! The listening side: ask a paired computer whether it lends its microphone, tell it this one
//! now lends (or no longer lends) its own, and listen on a microphone connection.

use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use link_proto::{
    StreamKind,
    frame::{read_frame, write_frame},
};
use link_screen::{EndReason, RefuseReason};
use tokio::sync::mpsc;

use crate::proto::*;

/// How long a look at one computer may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

async fn open(conn: &Connection, first: &MicRequest) -> anyhow::Result<(SendStream, RecvStream)> {
    let (mut send, recv) = conn.open_bi().await?;
    let _ = send.set_priority(StreamKind::Audio.priority());
    send.write_all(&[StreamKind::Audio as u8]).await?;
    write_frame(&mut send, first, MAX_MSG).await?;
    Ok((send, recv))
}

/// The answer to "do you lend me your microphone?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicProbe {
    Status(MicStatus),
    Refused {
        reason: RefuseReason,
        message: String,
    },
}

/// Asks the other computer (on the link) whether it lends this one its microphone. An older
/// Evani.Link, which has no microphones, gives no answer: an error.
pub async fn probe(conn: &Connection) -> anyhow::Result<MicProbe> {
    let fut = async {
        let (mut send, mut recv) = open(conn, &MicRequest::Probe).await?;
        let _ = send.finish();
        let reply: MicReply = read_frame(&mut recv, MAX_MSG).await?;
        Ok(match reply {
            MicReply::Status(s) => MicProbe::Status(s),
            MicReply::Refused { reason, message } => MicProbe::Refused { reason, message },
        })
    };
    tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow::anyhow!("no answer in time"))?
}

/// Tells the other computer whether this one now lends it its microphone.
pub async fn announce(conn: &Connection, status: &MicStatus) -> anyhow::Result<()> {
    let fut = async {
        let (mut send, mut recv) = open(conn, &MicRequest::Announce(status.clone())).await?;
        let _ = send.finish();
        let _ = recv.read_to_end(1024).await;
        anyhow::Ok(())
    };
    tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow::anyhow!("no answer in time"))?
}

/// Why listening didn't start.
#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    /// The other computer said no; the message says why in plain words.
    #[error("{message}")]
    Refused {
        reason: RefuseReason,
        message: String,
    },
    #[error("the microphone connection failed: {0}")]
    Failed(String),
}

/// What [`Listening::next`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenEvent {
    Chunk(Chunk),
    Ended { reason: EndReason, message: String },
}

/// Sound from another computer's microphone. Dropping it (or [`Listening::stop`]) closes the
/// connection, and the other computer closes its microphone at once.
pub struct Listening {
    pub started: AudioStarted,
    conn: Connection,
    send: SendStream,
    rx: mpsc::Receiver<ListenEvent>,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.reader.abort();
        self.conn.close(VarInt::from_u32(0), b"stopped");
    }
}

/// Starts listening on a microphone connection the caller opened (the agent dials the paired
/// computer's direct home-network address; tests their own).
pub async fn listen(conn: Connection, req: &ListenRequest) -> Result<Listening, ListenError> {
    fn fail(e: impl std::fmt::Display) -> ListenError {
        ListenError::Failed(e.to_string())
    }
    let (mut send, mut recv) = conn.open_bi().await.map_err(fail)?;
    let _ = send.set_priority(StreamKind::Audio.priority());
    write_frame(&mut send, &ToSharer::Hello { req: req.clone() }, MAX_MSG)
        .await
        .map_err(fail)?;
    // The other side may wait a few seconds for a reconnecting link before it answers.
    let first: ToListener =
        tokio::time::timeout(Duration::from_secs(15), read_frame(&mut recv, MAX_MSG))
            .await
            .map_err(|_| ListenError::Failed("no answer in time".into()))?
            .map_err(fail)?;
    let started = match first {
        ToListener::Started(s) => s,
        ToListener::Refused { reason, message } => {
            return Err(ListenError::Refused { reason, message });
        }
        other => return Err(ListenError::Failed(format!("unexpected answer {other:?}"))),
    };
    if started.codec != AudioCodec::Pcm16
        || started.channels != 1
        || started.sample_rate != SAMPLE_RATE
    {
        return Err(ListenError::Failed(
            "the other PC sends sound this PC can't play".into(),
        ));
    }
    let (tx, rx) = mpsc::channel::<ListenEvent>(25);
    let reader = tokio::spawn(async move {
        let mut lost = false;
        let mut last_seq = 0u64;
        loop {
            match read_frame::<_, ToListener>(&mut recv, MAX_MSG).await {
                Ok(ToListener::Chunk(mut c)) => {
                    if c.data.len() != PCM_FRAME_BYTES {
                        tracing::debug!("microphone: a chunk of the wrong size was skipped");
                        lost = true;
                        continue;
                    }
                    // A jump in the numbers is a gap too.
                    if last_seq != 0 && c.seq != last_seq + 1 {
                        lost = true;
                    }
                    last_seq = c.seq;
                    c.gap |= lost;
                    // A slow reader loses the newest chunk rather than building a delay; the
                    // next chunk it does get is marked as after a gap.
                    match tx.try_send(ListenEvent::Chunk(c)) {
                        Ok(()) => lost = false,
                        Err(mpsc::error::TrySendError::Full(_)) => lost = true,
                        Err(mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
                Ok(ToListener::Ended { reason, message }) => {
                    let _ = tx.send(ListenEvent::Ended { reason, message }).await;
                    return;
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    });
    Ok(Listening {
        started,
        conn,
        send,
        rx,
        reader,
    })
}

impl Listening {
    /// The next chunk, or the end (`None`: the connection went away without a word).
    pub async fn next(&mut self) -> Option<ListenEvent> {
        self.rx.recv().await
    }

    /// Stops listening: the other computer closes its microphone at once.
    pub async fn stop(mut self) {
        let _ = write_frame(&mut self.send, &ToSharer::Stop, MAX_MSG).await;
        let _ = self.send.finish();
    }
}
