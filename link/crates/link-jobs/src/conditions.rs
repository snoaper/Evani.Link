//! "Open to jobs" and its conditions (SPEC 4.1; BUILD-PLAN M7 "Open-to-jobs
//! conditions enforced").
//!
//! [`evaluate`] decides from the person's [`OpenSettings`] and a [`SystemState`]
//! whether this computer takes jobs right now. The state comes from a
//! [`SystemProbe`]: [`OsProbe`] asks the operating system, tests inject their own.
//!
//! What the real probe reads:
//!
//! | Fact | Windows | macOS |
//! |---|---|---|
//! | Power source, battery level | `GetSystemPowerStatus` | IOKit power sources (`IOPSGetTimeRemainingEstimate`, `IOPSGetBatteryWarningLevel`), level from `pmset -g batt` |
//! | Idle time | `GetLastInputInfo` | HID idle time (`CGEventSourceSecondsSinceLastEventType`, HID system state) |
//! | Local hour | `GetLocalTime` | `localtime_r` |
//! | Temperature | not in 1.0 (no simple public API, BUILD-PLAN M7) | `NSProcessInfo.thermalState` |
//! | Full-screen app | `SHQueryUserNotificationState` | not used |
//!
//! Pauses by itself (SPEC 4.1): on low battery, on high temperature (macOS), and,
//! if the person turned it on, while a full-screen app runs (Windows).

use link_proto::{CapabilityReport, OpenConditions, OpenState, PowerSource, ThermalState};
use serde::{Deserialize, Serialize};

/// The person's open-to-jobs choices (SPEC 4.1). Off by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSettings {
    /// The switch. Only this computer's own user can turn it on.
    pub open: bool,
    pub conditions: OpenConditions,
    /// Pause being open while a full-screen app runs (Windows; optional).
    pub pause_on_full_screen: bool,
    /// On battery, pause below this level (per mille). The OS's own low-battery
    /// warning also pauses.
    pub low_battery_permille: u16,
}

impl Default for OpenSettings {
    fn default() -> Self {
        OpenSettings {
            open: false,
            conditions: OpenConditions::default(),
            pause_on_full_screen: false,
            low_battery_permille: 200,
        }
    }
}

/// What the operating system says right now. `None` = not known on this system.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SystemState {
    pub power: PowerSource,
    pub battery_permille: Option<u16>,
    /// The OS's own low-battery warning is on.
    pub low_battery: bool,
    /// Seconds since the last keyboard or mouse input.
    pub idle_secs: Option<u64>,
    /// Local hour, 0 to 23.
    pub local_hour: Option<u8>,
    pub thermal: ThermalState,
    /// A full-screen app or presentation is running (Windows).
    pub full_screen: bool,
}

/// Where [`SystemState`] comes from. [`OsProbe`] in the product; tests inject a
/// fixed state.
pub trait SystemProbe: Send + Sync {
    fn probe(&self) -> SystemState;
}

/// Why being open is paused by itself (SPEC 4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SelfPause {
    LowBattery,
    HighTemperature,
    FullScreen,
}

/// A condition that does not hold right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionMiss {
    /// "Only on mains power", and the computer is on battery.
    OnBattery,
    /// "Only after N idle minutes".
    NotIdle {
        needed_minutes: u32,
        idle_minutes: Option<u64>,
    },
    /// "Only in these hours".
    OutsideHours { start: u8, end: u8 },
}

/// The verdict of [`evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// Takes jobs.
    Open,
    /// The switch is off.
    Closed,
    /// Open, but paused by itself.
    Paused(SelfPause),
    /// Open, but a condition does not hold.
    NotNow(ConditionMiss),
}

impl Gate {
    pub fn is_open(&self) -> bool {
        matches!(self, Gate::Open)
    }

    /// A plain sentence for the tray and the other computer's list. `me` is this
    /// computer's name.
    pub fn sentence(&self, me: &str) -> String {
        match self {
            Gate::Open => "Open to jobs.".into(),
            Gate::Closed => "Closed to jobs.".into(),
            Gate::Paused(SelfPause::LowBattery) => {
                format!("Paused: {me} is on low battery.")
            }
            Gate::Paused(SelfPause::HighTemperature) => {
                format!("Paused: {me} is too warm.")
            }
            Gate::Paused(SelfPause::FullScreen) => {
                format!("Paused while a full-screen app runs on {me}.")
            }
            Gate::NotNow(ConditionMiss::OnBattery) => {
                format!("{me} only takes jobs when plugged in.")
            }
            Gate::NotNow(ConditionMiss::NotIdle { needed_minutes, .. }) => {
                format!("{me} only takes jobs after {needed_minutes} minutes without use.")
            }
            Gate::NotNow(ConditionMiss::OutsideHours { start, end }) => {
                format!("{me} only takes jobs between {start:02}:00 and {end:02}:00.")
            }
        }
    }
}

