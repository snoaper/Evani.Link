//! The worker's checks on an offer, in the order of SPEC 4.4, and the requester's
//! filter that keeps a job away from a computer that can't run it (BUILD-PLAN M7
//! "Offer, accept, decline", acceptance check 1).
//!
//! The order (SPEC 4.4 "On receiving an offer the worker checks, in order"):
//!
//! 1. versions match → `version_mismatch`
//! 2. both Premium claims are valid → `not_entitled`
//! 3. it is open → `not_open`
//! 4. its conditions hold → `on_battery` (mains only, or paused on low battery),
//!    `policy` (hours, idle minutes, paused for heat or a full-screen app)
//!    - 4b. the offer says "direct only" and the link is relayed →
//!      `relay_not_allowed` (the spec's list does not place this check; it is put
//!      here, after the computer's own state and before the job's needs; noted in
//!      `link/docs/milestones/M7.md`)
//! 5. the requirements fit what is free now → `missing_capability` (unknown job
//!    type, bad parameters, other system or processor, no such GPU back-end, a tool
//!    not installed, more than the computer has in total), `busy` (too many offers
//!    from this computer in a short time, or all job slots and the queue are full),
//!    `insufficient_resources` (more than the person's share or than is free now),
//!    or *queue* (fits once this computer's own running jobs finish)
//! 6. there is disk for inputs and results → `insufficient_resources`
//! 7. the named credentials are available → `credential_unavailable`, "Sign in to
//!    X on <name>." (credential grants are off in 1.0, BUILD-PLAN 3.2)
//! 8. the person's "ask me" answer → `user_declined`
//!
//! `no_reply` is never produced here: the requester counts it after 30 s
//! ([`crate::offers::OfferClock`]).

use link_proto::{
    CapabilityReport, DeclineReason, GpuBackend, JobOffer, OpenConditions, ParamValue, Requirements,
};

use crate::conditions::{ConditionMiss, Gate, SelfPause, share_limits};
use crate::state::human_secs;

/// What is free on this computer right now (from the live report).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FreeNow {
    pub ram_free_bytes: u64,
    /// Free video memory of the GPU jobs use. `None` if unknown.
    pub vram_free_bytes: Option<u64>,
    /// Free disk where job folders go.
    pub disk_free_bytes: u64,
    /// What job folders hold now (counts against the person's disk cap).
    pub jobs_disk_used_bytes: u64,
}

/// What this computer's own jobs hold (running and reserved), across every peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoadNow {
    pub running: u32,
    pub reserved: u32,
    pub queued: u32,
    pub max_running: u32,
    pub max_queue: u32,
    pub ram_held: u64,
    pub vram_held: u64,
    pub threads_held: u32,
    pub disk_held: u64,
    /// Estimated seconds until the queue's last job can start.
    pub queue_wait_secs: u64,
}

/// The "ask me before each job" step (SPEC 4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskState {
    /// "Ask me" is off.
    NotNeeded,
    /// "Ask me" is on and the person has not been asked yet.
    Pending,
    Yes,
    No,
    /// The person did not answer in time.
    NoAnswer,
}

/// Everything the checks look at besides the offer.
#[derive(Debug, Clone)]
pub struct OfferFacts<'a> {
    /// This computer's name, for the sentences.
    pub worker_name: &'a str,
    pub my_version: &'a str,
    pub peer_version: &'a str,
    pub own_premium: bool,
    pub peer_premium: bool,
    pub gate: &'a Gate,
    /// The link to the requester goes through a relay right now.
    pub relayed: bool,
    /// The job type's own check of the offer (known type, valid parameters).
    pub job_type_check: Result<(), String>,
    pub caps: &'a CapabilityReport,
    pub conditions: &'a OpenConditions,
    pub free: FreeNow,
    pub load: LoadNow,
    /// `false` when this requester sent too many offers in a short time.
    pub rate_ok: bool,
    /// The first named credential this computer does not hold.
    pub missing_credential: Option<&'a str>,
    pub ask: AskState,
}

