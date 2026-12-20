//! The local control API on top of the product (BUILD-PLAN M4 "Left for the lead"):
//! [`ProductCore`] implements [`link_api::Core`] with the real link sessions,
//! pairing (`link_core::pairing`), job engines (`link-jobs`), settings, the
//! connection log and the SPEC 7.4 record. [`link_api::FakeCore`] is the in-memory
//! twin the API's own tests and the UI mock use; both answer in the same words.

use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use iroh::EndpointId;
use link_api::{self as api, ApiError, ApiResult, Core, Event};
use link_core::{
    handshake::Entitlement,
    intro::Introductions,
    pairing::{self, Pairing, Stage},
};
use link_jobs::engine::{EngineError, JobRequest, SubmitError};
use link_proto::{JobState, Side};
use link_trust::{code::PairCode, trust::fingerprint};
use tokio::sync::broadcast;
use tracing::info;

use super::{PairingEntry, Product, convert};
use crate::{logs::RecordEvent, settings::OpenRequest};

/// How long the offer side waits for its own addresses before showing a ticket.
const TICKET_WAIT: Duration = Duration::from_secs(3);

/// The agent's [`Core`]: the API server calls one method per route.
pub struct ProductCore(pub Arc<Product>);

impl ProductCore {
    fn p(&self) -> &Product {
        &self.0
    }
}

/// The introductions status as it is in force on the link (not just as saved), and
/// whether the server turned this computer away.
fn intro_status(
    intro: &Introductions,
    s: &api::Settings,
    refused: bool,
) -> api::IntroductionsStatus {
    let mut st = intro_status_words(intro, s);
    if refused && st.mode != api::IntroductionsMode::Off {
        st.text = format!(
            "{}. Your computers can still find each other on the same network or at addresses they used before.",
            link_core::node::TURNED_AWAY
        );
    }
    st
}

fn intro_status_words(intro: &Introductions, s: &api::Settings) -> api::IntroductionsStatus {
    match intro {
        Introductions::Off => api::IntroductionsStatus::new(api::IntroductionsMode::Off, vec![]),
        Introductions::Own(_) if s.introductions.choice == api::IntroductionsChoice::Own => {
            api::IntroductionsStatus::new(api::IntroductionsMode::Own, intro.server_urls())
        }
        _ => api::IntroductionsStatus::new(api::IntroductionsMode::BuiltIn, intro.server_urls()),
    }
}

/// Unix milliseconds of an RFC 3339 time, 0 if it can't be read.
fn rfc3339_ms(t: &str) -> u64 {
    time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
        .map(|d| (d.unix_timestamp_nanos() / 1_000_000).max(0) as u64)
        .unwrap_or(0)
}

/// One record line in the log route's words.
fn log_entry(seq: u64, line: &crate::logs::RecordLine) -> api::LogEntry {
    use crate::logs::{ConnectionChange, JobOutcome, PathType, UpdateOutcome};
    let outcome = |o: &Option<JobOutcome>| match o {
        None => "sent",
        Some(JobOutcome::Done) => "done",
        Some(JobOutcome::Failed) => "failed",
        Some(JobOutcome::Cancelled) => "cancelled",
        Some(JobOutcome::Declined) => "declined",
    };
    let (kind, text) = match &line.event {
        RecordEvent::Connection {
            peer_name,
            change,
            path,
            signalling,
            ..
        } => {
            let how = match path {
                PathType::DirectSameNetwork => ", direct on the same network",
                PathType::DirectInternet => ", direct over the internet",
                PathType::Relayed => ", through your relay",
                PathType::None => "",
            };
            let hint = if *signalling {
                " (the introductions server helped find it)"
            } else {
                ""
            };
            let what = match change {
                ConnectionChange::Connected => format!("Linked to {peer_name}{how}{hint}."),
                ConnectionChange::Disconnected => format!("The link to {peer_name} ended."),
                ConnectionChange::Failed => format!("Couldn't reach {peer_name}."),
            };
            (api::LogKind::Connection, what)
        }
        RecordEvent::JobSent {
            peer,
            job_type,
            outcome: o,
            ..
        } => (
            api::LogKind::JobSent,
            format!("Job {job_type} sent to {peer}: {}.", outcome(o)),
        ),
        RecordEvent::JobRun {
            peer,
            job_type,
            outcome: o,
            ..
        } => (
            api::LogKind::JobRun,
            format!("Job {job_type} run for {peer}: {}.", outcome(o)),
        ),
        RecordEvent::Update {
            from_version,
            to_version,
            outcome: o,
            ..
        } => {
            let w = match o {
                UpdateOutcome::Offered => "offered",
                UpdateOutcome::Installed => "installed",
                UpdateOutcome::Failed => "failed",
                UpdateOutcome::RolledBack => "rolled back",
            };
            (
                api::LogKind::Update,
                format!("Update from {from_version} to {to_version}: {w}."),
            )
        }
        RecordEvent::CredentialGrant { name, peer, .. } => (
            api::LogKind::Credential,
            format!("Sign-in {name} lent for a job with {peer}."),
        ),
        RecordEvent::App {
            peer_name,
            channel,
            change,
            messages,
            files,
        } => (
            api::LogKind::App,
            app_log_text(peer_name, channel, *change, *messages, *files),
        ),
    };
    api::LogEntry {
        seq,
        time_unix_ms: rfc3339_ms(&line.time),
        kind,
        peer: None,
        text,
    }
}

/// "3 app messages sent to Omen 16 (evani.sync)." Counts only, never content.
fn app_log_text(
    peer: &str,
    channel: &str,
    change: crate::logs::AppChange,
    messages: u32,
    files: u32,
) -> String {
    use crate::logs::AppChange;
    let mut what = Vec::new();
    match messages {
        0 => {}
        1 => what.push("1 app message".to_string()),
        n => what.push(format!("{n} app messages")),
    }
    match files {
        0 => {}
        1 => what.push("1 app file".to_string()),
        n => what.push(format!("{n} app files")),
    }
    let what = what.join(" and ");
    match change {
        AppChange::Sent => format!("{what} sent to {peer} ({channel})."),
        AppChange::Received => format!("{what} received from {peer} ({channel})."),
        AppChange::Expired => {
            format!("{what} on {channel} removed after the retention period.")
        }
    }
}

