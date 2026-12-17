//! Job states for both roles (SPEC 5.1, 5.5, 5.6; BUILD-PLAN M7 "Job states and journal").
//!
//! Each computer keeps two lists (SPEC 5.6): **jobs I sent** (role
//! [`Side::Requester`]) and **jobs I am running for my other computers** (role
//! [`Side::Worker`]). One [`JobRecord`] is one line of either list. It is also what
//! the journal writes to disk ([`crate::journal`]), so it holds everything needed to
//! carry on after a restart: the offer, the start message, the result, the failure,
//! who cancelled and why, and the sequence numbers of SPEC 5.7.
//!
//! The allowed moves are the table of SPEC 5.1 with three documented additions
//! (see [`allowed`]): cancel is possible from every state that has not ended
//! (SPEC 5.5 "either side can cancel at any time", and BUILD-PLAN M7 check 4
//! cancels during *returning*); a paused job can fail (an uncollected result that
//! runs out its retention, a job lost in a restart); and a job leaving *paused*
//! always goes back to the state it left ("resumed").

use std::path::PathBuf;

use link_proto::{FailReason, JobId, JobOffer, JobResult, JobStart, JobState, Side};
use serde::{Deserialize, Serialize};

/// Why a job is paused (SPEC 5.1 *paused*, SPEC 8 and 8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PauseCause {
    /// The link to the other computer dropped; reconnecting.
    Link,
    /// The other computer said it is going to sleep (SPEC 8.1).
    PeerAsleep,
    /// The other computer paused its side of the job (for example on low battery).
    PeerPaused,
    /// This computer restarted and has not compared journals with the other yet.
    Restart,
    /// This computer is on low battery (SPEC 8 "Worker's battery runs low").
    LowBattery,
    /// This computer is too warm (SPEC 4.1, macOS only in 1.0).
    HighTemperature,
}

impl PauseCause {
    /// Pauses that end by themselves when the link is back (as opposed to pauses
    /// for a local reason, which end when that reason goes away).
    pub fn ends_with_link(&self) -> bool {
        matches!(
            self,
            PauseCause::Link | PauseCause::PeerAsleep | PauseCause::Restart
        )
    }

    /// A plain sentence for the job list. `me` is this computer's name, `peer` the
    /// other's.
    pub fn sentence(&self, me: &str, peer: &str) -> String {
        match self {
            PauseCause::Link => format!("Reconnecting to {peer}…"),
            PauseCause::PeerAsleep => {
                format!("{peer} is asleep. The job will continue when it wakes.")
            }
            PauseCause::PeerPaused => format!("{peer} paused this job for now."),
            PauseCause::Restart => format!("Waiting for {peer} after Evani.Link restarted."),
            PauseCause::LowBattery => format!("Paused: {me} is on low battery."),
            PauseCause::HighTemperature => {
                format!("Paused: {me} is too warm. The job continues when it cools down.")
            }
        }
    }
}

/// How a job ended: who ended it, a short code and a plain sentence (SPEC 5.5 "both
/// job lists show who cancelled and why").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndInfo {
    /// Who ended it: `Some` for a cancel or a decline, `None` when it simply
    /// finished or failed.
    pub by: Option<Side>,
    /// A decline reason code (`not_open`, ...), a fail reason code (`timeout`, ...),
    /// `not_entitled` for a Premium lapse, or `cancelled` / `done`.
    pub code: String,
    /// A plain sentence for the person reading the list.
    pub message: String,
}

/// The details of a failure, kept so the final message can be sent again after a
/// reconnect (SPEC 5.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub reason: FailReason,
    pub message: String,
    pub last_log: Vec<String>,
}

