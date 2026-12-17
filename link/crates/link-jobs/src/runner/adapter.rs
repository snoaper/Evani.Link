//! The runner as the dispatch side's [`Executor`] (`crate::engine`, BUILD-PLAN M7).
//!
//! [`RunnerExecutor`] checks offers against the job-type [`Registry`](crate::jobtype::Registry),
//! starts jobs with [`Runner::run`] in the folders the engine chose, forwards progress,
//! log lines and the outcome as [`ExecEvent`]s, and passes the engine's cancel,
//! pause and resume on. When the engine drops its command channel the job is
//! cancelled, so no job outlives its engine.

use std::sync::Arc;

use link_proto::JobOffer;
use tokio::sync::mpsc;

use crate::engine::{ExecCommand, ExecEvent, ExecOutcome, ExecSpec, Executor};

use super::{JobFolder, RunEvent, RunLimits, RunOutcome, RunRequest, Runner, RunningJob};

/// Events buffered between the runner and the engine.
const EVENT_BUFFER: usize = 256;

/// The runner behind the engine's [`Executor`] interface.
#[derive(Debug, Clone)]
pub struct RunnerExecutor {
    runner: Arc<Runner>,
}

impl RunnerExecutor {
    pub fn new(runner: Arc<Runner>) -> Self {
        Self { runner }
    }

    pub fn runner(&self) -> &Arc<Runner> {
        &self.runner
    }
}

/// The runner's outcome in the engine's words.
pub fn exec_outcome(o: RunOutcome) -> ExecOutcome {
    match o {
        RunOutcome::Succeeded(out) => ExecOutcome::Succeeded {
            exit_code: Some(out.exit_code),
            summary: out.summary,
        },
        RunOutcome::Failed(f) => ExecOutcome::Failed {
            reason: f.reason,
            message: f.message,
            last_log: f.last_log,
        },
        RunOutcome::Cancelled { .. } => ExecOutcome::Cancelled,
    }
}

impl Executor for RunnerExecutor {
    fn check(&self, offer: &JobOffer) -> Result<(), String> {
        self.runner
            .registry()
            .check_offer(&offer.job_type, &offer.params)
            .map(|_| ())
            .map_err(|r| r.message)
    }

    /// No built-in type checkpoints yet, so a job whose process died is marked
    /// failed rather than run twice (SPEC 8 "App or daemon crash, restart").
    fn resumable(&self, _job_type: &str) -> bool {
        false
    }

    fn default_time_limit(&self, job_type: &str) -> Option<std::time::Duration> {
        self.runner
            .registry()
            .get(job_type)
            .map(|t| t.default_limits().time)
    }

    fn start(
        &self,
        spec: ExecSpec,
    ) -> impl std::future::Future<Output = Result<mpsc::Receiver<ExecEvent>, String>> + Send {
        let runner = self.runner.clone();
        async move {
            let ExecSpec {
                job,
                job_type,
                params,
                inputs,
                work,
                result,
                limits,
                resume: _,
                commands,
            } = spec;
            let req = RunRequest {
                job,
                job_type,
                params,
                folder: JobFolder::with_paths(inputs, work, result),
                limits: RunLimits {
                    time: limits.time_limit,
                    memory_bytes: limits.memory_bytes,
                    disk_bytes: limits.disk_bytes,
                    disk_from_setting: limits.disk_from_setting,
                    vram_bytes: limits.vram_bytes,
                    cpu_percent: limits.cpu_percent,
                },
            };
            // Starting may look for a tool and start processes: keep it off the
            // async threads.
            let running = tokio::task::spawn_blocking(move || runner.run(req))
                .await
                .map_err(|_| "The job runner stopped unexpectedly.".to_string())?
                .map_err(|e| e.to_string())?;
            let (tx, rx) = mpsc::channel(EVENT_BUFFER);
            tokio::spawn(forward(running, commands, tx));
            Ok(rx)
        }
    }
}

async fn forward(
    mut running: RunningJob,
    mut commands: mpsc::UnboundedReceiver<ExecCommand>,
    tx: mpsc::Sender<ExecEvent>,
) {
    let control = running.control();
    let mut engine_gone = false;
    loop {
        tokio::select! {
            ev = running.next_event() => {
                let Some(ev) = ev else {
                    let _ = tx.send(ExecEvent::Finished(exec_outcome(super::lost_runner()))).await;
                    return;
                };
                let out = match ev {
                    RunEvent::Progress { permille, note } => Some(ExecEvent::Progress { permille, note }),
                    RunEvent::Log(lines) => Some(ExecEvent::Log(lines)),
                    RunEvent::Finished(o) => {
                        let _ = tx.send(ExecEvent::Finished(exec_outcome(o))).await;
                        return;
                    }
                    RunEvent::Started { .. }
                    | RunEvent::ChildProcess { .. }
                    | RunEvent::Paused
                    | RunEvent::Resumed => None,
                };
                if let Some(e) = out
                    && tx.send(e).await.is_err()
                    && !engine_gone
                {
                    // Nobody listens any more: stop the job.
                    engine_gone = true;
                    control.cancel();
                }
            }
            cmd = commands.recv(), if !engine_gone => {
                match cmd {
                    Some(ExecCommand::Cancel) => { control.cancel(); }
                    Some(ExecCommand::Pause) => { control.pause(); }
                    Some(ExecCommand::Resume) => { control.resume(); }
                    None => {
                        engine_gone = true;
                        control.cancel();
                    }
                }
            }
        }
    }
}
