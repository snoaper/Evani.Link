//! Every JSON shape of the local control API (BUILD-PLAN M4, `link/docs/API.md`).
//!
//! Rules for these types:
//! - Field names are `snake_case`; enum values are `snake_case` strings.
//! - Anything a person may read is in a field called `text` (or `message`,
//!   `question`, `reason_text`): a plain English sentence or label, made here so
//!   the CLI, the tray app and Evani.App all word things the same way.
//! - Requests (`*Request`, [`SettingsPatch`], [`NewJob`]) refuse unknown fields, so
//!   a typo never passes silently. Responses accept unknown fields, so an older
//!   client keeps working when a newer agent adds one.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ApiError;

/// Version of this API. Sent in [`Status::api_version`] and the `connected`
/// event. Raised only for a change that breaks existing clients.
pub const API_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// IDs
// ---------------------------------------------------------------------------

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

macro_rules! hex_id {
    ($(#[$doc:meta])* $name:ident, $len:expr, $what:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Number of hex characters in this ID.
            pub const LEN: usize = $len;

            /// Reads the ID (upper-case hex is accepted and lowered). A bad ID
            /// gives a plain `bad_request` error.
            pub fn parse(s: &str) -> Result<Self, ApiError> {
                let lower = s.trim().to_ascii_lowercase();
                if is_lower_hex(&lower, $len) {
                    Ok(Self(lower))
                } else {
                    Err(ApiError::bad_request(format!(
                        "That isn't a valid {}. It should be {} letters and digits (0-9, a-f).",
                        $what, $len
                    )))
                }
            }

            /// The ID as lower-case hex.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The raw bytes behind the hex.
            pub fn to_bytes(&self) -> [u8; $len / 2] {
                let mut out = [0u8; $len / 2];
                for (i, b) in out.iter_mut().enumerate() {
                    // Checked in `parse`: always two hex digits.
                    *b = u8::from_str_radix(&self.0[i * 2..i * 2 + 2], 16).unwrap_or(0);
                }
                out
            }

            /// Builds the ID from raw bytes.
            pub fn from_bytes(bytes: &[u8; $len / 2]) -> Self {
                Self(bytes.iter().map(|b| format!("{b:02x}")).collect())
            }
        }

        impl TryFrom<String> for $name {
            type Error = String;
            fn try_from(s: String) -> Result<Self, String> {
                Self::parse(&s).map_err(|e| e.message)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

hex_id!(
    /// A computer's device key (SPEC 2.1), 64 hex characters. Used as the ID of
    /// a paired computer in `/v1/peers/{id}`.
    DeviceId, 64, "computer ID"
);
hex_id!(
    /// A job ID (SPEC 5.6), 32 hex characters: `link_proto::JobId::hex()`.
    JobId, 32, "job ID"
);
hex_id!(
    /// A pairing attempt on this computer, 32 hex characters.
    PairingId, 32, "pairing ID"
);
hex_id!(
    /// An app message or app file ID (0.6.0), 32 hex characters, chosen by the app.
    AppId, 32, "message or file ID"
);
hex_id!(
    /// A SHA-256 checksum, 64 hex characters.
    Sha256Hex, 64, "SHA-256 checksum"
);

impl From<link_proto::JobId> for JobId {
    fn from(id: link_proto::JobId) -> Self {
        JobId::from_bytes(&id.0)
    }
}

impl From<&JobId> for link_proto::JobId {
    fn from(id: &JobId) -> Self {
        link_proto::JobId(id.to_bytes())
    }
}

impl From<link_proto::DeviceKey> for DeviceId {
    fn from(key: link_proto::DeviceKey) -> Self {
        DeviceId::from_bytes(&key)
    }
}

// ---------------------------------------------------------------------------
// Small shared shapes
// ---------------------------------------------------------------------------

/// A generic "done" answer, for routes that have nothing else to return.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub ok: bool,
    /// What happened, as a plain sentence.
    pub text: String,
}

impl Ack {
    pub fn new(text: impl Into<String>) -> Self {
        Ack {
            ok: true,
            text: text.into(),
        }
    }
}

/// A reason code with its plain sentence (job declines and failures).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    /// Machine-readable code, e.g. `not_open` (SPEC 4.4).
    pub code: String,
    /// The sentence for the person.
    pub message: String,
}

impl Reason {
    /// A decline reason of SPEC 4.4 with its sentence from `link-proto`.
    pub fn decline(reason: link_proto::DeclineReason, worker: &str) -> Self {
        Reason {
            code: reason.code().into(),
            message: reason.sentence(worker),
        }
    }

    /// A failure reason with the worker's message.
    pub fn failure(reason: link_proto::FailReason, message: impl Into<String>) -> Self {
        Reason {
            code: reason.code().into(),
            message: message.into(),
        }
    }
}

// ---------------------------------------------------------------------------
// GET /v1/status
// ---------------------------------------------------------------------------

/// `GET /v1/status`: this computer at a glance (BUILD-PLAN M4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub api_version: u32,
    pub agent_version: String,
    /// Which build this is: `build <short git commit>, <build date>`. The version alone
    /// can't tell two builds of the same version apart. Absent from older agents.
    #[serde(default)]
    pub build: String,
    pub device: ThisDevice,
    pub introductions: IntroductionsStatus,
    /// "Direct only" (SPEC 6.3). On by default.
    pub direct_only: bool,
    pub open: OpenStatus,
    pub premium: PremiumStatus,
    pub firewall: FirewallStatus,
    /// `true` while the person paused Evani.Link from the tray (`PUT /v1/paused`).
    pub paused: bool,
    /// Set when this computer refuses to run jobs for others, with the reason
    /// (for example: running as an administrator, BUILD-PLAN M3).
    pub jobs_refused: Option<String>,
    /// Set when the list of paired computers can't be read or trusted (damaged,
    /// changed outside Evani.Link, missing, locked): every computer is refused
    /// (`trust_list_unreadable`) until the person removes all pairings. The plain
    /// sentence to show (BUILD-PLAN M2 robustness 7).
    #[serde(default)]
    pub pairings_refused: Option<String>,
    /// Set when the link settings file can't be read or trusted (damaged, locked,
    /// or holding a value this version doesn't know): "Same network only" is on and
    /// the file is left as it is until the owner chooses Same network only or Over
    /// the internet again. The plain sentence to show. 0.6.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_refused: Option<String>,
    /// Paired computers, and how many of them are linked right now.
    pub peers_total: u32,
    pub peers_linked: u32,
    /// An active pairing or file transfer must finish before an automatic restart.
    #[serde(default)]
    pub update_busy: bool,
}

/// This computer's identity (SPEC 2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThisDevice {
    pub id: DeviceId,
    pub name: String,
    /// The short fingerprint shown next to the name (SPEC 2.1).
    pub fingerprint: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
}

/// Which introductions server is in use right now (SPEC 6.2, BUILD-PLAN M11a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntroductionsMode {
    /// The server built into this build (n0's public servers in test builds,
    /// Evani's own in release builds).
    BuiltIn,
    /// Servers the owner runs and entered in settings.
    Own,
    /// None at all: "Never use the signalling service" is on.
    Off,
}

/// The introductions setting as it is in effect (status view).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntroductionsStatus {
    pub mode: IntroductionsMode,
    /// The server addresses in use (empty when off).
    pub servers: Vec<String>,
    pub text: String,
}

impl IntroductionsStatus {
    pub fn new(mode: IntroductionsMode, servers: Vec<String>) -> Self {
        let text = match mode {
            IntroductionsMode::BuiltIn => {
                "Introductions: the built-in server helps your computers find each other. It \
                 carries hints only, never your files or jobs."
                    .to_string()
            }
            IntroductionsMode::Own => {
                "Introductions: your own server helps your computers find each other. It \
                 carries hints only, never your files or jobs."
                    .to_string()
            }
            IntroductionsMode::Off => {
                "Introductions: off. Your computers find each other only on the same network or \
                 at addresses they remember."
                    .to_string()
            }
        };
        IntroductionsStatus {
            mode,
            servers,
            text,
        }
    }
}

/// Premium state (SPEC 2.7, BUILD-PLAN M5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PremiumState {
    /// The preview build's stub: Premium is not checked at all.
    PreviewNotChecked,
    /// Not checked yet since the agent started.
    Checking,
    Active,
    Missing,
    Expired,
}

impl PremiumState {
    pub fn text(&self) -> &'static str {
        match self {
            PremiumState::PreviewNotChecked => "Preview: Premium not checked",
            PremiumState::Checking => "Premium: checking",
            PremiumState::Active => "Premium: active",
            PremiumState::Missing => {
                "Premium: not found. Pairing and new jobs need Evani Premium on both computers."
            }
            PremiumState::Expired => {
                "Premium: ended. Jobs already running finish; new jobs wait until it is renewed."
            }
        }
    }

    /// Whether pairing and "open to jobs" are allowed in this state (the
    /// preview stub passes, SPEC 2.7 and BUILD-PLAN M3).
    pub fn allows_jobs(&self) -> bool {
        matches!(self, PremiumState::PreviewNotChecked | PremiumState::Active)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PremiumStatus {
    pub state: PremiumState,
    pub text: String,
    /// When the Premium claim runs out (Unix seconds), if known.
    pub expires_unix: Option<u64>,
}

impl PremiumStatus {
    pub fn new(state: PremiumState, expires_unix: Option<u64>) -> Self {
        PremiumStatus {
            state,
            text: state.text().into(),
            expires_unix,
        }
    }
}

/// The firewall check (BUILD-PLAN 2.2, M3, M10's first-run card).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallState {
    /// The installer's rule allows this copy of Evani.Link.
    Ready,
    /// A rule made by Windows' own prompt or by hand allows this copy.
    AllowedByHand,
    /// A rule exists, but for another copy of the program.
    OtherCopy,
    /// A rule names this copy, but none covers the network Windows has the
    /// computer on now (for example a Private-only rule on a Public network).
    BlockedOnNetwork,
    /// No rule: the other computer may not reach this one.
    Missing,
    /// Not checked (the check failed).
    NotChecked,
    /// Nothing to set up on this system.
    NotNeeded,
}

