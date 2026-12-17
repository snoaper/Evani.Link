//! Capability and live resource reports (SPEC 4.2, 4.3; BUILD-PLAN M7).
//!
//! - [`capability_report`]: what this computer is (system and version, processor
//!   type, CPU model, cores and threads, RAM, GPUs, disk allowed for jobs, power
//!   source) plus the job types and tools the caller supplies. GPUs: NVIDIA cards
//!   through NVML, loaded at run time (no driver = no NVIDIA card, never a failure),
//!   with back-end CUDA and the driver version; on a Mac the Apple GPU (Apple
//!   silicon: unified memory) or the Intel Mac's graphics, back-end Metal.
//! - [`ResourceSampler`]: what is free right now (SPEC 4.3).
//! - [`ReportPacer`]: sends the live report on change, at most every 2 s and at
//!   least every 15 s.
//!
//! Reports travel only on the direct link (SPEC 4.3); this module only builds them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use link_proto::{
    CapabilityReport, GpuBackend, GpuInfo, PowerSource, ResourceReport, ThermalState, ToolInfo,
};
use sysinfo::{CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};
use tokio::time::Instant;

/// What the caller adds to the capability report.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CapabilityInputs {
    /// Job types this build supports (the compiled-in allow-list).
    pub job_types: Vec<String>,
    /// Tools found installed, with their versions.
    pub tools: Vec<ToolInfo>,
    /// Disk space the person allows for jobs. `None` = the free space of the disk
    /// holding the jobs folder.
    pub disk_for_jobs_bytes: Option<u64>,
    /// The jobs folder, to find its disk.
    pub jobs_dir: PathBuf,
}

/// The operating system as reports and requirements name it: `windows`, `macos`,
/// `linux`.
pub fn os_name() -> &'static str {
    std::env::consts::OS
}

/// The processor type: `x86_64` or `aarch64`.
pub fn arch_name() -> &'static str {
    std::env::consts::ARCH
}

/// Build the capability report (SPEC 4.2). Can take a moment (NVML start-up, and
/// `system_profiler` on an Intel Mac): call it from a blocking thread, once per
/// link and when something changes.
pub fn capability_report(inputs: &CapabilityInputs, power: PowerSource) -> CapabilityReport {
    let sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing())
            .with_memory(MemoryRefreshKind::nothing().with_ram()),
    );
    let cpu_model = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown processor".into());
    let threads = sys.cpus().len() as u32;
    let cores = System::physical_core_count()
        .map(|c| c as u32)
        .unwrap_or(threads);
    let ram = sys.total_memory();
    let disk = inputs
        .disk_for_jobs_bytes
        .unwrap_or_else(|| free_space_for(&inputs.jobs_dir));
    CapabilityReport {
        os: os_name().into(),
        os_version: os_version(),
        arch: arch_name().into(),
        cpu_model,
        cores,
        threads,
        ram_bytes: ram,
        gpus: gpus(ram),
        disk_for_jobs_bytes: disk,
        power,
        job_types: inputs.job_types.clone(),
        tools: inputs.tools.clone(),
    }
}

