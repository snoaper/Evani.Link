//! BUILD-PLAN M7 acceptance 6 [PC]: the sandbox. Test-only job types (cargo
//! feature `test-job-types`) misbehave on purpose:
//! - one that writes outside its folder is denied;
//! - one that exceeds its memory limit is stopped with `insufficient_resources`;
//! - one that overruns its time is stopped with `timeout`;
//! - a job whose child starts a grandchild leaves no process alive after cancel,
//!   checked by process ID.
//!
//! Also: disk use over the limit, a stalled job, and paused time not counting.
//!
//! Run: `cargo test -p link-jobs --features test-job-types --test exec_sandbox`

mod exec_util;

use std::time::{Duration, Instant};

use exec_util::*;
use link_jobs::runner::{RunEvent, RunOutcome, process_alive};
#[cfg(feature = "test-job-types")]
use link_proto::FailReason;

#[cfg(feature = "test-job-types")]
fn failure(o: &RunOutcome) -> (&FailReason, &str, Option<i32>) {
    match o {
        RunOutcome::Failed(f) => (&f.reason, f.message.as_str(), f.exit_code),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_denies_writing_outside_the_job_folder() {
    use link_jobs::types::testonly::WRITE_FILE_ID;
    let t = tmp("sandbox-write-");
    let r = runner(&t.path().join("jobs"));
    let outside = t.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let target = outside.join("escape.txt");

    // Outside the job folder: denied, and nothing was written.
    let job = job_id();
    let j = r
        .start(&start(
            job,
            WRITE_FILE_ID,
            vec![text("path", &target.to_string_lossy())],
        ))
        .unwrap();
    let (o, _) = finish(j, Duration::from_secs(30)).await;
    let (reason, _, code) = failure(&o);
    assert_eq!(*reason, FailReason::ToolError);
    assert_eq!(
        code,
        Some(3),
        "the job host reports exit 3 for 'permission denied': {o:?}"
    );
    assert!(!target.exists(), "the job wrote outside its folder");

    // Into its own inputs: also denied (inputs are read-only for the job).
    let job = job_id();
    let into_inputs = r.folder(job).inputs().join("changed.txt");
    let j = r
        .start(&start(
            job,
            WRITE_FILE_ID,
            vec![text("path", &into_inputs.to_string_lossy())],
        ))
        .unwrap();
    let (o, _) = finish(j, Duration::from_secs(30)).await;
    assert_eq!(failure(&o).2, Some(3), "{o:?}");
    assert!(!into_inputs.exists());

    // Control: inside its working folder the same job may write.
    let job = job_id();
    let inside = r.folder(job).work().join("inside.txt");
    let j = r
        .start(&start(
            job,
            WRITE_FILE_ID,
            vec![text("path", &inside.to_string_lossy())],
        ))
        .unwrap();
    let (o, _) = finish(j, Duration::from_secs(30)).await;
    assert!(matches!(o, RunOutcome::Succeeded(_)), "{o:?}");
    assert!(inside.exists());
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_stops_a_job_over_its_memory_limit_with_insufficient_resources() {
    use link_jobs::types::testonly::MEMORY_HOG_ID;
    let t = tmp("sandbox-memory-");
    let r = runner(&t.path().join("jobs"));
    let mut s = start(job_id(), MEMORY_HOG_ID, vec![int("mb", 2048)]);
    s.memory_limit_bytes = 64 << 20;
    let t0 = Instant::now();
    let (o, _) = finish(r.start(&s).unwrap(), Duration::from_secs(60)).await;
    let (reason, message, _) = failure(&o);
    assert_eq!(*reason, FailReason::InsufficientResources, "{o:?}");
    assert!(
        message.contains("memory") && message.contains("64 MB"),
        "{message}"
    );
    println!("memory hog stopped after {:?}: {message}", t0.elapsed());
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_stops_a_job_over_its_time_limit_with_timeout() {
    use link_jobs::types::testonly::OVERRUN_ID;
    let t = tmp("sandbox-time-");
    let r = runner(&t.path().join("jobs"));
    let mut s = start(job_id(), OVERRUN_ID, vec![]);
    s.time_limit_secs = 2;
    // The runner's clock starts after the program does, so the job can never be
    // stopped less than 2 s after this point; on a busy computer the stop may be
    // reported a little later.
    let t0 = Instant::now();
    let (o, _) = finish(r.start(&s).unwrap(), Duration::from_secs(30)).await;
    let took = t0.elapsed();
    let (reason, message, _) = failure(&o);
    assert_eq!(*reason, FailReason::Timeout, "{o:?}");
    assert!(message.contains("2 seconds"), "{message}");
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(30),
        "{took:?}"
    );
    println!("overrun stopped after {took:?}: {message}");
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn cancel_leaves_no_process_of_a_job_tree_alive() {
    use link_jobs::types::testonly::GRANDCHILD_ID;
    let t = tmp("sandbox-tree-");
    let r = runner(&t.path().join("jobs"));
    let job = job_id();
    let folder = r.folder(job);
    let mut j = r
        .start(&start(job, GRANDCHILD_ID, vec![int("secs", 120)]))
        .unwrap();
    let control = j.control();

    // Wait until the job reports its child and grandchild.
    let mut pids = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while pids.len() < 3 {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, j.next_event()).await {
            Ok(Some(RunEvent::ChildProcess { pid, role })) => pids.push((pid, role)),
            Ok(Some(RunEvent::Finished(o))) => panic!("ended early: {o:?}"),
            Ok(Some(_)) => {}
            _ => panic!("the tree did not start: {pids:?}"),
        }
    }
    let roles: Vec<&str> = pids.iter().map(|(_, r)| r.as_str()).collect();
    assert_eq!(roles, vec!["root", "child", "grandchild"]);
    for (pid, role) in &pids {
        assert!(
            process_alive(*pid),
            "{role} {pid} should be running before cancel"
        );
    }
    // The runner sees the same tree itself.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = control.process_ids();
    for (pid, role) in &pids {
        assert!(
            seen.contains(pid),
            "the runner does not track {role} {pid}: {seen:?}"
        );
    }

    assert!(control.cancel());
    let (o, _) = finish(j, Duration::from_secs(30)).await;
    match o {
        RunOutcome::Cancelled { folder_removed, .. } => assert!(folder_removed),
        other => panic!("expected Cancelled, got {other:?}"),
    }
    for (pid, role) in &pids {
        assert!(
            !process_alive(*pid),
            "{role} {pid} is still alive after cancel"
        );
    }
    assert!(!folder.root().exists(), "the job folder was not deleted");
    println!("cancelled tree {pids:?}: no process alive, folder deleted");
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn disk_use_over_the_limit_is_stopped_with_insufficient_resources() {
    use link_jobs::types::testonly::FILL_DISK_ID;
    let t = tmp("sandbox-disk-");
    let r = runner(&t.path().join("jobs"));
    let mut s = start(job_id(), FILL_DISK_ID, vec![int("mb", 64)]);
    s.disk_limit_bytes = 8 << 20;
    let (o, _) = finish(r.start(&s).unwrap(), Duration::from_secs(60)).await;
    let (reason, message, _) = failure(&o);
    assert_eq!(*reason, FailReason::InsufficientResources, "{o:?}");
    assert_eq!(
        message,
        "This job needed more working space than it was given (about 8 MB) and was stopped. \
         The setting “Disk space for jobs” is not the cause."
    );
}

/// When the owner's "Disk space for jobs, at most" setting set the limit, the stop
/// says so (and only then).
#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn disk_stop_names_the_setting_when_the_setting_set_the_limit() {
    use link_jobs::runner::{RunLimits, RunRequest};
    use link_jobs::types::testonly::FILL_DISK_ID;
    let t = tmp("sandbox-disk-setting-");
    let r = runner(&t.path().join("jobs"));
    let job = job_id();
    let (o, _) = finish(
        r.run(RunRequest {
            job,
            job_type: FILL_DISK_ID.into(),
            params: vec![int("mb", 64)],
            folder: r.folder(job),
            limits: RunLimits {
                time: Duration::from_secs(60),
                disk_bytes: 8 << 20,
                disk_from_setting: true,
                ..Default::default()
            },
        })
        .unwrap(),
        Duration::from_secs(60),
    )
    .await;
    let (reason, message, _) = failure(&o);
    assert_eq!(*reason, FailReason::InsufficientResources, "{o:?}");
    assert_eq!(
        message,
        "This computer's setting “Disk space for jobs, at most” (8 MB) is too small for this \
         job, so it was stopped. Raise the setting to run it here."
    );
}

/// The owner's 4 GB speed test failed 1 s after it started: the limit was exactly
/// the input size, so the job's first result byte went over. A folder job whose
/// inputs fill the old limit exactly, plus its manifest and result, now finishes.
#[tokio::test(flavor = "multi_thread")]
async fn inputs_exactly_at_the_old_limit_plus_a_result_finish() {
    use link_jobs::offers::{DISK_HEADROOM, job_disk_bytes};
    use link_proto::{JobSize, Requirements};
    let t = tmp("sandbox-disk-exact-");
    let r = runner(&t.path().join("jobs"));
    let job = job_id();
    let folder = r.prepare(job).unwrap();
    let input_bytes: u64 = 4 << 20;
    std::fs::write(
        folder.inputs().join("a.bin"),
        vec![1u8; (input_bytes / 2) as usize],
    )
    .unwrap();
    std::fs::write(
        folder.inputs().join("b.bin"),
        vec![2u8; (input_bytes / 2) as usize],
    )
    .unwrap();
    let size = JobSize {
        input_bytes,
        ..Default::default()
    };
    let limit = job_disk_bytes(&size, &Requirements::default());
    assert!(limit >= input_bytes + DISK_HEADROOM, "{limit}");
    let mut s = start(job, "selftest.hash", vec![]);
    s.disk_limit_bytes = limit;
    let (o, events) = finish(r.start(&s).unwrap(), Duration::from_secs(60)).await;
    match o {
        RunOutcome::Succeeded(out) => {
            assert!(out.summary.starts_with("Hashed 2 files"), "{}", out.summary)
        }
        other => panic!("{other:?} {:?}", logs(&events)),
    }
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_stops_printing_is_ended_as_stalled() {
    use link_jobs::types::testonly::STALL_ID;
    let t = tmp("sandbox-stall-");
    let r = runner(&t.path().join("jobs"));
    let (o, _) = finish(
        r.start(&start(job_id(), STALL_ID, vec![])).unwrap(),
        Duration::from_secs(30),
    )
    .await;
    let (reason, message, _) = failure(&o);
    assert_eq!(*reason, FailReason::Timeout);
    assert_eq!(message, "The job stopped making progress and was ended.");
}

/// SPEC 8.1 / BUILD-PLAN M7: paused time does not count against the time limit.
#[tokio::test(flavor = "multi_thread")]
async fn paused_time_does_not_count_against_the_time_limit() {
    let t = tmp("sandbox-pause-");
    let r = runner(&t.path().join("jobs"));
    // A long job with a 6-second limit, paused for 7 seconds: it must not time out
    // while paused, and must time out only after 6 seconds of actual running.
    let mut s = start(job_id(), "selftest.sleep", vec![int("secs", 3600)]);
    s.time_limit_secs = 6;
    let t0 = Instant::now();
    let mut j = r.start(&s).unwrap();
    let control = j.control();
    // First progress line: the job runs.
    loop {
        match tokio::time::timeout(Duration::from_secs(20), j.next_event()).await {
            Ok(Some(RunEvent::Progress { .. })) => break,
            Ok(Some(RunEvent::Finished(o))) => panic!("ended early: {o:?}"),
            Ok(Some(_)) => {}
            _ => panic!("no progress"),
        }
    }
    assert!(control.pause());
    // Wait until the supervisor has frozen the job, then note the run time.
    loop {
        match tokio::time::timeout(Duration::from_secs(20), j.next_event()).await {
            Ok(Some(RunEvent::Paused)) => break,
            Ok(Some(RunEvent::Finished(o))) => panic!("ended before the pause: {o:?}"),
            Ok(Some(_)) => {}
            _ => panic!("the job did not pause"),
        }
    }
    assert!(control.is_paused());
    let before = control.active_time();
    assert!(
        before < Duration::from_secs(6),
        "ran {before:?} before the pause"
    );
    tokio::time::sleep(Duration::from_secs(7)).await;
    let during = control.active_time().saturating_sub(before);
    assert!(
        during < Duration::from_millis(500),
        "paused time counted: {during:?}"
    );
    assert!(
        !control.is_finished(),
        "the job timed out while it was paused"
    );
    assert!(control.resume());
    let (o, events) = finish(j, Duration::from_secs(30)).await;
    let wall = t0.elapsed();
    assert!(events.contains(&RunEvent::Resumed));
    match o {
        RunOutcome::Failed(f) if f.reason == link_proto::FailReason::Timeout => {
            assert!(
                wall > Duration::from_secs(13),
                "wall {wall:?}: the 7 s pause must come on top of the 6 s limit"
            );
            println!(
                "paused job: limit 6 s, paused 7 s, counted while paused {during:?}, timed out after {wall:?} of wall time"
            );
        }
        other => panic!("expected a timeout after the pause, got {other:?}"),
    }
}

/// Cancel while paused still ends the job and deletes the folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_job_can_be_cancelled() {
    let t = tmp("sandbox-pause-cancel-");
    let r = runner(&t.path().join("jobs"));
    let job = job_id();
    let j = r
        .start(&start(job, "selftest.sleep", vec![int("secs", 60)]))
        .unwrap();
    let c = j.control();
    let pid = c.root_pid();
    assert!(c.pause());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(c.cancel());
    let (o, _) = finish(j, Duration::from_secs(30)).await;
    assert!(
        matches!(
            o,
            RunOutcome::Cancelled {
                folder_removed: true,
                ..
            }
        ),
        "{o:?}"
    );
    assert!(!process_alive(pid));
    assert!(!r.folder(job).root().exists());
}