/// Decide whether this computer takes jobs now. Order: the switch, then the
/// pauses by itself, then the person's conditions.
pub fn evaluate(settings: &OpenSettings, st: &SystemState) -> Gate {
    if !settings.open {
        return Gate::Closed;
    }
    let on_battery = st.power == PowerSource::Battery;
    let low = st.low_battery
        || st
            .battery_permille
            .is_some_and(|b| b < settings.low_battery_permille);
    if on_battery && low {
        return Gate::Paused(SelfPause::LowBattery);
    }
    if st.thermal == ThermalState::Hot {
        return Gate::Paused(SelfPause::HighTemperature);
    }
    if settings.pause_on_full_screen && st.full_screen {
        return Gate::Paused(SelfPause::FullScreen);
    }
    let c = &settings.conditions;
    if c.mains_only && on_battery {
        return Gate::NotNow(ConditionMiss::OnBattery);
    }
    if let Some(m) = c.idle_minutes
        && m > 0
    {
        let idle_min = st.idle_secs.map(|s| s / 60);
        if !idle_min.is_some_and(|i| i >= u64::from(m)) {
            return Gate::NotNow(ConditionMiss::NotIdle {
                needed_minutes: m,
                idle_minutes: idle_min,
            });
        }
    }
    if let Some((start, end)) = c.hours {
        let inside = st.local_hour.is_some_and(|h| in_hours(h, start, end));
        if !inside {
            return Gate::NotNow(ConditionMiss::OutsideHours { start, end });
        }
    }
    Gate::Open
}

/// Whether `hour` is in `[start, end)`. `end` before `start` runs overnight;
/// `start == end` means all day.
pub fn in_hours(hour: u8, start: u8, end: u8) -> bool {
    if start == end {
        true
    } else if start < end {
        hour >= start && hour < end
    } else {
        hour >= start || hour < end
    }
}

/// Check the person's choices before saving them. `Err` holds a plain sentence.
pub fn validate(c: &OpenConditions) -> Result<(), String> {
    if let Some((a, b)) = c.hours
        && (a > 23 || b > 23)
    {
        return Err("Hours must be between 0 and 23.".into());
    }
    for (name, p) in [
        ("processor", c.max_cpu_percent),
        ("graphics", c.max_gpu_percent),
        ("memory", c.max_ram_percent),
    ] {
        if p == 0 || p > 100 {
            return Err(format!(
                "The share of {name} for jobs must be between 1 and 100 percent."
            ));
        }
    }
    if c.idle_minutes.is_some_and(|m| m > 24 * 60) {
        return Err("Idle minutes must be a day or less.".into());
    }
    Ok(())
}

/// The `OpenState` message for the other computer (SPEC 4.1: it reports this
/// computer's own state; nothing asks the other computer to change its own).
pub fn open_state(settings: &OpenSettings, gate: &Gate, me: &str) -> OpenState {
    OpenState {
        open: settings.open,
        conditions: settings.conditions.clone(),
        paused: match gate {
            Gate::Paused(_) | Gate::NotNow(_) => Some(gate.sentence(me)),
            Gate::Open | Gate::Closed => None,
        },
    }
}

/// How much of this computer jobs may use (SPEC 4.1 "a maximum share of CPU, GPU
/// and RAM"; also the CPU rate cap of the sandbox, BUILD-PLAN M7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShareLimits {
    pub threads: u32,
    pub ram_bytes: u64,
    /// Of the largest GPU.
    pub vram_bytes: u64,
    pub cpu_percent: u8,
    pub gpu_percent: u8,
}

pub fn share_limits(caps: &CapabilityReport, c: &OpenConditions) -> ShareLimits {
    let pct = |v: u64, p: u8| -> u64 { (u128::from(v) * u128::from(p.min(100)) / 100) as u64 };
    let vram = caps.gpus.iter().map(|g| g.vram_bytes).max().unwrap_or(0);
    ShareLimits {
        threads: (pct(u64::from(caps.threads), c.max_cpu_percent) as u32).max(1),
        ram_bytes: pct(caps.ram_bytes, c.max_ram_percent),
        vram_bytes: pct(vram, c.max_gpu_percent),
        cpu_percent: c.max_cpu_percent.min(100),
        gpu_percent: c.max_gpu_percent.min(100),
    }
}

