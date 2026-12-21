//! Signed app updates over a direct, already paired home connection.
//! The wire carries five request bytes and a small status reply. All installer
//! decisions, network downloads and file changes belong to the receiving app.
use super::{Product, convert, peripherals::Choice};
use anyhow::{Result, ensure};
use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_api::{self as api, ApiError, ApiResult, ReleaseState as State};
use link_core::{handshake::LinkState, node::PathStatus};
use link_proto::StreamKind;
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::time::timeout;

const BUILD: &str = include_str!("../../../../APP_VERSION");
const STATUS: &[u8; 5] = b"ELU1?";
const UPDATE: &[u8; 5] = b"ELU1!";
const DEADLINE: Duration = Duration::from_secs(3);
const COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    build: String,
    state: State,
}

struct Attempt {
    peer: EndpointId,
    ticket: api::AppId,
    state: State,
    changed: Instant,
}
impl Attempt {
    fn active(&self) -> bool {
        let limit = match self.state {
            State::Requested => 15,
            State::Checking => 550,
            State::Waiting => 610,
            State::Installing => 60,
            _ => return false,
        };
        self.changed.elapsed() < Duration::from_secs(limit)
    }

    fn result(&self) -> State {
        match self.state {
            State::Current | State::Failed => self.state,
            _ if self.active() => self.state,
            _ => State::Failed,
        }
    }

