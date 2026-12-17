//! From the core's facts to the local API's words (BUILD-PLAN M4 "Words, built from
//! the core's facts"). Pure functions, tested here.

use iroh::EndpointId;
use link_api as api;
use link_core::{handshake::LinkState as CoreLink, node::PathStatus as CorePath, node::PeerStatus};
use link_jobs::state::JobRecord;
use link_proto::{CapabilityReport, ResourceReport, Side};

/// The API's ID of a device key.
pub fn device_id(key: &EndpointId) -> api::DeviceId {
    api::DeviceId::from_bytes(key.as_bytes())
}

/// The device key behind an API ID, if it is one.
pub fn endpoint_id(id: &api::DeviceId) -> Option<EndpointId> {
    EndpointId::from_bytes(&id.to_bytes()).ok()
}

/// SPEC 3.1 states in the API's words.
pub fn link_state(s: CoreLink) -> api::LinkState {
    match s {
        CoreLink::Connecting => api::LinkState::Connecting,
        CoreLink::Authenticating => api::LinkState::Authenticating,
        CoreLink::VersionCheck => api::LinkState::CheckingVersion,
        CoreLink::PremiumCheck => api::LinkState::CheckingPremium,
        CoreLink::Ready => api::LinkState::Ready,
        CoreLink::UpdateNeeded | CoreLink::Updating => api::LinkState::UpdateNeeded,
        CoreLink::PremiumNeeded => api::LinkState::PremiumNeeded,
        CoreLink::Reconnecting => api::LinkState::Reconnecting,
        CoreLink::WaitingDirect => api::LinkState::WaitingForDirect,
        CoreLink::Asleep => api::LinkState::Asleep,
        CoreLink::Closed => api::LinkState::Offline,
    }
}

/// Why a peer waits for a direct path, from the sentence `link-core` wrote.
pub fn wait_reason(text: &str) -> api::WaitReason {
    let t = text.to_ascii_lowercase();
    if t.starts_with("same network only") {
        api::WaitReason::NotOnThisNetwork
    } else if t.contains("turned this computer away") {
        api::WaitReason::IntroductionsRefused
    } else if t.contains("block direct connections") {
        api::WaitReason::BlockedByRouters
    } else if t.contains("firewall") {
        api::WaitReason::Firewall
    } else {
        api::WaitReason::StillTrying
    }
}

/// SPEC 1.5 path words for a peer.
pub fn path_status(p: &CorePath, state: CoreLink, name: &str) -> api::PathStatus {
    match p {
        CorePath::DirectThisComputer => api::PathStatus::new(api::PathKind::DirectThisComputer),
        CorePath::DirectSameNetwork => api::PathStatus::new(api::PathKind::DirectSameNetwork),
        CorePath::DirectInternet => api::PathStatus::new(api::PathKind::DirectInternet),
        CorePath::Relayed => api::PathStatus::new(api::PathKind::RelayedOwn),
        CorePath::Waiting(reason) => {
            let mut s = api::PathStatus::waiting(wait_reason(reason), name);
            // Keep link-core's own, more specific sentence.
            s.reason_text = Some(reason.clone());
            s
        }
        CorePath::AsleepOffline => {
            if state == CoreLink::Asleep {
                api::PathStatus::asleep(name)
            } else {
                api::PathStatus {
                    reason_text: Some(format!("{name} is asleep, offline or not reachable yet.")),
                    ..api::PathStatus::new(api::PathKind::AsleepOffline)
                }
            }
        }
    }
}

