//! Errors of a transfer. Every error carries one typed [`Reason`] and one plain
//! sentence a person can read (BUILD-PLAN section 1 "Quality", M6 "Typed failure
//! reasons", robustness 8; SPEC 8: "the user is told what happened in plain words").
//!
//! The sentences come from one table, [`Reason::template`]: a template per reason
//! with the computer names, file and sizes filled in by [`Reason::sentence`].
//! Jobs and the local API show the sentence, never the bare code.
//!
//! Between computers the reason travels inside the existing sentence fields of
//! `TransferHave.decline` and `TransferComplete.detail` as a short tag at the end
//! ([`to_wire`] / [`from_wire`]), so the link protocol does not change and an older
//! copy of Evani.Link still links (it shows the sentence with the tag after it).

/// Why a transfer ended badly: one code per way it can go wrong (BUILD-PLAN M6
/// "Typed failure reasons").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// The receiver has too little free disk (its spare-space reserve included).
    NoSpace,
    /// A file changed on the sending computer while it was being sent.
    SourceChanged,
    /// The sending computer could not read a file it was sending.
    ReadFailed,
    /// The receiving computer could not write a file.
    WriteFailed,
    /// Nothing arrived for too long although the link was up.
    TimedOut,
    /// The receiver is already taking as many transfers as it allows.
    Busy,
    /// More items than one transfer may hold.
    TooManyItems,
    /// A path, or one part of it, is longer than allowed.
    PathTooLong,
    /// A name the receiver can't hold (reserved, bad characters, clashes).
    InvalidName,
    /// The link dropped, or a computer went to sleep or quit.
    ConnectionLost,
    /// Someone cancelled it on purpose.
    CancelledByUser,
    /// A file kept failing its checks.
    HashFailed,
    /// The other computer sent something this one doesn't take (a damaged list, a
    /// transfer nobody asked for, a message out of place).
    Unsupported,
    /// An app file the receiving app had not said it expects, or not with this size
    /// and checksum (0.6.0): refused before any chunk moves.
    NotExpected,
}

/// The words a sentence is filled with. Empty fields are left out of nothing: each
/// template uses only the fields that make sense for it.
#[derive(Debug, Clone, Default)]
pub struct Words {
    /// The receiving computer's name.
    pub receiver: String,
    /// The sending computer's name.
    pub sender: String,
    /// A file, already quoted (`"jobs/a.txt"`).
    pub file: String,
    /// "14 GB"
    pub need: String,
    /// "6 GB"
    pub has: String,
    /// A limit, as shown ("100,000", "1,024 bytes").
    pub limit: String,
    /// A count, as shown ("100,001").
    pub count: String,
    /// The computer that acted (who cancelled).
    pub who: String,
    /// More words, ending without a full stop ("it was cancelled from the job list").
    pub detail: String,
}

impl Reason {
    /// Every reason, for the table check and the API docs.
    pub const ALL: [Reason; 14] = [
        Reason::NoSpace,
        Reason::SourceChanged,
        Reason::ReadFailed,
        Reason::WriteFailed,
        Reason::TimedOut,
        Reason::Busy,
        Reason::TooManyItems,
        Reason::PathTooLong,
        Reason::InvalidName,
        Reason::ConnectionLost,
        Reason::CancelledByUser,
        Reason::HashFailed,
        Reason::Unsupported,
        Reason::NotExpected,
    ];

