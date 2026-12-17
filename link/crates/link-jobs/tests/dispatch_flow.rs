//! BUILD-PLAN M7, dispatch side, in-memory engines: offer → accept → inputs →
//! start → progress and heartbeat → result → ack, both ways at once; queueing,
//! "ask me", the 30 s rule, the 60 s reservation, the rate limit, credentials,
//! repeated messages, Premium lapse, low battery, and the declines of check 8.

mod dispatch_support;

use std::time::Duration;

use dispatch_support::*;
use link_jobs::engine::memory::End;
use link_jobs::engine::{AskPolicy, EventKind, SubmitError};
use link_jobs::state::JobRecord;
use link_proto::{
    DeclineReason, GpuBackend, GpuInfo, JobId, JobOffer, JobSize, JobState, Msg, Requirements, Side,
};

fn end_code(r: &JobRecord) -> String {
    r.end.as_ref().map(|e| e.code.clone()).unwrap_or_default()
}

/// M7 (PC, in-memory half of check 3): jobs both ways at once; each result comes
/// back checked and acknowledged, and the worker deletes its job folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_offer_accept_inputs_start_progress_result_ack_both_ways_at_once() {
    let rig = Rig::new("flow-both-", fast());
    rig.connect().await;
    let in_a = inputs(
        &rig,
        "in-a",
        &[("a.txt", 5_000), ("sub/b.bin", 300_000), ("c", 0)],
    );
    let in_b = inputs(&rig, "in-b", &[("x.dat", 123_456), ("y/z.txt", 77)]);
    let mut ea = rig.a.h().subscribe();
    let mut eb = rig.b.h().subscribe();
    let (ja, jb) = tokio::join!(
        rig.a.h().submit(request("test.hash", Some(&in_a), &[])),
        rig.b.h().submit(request("test.hash", Some(&in_b), &[]))
    );
    let (ja, jb) = (ja.unwrap(), jb.unwrap());
    let ra = wait_state(rig.a.h(), Side::Requester, ja, JobState::Done, 20).await;
    let rb = wait_state(rig.b.h(), Side::Requester, jb, JobState::Done, 20).await;
    // The right digest came back each way.
    let got_a = std::fs::read_to_string(ra.result_dir.unwrap().join("digest.txt")).unwrap();
    assert_eq!(got_a, digest_of(&in_a));
    let got_b = std::fs::read_to_string(rb.result_dir.unwrap().join("digest.txt")).unwrap();
    assert_eq!(got_b, digest_of(&in_b));
    // Both workers got the ack and deleted their job folders.
    let wb = wait_state(rig.b.h(), Side::Worker, ja, JobState::Done, 10).await;
    let wa = wait_state(rig.a.h(), Side::Worker, jb, JobState::Done, 10).await;
    assert!(wb.end.unwrap().message.contains("delivered to Desk"));
    assert!(wa.end.unwrap().message.contains("delivered to Omen"));
    wait_folder_gone(&mut eb, &rig.b.job_dir(Side::Worker, ja), 10).await;
    wait_folder_gone(&mut ea, &rig.a.job_dir(Side::Worker, jb), 10).await;
    // The inputs folders are the person's: untouched.
    assert!(in_a.join("sub/b.bin").exists());
    // Both lists of both computers.
    let la = rig.a.h().lists().await.unwrap();
    assert_eq!(la.sent.len(), 1);
    assert_eq!(la.running_for_others.len(), 1);
    // Every job message carried its job ID and a growing sequence number.
    let mut last: std::collections::HashMap<(End, JobId), u32> = Default::default();
    for (from, m) in rig.hub.sent() {
        let seq = match &m {
            Msg::JobOffer(o) => o.seq,
            Msg::JobStart(s) => s.seq,
            Msg::JobResult(r) => r.seq,
            Msg::JobAccept { seq, .. }
            | Msg::JobProgress { seq, .. }
            | Msg::JobHeartbeat { seq, .. }
            | Msg::ResultAck { seq, .. } => *seq,
            _ => continue,
        };
        let job = m.job().unwrap();
        let prev = last.insert((from, job), seq).unwrap_or(0);
        assert!(seq > prev, "{} seq {seq} after {prev}", m.name());
    }
}