/// The outcome of the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Reserve and send `JobAccept`.
    Accept,
    /// Send `JobQueued`: starts when this computer's own jobs free up.
    Queue,
    /// Ask the person first (then check again with their answer).
    Ask,
    Decline {
        reason: DeclineReason,
        message: String,
    },
}

impl Verdict {
    pub fn reason(&self) -> Option<DeclineReason> {
        match self {
            Verdict::Decline { reason, .. } => Some(*reason),
            _ => None,
        }
    }
}

fn decline(reason: DeclineReason, message: String) -> Verdict {
    Verdict::Decline { reason, message }
}

/// "12 GB", "640 MB", "900 KB".
pub fn human_bytes(b: u64) -> String {
    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;
    if b >= GB {
        let tenths = b * 10 / GB;
        if tenths.is_multiple_of(10) {
            format!("{} GB", tenths / 10)
        } else {
            format!("{}.{} GB", tenths / 10, tenths % 10)
        }
    } else if b >= MB {
        format!("{} MB", b / MB)
    } else {
        format!("{} KB", b.div_ceil(1024))
    }
}

fn os_label(os: &str) -> &str {
    match os.to_ascii_lowercase().as_str() {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        _ => os,
    }
}

fn backend_label(b: GpuBackend) -> &'static str {
    match b {
        GpuBackend::Cuda => "an NVIDIA graphics card (CUDA)",
        GpuBackend::Metal => "a Mac graphics processor (Metal)",
        GpuBackend::Other => "a graphics processor",
    }
}

/// The offer's own sanity: numbers a journal can store, and no empty job type.
/// Run before anything is written about the offer.
pub fn offer_is_well_formed(offer: &JobOffer) -> Result<(), String> {
    if offer.job_type.trim().is_empty() || offer.job_type.len() > 128 {
        return Err("The job didn't say what kind of job it is.".into());
    }
    if offer.title.len() > 512 || offer.params.len() > 256 || offer.credentials.len() > 32 {
        return Err("The job's description is too long.".into());
    }
    for p in &offer.params {
        if let ParamValue::Float(f) = p.value
            && !f.is_finite()
        {
            return Err(format!(
                "The job's setting \"{}\" isn't a valid number.",
                p.name
            ));
        }
    }
    Ok(())
}

/// Run checks 1 to 8 in order. The first that fails decides the reason.
pub fn check_offer(offer: &JobOffer, f: &OfferFacts<'_>) -> Verdict {
    let w = f.worker_name;
    // 1. Versions match.
    if f.my_version != f.peer_version {
        return decline(
            DeclineReason::VersionMismatch,
            DeclineReason::VersionMismatch.sentence(w),
        );
    }
    // 2. Both Premium claims are valid.
    if !f.own_premium || !f.peer_premium {
        return decline(
            DeclineReason::NotEntitled,
            DeclineReason::NotEntitled.sentence(w),
        );
    }
    // 3. Open.
    if matches!(f.gate, Gate::Closed) {
        return decline(DeclineReason::NotOpen, DeclineReason::NotOpen.sentence(w));
    }
    // 4. Conditions hold.
    match f.gate {
        Gate::Paused(SelfPause::LowBattery) => {
            return decline(
                DeclineReason::OnBattery,
                format!("{w} is on low battery and has paused taking jobs."),
            );
        }
        Gate::NotNow(ConditionMiss::OnBattery) => {
            return decline(
                DeclineReason::OnBattery,
                DeclineReason::OnBattery.sentence(w),
            );
        }
        Gate::Paused(_) | Gate::NotNow(_) => {
            return decline(DeclineReason::Policy, f.gate.sentence(w));
        }
        Gate::Open | Gate::Closed => {}
    }
    // 4b. Direct only.
    if offer.direct_only && f.relayed {
        return decline(
            DeclineReason::RelayNotAllowed,
            DeclineReason::RelayNotAllowed.sentence(w),
        );
    }
    // 5. The requirements fit what is free now.
    let fit = fit_now(offer, f);
    if let Verdict::Decline { .. } = fit {
        return fit;
    }
    // 6. Disk for inputs and results.
    let need = crate::offers::job_disk_bytes(&offer.size, &offer.requirements);
    let mut have = f.free.disk_free_bytes.saturating_sub(f.load.disk_held);
    if let Some(cap) = f.conditions.max_disk_bytes {
        have = have.min(
            cap.saturating_sub(f.free.jobs_disk_used_bytes)
                .saturating_sub(f.load.disk_held),
        );
    }
    if need > have {
        return decline(
            DeclineReason::InsufficientResources,
            format!(
                "{w} needs {} free for this job. It has {}.",
                human_bytes(need),
                human_bytes(have)
            ),
        );
    }
    // 7. Named credentials (never sent, SPEC 6.5; grants are off in 1.0).
    if let Some(name) = f.missing_credential {
        return decline(
            DeclineReason::CredentialUnavailable,
            format!("Sign in to {name} on {w}."),
        );
    }
    // 8. "Ask me".
    match f.ask {
        AskState::NotNeeded | AskState::Yes => fit,
        AskState::Pending => Verdict::Ask,
        AskState::No => decline(
            DeclineReason::UserDeclined,
            DeclineReason::UserDeclined.sentence(w),
        ),
        AskState::NoAnswer => decline(
            DeclineReason::UserDeclined,
            format!("Nobody at {w} answered, so the job wasn't taken."),
        ),
    }
}

