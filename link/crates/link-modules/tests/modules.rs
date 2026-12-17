//! Every module on both transports, over real links on 127.0.0.1 (in-memory keys).
//!
//! For each module, with the other computer first on the local transport and then on
//! the internet transport:
//!
//! - what the module owns (its streams, its input openings, its connections, its
//!   messages) reaches its backend through the module and is answered;
//! - switching the module off on the *other* transport changes nothing;
//! - switching it off on *this* transport refuses it, and switching it back on brings
//!   it back.

mod support;

use std::{future::Future, pin::Pin, time::Duration};

use iroh::EndpointId;
use link_input::proto::{ClipNote, Open};
use link_modules::{ModuleId, TransportKind};
use link_proto::StreamKind;
use support::*;

type Probe = for<'a> fn(&'a Rig) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

fn peer(rig: &Rig) -> EndpointId {
    rig.others[0].id()
}

fn hub(rig: &Rig) -> EndpointId {
    rig.hub.id()
}

/// Runs `probe` for module `m` on both transports, with the on/off cross-checks.
async fn on_both_transports(name: &str, m: ModuleId, probe: Probe) {
    let rig = Rig::new(name, &[TransportKind::Local]).await;
    for t in TransportKind::ALL {
        rig.place(0, t);
        assert!(probe(&rig).await, "{m} answers on {t}");
        assert!(
            rig.set.instance(m, t).unwrap().health().is_running(),
            "{m} on {t} runs"
        );

        rig.set.set_enabled(m, t.other(), false);
        assert!(
            probe(&rig).await,
            "{m} on {t} still answers with {m} off on {}",
            t.other()
        );
        rig.set.set_enabled(m, t.other(), true);

        rig.set.set_enabled(m, t, false);
        assert!(!probe(&rig).await, "{m} off on {t} is refused there");
        rig.set.set_enabled(m, t, true);
        assert!(probe(&rig).await, "{m} back on on {t} answers again");
    }
    // Every link change reached the module (link up at least).
    let rec = rig.recs.get(m).clone();
    assert!(
        rec.peer_changes
            .lock()
            .unwrap()
            .get(&peer(&rig))
            .copied()
            .unwrap_or(0)
            >= 1,
        "{m} heard the link come up"
    );
    assert!(!*rec.closed.lock().unwrap());
    rig.shutdown().await;
    assert!(*rec.closed.lock().unwrap(), "{m} was disposed at the end");
}

