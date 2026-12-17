//! Shared helpers of the execution-side tests (`exec_*.rs`). Test files live under
//! `.evani/tmp/link-jobs/` in the repository and are deleted afterwards.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use link_jobs::jobtype::{Registry, ToolLocations};
use link_jobs::runner::{RunEvent, RunOutcome, Runner, RunnerConfig, RunningJob};
use link_proto::{JobId, JobStart, Param, ParamValue};

/// The job host this test build made.
pub fn jobhost() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_evani-link-jobhost"))
}

pub fn tmp(prefix: &str) -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
    std::fs::create_dir_all(&base).expect("make the test folder");
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base)
        .expect("make a temporary folder")
}

pub fn registry() -> Arc<Registry> {
    Arc::new(Registry::builtin(ToolLocations {
        jobhost: Some(jobhost()),
        blender: None,
    }))
}

pub fn runner(root: &Path) -> Runner {
    let mut cfg = RunnerConfig::new(root);
    cfg.tick = Duration::from_millis(50);
    cfg.measure_every = Duration::from_millis(250);
    Runner::new(registry(), cfg)
}

/// A job ID unique to this test run.
pub fn job_id() -> JobId {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("random bytes");
    JobId(b)
}

pub fn start(job: JobId, job_type: &str, params: Vec<Param>) -> JobStart {
    JobStart {
        job,
        seq: 1,
        job_type: job_type.into(),
        params,
        inputs: None,
        time_limit_secs: 60,
        memory_limit_bytes: 256 << 20,
        disk_limit_bytes: 256 << 20,
        vram_limit_bytes: 0,
    }
}

pub fn text(name: &str, v: &str) -> Param {
    Param {
        name: name.into(),
        value: ParamValue::Text(v.into()),
    }
}

pub fn int(name: &str, v: i64) -> Param {
    Param {
        name: name.into(),
        value: ParamValue::Int(v),
    }
}

pub fn input(name: &str, v: &str) -> Param {
    Param {
        name: name.into(),
        value: ParamValue::InputPath(v.into()),
    }
}

/// Read events until the job ends (or `limit` passes); return the outcome and
/// every event before it.
pub async fn finish(mut job: RunningJob, limit: Duration) -> (RunOutcome, Vec<RunEvent>) {
    let deadline = Instant::now() + limit;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, job.next_event()).await {
            Ok(Some(RunEvent::Finished(o))) => return (o, seen),
            Ok(Some(ev)) => seen.push(ev),
            Ok(None) => panic!("the runner stopped without a Finished event"),
            Err(_) => {
                job.control().cancel();
                panic!("the job did not finish within {limit:?}; events: {seen:?}");
            }
        }
    }
}

pub fn logs(events: &[RunEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Log(l) => Some(l.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}
