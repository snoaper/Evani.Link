//! The product inside the agent (BUILD-PLAN M2, M3 "Left for the lead", M4, M5, M6,
//! M7): one [`Product`] per running agent holds this computer's key, the paired
//! list, the link sessions (`link-core`), local discovery, the transfer hub
//! (`link-transfer`), one job engine per paired computer (`link-jobs`) and the
//! local control API (`link-api`).
//!
//! [`ProductHooks`] plugs it into the agent's life ([`crate::AgentHooks`]):
//! started after the agent's own start-up, told about sleep, wake and network
//! changes, and stopped cleanly with `Goodbye (quitting)` to every peer.
//!
//! Test hooks are environment variables named `EVANI_LINK_TEST_*` (bind to
//! 127.0.0.1, short timings, Premium forced off); the product never sets them.

pub mod api;
pub use crate::modules::camera_mic::camera;
pub use crate::modules::project_sync::app;
pub use crate::modules::project_sync::app_store;
pub mod convert;
pub mod env;
pub use crate::modules::camera_mic::mic;
use crate::modules::camera_mic::routing;
pub use crate::modules::input::agent as input;
pub mod peerlink;
pub mod peripherals;
mod releases;
pub use crate::modules::screen::agent as screen;
pub(crate) mod slow;

use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, Weak, atomic::AtomicBool},
    time::Duration,
};

use iroh::EndpointId;
use link_api::{Event, EventBus, FirewallState, FirewallStatus};
use link_core::{
    discovery::LocalDiscovery,
    handshake::{Entitlement, LinkState},
    intro::Introductions,
    node::{Node, NodeConfig, NodeEvent, Timing},
    premium::AccountChecks,
};
use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim, unix_now};
use link_jobs::{
    jobtype::{Registry, ToolLocations},
    offers::{SharedLedger, shared_ledger},
    runner::{Runner, RunnerConfig},
};
use link_modules::ModuleId;
use link_proto::{GoodbyeReason, Hello, PROTOCOL_VERSION, PremiumClaim};
use link_transfer::{Cache, ExpectedTransfers, HubConfig, TransferHub};
use link_trust::{
    identity::{self, Identity, KeySource},
    keystore::{Closable, DropsWrites, Ensured, MissesFirst, OsStore, SecretStore},
    paired::{PairedDevice, PairedError, PairedList},
    trust::fingerprint,
};
use tracing::{info, warn};

use crate::{Agent, AgentHooks, OsEvent, ShutdownReason, keep_awake::KeepAwake};

use env::SharedEnv;

/// The link settings file in the settings folder (introductions, Direct only,
/// retention, cache, speed limit): the local API's `Settings`, as JSON.
pub const LINK_SETTINGS_FILE: &str = "link-settings.json";

/// Test hook: bind to this address (for example `127.0.0.1:0`) and skip local
/// discovery and port mapping.
pub const TEST_BIND_ENV: &str = "EVANI_LINK_TEST_BIND";
/// Test hook: short keep-alive and reconnect timings.
pub const TEST_FAST_ENV: &str = "EVANI_LINK_TEST_FAST";
/// Test hook: behave as if Premium were off.
pub const TEST_NO_PREMIUM_ENV: &str = "EVANI_LINK_TEST_NO_PREMIUM";
/// Test hook: this computer's version as `Hello` says it (version-mismatch tests).
pub const TEST_VERSION_ENV: &str = "EVANI_LINK_TEST_VERSION";
/// TEST ONLY: the first N network binds fail (the network is held down).
pub const TEST_FAIL_BINDS_ENV: &str = "EVANI_LINK_TEST_FAIL_BINDS";
/// TEST ONLY: the first N reads of each key-store secret answer "no entry" although
/// it is there, as Credential Manager did on a very busy PC
/// ([`link_trust::keystore::MissesFirst`]).
pub const TEST_KEYSTORE_MISSES_ENV: &str = "EVANI_LINK_TEST_KEYSTORE_MISSES";
/// TEST ONLY: the first N writes of each key-store secret are answered "done" and not
/// kept, as Credential Manager did with several programs writing at once
/// ([`link_trust::keystore::DropsWrites`]).
pub const TEST_KEYSTORE_DROPS_ENV: &str = "EVANI_LINK_TEST_KEYSTORE_DROPS";
/// When the running agent checks the key store still has its key and seal key
/// (after these waits from the start, then every [`SECRETS_RECHECK`]; every 3 s
/// with the tests' fast timings), and at a clean stop: the store can drop an entry
/// ([`link_trust::keystore::Settle`]). Each check is two reads.
const SECRETS_CHECKS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];
const SECRETS_RECHECK: Duration = Duration::from_secs(60);
const SECRETS_RECHECK_FAST: Duration = Duration::from_secs(3);
/// How long a clean stop waits, after its goodbyes, for that last check: a few ms
/// when nothing was lost; a put back is checked to stick (1.5 s or more).
const SECRETS_STOP_CHECK: Duration = Duration::from_secs(5);
/// The device name shown to the other computers (default: the computer's name).
pub const DEVICE_NAME_ENV: &str = "EVANI_LINK_DEVICE_NAME";

/// How the product starts.
#[derive(Debug, Clone, Default)]
pub struct ProductOptions {
    pub bind: Option<SocketAddr>,
    pub fast_timing: bool,
    pub local_discovery: bool,
    pub start_api: bool,
    pub device_name: Option<String>,
    pub force_no_premium: bool,
    pub app_version: Option<String>,
    /// TEST ONLY: the first this-many binds fail as if the network were not up
    /// yet (BUILD-PLAN M3 check 11, `EVANI_LINK_TEST_FAIL_BINDS`).
    pub test_fail_binds: Option<u32>,
    /// TEST ONLY: the key store hides each secret for this many reads
    /// (`EVANI_LINK_TEST_KEYSTORE_MISSES`).
    pub test_keystore_misses: Option<u32>,
    /// TEST ONLY: the key store drops this many writes of each secret
    /// (`EVANI_LINK_TEST_KEYSTORE_DROPS`).
    pub test_keystore_drops: Option<u32>,
}

impl ProductOptions {
    /// The product's defaults, with the `EVANI_LINK_TEST_*` hooks applied.
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let bind = var(TEST_BIND_ENV).and_then(|v| v.parse().ok());
        ProductOptions {
            bind,
            fast_timing: var(TEST_FAST_ENV).is_some(),
            local_discovery: bind.is_none(),
            start_api: true,
            device_name: var(DEVICE_NAME_ENV),
            force_no_premium: var(TEST_NO_PREMIUM_ENV).is_some(),
            app_version: var(TEST_VERSION_ENV),
            test_fail_binds: var(TEST_FAIL_BINDS_ENV).and_then(|v| v.parse().ok()),
            test_keystore_misses: var(TEST_KEYSTORE_MISSES_ENV).and_then(|v| v.parse().ok()),
            test_keystore_drops: var(TEST_KEYSTORE_DROPS_ENV).and_then(|v| v.parse().ok()),
        }
    }
}

/// Short timings for tests (BUILD-PLAN M2 check 2 runs with the real ones too).
pub fn fast_timing() -> Timing {
    Timing {
        keepalive: Duration::from_millis(500),
        silence: Duration::from_secs(3),
        direct_wait: Duration::from_secs(5),
        connect_timeout: Duration::from_secs(5),
        hello_timeout: Duration::from_secs(10),
        // At once, then every 1 s for 10 s, then every 3 s; no jitter, so the
        // loopback tests stay predictable.
        retry: link_core::retry::RetryPlan {
            phases: vec![link_core::retry::Phase {
                every: Duration::from_secs(1),
                lasts: Duration::from_secs(10),
            }],
            cap: Duration::from_secs(3),
            jitter: 0.0,
            slow_skips: 1,
        },
        handshake_limit: Duration::from_secs(15),
        liveness_check: Duration::from_millis(250),
        mute_keepalive: false,
        test_hello_delay: Duration::ZERO,
    }
}

