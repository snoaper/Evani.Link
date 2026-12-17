//! The agent's job engines, one per paired computer (moved here from `product`): each
//! engine hears its computer's link changes and job messages, and its events become the
//! local API's job events, keep-awake and the record.

use std::{
    path::Path,
    sync::{Arc, Weak},
    time::Duration,
};

use iroh::EndpointId;
use link_api::Event;
use link_core::{
    handshake::LinkState,
    node::{PathStatus, PeerStatus},
};
use link_jobs::{
    engine::{DownCause, Engine, EngineConfig, EngineHandle, EventKind, LinkEvent},
    runner::adapter::RunnerExecutor,
};
use link_proto::{JobState, Msg, MsgClass, Side};
use link_trust::{paired::PairedDevice, trust::fingerprint};
use tokio::sync::mpsc;
use tracing::warn;

use crate::product::{PeerReports, Product, convert, env::PeerEnv, peerlink::NodePeerLink};

/// One paired computer's engine and the sender of its link events.
pub(crate) struct PeerJobs {
    engine: Arc<EngineHandle>,
    events: mpsc::UnboundedSender<LinkEvent>,
    /// Whether the engine was told the link is up.
    up: bool,
    relayed: bool,
}

impl Product {
    /// The last capability and resource reports `key` sent.
    pub(crate) fn reports(&self, key: &EndpointId) -> Option<PeerReports> {
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .cloned()
    }