/// One job in one of the two lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    #[serde(with = "job_hex")]
    pub job: JobId,
    /// This computer's role in the job.
    pub role: Side,
    /// The other computer's name.
    pub peer: String,
    pub job_type: String,
    pub title: String,
    pub state: JobState,
    /// While paused: the state it left, to go back to.
    pub paused_from: Option<JobState>,
    pub pause: Option<PauseCause>,
    /// Set once the job has ended.
    pub end: Option<EndInfo>,
    pub progress_permille: u16,
    pub progress_note: String,
    /// While queued on the worker (SPEC 4.4 `JobQueued`).
    pub queue_position: Option<u32>,
    pub queue_estimate_secs: Option<u64>,
    /// The last sequence number this computer sent for the job (SPEC 5.7).
    pub seq_out: u32,
    /// The highest sequence number seen from the other computer for the job.
    pub seq_in: u32,
    /// Unix time in milliseconds.
    pub created_ms: u64,
    pub updated_ms: u64,
    /// Worker: when the result became ready, the start of the retention period
    /// (SPEC 5.4).
    pub finished_ms: Option<u64>,
    /// Time spent running, not counting time paused or asleep (SPEC 8.1 "does not
    /// count the wait against the job's time limit").
    pub active_ms: u64,
    pub offer: JobOffer,
    pub start: Option<JobStart>,
    pub result: Option<JobResult>,
    pub failure: Option<Failure>,
    /// Requester: the person's input folder (never deleted by Evani.Link).
    pub inputs_dir: Option<PathBuf>,
    /// Requester: where the checked result is, once done.
    pub result_dir: Option<PathBuf>,
}

/// A move the SPEC 5.1 table does not allow.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a job can't go from {from} to {to}")]
pub struct BadTransition {
    pub from: &'static str,
    pub to: &'static str,
}

fn bad(from: JobState, to: JobState) -> BadTransition {
    BadTransition {
        from: from.tag(),
        to: to.tag(),
    }
}

/// The table of SPEC 5.1, plus the additions listed in the module comment.
/// *paused* → its previous state is handled by [`JobRecord::resume`].
pub fn allowed(from: JobState, to: JobState) -> bool {
    use JobState::*;
    matches!(
        (from, to),
        (Offered, Accepted | Queued | Declined | Cancelled)
            | (Queued, Accepted | Cancelled)
            | (Accepted, Sending | Cancelled)
            | (Sending, Running | Paused | Cancelled | Failed)
            | (Running, Returning | Paused | Cancelled | Failed)
            | (Returning, Done | Paused | Failed | Cancelled)
            | (Paused, Cancelled | Failed)
    )
}

impl JobRecord {
    /// A new record in state *offered*.
    pub fn new(role: Side, peer: &str, offer: JobOffer, now_ms: u64) -> Self {
        JobRecord {
            job: offer.job,
            role,
            peer: peer.to_string(),
            job_type: offer.job_type.clone(),
            title: offer.title.clone(),
            state: JobState::Offered,
            paused_from: None,
            pause: None,
            end: None,
            progress_permille: 0,
            progress_note: String::new(),
            queue_position: None,
            queue_estimate_secs: None,
            seq_out: 0,
            seq_in: 0,
            created_ms: now_ms,
            updated_ms: now_ms,
            finished_ms: None,
            active_ms: 0,
            offer,
            start: None,
            result: None,
            failure: None,
            inputs_dir: None,
            result_dir: None,
        }
    }

    pub fn is_ended(&self) -> bool {
        self.state.is_end()
    }

    /// The state ignoring a pause: what the job is doing, or was doing.
    pub fn effective(&self) -> JobState {
        if self.state == JobState::Paused {
            self.paused_from.unwrap_or(JobState::Paused)
        } else {
            self.state
        }
    }

    /// Move to `to`, if SPEC 5.1 allows it. Leaving *paused* for an end state
    /// clears the pause.
    pub fn move_to(&mut self, to: JobState, now_ms: u64) -> Result<(), BadTransition> {
        if to == JobState::Paused {
            return Err(bad(self.state, to));
        }
        if !allowed(self.state, to) {
            return Err(bad(self.state, to));
        }
        self.state = to;
        if to != JobState::Paused {
            self.paused_from = None;
            self.pause = None;
        }
        if to != JobState::Queued {
            self.queue_position = None;
            self.queue_estimate_secs = None;
        }
        self.updated_ms = now_ms;
        Ok(())
    }

