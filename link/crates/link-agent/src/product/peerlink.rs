//! The job engine's view of one paired computer (`link_jobs::engine::PeerLink`) on
//! top of `link-core`'s session and `link-transfer`'s hub (BUILD-PLAN M7 "Dispatch
//! and return" on `link-transfer`).

use std::{path::PathBuf, sync::Arc};

use iroh::EndpointId;
use link_core::node::{Node, PathStatus};
use link_jobs::engine::{LinkError, LinkEvent, Meter, PeerLink, TransferError};
use link_proto::{Msg, TransferId, TransferPurpose};
use link_transfer::{ExpectedTransfers, HubEvent, Outgoing, Peer, ReceivePlan, TransferHub};
use tokio::sync::{Mutex, mpsc, watch};

/// The link to one peer for its job engine.
pub struct NodePeerLink {
    pub node: Node,
    pub peer: EndpointId,
    pub name: String,
    pub hub: TransferHub,
    pub expected: Arc<ExpectedTransfers>,
    pub events: Mutex<mpsc::UnboundedReceiver<LinkEvent>>,
}

/// The path gate for transfers (SPEC 6.3 "Direct only"): data moves only while the
/// link is ready on a direct path, or relayed through the owner's own relay when
/// "Direct only" is off.
pub fn gate(node: Node, peer: EndpointId, name: String) -> Arc<dyn link_transfer::Gate> {
    Arc::new(move || match node.peer(&peer) {
        Some(st) if node.connection(&peer).is_some() => {
            let _ = st;
            Ok(())
        }
        Some(st) if st.path == PathStatus::Relayed => Err(format!(
            "Waiting for a direct path to {name} (\"Direct only\" is on)."
        )),
        _ => Err(format!("Waiting for a direct path to {name}.")),
    })
}

/// The transfer engine's typed reason (BUILD-PLAN M6 robustness 8) to the job
/// engine's error. The job and the API show the reason's plain sentence; only a
/// dropped link becomes "link down" (the job pauses until the link is back). A
/// transfer that timed out with the link up is tried again like a failure.
pub(crate) fn transfer_error(e: link_transfer::TransferError) -> TransferError {
    use link_transfer::{Reason, TransferError as T};
    match e {
        T::Declined(_, m) => TransferError::Declined(m),
        T::Interrupted(Reason::ConnectionLost, _) => TransferError::LinkDown,
        other => TransferError::Failed(other.to_string()),
    }
}

impl PeerLink for NodePeerLink {
    async fn send(&self, msg: Msg) -> Result<(), LinkError> {
        if self
            .node
            .peer(&self.peer)
            .is_none_or(|s| !s.state.is_linked())
        {
            return Err(LinkError::Down);
        }
        self.node
            .send(&self.peer, msg)
            .await
            .map_err(|e| LinkError::Other(e.to_string()))
    }

    async fn recv(&self) -> Option<LinkEvent> {
        self.events.lock().await.recv().await
    }

    async fn send_folder(
        &self,
        transfer: TransferId,
        purpose: TransferPurpose,
        folder: PathBuf,
        meter: watch::Sender<Meter>,
    ) -> Result<(), TransferError> {
        let Some(conn) = self.node.connection(&self.peer) else {
            return Err(TransferError::LinkDown);
        };
        let outgoing = Outgoing::from_dir(transfer, purpose, &folder)
            .await
            .map_err(transfer_error)?;
        let peer = Peer::new(self.peer, self.name.clone()).with_gate(gate(
            self.node.clone(),
            self.peer,
            self.name.clone(),
        ));
        let task = self.hub.send(conn, peer, Arc::new(outgoing));
        let mut progress = task.progress();
        // The task is cancelled if this future is dropped (cancel or shutdown).
        let cancel = task.canceller();
        struct OnDrop<F: Fn(&str)>(Option<F>);
        impl<F: Fn(&str)> Drop for OnDrop<F> {
            fn drop(&mut self) {
                if let Some(f) = self.0.take() {
                    f("stopped");
                }
            }
        }
        let mut guard = OnDrop(Some(cancel));
        let wait = task.wait();
        tokio::pin!(wait);
        let result = loop {
            tokio::select! {
                r = &mut wait => break r,
                changed = progress.changed() => {
                    if changed.is_ok() {
                        let p = progress.borrow_and_update().clone();
                        meter.send_replace(Meter {
                            started: p.total_bytes > 0,
                            done: p.done_bytes,
                            total: p.total_bytes,
                        });
                    }
                }
            }
        };
        guard.0 = None;
        result.map(|_| ()).map_err(transfer_error)
    }