/// The device name: the setting, else the computer's own name.
pub fn default_device_name() -> String {
    link_core::diag::link::default_device_name()
}

/// A damaged settings file is kept under this name when the owner chooses a scope
/// again and new settings are written.
pub const LINK_SETTINGS_DAMAGED_FILE: &str = "link-settings.json.damaged";

/// The link settings as read at start (0.6.2, fail closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSettings {
    pub settings: link_api::Settings,
    /// The file is there but can't be read or trusted: the plain sentence. The
    /// settings are the defaults with "Same network only", and nothing writes over
    /// the file until the owner chooses a scope again (`PUT /v1/settings` with
    /// `link_scope`).
    pub refused: Option<String>,
    /// A file from before 0.6.2 was written once with its scope made explicit.
    pub migrated: bool,
}

/// Reads the link settings. The scope comes from [`link_core::scope::saved_scope`]
/// (fail closed): no file is "Same network only"; a file that can't be read, isn't
/// valid, or holds a value this version doesn't know (in any field) is "Same
/// network only", refused and left as it is; a file from before 0.6.2 is "Same
/// network only", except the owner's private relay trial (introductions `own`),
/// which moves once to an explicit "Over the internet", and is written once.
pub fn load_link_settings_checked(dir: &Path) -> LoadedSettings {
    let path = dir.join(LINK_SETTINGS_FILE);
    let read = std::fs::read_to_string(&path);
    let text = read.as_ref().ok().cloned();
    let decided = link_core::scope::saved_scope(read);
    let refused = |sentence: String| LoadedSettings {
        settings: link_api::Settings::default(),
        refused: Some(sentence),
        migrated: false,
    };
    if let Some(sentence) = decided.refused {
        return refused(sentence);
    }
    let mut settings = match text {
        None => link_api::Settings::default(),
        Some(t) => match serde_json::from_str::<link_api::Settings>(&t) {
            Ok(s) => s,
            // One value this version can't read in any field: the whole file is
            // refused, so the scope can never be reset by it.
            Err(_) => {
                return refused(link_core::scope::settings_refused_sentence(
                    "one of its values is not one this version knows",
                ));
            }
        },
    };
    settings.link_scope = api_link_scope(decided.scope);
    settings.settings_version = link_core::scope::SETTINGS_VERSION;
    let mut migrated = false;
    if decided.migrate {
        match save_link_settings(dir, &settings) {
            Ok(()) => {
                migrated = true;
                info!(
                    "The link settings were moved to this version: {}{}.",
                    settings.link_scope.words(),
                    if settings.link_scope == link_api::LinkScope::Internet {
                        " (kept for the private relay trial)"
                    } else {
                        ""
                    }
                );
            }
            Err(e) => warn!("Evani.Link couldn't save its settings: {e}"),
        }
    }
    LoadedSettings {
        settings,
        refused: None,
        migrated,
    }
}

/// Reads the link settings ([`load_link_settings_checked`]).
pub fn load_link_settings(dir: &Path) -> link_api::Settings {
    load_link_settings_checked(dir).settings
}

/// Saves the link settings (temporary file, then rename), always as this version's
/// settings ([`link_core::scope::SETTINGS_VERSION`]).
pub fn save_link_settings(dir: &Path, s: &link_api::Settings) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(LINK_SETTINGS_FILE);
    let tmp = path.with_extension("json.tmp");
    let s = link_api::Settings {
        settings_version: link_core::scope::SETTINGS_VERSION,
        ..s.clone()
    };
    let text = serde_json::to_string_pretty(&s).map_err(std::io::Error::other)? + "\n";
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)
}

/// The introductions setting these settings give (BUILD-PLAN M11a): off when
/// "Never use the signalling service" is on; the owner's first server with "own";
/// otherwise the build's default (n0 for introductions only in test builds; a
/// release build without our own server has none).
pub fn effective_introductions(s: &link_api::Settings) -> Introductions {
    if let Some(i) = std::env::var_os(link_core::intro::INTRODUCTIONS_ENV)
        .filter(|v| !v.is_empty())
        .and_then(|v| Introductions::parse(&v.to_string_lossy()).ok())
    {
        return i;
    }
    if s.never_use_signalling {
        return Introductions::Off;
    }
    match s.introductions.choice {
        link_api::IntroductionsChoice::Own => s
            .introductions
            .servers
            .iter()
            .find_map(|u| Introductions::parse(u).ok())
            .unwrap_or_else(Introductions::program_default),
        link_api::IntroductionsChoice::BuiltIn => Introductions::program_default(),
    }
}

/// The API's "Same network only" / "Over the internet" in the core's words.
pub fn core_link_scope(s: link_api::LinkScope) -> link_core::scope::LinkScope {
    match s {
        link_api::LinkScope::Local => link_core::scope::LinkScope::Local,
        link_api::LinkScope::Internet => link_core::scope::LinkScope::Internet,
    }
}

/// The core's scope in the API's words.
pub fn api_link_scope(s: link_core::scope::LinkScope) -> link_api::LinkScope {
    match s {
        link_core::scope::LinkScope::Local => link_api::LinkScope::Local,
        link_core::scope::LinkScope::Internet => link_api::LinkScope::Internet,
    }
}

fn os_version() -> String {
    sysinfo::System::long_os_version().unwrap_or_default()
}

/// The firewall check as the API reports it, with the network profiles behind it
/// (what Windows calls the network now, and what Evani.Link's rules cover).
fn firewall_status() -> FirewallStatus {
    if !cfg!(windows) {
        return FirewallStatus::new(FirewallState::NotNeeded);
    }
    firewall_status_from(link_core::firewall::check_report())
}

fn firewall_status_from(r: link_core::firewall::Report) -> FirewallStatus {
    use link_core::firewall::Status;
    let state = match &r.status {
        Status::Ready => FirewallState::Ready,
        Status::AllowedByHand => FirewallState::AllowedByHand,
        Status::OtherCopy => FirewallState::OtherCopy,
        Status::BlockedOnNetwork { .. } => FirewallState::BlockedOnNetwork,
        Status::Missing => FirewallState::Missing,
        Status::NotChecked(_) => FirewallState::NotChecked,
    };
    FirewallStatus::with_networks(state, r.active.names(), r.covered.names())
}

/// How often the agent asks the firewall again: Windows can move the computer to
/// another network (or another profile) while the agent runs.
const FIREWALL_RECHECK: Duration = Duration::from_secs(5 * 60);

/// The last capability and resource reports a peer sent.
pub(crate) type PeerReports = (
    Option<link_proto::CapabilityReport>,
    Option<link_proto::ResourceReport>,
);

/// One pairing attempt shown in the API.
pub(crate) struct PairingEntry {
    pub session: link_api::PairingSession,
    pub handle: Option<link_core::pairing::Pairing>,
}