impl FirewallState {
    pub fn text(&self) -> &'static str {
        match self {
            FirewallState::Ready => "Firewall: Evani.Link is allowed through the firewall.",
            FirewallState::AllowedByHand => {
                "Firewall: Evani.Link is allowed through the firewall (allowed by hand)."
            }
            FirewallState::OtherCopy => {
                "Firewall: the firewall allows a different copy of Evani.Link, not this one. \
                 Choose \"Fix firewall\" so your other computers can reach this one."
            }
            FirewallState::BlockedOnNetwork => {
                "Firewall: Evani.Link's firewall rule doesn't cover the network this computer is \
                 on. Windows may block new incoming connections."
            }
            FirewallState::Missing => {
                "Firewall: Evani.Link isn't set up in the firewall, so your other computers may \
                 not reach this one. Choose \"Fix firewall\" (one Yes click)."
            }
            FirewallState::NotChecked => "Firewall: not checked.",
            FirewallState::NotNeeded => "Firewall: nothing to set up on this computer.",
        }
    }

    /// Whether the "Fix firewall" button should show.
    pub fn fix_available(&self) -> bool {
        matches!(
            self,
            FirewallState::OtherCopy | FirewallState::BlockedOnNetwork | FirewallState::Missing
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallStatus {
    pub state: FirewallState,
    pub text: String,
    pub fix_available: bool,
    /// The profiles ("Public", "Private", "Domain") of the networks this computer is
    /// on now; empty when Windows couldn't say. Lets the window show "your network is
    /// set to Public".
    #[serde(default)]
    pub active_networks: Vec<String>,
    /// The profiles Evani.Link's firewall rules cover; empty when there is no rule.
    #[serde(default)]
    pub covered_networks: Vec<String>,
}

impl FirewallStatus {
    pub fn new(state: FirewallState) -> Self {
        FirewallStatus {
            state,
            text: state.text().into(),
            fix_available: state.fix_available(),
            active_networks: Vec::new(),
            covered_networks: Vec::new(),
        }
    }

    /// The status with the network profiles behind it. When the state is
    /// [`FirewallState::BlockedOnNetwork`] the text names both, for example "your
    /// network is set to Public, but Evani.Link's firewall rule covers only Private".
    pub fn with_networks(
        state: FirewallState,
        active_networks: Vec<String>,
        covered_networks: Vec<String>,
    ) -> Self {
        let mut s = FirewallStatus::new(state);
        if state == FirewallState::BlockedOnNetwork && !active_networks.is_empty() {
            s.text = format!(
                "Firewall: your network is set to {}, but Evani.Link's firewall rule covers only {}, \
                 so Windows may block new incoming connections. \
                 On a trusted network, choose \"Fix firewall\" to allow local connections (only \
                 computers on your local network will be let in).",
                join_words(&active_networks),
                if covered_networks.is_empty() {
                    "no network".to_string()
                } else {
                    join_words(&covered_networks)
                }
            );
        }
        s.active_networks = active_networks;
        s.covered_networks = covered_networks;
        s
    }
}

/// "Private", "Private and Public", "Private, Public and Domain".
fn join_words(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

// ---------------------------------------------------------------------------
// Open to jobs (SPEC 4.1)
// ---------------------------------------------------------------------------

/// `PUT /v1/open` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenRequest {
    pub open: bool,
    /// New conditions; left out, the saved ones stay.
    #[serde(default)]
    pub conditions: Option<OpenConditions>,
}

/// Allowed hours, local time. `end` may be before `start` (overnight).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HoursWindow {
    pub start: u8,
    pub end: u8,
}

/// The optional conditions of SPEC 4.1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenConditions {
    pub mains_only: bool,
    pub idle_minutes: Option<u32>,
    pub hours: Option<HoursWindow>,
    pub max_cpu_percent: u8,
    pub max_gpu_percent: u8,
    pub max_ram_percent: u8,
    pub max_disk_bytes: Option<u64>,
    pub ask_each_job: bool,
}

impl Default for OpenConditions {
    fn default() -> Self {
        link_proto::OpenConditions::default().into()
    }
}

impl OpenConditions {
    /// Checks the values are in range; a plain `bad_request` otherwise.
    pub fn validate(&self) -> Result<(), ApiError> {
        for (name, v) in [
            ("processor", self.max_cpu_percent),
            ("graphics", self.max_gpu_percent),
            ("memory", self.max_ram_percent),
        ] {
            if v == 0 || v > 100 {
                return Err(ApiError::bad_request(format!(
                    "The largest {name} share must be between 1 and 100 percent."
                )));
            }
        }
        if let Some(h) = self.hours
            && (h.start > 23 || h.end > 23)
        {
            return Err(ApiError::bad_request(
                "Allowed hours must be between 0 and 23.",
            ));
        }
        if let Some(m) = self.idle_minutes
            && m > 24 * 60
        {
            return Err(ApiError::bad_request(
                "Idle minutes must be at most 1440 (one day).",
            ));
        }
        Ok(())
    }
}

impl From<link_proto::OpenConditions> for OpenConditions {
    fn from(c: link_proto::OpenConditions) -> Self {
        OpenConditions {
            mains_only: c.mains_only,
            idle_minutes: c.idle_minutes,
            hours: c.hours.map(|(start, end)| HoursWindow { start, end }),
            max_cpu_percent: c.max_cpu_percent,
            max_gpu_percent: c.max_gpu_percent,
            max_ram_percent: c.max_ram_percent,
            max_disk_bytes: c.max_disk_bytes,
            ask_each_job: c.ask_each_job,
        }
    }
}

impl From<OpenConditions> for link_proto::OpenConditions {
    fn from(c: OpenConditions) -> Self {
        link_proto::OpenConditions {
            mains_only: c.mains_only,
            idle_minutes: c.idle_minutes,
            hours: c.hours.map(|h| (h.start, h.end)),
            max_cpu_percent: c.max_cpu_percent,
            max_gpu_percent: c.max_gpu_percent,
            max_ram_percent: c.max_ram_percent,
            max_disk_bytes: c.max_disk_bytes,
            ask_each_job: c.ask_each_job,
        }
    }
}

/// This computer's open-to-jobs state (SPEC 4.1). `text` is the tray's status line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenStatus {
    pub open: bool,
    pub conditions: OpenConditions,
    /// Set while being open is paused by itself (low battery, heat, full screen).
    pub paused: Option<String>,
    /// Names of the computers this one is running a job for right now.
    pub running_for: Vec<String>,
    pub text: String,
}

impl OpenStatus {
    pub fn new(
        open: bool,
        conditions: OpenConditions,
        paused: Option<String>,
        running_for: Vec<String>,
    ) -> Self {
        let text = if !running_for.is_empty() {
            format!("Running a job for {}", running_for.join(", "))
        } else if !open {
            "Closed to jobs".to_string()
        } else if let Some(p) = &paused {
            format!("Open to jobs, paused: {p}")
        } else {
            "Open to jobs".to_string()
        };
        OpenStatus {
            open,
            conditions,
            paused,
            running_for,
            text,
        }
    }
}

// ---------------------------------------------------------------------------
// Peers (SPEC 1.5, 6.2, 6.3)
// ---------------------------------------------------------------------------

/// The state of the link to one paired computer (SPEC 3.1, BUILD-PLAN M2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Connecting,
    Authenticating,
    CheckingVersion,
    CheckingPremium,
    Ready,
    UpdateNeeded,
    PremiumNeeded,
    Reconnecting,
    WaitingForDirect,
    Asleep,
    Offline,
}

impl LinkState {
    pub fn text(&self) -> &'static str {
        match self {
            LinkState::Connecting => "Connecting",
            LinkState::Authenticating => "Checking it is your computer",
            LinkState::CheckingVersion => "Checking versions",
            LinkState::CheckingPremium => "Checking Premium",
            LinkState::Ready => "Linked",
            LinkState::UpdateNeeded => "Update needed",
            LinkState::PremiumNeeded => "Premium needed",
            LinkState::Reconnecting => "Reconnecting",
            LinkState::WaitingForDirect => "Waiting for a direct path",
            LinkState::Asleep => "Asleep",
            LinkState::Offline => "Offline",
        }
    }

    /// Whether the link is up and jobs may flow.
    pub fn is_linked(&self) -> bool {
        matches!(self, LinkState::Ready)
    }
}

/// The path status shown for every paired computer at all times (SPEC 1.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    DirectSameNetwork,
    DirectInternet,
    /// Both ends on this computer (two settings folders; tests and M10 check 3).
    DirectThisComputer,
    RelayedOwn,
    WaitingForDirect,
    AsleepOffline,
}

impl PathKind {
    /// The exact words of SPEC 1.5.
    pub fn text(&self) -> &'static str {
        match self {
            PathKind::DirectSameNetwork => "Direct, same network",
            PathKind::DirectInternet => "Direct, internet",
            PathKind::DirectThisComputer => "Direct, this computer",
            PathKind::RelayedOwn => "Relayed (your relay)",
            PathKind::WaitingForDirect => "Waiting for a direct path",
            PathKind::AsleepOffline => "Asleep / offline",
        }
    }

    pub fn is_direct(&self) -> bool {
        matches!(
            self,
            PathKind::DirectSameNetwork | PathKind::DirectInternet | PathKind::DirectThisComputer
        )
    }

    pub const ALL: [PathKind; 6] = [
        PathKind::DirectSameNetwork,
        PathKind::DirectInternet,
        PathKind::DirectThisComputer,
        PathKind::RelayedOwn,
        PathKind::WaitingForDirect,
        PathKind::AsleepOffline,
    ];
}

/// Why there is no direct path yet (SPEC 6.3 and 8, BUILD-PLAN M11a check 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// Still trying; nothing found to blame yet.
    StillTrying,
    /// Both sides are behind routers that block direct connections.
    BlockedByRouters,
    /// The introductions server can't be reached and the other computer isn't local.
    IntroductionsUnreachable,
    /// "Never use the signalling service" is on and the other computer isn't local.
    IntroductionsOff,
    /// The introductions server turned this computer away.
    IntroductionsRefused,
    /// This computer's firewall may be blocking Evani.Link.
    Firewall,
    /// "Same network only" (0.6.1): the other computer is not on this network, or
    /// it has "Same network only" on and this one is not on its network.
    NotOnThisNetwork,
}

