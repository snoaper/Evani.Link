//! A fault in one module instance stays there.
//!
//! One computer (the hub, with every module) is linked to two others on 127.0.0.1
//! (in-memory keys): B on the local transport and C on the internet transport. Then:
//!
//! 1. File sharing on the local transport is made to panic while it takes B's transfer.
//!    Only that instance fails: file sharing still works for C over the internet, and
//!    keyboard and mouse, the clipboard, screen, camera and microphone, jobs and project
//!    sync still work for B on the local link, which stays up on the same connection.
//!    After its pause it starts again by itself and takes B's transfers again.
//!    Its other sessions on that transport (B's transfers) are ended; C's are not.
//! 2. A panic inside one of an instance's own tasks (serving B's drag) ends only B's
//!    sessions of it: the instance keeps running, takes B's next drag at once, and
//!    everything still works for C.
//! 3. A panic while one module hears a link change doesn't keep the change from the
//!    others.
//! 4. A disconnect: C's computer goes away. The internet instances keep running and
//!    everything still works for B.

mod support;

use std::{sync::atomic::Ordering, time::Duration};

use link_input::proto::{ClipNote, Open};
use link_modules::{Health, ModuleId, TransportKind};
use link_proto::{StreamKind, close_code};
use support::*;

/// A failed instance waits 3 s before it starts again, so the test sees it down.
fn slow_restarts(rig: &Rig) {
    rig.set.set_restart_plan(link_modules::RestartPlan {
        first: Duration::from_secs(3),
        max: Duration::from_secs(3),
        ..link_modules::RestartPlan::default()
    });
}

