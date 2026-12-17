//! The lapse policy as pure functions (BUILD-PLAN M5 "Lapse policy", D10; SPEC 2.7
//! "If Premium lapses" and "If Premium cannot be confirmed", 3.1 *Premium needed*,
//! 5.8, 8 (the Premium rows), 10.8).
//!
//! Given this computer's Premium status, the peer's, the open-to-jobs switch and the
//! jobs on one link, [`lapse_plan`] returns what to do with each of them and the
//! sentence to show. It has no clock and does no I/O: the agent calls it again
//! whenever a status or a job changes. The table it implements:
//!
//! | At the moment of the lapse | What happens | Here |
//! |---|---|---|
//! | A job is running, or its inputs or result are on the way | Allowed to finish and return its result, within its own time limit | [`JobAction::Finish`] (D10 default) |
//! | A job is offered or queued but has not started | Cancelled with `not_entitled`; inputs already sent are deleted from the worker | [`JobAction::Cancel`] |
//! | "Open to jobs" is on | Turns off and cannot be turned back on | [`OpenAction::TurnOff`], [`crate::can_turn_on_open`] |
//! | New offers | Not sent, and not accepted | [`LapsePlan::new_jobs_allowed`], [`crate::jobs_allowed`] |
//! | A result is waiting to be collected | Still collectable for the normal retention period, then deleted | [`JobAction::KeepResult`] |
//! | The link | Stays up only as long as needed to finish running jobs and collect results | [`LinkPlan`], [`message_after_lapse`] |
//! | The pairing | Kept | [`Pairing::Kept`] |

use link_proto::{DeclineReason, JobId, JobState, Msg, MsgClass, Side, TransferPurpose};

use crate::premium::PremiumStatus;

/// Where a job stands, for the lapse policy. A paused job is given as the phase it
/// paused in (SPEC 5.1: it "resumes where it left off").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobPhase {
    /// Offer sent, no reply yet.
    Offered,
    /// Accepted in principle, waiting for resources.
    Queued,
    /// Resources reserved, inputs not yet on the way.
    Accepted,
    /// Inputs on the way to the worker.
    Sending,
    /// The worker is running it.
    Running,
    /// The result is on the way back.
    Returning,
    /// The result is made and waits to be collected (SPEC 5.4 step 4).
    ResultWaiting,
}

impl JobPhase {
    /// The phase of a job in `state`. `None` for `Paused` (give the phase it paused
    /// in) and for finished jobs (done, declined, cancelled, failed), which the lapse
    /// policy does not touch.
    pub fn from_state(state: JobState) -> Option<Self> {
        Some(match state {
            JobState::Offered => JobPhase::Offered,
            JobState::Queued => JobPhase::Queued,
            JobState::Accepted => JobPhase::Accepted,
            JobState::Sending => JobPhase::Sending,
            JobState::Running => JobPhase::Running,
            JobState::Returning => JobPhase::Returning,
            JobState::Paused
            | JobState::Done
            | JobState::Declined
            | JobState::Cancelled
            | JobState::Failed => return None,
        })
    }

    /// Whether the job has started: its inputs, its run or its result are under way
    /// (SPEC 2.7, first row of the lapse table).
    pub fn has_started(self) -> bool {
        matches!(
            self,
            JobPhase::Sending | JobPhase::Running | JobPhase::Returning | JobPhase::ResultWaiting
        )
    }
}

/// One job on the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobView {
    pub job: JobId,
    /// This computer's role in the job.
    pub role: Side,
    pub phase: JobPhase,
}

/// D10: what a lapse does to a job that is already running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunningOnLapse {
    /// The spec's default: it finishes and returns its result, within its own time
    /// limit. Nothing is cut off half-way.
    Finish,
    /// The alternative D10 could choose: jobs still sending or running are cancelled.
    /// A result already on its way back still arrives, so no data is stranded.
    Stop,
}

/// The owner's choices for the lapse policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LapsePolicy {
    pub running: RunningOnLapse,
}