/// Everything running in the agent.
pub struct Product {
    pub agent: Agent,
    pub node: Node,
    pub dir: PathBuf,
    pub device_name: String,
    pub app_version: String,
    releases: releases::Releases,
    pub identity: Identity,
    #[cfg(target_os = "macos")]
    mac_grouped: tokio::sync::Mutex<bool>,
    store: Arc<Closable<Arc<dyn SecretStore>>>,
    /// This computer's key when the key store keeps it (not a key made for this run
    /// only, until "Remove all pairings" keeps it): checked while the agent runs and
    /// put back if the store lost it ([`Product::check_secrets_kept`]).
    kept_key: Mutex<Option<iroh::SecretKey>>,
    /// The paired list. When the file couldn't be read or trusted this is a
    /// refused list ([`PairedList::refused`]): every peer is refused and nothing
    /// is written until "Remove all pairings" ([`Product::reset_pairings`]).
    paired: Arc<Mutex<PairedList>>,
    settings: Mutex<link_api::Settings>,
    /// Set while the link settings file can't be read or trusted (0.6.2, M1): the
    /// plain sentence. "Same network only" is on and nothing writes over the file
    /// until the owner chooses a scope again.
    settings_refused: Mutex<Option<String>>,
    pub hub: TransferHub,
    pub(crate) expected: Arc<ExpectedTransfers>,
    registry: Arc<Registry>,
    pub(crate) runner: Arc<Runner>,
    pub(crate) shared_env: Arc<SharedEnv>,
    pub(crate) ledger: SharedLedger,
    /// Each paired computer's job engine (`modules/jobs`).
    pub(crate) peers: Mutex<HashMap<EndpointId, crate::modules::jobs::PeerJobs>>,
    pub(crate) reports: Mutex<HashMap<EndpointId, PeerReports>>,
    last_seen: Mutex<HashMap<EndpointId, u64>>,
    pub(crate) pairings: Mutex<BTreeMap<link_api::PairingId, PairingEntry>>,
    pub(crate) requests:
        Mutex<HashMap<link_proto::JobId, (EndpointId, link_jobs::engine::JobRequest)>>,
    pub(crate) keep_awake: Mutex<HashMap<link_proto::JobId, KeepAwake>>,
    pub bus: EventBus,
    pub paused: Arc<AtomicBool>,
    pub ent: Arc<AccountChecks>,
    own_proof: Option<link_proto::AccountProof>,
    own_claim: Arc<RwLock<Option<PremiumClaim>>>,
    discovery: Mutex<Option<LocalDiscovery>>,
    api: Mutex<Option<link_api::ServerHandle>>,
    pub firewall: Mutex<FirewallStatus>,
    /// "Share this screen" (off at every start) and the watchers (`link-screen`).
    pub screen: link_screen::ScreenShare,
    /// What the other computers said about their screens.
    pub(crate) screen_seen: screen::SeenSources,
    /// The screens watched through the local API now (to ask one for a key picture).
    pub(crate) screen_watches: screen::RunningWatches,
    pub(crate) screen_sound: screen::SoundSharing,
    pub(crate) auto_share: screen::AutoShare,
    /// This PC's camera, lent to the PCs "Allow peripherals" is on for, and who uses it
    /// (0.6.4).
    pub camera: link_screen::ScreenShare,
    /// What the other computers said about their cameras.
    pub(crate) camera_seen: screen::SeenSources,
    /// The virtual camera on this PC for another PC's camera.
    pub(crate) camera_rx: camera::Receiving,
    /// This PC's microphone, lent to the PCs "Allow peripherals" is on for, and who listens
    /// (0.6.4).
    pub mic: link_audio::MicShare,
    /// What the other computers said about their microphones.
    pub(crate) mic_seen: mic::SeenMics,
    /// The other PCs' microphones listened to here (one feed each, any number of readers).
    pub(crate) mic_feeds: mic::Feeds,
    pub(crate) mic_route: routing::Routing,
    /// "Allow peripherals" for each paired PC (remembered), and the per-device stops.
    pub(crate) peripherals: peripherals::Peripherals,
    /// Shared keyboard and mouse, and Paste from (`link-input`; off at first).
    pub input: link_input::InputService,
    pub(crate) input_settings: Mutex<link_api::InputSettings>,
    /// App messages and files between two Evani.Apps (0.6.0).
    pub(crate) app: app::AppState,
    /// Every feature module, one fault-contained instance per transport: it routes the
    /// link's streams, connections, link changes and job messages to them.
    pub(crate) modules: Arc<link_modules::ModuleSet>,
    /// Link changes on their way to the local API's events, each once jobs heard it
    /// ([`Product::link_state_events`]).
    link_states: tokio::sync::mpsc::UnboundedSender<LinkStateNote>,
    opts: ProductOptions,
    pub(crate) me: Weak<Product>,
}

/// What the local API's link events are made from, in the order it came.
enum LinkStateNote {
    /// A link change: the change, whether jobs heard it, and whether "Allow
    /// peripherals" is said again after it.
    Change {
        status: link_core::node::PeerStatus,
        jobs_heard: link_modules::Heard,
        peripherals: bool,
    },
    /// Another event about a paired computer's link (removed, refused): it goes out
    /// after the link changes before it, never ahead of them.
    Event(Event),
}

/// How long the local API's link event waits for the jobs module to hear the change
/// first (it normally takes microseconds). A jobs module that takes longer, or is
/// stuck, holds the event up this long once; later events don't wait for it until it
/// has caught up.
const JOBS_FIRST: Duration = Duration::from_secs(2);

impl std::fmt::Debug for Product {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Product")
            .field("device_name", &self.device_name)
            .finish()
    }
}

/// The Mac tray owns this child's stdout during setup. These fixed markers
/// identify the operation in progress, never a secret or an approval result.
/// An absent tray or closed pipe must not affect agent startup.
#[cfg(target_os = "macos")]
fn mac_setup_step(step: u8) {
    use std::io::Write;
    if std::env::var("EVANI_LINK_MAC_SETUP").as_deref() == Ok("1") {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&[step]).and_then(|_| out.flush());
    }
}