impl WaitReason {
    /// The plain sentence, with the other computer's name.
    pub fn sentence(&self, peer: &str) -> String {
        match self {
            WaitReason::StillTrying => format!("Still looking for a direct path to {peer}."),
            WaitReason::BlockedByRouters => format!(
                "Can't reach {peer} directly. Both computers are behind routers that block direct \
                 connections."
            ),
            WaitReason::IntroductionsUnreachable => format!(
                "The introductions server can't be reached, and {peer} is not on this network."
            ),
            WaitReason::IntroductionsOff => format!(
                "\"Never use the signalling service\" is on, and {peer} is not on this network."
            ),
            WaitReason::IntroductionsRefused => {
                "The introductions server turned this computer away.".to_string()
            }
            WaitReason::Firewall => {
                "This computer's firewall may be blocking Evani.Link.".to_string()
            }
            WaitReason::NotOnThisNetwork => {
                "Same network only: the other PC is not on this network.".to_string()
            }
        }
    }

    /// What to try, most useful first (SPEC 6.3).
    pub fn what_to_try(&self) -> Vec<String> {
        let common = [
            "Put both computers on the same network.",
            "Turn on IPv6 on your router.",
            "Turn on UPnP on your router, or forward one UDP port to this computer.",
            "Try another network.",
            "As a last resort, turn off \"Direct only\" and use your own relay.",
        ];
        if *self == WaitReason::NotOnThisNetwork {
            // Nothing about routers or relays: they are switched off on purpose.
            return vec![
                "Put both PCs on the same network.".to_string(),
                "Or choose \"Over the internet\" in Settings on both PCs.".to_string(),
            ];
        }
        let first: &[&str] = match self {
            WaitReason::NotOnThisNetwork => &[],
            WaitReason::Firewall => &["Choose \"Fix firewall\" on this computer."],
            WaitReason::IntroductionsOff => {
                &["Turn off \"Never use the signalling service\" in Settings."]
            }
            WaitReason::IntroductionsUnreachable => {
                &["Check this computer is online, then wait a minute."]
            }
            WaitReason::IntroductionsRefused => {
                &["Check Evani Premium is active on this computer."]
            }
            WaitReason::StillTrying | WaitReason::BlockedByRouters => &[],
        };
        first
            .iter()
            .chain(common.iter())
            .map(|s| s.to_string())
            .collect()
    }
}

/// A peer's path status: the SPEC 1.5 words plus, while waiting, the reason and
/// what to try (SPEC 6.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathStatus {
    pub kind: PathKind,
    pub text: String,
    pub reason: Option<WaitReason>,
    pub reason_text: Option<String>,
    pub what_to_try: Vec<String>,
}

impl PathStatus {
    /// A path with no reason attached (direct, relayed, asleep or offline).
    pub fn new(kind: PathKind) -> Self {
        PathStatus {
            kind,
            text: kind.text().into(),
            reason: None,
            reason_text: None,
            what_to_try: Vec::new(),
        }
    }

    /// "Waiting for a direct path", with the reason and what to try.
    pub fn waiting(reason: WaitReason, peer_name: &str) -> Self {
        PathStatus {
            kind: PathKind::WaitingForDirect,
            text: PathKind::WaitingForDirect.text().into(),
            reason: Some(reason),
            reason_text: Some(reason.sentence(peer_name)),
            what_to_try: reason.what_to_try(),
        }
    }

    /// "Asleep / offline", with the sentence of SPEC 6.3.
    pub fn asleep(peer_name: &str) -> Self {
        PathStatus {
            reason_text: Some(format!("{peer_name} is asleep or offline.")),
            ..PathStatus::new(PathKind::AsleepOffline)
        }
    }
}

/// The signalling flag (SPEC 6.2: "Signalling: hints only" / "Signalling: not used").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignallingFlag {
    /// Whether the introductions server helped set up the current connection.
    pub used: bool,
    pub text: String,
    /// The one-line explanation shown with it.
    pub explanation: String,
}

impl SignallingFlag {
    pub fn new(used: bool) -> Self {
        if used {
            SignallingFlag {
                used,
                text: "Signalling: hints only".into(),
                explanation: "The introductions server only helped the two computers find each \
                              other. Nothing else went through it."
                    .into(),
            }
        } else {
            SignallingFlag {
                used,
                text: "Signalling: not used".into(),
                explanation: "The two computers found each other without any outside server."
                    .into(),
            }
        }
    }
}

/// The other computer's open-to-jobs state, as it reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerOpen {
    pub open: bool,
    pub text: String,
}

impl PeerOpen {
    pub fn new(open: bool, paused: Option<&str>) -> Self {
        let text = match (open, paused) {
            (false, _) => "Closed to jobs".to_string(),
            (true, Some(p)) => format!("Open to jobs, paused: {p}"),
            (true, None) => "Open to jobs".to_string(),
        };
        PeerOpen { open, text }
    }
}

/// A graphics card in a resources summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuSummary {
    pub name: String,
    /// `cuda`, `metal` or `other`.
    pub backend: String,
    pub vram_bytes: u64,
    pub vram_free_bytes: Option<u64>,
}

/// What a paired computer has free right now (SPEC 4.2 and 4.3, summarised).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourcesSummary {
    pub cpu_free_percent: u8,
    pub cores: u32,
    pub ram_total_bytes: u64,
    pub ram_free_bytes: u64,
    pub gpus: Vec<GpuSummary>,
    pub disk_free_bytes: u64,
    /// `mains`, `battery` or `unknown`.
    pub power: String,
    pub battery_percent: Option<u8>,
    pub jobs_running: u32,
    pub jobs_queued: u32,
    pub text: String,
}

fn gb(bytes: u64) -> String {
    let g = bytes as f64 / 1_000_000_000.0;
    if g >= 10.0 {
        format!("{g:.0} GB")
    } else {
        format!("{g:.1} GB")
    }
}

impl ResourcesSummary {
    /// Summarises the two reports a peer sends on the link (SPEC 4.2, 4.3).
    pub fn from_reports(
        caps: &link_proto::CapabilityReport,
        res: &link_proto::ResourceReport,
    ) -> Self {
        let power = match res.power {
            link_proto::PowerSource::Mains => "mains",
            link_proto::PowerSource::Battery => "battery",
            link_proto::PowerSource::Unknown => "unknown",
        };
        let gpus: Vec<GpuSummary> = caps
            .gpus
            .iter()
            .enumerate()
            .map(|(i, g)| GpuSummary {
                name: g.name.clone(),
                backend: match g.backend {
                    link_proto::GpuBackend::Cuda => "cuda",
                    link_proto::GpuBackend::Metal => "metal",
                    link_proto::GpuBackend::Other => "other",
                }
                .into(),
                vram_bytes: g.vram_bytes,
                // The live report carries one figure, for the first card.
                vram_free_bytes: if i == 0 {
                    res.gpu_free_vram_bytes
                } else {
                    None
                },
            })
            .collect();
        let cpu_free_percent = (res.cpu_free_permille.min(1000) / 10) as u8;
        let mut parts = vec![
            format!("Processor {cpu_free_percent}% free"),
            format!("{} memory free", gb(res.ram_free_bytes)),
        ];
        for g in &gpus {
            match g.vram_free_bytes {
                Some(f) => parts.push(format!("{} ({} free)", g.name, gb(f))),
                None => parts.push(g.name.clone()),
            }
        }
        parts.push(match res.power {
            link_proto::PowerSource::Battery => match res.battery_permille {
                Some(b) => format!("on battery ({}%)", b.min(1000) / 10),
                None => "on battery".to_string(),
            },
            link_proto::PowerSource::Mains => "plugged in".to_string(),
            link_proto::PowerSource::Unknown => "power source unknown".to_string(),
        });
        ResourcesSummary {
            cpu_free_percent,
            cores: caps.cores,
            ram_total_bytes: caps.ram_bytes,
            ram_free_bytes: res.ram_free_bytes,
            gpus,
            disk_free_bytes: res.disk_free_bytes,
            power: power.into(),
            battery_percent: res.battery_permille.map(|b| (b.min(1000) / 10) as u8),
            jobs_running: res.jobs_running,
            jobs_queued: res.jobs_queued,
            text: parts.join(", "),
        }
    }
}

/// Only the local, full-token setup interface may combine existing items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeychainSetup {
    Status,
    Combine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeychainMode {
    Unavailable,
    Separate,
    Single,
}

/// One paired computer (`GET /v1/peers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub id: DeviceId,
    pub name: String,
    pub fingerprint: String,
    pub os: String,
    pub link: LinkState,
    pub link_text: String,
    pub path: PathStatus,
    pub signalling: SignallingFlag,
    /// Its Evani.Link version, once the handshake told us.
    pub version: Option<String>,
    pub open: PeerOpen,
    pub resources: Option<ResourcesSummary>,
    pub last_seen_unix: Option<u64>,
    pub paired_unix: u64,
    /// While not linked: whole seconds until the next connection attempt
    /// (plan 1.1 robustness 2). The window counts down from `next_attempt_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_in_secs: Option<u64>,
    /// While not linked: when the next attempt starts, in milliseconds since
    /// 1970-01-01 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<u64>,
    /// Attempts made in the current outage (0 while linked).
    #[serde(default)]
    pub attempt: u32,
}

/// `GET /v1/peers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerList {
    pub peers: Vec<Peer>,
}

// ---------------------------------------------------------------------------
// Pairing (SPEC 2.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingRole {
    /// "Add my other computer": this computer shows the code.
    Offer,
    /// "Join my other computer": this computer typed the code.
    Join,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    /// Showing the code, waiting for the other computer to join.
    WaitingForOther,
    /// Looking for the other computer.
    Connecting,
    /// Checking the code, account and Premium on both sides (SPEC 2.2 step 4 and 5).
    Checking,
    /// "Pair with Omen 16?": waiting for this person to confirm.
    ConfirmNeeded,
    /// Confirmed here, waiting for the other computer's confirmation.
    WaitingForOtherConfirm,
    Paired,
    Failed,
    Cancelled,
    Expired,
}

impl PairingState {
    pub fn is_end(&self) -> bool {
        matches!(
            self,
            PairingState::Paired
                | PairingState::Failed
                | PairingState::Cancelled
                | PairingState::Expired
        )
    }
}

/// The other computer, once pairing knows who it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPeer {
    pub id: DeviceId,
    pub name: String,
    pub fingerprint: String,
    pub os: String,
}