/// Everything the API shows about one paired computer.
#[allow(clippy::too_many_arguments)]
pub fn peer(
    st: &PeerStatus,
    fingerprint: String,
    paired_unix: u64,
    last_seen_unix: Option<u64>,
    reports: Option<&(Option<CapabilityReport>, Option<ResourceReport>)>,
) -> api::Peer {
    let link = link_state(st.state);
    let mut link_text = link.text().to_string();
    if let Some(d) = &st.detail
        && matches!(
            link,
            api::LinkState::UpdateNeeded | api::LinkState::PremiumNeeded
        )
    {
        link_text = d.clone();
    }
    let resources = match reports {
        Some((Some(c), Some(r))) => Some(api::ResourcesSummary::from_reports(c, r)),
        _ => None,
    };
    api::Peer {
        id: device_id(&st.key),
        name: st.name.clone(),
        fingerprint,
        os: st.os.clone().unwrap_or_default(),
        link,
        link_text,
        path: path_status(&st.path, st.state, &st.name),
        signalling: api::SignallingFlag::new(st.signalling_used),
        version: st.version.clone(),
        open: api::PeerOpen::new(st.open, None),
        resources,
        last_seen_unix,
        paired_unix,
        retry_in_secs: st.retry_in_secs(std::time::SystemTime::now()),
        next_attempt_at: st.next_attempt_at.and_then(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as u64)
        }),
        attempt: st.attempt,
    }
}

/// One job record in the API's words. `me` is this computer's name.
pub fn job(r: &JobRecord, peer: &EndpointId, me: &str) -> api::Job {
    let direction = match r.role {
        Side::Requester => api::JobDirection::Sent,
        Side::Worker => api::JobDirection::RunningForOther,
    };
    let state: api::JobState = r.state.into();
    let state_text = match &r.pause {
        Some(p) => p.sentence(me, &r.peer),
        None => state.text(direction, Some(&r.peer)),
    };
    let end_reason = r.end.as_ref().map(|e| api::Reason {
        code: e.code.clone(),
        message: e.message.clone(),
    });
    let declined = (state == api::JobState::Declined)
        .then(|| end_reason.clone())
        .flatten();
    let failed = match (&r.failure, state) {
        (Some(f), api::JobState::Failed) => Some(api::Reason::failure(f.reason, f.message.clone())),
        (None, api::JobState::Failed) => end_reason.clone(),
        _ => None,
    };
    let cancelled = (state == api::JobState::Cancelled)
        .then(|| {
            r.end.as_ref().map(|e| api::Cancellation {
                by: match e.by {
                    Some(Side::Worker) => "worker".into(),
                    _ => "requester".into(),
                },
                reason: e.message.clone(),
            })
        })
        .flatten();
    let progress = match state {
        api::JobState::Running
        | api::JobState::Returning
        | api::JobState::Sending
        | api::JobState::Paused
        | api::JobState::Done => Some(r.progress_permille.min(1000)),
        _ => None,
    };
    api::Job {
        id: r.job.into(),
        direction,
        job_type: r.job_type.clone(),
        title: r.title.clone(),
        peer: Some(api::JobPeer {
            id: device_id(peer),
            name: r.peer.clone(),
        }),
        state,
        state_text,
        progress_permille: progress,
        note: r.progress_note.clone(),
        queue_position: r.queue_position,
        parts: Vec::new(),
        declined,
        failed,
        cancelled,
        relayed: false,
        created_unix: r.created_ms / 1000,
        updated_unix: r.updated_ms / 1000,
        can_cancel: !state.is_end(),
        can_retry: state.can_retry() && direction == api::JobDirection::Sent,
        result_folder: (direction == api::JobDirection::Sent && state == api::JobState::Done)
            .then(|| r.result_dir.as_ref().map(|d| d.display().to_string()))
            .flatten(),
    }
}

