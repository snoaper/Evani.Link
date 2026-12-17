//! What the job engines read about this computer (`link_jobs::engine::Environment`,
//! BUILD-PLAN M7): Premium, the open-to-jobs settings (M3), the system state (power,
//! idle time, hours), the capability report and the live resource report.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::EndpointId;
use link_core::{
    handshake::{Entitlement, LinkState},
    node::Node,
};
use link_jobs::{
    conditions::{OpenSettings, OsProbe, SystemProbe, SystemState},
    engine::{AskFuture, Environment, Premium},
    jobtype::Registry,
    reports::{CapabilityInputs, LiveFacts, ResourceSampler, capability_report},
};
use link_proto::{CapabilityReport, JobOffer, PowerSource, ResourceReport};

use crate::Agent;

/// How often the background sampler reads the system state and the free
/// resources (the engine asks about once a second).
const SAMPLE_EVERY: Duration = Duration::from_millis(900);
/// A sample slower than this is logged (it points at a busy disk, driver or PC).
const SLOW_SAMPLE: Duration = Duration::from_secs(2);

/// Facts shared by every peer's engine.
///
/// The system state and the resource report are read on a background thread
/// ([`SharedEnv::start_sampler`]) and only copied here. The engines and the local
/// API ask for them on the async runtime, and a reading can block for seconds on a
/// busy PC (disk free space, the graphics driver): done inline, it stalled every
/// runtime thread at once, so keep-alives stopped and the other computer dropped
/// the link while this one was only busy.
pub struct SharedEnv {
    pub agent: Agent,
    pub ent: Arc<dyn Entitlement>,
    pub paused: Arc<AtomicBool>,
    probe: OsProbe,
    jobs_dir: PathBuf,
    sys: Mutex<Option<SystemState>>,
    caps: RwLock<CapabilityReport>,
    /// Built on the sampler's thread (listing the disks and starting NVML is slow).
    sampler: Mutex<Option<ResourceSampler>>,
    res: Mutex<Option<ResourceReport>>,
}

impl SharedEnv {
    pub fn new(
        agent: Agent,
        ent: Arc<dyn Entitlement>,
        paused: Arc<AtomicBool>,
        jobs_dir: PathBuf,
    ) -> Self {
        SharedEnv {
            agent,
            ent,
            paused,
            probe: OsProbe::new(),
            jobs_dir,
            sys: Mutex::new(None),
            caps: RwLock::new(CapabilityReport::default()),
            sampler: Mutex::new(None),
            res: Mutex::new(None),
        }
    }