/// SPEC 5.3: progress flows to the requester and a heartbeat goes every interval.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_and_a_heartbeat_every_interval_while_running() {
    let rig = Rig::new("flow-hb-", fast());
    rig.connect().await;
    let mut ea = rig.a.h().subscribe();
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 10), ("step_ms", 120)],
        ))
        .await
        .unwrap();
    wait_event(&mut ea, 10, |e| {
        e.job == Some(job)
            && matches!(e.kind, EventKind::Progress { permille, .. } if permille >= 500)
    })
    .await;
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
    let beats = rig
        .hub
        .sent()
        .iter()
        .filter(|(from, m)| {
            *from == End::B && matches!(m, Msg::JobHeartbeat { job: j, .. } if *j == job)
        })
        .count();
    // 1.2 s of running with a 200 ms heartbeat.
    assert!(beats >= 3, "only {beats} heartbeats");
}

/// SPEC 4.4 `JobQueued`: busy now, accepted in principle, with position and
/// estimate; starts when the first job ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_job_is_queued_with_position_then_runs() {
    let rig = Rig::new("flow-queue-", fast());
    rig.connect().await;
    let j1 = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 10), ("step_ms", 80)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, j1, JobState::Running, 10).await;
    let j2 = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 2), ("step_ms", 20)],
        ))
        .await
        .unwrap();
    let q = wait_state(rig.a.h(), Side::Requester, j2, JobState::Queued, 10).await;
    assert_eq!(q.queue_position, Some(1));
    assert!(q.queue_estimate_secs.is_some());
    assert!(q.status_line("Desk").contains("position 1"));
    wait_state(rig.a.h(), Side::Requester, j1, JobState::Done, 20).await;
    wait_state(rig.a.h(), Side::Requester, j2, JobState::Done, 20).await;
}

/// SPEC 4.1 "ask me before each job": yes runs, no declines `user_declined`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_me_yes_runs_and_no_declines() {
    let rig = Rig::new("flow-ask-", fast());
    rig.b
        .env
        .update(|s| s.settings.conditions.ask_each_job = true);
    rig.connect().await;
    let yes = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    wait_state(rig.a.h(), Side::Requester, yes, JobState::Done, 10).await;
    rig.b.env.update(|s| s.ask = AskPolicy::No);
    let no = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, no, JobState::Declined, 10).await;
    assert_eq!(end_code(&r), "user_declined");
    assert_eq!(
        r.end.unwrap().message,
        "The person at Omen said no to this job."
    );
}

/// SPEC 4.4: an offer with no reply within the timeout counts as declined
/// (`no_reply`); a late answer changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offer_unanswered_counts_as_no_reply() {
    let mut t = fast();
    t.offer_timeout = Duration::from_millis(500);
    let rig = Rig::with(
        "flow-noreply-",
        t,
        |_| {},
        |b| b.timings.ask_timeout = Duration::from_secs(2),
    );
    rig.b.env.update(|s| {
        s.settings.conditions.ask_each_job = true;
        s.ask = AskPolicy::Silent;
    });
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Declined, 5).await;
    assert_eq!(end_code(&r), "no_reply");
    assert_eq!(
        r.end.as_ref().unwrap().message,
        "Omen didn't answer in time."
    );
    // The worker gives up asking later and declines; the requester's list keeps
    // `no_reply`.
    let w = wait_state(rig.b.h(), Side::Worker, job, JobState::Declined, 6).await;
    assert_eq!(end_code(&w), "user_declined");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let r2 = record(rig.a.h(), Side::Requester, job).await.unwrap();
    assert_eq!(end_code(&r2), "no_reply");
}

/// SPEC 4.4: resources are reserved for a while after `JobAccept`; if no inputs
/// start in that time the worker releases them and says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reservation_lapses_when_no_inputs_arrive() {
    let rig = Rig::with(
        "flow-resv-",
        fast(),
        |_| {},
        |b| b.timings.reservation = Duration::from_millis(400),
    );
    rig.connect().await;
    let job = JobId([0x42; 16]);
    // An offer nobody follows up (A's engine doesn't know this job).
    rig.hub.inject(
        End::B,
        Msg::JobOffer(JobOffer {
            job,
            seq: 1,
            job_type: "test.hash".into(),
            title: "Orphan".into(),
            requirements: Requirements::default(),
            size: JobSize::default(),
            expected_secs: 5,
            deadline_unix: None,
            credentials: vec![],
            direct_only: false,
            params: vec![],
        }),
    );
    wait_state(rig.b.h(), Side::Worker, job, JobState::Accepted, 5).await;
    let r = wait_state(rig.b.h(), Side::Worker, job, JobState::Cancelled, 5).await;
    let end = r.end.unwrap();
    assert_eq!(end.code, "reservation_expired");
    assert_eq!(end.by, Some(Side::Worker));
    assert!(end.message.contains("didn't start sending in time"));
    let load = link_jobs::offers::lock(&rig.b.ledger).load(tokio::time::Instant::now());
    assert_eq!(load.reserved, 0, "the reservation was released");
}