    async fn receive_folder(
        &self,
        expect: Option<TransferId>,
        purpose: TransferPurpose,
        into: PathBuf,
        meter: watch::Sender<Meter>,
    ) -> Result<TransferId, TransferError> {
        // Subscribe before expecting, so the start of the transfer is not missed.
        let mut events = self.hub.subscribe();
        self.expected.expect(
            self.peer,
            purpose.clone(),
            ReceivePlan {
                dest: into,
                allowed_bytes: None,
            },
        );
        struct Forget<'a>(&'a ExpectedTransfers, EndpointId, TransferPurpose);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                self.0.forget(&self.1, &self.2);
            }
        }
        let _forget = Forget(&self.expected, self.peer, purpose.clone());
        // A transfer that is already running (after a reconnect) counts too.
        let mut found = self
            .hub
            .active_incoming()
            .into_iter()
            .find(|(p, t)| *p == self.peer && expect.is_none_or(|e| e == *t))
            .map(|(_, t)| t);
        let transfer = loop {
            if let Some(t) = found.take() {
                break t;
            }
            match events.recv().await {
                Ok(HubEvent::IncomingStarted {
                    peer,
                    transfer,
                    purpose: p,
                    ..
                }) if peer == self.peer && p == purpose && expect.is_none_or(|e| e == transfer) => {
                    found = Some(transfer);
                }
                Ok(HubEvent::IncomingEnded {
                    peer,
                    transfer,
                    result,
                }) if peer == self.peer && expect == Some(transfer) => {
                    return result.map(|_| transfer).map_err(transfer_error);
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => {
                    return Err(TransferError::Failed(
                        "The transfer service stopped.".into(),
                    ));
                }
            }
        };
        if let Some(mut progress) = self.hub.incoming_progress(&self.peer, &transfer) {
            let wait = self.hub.wait_received(&self.peer, &transfer);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    r = &mut wait => return r.map(|_| transfer).map_err(transfer_error),
                    changed = progress.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let p = progress.borrow_and_update().clone();
                        meter.send_replace(Meter { started: true, done: p.done_bytes, total: p.total_bytes });
                    }
                }
            }
        }
        self.hub
            .wait_received(&self.peer, &transfer)
            .await
            .map(|_| transfer)
            .map_err(transfer_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_transfer::{Reason, Words};

    /// BUILD-PLAN M6 check 10, the jobs half: each typed reason reaches the job
    /// engine (and from there the job and the API) with its plain sentence.
    #[test]
    fn m6_check10_jobs_show_each_reasons_sentence() {
        let w = Words {
            receiver: "Laptop B".into(),
            sender: "Laptop A".into(),
            file: "\"a.bin\"".into(),
            need: "14 GB".into(),
            has: "6 GB".into(),
            limit: "100,000".into(),
            count: "100,001".into(),
            who: "Laptop A".into(),
            detail: ": the job was cancelled".into(),
        };
        for r in Reason::ALL {
            let sentence = r.sentence(&w);
            let mapped = transfer_error(link_transfer::TransferError::new(r, sentence.clone()));
            match (r, &mapped) {
                (Reason::ConnectionLost, TransferError::LinkDown) => {}
                (_, TransferError::Declined(m) | TransferError::Failed(m)) => {
                    assert_eq!(m, &sentence, "{}", r.code());
                    assert!(!mapped.to_string().contains(r.code()), "{mapped}");
                }
                _ => panic!("{} became {mapped:?}", r.code()),
            }
        }
        assert!(matches!(
            transfer_error(link_transfer::TransferError::new(Reason::NoSpace, "x")),
            TransferError::Declined(_)
        ));
        assert!(matches!(
            transfer_error(link_transfer::TransferError::new(Reason::TimedOut, "x")),
            TransferError::Failed(_)
        ));
    }
}