impl Product {
    /// Starts everything. Errors are plain sentences.
    pub async fn start(agent: Agent, opts: ProductOptions) -> anyhow::Result<Arc<Self>> {
        let dirs = agent.dirs().clone();
        let dir = dirs.settings.clone();
        let mut store: Arc<dyn SecretStore> = Arc::new(OsStore::for_config_dir(&dir));
        // Only the installed user's store is eligible. A denial is final for
        // this start and never falls through to the legacy Keychain entries.
        #[cfg(target_os = "macos")]
        let mac_grouped = if OsStore::for_config_dir(&dir).scope() == "default" {
            mac_setup_step(b'K');
            let d = dir.clone();
            if let Some(keys) =
                tokio::task::spawn_blocking(move || link_trust::paired::mac_keys::open(&d))
                    .await??
            {
                store = Arc::new(keys);
                true
            } else {
                false
            }
        } else {
            false
        };
        // Desktop tests create three throwaway identities. The agent and test
        // harness have different signatures, so cross-process Keychain cleanup
        // would ask the developer for access to each test key.
        #[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
        if std::env::var_os("EVANI_LINK_TEST_EPHEMERAL_KEYS").is_some() {
            anyhow::ensure!(
                opts.bind.is_some_and(|addr| addr.ip().is_loopback())
                    && !opts.local_discovery
                    && std::env::var(input::TEST_INPUT_ENV).as_deref() == Ok("synthetic")
                    && OsStore::for_config_dir(&dir).scope() != "default"
                    && !dir.join(link_trust::paired::PAIRED_FILE).try_exists()?,
                "Ephemeral keys require a fresh, isolated loopback test."
            );
            store = Arc::new(link_trust::keystore::MemoryStore::new());
        }
        if let Some(n) = opts.test_keystore_drops {
            store = Arc::new(DropsWrites::new(store, n));
        }
        if let Some(n) = opts.test_keystore_misses {
            store = Arc::new(MissesFirst::new(store, n));
        }
        // Closed when the agent stops: nothing is written after that ([`Product::stop`]).
        let store = Arc::new(Closable::new(store));
        #[cfg(target_os = "macos")]
        if !mac_grouped {
            mac_setup_step(b'1');
        }
        let identity = {
            let (d, s) = (dir.clone(), store.clone());
            tokio::task::spawn_blocking(move || identity::load_or_create(&d, s.as_ref())).await??
        };
        match identity.source {
            KeySource::ImportedFromSpike => info!(
                "This computer's key was taken over from the connection test (its device.key \
                 file was left in place); it now lives in the key store."
            ),
            KeySource::New => info!("This computer got its key; it lives in the key store."),
            KeySource::KeyStore | KeySource::Missing => {}
        }
        let paired = if identity.source == KeySource::Missing {
            // The other computers know this one by the key the store no longer
            // gives: refuse them all, and write over neither the key nor the list.
            let e = PairedError::DeviceKeyMissing;
            warn!("{e} ({})", e.code());
            PairedList::refused(&dir, &e)
        } else {
            #[cfg(target_os = "macos")]
            if !mac_grouped {
                mac_setup_step(b'2');
            }
            let (d, s) = (dir.clone(), store.clone());
            match tokio::task::spawn_blocking(move || PairedList::load(&d, s.as_ref())).await? {
                Ok(l) => l,
                // A cancelled Keychain prompt is not a corrupted pairing.
                // Leave both the list and keys intact and wait for an explicit retry.
                #[cfg(target_os = "macos")]
                Err(e @ PairedError::Store(link_trust::keystore::StoreError::Unavailable(_))) => {
                    return Err(e.into());
                }
                Err(e) => {
                    // Robustness 7: refuse everyone, never write over the file.
                    warn!("{e} ({})", e.code());
                    PairedList::refused(&dir, &e)
                }
            }
        };
        #[cfg(target_os = "macos")]
        mac_setup_step(b'3');
        let LoadedSettings {
            settings,
            refused: settings_refused,
            ..
        } = load_link_settings_checked(&dir);
        if let Some(r) = &settings_refused {
            warn!("{r}");
        }
        let device_name = opts.device_name.clone().unwrap_or_else(default_device_name);
        let app_version = opts
            .app_version
            .clone()
            .unwrap_or_else(|| crate::VERSION.to_string());
        let mut cfg = NodeConfig::new(dir.clone(), &device_name);
        cfg.app_version = app_version.clone();
        cfg.os_version = os_version();
        cfg.bind = opts.bind;
        cfg.portmap = opts.bind.is_none();
        cfg.link_scope = core_link_scope(settings.link_scope);
        // "Same network only": no introductions server at all (the node also binds
        // with no relay and no port mapping).
        cfg.introductions = if cfg.link_scope.is_local() {
            Introductions::Off
        } else {
            effective_introductions(&settings)
        };
        cfg.direct_only = settings.direct_only;
        cfg.bind_adapter = settings.bind_adapter.clone();
        // No link before the engines, the stream handler and the event dispatch are
        // wired (opened below): a link that came up first lost the other side's
        // journal, and a job resumed after a restart stayed at "running".
        cfg.hold_links = true;
        if let Some(n) = opts.test_fail_binds {
            cfg.test_fail_binds
                .store(n, std::sync::atomic::Ordering::SeqCst);
        }
        if opts.fast_timing {
            cfg.timing = fast_timing();
        }

        // Premium: the preview source until the account service can sign (D8).
        let now = unix_now();
        let own_proof = preview_account_proof(*identity.public().as_bytes(), now).ok();
        // A computer without Premium has no claim to show (test hook: Premium off).
        let claim = if opts.force_no_premium {
            None
        } else {
            preview_premium_claim(now).ok()
        };
        if own_proof.is_none() {
            warn!(
                "This build checks Evani Premium, and the account service is not available yet, \
                 so this computer can't link."
            );
        }
        let account = own_proof
            .as_ref()
            .map(|p| p.account.clone())
            .unwrap_or_else(|| PREVIEW_ACCOUNT.to_string());
        let own_claim = Arc::new(RwLock::new(claim.clone()));
        let ent = Arc::new(
            AccountChecks::new(account, own_claim.clone()).force_no_premium(opts.force_no_premium),
        );
        // Robustness 3: if the network isn't up yet (a start right after sign-in,
        // a wake, a network change), wait for it instead of exiting.
        let node = Node::start_retrying(
            cfg,
            identity.secret.clone(),
            paired.devices(),
            ent.clone() as Arc<dyn Entitlement>,
            |sentence, wait| {
                warn!("{sentence} Next try in {} s.", wait.as_secs().max(1));
            },
        )
        .await;
        node.set_trust_refused(paired.refusal().is_some());
        let open_now = agent.open_to_jobs();
        {
            let (p, c) = (own_proof.clone(), claim.clone());
            node.update_local(move |l| {
                l.account_proof = p;
                l.premium_claim = c;
                l.open = open_now;
            });
        }

        // Transfers.
        let expected = ExpectedTransfers::new();
        // App files (0.6.0) are taken only when the app expects them; job transfers
        // as before.
        let app_state = app::AppState::open(&dir)?;
        let mut hc = HubConfig::new(
            &device_name,
            dirs.cache.join("staging"),
            app_state.policy(expected.clone(), &device_name),
        );
        hc.cache = Cache::open(&dirs.cache.join("blobs"), settings.cache_cap_bytes)
            .inspect_err(|e| warn!("The transfer cache can't be used: {e}"))
            .ok();
        hc.speed_limit = settings.speed_limit_bytes_per_sec;
        let hub = TransferHub::new(hc).map_err(|e| anyhow::anyhow!("{e}"))?;

        // Jobs.
        let registry = Arc::new(Registry::builtin(ToolLocations::default()));
        let mut rc = RunnerConfig::new(dirs.jobs.clone());
        rc.cpu_percent = agent.settings().conditions.max_cpu_percent.clamp(1, 100);
        let runner = Arc::new(Runner::new(registry.clone(), rc));
        let paused = Arc::new(AtomicBool::new(false));
        let shared_env = Arc::new(SharedEnv::new(
            agent.clone(),
            ent.clone() as Arc<dyn Entitlement>,
            paused.clone(),
            dirs.jobs.clone(),
        ));
        {
            let (e, r, j) = (shared_env.clone(), registry.clone(), dirs.jobs.clone());
            tokio::task::spawn_blocking(move || e.refresh_capabilities(&r, j)).await?;
        }
        shared_env.start_sampler();

        // Screen sharing: off until the owner turns it on; only paired, trusted
        // computers on this network get an answer.
        let paired = Arc::new(Mutex::new(paired));
        let screen_share =
            screen::new_share(&device_name, screen::gate(paired.clone(), node.clone()));
        screen_share.set_quality(screen::load_quality(&dir));
        // Camera and microphone sharing (0.6.4): lent only where "Allow peripherals" says
        // so; only paired, trusted computers on the home network get an answer.
        let camera_share =
            camera::new_share(&device_name, camera::gate(paired.clone(), node.clone()));
        let mic_share = mic::new_share(&device_name, mic::gate(paired.clone(), node.clone()));
        let (link_states, link_states_rx) = tokio::sync::mpsc::unbounded_channel();

        let product = Arc::new_cyclic(|me| Product {
            agent: agent.clone(),
            node: node.clone(),
            dir: dir.clone(),
            device_name: device_name.clone(),
            app_version,
            releases: releases::Releases::default(),
            kept_key: Mutex::new(
                (identity.source != KeySource::Missing).then(|| identity.secret.clone()),
            ),
            identity,
            #[cfg(target_os = "macos")]
            mac_grouped: tokio::sync::Mutex::new(mac_grouped),
            store,
            paired,
            settings: Mutex::new(settings),
            settings_refused: Mutex::new(settings_refused),
            hub: hub.clone(),
            expected,
            registry,
            runner,
            shared_env,
            ledger: shared_ledger(1, 8),
            peers: Mutex::new(HashMap::new()),
            reports: Mutex::new(HashMap::new()),
            last_seen: Mutex::new(HashMap::new()),
            pairings: Mutex::new(BTreeMap::new()),
            requests: Mutex::new(HashMap::new()),
            keep_awake: Mutex::new(HashMap::new()),
            bus: EventBus::default(),
            paused,
            ent,
            own_proof,
            own_claim,
            discovery: Mutex::new(None),
            api: Mutex::new(None),
            firewall: Mutex::new(FirewallStatus::new(FirewallState::NotChecked)),
            screen: screen_share.clone(),
            screen_seen: screen::SeenSources::default(),
            screen_watches: screen::RunningWatches::default(),
            screen_sound: screen::SoundSharing::default(),
            auto_share: screen::AutoShare::load(&dir),
            camera: camera_share.clone(),
            camera_seen: screen::SeenSources::default(),
            camera_rx: camera::Receiving::new(camera::host_from_env()),
            mic: mic_share.clone(),
            mic_seen: mic::SeenMics::default(),
            mic_feeds: mic::Feeds::default(),
            mic_route: routing::Routing::open(&dir, &mic_share),
            peripherals: peripherals::Peripherals::open(&dir),
            input: link_input::InputService::new(
                link_input::InputConfig::new(&device_name),
                input::system(),
                Arc::new(input::AgentHost { p: me.clone() }),
            ),
            input_settings: Mutex::new(input::load_settings(&dir)),
            app: app_state,
            modules: link_modules::ModuleSet::new(
                link_modules::Links::new(node.clone()),
                crate::modules::all(&crate::modules::Parts {
                    product: me.clone(),
                    node: node.clone(),
                    hub: hub.clone(),
                    screen: screen_share.clone(),
                    camera: camera_share.clone(),
                    mic: mic_share.clone(),
                }),
            ),
            link_states,
            opts: opts.clone(),
            me: me.clone(),
        });

        // Every stream other than the control stream, every connection beside the link
        // and every job message go to the modules' instances.
        product.modules.start();
        product
            .modules
            .install_with_updates(Some(product.release_handler()));
        // Who each device is lent to, from the remembered switch, before any link.
        product.start_mic_route();
        product.start_peripherals();
        product.start_screen();
        product.start_camera();
        product.start_mic();
        product.start_input();
        // The other computer removed this one: drop the pin and the engine.
        {
            let weak = Arc::downgrade(&product);
            node.on_unpair(move |key| {
                if let Some(p) = weak.upgrade() {
                    p.forget_peer_locally(&key);
                }
            });
        }
        // Link events before the engines, so no `Ready` is missed.
        let events = node.subscribe();
        tokio::spawn(Self::link_state_events(
            Arc::downgrade(&product),
            link_states_rx,
        ));
        tokio::spawn(Self::dispatch(Arc::downgrade(&product), events));
        let devices: Vec<PairedDevice> = product.paired_list().devices().to_vec();
        for d in &devices {
            product.start_engine(d);
        }
        node.open_links();
        product.app_start();
        // Local discovery is best effort (no multicast on some networks).
        if opts.local_discovery {
            match LocalDiscovery::start(&node) {
                Ok(d) => *product.discovery.lock().unwrap_or_else(|p| p.into_inner()) = Some(d),
                Err(e) => info!("{e:#}"),
            }
        }
        {
            // The check takes a few seconds (PowerShell), so it runs off the main
            // loop, once now and then every few minutes: Windows can change the
            // network's profile while the agent runs.
            let weak = Arc::downgrade(&product);
            tokio::spawn(async move {
                loop {
                    let Ok(status) = tokio::task::spawn_blocking(firewall_status).await else {
                        return;
                    };
                    {
                        let Some(p) = weak.upgrade() else { return };
                        let mut now = p.firewall.lock().unwrap_or_else(|x| x.into_inner());
                        if *now != status {
                            if status.state == FirewallState::BlockedOnNetwork {
                                warn!("{}", status.text);
                            }
                            *now = status;
                        }
                    }
                    tokio::time::sleep(FIREWALL_RECHECK).await;
                }
            });
        }
        if cfg!(windows) {
            // Credential Manager can drop an entry just after it was written, or
            // later with several programs writing to it at once: look again a little
            // after the start, then every minute, and put back what it lost. (Not on
            // a Mac: the Keychain keeps what it is given, and a read can ask.)
            let weak = Arc::downgrade(&product);
            let (mut waits, every) = if opts.fast_timing {
                (Vec::new().into_iter(), SECRETS_RECHECK_FAST)
            } else {
                (SECRETS_CHECKS.to_vec().into_iter(), SECRETS_RECHECK)
            };
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(waits.next().unwrap_or(every)).await;
                    let Some(p) = weak.upgrade() else { return };
                    if p.store.is_closed() {
                        return;
                    }
                    p.check_secrets_kept().await;
                }
            });
        }
        if opts.start_api {
            let core = Arc::new(api::ProductCore(product.clone()));
            let mut sc = link_api::ServerConfig::new(dir.clone());
            sc.agent_version = product.app_version.clone();
            match link_api::ApiServer::start(sc, core).await {
                Ok(h) => *product.api.lock().unwrap_or_else(|p| p.into_inner()) = Some(h),
                Err(e) => warn!("{e}"),
            }
        }
        info!(
            "Evani.Link is ready on {} (key {}), {} paired computer(s). {}",
            product.device_name,
            fingerprint(&node.id()),
            devices.len(),
            product
                .node
                .config()
                .introductions
                .banner(!product.node.config().direct_only)
        );
        Ok(product)
    }

    pub(crate) fn paired_list(&self) -> std::sync::MutexGuard<'_, PairedList> {
        self.paired.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Checks the key store still has this computer's key and its paired list's seal
    /// key, and puts the same one back where the store says it has none (it can
    /// drop an entry with several programs writing to it at once). A key made for
    /// this run only is never written, and another key in the store never written
    /// over ([`link_trust::keystore::ensure_kept`]).
    pub(crate) async fn check_secrets_kept(&self) {
        let key = self
            .kept_key
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        // A copy, so the list isn't held while the store answers.
        let list = self.paired_list().clone();
        // Both at once: one put back is checked to stick for 1.5 s or more, and a
        // clean stop gives them only so long.
        let s = self.store.clone();
        let key = tokio::task::spawn_blocking(move || {
            key.map(|k| ("this computer's key", identity::ensure(s.as_ref(), &k)))
        });
        let s = self.store.clone();
        let seal = tokio::task::spawn_blocking(move || {
            list.ensure_seal_kept(s.as_ref())
                .map(|r| ("the paired list's seal key", r))
        });
        let (key, seal) = tokio::join!(key, seal);
        for (what, r) in [key, seal].into_iter().flatten().flatten() {
            match r {
                Ok(Ensured::Kept) => {}
                Ok(Ensured::PutBack(_)) => info!("The key store had lost {what}; it was put back."),
                Ok(Ensured::Differs) => {
                    warn!(
                        "The key store has another {what} than the one in use; it was left as it is."
                    )
                }
                Err(e) => info!("Couldn't check {what} in the key store this time: {e}"),
            }
        }
    }

    /// The plain sentence while the paired list is refused (robustness 7).
    pub fn pairings_refused(&self) -> Option<String> {
        self.paired_list().refusal().map(str::to_string)
    }

    /// "Remove all pairings" (`DELETE /v1/peers`): unpairs every computer (telling
    /// each reachable one, SPEC 2.5), then writes a fresh, empty list, which also
    /// ends a refused list (BUILD-PLAN M2 robustness 7). Returns how many were paired.
    pub(crate) async fn reset_pairings(&self) -> anyhow::Result<usize> {
        let keys = self.paired_list().keys();
        for key in &keys {
            self.unpair(key).await;
        }
        if self.identity.source == KeySource::Missing {
            // No pairing depends on the missing key any more: this run's key is
            // this computer's key from now on.
            let (s, k) = (self.store.clone(), self.identity.secret.clone());
            tokio::task::spawn_blocking(move || identity::keep(s.as_ref(), &k)).await??;
            *self.kept_key.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(self.identity.secret.clone());
            info!("This computer's key could not be found, so it now keeps a new one.");
        }
        let (d, s) = (self.dir.clone(), self.store.clone());
        let fresh =
            tokio::task::spawn_blocking(move || PairedList::reset(&d, s.as_ref())).await??;
        *self.paired_list() = fresh;
        self.node.set_trust_refused(false);
        info!("All pairings were removed ({} computer(s)).", keys.len());
        Ok(keys.len())
    }

    pub(crate) fn settings(&self) -> link_api::Settings {
        self.settings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The plain sentence while the link settings file can't be used (0.6.2, M1).
    pub fn settings_refused(&self) -> Option<String> {
        self.settings_refused
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Saves the settings. While the file can't be used ([`Product::settings_refused`])
    /// nothing is written over it: this refuses, unless `owner_chose_scope` (the
    /// owner chose "Same network only" or "Over the internet" again), when the
    /// damaged file is kept as [`LINK_SETTINGS_DAMAGED_FILE`] and new settings are
    /// written.
    pub(crate) fn set_settings_with(
        &self,
        s: link_api::Settings,
        owner_chose_scope: bool,
    ) -> std::io::Result<()> {
        let mut refused = self
            .settings_refused
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if refused.is_some() {
            if !owner_chose_scope {
                return Err(std::io::Error::other(
                    "the settings file can't be used, so nothing is saved over it",
                ));
            }
            let path = self.dir.join(LINK_SETTINGS_FILE);
            if path.exists() {
                std::fs::rename(&path, self.dir.join(LINK_SETTINGS_DAMAGED_FILE))?;
            }
        }
        save_link_settings(&self.dir, &s)?;
        if refused.take().is_some() {
            info!(
                "New link settings were saved ({}); the file that couldn't be used was kept as \
                 {LINK_SETTINGS_DAMAGED_FILE}.",
                s.link_scope.words()
            );
        }
        drop(refused);
        self.hub.set_speed_limit(s.speed_limit_bytes_per_sec);
        *self.settings.lock().unwrap_or_else(|p| p.into_inner()) = s;
        Ok(())
    }

    pub(crate) fn set_settings(&self, s: link_api::Settings) -> std::io::Result<()> {
        self.set_settings_with(s, false)
    }

    pub(crate) fn own_claim(&self) -> Option<PremiumClaim> {
        self.own_claim
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn last_seen(&self, key: &EndpointId) -> Option<u64> {
        self.last_seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .copied()
    }

    pub(crate) fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// This computer's `Hello` for pairing (SPEC 2.2 step 4).
    pub(crate) fn hello(&self) -> Hello {
        Hello {
            protocol: PROTOCOL_VERSION,
            app_version: self.app_version.clone(),
            os: std::env::consts::OS.into(),
            os_version: self.node.config().os_version.clone(),
            arch: std::env::consts::ARCH.into(),
            device_name: self.device_name.clone(),
            account_proof: self.own_proof.clone(),
            premium_claim: self.own_claim(),
            open: self.agent.open_to_jobs(),
            roster: None,
        }
    }

    /// Pins a newly paired computer and starts its link and engine.
    pub(crate) fn pin(&self, d: PairedDevice) -> anyhow::Result<()> {
        // The first pairing makes the list's seal key, which is checked to stick in
        // the key store (1.5 s or more): off the async threads' other work.
        slow::blocking_look(|| -> anyhow::Result<()> {
            let mut list = self.paired_list();
            list.pin(d.clone());
            list.save(self.store.as_ref())?;
            Ok(())
        })?;
        self.node.add_peer(&d);
        self.start_engine(&d);
        self.input_pairings_changed();
        self.agent.record(&crate::logs::RecordEvent::Connection {
            peer: d.fingerprint(),
            peer_name: d.name.clone(),
            change: crate::logs::ConnectionChange::Connected,
            path: crate::logs::PathType::None,
            signalling: false,
        });
        info!("Paired with {} (key {}).", d.name, d.fingerprint());
        Ok(())
    }

    /// Removes a pairing on this computer (SPEC 2.5): tells the other computer if it
    /// is reachable, deletes the pin, stops its engine.
    pub(crate) async fn unpair(&self, key: &EndpointId) -> Option<String> {
        let name = self.paired_list().get(key).map(|d| d.name.clone())?;
        self.node.unpair(key).await;
        self.forget_peer_locally(key);
        Some(name)
    }

    /// The pin is gone (here or on the other computer): save the list, stop the engine.
    fn forget_peer_locally(&self, key: &EndpointId) {
        {
            let mut list = self.paired_list();
            if list.unpin(key).is_some()
                && let Err(e) = list.save(self.store.as_ref())
            {
                warn!("{e}");
            }
        }
        self.jobs_forget(key);
        self.revoke_release(key);
        self.app_forget_peer(key);
        self.screen_watches.forget(key);
        self.screen_sound.forget(key);
        self.forget_auto_share(key);
        self.camera_forget(key);
        self.mic_forget(key);
        self.peripherals_forget(key);
        self.publish_after_links(Event::PeerRemoved {
            peer_id: convert::device_id(key),
        });
        self.input_pairings_changed();
    }

    /// Publishes `ev`, an event about a paired computer's link, behind the link events
    /// already on their way ([`Product::link_state_events`]), so it never overtakes one
    /// of them.
    fn publish_after_links(&self, ev: Event) {
        if let Err(back) = self.link_states.send(LinkStateNote::Event(ev))
            && let LinkStateNote::Event(ev) = back.0
        {
            self.bus.publish(ev);
        }
    }

    /// Link events → the engines and the API's events. This loop never waits for a
    /// module: each change and message is put on the lane of each module it is for and
    /// the computer it is about ([`link_modules::ModuleSet`]), so a module that is slow,
    /// stuck or failed holds up only its own work from that computer, and one computer's
    /// work for one module keeps its order whichever transport carries it.
    async fn dispatch(me: Weak<Product>, mut rx: tokio::sync::broadcast::Receiver<NodeEvent>) {
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    warn!("missed {n} link events; refreshing");
                    let Some(p) = me.upgrade() else { return };
                    for st in p.node.peers() {
                        p.on_peer_status(&st, false);
                    }
                    continue;
                }
                Err(_) => return,
            };
            let Some(p) = me.upgrade() else { return };
            match ev {
                NodeEvent::Peer(st) => {
                    // Jobs first (the API's link event waits for it), then every other
                    // module's instance on the peer's transport, each on its module's
                    // lane for the peer.
                    p.on_peer_status(&st, true);
                    p.modules.on_peer_where(&st, |m| m != ModuleId::Jobs);
                }
                NodeEvent::Message { peer, msg } => {
                    // The core passes on only job messages and reports: the jobs
                    // module's instance on the peer's transport takes them, in order with
                    // the peer's link changes and earlier messages, on either transport
                    // (while it is off or has failed, they are dropped, as for a
                    // computer without jobs).
                    p.modules.on_message(peer, &msg);
                }
                NodeEvent::Unpaired { peer, name } => {
                    info!("{name} removed this computer from its paired computers.");
                    p.publish_after_links(Event::PeerRemoved {
                        peer_id: convert::device_id(&peer),
                    });
                }
                NodeEvent::RefusedUnknown { key } => {
                    // Robustness 7: the core sends this at most once per key per
                    // 10 minutes; the window shows one card and never pairs from it.
                    p.bus.publish(Event::UnknownPeer {
                        fingerprint: fingerprint(&key),
                        at_unix: unix_now(),
                    });
                }
                NodeEvent::Refused { key, peer, code } => {
                    let paired = p.paired_list().get(&key).is_some();
                    p.publish_after_links(Event::LinkRefused {
                        peer_id: paired.then(|| convert::device_id(&key)),
                        peer_name: peer,
                        code: code.as_str().to_string(),
                        sentence: code.sentence().to_string(),
                    });
                }
                NodeEvent::WaitingForNetwork { sentence, .. } => warn!("{sentence}"),
                NodeEvent::NetworkBack => info!("The network is back."),
            }
        }
    }

    /// A link changed: jobs hear it, and then the API's link event goes out (and, with
    /// `peripherals`, "Allow peripherals" is said again right after it).
    fn on_peer_status(&self, st: &link_core::node::PeerStatus, peripherals: bool) {
        if st.state != LinkState::Ready
            || !matches!(
                st.path,
                link_core::node::PathStatus::DirectSameNetwork
                    | link_core::node::PathStatus::DirectThisComputer
            )
        {
            self.revoke_release(&st.key);
        }
        if st.state == LinkState::Ready {
            self.last_seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(st.key, unix_now());
        }
        // The job engine hears the change before the API's event, which says
        // "connecting" while the engine hasn't been told the link is up.
        let jobs_heard = self.modules.on_peer_where(st, |m| m == ModuleId::Jobs);
        let _ = self.link_states.send(LinkStateNote::Change {
            status: st.clone(),
            jobs_heard,
            peripherals,
        });
    }

    /// The API's link events, in the order the changes came: each once the jobs module
    /// has heard its change (it then knows the link is up), but never more than
    /// [`JOBS_FIRST`] later; while jobs is behind, the events go out without waiting
    /// until it has caught up. A computer removed or refused goes out in its place
    /// among them.
    async fn link_state_events(
        me: Weak<Product>,
        mut rx: tokio::sync::mpsc::UnboundedReceiver<LinkStateNote>,
    ) {
        let mut behind = false;
        while let Some(note) = rx.recv().await {
            let (status, mut jobs_heard, peripherals) = match note {
                LinkStateNote::Change {
                    status,
                    jobs_heard,
                    peripherals,
                } => (status, jobs_heard, peripherals),
                LinkStateNote::Event(ev) => {
                    let Some(p) = me.upgrade() else { return };
                    p.bus.publish(ev);
                    continue;
                }
            };
            if behind {
                behind = !jobs_heard.done();
            } else if tokio::time::timeout(JOBS_FIRST, jobs_heard.wait())
                .await
                .is_err()
            {
                behind = true;
                info!(
                    "Evani.Link's jobs took over {} s to hear a link change; the link is shown \
                     without waiting for them until they catch up.",
                    JOBS_FIRST.as_secs()
                );
            }
            let Some(p) = me.upgrade() else { return };
            if let Some(peer) = p.api_peer(&status) {
                p.bus.publish(Event::LinkState {
                    peer: Box::new(peer),
                });
            }
            if peripherals {
                p.peripherals_on_peer(&status);
            }
        }
    }

    /// One peer in the API's words.
    pub(crate) fn api_peer(&self, st: &link_core::node::PeerStatus) -> Option<link_api::Peer> {
        let paired_at = self.paired_list().get(&st.key).map(|d| d.paired_at)?;
        let reports = self.reports(&st.key);
        Some(convert::peer(
            st,
            fingerprint(&st.key),
            paired_at,
            self.last_seen(&st.key),
            reports.as_ref(),
        ))
    }

    /// "Open to jobs" or Paused changed: tell the peers and the engines.
    pub(crate) async fn open_changed(&self) {
        let open = self.shared_env.open_settings().open;
        self.node.update_local(|l| l.open = open);
        for (_, e) in self.engines() {
            let _ = e.refresh().await;
        }
    }

    /// OS sleep (SPEC 8.1): engines pause, transfers stop at a chunk boundary,
    /// `Goodbye (sleeping)` to every peer. Quick: the system sleeps after 1.5 s.
    pub async fn sleep(&self) {
        let engines = self.engines();
        let pause = async {
            for (_, e) in &engines {
                let _ = e.going_to_sleep().await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(700), pause).await;
        self.hub.interrupt_all();
        let _ = tokio::time::timeout(
            Duration::from_millis(600),
            self.node.goodbye_all(GoodbyeReason::Sleeping),
        )
        .await;
    }

    /// OS wake or network change: rediscover every peer (M2 hook).
    pub async fn wake(&self) {
        self.node.network_changed().await;
        for (_, e) in self.engines() {
            let _ = e.refresh().await;
        }
    }

    /// Clean stop: `Goodbye (quitting)`, engines, the API, then the endpoint.
    pub async fn stop(&self) {
        self.screen_watches.close();
        self.screen_sound.close();
        // Once this stop ends, or is cut short, nothing more is written to the key
        // store: a check still running then writes no more, so `uninstall --purge`
        // after the stop is final.
        let _closing = self.store.closing();
        // The next start must find this computer's key and seal key: a last check
        // that the key store still has them, alongside the goodbyes (a few ms;
        // bounded on a stuck store).
        let last_check = self
            .me
            .upgrade()
            .filter(|_| cfg!(windows))
            .map(|p| tokio::spawn(async move { p.check_secrets_kept().await }));
        // Every module instance stops and every module closes, before the links go:
        // watchers see "closing", every injected key is let go (`modules/input`).
        self.modules.stop();
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.node.goodbye_all(GoodbyeReason::Quitting),
        )
        .await;
        self.jobs_shutdown().await;
        let api = self.api.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(a) = api {
            a.shutdown().await;
        }
        if let Some(d) = self
            .discovery
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            d.stop();
        }
        self.node.shutdown().await;
        if let Some(check) = last_check
            && tokio::time::timeout(SECRETS_STOP_CHECK, check)
                .await
                .is_err()
        {
            info!("The key store didn't answer the last check of this computer's keys in time.");
        }
    }

    pub(crate) fn opts(&self) -> &ProductOptions {
        &self.opts
    }
}