/// "11 (26300)" on Windows (major version and build), "14.5" on macOS.
fn os_version() -> String {
    System::os_version()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// Free bytes on the disk that holds `dir` (the longest mount point that is a
/// prefix of it). 0 if unknown.
pub fn free_space_for(dir: &Path) -> u64 {
    let disks = Disks::new_with_refreshed_list();
    free_space_in(&disks, dir)
}

fn free_space_in(disks: &Disks, dir: &Path) -> u64 {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let dir_s = normalise(&dir);
    disks
        .list()
        .iter()
        .filter(|d| dir_s.starts_with(&normalise(d.mount_point())))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
        .unwrap_or(0)
}

/// Lower-case, forward slashes, no `\\?\` prefix: so `C:\` matches
/// `\\?\C:\Workspace`.
fn normalise(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

/// The GPUs of this computer. `ram` is the total RAM (unified memory on Apple
/// silicon).
pub fn gpus(ram: u64) -> Vec<GpuInfo> {
    gpu::list(ram)
}

#[cfg(windows)]
mod gpu {
    use super::*;
    use nvml_wrapper::Nvml;

    pub fn list(_ram: u64) -> Vec<GpuInfo> {
        match Nvml::init() {
            Ok(nvml) => nvidia(&nvml),
            Err(e) => {
                tracing::debug!(error = %e, "no NVIDIA driver library; reporting no NVIDIA GPU");
                Vec::new()
            }
        }
    }

    pub fn nvidia(nvml: &Nvml) -> Vec<GpuInfo> {
        let driver = nvml.sys_driver_version().unwrap_or_default();
        let n = nvml.device_count().unwrap_or(0);
        (0..n)
            .filter_map(|i| nvml.device_by_index(i).ok())
            .map(|d| GpuInfo {
                name: d.name().unwrap_or_else(|_| "NVIDIA GPU".into()),
                vram_bytes: d.memory_info().map(|m| m.total).unwrap_or(0),
                backend: GpuBackend::Cuda,
                driver: driver.clone(),
            })
            .collect()
    }

    /// Free video memory and load of the busiest NVIDIA GPU.
    pub struct Live {
        nvml: Option<Nvml>,
    }

    impl Live {
        pub fn new() -> Self {
            Live {
                nvml: Nvml::init().ok(),
            }
        }

        pub fn sample(&self, _ram_free: u64) -> (Option<u16>, Option<u64>) {
            let Some(nvml) = &self.nvml else {
                return (None, None);
            };
            let n = nvml.device_count().unwrap_or(0);
            let mut load = None;
            let mut free = None;
            for i in 0..n {
                let Ok(d) = nvml.device_by_index(i) else {
                    continue;
                };
                if let Ok(u) = d.utilization_rates() {
                    let v = (u.gpu.min(100) * 10) as u16;
                    load = Some(load.map_or(v, |l: u16| l.max(v)));
                }
                if let Ok(m) = d.memory_info() {
                    free = Some(free.map_or(m.free, |f: u64| f.max(m.free)));
                }
            }
            (load, free)
        }
    }
}

#[cfg(target_os = "macos")]
mod gpu {
    use super::*;

    pub fn list(ram: u64) -> Vec<GpuInfo> {
        if cfg!(target_arch = "aarch64") {
            let chip = sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|| "Apple".into());
            vec![GpuInfo {
                name: format!("{chip} GPU"),
                // Unified memory: the GPU can use the computer's RAM.
                vram_bytes: ram,
                backend: GpuBackend::Metal,
                driver: format!("macOS {}", System::os_version().unwrap_or_default()),
            }]
        } else {
            std::process::Command::new("/usr/sbin/system_profiler")
                .args(["SPDisplaysDataType", "-json"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| super::parse_system_profiler(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or_default()
        }
    }

    fn sysctl_string(name: &str) -> Option<String> {
        let cname = std::ffi::CString::new(name).ok()?;
        let mut len: libc::size_t = 0;
        // SAFETY: a null buffer asks for the length only; `len` is valid.
        let r = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 || len == 0 || len > 4096 {
            return None;
        }
        let mut buf = vec![0u8; len];
        // SAFETY: `buf` has room for `len` bytes, as the call above reported.
        let r = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return None;
        }
        buf.truncate(len);
        let s = String::from_utf8_lossy(&buf)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    }

    /// Unified memory: free video memory is free RAM; no load figure.
    pub struct Live;

    impl Live {
        pub fn new() -> Self {
            Live
        }

        pub fn sample(&self, ram_free: u64) -> (Option<u16>, Option<u64>) {
            if cfg!(target_arch = "aarch64") {
                (None, Some(ram_free))
            } else {
                (None, None)
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod gpu {
    use super::*;

    pub fn list(_ram: u64) -> Vec<GpuInfo> {
        Vec::new()
    }

    pub struct Live;

    impl Live {
        pub fn new() -> Self {
            Live
        }

        pub fn sample(&self, _ram_free: u64) -> (Option<u16>, Option<u64>) {
            (None, None)
        }
    }
}

/// The GPUs in `system_profiler SPDisplaysDataType -json` output (Intel Macs).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_system_profiler(json: &str) -> Vec<GpuInfo> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(list) = v.get("SPDisplaysDataType").and_then(|l| l.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .map(|g| {
            let s = |k: &str| g.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let name = [s("sppci_model"), s("_name")]
                .into_iter()
                .find(|n| !n.is_empty())
                .unwrap_or_else(|| "Mac GPU".into());
            let vram = [s("spdisplays_vram"), s("spdisplays_vram_shared")]
                .iter()
                .find_map(|t| parse_size(t))
                .unwrap_or(0);
            GpuInfo {
                name,
                vram_bytes: vram,
                backend: GpuBackend::Metal,
                driver: s("spdisplays_mtlgpufamilysupport"),
            }
        })
        .collect()
}

/// "4 GB", "1536 MB" to bytes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_size(t: &str) -> Option<u64> {
    let mut it = t.split_whitespace();
    let n: u64 = it.next()?.parse().ok()?;
    let mult = match it.next()?.to_ascii_uppercase().as_str() {
        "GB" => 1u64 << 30,
        "MB" => 1u64 << 20,
        _ => return None,
    };
    n.checked_mul(mult)
}

/// What the caller adds to the live report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveFacts {
    pub power: PowerSource,
    pub battery_permille: Option<u16>,
    pub thermal: ThermalState,
    pub jobs_running: u32,
    pub jobs_queued: u32,
    pub open: bool,
}

/// Samples what is free right now (SPEC 4.3). Keep one and call
/// [`ResourceSampler::sample`] every second or two.
pub struct ResourceSampler {
    sys: System,
    disks: Disks,
    jobs_dir: PathBuf,
    disk_cap: Option<u64>,
    gpu: gpu::Live,
}

impl ResourceSampler {
    /// `disk_cap` is the person's maximum disk space for jobs (SPEC 4.1).
    pub fn new(jobs_dir: &Path, disk_cap: Option<u64>) -> Self {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
                .with_memory(MemoryRefreshKind::nothing().with_ram()),
        );
        sys.refresh_cpu_usage();
        ResourceSampler {
            sys,
            disks: Disks::new_with_refreshed_list(),
            jobs_dir: jobs_dir.to_path_buf(),
            disk_cap,
            gpu: gpu::Live::new(),
        }
    }

    pub fn set_disk_cap(&mut self, cap: Option<u64>) {
        self.disk_cap = cap;
    }

    /// One live report. `used_by_jobs` is what the job folders hold now (counts
    /// against the person's cap).
    pub fn sample(&mut self, live: &LiveFacts, used_by_jobs: u64) -> ResourceReport {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.disks
            .refresh_specifics(true, DiskRefreshKind::nothing().with_storage());
        let busy = self.sys.global_cpu_usage().clamp(0.0, 100.0);
        let cpu_free = ((100.0 - busy) * 10.0).round() as u16;
        let ram_free = self.sys.available_memory();
        let mut disk_free = free_space_in(&self.disks, &self.jobs_dir);
        if let Some(cap) = self.disk_cap {
            disk_free = disk_free.min(cap.saturating_sub(used_by_jobs));
        }
        let (gpu_load, gpu_free) = self.gpu.sample(ram_free);
        ResourceReport {
            cpu_free_permille: cpu_free.min(1000),
            ram_free_bytes: ram_free,
            gpu_load_permille: gpu_load,
            gpu_free_vram_bytes: gpu_free,
            disk_free_bytes: disk_free,
            battery_permille: live.battery_permille,
            power: live.power,
            thermal: live.thermal,
            jobs_running: live.jobs_running,
            jobs_queued: live.jobs_queued,
            open: live.open,
        }
    }
}

/// Whether two live reports differ enough to send a new one before the 15 s
/// floor: any change of state (power, heat, jobs, open), or a move of 10 % CPU,
/// 2 % battery, 256 MB RAM, 256 MB video memory, 1 GB disk or 10 % GPU load.
pub fn significant_change(a: &ResourceReport, b: &ResourceReport) -> bool {
    let moved = |x: u64, y: u64, by: u64| x.abs_diff(y) >= by;
    let moved_opt = |x: Option<u64>, y: Option<u64>, by: u64| match (x, y) {
        (Some(x), Some(y)) => moved(x, y, by),
        (None, None) => false,
        _ => true,
    };
    a.power != b.power
        || a.thermal != b.thermal
        || a.jobs_running != b.jobs_running
        || a.jobs_queued != b.jobs_queued
        || a.open != b.open
        || moved(a.cpu_free_permille.into(), b.cpu_free_permille.into(), 100)
        || moved_opt(
            a.battery_permille.map(u64::from),
            b.battery_permille.map(u64::from),
            20,
        )
        || moved(a.ram_free_bytes, b.ram_free_bytes, 256 << 20)
        || moved_opt(a.gpu_free_vram_bytes, b.gpu_free_vram_bytes, 256 << 20)
        || moved(a.disk_free_bytes, b.disk_free_bytes, 1 << 30)
        || moved_opt(
            a.gpu_load_permille.map(u64::from),
            b.gpu_load_permille.map(u64::from),
            100,
        )
}

/// SPEC 4.3 pacing: on change, at most every [`ReportPacer::MIN_GAP`], at least
/// every [`ReportPacer::MAX_GAP`].
#[derive(Debug, Clone)]
pub struct ReportPacer {
    min_gap: Duration,
    max_gap: Duration,
    last: Option<(Instant, ResourceReport)>,
}

impl Default for ReportPacer {
    fn default() -> Self {
        Self::new(Self::MIN_GAP, Self::MAX_GAP)
    }
}

impl ReportPacer {
    pub const MIN_GAP: Duration = Duration::from_secs(2);
    pub const MAX_GAP: Duration = Duration::from_secs(15);

    pub fn new(min_gap: Duration, max_gap: Duration) -> Self {
        ReportPacer {
            min_gap,
            max_gap,
            last: None,
        }
    }

    /// Forget the last report (a new link: send the next one at once).
    pub fn reset(&mut self) {
        self.last = None;
    }

    /// Whether `report` should be sent now. If so, it is remembered as sent.
    pub fn should_send(&mut self, now: Instant, report: &ResourceReport) -> bool {
        let send = match &self.last {
            None => true,
            Some((at, prev)) => {
                let gap = now.saturating_duration_since(*at);
                gap >= self.max_gap || (gap >= self.min_gap && significant_change(prev, report))
            }
        };
        if send {
            self.last = Some((now, report.clone()));
        }
        send
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_capability_report_fills_every_field_it_can() {
        let dir = std::env::temp_dir();
        let r = capability_report(
            &CapabilityInputs {
                job_types: vec!["selftest.hash".into()],
                tools: vec![],
                disk_for_jobs_bytes: None,
                jobs_dir: dir,
            },
            PowerSource::Mains,
        );
        assert_eq!(r.os, os_name());
        assert!(!r.os_version.is_empty());
        assert!(r.arch == "x86_64" || r.arch == "aarch64");
        assert!(r.threads >= 1 && r.cores >= 1 && r.cores <= r.threads);
        assert!(r.ram_bytes > 0);
        assert!(
            r.disk_for_jobs_bytes > 0,
            "the temp folder's disk has free space"
        );
        assert_eq!(r.job_types, vec!["selftest.hash".to_string()]);
        // No NVIDIA driver on a machine is not a failure; any GPU found is CUDA on
        // Windows and Metal on a Mac.
        for g in &r.gpus {
            if cfg!(windows) {
                assert_eq!(g.backend, GpuBackend::Cuda);
            }
            if cfg!(target_os = "macos") {
                assert_eq!(g.backend, GpuBackend::Metal);
            }
        }
    }

    #[test]
    fn the_real_sampler_reports_free_memory_and_disk() {
        let mut s = ResourceSampler::new(&std::env::temp_dir(), None);
        let r = s.sample(&LiveFacts::default(), 0);
        assert!(r.ram_free_bytes > 0);
        assert!(r.disk_free_bytes > 0);
        assert!(r.cpu_free_permille <= 1000);
        let mut capped = ResourceSampler::new(&std::env::temp_dir(), Some(10 << 20));
        let r = capped.sample(&LiveFacts::default(), 4 << 20);
        assert_eq!(r.disk_free_bytes, 6 << 20, "the cap minus what jobs hold");
    }

    /// SPEC 4.3: on change, at most every 2 s, at least every 15 s.
    #[test]
    fn pacer_limits() {
        let t0 = Instant::now();
        let mut p = ReportPacer::default();
        let a = ResourceReport::default();
        let mut changed = a.clone();
        changed.jobs_running = 1;
        assert!(p.should_send(t0, &a), "the first report goes at once");
        assert!(
            !p.should_send(t0 + Duration::from_millis(500), &changed),
            "not before 2 s"
        );
        assert!(
            p.should_send(t0 + Duration::from_secs(2), &changed),
            "a change after 2 s"
        );
        let t1 = t0 + Duration::from_secs(2);
        assert!(
            !p.should_send(t1 + Duration::from_secs(10), &changed),
            "no change, under 15 s"
        );
        assert!(
            p.should_send(t1 + Duration::from_secs(15), &changed),
            "at least every 15 s"
        );
        // Small noise is not a change.
        let mut noise = changed.clone();
        noise.cpu_free_permille += 20;
        let t2 = t1 + Duration::from_secs(15);
        assert!(!p.should_send(t2 + Duration::from_secs(3), &noise));
        p.reset();
        assert!(
            p.should_send(t2 + Duration::from_secs(3), &noise),
            "a new link sends at once"
        );
    }

    #[test]
    fn intel_mac_profiler_output_parses() {
        let j = r#"{"SPDisplaysDataType":[{"_name":"Intel UHD Graphics 630","spdisplays_vram_shared":"1536 MB","spdisplays_mtlgpufamilysupport":"spdisplays_metal3"},{"sppci_model":"AMD Radeon Pro 5500M","spdisplays_vram":"8 GB"}]}"#;
        let g = parse_system_profiler(j);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].vram_bytes, 1536 << 20);
        assert_eq!(g[1].name, "AMD Radeon Pro 5500M");
        assert_eq!(g[1].vram_bytes, 8 << 30);
        assert!(g.iter().all(|x| x.backend == GpuBackend::Metal));
        assert!(parse_system_profiler("not json").is_empty());
    }

    #[test]
    fn mount_point_matching_ignores_case_and_prefixes() {
        if cfg!(windows) {
            assert!(
                normalise(Path::new(r"\\?\C:\Workspace")).starts_with(&normalise(Path::new("C:\\")))
            );
        }
    }
}