/// A pairing stage in the API's words.
fn apply_stage(s: &mut api::PairingSession, stage: &Stage) {
    use api::PairingState as P;
    let peer_of = |key: &EndpointId, name: &str, os: &str, fp: &str| api::PairingPeer {
        id: convert::device_id(key),
        name: name.to_string(),
        fingerprint: fp.to_string(),
        os: os.to_string(),
    };
    s.error = None;
    s.question = None;
    match stage {
        Stage::Waiting => s.state = P::WaitingForOther,
        Stage::Connecting => {
            s.state = match s.role {
                api::PairingRole::Offer => P::Checking,
                api::PairingRole::Join => P::Connecting,
            }
        }
        Stage::Confirm {
            key,
            name,
            os,
            fingerprint,
        } => {
            s.state = P::ConfirmNeeded;
            s.peer = Some(peer_of(key, name, os, fingerprint));
            s.question = Some(format!("Pair with {name}?"));
        }
        Stage::WaitingForOther {
            key,
            name,
            fingerprint,
        } => {
            s.state = P::WaitingForOtherConfirm;
            s.confirmed_here = true;
            let os = s.peer.as_ref().map(|p| p.os.clone()).unwrap_or_default();
            s.peer = Some(peer_of(key, name, &os, fingerprint));
        }
        Stage::Paired(d) => {
            s.state = P::Paired;
            s.confirmed_here = true;
            s.confirmed_there = true;
            if let Some(key) = d.endpoint_id() {
                s.peer = Some(peer_of(&key, &d.name, &d.os, &d.fingerprint()));
            }
        }
        Stage::Failed(why) => {
            let expired = why.contains("run out");
            s.state = if expired { P::Expired } else { P::Failed };
            s.error = Some(api::Reason {
                code: if expired { "expired" } else { "pairing_failed" }.into(),
                message: why.clone(),
            });
        }
        Stage::Cancelled => s.state = P::Cancelled,
    }
    let name = s.peer.as_ref().map(|p| p.name.clone());
    s.text = match (&s.error, s.state) {
        (Some(e), P::Failed) => e.message.clone(),
        _ => api::PairingSession::state_text(s.state, s.role, name.as_deref()),
    };
    if s.state.is_end() {
        s.code = None;
    }
}

/// How long "Detailed log" stays on before it switches back by itself.
pub const DEBUG_HOLD: Duration = Duration::from_secs(3600);

impl Product {
    /// Ends detailed logging if the hour that ends at `until` is still the one set
    /// (a later switch on starts a new hour).
    pub(crate) fn end_debug_if_due(&self, until: u64) {
        let mut s = self.settings();
        if s.log_level != api::LogLevel::Debug || s.log_level_until_unix != Some(until) {
            return;
        }
        s.log_level = api::LogLevel::Normal;
        s.log_level_until_unix = None;
        crate::logs::set_debug(false);
        if let Err(e) = self.set_settings(s.clone()) {
            tracing::warn!("Evani.Link couldn't save its settings: {e}");
        }
        info!("Detailed logging switched itself off after 1 hour.");
        self.bus.publish(Event::Settings {
            settings: Box::new(s),
        });
    }

    /// The facts behind "Copy diagnostics" (robustness 9).
    pub(crate) async fn diagnostics(&self) -> api::Diagnostics {
        let st = self.api_status().await;
        let settings = self.settings();
        let peers = self
            .api_peers()
            .iter()
            .map(|p| {
                format!(
                    "{} ({}): {}, {}{}",
                    p.name,
                    p.fingerprint,
                    p.link_text,
                    p.path.text,
                    p.retry_in_secs
                        .map(|n| format!(", trying again in {n} s (attempt {})", p.attempt))
                        .unwrap_or_default()
                )
            })
            .collect();
        let log: Vec<String> = self
            .node
            .connlog()
            .read_all()
            .iter()
            .filter_map(|r| serde_json::to_string(r).ok())
            .collect();
        let mut secrets = crate::logs::registered_secrets();
        for e in self
            .pairings
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .values()
        {
            secrets.extend(e.session.code.clone());
            secrets.extend(e.session.ticket.clone());
        }
        let facts = api::diagnostics::Facts {
            version: st.agent_version.clone(),
            build: st.build.clone(),
            os: st.device.os.clone(),
            os_version: st.device.os_version.clone(),
            arch: st.device.arch.clone(),
            fingerprint: st.device.fingerprint.clone(),
            firewall: st.firewall.text.clone(),
            counted: link_input::counters::line().into_iter().collect(),
            peers,
            settings: api::fake::settings_lines(&settings, st.open.open),
            connection_log: log,
        };
        api::diagnostics::render(&facts, &secrets, link_entitlement::unix_now())
    }

    /// The status route's answer.
    pub(crate) async fn api_status(&self) -> api::Status {
        let settings = self.settings();
        let agent = self.agent.settings();
        let cfg = self.node.config();
        let key = self.node.id();
        let paused = self.paused.load(Ordering::SeqCst);
        let gate = link_jobs::conditions::evaluate(
            &self.shared_env.open_settings(),
            &self.shared_env.system(),
        );
        let self_paused = match &gate {
            link_jobs::conditions::Gate::Paused(_) | link_jobs::conditions::Gate::NotNow(_) => {
                Some(gate.sentence(&self.device_name))
            }
            _ => None,
        };
        let running_for = self.running_for().await;
        let premium = if self.opts().force_no_premium || !self.ent.own_premium_ok() {
            api::PremiumStatus::new(api::PremiumState::Missing, None)
        } else {
            let expires = self.own_claim().map(|c| c.expires);
            match link_entitlement::mode() {
                link_entitlement::Mode::Preview => {
                    api::PremiumStatus::new(api::PremiumState::PreviewNotChecked, expires)
                }
                link_entitlement::Mode::Premium => {
                    api::PremiumStatus::new(api::PremiumState::Active, expires)
                }
            }
        };
        let peers = self.node.peers();
        let paired = self.paired_list().devices().len() as u32;
        let linked = peers.iter().filter(|p| p.state.is_linked()).count() as u32;
        let firewall = self
            .firewall
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        api::Status {
            api_version: api::API_VERSION,
            agent_version: self.app_version.clone(),
            build: api::build::summary(),
            device: api::ThisDevice {
                id: convert::device_id(&key),
                name: self.device_name.clone(),
                fingerprint: fingerprint(&key),
                os: std::env::consts::OS.into(),
                os_version: cfg.os_version.clone(),
                arch: std::env::consts::ARCH.into(),
            },
            // "Same network only" switches introductions off at once.
            introductions: if self.node.link_scope().is_local() {
                intro_status(&Introductions::Off, &settings, false)
            } else {
                intro_status(
                    &cfg.introductions,
                    &settings,
                    self.node.introductions_refused(),
                )
            },
            direct_only: cfg.direct_only,
            open: api::OpenStatus::new(
                agent.open_to_jobs,
                agent.conditions.into(),
                if agent.open_to_jobs {
                    self_paused
                } else {
                    None
                },
                running_for,
            ),
            premium,
            firewall,
            paused,
            jobs_refused: self.agent.jobs_allowed().err().map(|e| e.to_string()),
            pairings_refused: self.pairings_refused(),
            settings_refused: self.settings_refused(),
            peers_total: paired,
            peers_linked: linked,
        }
    }

