//! A module that is stuck can't starve the others of the link's stream credit.
//!
//! Every module of a paired computer shares that computer's one link, and QUIC lets the
//! computer have only so many streams open on it at once (100 two-way streams). From
//! the second review's probe D: a screen module stuck at its first stream, a viewer
//! retrying, and 98 streams waiting on the screen lane used up the credit, so the next
//! project-sync stream (another module) timed out. Each module's lane now holds at most
//! [`link_modules::STREAM_BUDGET`] streams from one computer and refuses the rest with
//! the link's "error" code, without touching the other modules or the same module for
//! another computer.

mod support;

use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_modules::{Ctx, FeatureModule, Links, ModuleId, ModuleSet, TransportKind};
use link_proto::{StreamKind, close_code};
use support::*;

/// A gate a module waits at until the test opens it.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

fn ack_now(mut send: SendStream) {
    tokio::spawn(async move {
        let _ = send.write_all(&[ACK]).await;
        let _ = send.finish();
        let _ = send.stopped().await;
    });
}

/// A screen module stuck on one computer's streams (a lock it doesn't get until the
/// gate opens); it answers everyone else's at once, and that computer's once the gate
/// is open.
struct StuckScreen {
    gate: Arc<Gate>,
    stuck_for: EndpointId,
}

impl FeatureModule for StuckScreen {
    fn id(&self) -> ModuleId {
        ModuleId::Screen
    }

    fn on_stream(
        &self,
        _ctx: &Ctx,
        peer: EndpointId,
        _kind: StreamKind,
        send: SendStream,
        _recv: RecvStream,
    ) {
        if peer == self.stuck_for {
            self.gate.wait();
        }
        ack_now(send);
    }
}

/// Project sync that answers every stream at once.
struct AckSync;

impl FeatureModule for AckSync {
    fn id(&self) -> ModuleId {
        ModuleId::ProjectSync
    }

    fn on_stream(
        &self,
        _ctx: &Ctx,
        _peer: EndpointId,
        _kind: StreamKind,
        send: SendStream,
        _recv: RecvStream,
    ) {
        ack_now(send);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_module_with_streams_waiting_starves_no_other_module() {
    let rig = Rig::new(
        "budget-stuck",
        &[TransportKind::Local, TransportKind::Local],
    )
    .await;
    let (b, d, hub) = (&rig.others[0], &rig.others[1], rig.hub.id());
    let gate = Arc::new(Gate::default());
    let set = ModuleSet::new(
        Links::new(rig.hub.clone()),
        vec![
            Arc::new(StuckScreen {
                gate: gate.clone(),
                stuck_for: b.id(),
            }),
            Arc::new(AckSync),
        ],
    );
    set.start();
    set.install();
    assert_eq!(ask(b, &hub, StreamKind::App, b"p").await, Answer::Ack);

    // B asks for the screen again and again (as a viewer retrying would), each time
    // giving up on the stream (it drops its ends).
    let conn = b.connection(&hub).expect("linked");
    let mut opened = 0;
    for _ in 0..300 {
        let Ok(Ok((mut send, recv))) =
            tokio::time::timeout(Duration::from_millis(500), conn.open_bi()).await
        else {
            break;
        };
        if send.write_all(&[StreamKind::Screen as u8]).await.is_err() {
            break;
        }
        drop((send, recv));
        opened += 1;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let screen = set
        .instance(ModuleId::Screen, TransportKind::Local)
        .unwrap()
        .clone();
    let waiting = screen.queued();
    println!("B opened {opened} screen streams; {waiting} wait on the stuck screen lane");

    // Another module of B's still gets its streams answered.
    let app =
        tokio::time::timeout(Duration::from_secs(5), ask(b, &hub, StreamKind::App, b"p")).await;
    assert_eq!(
        app.ok(),
        Some(Answer::Ack),
        "B's project sync is answered while its screen module is stuck"
    );
    assert!(
        waiting <= 40,
        "at most the stream budget waits on the stuck lane ({waiting})"
    );
    // B's next screen stream is refused with the link's "error" code at once.
    assert_eq!(
        stopped_with(b, &hub, StreamKind::Screen, b"").await,
        Some(u64::from(close_code::ERROR)),
        "past its budget the stuck module's streams are refused cleanly"
    );
    // The same module for another computer is not held up.
    assert_eq!(ask(d, &hub, StreamKind::Screen, b"").await, Answer::Ack);

    // Once the screen module answers again, B's screen streams are answered too.
    gate.open();
    until("the screen lane drained", || screen.queued() == 0).await;
    assert_eq!(ask(b, &hub, StreamKind::Screen, b"").await, Answer::Ack);
    set.stop();
    rig.shutdown().await;
}