/// One pairing attempt (`POST /v1/pairing/offer`, `GET /v1/pairing/{id}` ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingSession {
    pub id: PairingId,
    pub role: PairingRole,
    pub state: PairingState,
    pub text: String,
    /// The one-time code (offer side only), e.g. `4-amber-kite`.
    pub code: Option<String>,
    /// The ticket, for pairing across networks (offer side only).
    pub ticket: Option<String>,
    /// When the code runs out (Unix seconds).
    pub expires_unix: u64,
    pub peer: Option<PairingPeer>,
    /// "Pair with Omen 16?" while `state` is `confirm_needed`.
    pub question: Option<String>,
    pub confirmed_here: bool,
    pub confirmed_there: bool,
    /// Why it failed, when `state` is `failed`.
    pub error: Option<Reason>,
}

impl PairingSession {
    /// The plain line for a state; `peer` is the other computer's name if known.
    pub fn state_text(state: PairingState, role: PairingRole, peer: Option<&str>) -> String {
        let other = peer.unwrap_or("your other computer");
        match (state, role) {
            (PairingState::WaitingForOther, PairingRole::Offer) => {
                "On your other computer, choose \"Join my other computer\" and type this code \
                 within 10 minutes."
                    .into()
            }
            (PairingState::WaitingForOther, PairingRole::Join) | (PairingState::Connecting, _) => {
                format!("Looking for {other}...")
            }
            (PairingState::Checking, _) => {
                "Checking the code, the account and Premium on both computers...".into()
            }
            (PairingState::ConfirmNeeded, _) => format!("Pair with {other}?"),
            (PairingState::WaitingForOtherConfirm, _) => {
                format!("Waiting for you to confirm on {other}.")
            }
            (PairingState::Paired, _) => format!("Paired with {other}."),
            (PairingState::Failed, _) => "Pairing didn't work. Start again with a new code.".into(),
            (PairingState::Cancelled, _) => "Pairing was cancelled.".into(),
            (PairingState::Expired, _) => {
                "The code ran out after 10 minutes. Start again with a new code.".into()
            }
        }
    }
}

/// `POST /v1/pairing/join` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinRequest {
    /// The code shown on the other computer, e.g. `4-amber-kite`.
    pub code: String,
    /// The ticket, only when the two computers are not on the same network.
    #[serde(default)]
    pub ticket: Option<String>,
}

impl JoinRequest {
    pub fn validate(&self) -> Result<(), ApiError> {
        let code = self.code.trim();
        if code.is_empty() || code.len() > 64 || code.chars().any(char::is_control) {
            return Err(ApiError::bad_request(
                "Type the code shown on your other computer, for example 4-amber-kite.",
            ));
        }
        if let Some(t) = &self.ticket
            && (t.len() > 8192 || t.chars().any(char::is_control))
        {
            return Err(ApiError::bad_request(
                "That ticket isn't valid. Copy it again from your other computer.",
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Which introductions server to use when signalling is allowed (BUILD-PLAN M11a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntroductionsChoice {
    BuiltIn,
    Own,
}

/// Where links may run (0.6.1): the Settings choice "Same network only" or "Over
/// the internet".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkScope {
    /// "Same network only": links, pairing and screen views only between computers
    /// on this computer's own network. Relays, internet paths, introductions and
    /// the internet screen view are refused on both sides. The default (0.6.2):
    /// public internet linking stays off until the owner chooses it.
    #[default]
    Local,
    /// "Over the internet" (and the home network): only on the owner's choice.
    Internet,
}

/// The settings version 0.6.2 saves (`settings_version`): its `link_scope` is the
/// owner's own. A file without it is from an earlier version, when `internet` was
/// the default (the agent moves it once; link-core `scope::saved_scope`).
pub const SETTINGS_VERSION: u32 = 2;

impl LinkScope {
    pub fn name(self) -> &'static str {
        match self {
            LinkScope::Local => "local",
            LinkScope::Internet => "internet",
        }
    }

    /// The Settings words.
    pub fn words(self) -> &'static str {
        match self {
            LinkScope::Local => "Same network only",
            LinkScope::Internet => "Over the internet",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntroductionsSetting {
    pub choice: IntroductionsChoice,
    /// The owner's servers, tried in order (only with `own`).
    #[serde(default)]
    pub servers: Vec<String>,
}

/// `GET /v1/settings` (BUILD-PLAN M4, M10's Settings screen).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub introductions: IntroductionsSetting,
    /// "Direct only" (SPEC 6.3). On by default.
    pub direct_only: bool,
    /// The owner's own relay, used only when "Direct only" is off (SPEC 6.3).
    pub own_relay_url: Option<String>,
    /// "Never use the signalling service" (SPEC 6.2).
    pub never_use_signalling: bool,
    /// "Ask me before my other computer updates this one" (SPEC 3.4, D9: off).
    pub ask_before_peer_update: bool,
    /// Days a result waits to be collected (SPEC 5.4: 7).
    pub retention_days: u32,
    /// Largest size of the transfer cache.
    pub cache_cap_bytes: u64,
    /// Transfer speed limit, or `None` for no limit (SPEC 6.4 "Courtesy").
    pub speed_limit_bytes_per_sec: Option<u64>,
    /// Keep this computer awake while it runs a job on mains power (BUILD-PLAN M3).
    pub keep_awake_for_jobs: bool,
    /// "Use only this network adapter" (robustness 4): an adapter name from
    /// `GET /v1/adapters`, or `None` for any (the default).
    #[serde(default)]
    pub bind_adapter: Option<String>,
    /// The log level (robustness 9). `debug` returns to `normal` by itself.
    #[serde(default)]
    pub log_level: LogLevel,
    /// While `debug`: when it returns to `normal`, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_level_until_unix: Option<u64>,
    /// "Same network only" (`local`, the default since 0.6.2) or "Over the internet"
    /// (`internet`). 0.6.1. The agent reads it fail closed (link-core
    /// `scope::saved_scope`): a file it can't use is `local`.
    #[serde(default)]
    pub link_scope: LinkScope,
    /// [`SETTINGS_VERSION`] when saved by 0.6.2 or later; absent (0) in older files.
    /// Not changeable through `PUT /v1/settings`. 0.6.2.
    #[serde(default)]
    pub settings_version: u32,
}

/// How much the agent writes to its log (robustness 9).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    #[default]
    Normal,
    /// Detailed, for 1 hour; secrets stay masked.
    Debug,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            introductions: IntroductionsSetting {
                choice: IntroductionsChoice::BuiltIn,
                servers: Vec::new(),
            },
            direct_only: true,
            own_relay_url: None,
            never_use_signalling: false,
            ask_before_peer_update: false,
            retention_days: 7,
            cache_cap_bytes: 20_000_000_000,
            speed_limit_bytes_per_sec: None,
            keep_awake_for_jobs: true,
            bind_adapter: None,
            log_level: LogLevel::Normal,
            log_level_until_unix: None,
            link_scope: LinkScope::Local,
            settings_version: SETTINGS_VERSION,
        }
    }
}

impl Settings {
    /// The introductions status these settings give.
    pub fn introductions_status(&self, built_in_servers: &[String]) -> IntroductionsStatus {
        if self.never_use_signalling || self.link_scope == LinkScope::Local {
            IntroductionsStatus::new(IntroductionsMode::Off, Vec::new())
        } else {
            match self.introductions.choice {
                IntroductionsChoice::BuiltIn => {
                    IntroductionsStatus::new(IntroductionsMode::BuiltIn, built_in_servers.to_vec())
                }
                IntroductionsChoice::Own => IntroductionsStatus::new(
                    IntroductionsMode::Own,
                    self.introductions.servers.clone(),
                ),
            }
        }
    }
}

/// `PUT /v1/settings` body: only the fields to change. `own_relay_url: ""`
/// clears the relay; `speed_limit_bytes_per_sec: 0` removes the limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub introductions: Option<IntroductionsSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub never_use_signalling: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_before_peer_update: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_cap_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_limit_bytes_per_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_awake_for_jobs: Option<bool>,
    /// An adapter name, or `""` for any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_level: Option<LogLevel>,
    /// `local` ("Same network only") or `internet` ("Over the internet").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_scope: Option<LinkScope>,
}

fn check_server_url(url: &str, what: &str) -> Result<(), ApiError> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    let ok = (lower.starts_with("https://") || lower.starts_with("http://"))
        && u.len() <= 2048
        && u.len() > "https://".len()
        && !u.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "{u:?} isn't a valid {what} address. It should start with https://."
        )))
    }
}

impl SettingsPatch {
    /// Checks every value given; a plain `bad_request` otherwise.
    pub fn validate(&self) -> Result<(), ApiError> {
        if let Some(i) = &self.introductions {
            if i.choice == IntroductionsChoice::Own && i.servers.is_empty() {
                return Err(ApiError::bad_request(
                    "Enter the address of at least one introductions server you run.",
                ));
            }
            if i.servers.len() > 8 {
                return Err(ApiError::bad_request(
                    "Enter at most 8 introductions servers.",
                ));
            }
            for s in &i.servers {
                check_server_url(s, "introductions server")?;
            }
        }
        if let Some(r) = &self.own_relay_url
            && !r.trim().is_empty()
        {
            check_server_url(r, "relay")?;
        }
        if let Some(a) = &self.bind_adapter
            && (a.len() > 256 || a.chars().any(char::is_control))
        {
            return Err(ApiError::bad_request(
                "That isn't the name of a network adapter on this computer.",
            ));
        }
        if let Some(d) = self.retention_days
            && !(1..=365).contains(&d)
        {
            return Err(ApiError::bad_request(
                "Keep results for between 1 and 365 days.",
            ));
        }
        Ok(())
    }