/// The real probe (see the module table).
#[derive(Debug, Default)]
pub struct OsProbe {
    #[cfg(target_os = "macos")]
    battery_cache: std::sync::Mutex<Option<(std::time::Instant, Option<u16>)>>,
}

impl OsProbe {
    pub fn new() -> Self {
        OsProbe::default()
    }
}

impl SystemProbe for OsProbe {
    fn probe(&self) -> SystemState {
        platform::probe(self)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::Shell::{
        QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
        SHQueryUserNotificationState,
    };

    /// The layout of Win32 `SYSTEMTIME`; only the hour is read.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    // Both always present in kernel32; declared here because the workspace's
    // `windows` features do not include Win32_System_SystemInformation.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetTickCount() -> u32;
        fn GetLocalTime(st: *mut SystemTime);
    }

    pub(super) fn probe(_p: &OsProbe) -> SystemState {
        let mut st = SystemState::default();
        let mut ps = SYSTEM_POWER_STATUS::default();
        // SAFETY: `ps` is a valid, writable SYSTEM_POWER_STATUS.
        if unsafe { GetSystemPowerStatus(&mut ps) }.is_ok() {
            let (power, permille, low) = decode_power(&ps);
            st.power = power;
            st.battery_permille = permille;
            st.low_battery = low;
        } else {
            st.power = PowerSource::Unknown;
        }
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `lii` is a valid LASTINPUTINFO with cbSize set.
        if unsafe { GetLastInputInfo(&mut lii) }.as_bool() {
            let now = GetTickCount();
            st.idle_secs = Some(u64::from(now.wrapping_sub(lii.dwTime)) / 1000);
        }
        let mut t = SystemTime::default();
        // SAFETY: `t` is a valid, writable SYSTEMTIME-shaped struct.
        unsafe { GetLocalTime(&mut t) };
        if t.hour < 24 {
            st.local_hour = Some(t.hour as u8);
        }
        // Windows has no simple public temperature API (BUILD-PLAN M7).
        st.thermal = ThermalState::Unknown;
        // SAFETY: no arguments; returns a value.
        if let Ok(q) = unsafe { SHQueryUserNotificationState() } {
            st.full_screen =
                q == QUNS_BUSY || q == QUNS_RUNNING_D3D_FULL_SCREEN || q == QUNS_PRESENTATION_MODE;
        }
        st
    }