    /// Pause from *sending*, *running* or *returning*. Pausing a paused job only
    /// updates the cause (it still remembers the state it first left).
    pub fn pause(&mut self, cause: PauseCause, now_ms: u64) -> Result<(), BadTransition> {
        match self.state {
            JobState::Paused => {
                self.pause = Some(cause);
                self.updated_ms = now_ms;
                Ok(())
            }
            s if allowed(s, JobState::Paused) => {
                self.paused_from = Some(s);
                self.pause = Some(cause);
                self.state = JobState::Paused;
                self.updated_ms = now_ms;
                Ok(())
            }
            s => Err(bad(s, JobState::Paused)),
        }
    }

    /// Leave *paused* for the state it left ("resumed"). Returns that state.
    pub fn resume(&mut self, now_ms: u64) -> Result<JobState, BadTransition> {
        if self.state != JobState::Paused {
            return Err(bad(self.state, self.state));
        }
        let back = self.paused_from.unwrap_or(JobState::Running);
        self.state = back;
        self.paused_from = None;
        self.pause = None;
        self.updated_ms = now_ms;
        Ok(back)
    }

    /// Resume if paused, so a move from the state it left can follow.
    pub fn resume_if_paused(&mut self, now_ms: u64) {
        if self.state == JobState::Paused {
            let _ = self.resume(now_ms);
        }
    }

    /// End the job with `state` (cancelled, failed, declined or done) and say why.
    pub fn end_with(
        &mut self,
        state: JobState,
        by: Option<Side>,
        code: &str,
        message: &str,
        now_ms: u64,
    ) -> Result<(), BadTransition> {
        if !state.is_end() {
            return Err(bad(self.state, state));
        }
        // A job that is paused ends from where it was, if the table allows that
        // (for example a paused *returning* job reaching *done* after a resend).
        if self.state == JobState::Paused && !allowed(JobState::Paused, state) {
            self.resume_if_paused(now_ms);
        }
        self.move_to(state, now_ms)?;
        self.end = Some(EndInfo {
            by,
            code: code.to_string(),
            message: message.to_string(),
        });
        Ok(())
    }

    /// Accept a message's sequence number (SPEC 5.7). `false` means it was seen
    /// before or is older than one already handled: the message must change nothing.
    pub fn accept_seq(&mut self, seq: u32) -> bool {
        if seq <= self.seq_in {
            false
        } else {
            self.seq_in = seq;
            true
        }
    }

    /// The next sequence number to send for this job.
    pub fn next_seq(&mut self) -> u32 {
        self.seq_out = self.seq_out.saturating_add(1);
        self.seq_out
    }

    /// The state to report in `JournalSync` after a reconnect. A pause caused by
    /// the link itself is over once the link is back, so it reports the state it
    /// left; a pause for a local reason (battery, heat) is reported as *paused*.
    pub fn sync_state(&self) -> JobState {
        match (self.state, self.pause) {
            (JobState::Paused, Some(c)) if c.ends_with_link() || c == PauseCause::PeerPaused => {
                self.paused_from.unwrap_or(JobState::Paused)
            }
            (s, _) => s,
        }
    }