/// How long a relink waits for the old links' last tasks to let go.
const RELINK_DRAIN: Duration = Duration::from_secs(10);

/// The product as the agent's hooks.
#[derive(Default)]
pub struct ProductHooks {
    opts: ProductOptions,
    product: Option<Arc<Product>>,
}

impl ProductHooks {
    pub fn new(opts: ProductOptions) -> Self {
        ProductHooks {
            opts,
            product: None,
        }
    }

    pub fn product(&self) -> Option<Arc<Product>> {
        self.product.clone()
    }
}

impl AgentHooks for ProductHooks {
    async fn on_started(&mut self, agent: &Agent) {
        match Product::start(agent.clone(), self.opts.clone()).await {
            Ok(p) => self.product = Some(p),
            Err(e) => {
                tracing::error!("Evani.Link couldn't start its links: {e:#}");
                agent.request_shutdown();
            }
        }
    }

    async fn on_relink(&mut self, agent: &Agent) {
        let Some(old) = self.product.take() else {
            return;
        };
        info!(
            "Same network only: Evani.Link starts its links again, with no relay, no router \
             port mapping and no introductions."
        );
        // The port mapping went when the scope was chosen; this is for a relink
        // asked for any other way.
        old.node.release_port_mapping().await;
        old.stop().await;
        // Every task of the old links holds it only weakly or briefly: wait for it
        // to go, so two never use the same folders at once.
        let gone = Arc::downgrade(&old);
        drop(old);
        let until = std::time::Instant::now() + RELINK_DRAIN;
        while gone.strong_count() > 0 && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if gone.strong_count() > 0 {
            warn!("The old links took a while to stop; starting the new ones anyway.");
        }
        match Product::start(agent.clone(), self.opts.clone()).await {
            Ok(p) => {
                info!("Links: {}.", p.settings().link_scope.words());
                self.product = Some(p);
            }
            Err(e) => {
                tracing::error!("Evani.Link couldn't start its links again: {e:#}");
                agent.request_shutdown();
            }
        }
    }