impl LapsePolicy {
    /// D10's recommended default, the spec's policy: the running job finishes and
    /// returns its result; nothing new starts.
    pub const D10_DEFAULT: LapsePolicy = LapsePolicy {
        running: RunningOnLapse::Finish,
    };
}

impl Default for LapsePolicy {
    fn default() -> Self {
        Self::D10_DEFAULT
    }
}

/// Why jobs on this link need Premium.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LapseCause {
    /// Our own renewal came back without Premium (SPEC 2.7 lapse).
    Ended,
    /// Our claim ran out and nobody could renew it (SPEC 2.7 "If Premium cannot be
    /// confirmed").
    CannotConfirm,
    /// We have no Premium claim at all.
    NotEntitled,
    /// We have Premium, but the other computer has not shown a valid claim. We hand it
    /// ours ([`LapsePlan::hand_over_our_claim`]); until it is valid, the link is set
    /// aside (SPEC 10.8) but our own "open to jobs" stays as it is.
    PeerNotConfirmed,
}

impl LapseCause {
    /// A stable code for logs and the local API.
    pub fn code(self) -> &'static str {
        match self {
            LapseCause::Ended => "premium_ended",
            LapseCause::CannotConfirm => "premium_unconfirmed",
            LapseCause::NotEntitled => "premium_missing",
            LapseCause::PeerNotConfirmed => "peer_premium_unconfirmed",
        }
    }

    /// The sentence shown on this computer. `peer` is the other computer's name;
    /// `finishing` is how many jobs are still allowed to finish.
    ///
    /// With one running job and [`LapseCause::Ended`] this is exactly the spec's
    /// "Evani Premium has ended. The running job will finish. New jobs need Premium."
    pub fn sentence(self, peer: &str, finishing: usize) -> String {
        let running = match finishing {
            0 => None,
            1 => Some("The running job will finish.".to_owned()),
            n => Some(format!("The {n} running jobs will finish.")),
        };
        let (first, last) = match self {
            LapseCause::Ended => (
                "Evani Premium has ended.".to_owned(),
                Some("New jobs need Premium.".to_owned()),
            ),
            LapseCause::CannotConfirm => (
                "Premium could not be checked.".to_owned(),
                Some(crate::premium::CONFIRM_ONLINE.to_owned()),
            ),
            LapseCause::NotEntitled => (crate::premium::NEEDS_PREMIUM.to_owned(), None),
            LapseCause::PeerNotConfirmed => (
                format!("{peer} could not confirm Evani Premium."),
                Some(format!("New jobs with {peer} wait until it does.")),
            ),
        };
        [Some(first), running, last]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// What to do with one job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobAction {
    /// No lapse: carry on as normal.
    Continue,
    /// Let it finish and return its result, within its own time limit. Its messages
    /// stay allowed on the link ([`message_after_lapse`]).
    Finish,
    /// Cancel it with `reason` (always `not_entitled`): as requester send `JobCancel`
    /// (or stop waiting for a reply); as worker send `JobDecline`/`JobCancel`. When
    /// `delete_inputs` is set (we are the worker), delete any inputs already received.
    Cancel {
        reason: DeclineReason,
        delete_inputs: bool,
    },
    /// The result stays collectable for the normal retention period (SPEC 5.4), then
    /// is deleted as usual.
    KeepResult,
}

/// The decision for one job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobDecision {
    pub job: JobId,
    pub role: Side,
    pub phase: JobPhase,
    pub action: JobAction,
}

/// What happens to this computer's "open to jobs" switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenAction {
    /// Our own Premium is valid: the switch stays as the user set it.
    Unchanged,
    /// It was on: turn it off. It cannot be turned back on until Premium is valid
    /// again ([`crate::can_turn_on_open`]).
    TurnOff,
    /// It is already off, and stays locked off.
    KeepOff,
}

/// What the link does (SPEC 2.7 "The link" row, 3.1 *Premium needed*).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkPlan {
    /// Both claims valid: the link is (or goes back to) *ready*.
    Ready,
    /// *Premium needed*, and jobs are still finishing or results waiting: the link
    /// stays up for them ([`message_after_lapse`]).
    FinishingJobs,
    /// *Premium needed*, nothing left to finish: only hello, a fresher claim,
    /// keep-alive and goodbye. The link has no job work left and may close; the next
    /// handshake checks Premium again.
    PremiumNeeded,
}