    /// The code, for logs and the local API.
    pub fn code(self) -> &'static str {
        match self {
            Reason::NoSpace => "no_space",
            Reason::SourceChanged => "source_changed",
            Reason::ReadFailed => "read_failed",
            Reason::WriteFailed => "write_failed",
            Reason::TimedOut => "timed_out",
            Reason::Busy => "busy",
            Reason::TooManyItems => "too_many_items",
            Reason::PathTooLong => "path_too_long",
            Reason::InvalidName => "invalid_name",
            Reason::ConnectionLost => "connection_lost",
            Reason::CancelledByUser => "cancelled_by_user",
            Reason::HashFailed => "hash_failed",
            Reason::Unsupported => "unsupported",
            Reason::NotExpected => "not_expected",
        }
    }

    /// The reason with this code.
    pub fn from_code(code: &str) -> Option<Reason> {
        Reason::ALL.into_iter().find(|r| r.code() == code)
    }

    /// The table: one plain sentence per reason, with `{receiver}`, `{sender}`,
    /// `{file}`, `{need}`, `{has}`, `{limit}`, `{count}` and `{detail}` filled in by
    /// [`Reason::sentence`].
    pub fn template(self) -> &'static str {
        match self {
            Reason::NoSpace => "{receiver} needs {need} free. It has {has}.",
            Reason::SourceChanged => {
                "{file} changed on {sender} while it was being sent, so the transfer stopped. \
                 Send it again to send the new version."
            }
            Reason::ReadFailed => {
                "{sender} can't read {file} any more ({detail}), so the transfer stopped."
            }
            Reason::WriteFailed => {
                "{receiver} could not save {file} ({detail}). Check that the folder there \
                 can be written to and the disk is working, then send it again."
            }
            Reason::TimedOut => {
                "Nothing arrived from {sender} for {limit}, so {receiver} stopped waiting. \
                 Send it again to carry on from where it stopped."
            }
            Reason::Busy => {
                "{receiver} is already receiving the most transfers it takes at once. \
                 Try again in a minute."
            }
            Reason::TooManyItems => {
                "This transfer has {count} files, more than the {limit} {receiver} takes \
                 at once. Send them in smaller groups."
            }
            Reason::PathTooLong => "{receiver} can't take the file {file}: {detail}.",
            Reason::InvalidName => "{receiver} can't hold the name of the file {file}: {detail}.",
            Reason::ConnectionLost => {
                "The link to {sender} dropped. The transfer carries on from where it stopped \
                 when the link is back."
            }
            Reason::CancelledByUser => "{who} cancelled the transfer{detail}.",
            Reason::HashFailed => {
                "The file {file} failed its checks three times on {receiver}, so the transfer \
                 stopped. The disk on {receiver} may be failing, or the file changed on {sender}."
            }
            Reason::Unsupported => "{detail}.",
            Reason::NotExpected => {
                "{receiver} wasn't expecting {file} from {sender}, so it refused it before \
                 anything was sent."
            }
        }
    }

    /// The template with the words filled in.
    pub fn sentence(self, w: &Words) -> String {
        let mut s = self.template().to_string();
        for (key, value) in [
            ("{receiver}", &w.receiver),
            ("{sender}", &w.sender),
            ("{file}", &w.file),
            ("{need}", &w.need),
            ("{has}", &w.has),
            ("{limit}", &w.limit),
            ("{count}", &w.count),
            ("{who}", &w.who),
            ("{detail}", &w.detail),
        ] {
            s = s.replace(key, value);
        }
        // "{detail}." with a detail that already ends in a full stop.
        while s.ends_with("..") {
            s.pop();
        }
        s
    }

    /// What kind of ending this reason is, which decides what is kept: a decline
    /// keeps nothing new, a failure deletes partial files, an interruption keeps
    /// them for a resume.
    pub fn kind(self) -> Kind {
        match self {
            Reason::NoSpace
            | Reason::Busy
            | Reason::TooManyItems
            | Reason::PathTooLong
            | Reason::InvalidName
            | Reason::NotExpected => Kind::Declined,
            Reason::SourceChanged | Reason::ReadFailed | Reason::HashFailed => Kind::Failed,
            Reason::WriteFailed => Kind::Local,
            Reason::TimedOut | Reason::ConnectionLost => Kind::Interrupted,
            Reason::CancelledByUser => Kind::Cancelled,
            Reason::Unsupported => Kind::Protocol,
        }
    }
}

