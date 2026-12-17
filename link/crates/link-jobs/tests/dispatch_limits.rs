//! The run time and result size a job is sent with: what the requester may ask,
//! what the job type's own default gives, and the ceiling the worker keeps
//! whatever is asked (the "API jobs time out after 300 s" fix).

mod dispatch_support;

use std::time::Duration;

use dispatch_support::*;
use link_jobs::engine::{ExecLimits, JobRequest, MAX_JOB_SECS, resolve_time_limit};
use link_proto::{JobId, JobState, Side};

const SLEEP: [(&str, i64); 2] = [("steps", 2), ("step_ms", 10)];

fn asked(job_type: &str, time_limit_secs: u64, expected_secs: u64) -> JobRequest {
    let mut r = request(job_type, None, &SLEEP);
    r.time_limit_secs = time_limit_secs;
    r.expected_secs = expected_secs;
    r
}

/// Sends `req`, waits for it to finish and returns the limits the worker ran it
/// under.
async fn limits_of(rig: &Rig, req: JobRequest) -> ExecLimits {
    let job = rig.a.h().submit(req).await.unwrap();
    wait_state(rig.a.h(), Side::Requester, job, JobState::Done, 20).await;
    ran_with(rig, job)
}

fn ran_with(rig: &Rig, job: JobId) -> ExecLimits {
    rig.b
        .exec
        .limits
        .lock()
        .unwrap()
        .iter()
        .find(|(j, _)| *j == job)
        .map(|(_, l)| *l)
        .expect("the worker started the job")
}

#[test]
fn the_time_limit_rules() {
    let hour = Some(Duration::from_secs(3600));
    let blender = Some(Duration::from_secs(12 * 3600));
    // Asked for: used as is.
    assert_eq!(resolve_time_limit(1800, 0, blender), 1800);
    assert_eq!(resolve_time_limit(1800, 60, blender), 1800);
    // Not asked, with an estimate: three times it plus five minutes.
    assert_eq!(resolve_time_limit(0, 600, blender), 2100);
    // Not asked, no estimate (the API's old default of 300 s is gone): the type's
    // own default, else one hour.
    assert_eq!(resolve_time_limit(0, 0, blender), 12 * 3600);
    assert_eq!(resolve_time_limit(0, 0, hour), 3600);
    assert_eq!(resolve_time_limit(0, 0, None), 3600);
    // The ceiling holds against anything: a request, an estimate, a type default,
    // an overflow.
    assert_eq!(resolve_time_limit(u64::MAX, 0, None), MAX_JOB_SECS);
    assert_eq!(resolve_time_limit(0, u64::MAX, None), MAX_JOB_SECS);
    assert_eq!(
        resolve_time_limit(0, 0, Some(Duration::from_secs(30 * 86_400))),
        MAX_JOB_SECS
    );
    assert_eq!(MAX_JOB_SECS, 86_400);
    // A zero default can't make an instant timeout.
    assert_eq!(resolve_time_limit(0, 0, Some(Duration::ZERO)), 1);
}

/// The bug: a job sent with no limit used to get 300 s, so a render over five
/// minutes failed `timeout`. Now it gets its type's default (here 2 hours for
/// `test.sleep`; blender.render 12 hours) and, for a type with none, one hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_with_no_limit_gets_its_types_default_not_300_seconds() {
    let rig = Rig::new("limits-default-", fast());
    rig.connect().await;
    let sleep = limits_of(&rig, asked("test.sleep", 0, 0)).await;
    assert_eq!(sleep.time_limit, Duration::from_secs(2 * 3600));
    let hash = limits_of(&rig, asked("test.hash", 0, 0)).await;
    assert_eq!(hash.time_limit, Duration::from_secs(3600));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_requester_can_set_the_time_limit_or_give_an_estimate() {
    let rig = Rig::new("limits-asked-", fast());
    rig.connect().await;
    // A long render: 6 hours, longer than any default of a test type.
    let long = limits_of(&rig, asked("test.sleep", 6 * 3600, 0)).await;
    assert_eq!(long.time_limit, Duration::from_secs(6 * 3600));
    // A short one stays short.
    let short = limits_of(&rig, asked("test.sleep", 90, 0)).await;
    assert_eq!(short.time_limit, Duration::from_secs(90));
    // An estimate only: three times it plus five minutes, as before.
    let est = limits_of(&rig, asked("test.sleep", 0, 600)).await;
    assert_eq!(est.time_limit, Duration::from_secs(2100));
}