/// The pairing. There is deliberately only one choice: a lapse never unpins (SPEC
/// 2.7, "Kept. Pinned keys stay, so renewing Premium brings Evani.Link back with no
/// new pairing").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pairing {
    Kept,
}

/// Everything [`lapse_plan`] looks at, for one link.
#[derive(Debug, Clone, Copy)]
pub struct LapseInput<'a> {
    /// This computer's own status ([`crate::OwnPremium::status`]).
    pub ours: PremiumStatus,
    /// The peer's status ([`crate::HelloCheck::premium_status`], updated by
    /// `PremiumClaim` messages).
    pub peer: PremiumStatus,
    /// Whether this computer's "open to jobs" switch is on.
    pub open_to_jobs: bool,
    /// The unfinished jobs on this link, both directions (SPEC 5.6).
    pub jobs: &'a [JobView],
    /// The other computer's name, for the sentence.
    pub peer_name: &'a str,
}

/// The result of [`lapse_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LapsePlan {
    /// `None` when both claims are valid (no lapse).
    pub cause: Option<LapseCause>,
    /// Send our claim to the peer now (`PremiumClaim` message): ours is valid and
    /// theirs is not (SPEC 2.7, fresher claims).
    pub hand_over_our_claim: bool,
    /// Whether new offers may be sent or accepted on this link (SPEC 2.7 "New
    /// offers"). When false, decline with `not_entitled`.
    pub new_jobs_allowed: bool,
    /// This computer's "open to jobs" switch.
    pub open_to_jobs: OpenAction,
    /// One decision per job, in the order given.
    pub jobs: Vec<JobDecision>,
    /// What the link does.
    pub link: LinkPlan,
    /// Always [`Pairing::Kept`].
    pub pairing: Pairing,
    /// The sentence to show, or `None` when there is no lapse.
    pub message: Option<String>,
}

impl LapsePlan {
    pub fn lapsed(&self) -> bool {
        self.cause.is_some()
    }

    /// The jobs whose messages stay allowed on the link: finishing ones and waiting
    /// results. Pass this to [`message_after_lapse`].
    pub fn finishing(&self) -> Vec<JobId> {
        self.jobs
            .iter()
            .filter(|d| matches!(d.action, JobAction::Finish | JobAction::KeepResult))
            .map(|d| d.job)
            .collect()
    }

    /// The jobs to cancel with `not_entitled`.
    pub fn cancelled(&self) -> Vec<JobId> {
        self.jobs
            .iter()
            .filter(|d| matches!(d.action, JobAction::Cancel { .. }))
            .map(|d| d.job)
            .collect()
    }
}

fn cause_of(ours: PremiumStatus, peer: PremiumStatus) -> Option<LapseCause> {
    match ours {
        PremiumStatus::Valid if peer.is_valid() => None,
        PremiumStatus::Valid => Some(LapseCause::PeerNotConfirmed),
        PremiumStatus::Ended => Some(LapseCause::Ended),
        PremiumStatus::Unconfirmed => Some(LapseCause::CannotConfirm),
        PremiumStatus::Missing => Some(LapseCause::NotEntitled),
    }
}

fn job_action(lapsed: bool, job: &JobView, policy: LapsePolicy) -> JobAction {
    let cancel = JobAction::Cancel {
        reason: DeclineReason::NotEntitled,
        delete_inputs: job.role == Side::Worker,
    };
    if !lapsed {
        return JobAction::Continue;
    }
    match job.phase {
        JobPhase::Offered | JobPhase::Queued | JobPhase::Accepted => cancel,
        JobPhase::Sending | JobPhase::Running => match policy.running {
            RunningOnLapse::Finish => JobAction::Finish,
            RunningOnLapse::Stop => cancel,
        },
        JobPhase::Returning => JobAction::Finish,
        JobPhase::ResultWaiting => JobAction::KeepResult,
    }
}