/// Step 5: Accept, Queue or a decline.
fn fit_now(offer: &JobOffer, f: &OfferFacts<'_>) -> Verdict {
    let w = f.worker_name;
    let req = &offer.requirements;
    let caps = f.caps;
    // 5a. The job type knows the job.
    if let Err(m) = &f.job_type_check {
        return decline(DeclineReason::MissingCapability, m.clone());
    }
    // 5b. What this computer is, against what the job needs.
    if let Err(m) = static_fit(w, caps, req, &offer.job_type) {
        return decline(DeclineReason::MissingCapability, m);
    }
    // 5c. Too many offers.
    if !f.rate_ok {
        return decline(
            DeclineReason::Busy,
            format!("{w} received too many jobs in a short time. Try again in a minute."),
        );
    }
    // 5d. The person's shares.
    let share = share_limits(caps, f.conditions);
    if req.cpu_cores > share.threads {
        return decline(
            DeclineReason::InsufficientResources,
            format!(
                "{w}'s settings let jobs use {} processor threads, and this job needs {}.",
                share.threads, req.cpu_cores
            ),
        );
    }
    if req.ram_bytes > share.ram_bytes {
        return decline(
            DeclineReason::InsufficientResources,
            format!(
                "{w}'s settings let jobs use {} of memory, and this job needs {}.",
                human_bytes(share.ram_bytes),
                human_bytes(req.ram_bytes)
            ),
        );
    }
    if req.vram_bytes > share.vram_bytes {
        return decline(
            DeclineReason::InsufficientResources,
            format!(
                "{w}'s settings let jobs use {} of graphics memory, and this job needs {}.",
                human_bytes(share.vram_bytes),
                human_bytes(req.vram_bytes)
            ),
        );
    }
    // 5e. Free now, or once this computer's own jobs finish.
    let l = &f.load;
    let ram_now = f
        .free
        .ram_free_bytes
        .min(share.ram_bytes.saturating_sub(l.ram_held));
    let vram_free = f.free.vram_free_bytes.unwrap_or(u64::MAX);
    let vram_now = vram_free.min(share.vram_bytes.saturating_sub(l.vram_held));
    let threads_now = share.threads.saturating_sub(l.threads_held);
    let slot_free = l.running + l.reserved < l.max_running.max(1);
    let fits_now = slot_free
        && req.ram_bytes <= ram_now
        && (req.vram_bytes == 0 || req.vram_bytes <= vram_now)
        && req.cpu_cores <= threads_now;
    if fits_now {
        return Verdict::Accept;
    }
    let own_jobs = l.running + l.reserved > 0;
    let fits_later = req.ram_bytes <= f.free.ram_free_bytes.saturating_add(l.ram_held)
        && (req.vram_bytes == 0 || req.vram_bytes <= vram_free.saturating_add(l.vram_held));
    if own_jobs && fits_later {
        if l.queued < l.max_queue {
            return Verdict::Queue;
        }
        return decline(DeclineReason::Busy, DeclineReason::Busy.sentence(w));
    }
    let what = if req.ram_bytes > ram_now {
        format!(
            "{w} has {} of memory free and this job needs {}.",
            human_bytes(ram_now),
            human_bytes(req.ram_bytes)
        )
    } else if req.vram_bytes > vram_now {
        format!(
            "{w} has {} of graphics memory free and this job needs {}.",
            human_bytes(vram_now),
            human_bytes(req.vram_bytes)
        )
    } else {
        DeclineReason::InsufficientResources.sentence(w)
    };
    decline(DeclineReason::InsufficientResources, what)
}