    /// Names of the computers this one runs a job for right now.
    async fn running_for(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (_, e) in self.engines() {
            if let Ok(l) = e.lists().await {
                for r in l.running_for_others {
                    if r.state == JobState::Running && !names.contains(&r.peer) {
                        names.push(r.peer.clone());
                    }
                }
            }
        }
        names
    }

    /// Every paired computer in the API's words.
    pub(crate) fn api_peers(&self) -> Vec<api::Peer> {
        let mut v: Vec<api::Peer> = self
            .node
            .peers()
            .iter()
            .filter_map(|st| self.api_peer(st))
            .collect();
        v.sort_by_key(|p| p.name.to_lowercase());
        v
    }

    /// Both job lists, every peer's engine together, newest first.
    pub(crate) async fn api_jobs(&self) -> api::JobLists {
        let mut out = api::JobLists {
            sent: Vec::new(),
            running_for_others: Vec::new(),
        };
        for (key, e) in self.engines() {
            if let Ok(l) = e.lists().await {
                out.sent.extend(
                    l.sent
                        .iter()
                        .map(|r| convert::job(r, &key, &self.device_name)),
                );
                out.running_for_others.extend(
                    l.running_for_others
                        .iter()
                        .map(|r| convert::job(r, &key, &self.device_name)),
                );
            }
        }
        out.sent.sort_by_key(|j| std::cmp::Reverse(j.created_unix));
        out.running_for_others
            .sort_by_key(|j| std::cmp::Reverse(j.created_unix));
        out
    }

    /// One job, and the engine and side it belongs to.
    async fn find_job(&self, id: &api::JobId) -> Option<(EndpointId, Side, api::Job)> {
        let want = link_proto::JobId::from(id);
        for (key, e) in self.engines() {
            let Ok(l) = e.lists().await else { continue };
            for (side, list) in [
                (Side::Requester, &l.sent),
                (Side::Worker, &l.running_for_others),
            ] {
                if let Some(r) = list.iter().find(|r| r.job == want) {
                    return Some((key, side, convert::job(r, &key, &self.device_name)));
                }
            }
        }
        None
    }

    /// Sends a job request to `key`'s engine; remembers it for "Try again".
    async fn submit(&self, key: EndpointId, req: JobRequest) -> ApiResult<api::Job> {
        let engine = self.engine(&key).ok_or_else(ApiError::unknown_peer)?;
        let name = self
            .paired_list()
            .get(&key)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let job = engine.submit(req.clone()).await.map_err(|e| match e {
            SubmitError::NotEntitled => ApiError::premium_needed(e.to_string()),
            SubmitError::NotConnected(_)
            | SubmitError::VersionMismatch(_)
            | SubmitError::NoReport(_)
            | SubmitError::TooMany => ApiError::conflict("conflict", e.to_string()),
            SubmitError::Stopped => ApiError::unavailable(e.to_string()),
            SubmitError::Journal(_) => ApiError::internal(e.to_string()),
            SubmitError::CantRun(_) | SubmitError::Inputs(_) | SubmitError::BadJob(_) => {
                ApiError::bad_request(e.to_string())
            }
        })?;
        self.agent
            .record(&RecordEvent::job_sent(&job, &name, &req.job_type));
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(job, (key, req));
        let id = api::JobId::from(job);
        let found = self.find_job(&id).await.map(|(_, _, j)| j);
        let j = found.ok_or_else(|| ApiError::internal("The job was sent but can't be found."))?;
        self.bus.publish(Event::Job {
            job: Box::new(j.clone()),
        });
        Ok(j)
    }

    /// Watches one pairing and keeps its API session and events up to date.
    fn watch_pairing(&self, id: api::PairingId, mut rx: tokio::sync::watch::Receiver<Stage>) {
        let me = self.me.clone();
        tokio::spawn(async move {
            loop {
                let stage = rx.borrow_and_update().clone();
                let Some(p) = me.upgrade() else { return };
                let session = {
                    let mut map = p.pairings.lock().unwrap_or_else(|x| x.into_inner());
                    let Some(entry) = map.get_mut(&id) else {
                        return;
                    };
                    // Cancelled here: keep that, whatever the task says last.
                    if entry.session.state != api::PairingState::Cancelled {
                        apply_stage(&mut entry.session, &stage);
                    }
                    entry.session.clone()
                };
                p.bus.publish(Event::Pairing {
                    pairing: Box::new(session.clone()),
                });
                if session.state.is_end() {
                    if session.state == api::PairingState::Paired {
                        info!("{}", session.text);
                    }
                    // Drop the running task; the session stays for the UI.
                    if let Some(e) = p
                        .pairings
                        .lock()
                        .unwrap_or_else(|x| x.into_inner())
                        .get_mut(&id)
                    {
                        e.handle = None;
                    }
                    return;
                }
                drop(p);
                if rx.changed().await.is_err() {
                    return;
                }
            }
        });
    }

    /// What pairing needs from this computer.
    fn pair_setup(&self) -> pairing::Setup {
        let me = self.me.clone();
        pairing::Setup {
            hello: self.hello(),
            ent: self.ent.clone() as Arc<dyn Entitlement>,
            pin: Arc::new(move |d| {
                let p = me
                    .upgrade()
                    .ok_or_else(|| anyhow::anyhow!("Evani.Link is stopping."))?;
                p.pin(d)
            }),
            auto_confirm: false,
            lifetime: pairing::CODE_LIFETIME,
        }
    }

    fn new_pairing(
        &self,
        role: api::PairingRole,
        code: Option<String>,
        ticket: Option<String>,
        handle: Pairing,
    ) -> api::PairingSession {
        let mut bytes = [0u8; 16];
        let _ = getrandom::fill(&mut bytes);
        let id = api::PairingId::from_bytes(&bytes);
        let mut session = api::PairingSession {
            id: id.clone(),
            role,
            state: api::PairingState::WaitingForOther,
            text: String::new(),
            code,
            ticket,
            expires_unix: link_entitlement::unix_now() + pairing::CODE_LIFETIME.as_secs(),
            peer: None,
            question: None,
            confirmed_here: false,
            confirmed_there: false,
            error: None,
        };
        apply_stage(&mut session, &handle.stage());
        let rx = handle.watch();
        {
            let mut map = self.pairings.lock().unwrap_or_else(|p| p.into_inner());
            // Keep the list short: drop ended attempts beyond the last 20.
            let ended: Vec<api::PairingId> = map
                .iter()
                .filter(|(_, e)| e.session.state.is_end())
                .map(|(k, _)| k.clone())
                .collect();
            for k in ended.iter().take(ended.len().saturating_sub(20)) {
                map.remove(k);
            }
            map.insert(
                id.clone(),
                PairingEntry {
                    session: session.clone(),
                    handle: Some(handle),
                },
            );
        }
        self.watch_pairing(id, rx);
        session
    }