/// Everything but file sharing still works for `from` (B, on the local link).
async fn the_rest_works(rig: &Rig, from: usize) {
    let (n, hub) = (&rig.others[from], rig.hub.id());
    let me = n.id();
    assert_eq!(
        ask_input(n, &hub, &Open::ViewCaps).await,
        Answer::Ack,
        "keyboard and mouse"
    );
    let note = Open::Note(ClipNote {
        clock: 3,
        copying: false,
    });
    assert_eq!(
        ask_input(n, &hub, &note).await,
        Answer::Ack,
        "the clipboard"
    );
    assert_eq!(
        ask(n, &hub, StreamKind::Screen, b"p").await,
        Answer::Ack,
        "screen"
    );
    assert_eq!(
        ask(n, &hub, StreamKind::Camera, b"p").await,
        Answer::Ack,
        "camera"
    );
    assert_eq!(
        ask(n, &hub, StreamKind::Audio, b"p").await,
        Answer::Ack,
        "microphone"
    );
    assert_eq!(
        ask(n, &hub, StreamKind::App, b"p").await,
        Answer::Ack,
        "project sync"
    );
    let jobs = rig.recs.get(ModuleId::Jobs).clone();
    let before = jobs.count("job_message", &me);
    n.send(&hub, job_report()).await.expect("a job report");
    until("the job report arrives", || {
        jobs.count("job_message", &me) > before
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_in_local_file_sharing_stays_there() {
    let rig = Rig::new(
        "fault-call",
        &[TransportKind::Local, TransportKind::Internet],
    )
    .await;
    slow_restarts(&rig);
    let (b, c, hub) = (&rig.others[0], &rig.others[1], rig.hub.id());
    let link_b = rig
        .hub
        .connection(&b.id())
        .expect("B is linked")
        .stable_id();
    // Both work at first.
    assert_eq!(
        ask(b, &hub, StreamKind::TransferControl, b"m").await,
        Answer::Ack
    );
    assert_eq!(
        ask(c, &hub, StreamKind::TransferControl, b"m").await,
        Answer::Ack
    );

    // File sharing faults while it takes B's transfer.
    let files = rig.recs.get(ModuleId::Files).clone();
    files.fault_for(Some(b.id()));
    assert_eq!(
        ask(b, &hub, StreamKind::TransferControl, b"m").await,
        Answer::Refused,
        "the faulting transfer gets no answer"
    );
    let local_files = rig
        .set
        .instance(ModuleId::Files, TransportKind::Local)
        .unwrap();
    until("file sharing on the local transport failed", || {
        matches!(local_files.health(), Health::Failed { .. }) && files.ended(&b.id()) == 1
    })
    .await;
    assert_eq!(local_files.faults(), 1);
    // Its sessions on the local transport ended (B's transfers), not C's on the internet.
    assert_eq!(files.ended(&b.id()), 1, "B's transfers were ended");
    assert_eq!(files.ended(&c.id()), 0, "C's transfers were left alone");
    // Taken off: while it is down even a good transfer from B is refused with "error"
    // (not lost in it).
    files.fault_for(None);
    assert_eq!(
        stopped_with(b, &hub, StreamKind::TransferControl, b"m").await,
        Some(u64::from(close_code::ERROR))
    );

    // The same module on the other transport keeps working.
    let internet_files = rig
        .set
        .instance(ModuleId::Files, TransportKind::Internet)
        .unwrap();
    assert!(internet_files.health().is_running());
    assert_eq!(
        ask(c, &hub, StreamKind::TransferControl, b"m").await,
        Answer::Ack,
        "file sharing over the internet still works"
    );

    // Every other module keeps working on the local transport, on the same link.
    the_rest_works(&rig, 0).await;
    assert_eq!(
        rig.hub
            .connection(&b.id())
            .expect("B still linked")
            .stable_id(),
        link_b,
        "the link to B was never dropped"
    );
    for r in rig.set.health() {
        if (r.module, r.transport) != (ModuleId::Files, TransportKind::Local) {
            assert_eq!(r.health, Health::Running, "{} on {}", r.module, r.transport);
            assert_eq!(r.faults, 0);
        }
    }

    // After its pause it starts again by itself.
    until("local file sharing runs again", || {
        local_files.health().is_running()
    })
    .await;
    assert_eq!(
        ask(b, &hub, StreamKind::TransferControl, b"m").await,
        Answer::Ack
    );
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_inside_an_instance_task_stays_there() {
    let rig = Rig::new(
        "fault-task",
        &[TransportKind::Local, TransportKind::Internet],
    )
    .await;
    slow_restarts(&rig);
    let (b, c, hub) = (&rig.others[0], &rig.others[1], rig.hub.id());
    let files = rig.recs.get(ModuleId::Files).clone();
    files.fault_for(Some(b.id()));
    // The drag is taken, then its serving task panics.
    assert_eq!(
        ask_input(b, &hub, &Open::DragList { drag: 1 }).await,
        Answer::Refused
    );
    let local_files = rig
        .set
        .instance(ModuleId::Files, TransportKind::Local)
        .unwrap();
    until("B's file-sharing sessions ended", || {
        local_files.session_faults() == 1 && files.ended(&b.id()) == 1
    })
    .await;
    // Only B's sessions ended: the instance never stopped.
    assert!(
        local_files.health().is_running(),
        "{:?}",
        local_files.health()
    );
    assert_eq!(local_files.faults(), 0);
    assert_eq!(files.ended(&c.id()), 0);
    files.fault_for(None);
    // B's next drag is taken at once (no pause), and C's as before.
    assert_eq!(
        ask_input(b, &hub, &Open::DragList { drag: 2 }).await,
        Answer::Ack
    );
    assert_eq!(
        ask_input(c, &hub, &Open::DragList { drag: 3 }).await,
        Answer::Ack,
        "drags over the internet still work"
    );
    the_rest_works(&rig, 0).await;
    for r in rig.set.health() {
        assert_eq!(r.health, Health::Running, "{} on {}", r.module, r.transport);
        assert_eq!(r.faults, 0);
    }
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_hearing_a_link_change_keeps_it_from_no_one_else() {
    let rig = Rig::new(
        "fault-change",
        &[TransportKind::Local, TransportKind::Internet],
    )
    .await;
    slow_restarts(&rig);
    let b = rig.others[0].id();
    let status = rig.hub.peer(&b).expect("B's status");
    let screen = rig.recs.get(ModuleId::Screen).clone();
    screen.fault_changes.store(true, Ordering::SeqCst);
    let before: Vec<(ModuleId, usize)> = ModuleId::ALL
        .iter()
        .map(|m| (*m, rig.recs.get(*m).changes(&b)))
        .collect();

    rig.set.on_peer(&status);

    let local_screen = rig
        .set
        .instance(ModuleId::Screen, TransportKind::Local)
        .unwrap();
    until("screen sharing on local failed", || {
        local_screen.health().is_failed()
    })
    .await;
    for (m, n) in before {
        if m != ModuleId::Screen {
            until(&format!("{m} still heard the change"), || {
                rig.recs.get(m).changes(&b) > n
            })
            .await;
        }
    }
    // Its sessions on the local transport (B's watches) ended; C's are untouched.
    until("B's watches were ended", || screen.ended(&b) == 1).await;
    assert_eq!(screen.ended(&rig.others[1].id()), 0);
    // Screen sharing over the internet is untouched, and gets C's changes.
    assert!(
        rig.set
            .instance(ModuleId::Screen, TransportKind::Internet)
            .unwrap()
            .health()
            .is_running()
    );
    screen.fault_changes.store(false, Ordering::SeqCst);
    until("local screen sharing runs again", || {
        local_screen.health().is_running()
    })
    .await;
    // On its restart it was given B's link as it is now.
    assert!(screen.changes(&b) >= 1);
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_internet_link_leaves_the_local_one_working() {
    let mut rig = Rig::new(
        "disconnect",
        &[TransportKind::Local, TransportKind::Internet],
    )
    .await;
    let c = rig.others.pop().expect("C");
    let cid = c.id();
    c.shutdown().await;
    until("the hub sees C go", || {
        rig.hub
            .peer(&cid)
            .is_some_and(|s| s.state != link_core::handshake::LinkState::Ready)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The internet instances heard it and keep running; nothing failed.
    for r in rig.set.health() {
        assert_eq!(r.health, Health::Running, "{} on {}", r.module, r.transport);
    }
    // The internet instances were told C went (it was last on the internet).
    assert!(rig.recs.get(ModuleId::Jobs).changes(&cid) >= 2);
    let hub = rig.hub.id();
    assert_eq!(
        ask(&rig.others[0], &hub, StreamKind::TransferControl, b"m").await,
        Answer::Ack,
        "file sharing on local still works"
    );
    the_rest_works(&rig, 0).await;
    rig.shutdown().await;
}