    /// A one-line status for the job list.
    pub fn status_line(&self, me: &str) -> String {
        if let Some(end) = &self.end {
            return end.message.clone();
        }
        match self.state {
            JobState::Paused => self
                .pause
                .map(|c| c.sentence(me, &self.peer))
                .unwrap_or_else(|| "Paused.".into()),
            JobState::Offered => format!("Waiting for {} to answer.", self.peer),
            JobState::Queued => match (self.queue_position, self.queue_estimate_secs) {
                (Some(p), Some(s)) => format!(
                    "Queued on the worker, position {p}, about {} to wait.",
                    human_secs(s)
                ),
                _ => "Queued.".into(),
            },
            JobState::Accepted => "Accepted. The input files are about to be sent.".into(),
            JobState::Sending => "Sending the input files.".into(),
            JobState::Running => {
                if self.progress_note.is_empty() {
                    format!("Running, {}% done.", self.progress_permille / 10)
                } else {
                    format!(
                        "Running, {}% done: {}",
                        self.progress_permille / 10,
                        self.progress_note
                    )
                }
            }
            JobState::Returning => "Bringing the result back.".into(),
            s => format!("{}.", capitalise(s.tag())),
        }
    }
}

/// The two job lists of SPEC 5.6.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobLists {
    /// Jobs this computer sent.
    pub sent: Vec<JobRecord>,
    /// Jobs this computer runs for its other computers.
    pub running_for_others: Vec<JobRecord>,
}

impl JobLists {
    pub fn find(&self, role: Side, job: JobId) -> Option<&JobRecord> {
        let list = match role {
            Side::Requester => &self.sent,
            Side::Worker => &self.running_for_others,
        };
        list.iter().find(|r| r.job == job)
    }
}

