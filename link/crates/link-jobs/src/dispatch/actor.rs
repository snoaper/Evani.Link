//! The engine's single task: it owns the job lists of one peer pair and handles
//! commands, link events, transfer and executor results, and timers in turn, so no
//! two of them ever race on a job (see `crate::engine` for what it does and why).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use link_proto::{
    DeclineReason, FailReason, GoodbyeReason, JobId, JobOffer, JobResult, JobSize, JobStart,
    JobState, JournalEntry, Msg, ResourceReport, Side, TransferId, TransferPurpose,
};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior};

use super::folders::{self, Layout};
use super::{
    Command, DownCause, EngineConfig, EngineError, EngineEvent, Environment, EventKind,
    ExecCommand, ExecEvent, ExecLimits, ExecOutcome, ExecSpec, Executor, JobRequest, LinkEvent,
    Meter, PREMIUM_ENDED, PeerLink, StartError, SubmitError, TransferError, random_id,
};
use crate::checks::{self, AskState, FreeNow, OfferFacts, Verdict};
use crate::conditions::{self, Gate, SelfPause};
use crate::journal::{self, Journal, SyncAction, now_ms};
use crate::offers::{self, Claim, OfferClock, Queued, RateLimiter, SharedLedger};
use crate::reports::ReportPacer;
use crate::state::{Failure, JobLists, JobRecord, PauseCause, human_secs};

type Key = (Side, JobId);

/// The longest a job may run on this computer, whatever a paired computer asks
/// (24 hours of run time; paused and sleeping time is not counted). A requester
/// that asks for more gets this; the owner's computer is never held for days by a
/// request. The job types' own defaults (blender 12 h) are below it.
pub const MAX_JOB_SECS: u64 = 24 * 60 * 60;

/// The run time a job is allowed, in seconds (never 0, never above
/// [`MAX_JOB_SECS`]): what the requester asked for; else three times its expected
/// run time plus five minutes when it gave an estimate; else the job type's own
/// default (`type_default`, from [`Executor::default_time_limit`]), else one hour.
pub fn resolve_time_limit(asked: u64, expected_secs: u64, type_default: Option<Duration>) -> u64 {
    let secs = if asked > 0 {
        asked
    } else if expected_secs > 0 {
        expected_secs.saturating_mul(3).saturating_add(300)
    } else {
        type_default.map_or(60 * 60, |d| d.as_secs())
    };
    secs.clamp(1, MAX_JOB_SECS)
}

/// Declined offers are kept in memory only, up to this many.
const DECLINED_KEPT: usize = 200;
/// Log lines kept per job for a failure report.
const LAST_LOG: usize = 20;

struct Xfer {
    era: u64,
    abort: AbortHandle,
    meter: watch::Receiver<Meter>,
}

struct ExecCtl {
    era: u64,
    control: mpsc::UnboundedSender<ExecCommand>,
    finished: bool,
}

#[derive(Default)]
struct Runtime {
    transfer: Option<Xfer>,
    exec: Option<ExecCtl>,
    /// Worker: the inputs are in and verified.
    inputs_ready: bool,
    /// Worker: `JobStart` arrived before the inputs were verified.
    start_pending: bool,
    last_heartbeat: Option<Instant>,
    unsaved: u32,
    asking: bool,
    rate_ok: bool,
    attempts: u32,
    /// Delete this folder once the job's process has stopped.
    cleanup_after_exec: Option<PathBuf>,
    last_log: Vec<String>,
}

struct Job {
    rec: JobRecord,
    rt: Runtime,
}

enum Internal {
    Xfer {
        key: Key,
        era: u64,
        result: Result<TransferId, TransferError>,
    },
    Exec {
        job: JobId,
        era: u64,
        ev: Option<ExecEvent>,
    },
    ExecStartFailed {
        job: JobId,
        era: u64,
        error: String,
    },
    Ask {
        job: JobId,
        answer: Option<bool>,
    },
    Grace {
        job: JobId,
        era: u64,
    },
    Cleaned {
        key: Key,
        path: PathBuf,
        result: Result<(), String>,
    },
    /// A transfer broke with "link down" while the link still counted as up: look
    /// again shortly (see [`Actor::recheck_link_pause`]).
    LinkRecheck {
        key: Key,
    },
}

/// How long after a transfer broke on a link that still counts as up the job is
/// looked at again. If the link really went, its down event comes first.
const LINK_RECHECK: Duration = Duration::from_secs(1);

enum Dir {
    Send(TransferId),
    Receive(Option<TransferId>),
}

pub(crate) struct Actor<L, X> {
    cfg: EngineConfig,
    link: Arc<L>,
    exec: Arc<X>,
    env: Arc<dyn Environment>,
    ledger: SharedLedger,
    journal: Journal,
    layout: Layout,
    events: broadcast::Sender<EngineEvent>,
    jobs: BTreeMap<Key, Job>,
    link_up: bool,
    awaiting_full_sync: bool,
    peer_version: Option<String>,
    relayed: bool,
    peer_asleep: bool,
    peer_caps: Option<link_proto::CapabilityReport>,
    offer_clock: OfferClock,
    in_rate: RateLimiter,
    out_rate: RateLimiter,
    internal_tx: mpsc::UnboundedSender<Internal>,
    internal_rx: Option<mpsc::UnboundedReceiver<Internal>>,
    tasks: JoinSet<()>,
    premium_ok: Option<bool>,
    gate: Option<Gate>,
    pacer: ReportPacer,
    last_check: Option<Instant>,
    last_tick: Instant,
    era: u64,
}

/// Cut `s` to at most `max` characters.
fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// End a sentence with a full stop.
fn sentence(s: &str) -> String {
    let s = s.trim();
    if s.ends_with(['.', '!', '?', '…']) {
        s.to_string()
    } else {
        format!("{s}.")
    }
}

/// "7 days", "5 seconds".
fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 86_400 && s.is_multiple_of(86_400) {
        let days = s / 86_400;
        format!("{days} day{}", if days == 1 { "" } else { "s" })
    } else {
        human_secs(s)
    }
}

fn decline_from_code(code: &str) -> DeclineReason {
    DeclineReason::ALL
        .into_iter()
        .find(|r| r.code() == code)
        .unwrap_or(DeclineReason::Busy)
}

impl<L: PeerLink, X: Executor> Actor<L, X> {
    pub(crate) fn new(
        cfg: EngineConfig,
        link: Arc<L>,
        exec: Arc<X>,
        env: Arc<dyn Environment>,
        ledger: SharedLedger,
        events: broadcast::Sender<EngineEvent>,
    ) -> Result<Self, StartError> {
        let layout = Layout::new(&cfg.data_dir, &cfg.peer_id);
        let journal = Journal::open(&layout.journal)?;
        let _ = std::fs::create_dir_all(&layout.sent);
        let _ = std::fs::create_dir_all(&layout.work);
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        let t = cfg.timings;
        Ok(Actor {
            in_rate: RateLimiter::new(cfg.offer_burst, cfg.offer_every),
            out_rate: RateLimiter::new(cfg.offer_burst, cfg.offer_every),
            pacer: ReportPacer::new(t.report_min_gap, t.report_max_gap),
            cfg,
            link,
            exec,
            env,
            ledger,
            journal,
            layout,
            events,
            jobs: BTreeMap::new(),
            link_up: false,
            awaiting_full_sync: false,
            peer_version: None,
            relayed: false,
            peer_asleep: false,
            peer_caps: None,
            offer_clock: OfferClock::default(),
            internal_tx,
            internal_rx: Some(internal_rx),
            tasks: JoinSet::new(),
            premium_ok: None,
            gate: None,
            last_check: None,
            last_tick: Instant::now(),
            era: 0,
        })
    }

    pub(crate) async fn run(mut self, mut cmd_rx: mpsc::Receiver<Command>) {
        let Some(mut internal_rx) = self.internal_rx.take() else {
            return;
        };
        let (in_tx, mut in_rx) = mpsc::unbounded_channel();
        let link = self.link.clone();
        self.tasks.spawn(async move {
            while let Some(ev) = link.recv().await {
                if in_tx.send(ev).is_err() {
                    break;
                }
            }
        });
        self.replay();
        let mut tick = tokio::time::interval(self.cfg.timings.tick);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut inbound_open = true;
        loop {
            tokio::select! {
                c = cmd_rx.recv() => match c {
                    Some(c) => {
                        if self.on_command(c).await {
                            break;
                        }
                    }
                    None => break,
                },
                e = in_rx.recv(), if inbound_open => match e {
                    Some(e) => self.on_link(e).await,
                    None => {
                        inbound_open = false;
                        self.on_down(DownCause::Offline).await;
                    }
                },
                Some(i) = internal_rx.recv() => self.on_internal(i).await,
                _ = tick.tick() => self.on_tick().await,
            }
        }
        self.save_all();
    }

    // -----------------------------------------------------------------------
    // Small helpers
    // -----------------------------------------------------------------------

    fn me(&self) -> &str {
        &self.cfg.my_name
    }

    fn peer(&self) -> &str {
        &self.cfg.peer_name
    }

    fn emit(&self, job: Option<JobId>, role: Option<Side>, kind: EventKind) {
        let _ = self.events.send(EngineEvent { job, role, kind });
    }

    fn folder_of(&self, key: Key) -> PathBuf {
        match key.0 {
            Side::Requester => self.layout.sent_job(key.1),
            Side::Worker => self.layout.work_job(key.1),
        }
    }

    /// Journal the record (fsync) and report a state change.
    fn changed(&mut self, key: Key, from: JobState) {
        let me = self.cfg.my_name.clone();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        j.rt.unsaved = 0;
        let declined_worker = key.0 == Side::Worker && j.rec.state == JobState::Declined;
        if declined_worker {
            // Declined offers are never journaled (nothing to carry on with).
            let _ = self.journal.forget(key.0, key.1);
        } else if key.0 == Side::Worker && j.rec.state == JobState::Offered {
            // An offer being decided is not journaled either.
        } else if let Err(e) = self.journal.write(&j.rec, true) {
            tracing::error!(error = %e, "job journal write failed");
        }
        if j.rec.state != from {
            let line = j.rec.status_line(&me);
            tracing::info!(job = %key.1.short(), role = ?key.0, from = from.tag(), to = j.rec.state.tag(), "job state");
            let ev = EngineEvent {
                job: Some(key.1),
                role: Some(key.0),
                kind: EventKind::State {
                    from,
                    to: j.rec.state,
                    line,
                },
            };
            let _ = self.events.send(ev);
        }
    }

    fn save_all(&mut self) {
        for j in self.jobs.values() {
            let skip = j.rec.role == Side::Worker
                && matches!(j.rec.state, JobState::Offered | JobState::Declined);
            if !skip {
                let _ = self.journal.write(&j.rec, true);
            }
        }
    }

    /// The next sequence number for a job (SPEC 5.7), journaled every
    /// `SEQ_CHECKPOINT` messages.
    fn seq(&mut self, key: Key) -> u32 {
        let Some(j) = self.jobs.get_mut(&key) else {
            return 0;
        };
        let s = j.rec.next_seq();
        j.rt.unsaved += 1;
        if j.rt.unsaved >= journal::SEQ_CHECKPOINT {
            j.rt.unsaved = 0;
            if let Err(e) = self.journal.write(&j.rec, false) {
                tracing::error!(error = %e, "job journal write failed");
            }
        }
        s
    }