/// BUILD-PLAN M7: offers are rate-limited per peer (excess declined `busy`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offers_are_rate_limited_per_peer() {
    let rig = Rig::with(
        "flow-rate-",
        fast(),
        |_| {},
        |b| {
            b.offer_burst = 2;
            b.offer_every = Duration::from_secs(60);
        },
    );
    rig.connect().await;
    let mut jobs = Vec::new();
    for _ in 0..3 {
        jobs.push(
            rig.a
                .h()
                .submit(request("test.hash", None, &[]))
                .await
                .unwrap(),
        );
    }
    let r = wait_state(rig.a.h(), Side::Requester, jobs[2], JobState::Declined, 10).await;
    assert_eq!(end_code(&r), "busy");
    assert!(r.end.unwrap().message.contains("too many jobs"));
    wait_state(rig.a.h(), Side::Requester, jobs[0], JobState::Done, 10).await;
}

/// SPEC 6.5 / BUILD-PLAN 3.2: a named credential the worker lacks declines
/// `credential_unavailable` with "Sign in to X on <name>."
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_credential_declines_with_a_sign_in_sentence() {
    let rig = Rig::new("flow-cred-", fast());
    rig.connect().await;
    let mut req = request("test.hash", None, &[]);
    req.credentials = vec!["Shared".into(), "OpenAI".into()];
    let job = rig.a.h().submit(req).await.unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Declined, 10).await;
    assert_eq!(end_code(&r), "credential_unavailable");
    assert_eq!(r.end.unwrap().message, "Sign in to OpenAI on Omen.");
    // The offer named the credentials only; no grant was ever sent.
    assert!(
        !rig.hub
            .sent()
            .iter()
            .any(|(_, m)| matches!(m, Msg::CredentialGrant { .. }))
    );
}

/// BUILD-PLAN 3.2: a `CredentialGrant` is refused (off in 1.0); the job carries on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credential_grant_is_refused_and_the_job_carries_on() {
    let rig = Rig::new("flow-grant-", fast());
    rig.connect().await;
    let mut eb = rig.b.h().subscribe();
    let mut ea = rig.a.h().subscribe();
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 10), ("step_ms", 60)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    rig.hub.inject(
        End::B,
        Msg::CredentialGrant {
            job,
            seq: 1_000,
            name: "OpenAI".into(),
            secret: b"sk-test-secret".to_vec(),
        },
    );
    let e = wait_event(&mut eb, 5, |e| {
        matches!(e.kind, EventKind::CredentialGrantRefused { .. })
    })
    .await;
    assert_eq!(
        e.kind,
        EventKind::CredentialGrantRefused {
            name: "OpenAI".into()
        }
    );
    wait_event(&mut ea, 5, |e| {
        matches!(&e.kind, EventKind::Log { lines } if lines.iter().any(|l| l.contains("refused the sign-in")))
    })
    .await;
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
}

