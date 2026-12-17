//! BUILD-PLAN M7 check 5 (in-memory engines) and the sleep rules of SPEC 8.1:
//! kill and restart with journal replay (resume or failed as the job type
//! defines), requester away at finish (result held, collected after reconnect),
//! retention (result deleted and the deletion logged), sleeping peers, and run
//! time that doesn't count waiting.

mod dispatch_support;

use std::time::Duration;

use dispatch_support::*;
use link_jobs::engine::memory::End;
use link_jobs::engine::{DownCause, EventKind};
use link_jobs::state::PauseCause;
use link_proto::{JobState, PowerSource, Side};

/// M7 check 5: kill the worker's engine mid-run and restart it: the journals are
/// compared and a resumable job carries on from its checkpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check5_worker_killed_mid_run_resumes_a_resumable_job() {
    let mut rig = Rig::new("recover-resume-", fast());
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 20), ("step_ms", 50)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.kill(End::B);
    rig.hub.down(DownCause::Offline, DownCause::Offline);
    let p = wait_state(rig.a.h(), Side::Requester, job, JobState::Paused, 5).await;
    assert_eq!(p.pause, Some(PauseCause::Link));
    assert_eq!(p.status_line("Desk"), "Reconnecting to Omen…");
    rig.restart(End::B);
    rig.connect().await;
    let done = wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
    assert!(
        done.result_dir.unwrap().join("resumed.txt").exists(),
        "the job ran again from its checkpoint"
    );
    let starts = rig.b.exec.starts.lock().unwrap().clone();
    let mine: Vec<bool> = starts.iter().filter(|s| s.0 == job).map(|s| s.2).collect();
    assert_eq!(mine, vec![false, true], "started once, then resumed once");
    wait_state(rig.b.h(), Side::Worker, job, JobState::Done, 10).await;
}

/// M7 check 5: a job type that can't carry on is marked failed after the
/// restart, and the requester is told why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check5_worker_killed_mid_run_marks_a_one_shot_job_failed() {
    let mut rig = Rig::new("recover-oneshot-", fast());
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.oneshot",
            None,
            &[("steps", 40), ("step_ms", 50)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    rig.kill(End::B);
    rig.hub.down(DownCause::Offline, DownCause::Offline);
    rig.restart(End::B);
    let mut eb = rig.b.h().subscribe();
    let w = wait_state(rig.b.h(), Side::Worker, job, JobState::Failed, 5).await;
    assert_eq!(w.end.as_ref().unwrap().code, "lost");
    wait_folder_gone(&mut eb, &rig.b.job_dir(Side::Worker, job), 10).await;
    rig.connect().await;
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Failed, 10).await;
    let end = r.end.unwrap();
    assert_eq!(end.code, "lost");
    assert_eq!(
        end.message,
        "The job stopped when Evani.Link restarted on Omen, and this kind of job can't carry on from where it was."
    );
    assert_eq!(
        rig.b.exec.starts.lock().unwrap().len(),
        1,
        "not started again"
    );
}

/// M7 check 5 and SPEC 8.1: the requester is away (asleep) when the job finishes:
/// the job keeps running, its result is held and collected after reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check5_requester_away_at_finish_result_held_then_collected() {
    let rig = Rig::new("recover-held-", fast());
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 8), ("step_ms", 50)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    let mut eb = rig.b.h().subscribe();
    // B hears that A went to sleep.
    rig.hub.down(DownCause::Offline, DownCause::Asleep);
    let e = wait_event(&mut eb, 10, |e| {
        e.job == Some(job) && e.kind == EventKind::ResultHeld
    })
    .await;
    assert_eq!(e.role, Some(Side::Worker));
    let held = record(rig.b.h(), Side::Worker, job).await.unwrap();
    assert_eq!(held.state, JobState::Paused);
    assert_eq!(held.paused_from, Some(JobState::Returning));
    assert_eq!(held.pause, Some(PauseCause::PeerAsleep));
    rig.connect().await;
    let done = wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 10).await;
    assert!(done.result_dir.unwrap().join("out.bin").exists());
    wait_state(rig.b.h(), Side::Worker, job, JobState::Done, 10).await;
    wait_folder_gone(&mut eb, &rig.b.job_dir(Side::Worker, job), 10).await;
}

/// The result's transfer breaks while both ends still count the link as up (the
/// connection under it was replaced, as when the requester came back and both
/// sides dialled at once): no link down or up comes to carry it on, yet the
/// worker sends the result again by itself and the requester collects it. Before
/// the fix both sides paused at "returning" and waited for a reconnect that never
/// came.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_transfer_broken_on_a_live_link_is_sent_again() {
    let rig = Rig::new("recover-rebreak-", fast());
    rig.hub.set_chunk_delay(Duration::from_millis(100));
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 2), ("step_ms", 20), ("result_kb", 1024)],
        ))
        .await
        .unwrap();
    wait_state(rig.a.h(), Side::Requester, job, JobState::Returning, 20).await;
    // Both ends are moving the result (16 chunks, at least 1.6 s).
    let started = tokio::time::Instant::now();
    while rig.hub.transfers_in_flight() < 2 {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the result transfer never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    rig.hub.set_chunk_delay(Duration::ZERO);
    rig.hub.interrupt_transfers();
    let done = wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 30).await;
    assert!(done.result_dir.unwrap().join("out.bin").exists());
    wait_state(rig.b.h(), Side::Worker, job, JobState::Done, 30).await;
    let results = rig
        .hub
        .sent()
        .iter()
        .filter(|(end, m)| {
            *end == End::B && matches!(m, link_proto::Msg::JobResult(r) if r.job == job)
        })
        .count();
    assert_eq!(
        results, 2,
        "the worker sent the result again after the break"
    );
}