/// The broad kind of a transfer's ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Declined,
    Failed,
    Interrupted,
    Cancelled,
    Local,
    Protocol,
}

/// The tag that carries a reason inside a sentence between computers: the
/// sentence, a space, and the code in square brackets.
pub fn to_wire(reason: Reason, sentence: &str) -> String {
    format!("{sentence} [{}]", reason.code())
}

/// Splits a sentence from the other computer into its reason (if it carries the
/// tag) and the sentence without the tag.
pub fn from_wire(text: &str) -> (Option<Reason>, String) {
    if let Some(body) = text.strip_suffix(']')
        && let Some(at) = body.rfind(" [")
        && let Some(reason) = Reason::from_code(&body[at + 2..])
    {
        return (Some(reason), body[..at].to_string());
    }
    (None, text.to_string())
}

/// Why a transfer did not finish. Each variant holds the typed reason and the
/// plain sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    /// The receiver said no before any chunk moved: not enough disk space, a file
    /// name it cannot hold, too many items, busy, or its settings (SPEC 6.4
    /// "Pre-flight"; SPEC 8 "Out of disk"). Also sent mid-transfer when the
    /// receiver's disk fills up; the receiver keeps what it has, so sending again
    /// later resumes.
    #[error("{1}")]
    Declined(Reason, String),
    /// The transfer failed for good: a file failed its checks three times (SPEC 6.4
    /// "Receiving"), or a file changed on the sending computer while it was sent.
    /// Partial files are deleted.
    #[error("{1}")]
    Failed(Reason, String),
    /// The link dropped, a computer went to sleep or quit, or nothing arrived for
    /// too long. Nothing is lost: send the same [`crate::Outgoing`] again and only
    /// the missing chunks travel (SPEC 6.4 "Resume").
    #[error("{1}")]
    Interrupted(Reason, String),
    /// Cancelled on purpose by either side (SPEC 5.5). Partial files are deleted.
    #[error("{1}")]
    Cancelled(Reason, String),
    /// A computer could not read or write its own files.
    #[error("{1}")]
    Local(Reason, String),
    /// The other computer broke the transfer rules (a damaged or hostile message).
    #[error("{1}")]
    Protocol(Reason, String),
}

impl TransferError {
    /// An error of the reason's own kind.
    pub fn new(reason: Reason, sentence: impl Into<String>) -> Self {
        let s = sentence.into();
        match reason.kind() {
            Kind::Declined => TransferError::Declined(reason, s),
            Kind::Failed => TransferError::Failed(reason, s),
            Kind::Interrupted => TransferError::Interrupted(reason, s),
            Kind::Cancelled => TransferError::Cancelled(reason, s),
            Kind::Local => TransferError::Local(reason, s),
            Kind::Protocol => TransferError::Protocol(reason, s),
        }
    }

    /// The plain sentence.
    pub fn sentence(&self) -> &str {
        match self {
            TransferError::Declined(_, s)
            | TransferError::Failed(_, s)
            | TransferError::Interrupted(_, s)
            | TransferError::Cancelled(_, s)
            | TransferError::Local(_, s)
            | TransferError::Protocol(_, s) => s,
        }
    }

    /// The typed reason.
    pub fn reason(&self) -> Reason {
        match self {
            TransferError::Declined(r, _)
            | TransferError::Failed(r, _)
            | TransferError::Interrupted(r, _)
            | TransferError::Cancelled(r, _)
            | TransferError::Local(r, _)
            | TransferError::Protocol(r, _) => *r,
        }
    }

    /// True when sending the same transfer again carries on where it stopped.
    /// A decline may also clear later (free some disk space), so it counts too.
    pub fn is_resumable(&self) -> bool {
        matches!(
            self,
            TransferError::Interrupted(..) | TransferError::Declined(..)
        )
    }