/// M7 check 2 (engine half): repeated and out-of-order messages change nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check2_repeated_and_out_of_order_messages_change_nothing() {
    let rig = Rig::new("flow-dup-", fast());
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 20), ("step_ms", 40)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    // While running: an old progress figure and a repeated accept reach the
    // requester, a repeated start and an old cancel reach the worker.
    let sent = rig.hub.sent();
    let old_start = sent
        .iter()
        .find_map(|(f, m)| match m {
            Msg::JobStart(s) if *f == End::A => Some(s.clone()),
            _ => None,
        })
        .unwrap();
    rig.hub.inject(End::B, Msg::JobStart(old_start.clone()));
    rig.hub.inject(
        End::B,
        Msg::JobCancel {
            job,
            seq: 1,
            by: Side::Requester,
            reason: "old".into(),
        },
    );
    rig.hub.inject(
        End::A,
        Msg::JobAccept {
            job,
            seq: 1,
            reserved_secs: 60,
        },
    );
    rig.hub.inject(
        End::A,
        Msg::JobProgress {
            job,
            seq: 1,
            permille: 3,
            note: "stale".into(),
        },
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    let w = record(rig.b.h(), Side::Worker, job).await.unwrap();
    assert_eq!(w.state, JobState::Running, "an old cancel did nothing");
    assert_eq!(
        rig.b.exec.starts.lock().unwrap().len(),
        1,
        "a repeated start did nothing"
    );
    let r = record(rig.a.h(), Side::Requester, job).await.unwrap();
    assert_eq!(r.state, JobState::Running);
    assert_ne!(r.progress_note, "stale");
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
    wait_state(rig.b.h(), Side::Worker, job, JobState::Done, 10).await;
    // After the end: every message of the job again, in reverse order.
    let before = (
        rig.a.h().lists().await.unwrap(),
        rig.b.h().lists().await.unwrap(),
    );
    let mut again = rig.hub.sent();
    again.reverse();
    for (from, m) in again {
        if m.job() == Some(job) {
            rig.hub
                .inject(if from == End::A { End::B } else { End::A }, m);
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after = (
        rig.a.h().lists().await.unwrap(),
        rig.b.h().lists().await.unwrap(),
    );
    assert_eq!(before, after, "repeats changed a list");
    assert_eq!(rig.b.exec.starts.lock().unwrap().len(), 1);
}

/// M7 check 8: worker closed to jobs → `not_open`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check8_worker_closed_declines_not_open() {
    let rig = Rig::new("flow-closed-", fast());
    rig.b.env.update(|s| s.settings.open = false);
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Declined, 10).await;
    assert_eq!(end_code(&r), DeclineReason::NotOpen.code());
    assert_eq!(r.end.as_ref().unwrap().by, Some(Side::Worker));
    assert_eq!(r.end.unwrap().message, "Omen is not taking jobs right now.");
    // A closed computer can still send jobs (SPEC 4.1).
    let back = rig
        .b
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Requester, back, JobState::Done, 10).await;
}

/// M7 check 8: Premium stub forced off → `not_entitled` (worker side), and the
/// requester refuses to send without its own Premium.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check8_premium_forced_off_declines_not_entitled() {
    let rig = Rig::new("flow-premium-", fast());
    rig.b.env.update(|s| s.premium.own = false);
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Declined, 10).await;
    assert_eq!(end_code(&r), DeclineReason::NotEntitled.code());
    rig.a.env.update(|s| s.premium.own = false);
    assert_eq!(
        rig.a.h().submit(request("test.hash", None, &[])).await,
        Err(SubmitError::NotEntitled)
    );
}

/// M7 check 8: versions differ → `version_mismatch` (the worker hears another
/// version), and a requester that hears another version doesn't send.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check8_version_differs_declines_version_mismatch() {
    let rig = Rig::new("flow-version-", fast());
    rig.connect_hearing(VERSION, "0.1.9").await;
    let job = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Declined, 10).await;
    assert_eq!(end_code(&r), DeclineReason::VersionMismatch.code());
    assert_eq!(
        rig.b.h().submit(request("test.hash", None, &[])).await,
        Err(SubmitError::VersionMismatch("Desk".into()))
    );
}

/// M7 check 7 (dispatch half): an unknown job type is declined
/// `missing_capability` by the worker, and the requester's filter doesn't offer
/// it in the first place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_job_type_declines_missing_capability() {
    let rig = Rig::new("flow-unknown-", fast());
    rig.connect().await;
    assert!(matches!(
        rig.a.h().submit(request("no.such.type", None, &[])).await,
        Err(SubmitError::CantRun(_))
    ));
    let job = JobId([0x77; 16]);
    rig.hub.inject(
        End::B,
        Msg::JobOffer(JobOffer {
            job,
            seq: 1,
            job_type: "no.such.type".into(),
            title: "?".into(),
            requirements: Requirements::default(),
            size: JobSize::default(),
            expected_secs: 1,
            deadline_unix: None,
            credentials: vec![],
            direct_only: false,
            params: vec![],
        }),
    );
    let r = wait_state(rig.b.h(), Side::Worker, job, JobState::Declined, 5).await;
    assert_eq!(end_code(&r), DeclineReason::MissingCapability.code());
}