/// SPEC 2.7 "If Premium lapses" and "If Premium cannot be confirmed" for one link.
/// See the module docs for the table.
pub fn lapse_plan(input: &LapseInput<'_>, policy: LapsePolicy) -> LapsePlan {
    let cause = cause_of(input.ours, input.peer);
    let jobs: Vec<JobDecision> = input
        .jobs
        .iter()
        .map(|j| JobDecision {
            job: j.job,
            role: j.role,
            phase: j.phase,
            action: job_action(cause.is_some(), j, policy),
        })
        .collect();
    let finishing = jobs
        .iter()
        .filter(|d| d.action == JobAction::Finish)
        .count();
    let anything_left = jobs
        .iter()
        .any(|d| matches!(d.action, JobAction::Finish | JobAction::KeepResult));
    let open_to_jobs = match (input.ours.is_valid(), input.open_to_jobs) {
        (true, _) => OpenAction::Unchanged,
        (false, true) => OpenAction::TurnOff,
        (false, false) => OpenAction::KeepOff,
    };
    let link = match cause {
        None => LinkPlan::Ready,
        Some(_) if anything_left => LinkPlan::FinishingJobs,
        Some(_) => LinkPlan::PremiumNeeded,
    };
    LapsePlan {
        cause,
        hand_over_our_claim: input.ours.is_valid() && !input.peer.is_valid(),
        new_jobs_allowed: cause.is_none(),
        open_to_jobs,
        jobs,
        link,
        pairing: Pairing::Kept,
        message: cause.map(|c| c.sentence(input.peer_name, finishing)),
    }
}

/// What to do with a message that arrives on a link in *Premium needed*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LapseVerdict {
    /// Handle it as usual.
    Allow,
    /// A new job (`JobOffer`, `CallForBids`): decline it with `not_entitled`.
    RefuseNewJob,
    /// Drop it quietly. It is not a protocol violation: it may simply have crossed
    /// the lapse on the way, and closing the link would cut off finishing jobs.
    Ignore,
}

/// SPEC 3.1: "In *Premium needed* only these messages are allowed: hello, a fresher
/// Premium claim, keep-alive, goodbye, and the messages of jobs that were already
/// running when Premium lapsed." `finishing` is [`LapsePlan::finishing`].
///
/// Messages of existing work that name no job (`JournalSync`, `TransferHave`,
/// `TransferComplete`) are allowed; `link-jobs` and `link-transfer` match them to
/// their job. Unpair is always allowed.
pub fn message_after_lapse(msg: &Msg, finishing: &[JobId]) -> LapseVerdict {
    let for_finishing = |job: Option<JobId>| match job {
        Some(j) if finishing.contains(&j) => LapseVerdict::Allow,
        _ => LapseVerdict::Ignore,
    };
    match msg.class() {
        MsgClass::Hello | MsgClass::Premium | MsgClass::KeepAlive | MsgClass::Goodbye => {
            LapseVerdict::Allow
        }
        MsgClass::NewJob => LapseVerdict::RefuseNewJob,
        MsgClass::JobReply => for_finishing(msg.job()),
        MsgClass::RunningJob => match msg {
            Msg::TransferManifest(m) => match m.purpose {
                TransferPurpose::JobInputs(j) | TransferPurpose::JobResult(j) => {
                    for_finishing(Some(j))
                }
                // Clipboard fetches check Premium themselves (`link-input`).
                TransferPurpose::Update { .. }
                | TransferPurpose::Diagnostic
                | TransferPurpose::Clipboard { .. }
                // App files go only on a ready link (Premium on both) and only when
                // the receiving app expects them (0.6.0).
                | TransferPurpose::AppFile { .. } => LapseVerdict::Ignore,
            },
            _ => match msg.job() {
                Some(j) => for_finishing(Some(j)),
                None => LapseVerdict::Allow,
            },
        },
        MsgClass::Update | MsgClass::Report | MsgClass::Mesh => LapseVerdict::Ignore,
    }
}