/// "3 minutes", "1 hour 5 minutes", "40 seconds".
pub fn human_secs(s: u64) -> String {
    if s < 60 {
        format!("{s} second{}", if s == 1 { "" } else { "s" })
    } else if s < 3600 {
        let m = s.div_ceil(60);
        format!("{m} minute{}", if m == 1 { "" } else { "s" })
    } else {
        let h = s / 3600;
        let m = (s % 3600) / 60;
        let hs = format!("{h} hour{}", if h == 1 { "" } else { "s" });
        if m == 0 {
            hs
        } else {
            format!("{hs} {m} minute{}", if m == 1 { "" } else { "s" })
        }
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Job IDs as hex in the journal, so a person can read it.
pub(crate) mod job_hex {
    use link_proto::JobId;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(id: &JobId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&id.hex())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<JobId, D::Error> {
        let s = String::deserialize(d)?;
        JobId::from_hex(&s).ok_or_else(|| serde::de::Error::custom("not a job ID"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::{JobSize, Requirements};

    pub(crate) fn offer() -> JobOffer {
        JobOffer {
            job: JobId([1; 16]),
            seq: 1,
            job_type: "selftest.hash".into(),
            title: "Hash".into(),
            requirements: Requirements::default(),
            size: JobSize::default(),
            expected_secs: 10,
            deadline_unix: None,
            credentials: vec![],
            direct_only: false,
            params: vec![],
        }
    }

    const ALL: [JobState; 11] = [
        JobState::Offered,
        JobState::Queued,
        JobState::Accepted,
        JobState::Sending,
        JobState::Running,
        JobState::Returning,
        JobState::Done,
        JobState::Declined,
        JobState::Cancelled,
        JobState::Failed,
        JobState::Paused,
    ];

    /// SPEC 5.1: every "Next" of the table is allowed.
    #[test]
    fn spec_table_moves_are_allowed() {
        use JobState::*;
        let spec = [
            (Offered, Accepted),
            (Offered, Queued),
            (Offered, Declined),
            (Queued, Accepted),
            (Queued, Cancelled),
            (Accepted, Sending),
            (Sending, Running),
            (Sending, Paused),
            (Sending, Cancelled),
            (Sending, Failed),
            (Running, Returning),
            (Running, Paused),
            (Running, Cancelled),
            (Running, Failed),
            (Returning, Done),
            (Returning, Paused),
            (Returning, Failed),
        ];
        for (a, b) in spec {
            assert!(allowed(a, b), "{} -> {}", a.tag(), b.tag());
        }
    }

    /// End states never move again, and nothing jumps ahead (offered -> running).
    #[test]
    fn end_states_are_final_and_nothing_skips_ahead() {
        for from in ALL {
            for to in ALL {
                if from.is_end() {
                    assert!(!allowed(from, to), "{} -> {}", from.tag(), to.tag());
                }
            }
        }
        use JobState::*;
        for (a, b) in [
            (Offered, Running),
            (Offered, Sending),
            (Accepted, Running),
            (Sending, Returning),
            (Running, Done),
            (Queued, Running),
            (Offered, Done),
        ] {
            assert!(!allowed(a, b), "{} -> {}", a.tag(), b.tag());
        }
    }

    #[test]
    fn paused_remembers_the_state_it_left() {
        for from in [JobState::Sending, JobState::Running, JobState::Returning] {
            let mut r = JobRecord::new(Side::Worker, "Omen", offer(), 0);
            r.state = from;
            r.pause(PauseCause::Link, 1).unwrap();
            assert_eq!(r.state, JobState::Paused);
            // A second pause keeps the original state.
            r.pause(PauseCause::PeerAsleep, 2).unwrap();
            assert_eq!(r.paused_from, Some(from));
            assert_eq!(r.resume(3).unwrap(), from);
            assert_eq!(r.state, from);
            assert_eq!(r.pause, None);
        }
        let mut r = JobRecord::new(Side::Worker, "Omen", offer(), 0);
        assert!(r.pause(PauseCause::Link, 1).is_err(), "offered can't pause");
    }

    #[test]
    fn cancel_records_who_and_why() {
        let mut r = JobRecord::new(Side::Requester, "Omen", offer(), 0);
        r.move_to(JobState::Accepted, 1).unwrap();
        r.move_to(JobState::Sending, 2).unwrap();
        r.pause(PauseCause::Link, 3).unwrap();
        r.end_with(
            JobState::Cancelled,
            Some(Side::Worker),
            "cancelled",
            "Omen stopped it.",
            4,
        )
        .unwrap();
        assert_eq!(r.state, JobState::Cancelled);
        let end = r.end.clone().unwrap();
        assert_eq!(end.by, Some(Side::Worker));
        assert!(r.end_with(JobState::Done, None, "done", "x", 5).is_err());
    }

    #[test]
    fn paused_returning_can_finish_after_a_resend() {
        let mut r = JobRecord::new(Side::Requester, "Omen", offer(), 0);
        r.state = JobState::Returning;
        r.pause(PauseCause::Link, 1).unwrap();
        r.end_with(JobState::Done, None, "done", "Done.", 2)
            .unwrap();
        assert_eq!(r.state, JobState::Done);
    }

    #[test]
    fn repeated_or_older_sequence_numbers_are_refused() {
        let mut r = JobRecord::new(Side::Worker, "Omen", offer(), 0);
        assert!(r.accept_seq(1));
        assert!(!r.accept_seq(1), "repeat");
        assert!(r.accept_seq(5));
        assert!(!r.accept_seq(3), "out of order");
        assert!(r.accept_seq(6));
    }

    #[test]
    fn sync_state_hides_link_pauses_only() {
        let mut r = JobRecord::new(Side::Worker, "Omen", offer(), 0);
        r.state = JobState::Returning;
        r.pause(PauseCause::Link, 1).unwrap();
        assert_eq!(r.sync_state(), JobState::Returning);
        r.pause(PauseCause::LowBattery, 2).unwrap();
        assert_eq!(r.sync_state(), JobState::Paused);
    }

    #[test]
    fn journal_form_round_trips_with_a_readable_id() {
        let r = JobRecord::new(Side::Worker, "Omen", offer(), 0);
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains(&JobId([1; 16]).hex()));
        let back: JobRecord = serde_json::from_str(&s).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn human_durations() {
        assert_eq!(human_secs(5), "5 seconds");
        assert_eq!(human_secs(60), "1 minute");
        assert_eq!(human_secs(3900), "1 hour 5 minutes");
    }
}