/// SPEC 4.4 / M7 check 11 (PC half): a CUDA job is never offered to a Mac.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cuda_job_is_never_offered_to_a_mac() {
    let rig = Rig::new("flow-cuda-", fast());
    rig.b.env.update(|s| {
        s.caps = caps("macos");
        s.caps.gpus = vec![GpuInfo {
            name: "Apple M3 GPU".into(),
            vram_bytes: 16 << 30,
            backend: GpuBackend::Metal,
            driver: "macOS 14".into(),
        }];
    });
    rig.connect().await;
    let mut req = request("test.hash", None, &[]);
    req.requirements.gpu_backend = Some(GpuBackend::Cuda);
    let r = rig.a.h().submit(req).await;
    assert!(
        matches!(r, Err(SubmitError::CantRun(ref m)) if m.contains("CUDA")),
        "{r:?}"
    );
    assert!(
        !rig.hub
            .sent()
            .iter()
            .any(|(_, m)| matches!(m, Msg::JobOffer(_)))
    );
    let mut metal = request("test.hash", None, &[]);
    metal.requirements.gpu_backend = Some(GpuBackend::Metal);
    let job = rig.a.h().submit(metal).await.unwrap();
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 10).await;
}

/// SPEC 2.7: on a Premium lapse the running job finishes; the queued one is
/// cancelled `not_entitled` on both lists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn premium_lapse_finishes_the_running_job_and_cancels_the_queued_one() {
    let rig = Rig::new("flow-lapse-", fast());
    rig.connect().await;
    let mut ea = rig.a.h().subscribe();
    let running = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 15), ("step_ms", 80)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, running, JobState::Running, 10).await;
    let queued = rig
        .a
        .h()
        .submit(request("test.hash", None, &[]))
        .await
        .unwrap();
    wait_state(rig.a.h(), Side::Requester, queued, JobState::Queued, 10).await;
    for p in [&rig.a, &rig.b] {
        p.env.update(|s| {
            s.premium.own = false;
            s.premium.peer = false;
        });
    }
    let e = wait_event(&mut ea, 5, |e| {
        matches!(e.kind, EventKind::PremiumEnded { .. })
    })
    .await;
    assert_eq!(
        e.kind,
        EventKind::PremiumEnded {
            message: "Evani Premium has ended. The running job will finish. New jobs need Premium."
                .into()
        }
    );
    let rq = wait_state(rig.a.h(), Side::Requester, queued, JobState::Cancelled, 5).await;
    let wq = wait_state(rig.b.h(), Side::Worker, queued, JobState::Cancelled, 5).await;
    assert_eq!(end_code(&rq), "not_entitled");
    assert_eq!(end_code(&wq), "not_entitled");
    wait_state(rig.a.h(), Side::Requester, running, JobState::Done, 20).await;
}

/// SPEC 8 "Worker's battery runs low": the job pauses and the requester sees it;
/// on mains power it resumes and finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_battery_pauses_the_job_and_mains_resumes_it() {
    let rig = Rig::new("flow-battery-", fast());
    rig.b
        .env
        .update(|s| s.settings.conditions.mains_only = false);
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 10), ("step_ms", 80)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    rig.b.env.update(|s| {
        s.system.power = link_proto::PowerSource::Battery;
        s.system.battery_permille = Some(100);
    });
    let w = wait_state(rig.b.h(), Side::Worker, job, JobState::Paused, 5).await;
    assert_eq!(w.pause, Some(link_jobs::state::PauseCause::LowBattery));
    assert_eq!(w.status_line("Omen"), "Paused: Omen is on low battery.");
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Paused, 5).await;
    assert_eq!(r.pause, Some(link_jobs::state::PauseCause::PeerPaused));
    let at_pause = w.progress_permille;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let still = record(rig.b.h(), Side::Worker, job).await.unwrap();
    assert!(
        still.progress_permille <= at_pause + 100,
        "the job really paused"
    );
    rig.b
        .env
        .update(|s| s.system.power = link_proto::PowerSource::Mains);
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
}