    /// `GetSystemPowerStatus` fields to power source, level and the low flag.
    pub(super) fn decode_power(ps: &SYSTEM_POWER_STATUS) -> (PowerSource, Option<u16>, bool) {
        const NO_BATTERY: u8 = 128;
        const LOW: u8 = 2;
        const CRITICAL: u8 = 4;
        let power = match ps.ACLineStatus {
            1 => PowerSource::Mains,
            0 => PowerSource::Battery,
            _ if ps.BatteryFlag & NO_BATTERY != 0 => PowerSource::Mains,
            _ => PowerSource::Unknown,
        };
        let has_battery = ps.BatteryFlag != 255 && ps.BatteryFlag & NO_BATTERY == 0;
        let permille = (has_battery && ps.BatteryLifePercent <= 100)
            .then(|| u16::from(ps.BatteryLifePercent) * 10);
        let low = has_battery && ps.BatteryFlag & (LOW | CRITICAL) != 0;
        (power, permille, low)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn power_status_decodes() {
            let mut ps = SYSTEM_POWER_STATUS {
                ACLineStatus: 0,
                BatteryFlag: 2,
                BatteryLifePercent: 15,
                ..Default::default()
            };
            assert_eq!(decode_power(&ps), (PowerSource::Battery, Some(150), true));
            ps.ACLineStatus = 1;
            ps.BatteryFlag = 128;
            ps.BatteryLifePercent = 255;
            assert_eq!(decode_power(&ps), (PowerSource::Mains, None, false));
        }

        /// The real probe answers on this PC without failing.
        #[test]
        fn the_real_probe_runs() {
            let s = OsProbe::new().probe();
            assert!(s.local_hour.is_some_and(|h| h < 24));
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::time::{Duration, Instant};

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        /// -2.0: on external power; -1.0: on battery, still estimating; else
        /// seconds left on battery.
        safe fn IOPSGetTimeRemainingEstimate() -> f64;
        /// 1: none, 2: early warning, 3: final warning.
        safe fn IOPSGetBatteryWarningLevel() -> i32;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        /// Seconds since the last input event of `event_type` in `source`.
        safe fn CGEventSourceSecondsSinceLastEventType(source: i32, event_type: u32) -> f64;
    }

    /// kCGEventSourceStateHIDSystemState: the HID system's idle time.
    const HID_SYSTEM_STATE: i32 = 1;
    /// kCGAnyInputEventType.
    const ANY_INPUT: u32 = !0;

    pub(super) fn probe(p: &OsProbe) -> SystemState {
        let mut st = SystemState::default();
        let t = IOPSGetTimeRemainingEstimate();
        st.power = if t == -2.0 {
            PowerSource::Mains
        } else if t.is_finite() && t >= -1.0 {
            PowerSource::Battery
        } else {
            PowerSource::Unknown
        };
        st.low_battery = IOPSGetBatteryWarningLevel() >= 2;
        st.battery_permille = battery_level(p);
        let idle = CGEventSourceSecondsSinceLastEventType(HID_SYSTEM_STATE, ANY_INPUT);
        if idle.is_finite() && idle >= 0.0 {
            st.idle_secs = Some(idle as u64);
        }
        st.local_hour = super::unix_local_hour();
        st.thermal = thermal();
        st
    }

    fn thermal() -> ThermalState {
        use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
        let s = NSProcessInfo::processInfo().thermalState();
        if s == NSProcessInfoThermalState::Nominal {
            ThermalState::Normal
        } else if s == NSProcessInfoThermalState::Fair {
            ThermalState::Warm
        } else if s == NSProcessInfoThermalState::Serious
            || s == NSProcessInfoThermalState::Critical
        {
            ThermalState::Hot
        } else {
            ThermalState::Unknown
        }
    }

    /// The battery level from `pmset -g batt`, asked at most every 30 s.
    fn battery_level(p: &OsProbe) -> Option<u16> {
        let mut cache = p.battery_cache.lock().ok()?;
        if let Some((at, v)) = *cache
            && at.elapsed() < Duration::from_secs(30)
        {
            return v;
        }
        let v = std::process::Command::new("/usr/bin/pmset")
            .args(["-g", "batt"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| super::parse_pmset_level(&String::from_utf8_lossy(&o.stdout)));
        *cache = Some((Instant::now(), v));
        v
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::*;

    pub(super) fn probe(_p: &OsProbe) -> SystemState {
        SystemState {
            power: PowerSource::Unknown,
            local_hour: super::unix_local_hour(),
            thermal: ThermalState::Unknown,
            ..SystemState::default()
        }
    }
}

#[cfg(unix)]
fn unix_local_hour() -> Option<u8> {
    // SAFETY: `time(NULL)` has no preconditions; `localtime_r` writes into `tm`,
    // a valid, zeroed struct we own.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        u8::try_from(tm.tm_hour).ok().filter(|h| *h < 24)
    }
}

/// The level in `pmset -g batt` output, for example
/// ` -InternalBattery-0 (id=4653155)\t85%; discharging; 4:12 remaining present: true`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_pmset_level(text: &str) -> Option<u16> {
    for line in text.lines() {
        if !line.contains("InternalBattery") {
            continue;
        }
        let pct = line.split('%').next()?;
        let digits: String = pct
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let v: u16 = digits.parse().ok()?;
        if v <= 100 {
            return Some(v * 10);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> OpenSettings {
        OpenSettings {
            open: true,
            conditions: OpenConditions {
                mains_only: false,
                ..OpenConditions::default()
            },
            ..OpenSettings::default()
        }
    }

    fn mains() -> SystemState {
        SystemState {
            power: PowerSource::Mains,
            idle_secs: Some(3600),
            local_hour: Some(12),
            ..SystemState::default()
        }
    }

    #[test]
    fn off_by_default_and_closed_when_off() {
        assert!(!OpenSettings::default().open);
        assert_eq!(evaluate(&OpenSettings::default(), &mains()), Gate::Closed);
        assert_eq!(evaluate(&open(), &mains()), Gate::Open);
    }

    #[test]
    fn mains_only_holds_back_on_battery() {
        let mut s = open();
        s.conditions.mains_only = true;
        let mut st = mains();
        st.power = PowerSource::Battery;
        st.battery_permille = Some(900);
        assert_eq!(evaluate(&s, &st), Gate::NotNow(ConditionMiss::OnBattery));
        s.conditions.mains_only = false;
        assert_eq!(evaluate(&s, &st), Gate::Open);
    }

    #[test]
    fn low_battery_pauses_even_without_mains_only() {
        let mut st = mains();
        st.power = PowerSource::Battery;
        st.battery_permille = Some(150);
        assert_eq!(evaluate(&open(), &st), Gate::Paused(SelfPause::LowBattery));
        st.battery_permille = Some(800);
        st.low_battery = true;
        assert_eq!(evaluate(&open(), &st), Gate::Paused(SelfPause::LowBattery));
        // On mains a low level does not pause (it is charging).
        st.power = PowerSource::Mains;
        assert_eq!(evaluate(&open(), &st), Gate::Open);
    }

    #[test]
    fn heat_pauses_and_full_screen_pauses_only_when_chosen() {
        let mut st = mains();
        st.thermal = ThermalState::Hot;
        assert_eq!(
            evaluate(&open(), &st),
            Gate::Paused(SelfPause::HighTemperature)
        );
        st.thermal = ThermalState::Warm;
        assert_eq!(evaluate(&open(), &st), Gate::Open);
        st.full_screen = true;
        assert_eq!(evaluate(&open(), &st), Gate::Open);
        let mut s = open();
        s.pause_on_full_screen = true;
        assert_eq!(evaluate(&s, &st), Gate::Paused(SelfPause::FullScreen));
    }

    #[test]
    fn idle_minutes_and_hours() {
        let mut s = open();
        s.conditions.idle_minutes = Some(10);
        let mut st = mains();
        st.idle_secs = Some(5 * 60);
        assert!(matches!(
            evaluate(&s, &st),
            Gate::NotNow(ConditionMiss::NotIdle { .. })
        ));
        st.idle_secs = Some(11 * 60);
        assert_eq!(evaluate(&s, &st), Gate::Open);
        st.idle_secs = None;
        assert!(
            !evaluate(&s, &st).is_open(),
            "unknown idle time does not count as idle"
        );
        s.conditions.idle_minutes = None;
        s.conditions.hours = Some((22, 6));
        st.local_hour = Some(23);
        assert_eq!(evaluate(&s, &st), Gate::Open);
        st.local_hour = Some(3);
        assert_eq!(evaluate(&s, &st), Gate::Open);
        st.local_hour = Some(12);
        assert!(matches!(
            evaluate(&s, &st),
            Gate::NotNow(ConditionMiss::OutsideHours { .. })
        ));
    }

    #[test]
    fn hours_ranges() {
        assert!(in_hours(9, 9, 17));
        assert!(!in_hours(17, 9, 17));
        assert!(in_hours(0, 22, 6));
        assert!(!in_hours(6, 22, 6));
        assert!(in_hours(5, 4, 4));
    }

    #[test]
    fn validation_sentences() {
        let mut c = OpenConditions::default();
        assert!(validate(&c).is_ok());
        c.max_ram_percent = 0;
        assert!(validate(&c).unwrap_err().ends_with('.'));
        c.max_ram_percent = 50;
        c.hours = Some((25, 1));
        assert!(validate(&c).is_err());
    }

    #[test]
    fn shares_of_the_machine() {
        let caps = CapabilityReport {
            threads: 16,
            ram_bytes: 32 << 30,
            gpus: vec![link_proto::GpuInfo {
                name: "RTX".into(),
                vram_bytes: 16 << 30,
                backend: link_proto::GpuBackend::Cuda,
                driver: "1".into(),
            }],
            ..CapabilityReport::default()
        };
        let c = OpenConditions {
            max_cpu_percent: 50,
            max_ram_percent: 25,
            max_gpu_percent: 50,
            ..OpenConditions::default()
        };
        let s = share_limits(&caps, &c);
        assert_eq!(s.threads, 8);
        assert_eq!(s.ram_bytes, 8 << 30);
        assert_eq!(s.vram_bytes, 8 << 30);
    }

    #[test]
    fn open_state_message_reports_a_pause() {
        let s = open();
        let m = open_state(&s, &Gate::Paused(SelfPause::LowBattery), "Omen");
        assert!(m.open);
        assert_eq!(m.paused.as_deref(), Some("Paused: Omen is on low battery."));
        assert_eq!(open_state(&s, &Gate::Open, "Omen").paused, None);
    }

    #[test]
    fn pmset_output_parses() {
        let out = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=4653155)\t85%; discharging; 4:12 remaining present: true\n";
        assert_eq!(parse_pmset_level(out), Some(850));
        assert_eq!(parse_pmset_level("Now drawing from 'AC Power'\n"), None);
    }
}