/// The connection log summed up, in the API's shape.
pub fn connection_stats(records: &[link_core::connlog::Record]) -> api::ConnectionStats {
    use link_core::connlog::Outcome;
    let s = link_core::connlog::summarize(records);
    let mut reasons = std::collections::BTreeMap::new();
    for r in records {
        if r.outcome == Outcome::NoDirectPath {
            let code = match wait_reason(r.reason.as_deref().unwrap_or("")) {
                api::WaitReason::BlockedByRouters => "blocked_by_routers",
                api::WaitReason::IntroductionsRefused => "introductions_refused",
                api::WaitReason::Firewall => "firewall",
                api::WaitReason::NotOnThisNetwork => "not_on_this_network",
                _ => "still_trying",
            };
            *reasons.entry(code.to_string()).or_insert(0u64) += 1;
        }
        if r.outcome == Outcome::Failed {
            *reasons.entry("not_reachable".to_string()).or_insert(0u64) += 1;
        }
    }
    let median = s.median_ms_to_direct.map(|ms| ms as f64 / 1000.0);
    api::ConnectionStats {
        attempts: s.attempts as u64,
        direct_same_network: s.direct_same_network as u64,
        direct_internet: s.direct_internet as u64,
        direct_this_computer: s.direct_this_computer as u64,
        relayed_own: s.relayed_own as u64,
        no_direct_path: s.no_direct_path as u64,
        direct_percent: (s.attempts > 0).then_some(s.direct_percent),
        median_secs_to_direct: median,
        port_mapping_worked: records
            .iter()
            .filter(|r| r.port_mapping == Some(true))
            .count() as u64,
        ipv6_available: records.iter().filter(|r| r.ipv6 == Some(true)).count() as u64,
        introductions_used: s.introductions_used as u64,
        no_direct_reasons: reasons,
        since_unix: records.iter().map(|r| r.at).min(),
        text: api::ConnectionStats::summary_text(s.attempts as u64, s.direct as u64, median),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_core::connlog::{Outcome, Record};

    fn rec(outcome: Outcome, ms: Option<u64>, reason: Option<&str>) -> Record {
        Record {
            at: 1_000,
            peer: "AAAA".into(),
            outcome,
            reason: reason.map(str::to_string),
            ms_to_direct: ms,
            port_mapping: None,
            ipv6: Some(false),
            introductions_used: false,
            address_kind: None,
            adapter: None,
            adapter_kind: None,
        }
    }

    #[test]
    fn stats_count_twenty_attempts_with_five_failures() {
        let mut v = Vec::new();
        for i in 0..15 {
            v.push(rec(Outcome::DirectThisComputer, Some(100 + i), None));
        }
        for _ in 0..5 {
            v.push(rec(
                Outcome::Failed,
                None,
                Some("The other computer is asleep, offline or not reachable from here."),
            ));
        }
        let s = connection_stats(&v);
        assert_eq!(s.attempts, 20);
        assert_eq!(s.direct_this_computer, 15);
        assert_eq!(s.direct_percent, Some(75.0));
        assert_eq!(s.no_direct_reasons.get("not_reachable"), Some(&5));
        assert!(
            s.text.starts_with("20 connection attempts, 75% direct."),
            "{}",
            s.text
        );
    }

    #[test]
    fn waiting_reasons_map_to_the_api_codes() {
        assert_eq!(
            wait_reason(
                "Both computers found each other, but their networks block direct connections."
            ),
            api::WaitReason::BlockedByRouters
        );
        assert_eq!(
            wait_reason("The introductions server turned this computer away"),
            api::WaitReason::IntroductionsRefused
        );
        assert_eq!(
            wait_reason("Check that the firewall allows Evani.Link."),
            api::WaitReason::Firewall
        );
        assert_eq!(
            wait_reason(link_core::scope::NOT_ON_THIS_NETWORK),
            api::WaitReason::NotOnThisNetwork
        );
        assert_eq!(
            wait_reason(link_core::scope::PEER_SAME_NETWORK_ONLY),
            api::WaitReason::NotOnThisNetwork
        );
    }

    #[test]
    fn every_core_state_has_api_words() {
        for s in [
            CoreLink::Connecting,
            CoreLink::Authenticating,
            CoreLink::VersionCheck,
            CoreLink::PremiumCheck,
            CoreLink::Ready,
            CoreLink::UpdateNeeded,
            CoreLink::PremiumNeeded,
            CoreLink::Updating,
            CoreLink::Reconnecting,
            CoreLink::WaitingDirect,
            CoreLink::Asleep,
            CoreLink::Closed,
        ] {
            assert!(!link_state(s).text().is_empty());
        }
    }
}
