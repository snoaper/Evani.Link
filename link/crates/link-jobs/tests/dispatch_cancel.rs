//! BUILD-PLAN M7 check 4 (in-memory engines): cancel from the requester and,
//! separately, from the worker during sending, running and returning. Both job
//! folders are gone and both lists say who cancelled (SPEC 5.5).

mod dispatch_support;

use std::time::Duration;

use dispatch_support::*;
use link_proto::{JobId, JobState, Side};

#[derive(Clone, Copy, Debug)]
enum Phase {
    Sending,
    Running,
    Returning,
}

async fn cancel_case(phase: Phase, by: Side) {
    let rig = Rig::new(&format!("cancel-{phase:?}-{by:?}-").to_lowercase(), fast());
    rig.connect().await;
    // Inputs of 2 MB and a result of 2 MB; transfers slowed while the phase under
    // test is a transfer, so the job can be caught in it.
    let input = inputs(&rig, "in", &[("big.bin", 2 << 20)]);
    let slow = Duration::from_millis(40);
    if matches!(phase, Phase::Sending) {
        rig.hub.set_chunk_delay(slow);
    }
    let (steps, step_ms) = match phase {
        Phase::Running => (100, 40),
        Phase::Returning => (10, 60),
        Phase::Sending => (2, 20),
    };
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            Some(&input),
            &[("steps", steps), ("step_ms", step_ms), ("result_kb", 2048)],
        ))
        .await
        .unwrap();
    let state = match phase {
        Phase::Sending => JobState::Sending,
        Phase::Running => JobState::Running,
        Phase::Returning => {
            // Slow the result down once the inputs are in.
            wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
            rig.hub.set_chunk_delay(slow);
            JobState::Returning
        }
    };
    wait_state(rig.a.h(), Side::Requester, job, state, 10).await;
    wait_state(rig.b.h(), Side::Worker, job, state, 10).await;

    let req_dir = rig.a.job_dir(Side::Requester, job);
    let work_dir = rig.b.job_dir(Side::Worker, job);
    let mut ea = rig.a.h().subscribe();
    let mut eb = rig.b.h().subscribe();
    let (who, name) = match by {
        Side::Requester => (rig.a.h(), A_NAME),
        Side::Worker => (rig.b.h(), B_NAME),
    };
    let role = by;
    who.cancel(role, job, "no longer needed").await.unwrap();

    let ra = wait_state(rig.a.h(), Side::Requester, job, JobState::Cancelled, 10).await;
    let rb = wait_state(rig.b.h(), Side::Worker, job, JobState::Cancelled, 10).await;
    let expected = format!("Cancelled on {name}: no longer needed.");
    for r in [&ra, &rb] {
        let end = r.end.clone().unwrap();
        assert_eq!(end.by, Some(by), "{phase:?}: who cancelled");
        assert_eq!(end.message, expected, "{phase:?}: why");
        assert_eq!(r.status_line("x"), expected);
    }
    wait_folder_gone(&mut ea, &req_dir, 15).await;
    wait_folder_gone(&mut eb, &work_dir, 15).await;
    assert!(!req_dir.exists(), "{phase:?}: requester's job folder");
    assert!(!work_dir.exists(), "{phase:?}: worker's job folder");
    // The person's input folder is never touched.
    assert!(input.join("big.bin").exists());
    // Nothing is left held on the worker.
    let load = link_jobs::offers::lock(&rig.b.ledger).load(tokio::time::Instant::now());
    assert_eq!((load.running, load.reserved), (0, 0));
    let _: JobId = job;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check4_requester_cancels_while_sending() {
    cancel_case(Phase::Sending, Side::Requester).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check4_worker_cancels_while_sending() {
    cancel_case(Phase::Sending, Side::Worker).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check4_requester_cancels_while_running() {
    cancel_case(Phase::Running, Side::Requester).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check4_worker_cancels_while_running() {
    cancel_case(Phase::Running, Side::Worker).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check4_requester_cancels_while_returning() {
    cancel_case(Phase::Returning, Side::Requester).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check4_worker_cancels_while_returning() {
    cancel_case(Phase::Returning, Side::Worker).await;
}