    /// Applies the patch (after [`SettingsPatch::validate`]).
    pub fn apply_to(&self, s: &mut Settings) {
        if let Some(i) = &self.introductions {
            s.introductions = IntroductionsSetting {
                choice: i.choice,
                servers: i.servers.iter().map(|x| x.trim().to_string()).collect(),
            };
        }
        if let Some(v) = self.direct_only {
            s.direct_only = v;
        }
        if let Some(r) = &self.own_relay_url {
            let r = r.trim();
            s.own_relay_url = (!r.is_empty()).then(|| r.to_string());
        }
        if let Some(v) = self.never_use_signalling {
            s.never_use_signalling = v;
        }
        if let Some(v) = self.ask_before_peer_update {
            s.ask_before_peer_update = v;
        }
        if let Some(v) = self.retention_days {
            s.retention_days = v;
        }
        if let Some(v) = self.cache_cap_bytes {
            s.cache_cap_bytes = v;
        }
        if let Some(v) = self.speed_limit_bytes_per_sec {
            s.speed_limit_bytes_per_sec = (v > 0).then_some(v);
        }
        if let Some(v) = self.keep_awake_for_jobs {
            s.keep_awake_for_jobs = v;
        }
        if let Some(a) = &self.bind_adapter {
            let a = a.trim();
            s.bind_adapter = (!a.is_empty()).then(|| a.to_string());
        }
        if let Some(v) = self.link_scope {
            s.link_scope = v;
        }
        if let Some(l) = self.log_level {
            s.log_level = l;
            if l == LogLevel::Normal {
                s.log_level_until_unix = None;
            }
        }
    }

    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == SettingsPatch::default()
    }
}

/// `PUT /v1/paused` body (the tray's "Pause Evani.Link").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseRequest {
    pub paused: bool,
}

/// `PUT /v1/paused` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseState {
    pub paused: bool,
    pub text: String,
}

impl PauseState {
    pub fn new(paused: bool) -> Self {
        PauseState {
            paused,
            text: if paused {
                "Evani.Link is paused. Your computers stay paired; links and jobs wait.".into()
            } else {
                "Evani.Link is running.".into()
            },
        }
    }
}

/// `POST /v1/cache/clear` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheCleared {
    pub freed_bytes: u64,
    pub text: String,
}

impl CacheCleared {
    pub fn new(freed_bytes: u64) -> Self {
        CacheCleared {
            freed_bytes,
            text: format!("Cleared the cache ({} freed).", gb(freed_bytes)),
        }
    }
}

// ---------------------------------------------------------------------------
// Jobs (SPEC 4.4, 5)
// ---------------------------------------------------------------------------

/// SPEC 5.6: each computer keeps two lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobDirection {
    /// Jobs I sent.
    Sent,
    /// Jobs I am running for my other computers.
    RunningForOther,
}

/// SPEC 5.1 job states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Offered,
    Queued,
    Accepted,
    Sending,
    Running,
    Returning,
    Done,
    Declined,
    Cancelled,
    Failed,
    Paused,
}

impl JobState {
    pub fn is_end(&self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Declined | JobState::Cancelled | JobState::Failed
        )
    }

    /// May be re-offered or retried (SPEC 5.1: declined, failed; and cancelled).
    pub fn can_retry(&self) -> bool {
        matches!(
            self,
            JobState::Declined | JobState::Failed | JobState::Cancelled
        )
    }

    /// The plain line for a job in this state. `peer` is the other computer.
    pub fn text(&self, direction: JobDirection, peer: Option<&str>) -> String {
        let p = peer.unwrap_or("your other computer");
        match (self, direction) {
            (JobState::Offered, JobDirection::Sent) => format!("Offered to {p}"),
            (JobState::Offered, JobDirection::RunningForOther) => format!("Offered by {p}"),
            (JobState::Queued, _) => "Queued".into(),
            (JobState::Accepted, _) => "Accepted".into(),
            (JobState::Sending, JobDirection::Sent) => format!("Sending files to {p}"),
            (JobState::Sending, JobDirection::RunningForOther) => {
                format!("Receiving files from {p}")
            }
            (JobState::Running, JobDirection::Sent) => format!("Running on {p}"),
            (JobState::Running, JobDirection::RunningForOther) => format!("Running for {p}"),
            (JobState::Returning, _) => "Sending the result back".into(),
            (JobState::Done, _) => "Done".into(),
            (JobState::Declined, _) => format!("Declined by {p}"),
            (JobState::Cancelled, _) => "Cancelled".into(),
            (JobState::Failed, _) => "Failed".into(),
            (JobState::Paused, _) => "Paused".into(),
        }
    }
}

impl From<link_proto::JobState> for JobState {
    fn from(s: link_proto::JobState) -> Self {
        match s {
            link_proto::JobState::Offered => JobState::Offered,
            link_proto::JobState::Queued => JobState::Queued,
            link_proto::JobState::Accepted => JobState::Accepted,
            link_proto::JobState::Sending => JobState::Sending,
            link_proto::JobState::Running => JobState::Running,
            link_proto::JobState::Returning => JobState::Returning,
            link_proto::JobState::Done => JobState::Done,
            link_proto::JobState::Declined => JobState::Declined,
            link_proto::JobState::Cancelled => JobState::Cancelled,
            link_proto::JobState::Failed => JobState::Failed,
            link_proto::JobState::Paused => JobState::Paused,
        }
    }
}

/// The other computer of a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPeer {
    pub id: DeviceId,
    pub name: String,
}

/// Where the parts of a split job ran (SPEC 10.5, M10 "per computer for split jobs").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPart {
    pub peer: JobPeer,
    pub parts_total: u32,
    pub parts_done: u32,
    pub state: JobState,
}

/// Who cancelled a job, and why (SPEC 5.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cancellation {
    /// `requester` or `worker`.
    pub by: String,
    pub reason: String,
}

/// One job, in either list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: JobId,
    pub direction: JobDirection,
    pub job_type: String,
    pub title: String,
    /// The other computer: where it runs (sent) or who sent it (running for other).
    /// `None` while a sent job is still choosing where to run.
    pub peer: Option<JobPeer>,
    pub state: JobState,
    pub state_text: String,
    /// 0 to 1000, when known.
    pub progress_permille: Option<u16>,
    /// The latest progress note from the job.
    pub note: String,
    pub queue_position: Option<u32>,
    pub parts: Vec<JobPart>,
    pub declined: Option<Reason>,
    pub failed: Option<Reason>,
    pub cancelled: Option<Cancellation>,
    /// The job used the owner's relay at some point (SPEC 6.3 flag).
    pub relayed: bool,
    pub created_unix: u64,
    pub updated_unix: u64,
    pub can_cancel: bool,
    pub can_retry: bool,
    /// Sent jobs that are done: the folder on this computer that holds the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_folder: Option<String>,
}

/// `GET /v1/jobs`: the two lists of SPEC 5.6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLists {
    pub sent: Vec<Job>,
    pub running_for_others: Vec<Job>,
}

/// A typed job parameter value (no command-line type, BUILD-PLAN M7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamValue {
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    /// A path relative to the job's input folder.
    InputPath(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobParam {
    pub name: String,
    pub value: ParamValue,
}

impl From<JobParam> for link_proto::Param {
    fn from(p: JobParam) -> Self {
        link_proto::Param {
            name: p.name,
            value: match p.value {
                ParamValue::Text(s) => link_proto::ParamValue::Text(s),
                ParamValue::Int(i) => link_proto::ParamValue::Int(i),
                ParamValue::Float(f) => link_proto::ParamValue::Float(f),
                ParamValue::Bool(b) => link_proto::ParamValue::Bool(b),
                ParamValue::InputPath(s) => link_proto::ParamValue::InputPath(s),
            },
        }
    }
}

/// `POST /v1/jobs` body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewJob {
    pub job_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub params: Vec<JobParam>,
    /// Input files or folders on this computer.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// "Run this on": a paired computer; left out, the mesh chooses (SPEC 10.4).
    #[serde(default)]
    pub run_on: Option<DeviceId>,
    /// Require a direct path for this job even if relaying is allowed (SPEC 6.3).
    #[serde(default)]
    pub direct_only: bool,
    /// How long the job may run, in seconds of run time (time paused or asleep
    /// doesn't count), 24 hours at most. Left out or 0: three times `expected_secs` plus five minutes if
    /// that is given, else the job type's own default on the other computer
    /// (`blender.render` 12 hours, the others 1 hour). The other computer holds it
    /// to its own ceiling of 24 hours whatever is asked ([`MAX_JOB_SECS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_limit_secs: Option<u64>,
    /// A guess of how long the job runs, in seconds. Used for the other computer's
    /// queue estimate and, when `time_limit_secs` is left out, for the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_secs: Option<u64>,
    /// How big the result folder will be, in bytes. The other computer reserves
    /// room for it, checks it has the disk space and never lets the job's folder
    /// grow past the owner's "Disk space for jobs" setting. Left out: the job may
    /// write inputs + 256 MiB + 5 %.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_result_bytes: Option<u64>,
}

/// The longest run time the other computer allows a job, in seconds (24 hours).
/// Mirrors `link_jobs::engine::MAX_JOB_SECS`.
pub const MAX_JOB_SECS: u64 = 24 * 60 * 60;

/// The largest result size `expected_result_bytes` takes (1 PiB; a sanity bound).
pub const MAX_EXPECTED_RESULT_BYTES: u64 = 1 << 50;