/// What the computer is against what the job needs, ignoring what is free now.
/// `Err` holds a plain sentence. Also the core of the requester's filter.
pub fn static_fit(
    name: &str,
    caps: &CapabilityReport,
    req: &Requirements,
    job_type: &str,
) -> Result<(), String> {
    if !caps.job_types.iter().any(|t| t == job_type) {
        return Err(format!("{name} can't run this kind of job ({job_type})."));
    }
    if let Some(os) = &req.os
        && !os.eq_ignore_ascii_case(&caps.os)
    {
        return Err(format!(
            "This job needs {} and {name} runs {}.",
            os_label(os),
            os_label(&caps.os)
        ));
    }
    if let Some(arch) = &req.arch
        && !arch.eq_ignore_ascii_case(&caps.arch)
    {
        return Err(format!(
            "This job needs a {arch} processor and {name} has a {} processor.",
            caps.arch
        ));
    }
    if let Some(b) = req.gpu_backend {
        // SPEC 4.4: a CUDA job is never offered to a Mac and a Metal job never to
        // Windows, whatever a report claims.
        let impossible = (b == GpuBackend::Cuda && caps.os.eq_ignore_ascii_case("macos"))
            || (b == GpuBackend::Metal && caps.os.eq_ignore_ascii_case("windows"));
        let has = caps.gpus.iter().any(|g| g.backend == b);
        if impossible || !has {
            return Err(format!(
                "This job needs {} and {name} has none.",
                backend_label(b)
            ));
        }
        let best = caps
            .gpus
            .iter()
            .filter(|g| g.backend == b)
            .map(|g| g.vram_bytes)
            .max()
            .unwrap_or(0);
        if req.vram_bytes > best {
            return Err(format!(
                "This job needs {} of graphics memory and {name}'s graphics card has {}.",
                human_bytes(req.vram_bytes),
                human_bytes(best)
            ));
        }
    } else if req.vram_bytes > 0 && caps.gpus.is_empty() {
        return Err(format!(
            "This job needs a graphics card and {name} has none."
        ));
    }
    for t in &req.tools {
        if !caps.tools.iter().any(|x| x.name.eq_ignore_ascii_case(t)) {
            return Err(format!(
                "This job needs {t}, which isn't installed on {name}."
            ));
        }
    }
    if req.cpu_cores > caps.threads {
        return Err(format!(
            "This job needs {} processor threads and {name} has {}.",
            req.cpu_cores, caps.threads
        ));
    }
    if req.ram_bytes > caps.ram_bytes {
        return Err(format!(
            "This job needs {} of memory and {name} has {}.",
            human_bytes(req.ram_bytes),
            human_bytes(caps.ram_bytes)
        ));
    }
    Ok(())
}

/// The requester's filter (SPEC 4.4 "The requester only offers to a laptop whose
/// reports satisfy the requirements"; "A CUDA job is never offered to a Mac and a
/// Metal job is never offered to Windows").
pub fn peer_can_run(
    peer_name: &str,
    peer: &CapabilityReport,
    offer: &JobOffer,
) -> Result<(), String> {
    static_fit(peer_name, peer, &offer.requirements, &offer.job_type)
}