/// A remote computer can't ask for more than the worker's ceiling, nor get it
/// through a type default above the ceiling.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_keeps_its_ceiling_whatever_is_asked() {
    let rig = Rig::new("limits-ceiling-", fast());
    rig.connect().await;
    let week = limits_of(&rig, asked("test.sleep", 7 * 86_400, 0)).await;
    assert_eq!(week.time_limit, Duration::from_secs(MAX_JOB_SECS));
    let silly = limits_of(&rig, asked("test.sleep", u64::MAX, 0)).await;
    assert_eq!(silly.time_limit, Duration::from_secs(MAX_JOB_SECS));
    // `test.oneshot` has a 48 hour default of its own: held to the ceiling too.
    let oneshot = limits_of(&rig, asked("test.oneshot", 0, 0)).await;
    assert_eq!(oneshot.time_limit, Duration::from_secs(MAX_JOB_SECS));
}

/// A job asked to run longer than the 300 s it used to get is not stopped at
/// 300 s by the worker's own clock either (the heartbeat tick enforces the limit
/// a second time): its record shows the limit it was given and it finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_clock_uses_the_same_limit() {
    let mut t = fast();
    t.time_limit_grace = Duration::ZERO;
    let rig = Rig::new("limits-clock-", t);
    rig.connect().await;
    // 1.2 s of work under an hour-long default: nowhere near a timeout; and a
    // 1 s explicit limit still stops, so the clock is live.
    let ok = limits_of(&rig, {
        let mut r = request("test.hash", None, &[]);
        r.expected_secs = 0;
        r
    })
    .await;
    assert_eq!(ok.time_limit, Duration::from_secs(3600));
    let mut over = request("test.sleep", None, &[("steps", 40), ("step_ms", 100)]);
    over.time_limit_secs = 1;
    over.expected_secs = 0;
    let job = rig.a.h().submit(over).await.unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Failed, 15).await;
    assert_eq!(r.end.unwrap().code, "timeout");
}

/// The expected result size reaches the worker as disk room for the job: more
/// than the default (inputs + 256 MiB + 5 %).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_expected_result_size_reaches_the_worker_as_room_for_the_job() {
    let rig = Rig::new("limits-result-", fast());
    rig.connect().await;
    let plain = limits_of(&rig, asked("test.sleep", 0, 0)).await;
    let mut big = asked("test.sleep", 0, 0);
    big.expected_result_bytes = 3 << 30;
    let with = limits_of(&rig, big).await;
    assert!(
        with.disk_bytes >= plain.disk_bytes + (3 << 30),
        "{} vs {}",
        with.disk_bytes,
        plain.disk_bytes
    );
}

/// The owner's disk setting stays the ceiling for the result size: a result
/// bigger than what the owner allows is declined before anything is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_bigger_than_the_owners_disk_setting_is_declined() {
    let rig = Rig::new("limits-disk-", fast());
    rig.b
        .env
        .update(|s| s.settings.conditions.max_disk_bytes = Some(2 << 30));
    rig.connect().await;
    let mut big = asked("test.sleep", 0, 0);
    big.expected_result_bytes = 50 << 30;
    let job = rig.a.h().submit(big).await.unwrap();
    let r = wait_state(rig.a.h(), Side::Requester, job, JobState::Declined, 10).await;
    assert_eq!(r.end.unwrap().code, "insufficient_resources");
}