impl NewJob {
    pub fn validate(&self) -> Result<(), ApiError> {
        if self.time_limit_secs.is_some_and(|s| s > MAX_JOB_SECS)
            || self.expected_secs.is_some_and(|s| s > MAX_JOB_SECS)
        {
            return Err(ApiError::bad_request(
                "A job can run for 24 hours at most. Ask for a shorter time limit.",
            ));
        }
        if self
            .expected_result_bytes
            .is_some_and(|b| b > MAX_EXPECTED_RESULT_BYTES)
        {
            return Err(ApiError::bad_request(
                "The expected result size is too large to be true.",
            ));
        }
        let t = &self.job_type;
        if t.is_empty()
            || t.len() > 64
            || !t
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(ApiError::bad_request(
                "That isn't a known kind of job. Job types are short names like selftest.hash.",
            ));
        }
        if self.title.as_ref().is_some_and(|s| s.len() > 200) {
            return Err(ApiError::bad_request(
                "The job's title is too long (200 characters at most).",
            ));
        }
        if self.params.len() > 256 {
            return Err(ApiError::bad_request(
                "A job can have at most 256 settings.",
            ));
        }
        for p in &self.params {
            if p.name.is_empty() || p.name.len() > 64 || p.name.chars().any(char::is_control) {
                return Err(ApiError::bad_request(
                    "Every job setting needs a short name.",
                ));
            }
            if let ParamValue::Text(s) | ParamValue::InputPath(s) = &p.value
                && s.len() > 65_536
            {
                return Err(ApiError::bad_request(format!(
                    "The job setting {:?} is too long.",
                    p.name
                )));
            }
            if let ParamValue::Float(f) = p.value
                && !f.is_finite()
            {
                return Err(ApiError::bad_request(format!(
                    "The job setting {:?} must be a number.",
                    p.name
                )));
            }
        }
        if self.inputs.len() > 10_000 {
            return Err(ApiError::bad_request(
                "A job can have at most 10,000 inputs. Put them in a folder and send that.",
            ));
        }
        for i in &self.inputs {
            if i.trim().is_empty() || i.len() > 4096 || i.contains('\0') {
                return Err(ApiError::bad_request("One of the input paths isn't valid."));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Updates (SPEC 3.3 to 3.5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionCompare {
    Same,
    /// The other computer runs an older version: we can update it.
    Older,
    /// The other computer is newer: this computer updates itself.
    Newer,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerVersion {
    pub peer: JobPeer,
    pub version: Option<String>,
    pub compare: VersionCompare,
    pub text: String,
    /// Running application release, independent of the pairing protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<ReleaseState>,
}

/// Only these results can travel back from a paired computer. The receiver
/// never accepts a path, package, URL, command or version to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    Ready,
    LocalOnly,
    ApprovalRequired,
    Requested,
    Checking,
    Waiting,
    Installing,
    Current,
    Failed,
}

impl ReleaseState {
    pub fn text(self) -> &'static str {
        match self {
            Self::Ready => "Ready for a signed update.",
            Self::LocalOnly => "Updates are managed locally on that computer.",
            Self::ApprovalRequired => "That computer requires local approval for updates.",
            Self::Requested => "Waiting for the other Link app to pick up the request.",
            Self::Checking => "Checking the signed GitHub release.",
            Self::Waiting => "Update ready. Waiting for Link to be idle.",
            Self::Installing => "Restarting Link. Check the running build after it reconnects.",
            Self::Current => "The latest signed build is running.",
            Self::Failed => "The update did not finish. Check the release status in Link settings.",
        }
    }
}

/// Local tray acknowledgement. The ticket is never supplied by a peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseReport {
    pub ticket: AppId,
    pub state: ReleaseState,
}

impl PeerVersion {
    /// Words of SPEC 3.5.
    pub fn new(peer: JobPeer, version: Option<String>, ours: &str) -> Self {
        let compare = match version.as_deref() {
            None => VersionCompare::Unknown,
            Some(v) => match (semver_parts(v), semver_parts(ours)) {
                (Some(a), Some(b)) if a == b => VersionCompare::Same,
                (Some(a), Some(b)) if a < b => VersionCompare::Older,
                (Some(_), Some(_)) => VersionCompare::Newer,
                _ if v == ours => VersionCompare::Same,
                _ => VersionCompare::Unknown,
            },
        };
        let name = &peer.name;
        let text = match (compare, version.as_deref()) {
            (VersionCompare::Same, _) => format!("{name} runs the same version as this computer."),
            (VersionCompare::Older, Some(v)) => {
                format!("{name} runs {v}. Jobs wait until it is on {ours}.")
            }
            (VersionCompare::Newer, Some(v)) => {
                format!("{name} runs {v}. This computer will update itself to match.")
            }
            _ => format!("{name}'s version isn't known yet."),
        };
        PeerVersion {
            peer,
            version,
            compare,
            text,
            update: None,
        }
    }
}

fn semver_parts(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// `POST /v1/updates/check` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheck {
    pub current_version: String,
    /// The newest version this computer knows of, from any source.
    pub newest_version: Option<String>,
    pub text: String,
    pub peers: Vec<PeerVersion>,
}

/// Stages of an update (SPEC 3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStage {
    Requested,
    Checking,
    Receiving,
    Installing,
    Done,
    Failed,
}

impl From<link_proto::UpdateStage> for UpdateStage {
    fn from(s: link_proto::UpdateStage) -> Self {
        match s {
            link_proto::UpdateStage::Checking => UpdateStage::Checking,
            link_proto::UpdateStage::Receiving => UpdateStage::Receiving,
            link_proto::UpdateStage::Installing => UpdateStage::Installing,
            link_proto::UpdateStage::Done => UpdateStage::Done,
            link_proto::UpdateStage::Failed => UpdateStage::Failed,
        }
    }
}

/// `POST /v1/peers/{id}/update` answer and the `update` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateProgress {
    /// The computer being updated; `None` for this computer.
    pub peer: Option<JobPeer>,
    pub version: String,
    pub stage: UpdateStage,
    pub text: String,
}

// ---------------------------------------------------------------------------
// Stats and log (SPEC 7.4, BUILD-PLAN M2)
// ---------------------------------------------------------------------------

/// `GET /v1/stats/connections`: the connection log summed up (BUILD-PLAN M2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionStats {
    pub attempts: u64,
    pub direct_same_network: u64,
    pub direct_internet: u64,
    pub direct_this_computer: u64,
    pub relayed_own: u64,
    pub no_direct_path: u64,
    /// Share of attempts that reached a direct path, 0 to 100.
    pub direct_percent: Option<f64>,
    pub median_secs_to_direct: Option<f64>,
    pub port_mapping_worked: u64,
    pub ipv6_available: u64,
    pub introductions_used: u64,
    /// Attempts with no direct path, by reason code ([`WaitReason`] codes).
    pub no_direct_reasons: BTreeMap<String, u64>,
    /// The first attempt in the log (Unix seconds).
    pub since_unix: Option<u64>,
    pub text: String,
}

impl ConnectionStats {
    /// The plain summary line for these numbers.
    pub fn summary_text(attempts: u64, direct: u64, median: Option<f64>) -> String {
        if attempts == 0 {
            return "No connection attempts recorded yet.".into();
        }
        let pct = direct as f64 * 100.0 / attempts as f64;
        match median {
            Some(m) => format!(
                "{attempts} connection attempts, {pct:.0}% direct. A direct path took {m:.1} s \
                 (median)."
            ),
            None => format!("{attempts} connection attempts, {pct:.0}% direct."),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    Connection,
    JobSent,
    JobRun,
    Update,
    Credential,
    Pairing,
    Settings,
    Agent,
    /// App messages and files carried for Evani.App (0.6.0): counts only.
    App,
}

/// One line of the local record (SPEC 7.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Increasing number; pass the last one seen as `since`.
    pub seq: u64,
    pub time_unix_ms: u64,
    pub kind: LogKind,
    pub peer: Option<JobPeer>,
    pub text: String,
}

/// `GET /v1/log?since=&limit=` query.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogQuery {
    /// Only entries with `seq` greater than this.
    pub since: Option<u64>,
    /// At most this many (default 200, at most 1000).
    pub limit: Option<u32>,
}

impl LogQuery {
    pub const DEFAULT_LIMIT: u32 = 200;
    pub const MAX_LIMIT: u32 = 1000;

    /// The limit to use.
    pub fn effective_limit(&self) -> usize {
        self.limit
            .unwrap_or(Self::DEFAULT_LIMIT)
            .clamp(1, Self::MAX_LIMIT) as usize
    }
}

/// `GET /v1/log` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogPage {
    pub entries: Vec<LogEntry>,
    /// Pass this as `since` to get only newer entries.
    pub next: u64,
}

// ---------------------------------------------------------------------------
// Adapters and diagnostics (plan 1.1 robustness 4 and 9)
// ---------------------------------------------------------------------------

/// One network adapter of this computer (`GET /v1/adapters`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    /// The name people see ("Wi-Fi", "Ethernet 2", "vEthernet (WSL)").
    pub name: String,
    /// `wifi`, `ethernet`, `vpn`, `virtual` or `other`.
    pub kind: String,
    /// The kind in plain words.
    pub kind_text: String,
    /// Its addresses, for this computer's own Settings screen only.
    pub addresses: Vec<String>,
}

/// `GET /v1/adapters`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterList {
    pub adapters: Vec<Adapter>,
    /// The `bind_adapter` setting now (`None`: any).
    pub chosen: Option<String>,
}

/// `GET /v1/diagnostics`: the text behind "Copy diagnostics".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostics {
    /// Plain text to paste. Secrets, tickets, codes, tokens, keys and peer
    /// addresses are masked or left out.
    pub text: String,
    /// What it holds, in one plain sentence (the window shows it after copying).
    pub contains: String,
    pub generated_unix: u64,
}

// ---------------------------------------------------------------------------
// Events (`GET /v1/events`)
// ---------------------------------------------------------------------------

/// One line of `GET /v1/events`. Unknown types from a newer agent read as
/// [`Event::Unknown`], so clients can skip them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Always the first line: the stream is live.
    Connected {
        api_version: u32,
        agent_version: String,
    },
    /// Sent every 15 s when nothing else happened.
    Keepalive,
    /// This client fell behind and missed some events: fetch the state again.
    Lagged {
        missed: u64,
    },
    /// Something in `GET /v1/status` changed (Premium, firewall, paused ...).
    Status {
        status: Box<Status>,
    },
    /// A paired computer's link state, path or report changed.
    LinkState {
        peer: Box<Peer>,
    },
    PeerRemoved {
        peer_id: DeviceId,
    },
    Pairing {
        pairing: Box<PairingSession>,
    },
    Job {
        job: Box<Job>,
    },
    Open {
        open: Box<OpenStatus>,
    },
    Settings {
        settings: Box<Settings>,
    },
    Update {
        update: Box<UpdateProgress>,
    },
    /// One local, short-lived, authenticated request for the tray.
    SignedUpdate {
        ticket: AppId,
        peer: JobPeer,
    },
    Log {
        entry: Box<LogEntry>,
    },
    /// "Share this screen" changed on this computer, or a computer started or
    /// stopped watching it.
    ScreenShare {
        share: Box<crate::screen::ShareState>,
    },
    /// A paired computer started or stopped sharing its screen.
    ScreenSources {
        sources: Box<crate::screen::ScreenSources>,
    },
    /// Shared keyboard and mouse changed: a setting, who controls whom, a notice.
    Input {
        input: Box<crate::input::InputState>,
    },
    /// A paired computer copied something (or this one did).
    Clipboard {
        clipboard: Box<crate::input::ClipboardState>,
    },
    /// A computer that is not paired tried to connect (robustness 7). Sent at most
    /// once per key per 10 minutes; the agent never pairs from it.
    UnknownPeer {
        /// The short fingerprint (the same 12-character form everywhere).
        fingerprint: String,
        at_unix: u64,
    },
    /// A link was refused with a typed reason (robustness 9). Show `sentence`.
    LinkRefused {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<DeviceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_name: Option<String>,
        /// One of the codes in API.md's refusal table.
        code: String,
        sentence: String,
    },
    /// An app message arrived (0.6.0). Never the body: read it with
    /// `GET /v1/app/messages`.
    AppMessage {
        channel: String,
        seq: u64,
        from: crate::app::AppPeer,
    },
    /// An app file changed state, or moved on (at most twice a second).
    AppFile {
        file: Box<crate::app::AppFile>,
    },
    /// Camera sharing changed (0.6.4): the switch, the PC using this camera, the other PCs'
    /// cameras here, the setup or the virtual camera.
    Camera {
        camera: Box<crate::camera::CameraState>,
    },
    /// "Allow peripherals" changed (0.6.4): a PUT, a PC linking or going away, its version.
    /// Show notices from this event: it says what was applied.
    Peripherals {
        peripherals: Box<crate::peripherals::PeripheralsState>,
    },
    /// Microphone sharing changed (0.6.4): lent or not, who listens, the other PCs' microphones.
    Mic {
        mic: Box<crate::mic::MicState>,
    },
    #[serde(other)]
    Unknown,
}

