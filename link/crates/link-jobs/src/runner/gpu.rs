//! Graphics memory watch (BUILD-PLAN M7 "GPU memory watched through the device's
//! free memory"; SPEC 8 "Out of memory or GPU memory"; BUILD-PLAN 8.2 risk "NVML
//! gives no per-process GPU memory under WDDM").
//!
//! Windows: NVIDIA's NVML, loaded at run time when the driver has it. The watch
//! notes how much graphics memory is in use when the job starts and stops the job
//! when use grows by more than its limit, or when a card's free memory falls below a
//! small reserve. Other programs on the computer count too: this is the coarse limit
//! the plan accepts. macOS: memory is unified, so the job's graphics memory is part
//! of its process footprint and the memory watch covers it. Elsewhere: no watch.

/// Free graphics memory kept for the person using the computer.
pub const RESERVE_BYTES: u64 = 256 << 20;

/// What the watch found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuCheck {
    Fine,
    /// Over the limit, with a plain sentence.
    Over(String),
}

/// Watches graphics memory for one job.
pub struct GpuWatch {
    imp: imp::Watch,
}

impl GpuWatch {
    /// Start watching with `limit_bytes`. `None` when the limit is zero or no
    /// graphics memory can be read on this computer.
    pub fn start(limit_bytes: u64) -> Option<Self> {
        if limit_bytes == 0 {
            return None;
        }
        imp::Watch::start(limit_bytes).map(|imp| Self { imp })
    }

    pub fn check(&mut self) -> GpuCheck {
        self.imp.check()
    }
}

/// Graphics memory used and total per card, if this computer can tell.
pub fn device_memory() -> Option<Vec<(String, u64, u64)>> {
    imp::device_memory()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn mib(b: u64) -> u64 {
    b / (1 << 20)
}

#[cfg(windows)]
mod imp {
    use super::{GpuCheck, RESERVE_BYTES, mib};
    use nvml_wrapper::Nvml;
    use std::sync::{Mutex, OnceLock};

    fn nvml() -> Option<&'static Mutex<Nvml>> {
        static NVML: OnceLock<Option<Mutex<Nvml>>> = OnceLock::new();
        NVML.get_or_init(|| Nvml::init().ok().map(Mutex::new))
            .as_ref()
    }

    /// (name, used, free) per card.
    fn read() -> Option<Vec<(String, u64, u64)>> {
        let lock = nvml()?;
        let n = lock.lock().ok()?;
        let count = n.device_count().ok()?;
        let mut out = Vec::new();
        for i in 0..count {
            let Ok(d) = n.device_by_index(i) else {
                continue;
            };
            let Ok(m) = d.memory_info() else { continue };
            let name = d.name().unwrap_or_else(|_| format!("GPU {i}"));
            out.push((name, m.used, m.free));
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn device_memory() -> Option<Vec<(String, u64, u64)>> {
        read().map(|v| {
            v.into_iter()
                .map(|(n, used, free)| (n, used, used.saturating_add(free)))
                .collect()
        })
    }

    pub struct Watch {
        baseline_used: u64,
        limit: u64,
    }

    impl Watch {
        pub fn start(limit: u64) -> Option<Self> {
            let cards = read()?;
            Some(Self {
                baseline_used: cards.iter().map(|c| c.1).sum(),
                limit,
            })
        }

        pub fn check(&mut self) -> GpuCheck {
            let Some(cards) = read() else {
                return GpuCheck::Fine;
            };
            let used: u64 = cards.iter().map(|c| c.1).sum();
            let grown = used.saturating_sub(self.baseline_used);
            if grown > self.limit {
                return GpuCheck::Over(format!(
                    "The job used more graphics memory than its limit of {} MB and was stopped.",
                    mib(self.limit)
                ));
            }
            if grown > 0
                && let Some(c) = cards.iter().find(|c| c.2 < RESERVE_BYTES)
            {
                return GpuCheck::Over(format!(
                    "{} ran out of free graphics memory, so the job was stopped.",
                    c.0
                ));
            }
            GpuCheck::Fine
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::GpuCheck;

    pub fn device_memory() -> Option<Vec<(String, u64, u64)>> {
        None
    }

    pub struct Watch;

    impl Watch {
        pub fn start(_limit: u64) -> Option<Self> {
            None
        }
        pub fn check(&mut self) -> GpuCheck {
            GpuCheck::Fine
        }
    }
}