    async fn on_os_event(&mut self, _agent: &Agent, event: OsEvent) {
        let Some(p) = self.product.clone() else {
            return;
        };
        match event {
            OsEvent::Suspend => p.sleep().await,
            OsEvent::Resume | OsEvent::NetworkChanged | OsEvent::ClockJump | OsEvent::LateTick => {
                p.wake().await
            }
            _ => {}
        }
    }

    async fn on_shutdown(&mut self, _agent: &Agent, reason: ShutdownReason) {
        if let Some(p) = self.product.take() {
            info!("{}", reason.sentence());
            p.stop().await;
        }
    }
}

/// Removes this settings folder's secrets from the key store (the device key and
/// the paired-list seal): `uninstall --purge` and the tests' clean-up.
pub fn forget_secrets(config_dir: &Path) -> Result<(), link_trust::keystore::StoreError> {
    let store = OsStore::for_config_dir(config_dir);
    identity::forget(&store)?;
    store.delete(link_trust::paired::SEAL_KEY)?;
    #[cfg(target_os = "macos")]
    link_trust::paired::mac_keys::purge(config_dir)?;
    Ok(())
}

#[cfg(test)]
mod link_scope_tests {
    use super::*;

    use link_api::LinkScope::{Internet, Local};

    const OLD_BUILT_IN: &str = r#"{"introductions":{"choice":"built_in","servers":[]},"direct_only":true,
        "own_relay_url":null,"never_use_signalling":false,"ask_before_peer_update":false,
        "retention_days":7,"cache_cap_bytes":20000000000,"speed_limit_bytes_per_sec":null,
        "keep_awake_for_jobs":true}"#;
    /// The owner's private two-PC relay trial, as 0.5.3 to 0.6.1 saved it.
    const OLD_RELAY_TRIAL: &str = r#"{"introductions":{"choice":"own","servers":["https://relay.evani.app/"]},
        "direct_only":false,"own_relay_url":"https://relay.evani.app/","never_use_signalling":false,
        "ask_before_peer_update":false,"retention_days":7,"cache_cap_bytes":20000000000,
        "speed_limit_bytes_per_sec":null,"keep_awake_for_jobs":true}"#;

    fn file(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(LINK_SETTINGS_FILE)).unwrap()
    }

    /// 0.6.1: "Same network only" is saved with the link settings and read back at
    /// the next start. 0.6.2 (S1): no file starts "Same network only".
    #[test]
    fn link_scope_is_saved_and_survives_a_restart() {
        let t = crate::testutil::test_dir();
        let dir = t.path();
        let none = load_link_settings_checked(dir);
        assert_eq!(none.settings.link_scope, Local);
        assert!(none.refused.is_none() && !none.migrated);
        assert!(!dir.join(LINK_SETTINGS_FILE).exists(), "nothing written");
        let s = link_api::Settings {
            link_scope: Internet,
            ..Default::default()
        };
        save_link_settings(dir, &s).unwrap();
        let text = file(dir);
        assert!(text.contains("\"link_scope\": \"internet\""), "{text}");
        assert!(text.contains("\"settings_version\": 2"), "{text}");
        let back = load_link_settings_checked(dir);
        assert_eq!(back.settings.link_scope, Internet, "the owner's choice");
        assert!(!back.migrated);
        save_link_settings(
            dir,
            &link_api::Settings {
                link_scope: Local,
                ..Default::default()
            },
        )
        .unwrap();
        let back = load_link_settings(dir);
        assert_eq!(back.link_scope, Local);
        assert_eq!(
            core_link_scope(back.link_scope),
            link_core::scope::LinkScope::Local
        );
        assert_eq!(api_link_scope(core_link_scope(Internet)), Internet);
        assert_eq!(
            link_api::SETTINGS_VERSION,
            link_core::scope::SETTINGS_VERSION,
            "link-api and link-core agree on the settings version"
        );
    }

    /// 0.6.2 (S1): a file saved before 0.6.2 moves once. Every PC goes to "Same
    /// network only", except the owner's private relay trial (introductions
    /// "own"), which moves once to an explicit "Over the internet".
    #[test]
    fn older_files_move_once_and_only_the_relay_trial_keeps_internet() {
        // An ordinary PC, 0.5.3's file (no link_scope).
        let t = crate::testutil::test_dir();
        let dir = t.path();
        std::fs::write(dir.join(LINK_SETTINGS_FILE), OLD_BUILT_IN).unwrap();
        let first = load_link_settings_checked(dir);
        assert_eq!(first.settings.link_scope, Local);
        assert!(first.migrated && first.refused.is_none());
        let text = file(dir);
        assert!(text.contains("\"link_scope\": \"local\""), "{text}");
        assert!(text.contains("\"settings_version\": 2"), "{text}");
        assert!(
            text.contains("\"retention_days\": 7"),
            "other settings kept: {text}"
        );
        let again = load_link_settings_checked(dir);
        assert_eq!(again.settings.link_scope, Local);
        assert!(!again.migrated, "only once");
        // An ordinary PC whose 0.6.1 wrote "internet" (it wrote it into every file).
        std::fs::write(
            dir.join(LINK_SETTINGS_FILE),
            OLD_BUILT_IN.replace(
                "\"keep_awake_for_jobs\":true",
                "\"keep_awake_for_jobs\":true,\"link_scope\":\"internet\"",
            ),
        )
        .unwrap();
        assert_eq!(load_link_settings(dir).link_scope, Local);

        // The relay-trial PC.
        let t = crate::testutil::test_dir();
        let dir = t.path();
        std::fs::write(dir.join(LINK_SETTINGS_FILE), OLD_RELAY_TRIAL).unwrap();
        let first = load_link_settings_checked(dir);
        assert_eq!(
            first.settings.link_scope, Internet,
            "the relay trial keeps working"
        );
        assert!(first.migrated);
        let text = file(dir);
        assert!(
            text.contains("\"link_scope\": \"internet\""),
            "explicit: {text}"
        );
        assert!(text.contains("\"settings_version\": 2"), "{text}");
        assert!(text.contains("relay.evani.app"), "{text}");
        let again = load_link_settings_checked(dir);
        assert_eq!(again.settings.link_scope, Internet);
        assert!(!again.migrated, "it moves only once");
        // From then on it is the owner's choice like any other: "local" stays local.
        save_link_settings(
            dir,
            &link_api::Settings {
                link_scope: Local,
                ..again.settings
            },
        )
        .unwrap();
        assert_eq!(load_link_settings(dir).link_scope, Local);
    }

    /// 0.6.2 (M1): a settings file that is there but can't be read or trusted
    /// starts "Same network only" (no introductions, no relay, no port mapping) and
    /// is left exactly as it is.
    #[test]
    fn a_damaged_or_unreadable_settings_file_starts_local_and_is_left_alone() {
        let t = crate::testutil::test_dir();
        let dir = t.path();
        let good = serde_json::to_string(&link_api::Settings {
            link_scope: Internet,
            ..Default::default()
        })
        .unwrap();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("truncated", good.as_bytes()[..good.len() / 2].to_vec()),
            ("not JSON", b"{ this is not json".to_vec()),
            ("empty", Vec::new()),
            ("not text", vec![0xff, 0xfe, b'{', 0x00, 0x80]),
            (
                "unknown link_scope",
                good.replace("\"internet\"", "\"tailnet\"").into_bytes(),
            ),
            (
                "unknown value in another field",
                good.replace("\"normal\"", "\"trace\"").into_bytes(),
            ),
            (
                "wrong type in another field",
                good.replace("\"retention_days\":7", "\"retention_days\":\"7\"")
                    .into_bytes(),
            ),
            (
                "an old file with an unknown value elsewhere",
                OLD_RELAY_TRIAL
                    .replace("\"direct_only\":false", "\"direct_only\":\"no\"")
                    .into_bytes(),
            ),
        ];
        for (what, bytes) in cases {
            assert_ne!(bytes, good.as_bytes(), "{what}: the case changes the file");
            std::fs::write(dir.join(LINK_SETTINGS_FILE), &bytes).unwrap();
            let l = load_link_settings_checked(dir);
            assert_eq!(l.settings.link_scope, Local, "{what}");
            assert!(l.refused.is_some(), "{what}");
            assert!(!l.migrated, "{what}");
            assert_eq!(
                link_core::scope::LinkScope::Local,
                core_link_scope(l.settings.link_scope)
            );
            assert_eq!(
                std::fs::read(dir.join(LINK_SETTINGS_FILE)).unwrap(),
                bytes,
                "{what}: the file is left as it was"
            );
        }
        // Unreadable: the name is taken by a folder.
        std::fs::remove_file(dir.join(LINK_SETTINGS_FILE)).unwrap();
        std::fs::create_dir(dir.join(LINK_SETTINGS_FILE)).unwrap();
        let l = load_link_settings_checked(dir);
        assert_eq!(l.settings.link_scope, Local);
        let words = l.refused.unwrap();
        assert!(words.contains("can't be read"), "{words}");
        assert!(dir.join(LINK_SETTINGS_FILE).is_dir(), "left alone");
        // With these settings the node binds with no relay, no port mapping and no
        // introductions.
        let mut cfg = NodeConfig::new(dir.to_path_buf(), "x");
        cfg.link_scope = core_link_scope(l.settings.link_scope);
        assert!(matches!(cfg.relay_mode(), iroh::RelayMode::Disabled));
        assert!(!cfg.portmap_on());
    }
}