impl Event {
    /// The `type` value of this event.
    pub fn kind(&self) -> &'static str {
        match self {
            Event::Connected { .. } => "connected",
            Event::Keepalive => "keepalive",
            Event::Lagged { .. } => "lagged",
            Event::Status { .. } => "status",
            Event::LinkState { .. } => "link_state",
            Event::PeerRemoved { .. } => "peer_removed",
            Event::Pairing { .. } => "pairing",
            Event::Job { .. } => "job",
            Event::Open { .. } => "open",
            Event::Settings { .. } => "settings",
            Event::Update { .. } => "update",
            Event::SignedUpdate { .. } => "signed_update",
            Event::Log { .. } => "log",
            Event::ScreenShare { .. } => "screen_share",
            Event::ScreenSources { .. } => "screen_sources",
            Event::Input { .. } => "input",
            Event::Clipboard { .. } => "clipboard",
            Event::UnknownPeer { .. } => "unknown_peer",
            Event::LinkRefused { .. } => "link_refused",
            Event::AppMessage { .. } => "app_message",
            Event::AppFile { .. } => "app_file",
            Event::Camera { .. } => "camera",
            Event::Peripherals { .. } => "peripherals",
            Event::Mic { .. } => "mic",
            Event::Unknown => "unknown",
        }
    }

    /// Every event type a current agent sends (for the docs check).
    pub const KINDS: [&'static str; 24] = [
        "connected",
        "keepalive",
        "lagged",
        "status",
        "link_state",
        "peer_removed",
        "pairing",
        "job",
        "open",
        "settings",
        "update",
        "signed_update",
        "log",
        "screen_share",
        "screen_sources",
        "input",
        "clipboard",
        "unknown_peer",
        "link_refused",
        "app_message",
        "app_file",
        "camera",
        "peripherals",
        "mic",
    ];
}

// ---------------------------------------------------------------------------
// Plain text for the CLI (`evani-link status`, `peers`, `jobs` ...)
// ---------------------------------------------------------------------------

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "Evani.Link {} on {} ({})",
            self.agent_version, self.device.name, self.device.fingerprint
        )?;
        if !self.build.is_empty() {
            writeln!(f, "{}", self.build)?;
        }
        if self.paused {
            writeln!(f, "{}", PauseState::new(true).text)?;
        }
        if let Some(r) = &self.pairings_refused {
            writeln!(f, "{r}")?;
        }
        if let Some(r) = &self.settings_refused {
            writeln!(f, "{r}")?;
        }
        writeln!(
            f,
            "Computers: {} paired, {} linked",
            self.peers_total, self.peers_linked
        )?;
        writeln!(f, "Jobs: {}", self.open.text)?;
        if let Some(r) = &self.jobs_refused {
            writeln!(f, "{r}")?;
        }
        writeln!(
            f,
            "Direct only: {}",
            if self.direct_only { "on" } else { "off" }
        )?;
        writeln!(f, "{}", self.introductions.text)?;
        writeln!(f, "{}", self.premium.text)?;
        write!(f, "{}", self.firewall.text)
    }
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}): {}, {}. {}.",
            self.name, self.fingerprint, self.link_text, self.path.text, self.signalling.text
        )?;
        if let Some(v) = &self.version {
            write!(f, " Version {v}.")?;
        }
        write!(f, " {}.", self.open.text)?;
        // Robustness 2: when the next attempt comes, while not linked.
        match (self.link, self.retry_in_secs) {
            (LinkState::Ready, _) => {}
            (LinkState::Asleep, _) => write!(f, " Asleep or off.")?,
            (_, Some(0)) => write!(f, " Trying again now.")?,
            (_, Some(n)) => write!(f, " Trying again in {n} s.")?,
            (_, None) => {}
        }
        if let Some(r) = &self.path.reason_text {
            write!(f, "\n  {r}")?;
        }
        for t in &self.path.what_to_try {
            write!(f, "\n  - {t}")?;
        }
        if let Some(r) = &self.resources {
            write!(f, "\n  {}", r.text)?;
        }
        Ok(())
    }
}

impl fmt::Display for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.id, self.title, self.state_text)?;
        if let Some(p) = self.progress_permille {
            write!(f, " ({}%)", p.min(1000) / 10)?;
        }
        if let Some(r) = self.declined.as_ref().or(self.failed.as_ref()) {
            write!(f, ". {}", r.message)?;
        }
        if let Some(c) = &self.cancelled {
            write!(f, ". Cancelled by the {}: {}", c.by, c.reason)?;
        }
        if self.relayed {
            write!(f, ". Relayed (your relay)")?;
        }
        Ok(())
    }
}

impl fmt::Display for PairingSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(c) = &self.code {
            writeln!(f, "Code: {c}")?;
        }
        if let Some(t) = &self.ticket {
            writeln!(f, "Ticket (only needed on another network): {t}")?;
        }
        if let Some(p) = &self.peer {
            writeln!(f, "Other computer: {} ({})", p.name, p.fingerprint)?;
        }
        write!(f, "{}", self.text)?;
        if let Some(e) = &self.error {
            write!(f, " {}", e.message)?;
        }
        Ok(())
    }
}

impl fmt::Display for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let on = |b: bool| if b { "on" } else { "off" };
        let intro = match self.introductions.choice {
            IntroductionsChoice::BuiltIn => "built-in server".to_string(),
            IntroductionsChoice::Own => self.introductions.servers.join(", "),
        };
        writeln!(f, "Introductions server: {intro}")?;
        writeln!(
            f,
            "Never use the signalling service: {}",
            on(self.never_use_signalling)
        )?;
        writeln!(f, "Direct only: {}", on(self.direct_only))?;
        writeln!(
            f,
            "Your relay: {}",
            self.own_relay_url.as_deref().unwrap_or("none")
        )?;
        writeln!(
            f,
            "Ask before my other computer updates this one: {}",
            on(self.ask_before_peer_update)
        )?;
        writeln!(f, "Keep results for: {} days", self.retention_days)?;
        writeln!(f, "Cache size: up to {}", gb(self.cache_cap_bytes))?;
        writeln!(
            f,
            "Speed limit: {}",
            match self.speed_limit_bytes_per_sec {
                Some(b) => format!("{:.1} MB/s", b as f64 / 1_000_000.0),
                None => "none".into(),
            }
        )?;
        write!(
            f,
            "Keep awake while running a job: {}",
            on(self.keep_awake_for_jobs)
        )
    }
}