/// "about 3 minutes" for `JobQueued` sentences.
pub fn wait_sentence(secs: u64) -> String {
    format!("about {}", human_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::{GpuInfo, JobId, JobSize, Param, ToolInfo};

    fn caps(os: &str, backend: Option<GpuBackend>) -> CapabilityReport {
        CapabilityReport {
            os: os.into(),
            os_version: "11".into(),
            arch: "x86_64".into(),
            cpu_model: "Test CPU".into(),
            cores: 8,
            threads: 16,
            ram_bytes: 32 << 30,
            gpus: backend
                .map(|b| GpuInfo {
                    name: "GPU".into(),
                    vram_bytes: 16 << 30,
                    backend: b,
                    driver: "1".into(),
                })
                .into_iter()
                .collect(),
            disk_for_jobs_bytes: 100 << 30,
            power: link_proto::PowerSource::Mains,
            job_types: vec!["selftest.hash".into(), "render".into()],
            tools: vec![ToolInfo {
                name: "blender".into(),
                version: "4.2".into(),
            }],
        }
    }

    fn offer() -> JobOffer {
        JobOffer {
            job: JobId([9; 16]),
            seq: 1,
            job_type: "selftest.hash".into(),
            title: "Hash".into(),
            requirements: Requirements {
                cpu_cores: 2,
                ram_bytes: 1 << 30,
                ..Requirements::default()
            },
            size: JobSize {
                input_bytes: 1 << 30,
                input_files: 3,
                result_bytes: 1 << 20,
            },
            expected_secs: 60,
            deadline_unix: None,
            credentials: vec!["OpenAI".into()],
            direct_only: true,
            params: vec![],
        }
    }

    const GOOD_CONDITIONS: OpenConditions = OpenConditions {
        mains_only: true,
        idle_minutes: None,
        hours: None,
        max_cpu_percent: 80,
        max_gpu_percent: 90,
        max_ram_percent: 60,
        max_disk_bytes: None,
        ask_each_job: false,
    };

    /// One cause per reason, in SPEC 4.4 order. Each row turns on exactly one
    /// cause on top of an offer that would otherwise be accepted.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Cause {
        Version,
        Premium,
        Closed,
        Battery,
        Hours,
        Relayed,
        UnknownType,
        Rate,
        TooMuchRam,
        QueueFull,
        Disk,
        Credential,
        AskNo,
    }

    const ORDER: [(Cause, DeclineReason); 13] = [
        (Cause::Version, DeclineReason::VersionMismatch),
        (Cause::Premium, DeclineReason::NotEntitled),
        (Cause::Closed, DeclineReason::NotOpen),
        (Cause::Battery, DeclineReason::OnBattery),
        (Cause::Hours, DeclineReason::Policy),
        (Cause::Relayed, DeclineReason::RelayNotAllowed),
        (Cause::UnknownType, DeclineReason::MissingCapability),
        (Cause::Rate, DeclineReason::Busy),
        (Cause::TooMuchRam, DeclineReason::InsufficientResources),
        (Cause::QueueFull, DeclineReason::Busy),
        (Cause::Disk, DeclineReason::InsufficientResources),
        (Cause::Credential, DeclineReason::CredentialUnavailable),
        (Cause::AskNo, DeclineReason::UserDeclined),
    ];

    /// Build the facts with `causes` switched on, run the checks.
    fn run(causes: &[Cause]) -> Verdict {
        let on = |c: Cause| causes.contains(&c);
        let caps = caps("windows", Some(GpuBackend::Cuda));
        let mut o = offer();
        if on(Cause::TooMuchRam) {
            o.requirements.ram_bytes = 30 << 30; // under the total, over the 60 % share
        }
        let gate = if on(Cause::Closed) {
            Gate::Closed
        } else if on(Cause::Battery) {
            Gate::NotNow(ConditionMiss::OnBattery)
        } else if on(Cause::Hours) {
            Gate::NotNow(ConditionMiss::OutsideHours { start: 22, end: 6 })
        } else {
            Gate::Open
        };
        let mut load = LoadNow {
            max_running: 1,
            max_queue: 4,
            ..LoadNow::default()
        };
        if on(Cause::QueueFull) {
            load.running = 1;
            load.queued = 4;
        }
        let facts = OfferFacts {
            worker_name: "Omen",
            my_version: "0.2.0",
            peer_version: if on(Cause::Version) { "0.3.0" } else { "0.2.0" },
            own_premium: !on(Cause::Premium),
            peer_premium: true,
            gate: &gate,
            relayed: on(Cause::Relayed),
            job_type_check: if on(Cause::UnknownType) {
                Err("Omen can't run this kind of job.".into())
            } else {
                Ok(())
            },
            caps: &caps,
            conditions: &GOOD_CONDITIONS,
            free: FreeNow {
                ram_free_bytes: 24 << 30,
                vram_free_bytes: Some(16 << 30),
                disk_free_bytes: if on(Cause::Disk) {
                    512 << 20
                } else {
                    100 << 30
                },
                jobs_disk_used_bytes: 0,
            },
            load,
            rate_ok: !on(Cause::Rate),
            missing_credential: on(Cause::Credential).then_some("OpenAI"),
            ask: if on(Cause::AskNo) {
                AskState::No
            } else {
                AskState::NotNeeded
            },
        };
        check_offer(&o, &facts)
    }

    /// BUILD-PLAN M7 check 1, part 1: each decline reason is produced by exactly
    /// its cause.
    #[test]
    fn m7_check1_each_reason_comes_from_exactly_its_cause() {
        assert_eq!(run(&[]), Verdict::Accept, "no cause: accepted");
        for (cause, reason) in ORDER {
            let v = run(&[cause]);
            assert_eq!(v.reason(), Some(reason), "{cause:?} gave {v:?}");
            if let Verdict::Decline { message, .. } = &v {
                assert!(message.ends_with('.'), "plain sentence: {message}");
                assert!(!message.contains('_'), "no codes in sentences: {message}");
            }
        }
        // Every reason the worker can send appears (no_reply is the requester's).
        for r in DeclineReason::ALL {
            if r == DeclineReason::NoReply {
                continue;
            }
            assert!(
                ORDER.iter().any(|(_, x)| *x == r),
                "{} has no cause",
                r.code()
            );
        }
    }

    /// BUILD-PLAN M7 check 1, part 2: with every cause at once the first in SPEC
    /// order wins; removing causes from the front walks through every reason in
    /// that order.
    #[test]
    fn m7_check1_reasons_come_in_spec_order() {
        let all: Vec<Cause> = ORDER.iter().map(|(c, _)| *c).collect();
        for i in 0..all.len() {
            let v = run(&all[i..]);
            assert_eq!(v.reason(), Some(ORDER[i].1), "with {:?} first", all[i]);
        }
    }

    #[test]
    fn credential_sentence_names_the_service_and_the_computer() {
        let v = run(&[Cause::Credential]);
        assert_eq!(
            v,
            Verdict::Decline {
                reason: DeclineReason::CredentialUnavailable,
                message: "Sign in to OpenAI on Omen.".into()
            }
        );
    }

    #[test]
    fn busy_with_room_in_the_queue_queues() {
        let caps = caps("windows", None);
        let gate = Gate::Open;
        let f = OfferFacts {
            worker_name: "Omen",
            my_version: "1",
            peer_version: "1",
            own_premium: true,
            peer_premium: true,
            gate: &gate,
            relayed: false,
            job_type_check: Ok(()),
            caps: &caps,
            conditions: &GOOD_CONDITIONS,
            free: FreeNow {
                ram_free_bytes: 24 << 30,
                vram_free_bytes: None,
                disk_free_bytes: 100 << 30,
                jobs_disk_used_bytes: 0,
            },
            load: LoadNow {
                running: 1,
                max_running: 1,
                max_queue: 2,
                ..LoadNow::default()
            },
            rate_ok: true,
            missing_credential: None,
            ask: AskState::NotNeeded,
        };
        assert_eq!(check_offer(&offer(), &f), Verdict::Queue);
        let mut asking = f.clone();
        asking.ask = AskState::Pending;
        assert_eq!(check_offer(&offer(), &asking), Verdict::Ask);
        asking.ask = AskState::NoAnswer;
        assert_eq!(
            check_offer(&offer(), &asking).reason(),
            Some(DeclineReason::UserDeclined)
        );
    }

    /// SPEC 4.4 (BUILD-PLAN M7 check 11's PC half): a CUDA job is never offered to
    /// a Mac and a Metal job never to Windows, even if a report claims the GPU.
    #[test]
    fn cuda_never_to_a_mac_and_metal_never_to_windows() {
        let mut cuda = offer();
        cuda.requirements.gpu_backend = Some(GpuBackend::Cuda);
        let mut metal = offer();
        metal.requirements.gpu_backend = Some(GpuBackend::Metal);
        let win = caps("windows", Some(GpuBackend::Cuda));
        let mac = caps("macos", Some(GpuBackend::Metal));
        assert!(peer_can_run("Omen", &win, &cuda).is_ok());
        assert!(peer_can_run("Mac", &mac, &metal).is_ok());
        assert!(peer_can_run("Mac", &mac, &cuda).is_err());
        assert!(peer_can_run("Omen", &win, &metal).is_err());
        // A lying report does not help.
        let mut lying_mac = caps("macos", Some(GpuBackend::Cuda));
        lying_mac.gpus[0].backend = GpuBackend::Cuda;
        assert!(peer_can_run("Mac", &lying_mac, &cuda).is_err());
        let lying_win = caps("windows", Some(GpuBackend::Metal));
        assert!(peer_can_run("Omen", &lying_win, &metal).is_err());
        // No GPU at all.
        assert!(peer_can_run("PC", &caps("windows", None), &cuda).is_err());
    }

    #[test]
    fn requester_filter_sentences() {
        let win = caps("windows", Some(GpuBackend::Cuda));
        let mut o = offer();
        o.job_type = "unknown.type".into();
        assert!(
            peer_can_run("Omen", &win, &o)
                .unwrap_err()
                .contains("can't run")
        );
        let mut o = offer();
        o.requirements.os = Some("macos".into());
        assert_eq!(
            peer_can_run("Omen", &win, &o).unwrap_err(),
            "This job needs macOS and Omen runs Windows."
        );
        let mut o = offer();
        o.requirements.tools = vec!["ffmpeg".into()];
        assert!(
            peer_can_run("Omen", &win, &o)
                .unwrap_err()
                .contains("ffmpeg")
        );
        let mut o = offer();
        o.requirements.ram_bytes = 64 << 30;
        assert!(peer_can_run("Omen", &win, &o).is_err());
    }

    #[test]
    fn malformed_offers_are_caught_before_journaling() {
        let mut o = offer();
        assert!(offer_is_well_formed(&o).is_ok());
        o.params.push(Param {
            name: "scale".into(),
            value: ParamValue::Float(f64::NAN),
        });
        assert!(offer_is_well_formed(&o).is_err());
        let mut o = offer();
        o.job_type = " ".into();
        assert!(offer_is_well_formed(&o).is_err());
    }

    #[test]
    fn byte_sentences() {
        assert_eq!(human_bytes(14 << 30), "14 GB");
        assert_eq!(human_bytes(1536 << 20), "1.5 GB");
        assert_eq!(human_bytes(640 << 20), "640 MB");
        assert_eq!(human_bytes(10), "1 KB");
    }

    #[test]
    fn disk_cap_counts_what_jobs_already_hold() {
        let caps = caps("windows", None);
        let gate = Gate::Open;
        let cond = OpenConditions {
            max_disk_bytes: Some(2 << 30),
            ..GOOD_CONDITIONS
        };
        let f = OfferFacts {
            worker_name: "Omen",
            my_version: "1",
            peer_version: "1",
            own_premium: true,
            peer_premium: true,
            gate: &gate,
            relayed: false,
            job_type_check: Ok(()),
            caps: &caps,
            conditions: &cond,
            free: FreeNow {
                ram_free_bytes: 24 << 30,
                vram_free_bytes: None,
                disk_free_bytes: 100 << 30,
                jobs_disk_used_bytes: 1 << 30,
            },
            load: LoadNow {
                max_running: 1,
                max_queue: 2,
                ..LoadNow::default()
            },
            rate_ok: true,
            missing_credential: None,
            ask: AskState::NotNeeded,
        };
        let mut o = offer();
        o.credentials.clear();
        // 1 GB input + 1 MB result > 2 GB cap - 1 GB used.
        let v = check_offer(&o, &f);
        assert_eq!(v.reason(), Some(DeclineReason::InsufficientResources));
    }
}