    fn advance(&mut self, r: &api::ReleaseReport) -> bool {
        if self.ticket != r.ticket || !self.active() {
            return false;
        }
        match (self.state, r.state) {
            (State::Requested, State::Checking)
            | (State::Checking, State::Current | State::Waiting)
            | (State::Waiting, State::Installing)
            | (_, State::Failed) => {
                self.state = r.state;
                self.changed = Instant::now();
                true
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Releases(Mutex<Option<Attempt>>);

fn on_home(path: &PathStatus) -> bool {
    matches!(
        path,
        PathStatus::DirectSameNetwork | PathStatus::DirectThisComputer
    )
}

impl Product {
    pub(super) fn release_handler(self: &Arc<Self>) -> link_modules::set::UpdateHandler {
        let weak = Arc::downgrade(self);
        let capacity = Arc::new(tokio::sync::Semaphore::new(8));
        Arc::new(move |peer, send, recv| {
            let Ok(permit) = capacity.clone().try_acquire_owned() else {
                return;
            };
            let Some(p) = weak.upgrade() else { return };
            tokio::spawn(async move {
                let _permit = permit;
                let _ = timeout(DEADLINE, p.answer_release(peer, send, recv)).await;
            });
        })
    }

    fn home_peer(&self, key: &EndpointId) -> Option<api::JobPeer> {
        if self.paused.load(Ordering::SeqCst) || self.settings_refused().is_some() {
            return None;
        }
        let st = self.node.peer(key)?;
        if st.state != LinkState::Ready || !on_home(&st.path) {
            return None;
        }
        let list = self.paired_list();
        if list.refusal().is_some() {
            return None;
        }
        Some(api::JobPeer {
            id: convert::device_id(key),
            name: list.get(key)?.name.clone(),
        })
    }

    fn permission(&self, key: &EndpointId, peer: &api::JobPeer) -> State {
        if self.peripherals_choice(key) == Choice::Off
            || !self.input_settings().peer(&peer.id).allowed
            || !self.dir.join("auto-update.enabled").is_file()
        {
            return State::LocalOnly;
        }
        if self.settings().ask_before_peer_update {
            return State::ApprovalRequired;
        }
        State::Ready
    }

    fn release_state(&self, key: EndpointId, request: bool) -> Option<State> {
        let peer = self.home_peer(&key)?;
        let permission = self.permission(&key, &peer);
        if permission != State::Ready {
            return Some(permission);
        }
        let mut slot = self.releases.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(attempt) = slot.as_ref() {
            if attempt.active() || attempt.changed.elapsed() < COOLDOWN {
                return Some(if attempt.peer == key {
                    attempt.result()
                } else {
                    State::LocalOnly
                });
            }
            if !request
                && attempt.peer == key
                && attempt.changed.elapsed() < Duration::from_secs(900)
            {
                return Some(attempt.result());
            }
        }
        if !request {
            return Some(State::Ready);
        }
        let mut id = [0; 16];
        getrandom::fill(&mut id).ok()?;
        let ticket = api::AppId::from_bytes(&id);
        *slot = Some(Attempt {
            peer: key,
            ticket: ticket.clone(),
            state: State::Requested,
            changed: Instant::now(),
        });
        drop(slot);
        self.bus.publish(api::Event::SignedUpdate { ticket, peer });
        Some(State::Requested)
    }

    async fn answer_release(
        &self,
        peer: EndpointId,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        ensure!(self.home_peer(&peer).is_some());
        // Require an exact verb and FIN. No extra data, even after a valid prefix.
        let bytes = recv.read_to_end(5).await?;
        ensure!(bytes == STATUS || bytes == UPDATE);
        let Some(state) = self.release_state(peer, bytes == UPDATE) else {
            return Ok(());
        };
        let r = Reply {
            build: BUILD.trim().into(),
            state,
        };
        send.write_all(&serde_json::to_vec(&r)?).await?;
        send.finish()?;
        Ok(())
    }

    pub(super) fn report_release(&self, r: api::ReleaseReport) -> ApiResult<api::Ack> {
        let stale = || ApiError::conflict("conflict", "This update request is no longer active.");
        let key = self
            .releases
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|a| a.ticket == r.ticket)
            .map(|a| a.peer)
            .ok_or_else(stale)?;
        // Recheck the live path, pairing and local choices on each transition,
        // especially immediately before committing to a restart.
        let allowed = self
            .home_peer(&key)
            .is_some_and(|p| self.permission(&key, &p) == State::Ready);
        let mut slot = self.releases.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(attempt) = slot.as_mut().filter(|a| a.ticket == r.ticket) else {
            return Err(stale());
        };
        if !allowed {
            attempt.state = State::Failed;
            return Err(stale());
        }
        if !attempt.advance(&r) {
            return Err(stale());
        }
        Ok(api::Ack::new(r.state.text()))
    }

    pub(super) fn revoke_release(&self, key: &EndpointId) {
        let mut slot = self.releases.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|a| a.peer == *key) {
            *slot = None;
        }
    }

    async fn query_release(&self, key: EndpointId, request: bool) -> Option<Reply> {
        self.home_peer(&key)?;
        let conn = self.node.connection(&key)?;
        let read = async {
            let (mut send, mut recv) = conn.open_bi().await.ok()?;
            send.write_all(&[StreamKind::Update as u8]).await.ok()?;
            send.write_all(if request { UPDATE } else { STATUS })
                .await
                .ok()?;
            send.finish().ok()?;
            let reply: Reply = serde_json::from_slice(&recv.read_to_end(192).await.ok()?).ok()?;
            let v = semver::Version::parse(&reply.build).ok()?;
            if !v.pre.is_empty() || !v.build.is_empty() {
                return None;
            }
            self.home_peer(&key)?;
            Some(reply)
        };
        timeout(DEADLINE, read).await.ok().flatten()
    }

    pub(super) async fn check_releases(self: &Arc<Self>) -> api::UpdateCheck {
        let mut checks = tokio::task::JoinSet::new();
        let mut peers = Vec::new();
        for p in self.api_peers() {
            let Some(key) = convert::endpoint_id(&p.id) else {
                continue;
            };
            let agent = self.clone();
            checks.spawn(async move {
                let reply = agent.query_release(key, false).await;
                let mut v = api::PeerVersion::new(api::JobPeer{id:p.id, name:p.name},
                    reply.as_ref().map(|r| r.build.clone()),BUILD.trim());
                v.update = reply.map(|r| r.state);
                v.text = v.update.map(|s|s.text().to_owned())
                    .unwrap_or_else(|| "No running build reported. This needs a local connection and Link 0.7.15 or later.".into());
                v
            });
        }
        while let Some(Ok(v)) = checks.join_next().await {
            peers.push(v);
        }
        peers.sort_by(|a, b| a.peer.id.cmp(&b.peer.id));
        let current = BUILD.trim();
        let newest = peers
            .iter()
            .filter_map(|v| semver::Version::parse(v.version.as_ref()?).ok())
            .chain(semver::Version::parse(current))
            .max()
            .map(|v| v.to_string());
        api::UpdateCheck {
            current_version: current.into(),
            newest_version: newest,
            text: format!("This computer runs Evani Link {current}."),
            peers,
        }
    }

    pub(super) async fn request_release(
        &self,
        id: &api::DeviceId,
    ) -> ApiResult<api::UpdateProgress> {
        let key = convert::endpoint_id(id).ok_or_else(ApiError::unknown_peer)?;
        if !self.paired_list().contains(&key) {
            return Err(ApiError::unknown_peer());
        }
        let peer = self.home_peer(&key).ok_or_else(|| {
            ApiError::unavailable("Use an active, direct home network connection.")
        })?;
        let r = self.query_release(key, true).await.ok_or_else(|| ApiError::unavailable(
            "No update acknowledgement. The other computer needs a compatible receiver (0.7.15 or later). Check its build before retrying."))?;
        let stage = match r.state {
            State::Requested => api::UpdateStage::Requested,
            State::Checking => api::UpdateStage::Checking,
            State::Waiting => api::UpdateStage::Receiving,
            State::Installing => api::UpdateStage::Installing,
            State::Current => api::UpdateStage::Done,
            _ => api::UpdateStage::Failed,
        };
        Ok(api::UpdateProgress {
            peer: Some(peer),
            version: r.build,
            stage,
            text: r.state.text().into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_path_rejects_relay_and_internet() {
        assert!(on_home(&PathStatus::DirectSameNetwork));
        assert!(!on_home(&PathStatus::DirectInternet));
        assert!(!on_home(&PathStatus::Relayed));
        assert!(!on_home(&PathStatus::AsleepOffline));
    }
}