    pub(crate) fn engines(&self) -> Vec<(EndpointId, Arc<EngineHandle>)> {
        self.peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(k, v)| (*k, v.engine.clone()))
            .collect()
    }

    pub(crate) fn engine(&self, key: &EndpointId) -> Option<Arc<EngineHandle>> {
        self.peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .map(|v| v.engine.clone())
    }

    /// The folder-safe ID of a peer for its job folders.
    fn peer_folder_id(key: &EndpointId) -> String {
        key.as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub(crate) fn start_engine(&self, d: &PairedDevice) {
        let Some(key) = d.endpoint_id() else { return };
        if self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&key)
        {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let link = NodePeerLink {
            node: self.node.clone(),
            peer: key,
            name: d.name.clone(),
            hub: self.hub.clone(),
            expected: self.expected.clone(),
            events: tokio::sync::Mutex::new(rx),
        };
        let data_dir = self
            .agent
            .dirs()
            .jobs
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.dir.clone());
        let mut cfg = EngineConfig::new(
            &self.device_name,
            &d.name,
            &Self::peer_folder_id(&key),
            &self.app_version,
            &data_dir,
        );
        cfg.timings.retention =
            Duration::from_secs(u64::from(self.settings().retention_days.max(1)) * 24 * 3600);
        if let Some(s) = std::env::var_os("EVANI_LINK_TEST_RETENTION_SECS")
            .and_then(|v| v.to_string_lossy().parse::<u64>().ok())
        {
            cfg.timings.retention = Duration::from_secs(s);
        }
        let env = Arc::new(PeerEnv {
            shared: self.shared_env.clone(),
            node: self.node.clone(),
            peer: key,
        });
        let exec = RunnerExecutor::new(self.runner.clone());
        match Engine::spawn(cfg, link, exec, env, self.ledger.clone()) {
            Ok(h) => {
                let h = Arc::new(h);
                let events = h.subscribe();
                tokio::spawn(Self::engine_events(
                    self.me.clone(),
                    key,
                    d.name.clone(),
                    events,
                ));
                // If the link is already up, tell the engine at once.
                let mut pj = PeerJobs {
                    engine: h,
                    events: tx,
                    up: false,
                    relayed: false,
                };
                if let Some(st) = self.node.peer(&key) {
                    Self::link_changed(&mut pj, &st);
                }
                self.peers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key, pj);
            }
            Err(e) => warn!("Jobs with {} can't start: {e}", d.name),
        }
    }

    /// Whether `key`'s jobs have been told its link is up (`None`: no jobs for it).
    pub(crate) fn jobs_told_link_up(&self, key: &EndpointId) -> Option<bool> {
        self.peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .map(|pj| pj.up)
    }

    /// Tells an engine about a link change: up, down, or a path change.
    fn link_changed(pj: &mut PeerJobs, st: &PeerStatus) {
        let path_ok = matches!(
            st.path,
            PathStatus::DirectThisComputer
                | PathStatus::DirectSameNetwork
                | PathStatus::DirectInternet
                | PathStatus::Relayed
        );
        let up = st.state.is_linked() && path_ok;
        let relayed = st.path == PathStatus::Relayed;
        if up && !pj.up {
            let _ = pj.events.send(LinkEvent::Up {
                peer_version: st.version.clone().unwrap_or_default(),
                relayed,
            });
        } else if !up && pj.up {
            let cause = match st.state {
                LinkState::Asleep => DownCause::Asleep,
                LinkState::Updating => DownCause::Updating,
                _ => DownCause::Offline,
            };
            let _ = pj.events.send(LinkEvent::Down { cause });
        } else if up && relayed != pj.relayed {
            let _ = pj.events.send(LinkEvent::Path { relayed });
        }
        pj.up = up;
        pj.relayed = relayed;
    }

    /// A paired computer's link changed: its engine hears up, down or a path change,
    /// and the record notes a connect or disconnect.
    pub(crate) fn jobs_on_peer(&self, st: &PeerStatus) {
        if let Some(pj) = self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(&st.key)
        {
            let was_up = pj.up;
            Self::link_changed(pj, st);
            if pj.up != was_up {
                self.agent.record(&crate::logs::RecordEvent::Connection {
                    peer: fingerprint(&st.key),
                    peer_name: st.name.clone(),
                    change: if pj.up {
                        crate::logs::ConnectionChange::Connected
                    } else {
                        crate::logs::ConnectionChange::Disconnected
                    },
                    path: match st.path {
                        PathStatus::DirectInternet => crate::logs::PathType::DirectInternet,
                        PathStatus::Relayed => crate::logs::PathType::Relayed,
                        PathStatus::DirectSameNetwork | PathStatus::DirectThisComputer => {
                            crate::logs::PathType::DirectSameNetwork
                        }
                        _ => crate::logs::PathType::None,
                    },
                    signalling: st.signalling_used,
                });
            }
        }
    }

    /// A job message or report from `peer`: reports are kept for the peer list, and
    /// every job message goes to that computer's engine.
    pub(crate) fn jobs_message(&self, peer: EndpointId, msg: &Msg) {
        match msg {
            Msg::Capabilities(c) => {
                self.reports
                    .lock()
                    .unwrap_or_else(|x| x.into_inner())
                    .entry(peer)
                    .or_default()
                    .0 = Some(c.clone());
            }
            Msg::Resources(r) => {
                self.reports
                    .lock()
                    .unwrap_or_else(|x| x.into_inner())
                    .entry(peer)
                    .or_default()
                    .1 = Some(r.clone());
            }
            _ => {}
        }
        let to_engine = matches!(
            msg.class(),
            MsgClass::Report | MsgClass::NewJob | MsgClass::JobReply | MsgClass::RunningJob
        );
        if to_engine
            && let Some(pj) = self
                .peers
                .lock()
                .unwrap_or_else(|x| x.into_inner())
                .get(&peer)
        {
            let _ = pj.events.send(LinkEvent::Msg(msg.clone()));
        }
    }

    /// The pin is gone: its engine stops and its reports are forgotten.
    pub(crate) fn jobs_forget(&self, key: &EndpointId) {
        let jobs = self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
        if let Some(j) = jobs {
            tokio::spawn(async move {
                if let Ok(h) = Arc::try_unwrap(j.engine) {
                    h.shutdown().await;
                }
            });
        }
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
    }

    /// The agent stops: every engine shuts down (3 s each at most) and every
    /// keep-awake is let go.
    pub(crate) async fn jobs_shutdown(&self) {
        let jobs: Vec<PeerJobs> = self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .map(|(_, v)| v)
            .collect();
        for j in jobs {
            if let Ok(h) = Arc::try_unwrap(j.engine) {
                let _ = tokio::time::timeout(Duration::from_secs(3), h.shutdown()).await;
            }
        }
        self.keep_awake
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// Engine events → the API's job events, keep-awake and the record.
    async fn engine_events(
        me: Weak<Product>,
        key: EndpointId,
        name: String,
        mut rx: tokio::sync::broadcast::Receiver<link_jobs::engine::EngineEvent>,
    ) {
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            };
            let Some(p) = me.upgrade() else { return };
            let Some(job) = ev.job else { continue };
            if let EventKind::State { to, .. } = &ev.kind {
                p.on_job_state(&name, job, ev.role, *to);
            }
            let Some(engine) = p.engine(&key) else {
                continue;
            };
            let Ok(lists) = engine.lists().await else {
                continue;
            };
            let rec = lists
                .sent
                .iter()
                .chain(lists.running_for_others.iter())
                .find(|r| r.job == job);
            if let Some(r) = rec {
                p.bus.publish(Event::Job {
                    job: Box::new(convert::job(r, &key, &p.device_name)),
                });
            }
        }
    }

    fn on_job_state(
        &self,
        peer_name: &str,
        job: link_proto::JobId,
        role: Option<Side>,
        to: JobState,
    ) {
        let worker = role == Some(Side::Worker);
        if worker && to == JobState::Running {
            if self.agent.settings().keep_awake_for_jobs && self.shared_env.on_mains() {
                match self.agent.keep_awake_for_job(peer_name) {
                    Ok(Some(k)) => {
                        self.keep_awake
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(job, k);
                    }
                    Ok(None) => {}
                    Err(e) => warn!("{e}"),
                }
            }
        } else if !matches!(to, JobState::Running | JobState::Paused) {
            self.keep_awake
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&job);
        }
        if matches!(
            to,
            JobState::Done | JobState::Failed | JobState::Cancelled | JobState::Declined
        ) {
            let outcome = match to {
                JobState::Done => crate::logs::JobOutcome::Done,
                JobState::Failed => crate::logs::JobOutcome::Failed,
                JobState::Cancelled => crate::logs::JobOutcome::Cancelled,
                _ => crate::logs::JobOutcome::Declined,
            };
            let job_type = String::new();
            if worker {
                self.agent.record(&crate::logs::RecordEvent::job_run(
                    &job, peer_name, &job_type, outcome,
                ));
            } else {
                self.agent.record(&crate::logs::RecordEvent::JobSent {
                    job: job.hex(),
                    peer: peer_name.into(),
                    job_type,
                    outcome: Some(outcome),
                });
            }
        }
    }
}