impl fmt::Display for LogEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "#{} {} {}",
            self.seq,
            self.time_unix_ms / 1000,
            self.text
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window and the diagnostics say plainly which network is not covered, and
    /// offer the fix; old clients still read the status (new fields default).
    #[test]
    fn a_blocked_firewall_status_names_the_network_and_offers_the_fix() {
        let s = FirewallStatus::with_networks(
            FirewallState::BlockedOnNetwork,
            vec!["Public".into()],
            vec!["Private".into(), "Domain".into()],
        );
        assert!(s.fix_available);
        assert!(
            s.text.contains("your network is set to Public")
                && s.text.contains("covers only Private and Domain"),
            "{}",
            s.text
        );
        assert_eq!(s.active_networks, ["Public"]);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"state\":\"blocked_on_network\""), "{json}");
        // An answer from an older agent has no network fields.
        let old = r#"{"state":"ready","text":"Firewall: ok","fix_available":false}"#;
        let back: FirewallStatus = serde_json::from_str(old).unwrap();
        assert!(back.active_networks.is_empty() && back.covered_networks.is_empty());
        // Without network facts the generic words are used.
        let g = FirewallStatus::with_networks(FirewallState::BlockedOnNetwork, vec![], vec![]);
        assert!(g.text.contains("doesn't cover the network"), "{}", g.text);
        assert!(!FirewallStatus::new(FirewallState::Ready).fix_available);
    }

    #[test]
    fn path_words_are_exactly_the_spec_words() {
        let words: Vec<&str> = PathKind::ALL.iter().map(|k| k.text()).collect();
        assert_eq!(
            words,
            [
                "Direct, same network",
                "Direct, internet",
                "Direct, this computer",
                "Relayed (your relay)",
                "Waiting for a direct path",
                "Asleep / offline",
            ]
        );
        assert_eq!(SignallingFlag::new(true).text, "Signalling: hints only");
        assert_eq!(SignallingFlag::new(false).text, "Signalling: not used");
        assert_eq!(
            PremiumStatus::new(PremiumState::PreviewNotChecked, None).text,
            "Preview: Premium not checked"
        );
    }

    #[test]
    fn waiting_path_has_a_reason_and_things_to_try() {
        let p = PathStatus::waiting(WaitReason::BlockedByRouters, "Omen 16");
        assert_eq!(p.text, "Waiting for a direct path");
        assert!(p.reason_text.as_deref().unwrap_or("").contains("Omen 16"));
        assert!(p.what_to_try.len() >= 4);
        for t in &p.what_to_try {
            assert!(t.ends_with('.'), "{t}");
        }
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["kind"], "waiting_for_direct");
        assert_eq!(json["reason"], "blocked_by_routers");
    }

    #[test]
    fn ids_validate_and_round_trip() {
        let j = link_proto::JobId([0xab; 16]);
        let api: JobId = j.into();
        assert_eq!(api.as_str(), j.hex());
        assert_eq!(link_proto::JobId::from(&api), j);
        assert!(JobId::parse("zz").is_err());
        assert_eq!(
            DeviceId::parse(&"AB".repeat(32)).unwrap().as_str(),
            "ab".repeat(32)
        );
        assert!(DeviceId::parse(&"ab".repeat(16)).is_err());
        let bad: Result<DeviceId, _> = serde_json::from_str("\"../etc\"");
        assert!(bad.is_err());
    }

    #[test]
    fn open_conditions_convert_both_ways() {
        let p = link_proto::OpenConditions {
            hours: Some((22, 7)),
            ..Default::default()
        };
        let api: OpenConditions = p.clone().into();
        assert_eq!(api.hours, Some(HoursWindow { start: 22, end: 7 }));
        assert_eq!(link_proto::OpenConditions::from(api.clone()), p);
        api.validate().unwrap();
        let mut bad = api;
        bad.max_cpu_percent = 0;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn open_text_matches_the_tray_line() {
        let c = OpenConditions::default();
        assert_eq!(
            OpenStatus::new(true, c.clone(), None, vec![]).text,
            "Open to jobs"
        );
        assert_eq!(
            OpenStatus::new(false, c.clone(), None, vec![]).text,
            "Closed to jobs"
        );
        assert_eq!(
            OpenStatus::new(true, c, None, vec!["Laptop A".into()]).text,
            "Running a job for Laptop A"
        );
    }

    #[test]
    fn settings_patch_validates_and_applies() {
        let mut s = Settings::default();
        let p: SettingsPatch =
            serde_json::from_str(r#"{"direct_only":false,"own_relay_url":"https://relay.example","speed_limit_bytes_per_sec":0}"#)
                .unwrap();
        p.validate().unwrap();
        p.apply_to(&mut s);
        assert!(!s.direct_only);
        assert_eq!(s.own_relay_url.as_deref(), Some("https://relay.example"));
        assert_eq!(s.speed_limit_bytes_per_sec, None);
        let clear: SettingsPatch = serde_json::from_str(r#"{"own_relay_url":""}"#).unwrap();
        clear.apply_to(&mut s);
        assert_eq!(s.own_relay_url, None);
        let typo: Result<SettingsPatch, _> = serde_json::from_str(r#"{"direct_onyl":true}"#);
        assert!(typo.is_err(), "unknown fields are refused");
        let bad: SettingsPatch = serde_json::from_str(r#"{"own_relay_url":"ftp://x"}"#).unwrap();
        assert!(bad.validate().is_err());
        let own_empty: SettingsPatch =
            serde_json::from_str(r#"{"introductions":{"choice":"own","servers":[]}}"#).unwrap();
        assert!(own_empty.validate().is_err());
    }

    /// 0.6.1: "Same network only" / "Over the internet". 0.6.2 (S1): `local` is the
    /// default, also for a value that is missing; a 0.6.2 file says so with its
    /// `settings_version`, which a patch can't change.
    #[test]
    fn link_scope_defaults_to_local_and_patches() {
        assert_eq!(LinkScope::default(), LinkScope::Local);
        assert_eq!(Settings::default().link_scope, LinkScope::Local);
        assert_eq!(Settings::default().settings_version, SETTINGS_VERSION);
        let mut old = serde_json::to_value(Settings::default()).unwrap();
        old.as_object_mut().unwrap().remove("link_scope");
        old.as_object_mut().unwrap().remove("settings_version");
        let s: Settings = serde_json::from_value(old).unwrap();
        assert_eq!(s.link_scope, LinkScope::Local);
        assert_eq!(s.settings_version, 0, "an older file has no version");
        let v: Result<SettingsPatch, _> = serde_json::from_str(r#"{"settings_version":2}"#);
        assert!(v.is_err(), "the version is not a setting");

        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r#"{"link_scope":"local"}"#).unwrap();
        p.validate().unwrap();
        p.apply_to(&mut s);
        assert_eq!(s.link_scope, LinkScope::Local);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["link_scope"], "local");
        // Introductions are off with "Same network only".
        assert_eq!(
            s.introductions_status(&["https://x.example".into()]).mode,
            IntroductionsMode::Off
        );
        let back: SettingsPatch = serde_json::from_str(r#"{"link_scope":"internet"}"#).unwrap();
        back.apply_to(&mut s);
        assert_eq!(s.link_scope, LinkScope::Internet);
        let local: SettingsPatch = serde_json::from_str(r#"{"link_scope":"local"}"#).unwrap();
        local.apply_to(&mut s);
        assert_eq!(s.link_scope, LinkScope::Local);
        let bad: Result<SettingsPatch, _> = serde_json::from_str(r#"{"link_scope":"lan"}"#);
        assert!(bad.is_err(), "only local or internet");
        assert_eq!(LinkScope::Local.words(), "Same network only");
        assert_eq!(LinkScope::Internet.name(), "internet");
        assert_eq!(
            WaitReason::NotOnThisNetwork.sentence("B"),
            "Same network only: the other PC is not on this network."
        );
        assert!(
            WaitReason::NotOnThisNetwork
                .what_to_try()
                .iter()
                .all(|t| !t.contains("relay")),
            "nothing about relays"
        );
    }

    #[test]
    fn new_job_validation() {
        let ok: NewJob = serde_json::from_str(
            r#"{"job_type":"selftest.hash","params":[{"name":"n","value":{"int":3}}],"inputs":["C:/x"]}"#,
        )
        .unwrap();
        ok.validate().unwrap();
        let bad: NewJob = serde_json::from_str(r#"{"job_type":"rm -rf"}"#).unwrap();
        assert!(bad.validate().is_err());
        let nan = NewJob {
            params: vec![JobParam {
                name: "x".into(),
                value: ParamValue::Float(f64::NAN),
            }],
            ..ok
        };
        assert!(nan.validate().is_err());
    }

    #[test]
    fn new_job_limits_are_optional_and_old_bodies_still_parse() {
        // An old caller's body: no limit fields at all.
        let old: NewJob = serde_json::from_str(r#"{"job_type":"blender.render"}"#).unwrap();
        assert_eq!(old.time_limit_secs, None);
        assert_eq!(old.expected_secs, None);
        assert_eq!(old.expected_result_bytes, None);
        old.validate().unwrap();
        // ... and it still serialises without them, so an older agent (which
        // rejects unknown fields) accepts what a newer client sends.
        let json = serde_json::to_string(&old).unwrap();
        assert!(!json.contains("time_limit_secs"), "{json}");
        assert!(!json.contains("expected_result_bytes"), "{json}");

        let long: NewJob = serde_json::from_str(
            r#"{"job_type":"blender.render","time_limit_secs":43200,"expected_secs":1800,"expected_result_bytes":2000000000}"#,
        )
        .unwrap();
        long.validate().unwrap();
        assert_eq!(long.time_limit_secs, Some(43_200));
        assert_eq!(long.expected_result_bytes, Some(2_000_000_000));
        let round: NewJob = serde_json::from_str(&serde_json::to_string(&long).unwrap()).unwrap();
        assert_eq!(round, long);

        // The ceiling is 24 hours; a day and a second is refused with a plain sentence.
        let over = NewJob {
            time_limit_secs: Some(MAX_JOB_SECS + 1),
            ..long.clone()
        };
        assert!(over.validate().unwrap_err().message.contains("24 hours"));
        let edge = NewJob {
            time_limit_secs: Some(MAX_JOB_SECS),
            ..long.clone()
        };
        edge.validate().unwrap();
        let huge = NewJob {
            expected_result_bytes: Some(MAX_EXPECTED_RESULT_BYTES + 1),
            ..long
        };
        assert!(huge.validate().is_err());
    }

    #[test]
    fn unknown_event_types_are_skippable() {
        let e: Event = serde_json::from_str(r#"{"type":"from_the_future","x":1}"#).unwrap();
        assert_eq!(e, Event::Unknown);
        let k: Event = serde_json::from_str(r#"{"type":"keepalive"}"#).unwrap();
        assert_eq!(k.kind(), "keepalive");
    }

    #[test]
    fn versions_compare_as_spec_3_5_says() {
        let p = JobPeer {
            id: DeviceId::from_bytes(&[1; 32]),
            name: "Laptop B".into(),
        };
        let v = PeerVersion::new(p.clone(), Some("2.0.0".into()), "2.1.0");
        assert_eq!(v.compare, VersionCompare::Older);
        assert_eq!(
            v.text,
            "Laptop B runs 2.0.0. Jobs wait until it is on 2.1.0."
        );
        assert_eq!(
            PeerVersion::new(p.clone(), Some("2.1.0".into()), "2.1.0").compare,
            VersionCompare::Same
        );
        assert_eq!(
            PeerVersion::new(p, Some("3.0.0".into()), "2.1.0").compare,
            VersionCompare::Newer
        );
    }

    #[test]
    fn resources_summary_reads_the_reports() {
        let caps = link_proto::CapabilityReport {
            cores: 16,
            ram_bytes: 32_000_000_000,
            gpus: vec![link_proto::GpuInfo {
                name: "RTX 5080".into(),
                vram_bytes: 16_000_000_000,
                backend: link_proto::GpuBackend::Cuda,
                driver: "x".into(),
            }],
            ..Default::default()
        };
        let res = link_proto::ResourceReport {
            cpu_free_permille: 700,
            ram_free_bytes: 24_000_000_000,
            gpu_free_vram_bytes: Some(12_000_000_000),
            ..Default::default()
        };
        let s = ResourcesSummary::from_reports(&caps, &res);
        assert_eq!(s.cpu_free_percent, 70);
        assert_eq!(s.gpus[0].backend, "cuda");
        assert!(s.text.contains("RTX 5080 (12 GB free)"), "{}", s.text);
    }
}