    fn pairing_session(&self, id: &api::PairingId) -> ApiResult<api::PairingSession> {
        self.pairings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .map(|e| e.session.clone())
            .ok_or_else(ApiError::unknown_pairing)
    }
}

impl Core for ProductCore {
    async fn status(&self) -> ApiResult<api::Status> {
        Ok(self.p().api_status().await)
    }

    async fn peers(&self) -> ApiResult<Vec<api::Peer>> {
        Ok(self.p().api_peers())
    }

    async fn remove_peer(&self, id: &api::DeviceId) -> ApiResult<api::Ack> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        let name = self
            .p()
            .unpair(&key)
            .await
            .ok_or_else(ApiError::unknown_peer)?;
        Ok(api::Ack::new(format!(
            "{name} was removed. It can't link to this computer any more."
        )))
    }

    async fn remove_all_peers(&self) -> ApiResult<api::Ack> {
        let p = self.p();
        p.reset_pairings()
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let status = p.api_status().await;
        p.bus.publish(Event::Status {
            status: Box::new(status),
        });
        Ok(api::Ack::new(
            "All pairings were removed. Pair your computers again with a new code.",
        ))
    }

    async fn pairing_offer(&self) -> ApiResult<api::PairingSession> {
        let p = self.p();
        if !p.ent.own_premium_ok() {
            return Err(ApiError::premium_needed(
                "Adding a computer needs Evani Premium on both computers.",
            ));
        }
        let code = PairCode::generate()
            .map_err(|e| ApiError::internal(format!("Couldn't make a pairing code: {e}")))?;
        let intro_on = p.node.config().introductions.is_on();
        let addr =
            link_core::diag::link::local_addr(p.node.endpoint(), intro_on, TICKET_WAIT).await;
        let ticket = link_core::ticket::encode(&addr);
        let shown = code.to_string();
        let handle = pairing::offer(&p.node, code, p.pair_setup());
        let s = p.new_pairing(api::PairingRole::Offer, Some(shown), Some(ticket), handle);
        p.bus.publish(Event::Pairing {
            pairing: Box::new(s.clone()),
        });
        Ok(s)
    }

    async fn pairing_join(&self, req: api::JoinRequest) -> ApiResult<api::PairingSession> {
        let p = self.p();
        if !p.ent.own_premium_ok() {
            return Err(ApiError::premium_needed(
                "Joining a computer needs Evani Premium on both computers.",
            ));
        }
        let code = PairCode::parse(req.code.trim()).map_err(ApiError::bad_request)?;
        let ticket = match req
            .ticket
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            Some(t) => Some(link_core::ticket::decode(t).map_err(|_| {
                ApiError::bad_request(
                    "That ticket isn't valid. Copy it again from your other computer.",
                )
            })?),
            None => None,
        };
        let handle = pairing::join(&p.node, code, ticket, p.pair_setup());
        let s = p.new_pairing(api::PairingRole::Join, None, None, handle);
        p.bus.publish(Event::Pairing {
            pairing: Box::new(s.clone()),
        });
        Ok(s)
    }

    async fn pairing(&self, id: &api::PairingId) -> ApiResult<api::PairingSession> {
        self.p().pairing_session(id)
    }

    async fn pairing_confirm(&self, id: &api::PairingId) -> ApiResult<api::PairingSession> {
        let p = self.p();
        let answer = {
            let map = p.pairings.lock().unwrap_or_else(|x| x.into_inner());
            let e = map.get(id).ok_or_else(ApiError::unknown_pairing)?;
            if e.session.state != api::PairingState::ConfirmNeeded {
                return Err(ApiError::conflict(
                    "conflict",
                    "There is nothing to confirm yet: the other computer hasn't joined.",
                ));
            }
            e.handle.as_ref().map(|h| h.answer_sender())
        };
        if let Some(tx) = answer {
            let _ = tx.send(true).await;
        }
        // The watcher moves the state on; answer with what is known now.
        let mut s = p.pairing_session(id)?;
        if s.state == api::PairingState::ConfirmNeeded {
            s.confirmed_here = true;
            s.state = api::PairingState::WaitingForOtherConfirm;
            s.question = None;
            let name = s.peer.as_ref().map(|x| x.name.clone());
            s.text = api::PairingSession::state_text(s.state, s.role, name.as_deref());
        }
        Ok(s)
    }

    async fn pairing_cancel(&self, id: &api::PairingId) -> ApiResult<api::PairingSession> {
        let p = self.p();
        let (session, answer) = {
            let mut map = p.pairings.lock().unwrap_or_else(|x| x.into_inner());
            let e = map.get_mut(id).ok_or_else(ApiError::unknown_pairing)?;
            if e.session.state.is_end() {
                return Err(ApiError::conflict(
                    "conflict",
                    "That pairing has already ended.",
                ));
            }
            let answer = if e.session.state == api::PairingState::ConfirmNeeded {
                // Answer No so the other computer hears it, then stop.
                e.handle.as_ref().map(|h| h.answer_sender())
            } else {
                None
            };
            if answer.is_none()
                && let Some(h) = e.handle.take()
            {
                h.cancel();
            }
            e.session.state = api::PairingState::Cancelled;
            e.session.question = None;
            e.session.code = None;
            e.session.text =
                api::PairingSession::state_text(api::PairingState::Cancelled, e.session.role, None);
            (e.session.clone(), answer)
        };
        if let Some(tx) = answer {
            let _ = tx.send(false).await;
        }
        p.bus.publish(Event::Pairing {
            pairing: Box::new(session.clone()),
        });
        Ok(session)
    }

    async fn set_open(&self, req: api::OpenRequest) -> ApiResult<api::OpenStatus> {
        let p = self.p();
        let premium_ok = p.ent.own_premium_ok();
        let r = p.agent.set_open(
            OpenRequest {
                open: req.open,
                conditions: req.conditions.map(Into::into),
            },
            premium_ok,
        );
        if let Err(e) = r {
            return Err(match e {
                crate::settings::OpenError::NeedsPremium => ApiError::premium_needed(
                    "This computer can only be open to jobs with Evani Premium.",
                ),
                crate::settings::OpenError::BadConditions(m) => ApiError::bad_request(m),
                crate::settings::OpenError::Save(s) => ApiError::internal(s.to_string()),
            });
        }
        p.open_changed().await;
        let status = p.api_status().await;
        p.bus.publish(Event::Open {
            open: Box::new(status.open.clone()),
        });
        p.bus.publish(Event::Status {
            status: Box::new(status.clone()),
        });
        Ok(status.open)
    }

    async fn diagnostics(&self) -> ApiResult<api::Diagnostics> {
        Ok(self.p().diagnostics().await)
    }

    async fn app_post_message(
        &self,
        req: api::AppMessageRequest,
    ) -> ApiResult<api::AppMessagePosted> {
        self.p().app_post_message(req).await
    }

    async fn app_messages(&self, q: api::AppMessagesQuery) -> ApiResult<api::AppMessagePage> {
        self.p().app_messages(q).await
    }

    async fn app_ack(&self, req: api::AppAckRequest) -> ApiResult<api::Ack> {
        self.p().app_ack(req).await
    }

    async fn app_expect_file(
        &self,
        id: &api::AppId,
        req: api::AppFileExpect,
    ) -> ApiResult<api::AppExpected> {
        self.p().app_expect_file(id, req).await
    }

    async fn app_forget_expected(&self, id: &api::AppId) -> ApiResult<api::Ack> {
        self.p().app_forget_expected(id).await
    }

    async fn app_send_file(&self, req: api::AppFileRequest) -> ApiResult<api::AppFile> {
        self.p().app_send_file(req).await
    }

    async fn app_files(&self, channel: Option<String>) -> ApiResult<api::AppFileList> {
        self.p().app_files(channel).await
    }

    async fn app_file(&self, id: &api::AppId) -> ApiResult<api::AppFile> {
        self.p().app_file(id).await
    }

    async fn app_delete_file(&self, id: &api::AppId) -> ApiResult<api::Ack> {
        self.p().app_delete_file(id).await
    }

    async fn adapters(&self) -> ApiResult<api::AdapterList> {
        let list = tokio::task::spawn_blocking(link_core::adapters::list)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        Ok(api::AdapterList {
            adapters: list
                .into_iter()
                .map(|a| api::Adapter {
                    kind: format!("{:?}", a.kind).to_ascii_lowercase(),
                    kind_text: a.kind.text().to_string(),
                    addresses: a.addrs.iter().map(|x| x.ip.to_string()).collect(),
                    name: a.name,
                })
                .collect(),
            chosen: self.p().settings().bind_adapter,
        })
    }

    async fn settings(&self) -> ApiResult<api::Settings> {
        let p = self.p();
        let mut s = p.settings();
        s.keep_awake_for_jobs = p.agent.settings().keep_awake_for_jobs;
        Ok(s)
    }

    async fn update_settings(&self, patch: api::SettingsPatch) -> ApiResult<api::Settings> {
        let p = self.p();
        if let Some(a) = patch.bind_adapter.as_deref().map(str::trim)
            && !a.is_empty()
            && !link_core::adapters::list().iter().any(|x| x.name == a)
        {
            return Err(ApiError::bad_request(
                "That isn't the name of a network adapter on this computer.",
            ));
        }
        // 0.6.2 (M1): while the settings file can't be used, nothing is saved over
        // it until the owner chooses Same network only or Over the internet again.
        if let Some(r) = p.settings_refused()
            && patch.link_scope.is_none()
        {
            return Err(ApiError::conflict("conflict", r));
        }
        let mut s = p.settings();
        s.keep_awake_for_jobs = p.agent.settings().keep_awake_for_jobs;
        let before = s.clone();
        patch.apply_to(&mut s);
        // Robustness 9: detailed logging for 1 hour, switched with no restart.
        if patch.log_level.is_some() && s.log_level != before.log_level
            || patch.log_level == Some(api::LogLevel::Debug)
        {
            let on = s.log_level == api::LogLevel::Debug;
            crate::logs::set_debug(on);
            if on {
                let until = link_entitlement::unix_now() + DEBUG_HOLD.as_secs();
                s.log_level_until_unix = Some(until);
                let me = self.0.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(DEBUG_HOLD).await;
                    me.end_debug_if_due(until);
                });
                info!("Detailed logging is on for 1 hour.");
            } else {
                info!("Detailed logging is off.");
            }
        }
        if s.keep_awake_for_jobs != before.keep_awake_for_jobs {
            p.agent
                .set_keep_awake_for_jobs(s.keep_awake_for_jobs)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        p.set_settings_with(s.clone(), patch.link_scope.is_some())
            .map_err(|e| {
                ApiError::internal(format!("Evani.Link couldn't save its settings: {e}"))
            })?;
        if let Some(c) = p.hub.cache() {
            c.set_cap(s.cache_cap_bytes);
        }
        // "Same network only" / "Over the internet" takes effect at once: links
        // off this network are closed within a moment.
        if s.link_scope != before.link_scope {
            p.node.set_link_scope(super::core_link_scope(s.link_scope));
            p.apply_network_choice();
            p.refresh_places();
            info!("Links: {}.", s.link_scope.words());
        }
        // 0.6.2 (S2): narrowing to "Same network only" also closes the ways in from
        // the internet at once, not at the next start: the router's port mapping is
        // released now, then the links start again bound the way "Same network only"
        // starts (no relay connection, no port mapping, no introductions). After this
        // answer has gone, since the local API starts again with them.
        if s.link_scope == api::LinkScope::Local && !p.node.config().link_scope.is_local() {
            let (node, agent) = (p.node.clone(), p.agent.clone());
            tokio::spawn(async move {
                node.release_port_mapping().await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                agent.request_relink();
            });
        }
        let needs_restart = s.introductions != before.introductions
            || s.direct_only != before.direct_only
            || s.never_use_signalling != before.never_use_signalling
            || s.own_relay_url != before.own_relay_url
            || s.bind_adapter != before.bind_adapter
            || (s.link_scope == api::LinkScope::Internet
                && before.link_scope == api::LinkScope::Local);
        if needs_restart {
            info!("The connection settings changed; they apply the next time Evani.Link starts.");
        }
        p.bus.publish(Event::Settings {
            settings: Box::new(s.clone()),
        });
        Ok(s)
    }

    async fn set_paused(&self, req: api::PauseRequest) -> ApiResult<api::PauseState> {
        let p = self.p();
        p.paused.store(req.paused, Ordering::SeqCst);
        p.mic_route.refresh();
        if p.apply_peripherals().2 {
            self.0.announce_lending();
            p.publish_mic();
            p.publish_peripherals(false);
        }
        if req.paused {
            p.input.revoke_codex();
        }
        p.open_changed().await;
        let status = p.api_status().await;
        p.bus.publish(Event::Status {
            status: Box::new(status),
        });
        Ok(api::PauseState::new(req.paused))
    }

    async fn clear_cache(&self) -> ApiResult<api::CacheCleared> {
        let Some(cache) = self.p().hub.cache() else {
            return Ok(api::CacheCleared::new(0));
        };
        let freed = tokio::task::spawn_blocking(move || cache.clear())
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(|e| ApiError::internal(format!("The cache couldn't be cleared: {e}")))?;
        Ok(api::CacheCleared::new(freed.bytes))
    }

    async fn quit(&self) -> ApiResult<api::Ack> {
        let agent = self.p().agent.clone();
        // Answer first, then stop.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            agent.request_shutdown();
        });
        Ok(api::Ack::new("Evani.Link is stopping."))
    }

    async fn jobs(&self) -> ApiResult<api::JobLists> {
        Ok(self.p().api_jobs().await)
    }

    async fn send_job(&self, req: api::NewJob) -> ApiResult<api::Job> {
        let p = self.p();
        let key = match &req.run_on {
            Some(id) => {
                let k = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
                if p.paired_list().get(&k).is_none() {
                    return Err(ApiError::unknown_peer());
                }
                k
            }
            None => {
                // Without a mesh (M8), "nobody chosen" means the first linked computer.
                let ready = p.node.peers().into_iter().find(|s| s.state.is_linked());
                ready.map(|s| s.key).ok_or_else(|| {
                    ApiError::conflict(
                        "conflict",
                        "None of your other computers is linked right now, so the job can't be \
                         sent.",
                    )
                })?
            }
        };
        // A link that is only being swapped or re-made (the one-per-pair rule right
        // after pairing, a network change) is back within moments: wait up to 5 s
        // for it instead of saying "isn't connected right now".
        // Also while the link is up but its jobs haven't been told yet (the link event is on
        // its way to them): moments, not "isn't connected right now" (0.6.4).
        let grace = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < grace
            && p.node.peer(&key).is_some_and(|s| {
                s.state == link_core::handshake::LinkState::Reconnecting
                    || s.state == link_core::handshake::LinkState::Connecting
                    || (s.state.is_linked() && p.jobs_told_link_up(&key) == Some(false))
            })
        {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // Say plainly why a link that is up can't take jobs (SPEC 3.1, 2.7).
        if let Some(st) = p.node.peer(&key) {
            use link_core::handshake::LinkState as L;
            let detail = st.detail.clone().unwrap_or_default();
            match st.state {
                L::PremiumNeeded => {
                    return Err(ApiError::premium_needed(
                        format!(
                            "Jobs need Evani Premium on both computers, so this job can't go to {}. {detail}",
                            st.name
                        )
                        .trim_end()
                        .to_string(),
                    ));
                }
                L::UpdateNeeded | L::Updating => {
                    let v = st
                        .version
                        .clone()
                        .unwrap_or_else(|| "another version".into());
                    return Err(ApiError::conflict(
                        "conflict",
                        format!(
                            "{} runs a different version of Evani.Link ({v}, this computer runs {}). Jobs wait until both run the same version.",
                            st.name, p.app_version
                        ),
                    ));
                }
                _ => {}
            }
        }
        if req.inputs.len() > 1 {
            return Err(ApiError::bad_request(
                "Put the job's inputs in one folder and send that folder.",
            ));
        }
        let inputs = req.inputs.first().map(PathBuf::from);
        if let Some(i) = &inputs
            && !i.exists()
        {
            return Err(ApiError::bad_request(format!(
                "The input {} can't be found on this computer.",
                i.display()
            )));
        }
        let params: Vec<link_proto::Param> = req.params.iter().cloned().map(Into::into).collect();
        let requirements = match p.registry().offer_requirements(&req.job_type, &params) {
            Ok(r) => r,
            // Unknown here: the other computer decides (it declines with
            // missing_capability if it doesn't know the type either).
            Err(e) if e.reason == link_proto::DeclineReason::MissingCapability => {
                Default::default()
            }
            Err(e) => return Err(ApiError::bad_request(e.message)),
        };
        let jr = JobRequest {
            job_type: req.job_type.clone(),
            title: req.title.clone().unwrap_or_else(|| req.job_type.clone()),
            params,
            requirements,
            inputs,
            direct_only: req.direct_only,
            // 0 = not asked (the time limit then comes from the estimate or the
            // job type's own default on the worker, which also enforces its ceiling).
            time_limit_secs: req.time_limit_secs.unwrap_or(0),
            expected_secs: req.expected_secs.unwrap_or(0),
            expected_result_bytes: req.expected_result_bytes.unwrap_or(0),
            ..JobRequest::default()
        };
        p.submit(key, jr).await
    }

    async fn job(&self, id: &api::JobId) -> ApiResult<api::Job> {
        self.p()
            .find_job(id)
            .await
            .map(|(_, _, j)| j)
            .ok_or_else(ApiError::unknown_job)
    }

    async fn cancel_job(&self, id: &api::JobId) -> ApiResult<api::Job> {
        let p = self.p();
        let (key, side, job) = p.find_job(id).await.ok_or_else(ApiError::unknown_job)?;
        if job.state.is_end() {
            return Err(ApiError::conflict(
                "conflict",
                "That job has already finished.",
            ));
        }
        let engine = p.engine(&key).ok_or_else(ApiError::unknown_job)?;
        let reason = format!("Cancelled on {}.", p.device_name);
        engine
            .cancel(side, link_proto::JobId::from(id), &reason)
            .await
            .map_err(|e| match e {
                EngineError::NoSuchJob => ApiError::unknown_job(),
                EngineError::AlreadyEnded => ApiError::conflict("conflict", e.to_string()),
                EngineError::Stopped => ApiError::unavailable(e.to_string()),
            })?;
        let j = p
            .find_job(id)
            .await
            .map(|(_, _, j)| j)
            .ok_or_else(ApiError::unknown_job)?;
        p.bus.publish(Event::Job {
            job: Box::new(j.clone()),
        });
        Ok(j)
    }

    async fn retry_job(&self, id: &api::JobId) -> ApiResult<api::Job> {
        let p = self.p();
        let (_, side, job) = p.find_job(id).await.ok_or_else(ApiError::unknown_job)?;
        if side != Side::Requester || !job.state.can_retry() {
            return Err(ApiError::conflict(
                "conflict",
                "Only a job this computer sent that was declined, cancelled or failed can be \
                 tried again.",
            ));
        }
        let saved = p
            .requests
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .get(&link_proto::JobId::from(id))
            .cloned();
        let (key, req) = saved.ok_or_else(|| {
            ApiError::conflict(
                "conflict",
                "Evani.Link restarted since this job was sent, so send it again.",
            )
        })?;
        p.submit(key, req).await
    }

    async fn check_updates(&self) -> ApiResult<api::UpdateCheck> {
        let p = self.p();
        let ours = p.app_version.clone();
        let peers: Vec<api::PeerVersion> = p
            .api_peers()
            .into_iter()
            .map(|x| {
                api::PeerVersion::new(
                    api::JobPeer {
                        id: x.id,
                        name: x.name,
                    },
                    x.version,
                    &ours,
                )
            })
            .collect();
        let newest = peers
            .iter()
            .filter(|v| v.compare == api::VersionCompare::Newer)
            .filter_map(|v| v.version.clone())
            .max_by(|a, b| {
                semver::Version::parse(a)
                    .ok()
                    .cmp(&semver::Version::parse(b).ok())
            });
        let text = match &newest {
            Some(v) => format!(
                "Evani.Link {v} runs on one of your other computers. Updating from it comes in \
                 a later test version."
            ),
            None => "This computer has the newest version it knows of.".into(),
        };
        Ok(api::UpdateCheck {
            current_version: ours,
            newest_version: newest,
            text,
            peers,
        })
    }

    async fn update_peer(&self, id: &api::DeviceId) -> ApiResult<api::UpdateProgress> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if self.p().paired_list().get(&key).is_none() {
            return Err(ApiError::unknown_peer());
        }
        // BUILD-PLAN M9b (wave 3) adds updates over the link.
        Err(ApiError::unavailable(
            "Updating your other computer from this one isn't in this test version yet. \
             Install the same version on both computers.",
        ))
    }

    async fn connection_stats(&self) -> ApiResult<api::ConnectionStats> {
        let p = self.0.clone();
        let records = tokio::task::spawn_blocking(move || p.node.connlog().read_all())
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        Ok(convert::connection_stats(&records))
    }

    async fn log(&self, query: api::LogQuery) -> ApiResult<api::LogPage> {
        let Some(w) = self.p().agent.record_writer().cloned() else {
            return Ok(api::LogPage {
                entries: vec![],
                next: query.since.unwrap_or(0),
            });
        };
        let lines = tokio::task::spawn_blocking(move || w.read_all())
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let since = query.since.unwrap_or(0);
        let entries: Vec<api::LogEntry> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| log_entry(i as u64 + 1, l))
            .filter(|e| e.seq > since)
            .take(query.effective_limit())
            .collect();
        let next = entries.last().map(|e| e.seq).unwrap_or(since);
        Ok(api::LogPage { entries, next })
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.p().bus.subscribe()
    }

    async fn input(&self) -> ApiResult<api::InputState> {
        Ok(self.0.input_state())
    }

    async fn set_input(&self, req: api::InputPatch) -> ApiResult<api::InputState> {
        self.0.api_set_input(req)
    }

    async fn release_input(&self) -> ApiResult<api::InputState> {
        self.0.input.release();
        Ok(self.0.input_state())
    }

    async fn assist(&self, request: api::AssistRequest) -> ApiResult<serde_json::Value> {
        use api::AssistRequest::*;
        let p = &self.0;
        let paired = |id: &api::DeviceId| {
            convert::endpoint_id(id)
                .filter(|k| p.paired_list().contains(k))
                .ok_or_else(ApiError::unknown_peer)
        };
        let failed = |s| ApiError::conflict("conflict", s);
        match request {
            Status => {}
            Pointer { peer } => {
                let report = match peer {
                    Some(id) => p.input.peer_pointer(paired(&id)?).await,
                    None => p.input.pointer(),
                };
                return Ok(serde_json::json!(report));
            }
            Stop => p.input.revoke_codex(),
            Grant { peer } => p.input.grant_codex(paired(&peer)?).map_err(failed)?,
            Send { peer, action } => {
                p.input
                    .codex_send(paired(&peer)?, action)
                    .await
                    .map_err(failed)?;
                return Ok(serde_json::json!({"accepted":true,"peer":peer}));
            }
        }
        Ok(match p.input.codex_status() {
            Some((who, seconds, actions)) => {
                serde_json::json!({"active":true,"peer":convert::device_id(&who),"seconds":seconds,"actions":actions})
            }
            None => serde_json::json!({"active":false}),
        })
    }

    async fn open_view(&self, req: api::ViewRequest) -> ApiResult<api::InputState> {
        let key = convert::endpoint_id(&req.peer)
            .filter(|k| self.0.paired_list().contains(k))
            .ok_or_else(ApiError::unknown_peer)?;
        self.0
            .input
            .open_view(key, req.monitor.map(|m| m as usize))
            .await
            .map_err(|e| ApiError::conflict("conflict", e))?;
        Ok(self.0.input_state())
    }

    async fn close_view(&self) -> ApiResult<api::InputState> {
        self.0
            .input
            .close_view()
            .await
            .map_err(|e| ApiError::conflict("conflict", e))?;
        Ok(self.0.input_state())
    }

    async fn clipboard(&self) -> ApiResult<api::ClipboardState> {
        Ok(self.0.clipboard_state())
    }

    async fn paste_from(
        &self,
        id: &api::DeviceId,
        req: api::PasteRequest,
    ) -> ApiResult<api::PasteResult> {
        self.0.api_paste_from(id, req).await
    }

    async fn screen_share(&self) -> ApiResult<api::ShareState> {
        Ok(self.0.api_screen_share())
    }

    async fn set_screen_share(&self, req: api::ShareRequest) -> ApiResult<api::ShareState> {
        self.0.api_set_screen_share(req)
    }

    async fn camera(&self) -> ApiResult<api::CameraState> {
        Ok(self.0.api_camera())
    }

    async fn set_camera(&self, req: api::CameraRequest) -> ApiResult<api::CameraState> {
        self.0.api_set_camera(req.sharing)
    }

    async fn select_camera(&self, id: &api::DeviceId) -> ApiResult<api::CameraState> {
        self.0.api_select_camera(id)
    }

    async fn camera_stream(
        &self,
        id: &api::DeviceId,
    ) -> ApiResult<tokio::sync::mpsc::Receiver<bytes::Bytes>> {
        self.0.api_camera_stream(id).await
    }

    #[cfg(target_os = "macos")]
    async fn keychain_setup(&self, request: api::KeychainSetup) -> ApiResult<api::KeychainMode> {
        use api::KeychainMode;
        let p = &self.0;
        if link_trust::keystore::OsStore::for_config_dir(&p.dir).scope() != "default"
            || p.identity.source == link_trust::identity::KeySource::Missing
            || p.store.is_closed()
        {
            return Ok(KeychainMode::Unavailable);
        }
        let mut single = p.mac_grouped.lock().await;
        if *single {
            return Ok(KeychainMode::Single);
        }
        let list = p.paired_list().clone();
        if list.refusal().is_some() || list.devices().is_empty() {
            return Ok(KeychainMode::Unavailable);
        }
        if request == api::KeychainSetup::Status {
            return Ok(KeychainMode::Separate);
        }
        let agent = p.clone();
        tokio::task::spawn_blocking(move || {
            if agent.store.is_closed() {
                return Err(ApiError::unavailable("Evani.Link is stopping."));
            }
            link_trust::paired::mac_keys::combine(&agent.dir, &agent.identity, &list).map_err(
                |_| {
                    ApiError::unavailable(
                        "Keychain could not add the new item. Your existing items are unchanged.",
                    )
                },
            )
        })
        .await
        .map_err(|_| ApiError::unavailable("Keychain setup was interrupted."))??;
        *single = true;
        Ok(KeychainMode::Single)
    }

    async fn set_media(&self, req: api::MediaRequest) -> ApiResult<api::PeripheralsState> {
        self.0.api_set_media(req).await
    }

    async fn peripherals(&self) -> ApiResult<api::PeripheralsState> {
        Ok(self.0.api_peripherals())
    }

    async fn set_peripherals(
        &self,
        req: api::PeripheralsRequest,
    ) -> ApiResult<api::PeripheralsState> {
        self.0.api_set_peripherals(req)
    }

    async fn mic(&self) -> ApiResult<api::MicState> {
        Ok(self.0.api_mic())
    }

    async fn set_mic(&self, req: api::MicRequest) -> ApiResult<api::MicState> {
        self.0.api_set_mic(req.sharing)
    }

    async fn mic_setup(&self) -> ApiResult<api::mic::MicSetup> {
        self.0.api_mic_setup().await
    }

    async fn configure_mic(&self, req: api::mic::ConfigureMic) -> ApiResult<api::mic::MicSetup> {
        self.0.api_configure_mic(req).await
    }

    async fn audio_outputs(&self) -> ApiResult<Vec<api::mic::AudioOutput>> {
        let outputs = tokio::task::spawn_blocking(link_audio::playback::outputs)
            .await
            .map_err(|e| ApiError::unavailable(e.to_string()))?
            .map_err(ApiError::unavailable)?;
        Ok(outputs
            .into_iter()
            .map(|o| api::mic::AudioOutput {
                id: o.id,
                name: o.name,
            })
            .collect())
    }

    async fn listen_mic(
        &self,
        id: &api::DeviceId,
        req: api::mic::ListenRequest,
    ) -> ApiResult<tokio::sync::mpsc::Receiver<bytes::Bytes>> {
        self.0.api_listen_mic(id, req.output).await
    }

    async fn mic_stream(
        &self,
        id: &api::DeviceId,
    ) -> ApiResult<tokio::sync::mpsc::Receiver<bytes::Bytes>> {
        self.0.api_mic_stream(id).await
    }

    async fn screen_sources(&self) -> ApiResult<api::ScreenSources> {
        Ok(self.0.api_screen_sources().await)
    }

    async fn set_screen_speaker(&self, req: api::SpeakerRequest) -> ApiResult<api::ShareState> {
        self.0.api_set_screen_speaker(req)
    }
    async fn screen_sound(
        &self,
        id: &api::DeviceId,
        standalone: bool,
    ) -> ApiResult<tokio::sync::mpsc::Receiver<bytes::Bytes>> {
        self.0.api_screen_sound(id, standalone)
    }

    async fn screen_stream(
        &self,
        id: &api::DeviceId,
        query: api::StreamQuery,
    ) -> ApiResult<tokio::sync::mpsc::Receiver<bytes::Bytes>> {
        self.0.api_screen_stream(id, query).await
    }

    async fn screen_key(&self, id: &api::DeviceId) -> ApiResult<api::KeyAsked> {
        self.0.api_screen_key(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The API refuses what the worker would cut down: both ceilings are one number.
    #[test]
    fn the_api_and_the_engine_share_the_job_time_ceiling() {
        assert_eq!(api::MAX_JOB_SECS, link_jobs::engine::MAX_JOB_SECS);
    }

    fn session(role: api::PairingRole) -> api::PairingSession {
        api::PairingSession {
            id: api::PairingId::from_bytes(&[1; 16]),
            role,
            state: api::PairingState::WaitingForOther,
            text: String::new(),
            code: Some("4-amber-kite".into()),
            ticket: None,
            expires_unix: 0,
            peer: None,
            question: None,
            confirmed_here: false,
            confirmed_there: false,
            error: None,
        }
    }

    fn key() -> EndpointId {
        iroh::SecretKey::from_bytes(&[7; 32]).public()
    }

    #[test]
    fn pairing_stages_read_as_the_api_states() {
        let mut s = session(api::PairingRole::Offer);
        apply_stage(&mut s, &Stage::Connecting);
        assert_eq!(s.state, api::PairingState::Checking);
        apply_stage(
            &mut s,
            &Stage::Confirm {
                key: key(),
                name: "Omen 16".into(),
                os: "windows".into(),
                fingerprint: "ABCD".into(),
            },
        );
        assert_eq!(s.state, api::PairingState::ConfirmNeeded);
        assert_eq!(s.question.as_deref(), Some("Pair with Omen 16?"));
        assert_eq!(s.peer.as_ref().unwrap().id, convert::device_id(&key()));
        apply_stage(
            &mut s,
            &Stage::WaitingForOther {
                key: key(),
                name: "Omen 16".into(),
                fingerprint: "ABCD".into(),
            },
        );
        assert_eq!(s.state, api::PairingState::WaitingForOtherConfirm);
        assert!(s.confirmed_here);
        assert_eq!(s.peer.as_ref().unwrap().os, "windows");
        apply_stage(
            &mut s,
            &Stage::Failed("Nobody joined within 10 minutes, so the code has run out.".into()),
        );
        assert_eq!(s.state, api::PairingState::Expired);
        assert!(s.code.is_none());
        let mut j = session(api::PairingRole::Join);
        apply_stage(
            &mut j,
            &Stage::Failed("The other computer said No. Nothing was paired.".into()),
        );
        assert_eq!(j.state, api::PairingState::Failed);
        assert_eq!(j.text, "The other computer said No. Nothing was paired.");
    }

    #[test]
    fn record_lines_read_as_plain_log_entries() {
        let line = crate::logs::RecordLine {
            time: "2026-01-01T00:00:00Z".into(),
            event: RecordEvent::Connection {
                peer: "ABCD".into(),
                peer_name: "Omen 16".into(),
                change: crate::logs::ConnectionChange::Connected,
                path: crate::logs::PathType::DirectSameNetwork,
                signalling: false,
            },
        };
        let e = log_entry(3, &line);
        assert_eq!(e.seq, 3);
        assert_eq!(e.kind, api::LogKind::Connection);
        assert_eq!(e.text, "Linked to Omen 16, direct on the same network.");
        assert_eq!(e.time_unix_ms, 1_767_225_600_000);
    }

    #[test]
    fn intro_status_follows_the_setting_in_force() {
        let s = api::Settings::default();
        assert_eq!(
            intro_status(&Introductions::Off, &s, false).mode,
            api::IntroductionsMode::Off
        );
        let own = Introductions::parse("https://hints.example.org").unwrap();
        assert_eq!(
            intro_status(&own, &s, false).mode,
            api::IntroductionsMode::BuiltIn
        );
        let mut s2 = s.clone();
        s2.introductions.choice = api::IntroductionsChoice::Own;
        assert_eq!(
            intro_status(&own, &s2, false).mode,
            api::IntroductionsMode::Own
        );
        assert!(intro_status(&own, &s2, false).servers[0].contains("hints.example.org"));
        assert!(
            intro_status(&own, &s2, true)
                .text
                .starts_with("The introductions server turned this computer away")
        );
    }
}