    /// The reason's code, for logs and the local API.
    pub fn code(&self) -> &'static str {
        self.reason().code()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn words() -> Words {
        Words {
            receiver: "Laptop B".into(),
            sender: "Laptop A".into(),
            file: "\"photos/cat.jpg\"".into(),
            need: "14 GB".into(),
            has: "6 GB".into(),
            limit: "100,000".into(),
            count: "100,001".into(),
            who: "Laptop A".into(),
            detail: ": it was not needed any more".into(),
        }
    }

    #[test]
    fn sentences_and_codes() {
        let e = TransferError::new(Reason::NoSpace, "Laptop B needs 14 GB free. It has 6 GB.");
        assert!(matches!(e, TransferError::Declined(Reason::NoSpace, _)));
        assert_eq!(e.to_string(), "Laptop B needs 14 GB free. It has 6 GB.");
        assert_eq!(e.sentence(), e.to_string());
        assert!(e.is_resumable());
        assert_eq!(e.code(), "no_space");
        assert!(TransferError::new(Reason::ConnectionLost, "x").is_resumable());
        assert!(TransferError::new(Reason::TimedOut, "x").is_resumable());
        assert!(!TransferError::new(Reason::SourceChanged, "x").is_resumable());
        assert!(!TransferError::new(Reason::CancelledByUser, "x").is_resumable());
    }

    /// BUILD-PLAN M6 check 10, first half: every reason has a plain sentence in the
    /// table: none empty, no two the same, no code words in them.
    #[test]
    fn m6_check10_every_reason_has_its_own_plain_sentence() {
        let w = words();
        let mut seen_templates = HashSet::new();
        let mut seen_codes = HashSet::new();
        for r in Reason::ALL {
            assert!(seen_codes.insert(r.code()), "{} twice", r.code());
            assert_eq!(Reason::from_code(r.code()), Some(r));
            let s = r.sentence(&w);
            assert!(!s.trim().is_empty(), "{} has an empty sentence", r.code());
            assert!(s.ends_with('.'), "{}: {s}", r.code());
            assert!(
                !s.contains('{') && !s.contains('}'),
                "{}: unfilled {s}",
                r.code()
            );
            for code in Reason::ALL.map(Reason::code) {
                assert!(!s.contains(code), "{}: code word {code} in {s}", r.code());
            }
            assert!(!s.contains('_'), "{}: {s}", r.code());
            // A line break in the source without its `\` leaves a run of spaces.
            assert!(!s.contains("  "), "{}: spaces in {s:?}", r.code());
            assert!(
                seen_templates.insert(s.clone()),
                "{} repeats another reason's sentence",
                r.code()
            );
        }
        assert_eq!(seen_codes.len(), 14);
    }

    #[test]
    fn plan_examples_read_as_planned() {
        let w = words();
        assert_eq!(
            Reason::NoSpace.sentence(&w),
            "Laptop B needs 14 GB free. It has 6 GB."
        );
        assert_eq!(
            Reason::Busy.sentence(&w),
            "Laptop B is already receiving the most transfers it takes at once. Try again in a minute."
        );
        assert!(
            Reason::SourceChanged
                .sentence(&w)
                .starts_with("\"photos/cat.jpg\" changed on Laptop A while it was being sent")
        );
        assert_eq!(
            Reason::CancelledByUser.sentence(&w),
            "Laptop A cancelled the transfer: it was not needed any more."
        );
    }

    #[test]
    fn the_wire_tag_round_trips_and_old_sentences_pass_through() {
        for r in Reason::ALL {
            let wire = to_wire(r, "Laptop B needs 14 GB free. It has 6 GB.");
            assert_eq!(
                from_wire(&wire),
                (
                    Some(r),
                    "Laptop B needs 14 GB free. It has 6 GB.".to_string()
                )
            );
        }
        // From an older copy: no tag.
        assert_eq!(
            from_wire("Laptop B stopped the transfer."),
            (None, "Laptop B stopped the transfer.".to_string())
        );
        // Square brackets that are not a known code stay.
        assert_eq!(from_wire("See [this]").1, "See [this]");
    }
}