    /// Keeps the system state and the resource report fresh on a thread of its
    /// own, until this `SharedEnv` is dropped. Call once. The first reading starts
    /// at once; the agent does not wait for it (on a very busy PC one reading took
    /// a minute, and the agent's start waited with it).
    pub fn start_sampler(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("evani-sampler".into())
            .spawn(move || {
                loop {
                    let Some(env) = weak.upgrade() else { return };
                    env.sample_now();
                    drop(env);
                    std::thread::sleep(SAMPLE_EVERY);
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("The resource sampler can't start ({e}); readings are taken inline.");
        }
    }

    /// Reads the system state and the free resources now (blocking).
    pub fn sample_now(&self) {
        let started = Instant::now();
        let sys = self.probe.probe();
        *self.sys.lock().unwrap_or_else(|p| p.into_inner()) = Some(sys.clone());
        let r = self.sample_resources(&sys);
        *self.res.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
        let took = started.elapsed();
        if took > SLOW_SAMPLE {
            tracing::info!(
                "Reading this computer's free resources took {:.1} s (a busy PC).",
                took.as_secs_f32()
            );
        }
    }

    fn sample_resources(&self, sys: &SystemState) -> ResourceReport {
        let live = LiveFacts {
            power: sys.power,
            battery_permille: sys.battery_permille,
            thermal: sys.thermal,
            jobs_running: 0,
            jobs_queued: 0,
            open: self.open_settings().open,
        };
        let disk_cap = self.agent.settings().conditions.max_disk_bytes;
        let mut g = self.sampler.lock().unwrap_or_else(|p| p.into_inner());
        let sampler = g.get_or_insert_with(|| ResourceSampler::new(&self.jobs_dir, disk_cap));
        sampler.set_disk_cap(disk_cap);
        sampler.sample(&live, 0)
    }

    /// Builds the capability report (slow: NVML, system facts). Call off the
    /// async runtime, at start and when the tools or settings change.
    pub fn refresh_capabilities(&self, registry: &Registry, jobs_dir: PathBuf) {
        registry.refresh_tools();
        let inputs = CapabilityInputs {
            job_types: registry.ids().into_iter().map(str::to_string).collect(),
            tools: registry.tool_report(),
            disk_for_jobs_bytes: self.agent.settings().conditions.max_disk_bytes,
            jobs_dir,
        };
        let power = self.system().power;
        let report = capability_report(&inputs, power);
        *self.caps.write().unwrap_or_else(|p| p.into_inner()) = report;
    }

    pub fn capabilities(&self) -> CapabilityReport {
        self.caps.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The latest system state (power, battery). Read inline only before the
    /// sampler's first reading.
    pub fn system(&self) -> SystemState {
        if let Some(s) = self.sys.lock().unwrap_or_else(|p| p.into_inner()).clone() {
            return s;
        }
        let s = self.probe.probe();
        *self.sys.lock().unwrap_or_else(|p| p.into_inner()) = Some(s.clone());
        s
    }

    /// The open-to-jobs settings as they apply right now: the saved switch and
    /// conditions, closed while paused from the tray, and closed when this agent
    /// may not run jobs at all (started as administrator, BUILD-PLAN M3 check 6).
    pub fn open_settings(&self) -> OpenSettings {
        let s = self.agent.settings();
        OpenSettings {
            open: s.open_to_jobs
                && !self.paused.load(Ordering::SeqCst)
                && self.agent.jobs_allowed().is_ok(),
            conditions: s.conditions,
            ..OpenSettings::default()
        }
    }

    /// The latest resource report. "Open" is read now (a setting, not a sample);
    /// the rest is the sampler's newest reading.
    pub fn resources(&self) -> ResourceReport {
        let cached = self.res.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut r = match cached {
            Some(r) => r,
            None => {
                let r = self.sample_resources(&self.system());
                *self.res.lock().unwrap_or_else(|p| p.into_inner()) = Some(r.clone());
                r
            }
        };
        r.open = self.open_settings().open;
        r
    }

    /// Whether this computer runs on mains power right now (keep-awake rule).
    pub fn on_mains(&self) -> bool {
        self.system().power == PowerSource::Mains
    }
}

/// One peer's view: Premium depends on the other computer's claim.
pub struct PeerEnv {
    pub shared: Arc<SharedEnv>,
    pub node: Node,
    pub peer: EndpointId,
}

impl Environment for PeerEnv {
    fn premium(&self) -> Premium {
        Premium {
            own: self.shared.ent.own_premium_ok(),
            peer: self
                .node
                .peer(&self.peer)
                .is_some_and(|s| s.state != LinkState::PremiumNeeded),
        }
    }

    fn open_settings(&self) -> OpenSettings {
        self.shared.open_settings()
    }

    fn system_state(&self) -> SystemState {
        self.shared.system()
    }

    fn capabilities(&self) -> CapabilityReport {
        self.shared.capabilities()
    }

    fn resources(&self) -> ResourceReport {
        self.shared.resources()
    }

    fn holds_credential(&self, _name: &str) -> bool {
        // Credential grants are off in 1.0 (BUILD-PLAN 3.2): nothing is held.
        false
    }

    fn ask_user(&self, _from: &str, _offer: &JobOffer) -> AskFuture {
        // "Ask me before each job" needs the answer card of the window (M10); until
        // a person answers, the engine's timeout declines the job.
        Box::pin(async { None })
    }
}