    async fn send(&mut self, msg: Msg) -> bool {
        if !self.link_up {
            return false;
        }
        match self.link.send(msg).await {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(error = %e, "message not sent");
                false
            }
        }
    }

    fn cleanup(&mut self, key: Key, path: PathBuf) {
        let tx = self.internal_tx.clone();
        self.tasks.spawn(async move {
            let result = folders::remove_dir(path.clone()).await;
            let _ = tx.send(Internal::Cleaned { key, path, result });
        });
    }

    fn start_transfer(&mut self, key: Key, dir: Dir, purpose: TransferPurpose, folder: PathBuf) {
        self.era += 1;
        let era = self.era;
        let (mtx, mrx) = watch::channel(Meter::default());
        let link = self.link.clone();
        let tx = self.internal_tx.clone();
        let abort = self.tasks.spawn(async move {
            let result = match dir {
                Dir::Send(id) => link
                    .send_folder(id, purpose, folder, mtx)
                    .await
                    .map(|()| id),
                Dir::Receive(expect) => link.receive_folder(expect, purpose, folder, mtx).await,
            };
            let _ = tx.send(Internal::Xfer { key, era, result });
        });
        if let Some(j) = self.jobs.get_mut(&key) {
            if let Some(old) = j.rt.transfer.take() {
                old.abort.abort();
            }
            j.rt.transfer = Some(Xfer {
                era,
                abort,
                meter: mrx,
            });
        } else {
            abort.abort();
        }
    }

    fn stop_transfer(&mut self, key: Key) {
        if let Some(j) = self.jobs.get_mut(&key)
            && let Some(x) = j.rt.transfer.take()
        {
            x.abort.abort();
        }
    }

    // -----------------------------------------------------------------------
    // Start: journal replay (SPEC 5.7, SPEC 8 "App or daemon crash, restart")
    // -----------------------------------------------------------------------

    fn replay(&mut self) {
        let rep = match self.journal.replay() {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "job journal could not be read");
                return;
            }
        };
        for d in &rep.damaged {
            self.emit(
                None,
                None,
                EventKind::Notice {
                    message: format!("A damaged job record was set aside: {}.", d.display()),
                },
            );
        }
        let now = now_ms();
        let inow = Instant::now();
        let history = self.cfg.timings.history.as_millis() as u64;
        let mut resumed = 0u32;
        for r in rep.jobs {
            let mut rec = r.record;
            let key = (rec.role, rec.job);
            if rec.is_ended() {
                if now.saturating_sub(rec.updated_ms) > history {
                    let _ = self.journal.forget(key.0, key.1);
                    continue;
                }
                // A folder a cleanup did not finish (the requester keeps its result).
                let folder = self.folder_of(key);
                let keep = rec.role == Side::Requester && rec.state == JobState::Done;
                if !keep && folder.exists() {
                    self.cleanup(key, folder);
                }
                self.jobs.insert(
                    key,
                    Job {
                        rec,
                        rt: Runtime::default(),
                    },
                );
                continue;
            }
            let claim = Claim::of(&rec.offer);
            let peer_id = self.cfg.peer_id.clone();
            let mut launch = false;
            match (rec.role, rec.effective()) {
                (Side::Requester, JobState::Offered) => self.offer_clock.start(rec.job, inow),
                (Side::Requester, JobState::Queued) => {}
                (Side::Requester, JobState::Accepted) => {
                    let _ = rec.move_to(JobState::Sending, now);
                    let _ = rec.pause(PauseCause::Restart, now);
                }
                (Side::Requester, _) => {
                    if rec.state != JobState::Paused
                        || rec.pause.is_some_and(|c| c.ends_with_link())
                    {
                        let _ = rec.pause(PauseCause::Restart, now);
                    }
                }
                (Side::Worker, JobState::Offered) => {
                    // Never answered: the requester's 30 s rule settles it.
                    let _ = self.journal.forget(key.0, key.1);
                    continue;
                }
                (Side::Worker, JobState::Queued) => {
                    offers::lock(&self.ledger).enqueue(Queued {
                        peer: peer_id,
                        job: rec.job,
                        expected_secs: rec.offer.expected_secs,
                        claim,
                    });
                }
                (Side::Worker, JobState::Accepted) => {
                    offers::lock(&self.ledger).reserve(
                        &peer_id,
                        rec.job,
                        claim,
                        inow,
                        self.cfg.timings.reservation,
                    );
                }
                (Side::Worker, JobState::Sending) => {
                    let mut l = offers::lock(&self.ledger);
                    l.reserve(&peer_id, rec.job, claim, inow, self.cfg.timings.reservation);
                    l.inputs_arriving(&peer_id, rec.job);
                    drop(l);
                    let _ = rec.pause(PauseCause::Restart, now);
                }
                (Side::Worker, JobState::Running) => {
                    if self.exec.resumable(&rec.job_type) && rec.start.is_some() {
                        rec.resume_if_paused(now);
                        offers::lock(&self.ledger).start_running(
                            &peer_id,
                            rec.job,
                            claim,
                            Duration::from_secs(rec.offer.expected_secs),
                            inow,
                        );
                        launch = true;
                        resumed += 1;
                    } else {
                        let msg = format!(
                            "The job stopped when Evani.Link restarted on {}, and this kind of job can't carry on from where it was.",
                            self.me()
                        );
                        rec.failure = Some(Failure {
                            reason: FailReason::Lost,
                            message: msg.clone(),
                            last_log: Vec::new(),
                        });
                        let _ = rec.end_with(
                            JobState::Failed,
                            None,
                            FailReason::Lost.code(),
                            &msg,
                            now,
                        );
                        let folder = self.folder_of(key);
                        self.cleanup(key, folder);
                    }
                }
                (Side::Worker, _) => {
                    // Returning: the result is held until the requester is back.
                    if rec.state != JobState::Paused
                        || rec.pause.is_some_and(|c| c.ends_with_link())
                    {
                        let _ = rec.pause(PauseCause::Restart, now);
                    }
                }
            }
            if let Err(e) = self.journal.write(&rec, true) {
                tracing::error!(error = %e, "job journal write failed");
            }
            self.jobs.insert(
                key,
                Job {
                    rec,
                    rt: Runtime::default(),
                },
            );
            if launch {
                self.launch_exec(key, true);
            }
        }
        if resumed > 0 {
            self.emit(
                None,
                None,
                EventKind::Notice {
                    message: format!(
                        "Evani.Link restarted. {resumed} job{} resumed.",
                        if resumed == 1 { "" } else { "s" }
                    ),
                },
            );
        }
    }

    // -----------------------------------------------------------------------
    // Commands
    // -----------------------------------------------------------------------

    /// Returns `true` to stop.
    async fn on_command(&mut self, c: Command) -> bool {
        match c {
            Command::Submit { req, size, reply } => {
                let r = self.submit(req, size).await;
                let _ = reply.send(r);
            }
            Command::Cancel {
                role,
                job,
                reason,
                reply,
            } => {
                let key = (role, job);
                let r = match self.jobs.get(&key) {
                    None => Err(EngineError::NoSuchJob),
                    Some(j) if j.rec.is_ended() => Err(EngineError::AlreadyEnded),
                    Some(_) => {
                        let reason = reason.trim();
                        let msg = if reason.is_empty() {
                            format!("Cancelled on {}.", self.me())
                        } else {
                            sentence(&format!(
                                "Cancelled on {}: {}",
                                self.me(),
                                clip(reason, 300)
                            ))
                        };
                        self.cancel_job(key, role, "cancelled", msg.clone(), Some(msg))
                            .await;
                        Ok(())
                    }
                };
                let _ = reply.send(r);
            }
            Command::Lists { reply } => {
                let mut lists = JobLists::default();
                for ((role, _), j) in &self.jobs {
                    match role {
                        Side::Requester => lists.sent.push(j.rec.clone()),
                        Side::Worker => lists.running_for_others.push(j.rec.clone()),
                    }
                }
                lists.sent.sort_by_key(|r| r.created_ms);
                lists.running_for_others.sort_by_key(|r| r.created_ms);
                let _ = reply.send(lists);
            }
            Command::Sleep { reply } => {
                // SPEC 8.1: stop transfers at a chunk boundary and save the journal.
                let now = now_ms();
                let keys: Vec<Key> = self.jobs.keys().copied().collect();
                for key in keys {
                    let moving = self.jobs.get(&key).is_some_and(|j| {
                        !j.rec.is_ended()
                            && matches!(j.rec.state, JobState::Sending | JobState::Returning)
                    });
                    if moving {
                        self.stop_transfer(key);
                        if let Some(j) = self.jobs.get_mut(&key) {
                            let from = j.rec.state;
                            let _ = j.rec.pause(PauseCause::Link, now);
                            self.changed(key, from);
                        }
                    }
                }
                self.save_all();
                let _ = reply.send(());
            }
            Command::Refresh { reply } => {
                self.periodic().await;
                let _ = reply.send(());
            }
            Command::Shutdown { reply } => {
                self.save_all();
                let _ = reply.send(());
                return true;
            }
        }
        false
    }

    async fn submit(&mut self, req: JobRequest, size: JobSize) -> Result<JobId, SubmitError> {
        let peer = self.peer().to_string();
        if !self.link_up {
            return Err(SubmitError::NotConnected(peer));
        }
        if !self.env.premium().both() {
            return Err(SubmitError::NotEntitled);
        }
        if self.peer_version.as_deref() != Some(self.cfg.my_version.as_str()) {
            return Err(SubmitError::VersionMismatch(peer));
        }
        let job = JobId(random_id());
        let title = if req.title.trim().is_empty() {
            req.job_type.clone()
        } else {
            req.title.clone()
        };
        let mut offer = JobOffer {
            job,
            seq: 0,
            job_type: req.job_type.clone(),
            title,
            requirements: req.requirements.clone(),
            size: size.clone(),
            expected_secs: req.expected_secs,
            deadline_unix: req.deadline_unix,
            credentials: req.credentials.clone(),
            direct_only: req.direct_only,
            params: req.params.clone(),
        };
        checks::offer_is_well_formed(&offer).map_err(SubmitError::BadJob)?;
        match &self.peer_caps {
            None => return Err(SubmitError::NoReport(peer)),
            Some(caps) => {
                checks::peer_can_run(&peer, caps, &offer).map_err(SubmitError::CantRun)?
            }
        }
        if req.direct_only && self.relayed {
            return Err(SubmitError::CantRun(
                DeclineReason::RelayNotAllowed.sentence(&peer),
            ));
        }
        if !self.out_rate.try_take(Instant::now()) {
            return Err(SubmitError::TooMany);
        }
        let dir = self.layout.sent_job(job);
        std::fs::create_dir_all(&dir).map_err(|e| SubmitError::Journal(e.to_string()))?;
        let now = now_ms();
        let mut rec = JobRecord::new(Side::Requester, &peer, offer.clone(), now);
        offer.seq = rec.next_seq();
        rec.offer.seq = offer.seq;
        rec.inputs_dir = req.inputs.clone();
        let or = |asked: u64, default: u64| if asked > 0 { asked } else { default };
        rec.start = Some(JobStart {
            job,
            seq: 0,
            job_type: offer.job_type.clone(),
            params: offer.params.clone(),
            inputs: None,
            // 0 = "not asked": the worker works out the limit (`resolve_time_limit`).
            time_limit_secs: if req.time_limit_secs > 0 {
                req.time_limit_secs
            } else if req.expected_secs > 0 {
                req.expected_secs.saturating_mul(3).saturating_add(300)
            } else {
                0
            },
            memory_limit_bytes: or(req.memory_limit_bytes, req.requirements.ram_bytes),
            disk_limit_bytes: or(
                req.disk_limit_bytes,
                crate::offers::job_disk_bytes(&size, &req.requirements),
            ),
            vram_limit_bytes: or(req.vram_limit_bytes, req.requirements.vram_bytes),
        });
        self.journal
            .write(&rec, true)
            .map_err(|e| SubmitError::Journal(e.to_string()))?;
        let key = (Side::Requester, job);
        let line = rec.status_line(self.me());
        self.jobs.insert(
            key,
            Job {
                rec,
                rt: Runtime::default(),
            },
        );
        self.emit(
            Some(job),
            Some(Side::Requester),
            EventKind::State {
                from: JobState::Offered,
                to: JobState::Offered,
                line,
            },
        );
        self.offer_clock.start(job, Instant::now());
        self.send(Msg::JobOffer(offer)).await;
        Ok(job)
    }

    /// End a job as cancelled (SPEC 5.5): stop its transfer and process, release
    /// what it held, journal who cancelled and why, tell the other computer if
    /// `notify` is set, and delete the job's folder (after its process stopped).
    async fn cancel_job(
        &mut self,
        key: Key,
        by: Side,
        code: &str,
        message: String,
        notify: Option<String>,
    ) {
        let now = now_ms();
        self.stop_transfer(key);
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if j.rec.is_ended() {
            return;
        }
        let from = j.rec.state;
        if let Err(e) = j
            .rec
            .end_with(JobState::Cancelled, Some(by), code, &message, now)
        {
            tracing::warn!(error = %e, "cancel refused by the state table");
            return;
        }
        let mut exec_live = false;
        if let Some(e) = &j.rt.exec
            && !e.finished
        {
            exec_live = true;
            let _ = e.control.send(ExecCommand::Cancel);
        }
        let exec_gen = j.rt.exec.as_ref().map(|e| e.era).unwrap_or(0);
        self.offer_clock.answered(key.1);
        if key.0 == Side::Worker {
            offers::lock(&self.ledger).release(&self.cfg.peer_id, key.1);
        }
        self.changed(key, from);
        if let Some(reason) = notify {
            let seq = self.seq(key);
            self.send(Msg::JobCancel {
                job: key.1,
                seq,
                by,
                reason,
            })
            .await;
        }
        let folder = self.folder_of(key);
        if exec_live {
            if let Some(j) = self.jobs.get_mut(&key) {
                j.rt.cleanup_after_exec = Some(folder);
            }
            let tx = self.internal_tx.clone();
            let grace = self.cfg.timings.cancel_grace;
            let job = key.1;
            self.tasks.spawn(async move {
                tokio::time::sleep(grace).await;
                let _ = tx.send(Internal::Grace { job, era: exec_gen });
            });
        } else {
            self.cleanup(key, folder);
        }
    }

    // -----------------------------------------------------------------------
    // Link events
    // -----------------------------------------------------------------------

    async fn on_link(&mut self, ev: LinkEvent) {
        match ev {
            LinkEvent::Up {
                peer_version,
                relayed,
            } => self.on_up(peer_version, relayed).await,
            LinkEvent::Down { cause } => self.on_down(cause).await,
            LinkEvent::Path { relayed } => self.on_path(relayed).await,
            LinkEvent::Msg(m) => self.on_msg(m).await,
        }
    }

    async fn on_up(&mut self, peer_version: String, relayed: bool) {
        self.link_up = true;
        self.awaiting_full_sync = true;
        self.peer_version = Some(peer_version);
        self.relayed = relayed;
        self.peer_asleep = false;
        self.pacer.reset();
        let now = now_ms();
        let keys: Vec<Key> = self.jobs.keys().copied().collect();
        for key in keys {
            let Some(j) = self.jobs.get_mut(&key) else {
                continue;
            };
            let link_pause =
                j.rec.state == JobState::Paused && j.rec.pause.is_some_and(|c| c.ends_with_link());
            if !link_pause || (j.rec.offer.direct_only && relayed) {
                continue;
            }
            let from = j.rec.state;
            let _ = j.rec.resume(now);
            self.changed(key, from);
        }
        if self.cfg.send_reports {
            self.send_reports_now().await;
        }
        let entries = self.sync_entries();
        self.send(Msg::JournalSync { entries }).await;
    }

    async fn on_down(&mut self, cause: DownCause) {
        let was_up = self.link_up;
        self.link_up = false;
        if cause == DownCause::Asleep {
            self.peer_asleep = true;
        }
        let pc = if cause == DownCause::Asleep {
            PauseCause::PeerAsleep
        } else {
            PauseCause::Link
        };
        let now = now_ms();
        let keys: Vec<Key> = self.jobs.keys().copied().collect();
        for key in keys {
            let Some(j) = self.jobs.get(&key) else {
                continue;
            };
            if j.rec.is_ended() {
                continue;
            }
            let state = j.rec.state;
            let pause_now = match (key.0, state) {
                (Side::Requester, JobState::Sending | JobState::Running | JobState::Returning) => {
                    true
                }
                (Side::Worker, JobState::Sending | JobState::Returning) => true,
                (_, JobState::Paused) => j.rec.pause.is_some_and(|c| c.ends_with_link()),
                _ => false,
            };
            if !pause_now {
                continue;
            }
            self.stop_transfer(key);
            if let Some(j) = self.jobs.get_mut(&key) {
                let from = j.rec.state;
                let _ = j.rec.pause(pc, now);
                self.changed(key, from);
            }
        }
        if was_up || cause == DownCause::Asleep {
            let peer = self.peer().to_string();
            let message = match cause {
                DownCause::Asleep => {
                    format!("{peer} is asleep. Its jobs continue when it wakes.")
                }
                DownCause::Offline => format!("Reconnecting to {peer}…"),
                DownCause::Quitting => format!("{peer} closed Evani.Link."),
                DownCause::Updating => format!("{peer} is updating Evani.Link."),
            };
            self.emit(None, None, EventKind::Notice { message });
        }
    }

    /// SPEC 6.3: "direct only" jobs pause while the path is relayed.
    async fn on_path(&mut self, relayed: bool) {
        self.relayed = relayed;
        let now = now_ms();
        let keys: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(_, j)| !j.rec.is_ended() && j.rec.offer.direct_only)
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            if relayed {
                let moving = self.jobs.get(&key).is_some_and(|j| {
                    matches!(j.rec.state, JobState::Sending | JobState::Returning)
                });
                if moving {
                    self.stop_transfer(key);
                    if let Some(j) = self.jobs.get_mut(&key) {
                        let from = j.rec.state;
                        let _ = j.rec.pause(PauseCause::Link, now);
                        self.changed(key, from);
                    }
                    let message = format!("Waiting for a direct path to {}.", self.peer());
                    self.emit(Some(key.1), Some(key.0), EventKind::Notice { message });
                }
            } else if self.link_up {
                self.carry_on(key, None).await;
            }
        }
    }

    fn sync_entries(&self) -> Vec<JournalEntry> {
        let now = now_ms();
        let keep = (self.cfg.timings.retention + Duration::from_secs(86_400)).as_millis() as u64;
        self.jobs
            .values()
            .filter(|j| !j.rec.is_ended() || now.saturating_sub(j.rec.updated_ms) < keep)
            .take(1000)
            .map(|j| {
                let progress = j.rt.transfer.as_ref().map(|x| {
                    let m = *x.meter.borrow();
                    (m.done, m.total)
                });
                journal::entry_of(&j.rec, progress)
            })
            .collect()
    }

    async fn send_reports_now(&mut self) {
        let settings = self.env.open_settings();
        let gate = conditions::evaluate(&settings, &self.env.system_state());
        let caps = self.env.capabilities();
        self.send(Msg::Capabilities(caps)).await;
        let os = conditions::open_state(&settings, &gate, self.me());
        self.send(Msg::OpenState(os)).await;
        let r = self.live_report(&gate);
        if self.pacer.should_send(Instant::now(), &r) {
            self.send(Msg::Resources(r)).await;
        }
    }

    fn live_report(&self, gate: &Gate) -> ResourceReport {
        let mut r = self.env.resources();
        let l = offers::lock(&self.ledger).load(Instant::now());
        r.jobs_running = l.running;
        r.jobs_queued = l.queued;
        r.open = gate.is_open();
        r
    }

    // -----------------------------------------------------------------------
    // Messages
    // -----------------------------------------------------------------------

    async fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Capabilities(c) => {
                self.peer_caps = Some(c);
                self.emit(None, None, EventKind::PeerCapabilities);
            }
            Msg::Goodbye { reason } => {
                let cause = match reason {
                    GoodbyeReason::Sleeping => DownCause::Asleep,
                    GoodbyeReason::Updating => DownCause::Updating,
                    GoodbyeReason::Quitting => DownCause::Quitting,
                    GoodbyeReason::Paused => DownCause::Offline,
                };
                self.on_down(cause).await;
            }
            Msg::JournalSync { entries } => self.on_sync(entries).await,
            Msg::JobOffer(o) => self.on_offer(o).await,
            Msg::CredentialGrant {
                job,
                seq,
                name,
                mut secret,
            } => {
                // Off in 1.0 (BUILD-PLAN 3.2): wipe the bytes, refuse, say so.
                secret.fill(0);
                std::hint::black_box(&secret);
                drop(secret);
                self.on_grant(job, seq, name).await;
            }
            Msg::JobStart(s) => self.on_start(s).await,
            Msg::ResultAck { job, seq } => self.on_ack(job, seq).await,
            Msg::JobCancel {
                job,
                seq,
                by,
                reason,
            } => self.on_remote_cancel(job, seq, by, reason).await,
            Msg::JobAccept { job, seq, .. } => self.on_accept(job, seq).await,
            Msg::JobQueued {
                job,
                seq,
                position,
                estimate_secs,
            } => self.on_queued(job, seq, position, estimate_secs),
            Msg::JobDecline {
                job,
                seq,
                reason,
                message,
            } => self.on_decline(job, seq, reason, message),
            Msg::JobProgress {
                job,
                seq,
                permille,
                note,
            } => {
                let key = (Side::Requester, job);
                let Some(j) = self.jobs.get_mut(&key) else {
                    return;
                };
                if !j.rec.accept_seq(seq) || j.rec.is_ended() {
                    return;
                }
                j.rec.progress_permille = permille.min(1000);
                j.rec.progress_note = clip(&note, 200);
                j.rt.last_heartbeat = Some(Instant::now());
                let note = j.rec.progress_note.clone();
                let permille = j.rec.progress_permille;
                self.emit(
                    Some(job),
                    Some(Side::Requester),
                    EventKind::Progress { permille, note },
                );
            }
            Msg::JobLog { job, seq, lines } => {
                let key = (Side::Requester, job);
                let Some(j) = self.jobs.get_mut(&key) else {
                    return;
                };
                if !j.rec.accept_seq(seq) || j.rec.is_ended() {
                    return;
                }
                let lines: Vec<String> = lines
                    .iter()
                    .rev()
                    .take(50)
                    .rev()
                    .map(|l| clip(l, 1000))
                    .collect();
                j.rt.last_log.extend(lines.iter().cloned());
                let excess = j.rt.last_log.len().saturating_sub(LAST_LOG);
                j.rt.last_log.drain(..excess);
                self.emit(Some(job), Some(Side::Requester), EventKind::Log { lines });
            }
            Msg::JobHeartbeat { job, seq } => {
                if let Some(j) = self.jobs.get_mut(&(Side::Requester, job))
                    && j.rec.accept_seq(seq)
                {
                    j.rt.last_heartbeat = Some(Instant::now());
                }
            }
            Msg::JobResult(r) => self.on_result(r),
            Msg::JobFailed {
                job,
                seq,
                reason,
                message,
                last_log,
            } => self.on_failed(job, seq, reason, message, last_log),
            // Other messages belong to other parts of the agent.
            _ => {}
        }
    }

    // --- Worker side --------------------------------------------------------

    async fn on_offer(&mut self, o: JobOffer) {
        let key = (Side::Worker, o.job);
        if let Some(j) = self.jobs.get_mut(&key) {
            if j.rec.accept_seq(o.seq) {
                // The same offer again (the answer was lost): answer again.
                self.resend_answer(key).await;
            }
            return;
        }
        if let Err(message) = checks::offer_is_well_formed(&o) {
            self.send(Msg::JobDecline {
                job: o.job,
                seq: 1,
                reason: DeclineReason::MissingCapability,
                message,
            })
            .await;
            return;
        }
        let rate_ok = self.in_rate.try_take(Instant::now());
        let mut rec = JobRecord::new(Side::Worker, self.peer(), o.clone(), now_ms());
        rec.accept_seq(o.seq);
        let line = rec.status_line(self.me());
        self.jobs.insert(
            key,
            Job {
                rec,
                rt: Runtime {
                    rate_ok,
                    ..Runtime::default()
                },
            },
        );
        self.emit(
            Some(o.job),
            Some(Side::Worker),
            EventKind::State {
                from: JobState::Offered,
                to: JobState::Offered,
                line,
            },
        );
        let ask = if self.env.open_settings().conditions.ask_each_job {
            AskState::Pending
        } else {
            AskState::NotNeeded
        };
        self.decide_offer(key, ask).await;
        self.trim_declined();
    }

    fn run_checks(&self, key: Key, ask: AskState) -> Option<Verdict> {
        let j = self.jobs.get(&key)?;
        let settings = self.env.open_settings();
        let gate = conditions::evaluate(&settings, &self.env.system_state());
        let caps = self.env.capabilities();
        let res = self.env.resources();
        let premium = self.env.premium();
        let free = FreeNow {
            ram_free_bytes: res.ram_free_bytes,
            vram_free_bytes: res.gpu_free_vram_bytes,
            disk_free_bytes: res.disk_free_bytes,
            jobs_disk_used_bytes: 0,
        };
        let load = offers::lock(&self.ledger).load(Instant::now());
        let missing = j
            .rec
            .offer
            .credentials
            .iter()
            .find(|n| !self.env.holds_credential(n))
            .cloned();
        let facts = OfferFacts {
            worker_name: self.me(),
            my_version: &self.cfg.my_version,
            peer_version: self.peer_version.as_deref().unwrap_or(""),
            own_premium: premium.own,
            peer_premium: premium.peer,
            gate: &gate,
            relayed: self.relayed,
            job_type_check: self.exec.check(&j.rec.offer),
            caps: &caps,
            conditions: &settings.conditions,
            free,
            load,
            // The rate limit is about new offers; a job already queued passed it.
            rate_ok: j.rt.rate_ok || j.rec.state != JobState::Offered,
            missing_credential: missing.as_deref(),
            ask,
        };
        Some(checks::check_offer(&j.rec.offer, &facts))
    }

    async fn decide_offer(&mut self, key: Key, ask: AskState) {
        let Some(verdict) = self.run_checks(key, ask) else {
            return;
        };
        match verdict {
            Verdict::Ask => {
                let Some(j) = self.jobs.get_mut(&key) else {
                    return;
                };
                j.rt.asking = true;
                let offer = j.rec.offer.clone();
                let fut = self.env.ask_user(self.peer(), &offer);
                let tx = self.internal_tx.clone();
                let wait = self.cfg.timings.ask_timeout;
                let job = key.1;
                self.tasks.spawn(async move {
                    let answer = tokio::time::timeout(wait, fut).await.ok().flatten();
                    let _ = tx.send(Internal::Ask { job, answer });
                });
            }
            Verdict::Accept => self.accept_offer(key).await,
            Verdict::Queue => self.queue_offer(key).await,
            Verdict::Decline { reason, message } => {
                let now = now_ms();
                let Some(j) = self.jobs.get_mut(&key) else {
                    return;
                };
                let from = j.rec.state;
                let r = if from == JobState::Queued {
                    j.rec.end_with(
                        JobState::Cancelled,
                        Some(Side::Worker),
                        reason.code(),
                        &message,
                        now,
                    )
                } else {
                    j.rec.end_with(
                        JobState::Declined,
                        Some(Side::Worker),
                        reason.code(),
                        &message,
                        now,
                    )
                };
                if r.is_err() {
                    return;
                }
                offers::lock(&self.ledger).release(&self.cfg.peer_id, key.1);
                self.changed(key, from);
                let seq = self.seq(key);
                let msg = if from == JobState::Queued {
                    Msg::JobCancel {
                        job: key.1,
                        seq,
                        by: Side::Worker,
                        reason: message,
                    }
                } else {
                    Msg::JobDecline {
                        job: key.1,
                        seq,
                        reason,
                        message,
                    }
                };
                self.send(msg).await;
            }
        }
    }

    async fn accept_offer(&mut self, key: Key) {
        let now = now_ms();
        let reservation = self.cfg.timings.reservation;
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let from = j.rec.state;
        if j.rec.move_to(JobState::Accepted, now).is_err() {
            return;
        }
        let claim = Claim::of(&j.rec.offer);
        offers::lock(&self.ledger).reserve(
            &self.cfg.peer_id,
            key.1,
            claim,
            Instant::now(),
            reservation,
        );
        self.changed(key, from);
        let seq = self.seq(key);
        self.send(Msg::JobAccept {
            job: key.1,
            seq,
            reserved_secs: reservation.as_secs().min(u64::from(u32::MAX)) as u32,
        })
        .await;
        self.start_receive_inputs(key);
    }

    fn start_receive_inputs(&mut self, key: Key) {
        let dir = self.layout.work_job(key.1).join("inputs");
        let _ = std::fs::create_dir_all(&dir);
        self.start_transfer(
            key,
            Dir::Receive(None),
            TransferPurpose::JobInputs(key.1),
            dir,
        );
    }

    async fn queue_offer(&mut self, key: Key) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let from = j.rec.state;
        if j.rec.move_to(JobState::Queued, now).is_err() {
            return;
        }
        let (pos, est) = {
            let mut l = offers::lock(&self.ledger);
            let pos = l.enqueue(Queued {
                peer: self.cfg.peer_id.clone(),
                job: key.1,
                expected_secs: j.rec.offer.expected_secs,
                claim: Claim::of(&j.rec.offer),
            });
            l.queue_info(&self.cfg.peer_id, key.1, Instant::now())
                .unwrap_or((pos, 0))
        };
        j.rec.queue_position = Some(pos);
        j.rec.queue_estimate_secs = Some(est);
        self.changed(key, from);
        let seq = self.seq(key);
        self.send(Msg::JobQueued {
            job: key.1,
            seq,
            position: pos,
            estimate_secs: est,
        })
        .await;
    }

    /// The offer came again: give the same answer as before.
    async fn resend_answer(&mut self, key: Key) {
        let Some(j) = self.jobs.get(&key) else {
            return;
        };
        let state = j.rec.effective();
        let (pos, est) = (
            j.rec.queue_position.unwrap_or(1),
            j.rec.queue_estimate_secs.unwrap_or(0),
        );
        if j.rec.is_ended() {
            self.resend_final(key).await;
            return;
        }
        let seq = self.seq(key);
        let msg = match state {
            JobState::Offered => return,
            JobState::Queued => Msg::JobQueued {
                job: key.1,
                seq,
                position: pos,
                estimate_secs: est,
            },
            _ => Msg::JobAccept {
                job: key.1,
                seq,
                reserved_secs: self.cfg.timings.reservation.as_secs() as u32,
            },
        };
        self.send(msg).await;
    }

    async fn on_grant(&mut self, job: JobId, seq: u32, name: String) {
        let name = clip(&name, 100);
        let key = (Side::Worker, job);
        let known = self.jobs.get_mut(&key).map(|j| j.rec.accept_seq(seq));
        if known == Some(false) {
            return;
        }
        tracing::warn!(job = %job.short(), credential = %name, "credential grant refused: grants are off in this version");
        self.emit(
            Some(job),
            Some(Side::Worker),
            EventKind::CredentialGrantRefused { name: name.clone() },
        );
        if known == Some(true) {
            let line = format!(
                "{} refused the sign-in \"{name}\" sent for this job: this version of Evani.Link doesn't pass sign-ins between computers.",
                self.me()
            );
            let seq = self.seq(key);
            self.send(Msg::JobLog {
                job,
                seq,
                lines: vec![line],
            })
            .await;
        }
    }

    async fn on_start(&mut self, s: JobStart) {
        let key = (Side::Worker, s.job);
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(s.seq) {
            return;
        }
        if !matches!(j.rec.effective(), JobState::Accepted | JobState::Sending) {
            return;
        }
        if s.job_type != j.rec.job_type || s.params != j.rec.offer.params {
            let msg = format!(
                "The job was stopped on {} because its start didn't match its offer.",
                self.cfg.my_name
            );
            self.cancel_job(key, Side::Worker, "policy", msg.clone(), Some(msg))
                .await;
            return;
        }
        j.rec.start = Some(s);
        j.rt.start_pending = true;
        let ready = j.rt.inputs_ready;
        if let Err(e) = self.journal.write(&j.rec, true) {
            tracing::error!(error = %e, "job journal write failed");
        }
        if ready {
            self.begin_run(key).await;
        }
    }

    async fn begin_run(&mut self, key: Key) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        j.rt.start_pending = false;
        let from = j.rec.state;
        j.rec.resume_if_paused(now);
        if j.rec.state == JobState::Accepted {
            let _ = j.rec.move_to(JobState::Sending, now);
        }
        if j.rec.move_to(JobState::Running, now).is_err() {
            return;
        }
        let claim = Claim::of(&j.rec.offer);
        let expected = Duration::from_secs(j.rec.offer.expected_secs);
        offers::lock(&self.ledger).start_running(
            &self.cfg.peer_id,
            key.1,
            claim,
            expected,
            Instant::now(),
        );
        self.changed(key, from);
        self.launch_exec(key, false);
    }

    /// The limits the job runs under: what the requester asked, cut down to this
    /// computer's shares (SPEC 4.1, 5.3).
    fn limits_for(&self, start: &JobStart, offer: &JobOffer) -> ExecLimits {
        let settings = self.env.open_settings();
        let share = conditions::share_limits(&self.env.capabilities(), &settings.conditions);
        let memory = if start.memory_limit_bytes > 0 && share.ram_bytes > 0 {
            start.memory_limit_bytes.min(share.ram_bytes)
        } else if share.ram_bytes > 0 {
            share.ram_bytes
        } else {
            start.memory_limit_bytes
        };
        let vram = if start.vram_limit_bytes > 0 && share.vram_bytes > 0 {
            start.vram_limit_bytes.min(share.vram_bytes)
        } else if share.vram_bytes > 0 {
            share.vram_bytes
        } else {
            start.vram_limit_bytes
        };
        // Never less than this computer's own reckoning, headroom included: a
        // requester on 0.2.0 asked for exactly the input size.
        let mut disk = start.disk_limit_bytes.max(Claim::of(offer).disk);
        // Never more than the owner's "Disk space for jobs, at most" setting.
        let mut disk_from_setting = false;
        if let Some(cap) = settings.conditions.max_disk_bytes
            && cap > 0
            && cap < disk
        {
            disk = cap;
            disk_from_setting = true;
        }
        let secs = resolve_time_limit(
            start.time_limit_secs,
            offer.expected_secs,
            self.exec.default_time_limit(&start.job_type),
        );
        ExecLimits {
            time_limit: Duration::from_secs(secs),
            memory_bytes: memory,
            disk_bytes: disk,
            disk_from_setting,
            vram_bytes: vram,
            cpu_percent: share.cpu_percent,
        }
    }

    fn launch_exec(&mut self, key: Key, resume: bool) {
        let Some(j) = self.jobs.get(&key) else {
            return;
        };
        let Some(start) = j.rec.start.clone() else {
            return;
        };
        let limits = self.limits_for(&start, &j.rec.offer);
        let dir = self.layout.work_job(key.1);
        let (inputs, work, result) = (dir.join("inputs"), dir.join("work"), dir.join("result"));
        for d in [&inputs, &work, &result] {
            let _ = std::fs::create_dir_all(d);
        }
        self.era += 1;
        let era = self.era;
        let (control, commands) = mpsc::unbounded_channel();
        if let Some(j) = self.jobs.get_mut(&key) {
            j.rt.exec = Some(ExecCtl {
                era,
                control,
                finished: false,
            });
            j.rt.last_heartbeat = Some(Instant::now());
        }
        let spec = ExecSpec {
            job: key.1,
            job_type: start.job_type,
            params: start.params,
            inputs,
            work,
            result,
            limits,
            resume,
            commands,
        };
        let exec = self.exec.clone();
        let tx = self.internal_tx.clone();
        let job = key.1;
        self.tasks.spawn(async move {
            match exec.start(spec).await {
                Ok(mut events) => {
                    while let Some(ev) = events.recv().await {
                        let last = matches!(ev, ExecEvent::Finished(_));
                        if tx
                            .send(Internal::Exec {
                                job,
                                era,
                                ev: Some(ev),
                            })
                            .is_err()
                            || last
                        {
                            return;
                        }
                    }
                    let _ = tx.send(Internal::Exec { job, era, ev: None });
                }
                Err(error) => {
                    let _ = tx.send(Internal::ExecStartFailed { job, era, error });
                }
            }
        });
    }

    async fn on_exec(&mut self, job: JobId, era: u64, ev: Option<ExecEvent>) {
        let key = (Side::Worker, job);
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let Some(ctl) = &mut j.rt.exec else {
            return;
        };
        if ctl.era != era {
            return;
        }
        if matches!(ev, None | Some(ExecEvent::Finished(_))) {
            ctl.finished = true;
            if let Some(folder) = j.rt.cleanup_after_exec.take() {
                self.cleanup(key, folder);
                return;
            }
        }
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if j.rec.is_ended() {
            return;
        }
        let me = self.cfg.my_name.clone();
        match ev {
            Some(ExecEvent::Progress { permille, note }) => {
                j.rec.progress_permille = permille.min(1000);
                j.rec.progress_note = clip(&note, 200);
                let (permille, note) = (j.rec.progress_permille, j.rec.progress_note.clone());
                let seq = self.seq(key);
                self.send(Msg::JobProgress {
                    job,
                    seq,
                    permille,
                    note: note.clone(),
                })
                .await;
                self.emit(
                    Some(job),
                    Some(Side::Worker),
                    EventKind::Progress { permille, note },
                );
            }
            Some(ExecEvent::Log(lines)) => {
                let lines: Vec<String> = lines
                    .iter()
                    .rev()
                    .take(50)
                    .rev()
                    .map(|l| clip(l, 1000))
                    .collect();
                j.rt.last_log.extend(lines.iter().cloned());
                let excess = j.rt.last_log.len().saturating_sub(LAST_LOG);
                j.rt.last_log.drain(..excess);
                let seq = self.seq(key);
                self.send(Msg::JobLog {
                    job,
                    seq,
                    lines: lines.clone(),
                })
                .await;
                self.emit(Some(job), Some(Side::Worker), EventKind::Log { lines });
            }
            Some(ExecEvent::Finished(ExecOutcome::Succeeded { exit_code, summary })) => {
                self.job_succeeded(key, exit_code, summary).await;
            }
            Some(ExecEvent::Finished(ExecOutcome::Failed {
                reason,
                message,
                last_log,
            })) => {
                self.job_failed(key, reason, sentence(&clip(&message, 500)), last_log)
                    .await;
            }
            Some(ExecEvent::Finished(ExecOutcome::Cancelled)) => {
                let msg = format!("The job was stopped on {me}.");
                self.job_failed(key, FailReason::Other, msg, Vec::new())
                    .await;
            }
            None => {
                let last = j.rt.last_log.clone();
                let msg = format!("The job stopped on {me} without a result.");
                self.job_failed(key, FailReason::Lost, msg, last).await;
            }
        }
    }

    async fn job_succeeded(&mut self, key: Key, exit_code: Option<i32>, summary: String) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let from = j.rec.state;
        j.rec.resume_if_paused(now);
        if j.rec.move_to(JobState::Returning, now).is_err() {
            return;
        }
        j.rec.finished_ms = Some(now);
        j.rec.progress_permille = 1000;
        j.rec.result = Some(JobResult {
            job: key.1,
            seq: 0,
            exit_code,
            result: Some(TransferId(random_id())),
            summary: clip(&summary, 500),
        });
        offers::lock(&self.ledger).release(&self.cfg.peer_id, key.1);
        self.changed(key, from);
        if self.link_up && !self.peer_asleep {
            self.send_result(key).await;
        } else {
            self.hold_result(key);
        }
    }

    /// SPEC 8.1: the requester is away; keep the result until it is back.
    fn hold_result(&mut self, key: Key) {
        let now = now_ms();
        let cause = if self.peer_asleep {
            PauseCause::PeerAsleep
        } else {
            PauseCause::Link
        };
        if let Some(j) = self.jobs.get_mut(&key) {
            let from = j.rec.state;
            if j.rec.pause(cause, now).is_ok() {
                self.changed(key, from);
                self.emit(Some(key.1), Some(Side::Worker), EventKind::ResultHeld);
            }
        }
    }

    async fn send_result(&mut self, key: Key) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let Some(mut r) = j.rec.result.clone() else {
            return;
        };
        let from = j.rec.state;
        j.rec.resume_if_paused(now);
        if from != j.rec.state {
            self.changed(key, from);
        }
        r.seq = self.seq(key);
        let id = r.result.unwrap_or(TransferId(random_id()));
        if !self.send(Msg::JobResult(r)).await {
            self.hold_result(key);
            return;
        }
        let dir = self.layout.work_job(key.1).join("result");
        let _ = std::fs::create_dir_all(&dir);
        self.start_transfer(key, Dir::Send(id), TransferPurpose::JobResult(key.1), dir);
    }

    async fn job_failed(
        &mut self,
        key: Key,
        reason: FailReason,
        message: String,
        last_log: Vec<String>,
    ) {
        let now = now_ms();
        self.stop_transfer(key);
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if j.rec.is_ended() {
            return;
        }
        let last_log: Vec<String> = last_log
            .iter()
            .rev()
            .take(LAST_LOG)
            .rev()
            .map(|l| clip(l, 1000))
            .collect();
        j.rec.failure = Some(Failure {
            reason,
            message: message.clone(),
            last_log: last_log.clone(),
        });
        let from = j.rec.state;
        if j.rec
            .end_with(JobState::Failed, None, reason.code(), &message, now)
            .is_err()
        {
            return;
        }
        let mut exec_live = false;
        if let Some(e) = &j.rt.exec
            && !e.finished
        {
            exec_live = true;
            let _ = e.control.send(ExecCommand::Cancel);
        }
        let exec_gen = j.rt.exec.as_ref().map(|e| e.era).unwrap_or(0);
        offers::lock(&self.ledger).release(&self.cfg.peer_id, key.1);
        self.changed(key, from);
        let seq = self.seq(key);
        self.send(Msg::JobFailed {
            job: key.1,
            seq,
            reason,
            message,
            last_log,
        })
        .await;
        let folder = self.folder_of(key);
        if exec_live {
            if let Some(j) = self.jobs.get_mut(&key) {
                j.rt.cleanup_after_exec = Some(folder);
            }
            let tx = self.internal_tx.clone();
            let grace = self.cfg.timings.cancel_grace;
            let job = key.1;
            self.tasks.spawn(async move {
                tokio::time::sleep(grace).await;
                let _ = tx.send(Internal::Grace { job, era: exec_gen });
            });
        } else {
            self.cleanup(key, folder);
        }
    }

    async fn on_ack(&mut self, job: JobId, seq: u32) {
        let key = (Side::Worker, job);
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(seq) || j.rec.effective() != JobState::Returning {
            return;
        }
        self.result_delivered(key);
    }

    /// SPEC 5.4 step 4: the requester has the result; delete the job folder.
    fn result_delivered(&mut self, key: Key) {
        let now = now_ms();
        self.stop_transfer(key);
        let message = format!("The result was delivered to {}.", self.peer());
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let from = j.rec.state;
        if j.rec
            .end_with(JobState::Done, None, "done", &message, now)
            .is_err()
        {
            return;
        }
        self.changed(key, from);
        let folder = self.folder_of(key);
        self.cleanup(key, folder);
    }

    async fn on_remote_cancel(&mut self, job: JobId, seq: u32, by: Side, reason: String) {
        // The canceller's own job: a requester's cancel is about my worker record.
        let key = match by {
            Side::Requester => (Side::Worker, job),
            Side::Worker => (Side::Requester, job),
        };
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(seq) || j.rec.is_ended() {
            return;
        }
        let reason = reason.trim();
        let message = if reason.is_empty() {
            format!("Cancelled on {}.", self.cfg.peer_name)
        } else {
            sentence(&clip(reason, 400))
        };
        // SPEC 2.7: a Premium lapse cancels unstarted jobs `not_entitled` on both
        // lists. Whichever side notices the lapse first cancels and tells the other
        // (`JobCancel` carries only the sentence), so the other side must keep the
        // lapse's code, not record a plain cancel.
        let code = if reason == PREMIUM_ENDED {
            DeclineReason::NotEntitled.code()
        } else {
            "cancelled"
        };
        self.cancel_job(key, by, code, message, None).await;
    }

    // --- Requester side -----------------------------------------------------

    async fn on_accept(&mut self, job: JobId, seq: u32) {
        let key = (Side::Requester, job);
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(seq) {
            return;
        }
        if j.rec.is_ended() {
            // Accepted after this side gave up (no reply): release the worker.
            self.resend_final(key).await;
            return;
        }
        if !matches!(j.rec.state, JobState::Offered | JobState::Queued) {
            return;
        }
        self.offer_clock.answered(job);
        let from = j.rec.state;
        if j.rec.move_to(JobState::Accepted, now).is_err() {
            return;
        }
        self.changed(key, from);
        if let Some(j) = self.jobs.get_mut(&key) {
            let _ = j.rec.move_to(JobState::Sending, now);
        }
        self.changed(key, JobState::Accepted);
        self.start_send_inputs(key);
    }

    fn start_send_inputs(&mut self, key: Key) {
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let folder = match &j.rec.inputs_dir {
            Some(d) => d.clone(),
            None => {
                let d = self.layout.sent_job(key.1).join("no-inputs");
                let _ = std::fs::create_dir_all(&d);
                d
            }
        };
        // One transfer ID for the job's inputs, kept across attempts so the
        // transfer resumes from verified chunks.
        let id = match j.rec.start.as_mut() {
            Some(s) => *s.inputs.get_or_insert_with(|| TransferId(random_id())),
            None => TransferId(random_id()),
        };
        self.start_transfer(
            key,
            Dir::Send(id),
            TransferPurpose::JobInputs(key.1),
            folder,
        );
    }

    fn on_queued(&mut self, job: JobId, seq: u32, position: u32, estimate_secs: u64) {
        let key = (Side::Requester, job);
        let now = now_ms();
        let me = self.cfg.my_name.clone();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(seq) {
            return;
        }
        let from = j.rec.state;
        match from {
            JobState::Offered => {
                if j.rec.move_to(JobState::Queued, now).is_err() {
                    return;
                }
            }
            JobState::Queued => {}
            _ => return,
        }
        self.offer_clock.answered(job);
        j.rec.queue_position = Some(position);
        j.rec.queue_estimate_secs = Some(estimate_secs);
        if from == JobState::Queued {
            let line = j.rec.status_line(&me);
            let _ = self.journal.write(&j.rec, false);
            self.emit(
                Some(job),
                Some(Side::Requester),
                EventKind::State {
                    from,
                    to: JobState::Queued,
                    line,
                },
            );
        } else {
            self.changed(key, from);
        }
    }

    fn on_decline(&mut self, job: JobId, seq: u32, reason: DeclineReason, message: String) {
        let key = (Side::Requester, job);
        let now = now_ms();
        let peer = self.cfg.peer_name.clone();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(seq) {
            return;
        }
        let from = j.rec.state;
        let message = if message.trim().is_empty() {
            reason.sentence(&peer)
        } else {
            sentence(&clip(&message, 400))
        };
        let r = match from {
            JobState::Offered => j.rec.end_with(
                JobState::Declined,
                Some(Side::Worker),
                reason.code(),
                &message,
                now,
            ),
            JobState::Queued => j.rec.end_with(
                JobState::Cancelled,
                Some(Side::Worker),
                reason.code(),
                &message,
                now,
            ),
            _ => return,
        };
        if r.is_err() {
            return;
        }
        self.offer_clock.answered(job);
        self.changed(key, from);
        let folder = self.folder_of(key);
        self.cleanup(key, folder);
    }

    fn on_result(&mut self, r: JobResult) {
        let key = (Side::Requester, r.job);
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(r.seq) || j.rec.is_ended() {
            return;
        }
        if !matches!(j.rec.effective(), JobState::Running | JobState::Returning) {
            return;
        }
        let from = j.rec.state;
        j.rec.resume_if_paused(now);
        if j.rec.state == JobState::Running && j.rec.move_to(JobState::Returning, now).is_err() {
            return;
        }
        j.rec.progress_permille = 1000;
        j.rec.result = Some(JobResult {
            summary: clip(&r.summary, 500),
            ..r.clone()
        });
        j.rt.attempts = 0;
        self.changed(key, from);
        let into = self.layout.sent_job(key.1).join("result.partial");
        let _ = std::fs::create_dir_all(&into);
        self.start_transfer(
            key,
            Dir::Receive(r.result),
            TransferPurpose::JobResult(key.1),
            into,
        );
    }

    fn on_failed(
        &mut self,
        job: JobId,
        seq: u32,
        reason: FailReason,
        message: String,
        last_log: Vec<String>,
    ) {
        let key = (Side::Requester, job);
        let now = now_ms();
        let peer = self.cfg.peer_name.clone();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if !j.rec.accept_seq(seq) || j.rec.is_ended() {
            return;
        }
        let message = if message.trim().is_empty() {
            format!("The job failed on {peer}.")
        } else {
            sentence(&clip(&message, 500))
        };
        j.rec.failure = Some(Failure {
            reason,
            message: message.clone(),
            last_log: last_log
                .iter()
                .rev()
                .take(LAST_LOG)
                .rev()
                .map(|l| clip(l, 1000))
                .collect(),
        });
        let from = j.rec.state;
        if j.rec
            .end_with(JobState::Failed, None, reason.code(), &message, now)
            .is_err()
        {
            return;
        }
        self.stop_transfer(key);
        self.changed(key, from);
        let folder = self.folder_of(key);
        self.cleanup(key, folder);
    }

    // -----------------------------------------------------------------------
    // Transfers
    // -----------------------------------------------------------------------

    async fn on_xfer(&mut self, key: Key, era: u64, result: Result<TransferId, TransferError>) {
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if j.rt.transfer.as_ref().map(|x| x.era) != Some(era) {
            return;
        }
        j.rt.transfer = None;
        if j.rec.is_ended() {
            return;
        }
        match (key.0, j.rec.effective(), result) {
            (Side::Requester, JobState::Sending, Ok(id)) => self.inputs_sent(key, id).await,
            (Side::Requester, JobState::Returning, Ok(_)) => self.result_received(key).await,
            (Side::Worker, JobState::Accepted | JobState::Sending, Ok(_)) => {
                self.inputs_received(key).await
            }
            (Side::Worker, JobState::Returning, Ok(_)) => {
                if let Some(j) = self.jobs.get_mut(&key) {
                    j.rt.attempts = 0;
                }
            }
            (_, _, Err(e)) => self.transfer_failed(key, e).await,
            _ => {}
        }
    }

    async fn inputs_sent(&mut self, key: Key, id: TransferId) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let from = j.rec.state;
        j.rec.resume_if_paused(now);
        if j.rec.move_to(JobState::Running, now).is_err() {
            return;
        }
        j.rt.attempts = 0;
        let Some(mut start) = j.rec.start.clone() else {
            return;
        };
        start.inputs = Some(id);
        if let Some(s) = j.rec.start.as_mut() {
            s.inputs = Some(id);
        }
        self.changed(key, from);
        start.seq = self.seq(key);
        self.send(Msg::JobStart(start)).await;
    }

    /// Requester, `Running` after a reconnect while the worker still waits for
    /// `JobStart` (it was lost with the link).
    async fn resend_start(&mut self, key: Key) {
        let Some(j) = self.jobs.get(&key) else {
            return;
        };
        let Some(mut start) = j.rec.start.clone() else {
            return;
        };
        start.seq = self.seq(key);
        self.send(Msg::JobStart(start)).await;
    }

    async fn result_received(&mut self, key: Key) {
        let now = now_ms();
        let dir = self.layout.sent_job(key.1);
        let partial = dir.join("result.partial");
        let done = dir.join("result");
        let moved = if partial.exists() {
            folders::replace_dir(&partial, &done)
        } else {
            std::fs::create_dir_all(&done)
        };
        if let Err(e) = moved {
            self.transfer_failed(key, TransferError::Failed(e.to_string()))
                .await;
            return;
        }
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        let from = j.rec.state;
        j.rec.result_dir = Some(done.clone());
        if j.rec
            .end_with(
                JobState::Done,
                None,
                "done",
                "Done. The result is ready.",
                now,
            )
            .is_err()
        {
            return;
        }
        // Journaled (fsync) before the ack, so a crash can't lose a result the
        // worker then deletes.
        self.changed(key, from);
        let seq = self.seq(key);
        self.send(Msg::ResultAck { job: key.1, seq }).await;
        self.emit(
            Some(key.1),
            Some(Side::Requester),
            EventKind::ResultReady { dir: done },
        );
    }

    async fn inputs_received(&mut self, key: Key) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        j.rt.inputs_ready = true;
        j.rt.attempts = 0;
        let from = j.rec.state;
        if from == JobState::Accepted {
            let _ = j.rec.move_to(JobState::Sending, now);
            offers::lock(&self.ledger).inputs_arriving(&self.cfg.peer_id, key.1);
            self.changed(key, from);
        }
        let pending = self
            .jobs
            .get(&key)
            .is_some_and(|j| j.rt.start_pending && j.rec.start.is_some());
        if pending {
            self.begin_run(key).await;
        }
    }

    async fn transfer_failed(&mut self, key: Key, e: TransferError) {
        let now = now_ms();
        let attempts_allowed = self.cfg.timings.transfer_attempts;
        let link_up = self.link_up;
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        j.rt.attempts += 1;
        let state = j.rec.effective();
        if !link_up || e == TransferError::LinkDown {
            if matches!(j.rec.state, JobState::Sending | JobState::Returning) {
                let from = j.rec.state;
                let _ = j.rec.pause(PauseCause::Link, now);
                self.changed(key, from);
            }
            if link_up {
                // The connection under the transfer went (it was replaced) but this
                // side saw no link down, so no link up and no journal comparison
                // will come to carry the job on. Look again shortly.
                let tx = self.internal_tx.clone();
                self.tasks.spawn(async move {
                    tokio::time::sleep(LINK_RECHECK).await;
                    let _ = tx.send(Internal::LinkRecheck { key });
                });
            }
            return;
        }
        if j.rt.attempts < attempts_allowed {
            tracing::info!(job = %key.1.short(), error = %e, "transfer failed; trying again");
            match (key.0, state) {
                (Side::Requester, JobState::Sending) => self.start_send_inputs(key),
                (Side::Requester, JobState::Returning) => {
                    let expect = j.rec.result.as_ref().and_then(|r| r.result);
                    let into = self.layout.sent_job(key.1).join("result.partial");
                    self.start_transfer(
                        key,
                        Dir::Receive(expect),
                        TransferPurpose::JobResult(key.1),
                        into,
                    );
                }
                (Side::Worker, JobState::Accepted | JobState::Sending) => {
                    self.start_receive_inputs(key)
                }
                (Side::Worker, JobState::Returning) => self.send_result(key).await,
                _ => {}
            }
            return;
        }
        let msg = sentence(&format!(
            "The files couldn't be moved between {} and {}: {e}",
            self.cfg.my_name, self.cfg.peer_name
        ));
        match key.0 {
            Side::Requester => {
                // Fail here, and tell the worker to stop and clean up.
                let Some(j) = self.jobs.get_mut(&key) else {
                    return;
                };
                let from = j.rec.state;
                j.rec.failure = Some(Failure {
                    reason: FailReason::Other,
                    message: msg.clone(),
                    last_log: Vec::new(),
                });
                if j.rec
                    .end_with(JobState::Failed, None, FailReason::Other.code(), &msg, now)
                    .is_err()
                {
                    return;
                }
                self.changed(key, from);
                let seq = self.seq(key);
                self.send(Msg::JobCancel {
                    job: key.1,
                    seq,
                    by: Side::Requester,
                    reason: msg,
                })
                .await;
                let folder = self.folder_of(key);
                self.cleanup(key, folder);
            }
            Side::Worker => {
                if state == JobState::Returning {
                    self.job_failed(key, FailReason::Other, msg, Vec::new())
                        .await;
                } else {
                    self.cancel_job(key, Side::Worker, "transfer", msg.clone(), Some(msg))
                        .await;
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Journal comparison after a reconnect (SPEC 5.7)
    // -----------------------------------------------------------------------

    async fn on_sync(&mut self, entries: Vec<JournalEntry>) {
        // The first `JournalSync` after the link comes up lists every job; later
        // ones only report a change of state (a pause for low battery).
        let full = std::mem::replace(&mut self.awaiting_full_sync, false);
        let keys: Vec<Key> = self.jobs.keys().copied().collect();
        for key in keys {
            let theirs = entries
                .iter()
                .find(|e| e.job == key.1 && e.role != key.0)
                .cloned();
            if !full && theirs.is_none() {
                continue;
            }
            let Some(j) = self.jobs.get(&key) else {
                continue;
            };
            let action = journal::reconcile(&j.rec, theirs.as_ref());
            match action {
                SyncAction::Nothing => {}
                SyncAction::Resume => self.carry_on(key, theirs.as_ref()).await,
                SyncAction::MirrorPause => {
                    if key.0 == Side::Requester
                        && let Some(j) = self.jobs.get_mut(&key)
                        && !j.rec.is_ended()
                    {
                        let from = j.rec.state;
                        if j.rec.pause(PauseCause::PeerPaused, now_ms()).is_ok() {
                            self.changed(key, from);
                        }
                    }
                }
                SyncAction::MarkLost => {
                    let msg = format!(
                        "{} no longer has this job. It may have been reset.",
                        self.peer()
                    );
                    self.stop_transfer(key);
                    if let Some(j) = self.jobs.get_mut(&key) {
                        let from = j.rec.state;
                        j.rec.failure = Some(Failure {
                            reason: FailReason::Lost,
                            message: msg.clone(),
                            last_log: Vec::new(),
                        });
                        if j.rec
                            .end_with(
                                JobState::Failed,
                                None,
                                FailReason::Lost.code(),
                                &msg,
                                now_ms(),
                            )
                            .is_ok()
                        {
                            self.changed(key, from);
                            let folder = self.folder_of(key);
                            self.cleanup(key, folder);
                        }
                    }
                }
                SyncAction::DropOrphan => {
                    let msg = format!(
                        "{} no longer has this job, so it was stopped on {}.",
                        self.peer(),
                        self.me()
                    );
                    self.cancel_job(key, Side::Requester, FailReason::Lost.code(), msg, None)
                        .await;
                }
                SyncAction::TreatAsAcked => self.result_delivered(key),
                SyncAction::ResendFinal => self.resend_final(key).await,
            }
        }
        if full {
            self.emit(None, None, EventKind::Synced);
        }
    }

    /// Carry on with my part of a job after a reconnect.
    async fn carry_on(&mut self, key: Key, theirs: Option<&JournalEntry>) {
        let now = now_ms();
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if j.rec.is_ended() {
            return;
        }
        if j.rec.state == JobState::Paused {
            let resumable = j
                .rec
                .pause
                .is_some_and(|c| c.ends_with_link() || c == PauseCause::PeerPaused);
            if !resumable || (j.rec.offer.direct_only && self.relayed) {
                return;
            }
            let from = j.rec.state;
            let _ = j.rec.resume(now);
            self.changed(key, from);
        }
        let Some(j) = self.jobs.get(&key) else {
            return;
        };
        let has_transfer = j.rt.transfer.is_some();
        let inputs_ready = j.rt.inputs_ready;
        let their_state = theirs.map(|t| t.state);
        match (key.0, j.rec.state) {
            (Side::Requester, JobState::Sending) if !has_transfer => self.start_send_inputs(key),
            (Side::Requester, JobState::Running)
                if matches!(their_state, Some(JobState::Accepted | JobState::Sending)) =>
            {
                self.resend_start(key).await
            }
            (Side::Worker, JobState::Queued) if their_state == Some(JobState::Offered) => {
                self.resend_answer(key).await
            }
            (Side::Worker, JobState::Accepted | JobState::Sending) => {
                if their_state == Some(JobState::Offered) {
                    self.resend_answer(key).await;
                }
                if !has_transfer && !inputs_ready {
                    self.start_receive_inputs(key);
                }
            }
            (Side::Worker, JobState::Returning) if !has_transfer => self.send_result(key).await,
            _ => {}
        }
    }

    /// After [`LINK_RECHECK`]: a result return paused because its transfer broke, on
    /// a link that is (still) up, carries on. The worker sends the result again; the
    /// requester tells the worker where it is (its journal lines), so the worker's
    /// comparison sends it again (SPEC 5.7). Without this a held result waited on
    /// the worker until the next reconnect, which might never come.
    async fn recheck_link_pause(&mut self, key: Key) {
        if !self.link_up {
            return; // the link up will carry it on
        }
        let Some(j) = self.jobs.get(&key) else {
            return;
        };
        // Only the result's return: the worker's `JobResult` makes the requester
        // ready for the files, so sending again is safe. Inputs wait for the journal
        // comparison (the worker must be ready for them first).
        let waiting = !j.rec.is_ended()
            && j.rt.transfer.is_none()
            && j.rec.state == JobState::Paused
            && j.rec.pause == Some(PauseCause::Link)
            && j.rec.paused_from == Some(JobState::Returning);
        if !waiting {
            return;
        }
        let left = j.rec.paused_from;
        tracing::info!(job = %key.1.short(), "transfer broke on a live link; carrying on");
        self.carry_on(key, None).await;
        if key.0 == Side::Requester && left == Some(JobState::Returning) {
            // Every line, as after a link up: the other side may be waiting for its
            // first comparison, which reads a missing job as gone.
            let entries = self.sync_entries();
            self.send(Msg::JournalSync { entries }).await;
        }
    }

    /// Send my final message for an ended job again (the other side missed it).
    async fn resend_final(&mut self, key: Key) {
        let Some(j) = self.jobs.get(&key) else {
            return;
        };
        let rec = j.rec.clone();
        let end = rec.end.clone();
        let message = end.as_ref().map(|e| e.message.clone()).unwrap_or_default();
        let seq = self.seq(key);
        let msg = match (key.0, rec.state) {
            (_, JobState::Cancelled) => Msg::JobCancel {
                job: key.1,
                seq,
                by: end.as_ref().and_then(|e| e.by).unwrap_or(key.0),
                reason: message,
            },
            (Side::Worker, JobState::Failed) => {
                let f = rec.failure.clone().unwrap_or(Failure {
                    reason: FailReason::Other,
                    message: message.clone(),
                    last_log: Vec::new(),
                });
                Msg::JobFailed {
                    job: key.1,
                    seq,
                    reason: f.reason,
                    message: f.message,
                    last_log: f.last_log,
                }
            }
            (Side::Worker, JobState::Declined) => Msg::JobDecline {
                job: key.1,
                seq,
                reason: decline_from_code(end.as_ref().map(|e| e.code.as_str()).unwrap_or("")),
                message,
            },
            (Side::Requester, JobState::Failed | JobState::Declined) => Msg::JobCancel {
                job: key.1,
                seq,
                by: Side::Requester,
                reason: message,
            },
            (Side::Requester, JobState::Done) => Msg::ResultAck { job: key.1, seq },
            _ => return,
        };
        self.send(msg).await;
    }

    // -----------------------------------------------------------------------
    // Internal events
    // -----------------------------------------------------------------------

    async fn on_internal(&mut self, i: Internal) {
        match i {
            Internal::Xfer { key, era, result } => self.on_xfer(key, era, result).await,
            Internal::Exec { job, era, ev } => self.on_exec(job, era, ev).await,
            Internal::ExecStartFailed { job, era, error } => {
                let key = (Side::Worker, job);
                let mut current = false;
                if let Some(e) = self.jobs.get_mut(&key).and_then(|j| j.rt.exec.as_mut())
                    && e.era == era
                {
                    e.finished = true;
                    current = true;
                }
                if current {
                    if let Some(folder) = self
                        .jobs
                        .get_mut(&key)
                        .and_then(|j| j.rt.cleanup_after_exec.take())
                    {
                        self.cleanup(key, folder);
                        return;
                    }
                    let msg = sentence(&format!(
                        "The job couldn't start on {}: {}",
                        self.me(),
                        clip(&error, 300)
                    ));
                    self.job_failed(key, FailReason::ToolError, msg, Vec::new())
                        .await;
                }
            }
            Internal::Ask { job, answer } => {
                let key = (Side::Worker, job);
                let Some(j) = self.jobs.get_mut(&key) else {
                    return;
                };
                if !j.rt.asking || j.rec.state != JobState::Offered {
                    return;
                }
                j.rt.asking = false;
                let ask = match answer {
                    Some(true) => AskState::Yes,
                    Some(false) => AskState::No,
                    None => AskState::NoAnswer,
                };
                self.decide_offer(key, ask).await;
            }
            Internal::Grace { job, era } => {
                let key = (Side::Worker, job);
                let folder = self.jobs.get_mut(&key).and_then(|j| {
                    let same = j.rt.exec.as_ref().is_some_and(|e| e.era == era);
                    if same {
                        j.rt.cleanup_after_exec.take()
                    } else {
                        None
                    }
                });
                if let Some(folder) = folder {
                    tracing::warn!(job = %job.short(), "the job's process did not stop in time; deleting its folder anyway");
                    self.cleanup(key, folder);
                }
            }
            Internal::LinkRecheck { key } => self.recheck_link_pause(key).await,
            Internal::Cleaned { key, path, result } => match result {
                Ok(()) => self.emit(Some(key.1), Some(key.0), EventKind::FolderRemoved { path }),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "job folder not removed");
                    self.emit(
                        Some(key.1),
                        Some(key.0),
                        EventKind::FolderNotRemoved { path, error },
                    );
                }
            },
        }
    }

    // -----------------------------------------------------------------------
    // Timers
    // -----------------------------------------------------------------------

    async fn on_tick(&mut self) {
        let now = Instant::now();
        let gap = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;
        // A gap much longer than a tick means this computer slept: that time is
        // not run time (SPEC 8.1).
        let counted = gap.min(self.cfg.timings.tick * 4).as_millis() as u64;
        while self.tasks.try_join_next().is_some() {}
        let keys: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(_, j)| !j.rec.is_ended())
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            self.tick_job(key, now, counted).await;
        }
        for job in self
            .offer_clock
            .expired(now, self.cfg.timings.offer_timeout)
        {
            self.no_reply(job);
        }
        let expired = offers::lock(&self.ledger).expired_reservations(&self.cfg.peer_id, now);
        for job in expired {
            let key = (Side::Worker, job);
            let waiting = self.jobs.get(&key).is_some_and(|j| {
                j.rec.state == JobState::Accepted
                    && !j
                        .rt
                        .transfer
                        .as_ref()
                        .is_some_and(|x| x.meter.borrow().started)
            });
            if waiting {
                let msg = format!(
                    "{} didn't start sending in time, so the resources held for this job were released.",
                    self.peer()
                );
                self.cancel_job(
                    key,
                    Side::Worker,
                    "reservation_expired",
                    msg.clone(),
                    Some(msg),
                )
                .await;
            } else if !self.jobs.contains_key(&key) {
                offers::lock(&self.ledger).release(&self.cfg.peer_id, job);
            }
        }
        self.expire_results().await;
        let due = self
            .last_check
            .is_none_or(|t| now.saturating_duration_since(t) >= self.cfg.timings.check_every);
        if due {
            self.last_check = Some(now);
            self.periodic().await;
        }
    }

    async fn tick_job(&mut self, key: Key, now: Instant, counted_ms: u64) {
        let hb_every = self.cfg.timings.heartbeat;
        let grace = self.cfg.timings.time_limit_grace;
        let default_time = self
            .jobs
            .get(&key)
            .and_then(|j| self.exec.default_time_limit(&j.rec.offer.job_type));
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        match (key.0, j.rec.state) {
            (Side::Worker, JobState::Running) => {
                j.rec.active_ms = j.rec.active_ms.saturating_add(counted_ms);
                let limit = resolve_time_limit(
                    j.rec.start.as_ref().map_or(0, |s| s.time_limit_secs),
                    j.rec.offer.expected_secs,
                    default_time,
                );
                let over = j.rec.active_ms
                    > Duration::from_secs(limit).saturating_add(grace).as_millis() as u64;
                let due =
                    j.rt.last_heartbeat
                        .is_none_or(|t| now.saturating_duration_since(t) >= hb_every);
                if over {
                    let msg = format!(
                        "The job ran longer than its time limit of {} and was stopped.",
                        human_secs(limit)
                    );
                    self.job_failed(key, FailReason::Timeout, msg, Vec::new())
                        .await;
                } else if due {
                    j.rt.last_heartbeat = Some(now);
                    let seq = self.seq(key);
                    self.send(Msg::JobHeartbeat { job: key.1, seq }).await;
                }
            }
            (Side::Worker, JobState::Accepted) => {
                let started =
                    j.rt.transfer
                        .as_ref()
                        .is_some_and(|x| x.meter.borrow().started);
                if started {
                    let from = j.rec.state;
                    if j.rec.move_to(JobState::Sending, now_ms()).is_ok() {
                        offers::lock(&self.ledger).inputs_arriving(&self.cfg.peer_id, key.1);
                        self.changed(key, from);
                    }
                }
            }
            _ => {}
        }
    }

    fn no_reply(&mut self, job: JobId) {
        let key = (Side::Requester, job);
        let now = now_ms();
        let msg = DeclineReason::NoReply.sentence(&self.cfg.peer_name);
        let Some(j) = self.jobs.get_mut(&key) else {
            return;
        };
        if j.rec.state != JobState::Offered {
            return;
        }
        if j.rec
            .end_with(
                JobState::Declined,
                None,
                DeclineReason::NoReply.code(),
                &msg,
                now,
            )
            .is_err()
        {
            return;
        }
        self.changed(key, JobState::Offered);
        let folder = self.folder_of(key);
        self.cleanup(key, folder);
    }

    /// SPEC 5.4: an uncollected result is deleted after the retention period, and
    /// the deletion is written to the journal.
    async fn expire_results(&mut self) {
        let now = now_ms();
        let keep = self.cfg.timings.retention.as_millis() as u64;
        let due: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(k, j)| {
                k.0 == Side::Worker
                    && !j.rec.is_ended()
                    && j.rec.effective() == JobState::Returning
                    && j.rec
                        .finished_ms
                        .is_some_and(|f| now.saturating_sub(f) >= keep)
            })
            .map(|(k, _)| *k)
            .collect();
        for key in due {
            let msg = format!(
                "A result for {} was removed after {} because it was never collected.",
                self.peer(),
                human_duration(self.cfg.timings.retention)
            );
            if let Err(e) = self.journal.note(key.0, key.1, &msg) {
                tracing::error!(error = %e, "job journal note failed");
            }
            tracing::info!(job = %key.1.short(), "uncollected result removed after the retention period");
            self.emit(
                Some(key.1),
                Some(key.0),
                EventKind::ResultExpired {
                    message: msg.clone(),
                },
            );
            self.job_failed(key, FailReason::Lost, msg, Vec::new())
                .await;
        }
    }

    /// About once a second: Premium, the open state, the queue, the live report,
    /// old history.
    async fn periodic(&mut self) {
        // SPEC 2.7.
        let ok = self.env.premium().both();
        if self.premium_ok == Some(true) && !ok {
            self.premium_lapsed().await;
        }
        self.premium_ok = Some(ok);
        // SPEC 4.1.
        let settings = self.env.open_settings();
        let gate = conditions::evaluate(&settings, &self.env.system_state());
        if self.gate.as_ref() != Some(&gate) {
            let before = self.gate.replace(gate.clone());
            self.gate_changed(&settings, before, &gate).await;
        }
        self.promote_queue().await;
        if self.cfg.send_reports && self.link_up {
            let r = self.live_report(&gate);
            if self.pacer.should_send(Instant::now(), &r) {
                self.send(Msg::Resources(r)).await;
            }
        }
        self.prune();
    }

    async fn premium_lapsed(&mut self) {
        tracing::warn!("Premium lapsed: unstarted jobs are cancelled, running ones finish");
        self.emit(
            None,
            None,
            EventKind::PremiumEnded {
                message: PREMIUM_ENDED.into(),
            },
        );
        let keys: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(_, j)| {
                !j.rec.is_ended()
                    && matches!(
                        j.rec.state,
                        JobState::Offered | JobState::Queued | JobState::Accepted
                    )
            })
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            self.cancel_job(
                key,
                key.0,
                DeclineReason::NotEntitled.code(),
                PREMIUM_ENDED.into(),
                Some(PREMIUM_ENDED.into()),
            )
            .await;
        }
    }

    async fn gate_changed(
        &mut self,
        settings: &conditions::OpenSettings,
        before: Option<Gate>,
        gate: &Gate,
    ) {
        let now = now_ms();
        if self.cfg.send_reports && self.link_up {
            let os = conditions::open_state(settings, gate, self.me());
            self.send(Msg::OpenState(os)).await;
        }
        let pause_for = match gate {
            Gate::Paused(SelfPause::LowBattery) => Some(PauseCause::LowBattery),
            Gate::Paused(SelfPause::HighTemperature) => Some(PauseCause::HighTemperature),
            _ => None,
        };
        let keys: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(k, j)| k.0 == Side::Worker && !j.rec.is_ended())
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            let Some(j) = self.jobs.get_mut(&key) else {
                continue;
            };
            let local_pause = j
                .rec
                .pause
                .is_some_and(|c| matches!(c, PauseCause::LowBattery | PauseCause::HighTemperature));
            let mut tell = false;
            match pause_for {
                Some(cause) if j.rec.state == JobState::Running => {
                    // SPEC 8 "Worker's battery runs low": the job pauses.
                    if let Some(e) = &j.rt.exec {
                        let _ = e.control.send(ExecCommand::Pause);
                    }
                    let _ = j.rec.pause(cause, now);
                    self.changed(key, JobState::Running);
                    tell = true;
                }
                None if j.rec.state == JobState::Paused && local_pause => {
                    if let Some(e) = &j.rt.exec {
                        let _ = e.control.send(ExecCommand::Resume);
                    }
                    let _ = j.rec.resume(now);
                    self.changed(key, JobState::Paused);
                    tell = true;
                }
                _ => {}
            }
            if tell && let Some(j) = self.jobs.get(&key) {
                let entry = journal::entry_of(&j.rec, None);
                self.send(Msg::JournalSync {
                    entries: vec![entry],
                })
                .await;
            }
        }
        // Closed: queued jobs that have not started are given back.
        let closed_now = matches!(gate, Gate::Closed) && !matches!(before, Some(Gate::Closed));
        if closed_now {
            let queued: Vec<Key> = self
                .jobs
                .iter()
                .filter(|(k, j)| k.0 == Side::Worker && j.rec.state == JobState::Queued)
                .map(|(k, _)| *k)
                .collect();
            let msg = format!("{} stopped taking jobs.", self.me());
            for key in queued {
                self.cancel_job(
                    key,
                    Side::Worker,
                    DeclineReason::NotOpen.code(),
                    msg.clone(),
                    Some(msg.clone()),
                )
                .await;
            }
        }
    }

    /// Start the job at the head of this computer's queue when it fits, and tell
    /// requesters when their position changes.
    async fn promote_queue(&mut self) {
        let head = offers::lock(&self.ledger).head().cloned();
        if let Some(h) = head
            && h.peer == self.cfg.peer_id
        {
            let key = (Side::Worker, h.job);
            let queued = self
                .jobs
                .get(&key)
                .is_some_and(|j| j.rec.state == JobState::Queued);
            if !queued {
                offers::lock(&self.ledger).release(&self.cfg.peer_id, h.job);
            } else {
                match self.run_checks(key, AskState::Yes) {
                    Some(Verdict::Accept) => self.accept_offer(key).await,
                    Some(Verdict::Decline {
                        reason: DeclineReason::NotOpen,
                        message,
                    }) => {
                        self.cancel_job(
                            key,
                            Side::Worker,
                            DeclineReason::NotOpen.code(),
                            message.clone(),
                            Some(message),
                        )
                        .await;
                    }
                    // Still busy, or not free yet: keep waiting.
                    _ => {}
                }
            }
        }
        // Position updates.
        let now = Instant::now();
        let keys: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(k, j)| k.0 == Side::Worker && j.rec.state == JobState::Queued)
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            let info = offers::lock(&self.ledger).queue_info(&self.cfg.peer_id, key.1, now);
            let Some((pos, est)) = info else {
                continue;
            };
            let Some(j) = self.jobs.get_mut(&key) else {
                continue;
            };
            if j.rec.queue_position == Some(pos) {
                continue;
            }
            j.rec.queue_position = Some(pos);
            j.rec.queue_estimate_secs = Some(est);
            let _ = self.journal.write(&j.rec, false);
            let seq = self.seq(key);
            self.send(Msg::JobQueued {
                job: key.1,
                seq,
                position: pos,
                estimate_secs: est,
            })
            .await;
        }
    }

    /// Forget ended jobs older than the history period.
    fn prune(&mut self) {
        let now = now_ms();
        let history = self.cfg.timings.history.as_millis() as u64;
        let old: Vec<Key> = self
            .jobs
            .iter()
            .filter(|(_, j)| j.rec.is_ended() && now.saturating_sub(j.rec.updated_ms) > history)
            .map(|(k, _)| *k)
            .collect();
        for key in old {
            self.jobs.remove(&key);
            let _ = self.journal.forget(key.0, key.1);
        }
    }

    /// Declined offers live in memory only; keep the newest few.
    fn trim_declined(&mut self) {
        let mut declined: Vec<(u64, Key)> = self
            .jobs
            .iter()
            .filter(|(k, j)| k.0 == Side::Worker && j.rec.state == JobState::Declined)
            .map(|(k, j)| (j.rec.updated_ms, *k))
            .collect();
        if declined.len() <= DECLINED_KEPT {
            return;
        }
        declined.sort();
        let extra = declined.len() - DECLINED_KEPT;
        for (_, key) in declined.into_iter().take(extra) {
            self.jobs.remove(&key);
        }
    }
}