/// M7 check 5: retention set to 5 s: the uncollected result is deleted and the
/// deletion is logged in the journal; the requester learns it after reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_check5_uncollected_result_removed_after_retention_and_logged() {
    let rig = Rig::with(
        "recover-retention-",
        fast(),
        |_| {},
        |b| b.timings.retention = Duration::from_secs(5),
    );
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 4), ("step_ms", 50)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    let mut eb = rig.b.h().subscribe();
    rig.hub.down(DownCause::Offline, DownCause::Offline);
    wait_event(&mut eb, 10, |e| {
        e.job == Some(job) && e.kind == EventKind::ResultHeld
    })
    .await;
    let t0 = std::time::Instant::now();
    let e = wait_event(&mut eb, 10, |e| {
        e.job == Some(job) && matches!(e.kind, EventKind::ResultExpired { .. })
    })
    .await;
    let waited = t0.elapsed();
    assert!(
        waited >= Duration::from_millis(4500),
        "kept for the retention period ({waited:?})"
    );
    let expected = "A result for Desk was removed after 5 seconds because it was never collected.";
    assert_eq!(
        e.kind,
        EventKind::ResultExpired {
            message: expected.into()
        }
    );
    wait_folder_gone(&mut eb, &rig.b.job_dir(Side::Worker, job), 10).await;
    let w = record(rig.b.h(), Side::Worker, job).await.unwrap();
    assert_eq!(w.state, JobState::Failed);
    // The deletion is written in the job's journal.
    let journal = std::fs::read_dir(rig.b.journal_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().contains(&job.hex()))
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .unwrap();
    assert!(journal.contains(expected), "journal note: {journal}");
    // After reconnect the requester learns what happened.
    rig.connect().await;
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Failed, 10).await;
    assert_eq!(r.end.unwrap().message, expected);
}

/// SPEC 5.7: the requester's engine is killed mid-run and restarted; its journal
/// brings the job back and the result is collected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requester_killed_mid_run_collects_the_result_after_restart() {
    let mut rig = Rig::new("recover-requester-", fast());
    rig.connect().await;
    let input = inputs(&rig, "in", &[("f.bin", 100_000)]);
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            Some(&input),
            &[("steps", 8), ("step_ms", 50)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    let mut eb = rig.b.h().subscribe();
    rig.kill(End::A);
    rig.hub.down(DownCause::Offline, DownCause::Offline);
    wait_event(&mut eb, 10, |e| {
        e.job == Some(job) && e.kind == EventKind::ResultHeld
    })
    .await;
    rig.restart(End::A);
    let back = record(rig.a.h(), Side::Requester, job).await.unwrap();
    assert_eq!(back.state, JobState::Paused, "replayed from the journal");
    assert_eq!(back.pause, Some(PauseCause::Restart));
    rig.connect().await;
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 10).await;
    wait_state(rig.b.h(), Side::Worker, job, JobState::Done, 10).await;
}

/// SPEC 8.1: a sleeping worker shows as asleep on the requester, not failed, and
/// the job continues when it wakes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sleeping_worker_shows_asleep_and_the_job_continues_on_wake() {
    let rig = Rig::new("recover-asleep-", fast());
    rig.connect().await;
    let job = rig
        .a
        .h()
        .submit(request(
            "test.sleep",
            None,
            &[("steps", 15), ("step_ms", 50)],
        ))
        .await
        .unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    rig.hub.down(DownCause::Asleep, DownCause::Offline);
    let p = wait_state(rig.a.h(), Side::Requester, job, JobState::Paused, 5).await;
    assert_eq!(p.pause, Some(PauseCause::PeerAsleep));
    assert_eq!(
        p.status_line("Desk"),
        "Omen is asleep. The job will continue when it wakes."
    );
    rig.connect().await;
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
}

/// SPEC 8.1 "does not count the wait against the job's time limit": a job
/// paused for longer than its limit still finishes; one that really runs over
/// it is stopped with `timeout`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paused_time_does_not_count_against_the_time_limit() {
    let mut t = fast();
    t.time_limit_grace = Duration::ZERO;
    let rig = Rig::new("recover-limit-", t);
    rig.b
        .env
        .update(|s| s.settings.conditions.mains_only = false);
    rig.connect().await;
    // 1.5 s of work, a 3 s limit, and a 3.5 s pause in the middle.
    let mut req = request("test.sleep", None, &[("steps", 15), ("step_ms", 100)]);
    req.time_limit_secs = 3;
    let job = rig.a.h().submit(req).await.unwrap();
    wait_state(rig.b.h(), Side::Worker, job, JobState::Running, 10).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.b.env.update(|s| {
        s.system.power = PowerSource::Battery;
        s.system.battery_permille = Some(50);
    });
    wait_state(rig.b.h(), Side::Worker, job, JobState::Paused, 5).await;
    tokio::time::sleep(Duration::from_millis(3500)).await;
    rig.b.env.update(|s| s.system.power = PowerSource::Mains);
    let done = wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
    let w = wait_state(rig.b.h(), Side::Worker, job, JobState::Done, 10).await;
    assert!(
        w.active_ms < 3000,
        "run time {} ms excludes the pause",
        w.active_ms
    );
    let _ = done;

    // Control: really running over the limit is stopped.
    let mut req = request("test.sleep", None, &[("steps", 40), ("step_ms", 100)]);
    req.time_limit_secs = 1;
    let over = rig.a.h().submit(req).await.unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, over, JobState::Failed, 10).await;
    let end = r.end.unwrap();
    assert_eq!(end.code, "timeout");
    assert_eq!(
        end.message,
        "The job ran longer than its time limit of 1 second and was stopped."
    );
}