/// Waits a moment for `rec` to count one more `what` from `peer`.
async fn counted(rig: &Rig, m: ModuleId, what: &str, before: usize) -> bool {
    let rec = rig.recs.get(m);
    let p = peer(rig);
    let end = std::time::Instant::now() + Duration::from_millis(1500);
    while std::time::Instant::now() < end {
        if rec.count(what, &p) > before {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_module_on_both_transports() {
    on_both_transports("input", ModuleId::Input, |rig| {
        Box::pin(async move {
            // Control, arrangement and view capabilities are the input module's.
            ask_input(&rig.others[0], &hub(rig), &Open::ViewCaps).await == Answer::Ack
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clipboard_module_on_both_transports() {
    on_both_transports("clipboard", ModuleId::Clipboard, |rig| {
        Box::pin(async move {
            let note = Open::Note(ClipNote {
                clock: 1,
                copying: false,
            });
            ask_input(&rig.others[0], &hub(rig), &note).await == Answer::Ack
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_module_on_both_transports() {
    on_both_transports("files", ModuleId::Files, |rig| {
        Box::pin(async move {
            let from = &rig.others[0];
            let control =
                ask(from, &hub(rig), StreamKind::TransferControl, b"manifest").await == Answer::Ack;
            let drag = ask_input(from, &hub(rig), &Open::DragList { drag: 7 }).await == Answer::Ack;
            let before = rig
                .recs
                .get(ModuleId::Files)
                .count("transfer_chunks", &peer(rig));
            push_uni(from, &hub(rig), StreamKind::TransferChunks).await;
            let chunks = counted(rig, ModuleId::Files, "transfer_chunks", before).await;
            assert_eq!(control, drag, "transfers and drags go together");
            assert_eq!(control, chunks, "control and chunks go together");
            control
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_module_on_both_transports() {
    on_both_transports("screen", ModuleId::Screen, |rig| {
        Box::pin(async move {
            let from = &rig.others[0];
            let stream = ask(from, &hub(rig), StreamKind::Screen, b"probe").await == Answer::Ack;
            let before = rig
                .recs
                .get(ModuleId::Screen)
                .count("screen_conn", &peer(rig));
            let conn = from
                .dial_screen(&hub(rig))
                .await
                .expect("a screen connection");
            let got = counted(rig, ModuleId::Screen, "screen_conn", before).await;
            if !got {
                // Refused: closed with the error code by the module set.
                let closed = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
                assert!(closed.is_ok(), "a refused screen connection is closed");
            }
            assert_eq!(stream, got, "the screen stream and connection go together");
            stream
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn camera_mic_module_on_both_transports() {
    on_both_transports("camera-mic", ModuleId::CameraMic, |rig| {
        Box::pin(async move {
            let from = &rig.others[0];
            let cam = ask(from, &hub(rig), StreamKind::Camera, b"probe").await == Answer::Ack;
            let mic = ask(from, &hub(rig), StreamKind::Audio, b"probe").await == Answer::Ack;
            let rec = rig.recs.get(ModuleId::CameraMic);
            let (bc, bm) = (
                rec.count("camera_conn", &peer(rig)),
                rec.count("mic_conn", &peer(rig)),
            );
            let _c = from
                .dial_camera(&hub(rig))
                .await
                .expect("a camera connection");
            let _m = from
                .dial_audio(&hub(rig))
                .await
                .expect("a microphone connection");
            let cam_conn = counted(rig, ModuleId::CameraMic, "camera_conn", bc).await;
            let mic_conn = counted(rig, ModuleId::CameraMic, "mic_conn", bm).await;
            assert!(
                cam == mic && mic == cam_conn && cam_conn == mic_conn,
                "camera and microphone go together"
            );
            cam
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_module_on_both_transports() {
    on_both_transports("jobs", ModuleId::Jobs, |rig| {
        Box::pin(async move {
            let before = rig
                .recs
                .get(ModuleId::Jobs)
                .count("job_message", &peer(rig));
            rig.others[0]
                .send(&hub(rig), job_report())
                .await
                .expect("the report is sent");
            counted(rig, ModuleId::Jobs, "job_message", before).await
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_sync_module_on_both_transports() {
    on_both_transports("project-sync", ModuleId::ProjectSync, |rig| {
        Box::pin(async move {
            ask(&rig.others[0], &hub(rig), StreamKind::App, b"hello").await == Answer::Ack
        })
    })
    .await;
}

/// The transports themselves: health, who is on which, and the shared interface's
/// open and send, which refuse a computer that isn't on that transport.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_transports_follow_where_each_link_runs() {
    let rig = Rig::new(
        "transports",
        &[TransportKind::Local, TransportKind::Internet],
    )
    .await;
    let (b, c) = (rig.others[0].id(), rig.others[1].id());
    let local = rig.set.transport(TransportKind::Local);
    let internet = rig.set.transport(TransportKind::Internet);
    assert_eq!(local.peers(), vec![b]);
    // C's link runs on the internet transport's path; while "Same network only" is on
    // that transport is off and lists no one.
    assert_eq!(rig.set.links().peers_on(TransportKind::Internet), vec![c]);
    assert!(internet.peers().is_empty());
    assert!(local.carries(&b) && !local.carries(&c));
    // "Same network only" (the node's default) switches the internet transport off.
    assert_eq!(
        internet.state(),
        link_modules::TransportState::Off,
        "Same network only: the internet transport is off"
    );
    assert!(!internet.carries(&c));
    assert!(local.state().is_up());

    // The interface opens streams and sends messages on its own transport only.
    let (mut send, recv) = local
        .open(&b, StreamKind::App)
        .await
        .expect("open on local");
    send.write_all(b"x").await.unwrap();
    drop((send, recv));
    assert!(
        local.open(&c, StreamKind::App).await.is_err(),
        "c isn't on local"
    );
    assert!(local.send(&b, job_report()).await.is_ok());
    assert!(
        internet.send(&c, job_report()).await.is_err(),
        "internet is off"
    );
    assert!(local.connect(&b, link_proto::SCREEN_ALPN).await.is_ok());
    assert!(local.connect(&c, link_proto::SCREEN_ALPN).await.is_err());

    // Over the internet chosen: the internet transport is up and carries c.
    rig.hub
        .set_link_scope(link_core::scope::LinkScope::Internet);
    assert!(internet.state().is_up());
    assert_eq!(internet.peers(), vec![c]);
    assert!(internet.carries(&c));
    assert!(internet.send(&c, job_report()).await.is_ok());
    rig.shutdown().await;
}
