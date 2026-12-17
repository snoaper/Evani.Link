//! One long-lived link per paired computer (BUILD-PLAN M2; SPEC 1.4, 1.5, 3.1, 8).
//!
//! A [`Node`] owns this computer's Iroh endpoint and runs one session per paired
//! computer, for any number of them. Each session:
//!
//! - dials the peer (remembered addresses, local discovery, the introductions
//!   setting) and answers it, and keeps exactly one connection per pair: when both
//!   sides dial at once, the connection dialled by the lower device key wins and the
//!   other is closed (both sides apply the same rule, so they agree);
//! - opens no application stream until the selected path is direct, unless "Direct
//!   only" is off (SPEC 3.1 step 3), and closes the link if a relay is selected
//!   afterwards or carries one application frame;
//! - runs the handshake of SPEC 3.1 on a long-lived control stream, then keep-alive
//!   every 5 s, "reconnecting" after 15 s in which nothing at all was received on
//!   the connection (any stream counts, plan 1.1 robustness 1), and reconnects at
//!   once, then on the schedule of [`crate::retry`] (robustness 2); the handshake
//!   has a hard 30 s limit (`handshake_timeout`);
//! - routes other streams (jobs, transfers, updates) to a [`StreamHandler`] by their
//!   first byte ([`link_proto::StreamKind`]), only while the link is up and direct;
//! - writes one line per attempt to the connection log.
//!
//! The spike's protocol 1 is refused with its own plain message: a spike dialling
//! this node gets a protocol 1 `Hello` saying "protocol 2" and the version-mismatch
//! close, so it prints its "must run the same version" sentence and sends nothing.

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::Context;
#[cfg(not(feature = "release-hints"))]
use iroh::address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey, Watcher,
    endpoint::{
        ConnectOptions, Connection, PortmapperConfig, QuicTransportConfig, RecvStream, SendStream,
        VarInt, presets,
    },
};
use link_proto::{
    DeclineReason, GoodbyeReason, Hello, JobId, MAX_FRAME, Msg, StreamKind, close_code,
    frame::{read_frame, write_frame},
};
use link_trust::paired::PairedDevice;
use n0_future::StreamExt;
use tokio::sync::{broadcast, mpsc, watch};

use crate::{
    adapters::{self, BindPlan},
    connlog::{ConnLog, Outcome, Record},
    handshake::{self, Entitlement, HelloOutcome, LinkEvent, LinkState, Refused},
    intro::Introductions,
    liveness::{self, Liveness},
    path::{self, PathKind, Scope},
    refusal::RefusalCode,
    remembered::Remembered,
    retry::{self, RetryPlan},
    scope::{self, LinkScope, OffNetwork, ScopeGuard, Verdict},
};

/// Timings of SPEC 1.5 (proposed values; tests shorten them).
#[derive(Debug, Clone)]
pub struct Timing {
    pub keepalive: Duration,
    pub silence: Duration,
    /// After this long without a direct path the link shows "Waiting for a direct
    /// path" and the attempt is logged as `no_direct_path` (it keeps trying).
    pub direct_wait: Duration,
    pub connect_timeout: Duration,
    pub hello_timeout: Duration,
    /// When to try a lost link again (plan 1.1 robustness 2).
    pub retry: RetryPlan,
    /// Hard limit from the first direct path to `ready` or `update needed`
    /// (robustness 1). After it the connection closes with `handshake_timeout`.
    pub handshake_limit: Duration,
    /// How often the silence timer is checked (finer than the keep-alive, so a
    /// silent peer is noticed within about 1 s of the limit).
    pub liveness_check: Duration,
    /// TEST ONLY: send no keep-alive and answer none, so the other side hears this
    /// one only through other streams (BUILD-PLAN M2 check 10, M6 check 15).
    pub mute_keepalive: bool,
    /// TEST ONLY: wait this long before sending `Hello` (a peer that stalls in
    /// the handshake, BUILD-PLAN M2 check 11).
    pub test_hello_delay: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(5),
            silence: Duration::from_secs(15),
            direct_wait: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(20),
            hello_timeout: Duration::from_secs(30),
            retry: RetryPlan::default(),
            handshake_limit: liveness::HANDSHAKE_LIMIT,
            liveness_check: Duration::from_secs(1),
            mute_keepalive: false,
            test_hello_delay: Duration::ZERO,
        }
    }
}

/// How a node starts.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub config_dir: PathBuf,
    pub device_name: String,
    pub app_version: String,
    pub os_version: String,
    /// Bind to this one address instead of all interfaces (tests use 127.0.0.1:0).
    pub bind: Option<SocketAddr>,
    pub introductions: Introductions,
    /// "Direct only" (SPEC 6.3). On by default.
    pub direct_only: bool,
    /// Ask the home router for a port mapping (UPnP, NAT-PMP, PCP).
    pub portmap: bool,
    pub timing: Timing,
    /// TEST ONLY: accept a throwaway local relay's self-signed certificate.
    pub insecure_relay_tls: bool,
    /// "Use only this network adapter" (robustness 4): its name, or `None` for any.
    pub bind_adapter: Option<String>,
    /// TEST ONLY: the next this-many binds fail as if the network were not up yet
    /// (BUILD-PLAN M2 check 15, M3 check 11). Shared, so a test can set it later.
    pub test_fail_binds: Arc<AtomicU32>,
    /// Hold every link (no dialling, no answering) until [`Node::open_links`]: the
    /// agent sets this so a link can't come up before its job engines and stream
    /// handler are wired (a link that came up first lost the other side's journal
    /// and left a restarted job stuck at "running").
    pub hold_links: bool,
    /// "Same network only" or "Over the internet" (0.6.1). `Local` by default
    /// (0.6.2: public internet linking stays off until the owner chooses it). Can
    /// be changed while running with [`Node::set_link_scope`]; the relay, port
    /// mapping and introductions it switches off at bind time come back at the
    /// next start (the agent starts its links again at once when the owner
    /// narrows to "Same network only", see [`Node::release_port_mapping`]).
    pub link_scope: LinkScope,
}

impl NodeConfig {
    pub fn new(config_dir: PathBuf, device_name: impl Into<String>) -> Self {
        Self {
            config_dir,
            device_name: device_name.into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            os_version: String::new(),
            bind: None,
            introductions: Introductions::Off,
            direct_only: true,
            portmap: true,
            timing: Timing::default(),
            insecure_relay_tls: false,
            bind_adapter: None,
            test_fail_binds: Arc::new(AtomicU32::new(0)),
            hold_links: false,
            link_scope: LinkScope::Local,
        }
    }

    /// Job data may go through a relay only with "Direct only" off AND the owner's own
    /// relay; n0's public servers never carry data.
    pub fn relay_for_data(&self) -> bool {
        !self.link_scope.is_local()
            && !self.direct_only
            && matches!(self.introductions, Introductions::Own(_))
    }

    /// The relay mode the endpoint is bound with: none at all with "Same network
    /// only", so no relay or introductions server is ever contacted.
    pub fn relay_mode(&self) -> iroh::RelayMode {
        if self.link_scope.is_local() {
            iroh::RelayMode::Disabled
        } else {
            self.introductions.relay_mode()
        }
    }

    /// Port mapping (UPnP, NAT-PMP, PCP) opens a way in from the internet: off with
    /// "Same network only".
    pub fn portmap_on(&self) -> bool {
        self.portmap && !self.link_scope.is_local()
    }
}

/// The path a peer's link is on, in the words of SPEC 1.5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStatus {
    DirectThisComputer,
    DirectSameNetwork,
    DirectInternet,
    Relayed,
    /// Paired and trying, with the reason in plain words.
    Waiting(String),
    AsleepOffline,
}

impl PathStatus {
    /// SPEC 1.5 wording (plus "Direct, this computer" for loopback tests).
    pub fn label(&self) -> &'static str {
        match self {
            PathStatus::DirectThisComputer => "Direct, this computer",
            PathStatus::DirectSameNetwork => "Direct, same network",
            PathStatus::DirectInternet => "Direct, internet",
            PathStatus::Relayed => "Relayed (your relay)",
            PathStatus::Waiting(_) => "Waiting for a direct path",
            PathStatus::AsleepOffline => "Asleep / offline",
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            PathStatus::Waiting(r) => Some(r),
            _ => None,
        }
    }

    fn from_kind(k: &PathKind) -> Option<Self> {
        match k {
            // The owner's place override (and the test hook) apply here, so the
            // status, screen sharing and shared input all agree.
            PathKind::Direct(sa) => Some(match path::link_scope(sa.ip()) {
                Scope::ThisComputer => PathStatus::DirectThisComputer,
                Scope::SameNetwork => PathStatus::DirectSameNetwork,
                Scope::Internet => PathStatus::DirectInternet,
            }),
            PathKind::Relayed(_) => Some(PathStatus::Relayed),
            _ => None,
        }
    }

    fn outcome(&self) -> Outcome {
        match self {
            PathStatus::DirectThisComputer => Outcome::DirectThisComputer,
            PathStatus::DirectSameNetwork => Outcome::DirectSameNetwork,
            PathStatus::DirectInternet => Outcome::DirectInternet,
            PathStatus::Relayed => Outcome::RelayedOwn,
            PathStatus::Waiting(_) => Outcome::NoDirectPath,
            PathStatus::AsleepOffline => Outcome::Failed,
        }
    }
}

/// What the node knows about one paired computer.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerStatus {
    pub key: EndpointId,
    pub name: String,
    pub state: LinkState,
    pub path: PathStatus,
    /// The introductions server was used to set up the current connection.
    pub signalling_used: bool,
    /// The other computer's app version, from its last `Hello`.
    pub version: Option<String>,
    pub os: Option<String>,
    /// The other computer is open to jobs (its own state).
    pub open: bool,
    /// The plain sentence for the current state, if any (update needed, Premium needed...).
    pub detail: Option<String>,
    /// When the next connection attempt starts, while not linked (robustness 2).
    /// `None` while linked or while no attempt is planned.
    pub next_attempt_at: Option<SystemTime>,
    /// Attempts made in the current outage (0 while linked).
    pub attempt: u32,
    /// The typed reason of the last refusal on this link, if any (robustness 9).
    pub refusal: Option<RefusalCode>,
}

impl PeerStatus {
    /// Whole seconds until the next attempt (0 if it is due or running).
    pub fn retry_in_secs(&self, now: SystemTime) -> Option<u64> {
        self.next_attempt_at.map(|t| {
            t.duration_since(now)
                .map(|d| d.as_secs_f64().ceil() as u64)
                .unwrap_or(0)
        })
    }
}

/// Events the node sends to whoever drives it (the agent, tests).
// `Msg` and `PeerStatus` are big; each event is cloned once per listener.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum NodeEvent {
    /// A peer's state, path or details changed.
    Peer(PeerStatus),
    /// A control message from a peer that the link state allows.
    Message { peer: EndpointId, msg: Msg },
    /// A peer removed this computer (SPEC 2.5). The pin is already gone here.
    Unpaired { peer: EndpointId, name: String },
    /// A connection from a computer that is not paired was refused. Sent at most
    /// once per key per 10 minutes ([`UNKNOWN_PEER_QUIET`]); the core never admits
    /// it and never asks again (the UI decides, robustness 7).
    RefusedUnknown { key: EndpointId },
    /// A link (or a dial) was refused with a typed reason (robustness 9). `peer`
    /// is the paired computer's name if the key is one.
    Refused {
        key: EndpointId,
        peer: Option<String>,
        code: RefusalCode,
    },
    /// Binding the network socket failed (network not up yet after a wake or a
    /// network change): "Waiting for the network", retrying (robustness 3).
    WaitingForNetwork {
        sentence: String,
        retry_in: Duration,
    },
    /// The socket is bound again after [`NodeEvent::WaitingForNetwork`].
    NetworkBack,
}

/// An unknown key that knocked is reported once, then not again for this long.
pub const UNKNOWN_PEER_QUIET: Duration = Duration::from_secs(10 * 60);

/// A refused incoming connection's full "Same network only" detail
/// ([`ScopeGuard::explain`]) is logged at most this often: any computer that can
/// reach this one can knock before its key is looked at, and the detail reads the
/// adapter list and writes a long line. The refusal itself is always logged.
const REFUSED_DETAIL_EVERY: Duration = Duration::from_secs(10);

static REFUSED_DETAIL_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Whether the detail is due now (and, if so, marks it logged).
fn detail_due(slot: &Mutex<Option<Instant>>, every: Duration) -> bool {
    let mut at = slot.lock().unwrap_or_else(|p| p.into_inner());
    match *at {
        Some(t) if t.elapsed() < every => false,
        _ => {
            *at = Some(Instant::now());
            true
        }
    }
}

/// The sentence while the network socket cannot be opened.
pub const WAITING_FOR_NETWORK: &str = "Waiting for the network. Evani.Link keeps trying by itself.";

/// Delays between bind attempts after a failure: 1, 2, 5, 10 s, then every 30 s.
pub const BIND_RETRY: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
pub const BIND_RETRY_AFTER: Duration = Duration::from_secs(30);

/// Test discovery hook: extra addresses for a peer, asked again on every attempt
/// (the second argument is the attempt number in the current outage, from 1).
pub type LookupHook = Arc<dyn Fn(EndpointId, u32) -> Vec<SocketAddr> + Send + Sync>;

/// Streams other than the control stream, handed over after their first byte.
pub trait StreamHandler: Send + Sync {
    fn on_bi(&self, peer: EndpointId, kind: StreamKind, send: SendStream, recv: RecvStream);
    fn on_uni(&self, peer: EndpointId, kind: StreamKind, recv: RecvStream);
}

/// What this computer says about itself in `Hello` and reports.
#[derive(Debug, Clone, Default)]
pub struct LocalInfo {
    pub open: bool,
    pub account_proof: Option<link_proto::AccountProof>,
    pub premium_claim: Option<link_proto::PremiumClaim>,
    pub roster: Option<[u8; 32]>,
    /// Sent right after the handshake reaches `ready` (SPEC 3.1 step 8).
    pub capabilities: Option<link_proto::CapabilityReport>,
    pub resources: Option<link_proto::ResourceReport>,
    pub open_state: Option<link_proto::OpenState>,
}

#[allow(clippy::large_enum_variant)]
enum Cmd {
    Send(Msg, tokio::sync::oneshot::Sender<anyhow::Result<()>>),
    Goodbye(GoodbyeReason),
    Unpair,
    NetworkChanged,
    Stop,
}

struct ConnOffer {
    conn: Connection,
    dialled_by_us: bool,
}

struct PeerSlot {
    cmd: mpsc::Sender<Cmd>,
    offers: mpsc::Sender<ConnOffer>,
    status: watch::Receiver<PeerStatus>,
    task: tokio::task::JoinHandle<()>,
}

/// Called with the key of a peer that unpaired this computer.
type UnpairHook = Box<dyn Fn(EndpointId) + Send + Sync>;

/// Called with every screen connection ([`link_proto::SCREEN_ALPN`]) a pinned
/// computer opens: its key and the connection.
pub type ScreenConnHandler = Arc<dyn Fn(EndpointId, Connection) + Send + Sync>;

struct Inner {
    ep: Endpoint,
    cfg: NodeConfig,
    me: EndpointId,
    peers: Mutex<HashMap<EndpointId, PeerSlot>>,
    events: broadcast::Sender<NodeEvent>,
    ent: Arc<dyn Entitlement>,
    local: watch::Sender<LocalInfo>,
    handler: RwLock<Option<Arc<dyn StreamHandler>>>,
    connlog: ConnLog,
    remembered: Remembered,
    active_jobs: Mutex<HashSet<JobId>>,
    pairing_inbox: Mutex<Option<mpsc::Sender<Connection>>>,
    /// Unpinned by the other side or by the user: never dial or answer again.
    unpaired: Mutex<HashSet<EndpointId>>,
    /// Called when a peer unpairs this computer, to remove the pin from the list.
    on_unpair: Mutex<Option<UnpairHook>>,
    /// Said goodbye for sleep: no dialling and no answering until the wake (the
    /// network-change hook). Windows lets programs run for a moment after the
    /// sleep notice; a link made then would die with the sleep and show the other
    /// computer "reconnecting" instead of "asleep".
    sleeping: std::sync::atomic::AtomicBool,
    /// Where screen connections from pinned computers go (screen sharing).
    screen_handler: RwLock<Option<ScreenConnHandler>>,
    /// Where camera connections from pinned computers go (camera sharing, 0.6.4).
    camera_handler: RwLock<Option<ScreenConnHandler>>,
    /// Where microphone connections from pinned computers go (microphone sharing, 0.6.4).
    audio_handler: RwLock<Option<ScreenConnHandler>>,
    /// False while links are held at start ([`NodeConfig::hold_links`]).
    links_open: watch::Sender<bool>,
    /// At most [`retry::MAX_DIALS_IN_FLIGHT`] dials at once, across every peer.
    dial_slots: tokio::sync::Semaphore,
    dials_now: AtomicUsize,
    dials_max: AtomicUsize,
    dials_total: AtomicUsize,
    /// Unknown keys already reported, and when (robustness 7).
    unknown_seen: Mutex<HashMap<EndpointId, Instant>>,
    /// Extra discovery, asked on every attempt (tests; robustness 4).
    lookup: RwLock<Option<LookupHook>>,
    /// Failed attempts per remembered address since the last success.
    strikes: Mutex<HashMap<EndpointId, HashMap<SocketAddr, u32>>>,
    /// The "Use only this network adapter" choice, applied at bind time.
    bind_plan: BindPlan,
    /// The paired list could not be read: every computer is refused with
    /// `trust_list_unreadable` (robustness 7).
    trust_refused: std::sync::atomic::AtomicBool,
    /// "Same network only" (0.6.1), shared with every path watch.
    scope: Arc<ScopeGuard>,
}

/// A remembered address that failed this many attempts in a row is dropped once
/// the peer is reached at another address (robustness 4).
const STRIKES_TO_DROP: u32 = 3;

/// This computer's side of every link.
#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node").field("me", &self.inner.me).finish()
    }
}

/// The ALPNs this node answers: the product link, the spike's link (only to refuse
/// it in its own words), pairing (only while an offer is open), and screen and camera
/// connections (only from pinned keys, like the product link; a camera connection only
/// on the home network).
fn alpns() -> Vec<Vec<u8>> {
    vec![
        link_proto::ALPN.to_vec(),
        link_proto::v1::ALPN.to_vec(),
        link_proto::PAIR_ALPN.to_vec(),
        link_proto::SCREEN_ALPN.to_vec(),
        link_proto::CAMERA_ALPN.to_vec(),
        link_proto::AUDIO_ALPN.to_vec(),
    ]
}

/// Builds the endpoint for a node (same settings as the spike's `endpoint_builder`:
/// Iroh's `Minimal` preset, then only what the introductions setting adds).
pub async fn bind_endpoint(cfg: &NodeConfig, secret: SecretKey) -> anyhow::Result<Endpoint> {
    Ok(bind_planned(cfg, secret).await?.0)
}

/// The bind plan for a config: `Err` is the plain sentence (adapter missing).
pub fn plan_for(cfg: &NodeConfig) -> Result<BindPlan, String> {
    if cfg.bind.is_some() {
        return Ok(BindPlan::Any);
    }
    adapters::bind_plan(cfg.bind_adapter.as_deref(), &adapters::list_all())
}

/// After the router's port mapping is released, how long the endpoint stays open so
/// the release (one request to the router on this network) gets there.
pub const PORT_MAPPING_RELEASE_GRACE: Duration = Duration::from_secs(1);

const SOCKET_FAILED: &str = "Evani.Link could not open its network socket. Another program may \
                             be using it, or the network is switched off.";

async fn bind_planned(cfg: &NodeConfig, secret: SecretKey) -> anyhow::Result<(Endpoint, BindPlan)> {
    // TEST hook: take one from the count of binds to fail, if any are left.
    let mut left = cfg.test_fail_binds.load(Ordering::SeqCst);
    let fail = loop {
        if left == 0 {
            break false;
        }
        match cfg.test_fail_binds.compare_exchange(
            left,
            left - 1,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => break true,
            Err(now) => left = now,
        }
    };
    if fail {
        anyhow::bail!("{SOCKET_FAILED} (test hook: the network is held down)");
    }
    let plan = plan_for(cfg).map_err(|s| anyhow::anyhow!(s))?;
    let mut b = Endpoint::builder(presets::Minimal)
        .alpns(alpns())
        .secret_key(secret)
        .relay_mode(cfg.relay_mode());
    // Release builds (feature `release-hints`) never add n0's address lookups,
    // and "Same network only" never looks anyone up on the internet.
    #[cfg(not(feature = "release-hints"))]
    if cfg.introductions == Introductions::N0Public && !cfg.link_scope.is_local() {
        b = b
            .address_lookup(PkarrPublisher::n0_dns())
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns());
    }
    #[cfg(feature = "relay-test")]
    if cfg.insecure_relay_tls {
        b = b.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify());
    }
    if let Some(addr) = cfg.bind {
        b = b
            .clear_ip_transports()
            .bind_addr(addr)
            .with_context(|| format!("cannot use the address {addr}"))?;
    } else if let BindPlan::Only { ips, .. } = &plan {
        // Only the chosen adapter's addresses are bound, so only they are
        // advertised and only they carry traffic (robustness 4).
        b = b.clear_ip_transports();
        for ip in ips {
            let sa = SocketAddr::new(*ip, 0);
            b = b
                .bind_addr(sa)
                .with_context(|| format!("cannot use the address {sa}"))?;
        }
    }
    if !cfg.portmap_on() {
        b = b.portmapper_config(PortmapperConfig::Disabled);
    }
    let ep = b.bind().await.context(SOCKET_FAILED)?;
    Ok((ep, plan))
}

/// Binds, and if that fails (the network is often not up right after a wake or a
/// network change) reports "Waiting for the network" through `on_wait` and tries
/// again after 1, 2, 5 and 10 s, then every 30 s, until it works (robustness 3).
/// It never gives up; drop the future to stop.
pub async fn bind_endpoint_retrying(
    cfg: &NodeConfig,
    secret: SecretKey,
    mut on_wait: impl FnMut(&str, Duration),
) -> (Endpoint, BindPlan) {
    let mut n = 0usize;
    loop {
        match bind_planned(cfg, secret.clone()).await {
            Ok(x) => return x,
            Err(e) => {
                let wait = BIND_RETRY.get(n).copied().unwrap_or(BIND_RETRY_AFTER);
                let detail = format!("{e:#}");
                tracing::warn!("{WAITING_FOR_NETWORK} ({detail}); next try in {wait:?}");
                let sentence = if detail.contains("Waiting for the network adapter") {
                    detail
                } else {
                    WAITING_FOR_NETWORK.to_string()
                };
                on_wait(&sentence, wait);
                tokio::time::sleep(wait).await;
                n += 1;
            }
        }
    }
}

impl Node {
    /// Starts the node and one session per paired computer.
    pub async fn start(
        cfg: NodeConfig,
        secret: SecretKey,
        paired: &[PairedDevice],
        ent: Arc<dyn Entitlement>,
    ) -> anyhow::Result<Self> {
        let (ep, plan) = bind_planned(&cfg, secret).await?;
        Ok(Self::with_endpoint(ep, plan, cfg, paired, ent))
    }

    /// Like [`Node::start`], but a failed bind (network not up yet after a wake or
    /// a network change) is retried until it works, reporting each wait through
    /// `on_wait` ("Waiting for the network", robustness 3).
    pub async fn start_retrying(
        cfg: NodeConfig,
        secret: SecretKey,
        paired: &[PairedDevice],
        ent: Arc<dyn Entitlement>,
        on_wait: impl FnMut(&str, Duration),
    ) -> Self {
        let (ep, plan) = bind_endpoint_retrying(&cfg, secret, on_wait).await;
        Self::with_endpoint(ep, plan, cfg, paired, ent)
    }

    fn with_endpoint(
        ep: Endpoint,
        bind_plan: BindPlan,
        cfg: NodeConfig,
        paired: &[PairedDevice],
        ent: Arc<dyn Entitlement>,
    ) -> Self {
        let (events, _) = broadcast::channel(4096);
        let (local, _) = watch::channel(LocalInfo::default());
        let links_open = watch::channel(!cfg.hold_links).0;
        let link_scope = cfg.link_scope;
        let inner = Arc::new(Inner {
            me: ep.id(),
            connlog: ConnLog::new(&cfg.config_dir),
            remembered: Remembered::load(&cfg.config_dir),
            ep,
            cfg,
            peers: Mutex::new(HashMap::new()),
            events,
            ent,
            local,
            handler: RwLock::new(None),
            active_jobs: Mutex::new(HashSet::new()),
            pairing_inbox: Mutex::new(None),
            unpaired: Mutex::new(HashSet::new()),
            on_unpair: Mutex::new(None),
            sleeping: std::sync::atomic::AtomicBool::new(false),
            screen_handler: RwLock::new(None),
            camera_handler: RwLock::new(None),
            audio_handler: RwLock::new(None),
            links_open,
            dial_slots: tokio::sync::Semaphore::new(retry::MAX_DIALS_IN_FLIGHT),
            dials_now: AtomicUsize::new(0),
            dials_max: AtomicUsize::new(0),
            dials_total: AtomicUsize::new(0),
            unknown_seen: Mutex::new(HashMap::new()),
            lookup: RwLock::new(None),
            strikes: Mutex::new(HashMap::new()),
            bind_plan,
            trust_refused: std::sync::atomic::AtomicBool::new(false),
            scope: ScopeGuard::new(link_scope),
        });
        let node = Node { inner };
        for d in paired {
            node.add_peer(d);
        }
        let accept = node.clone();
        tokio::spawn(async move { accept.accept_loop().await });
        node
    }

    /// The "Use only this network adapter" choice as bound.
    pub fn bind_plan(&self) -> &BindPlan {
        &self.inner.bind_plan
    }

    /// The paired list could not be read (robustness 7): computers that knock are
    /// refused with `trust_list_unreadable` instead of `not_paired`.
    pub fn set_trust_refused(&self, refused: bool) {
        self.inner.trust_refused.store(refused, Ordering::SeqCst);
    }

    /// TEST hook (robustness 4): extra discovery, asked on every attempt.
    pub fn set_lookup_hook(&self, hook: Option<LookupHook>) {
        *self.inner.lookup.write().unwrap_or_else(|p| p.into_inner()) = hook;
    }

    /// Dials started so far, the most ever in flight at once, and in flight now
    /// (robustness 2: never more than [`retry::MAX_DIALS_IN_FLIGHT`]).
    pub fn dial_counts(&self) -> (usize, usize, usize) {
        (
            self.inner.dials_total.load(Ordering::SeqCst),
            self.inner.dials_max.load(Ordering::SeqCst),
            self.inner.dials_now.load(Ordering::SeqCst),
        )
    }

    pub fn id(&self) -> EndpointId {
        self.inner.me
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.inner.ep
    }

    /// The introductions server turned this computer away (its access check said no).
    pub fn introductions_refused(&self) -> bool {
        refused_by_introductions(&self.inner.ep)
    }

    pub fn config(&self) -> &NodeConfig {
        &self.inner.cfg
    }

    /// "Same network only" or "Over the internet", as in force now.
    pub fn link_scope(&self) -> LinkScope {
        self.inner.scope.scope()
    }

    /// The live "Same network only" guard (pairing and screen connections use it).
    pub fn scope_guard(&self) -> &Arc<ScopeGuard> {
        &self.inner.scope
    }

    /// Changes "Same network only" / "Over the internet" at once. With `Local`,
    /// every link off the home network is closed within about 100 ms and only
    /// home-network addresses are dialled from then on.
    pub fn set_link_scope(&self, scope: LinkScope) {
        if self.inner.scope.scope() != scope {
            tracing::info!("Links: {}.", scope.words());
        }
        self.inner.scope.set_scope(scope);
    }

    /// "Same network only" chosen while running (0.6.2): releases the port mapping
    /// this node holds on the home router now (UPnP, NAT-PMP or PCP), and takes no
    /// new one. Returns whether one was held. When it was, a short pause follows so
    /// the release reaches the router before the caller closes this endpoint (the
    /// agent then binds again with no relay and no port mapping).
    pub async fn release_port_mapping(&self) -> bool {
        let held = self.inner.ep.release_port_mapping().await;
        if held {
            tracing::info!("The router's port mapping was released.");
            tokio::time::sleep(PORT_MAPPING_RELEASE_GRACE).await;
        }
        held
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.inner.events.subscribe()
    }

    pub fn connlog(&self) -> &ConnLog {
        &self.inner.connlog
    }

    pub fn remembered(&self) -> &Remembered {
        &self.inner.remembered
    }

    /// Starts dialling and answering after a start with [`NodeConfig::hold_links`].
    pub fn open_links(&self) {
        self.inner.links_open.send_replace(true);
    }

    /// The handler for job, transfer and update streams.
    pub fn set_stream_handler(&self, h: Arc<dyn StreamHandler>) {
        *self
            .inner
            .handler
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    /// The handler for screen connections ([`link_proto::SCREEN_ALPN`]). It is
    /// called only for pinned keys: any other key is closed first, as on the link.
    /// Without a handler every screen connection is closed.
    pub fn set_screen_handler(&self, h: ScreenConnHandler) {
        *self
            .inner
            .screen_handler
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    /// The handler for camera connections ([`link_proto::CAMERA_ALPN`], 0.6.4). Like
    /// screen connections it is called only for pinned keys; a camera connection that
    /// did not arrive on the home network (this network or this computer) is closed
    /// first, whatever "Same network only" says. Without a handler every camera
    /// connection is closed.
    pub fn set_camera_handler(&self, h: ScreenConnHandler) {
        *self
            .inner
            .camera_handler
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    /// Opens a screen connection to a linked computer: a second QUIC connection,
    /// straight to the address the link itself uses, that carries only one screen's
    /// pictures. Only on this network (or this computer); never through a relay.
    /// Its own short timeouts (a keep-alive every second, gone after 8 s of
    /// silence) leave the link's untouched.
    pub async fn dial_screen(&self, peer: &EndpointId) -> anyhow::Result<Connection> {
        self.dial_own(peer, link_proto::SCREEN_ALPN).await
    }

    /// Opens a camera connection to a linked computer (camera sharing, 0.6.4): like
    /// [`Node::dial_screen`], only on the home network and never through a relay.
    pub async fn dial_camera(&self, peer: &EndpointId) -> anyhow::Result<Connection> {
        self.dial_own(peer, link_proto::CAMERA_ALPN).await
    }

    /// The handler for microphone connections ([`link_proto::AUDIO_ALPN`], 0.6.4): like
    /// camera connections, only for pinned keys and only from the home network. Without a
    /// handler every microphone connection is closed.
    pub fn set_audio_handler(&self, h: ScreenConnHandler) {
        *self
            .inner
            .audio_handler
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    /// Opens a microphone connection to a linked computer (0.6.4): like
    /// [`Node::dial_camera`], only on the home network and never through a relay.
    pub async fn dial_audio(&self, peer: &EndpointId) -> anyhow::Result<Connection> {
        self.dial_own(peer, link_proto::AUDIO_ALPN).await
    }

    /// A connection of its own for `alpn`, straight to the link's own direct address on
    /// the home network.
    async fn dial_own(&self, peer: &EndpointId, alpn: &[u8]) -> anyhow::Result<Connection> {
        let main = self
            .connection(peer)
            .context("That computer isn't linked right now.")?;
        let main_path = path::selected(&main);
        if let Verdict::Refused(_) = self.inner.scope.verdict(&main_path) {
            anyhow::bail!(scope::NOT_ON_THIS_NETWORK);
        }
        let PathKind::Direct(addr) = main_path else {
            anyhow::bail!("The link to that computer has no direct path right now.");
        };
        anyhow::ensure!(
            matches!(
                path::link_scope(addr.ip()),
                Scope::SameNetwork | Scope::ThisComputer
            ),
            "Connections of their own (screen and camera) are for the home network; over the internet the link's own stream is used."
        );
        let idle = Duration::from_secs(8)
            .try_into()
            .context("idle timeout out of range")?;
        let transport = QuicTransportConfig::builder()
            .max_idle_timeout(Some(idle))
            .keep_alive_interval(Duration::from_secs(1))
            .initial_rtt(Duration::from_millis(50))
            .max_concurrent_uni_streams(VarInt::from_u32(256))
            .build();
        let target = EndpointAddr::new(*peer).with_ip_addr(addr);
        let opts = ConnectOptions::new().with_transport_config(transport);
        let connecting = self
            .inner
            .ep
            .connect_with_opts(target, alpn, opts)
            .await
            .map_err(|e| anyhow::anyhow!("{e:#}"))?;
        connecting.await.map_err(|e| anyhow::anyhow!("{e:#}"))
    }

    /// Called with the peer's key when it unpairs this computer (remove the pin).
    pub fn on_unpair(&self, f: impl Fn(EndpointId) + Send + Sync + 'static) {
        *self
            .inner
            .on_unpair
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(Box::new(f));
    }

    /// Changes what this computer says about itself; sessions that are up send the
    /// changed parts (open state, Premium claim) to their peers.
    pub fn update_local(&self, f: impl FnOnce(&mut LocalInfo)) {
        self.inner.local.send_modify(f);
    }

    pub fn local(&self) -> LocalInfo {
        self.inner.local.borrow().clone()
    }

    /// Marks a job as running, so its messages still pass while Premium or the
    /// versions are being sorted out (SPEC 2.7, 8 "Versions drift mid-job").
    pub fn set_job_active(&self, job: JobId, active: bool) {
        let mut s = self
            .inner
            .active_jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if active {
            s.insert(job);
        } else {
            s.remove(&job);
        }
    }

    /// Every paired computer's status.
    pub fn peers(&self) -> Vec<PeerStatus> {
        let peers = self.inner.peers.lock().unwrap_or_else(|p| p.into_inner());
        peers.values().map(|s| s.status.borrow().clone()).collect()
    }

    pub fn peer(&self, key: &EndpointId) -> Option<PeerStatus> {
        let peers = self.inner.peers.lock().unwrap_or_else(|p| p.into_inner());
        peers.get(key).map(|s| s.status.borrow().clone())
    }

    /// Starts a session for a newly paired computer (or does nothing if it has one).
    pub fn add_peer(&self, d: &PairedDevice) {
        let Some(key) = d.endpoint_id() else { return };
        self.inner
            .unpaired
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
        let mut peers = self.inner.peers.lock().unwrap_or_else(|p| p.into_inner());
        if peers.contains_key(&key) {
            return;
        }
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (offer_tx, offer_rx) = mpsc::channel(8);
        let initial = PeerStatus {
            key,
            name: d.name.clone(),
            state: LinkState::Connecting,
            path: PathStatus::AsleepOffline,
            signalling_used: false,
            version: None,
            os: Some(d.os.clone()),
            open: false,
            detail: None,
            next_attempt_at: None,
            attempt: 0,
            refusal: None,
        };
        let (status_tx, status_rx) = watch::channel(initial);
        let session = Session {
            inner: self.inner.clone(),
            key,
            name: d.name.clone(),
            status: status_tx,
        };
        let task = tokio::spawn(session.run(cmd_rx, offer_rx));
        peers.insert(
            key,
            PeerSlot {
                cmd: cmd_tx,
                offers: offer_tx,
                status: status_rx,
                task,
            },
        );
    }

    /// Sends a control message to a peer. Refused unless the link is up.
    pub async fn send(&self, peer: &EndpointId, msg: Msg) -> anyhow::Result<()> {
        let tx = self.cmd_sender(peer)?;
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        tx.send(Cmd::Send(msg, done_tx))
            .await
            .map_err(|_| anyhow::anyhow!("That computer is no longer paired."))?;
        done_rx
            .await
            .map_err(|_| anyhow::anyhow!("The link to that computer closed."))?
    }

    /// The live connection to a peer, for job, transfer and update streams. `None`
    /// unless the link is ready and on a direct path (or a relay the owner allowed).
    pub fn connection(&self, peer: &EndpointId) -> Option<Connection> {
        let st = self.peer(peer)?;
        if st.state != LinkState::Ready {
            return None;
        }
        let ok_path = match st.path {
            PathStatus::Relayed => self.inner.cfg.relay_for_data(),
            PathStatus::Waiting(_) | PathStatus::AsleepOffline => false,
            _ => true,
        };
        if !ok_path {
            return None;
        }
        CURRENT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(self.inner.me, *peer))
            .cloned()
    }

    /// The agent calls this on an OS network change or wake (BUILD-PLAN M2 "Network
    /// change hook"): Iroh re-gathers addresses and every session re-checks its link.
    pub async fn network_changed(&self) {
        self.inner.scope.adapters_changed();
        self.inner
            .sleeping
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.inner.ep.network_change().await;
        for tx in self.all_cmd_senders() {
            let _ = tx.send(Cmd::NetworkChanged).await;
        }
    }

    /// Dial a peer now if it is not linked (new addresses were found for it).
    pub async fn dial_now(&self, peer: &EndpointId) {
        if let Ok(tx) = self.cmd_sender(peer) {
            let _ = tx.send(Cmd::NetworkChanged).await;
        }
    }

    /// Says goodbye to every peer (sleeping, updating, quitting) and drops the links.
    pub async fn goodbye_all(&self, reason: GoodbyeReason) {
        if reason == GoodbyeReason::Sleeping {
            self.inner
                .sleeping
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        for tx in self.all_cmd_senders() {
            let _ = tx.send(Cmd::Goodbye(reason)).await;
        }
    }

    /// Removes a pairing (SPEC 2.5): tells the other computer if it is reachable,
    /// then stops the session. The caller removes the pin from the paired list.
    pub async fn unpair(&self, peer: &EndpointId) {
        self.inner
            .unpaired
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(*peer);
        let slot = self
            .inner
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(peer);
        if let Some(slot) = slot {
            let _ = slot.cmd.send(Cmd::Unpair).await;
            let _ = tokio::time::timeout(Duration::from_secs(3), slot.task).await;
        }
        self.inner.remembered.forget(&peer.to_string());
    }

    /// While pairing: incoming pairing connections go to `tx` (BUILD-PLAN M2).
    pub fn set_pairing_inbox(&self, tx: Option<mpsc::Sender<Connection>>) {
        *self
            .inner
            .pairing_inbox
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = tx;
    }

    /// Stops every session and closes the endpoint.
    pub async fn shutdown(&self) {
        let slots: Vec<PeerSlot> = {
            let mut peers = self.inner.peers.lock().unwrap_or_else(|p| p.into_inner());
            peers.drain().map(|(_, s)| s).collect()
        };
        for s in &slots {
            let _ = s.cmd.send(Cmd::Stop).await;
        }
        for s in slots {
            let _ = tokio::time::timeout(Duration::from_secs(3), s.task).await;
        }
        self.inner.ep.close().await;
    }

    fn cmd_sender(&self, peer: &EndpointId) -> anyhow::Result<mpsc::Sender<Cmd>> {
        self.inner
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(peer)
            .map(|s| s.cmd.clone())
            .ok_or_else(|| anyhow::anyhow!("That computer is not paired with this one."))
    }

    fn all_cmd_senders(&self) -> Vec<mpsc::Sender<Cmd>> {
        self.inner
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .map(|s| s.cmd.clone())
            .collect()
    }

    async fn accept_loop(self) {
        let _ = self
            .inner
            .links_open
            .subscribe()
            .wait_for(|open| *open)
            .await;
        while let Some(incoming) = self.inner.ep.accept().await {
            if self
                .inner
                .sleeping
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                // Going to sleep: as if already asleep (see `Inner::sleeping`).
                incoming.refuse();
                continue;
            }
            let node = self.clone();
            tokio::spawn(async move {
                let conn = match incoming.await {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::debug!("a connection attempt did not finish its handshake: {e}");
                        return;
                    }
                };
                node.on_incoming(conn).await;
            });
        }
    }

    async fn on_incoming(&self, conn: Connection) {
        let remote = conn.remote_id();
        let alpn = conn.alpn().to_vec();
        // "Same network only": a connection that arrived off the home network (a
        // relay, the internet, another subnet) is closed before anything is read,
        // and a pairing code is not used up by it. A link connection is left to its
        // session, which says why in the status.
        if alpn != link_proto::ALPN
            && let Verdict::Refused(off) = self.inner.scope.verdict(&path::selected(&conn))
        {
            let detail = if detail_due(&REFUSED_DETAIL_AT, REFUSED_DETAIL_EVERY) {
                self.inner
                    .scope
                    .explain(&path::selected(&conn), path::selected_local_ip(&conn))
            } else {
                "(The full detail is logged at most every 10 s.)".to_string()
            };
            tracing::info!(
                "Same network only: refused a connection ({}). {detail}",
                off.words()
            );
            conn.close(
                VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK),
                b"not_on_this_network",
            );
            return;
        }
        if alpn == link_proto::PAIR_ALPN {
            let tx = self
                .inner
                .pairing_inbox
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            match tx {
                Some(tx) => {
                    let _ = tx.send(conn).await;
                }
                None => conn.close(VarInt::from_u32(close_code::PAIRING_FAILED), b"not pairing"),
            }
            return;
        }
        // Robustness 9: our own key on the other end (a second copy, or the test
        // program, with this computer's identity). Refused; nothing else happens.
        if remote == self.inner.me {
            conn.close(
                VarInt::from_u32(close_code::SAME_IDENTITY),
                b"same_identity",
            );
            tracing::warn!("{}", RefusalCode::SameIdentity.sentence());
            let _ = self.inner.events.send(NodeEvent::Refused {
                key: remote,
                peer: None,
                code: RefusalCode::SameIdentity,
            });
            return;
        }
        // SPEC 2.4 check 2: only pinned keys. An unknown key is closed at once:
        // nothing is sent to it and nothing it sent is read.
        let slot_offers = {
            let peers = self.inner.peers.lock().unwrap_or_else(|p| p.into_inner());
            peers.get(&remote).map(|s| s.offers.clone())
        };
        let unpaired = self
            .inner
            .unpaired
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&remote);
        let Some(offers) = slot_offers.filter(|_| !unpaired) else {
            conn.close(VarInt::from_u32(close_code::NOT_PAIRED), b"not_paired");
            tracing::info!(
                "refused a connection from an unknown computer (key {})",
                link_trust::trust::fingerprint(&remote)
            );
            // Robustness 7: one event per key per 10 minutes, so the UI shows one
            // card and there is no card loop.
            let report = {
                let mut seen = self
                    .inner
                    .unknown_seen
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let now = Instant::now();
                seen.retain(|_, t| now.duration_since(*t) < UNKNOWN_PEER_QUIET);
                match seen.entry(remote) {
                    std::collections::hash_map::Entry::Occupied(_) => false,
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(now);
                        true
                    }
                }
            };
            if report {
                let _ = self
                    .inner
                    .events
                    .send(NodeEvent::RefusedUnknown { key: remote });
                let _ = self.inner.events.send(NodeEvent::Refused {
                    key: remote,
                    peer: None,
                    code: if self.inner.trust_refused.load(Ordering::SeqCst) {
                        RefusalCode::TrustListUnreadable
                    } else {
                        RefusalCode::NotPaired
                    },
                });
            }
            return;
        };
        if alpn == link_proto::v1::ALPN {
            refuse_protocol_1(&conn, &self.inner.cfg).await;
            return;
        }
        if alpn == link_proto::SCREEN_ALPN {
            // A pinned computer's screen connection: never part of the link itself.
            let handler = self
                .inner
                .screen_handler
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            match handler {
                Some(h) => h(remote, conn),
                None => conn.close(VarInt::from_u32(close_code::ERROR), b"no screens"),
            }
            return;
        }
        if alpn == link_proto::CAMERA_ALPN || alpn == link_proto::AUDIO_ALPN {
            // A pinned computer's camera or microphone connection: home network only,
            // whatever "Same network only" says (neither ever goes over the internet). A
            // path that isn't settled yet is left to the handler's own path check.
            let audio = alpn == link_proto::AUDIO_ALPN;
            if let PathKind::Direct(addr) = path::selected(&conn)
                && !matches!(
                    path::link_scope(addr.ip()),
                    Scope::SameNetwork | Scope::ThisComputer
                )
            {
                tracing::info!(
                    "refused a {} connection from off the home network",
                    if audio { "microphone" } else { "camera" }
                );
                conn.close(
                    VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK),
                    b"not_on_this_network",
                );
                return;
            }
            let slot = if audio {
                &self.inner.audio_handler
            } else {
                &self.inner.camera_handler
            };
            let handler = slot.read().unwrap_or_else(|p| p.into_inner()).clone();
            match handler {
                Some(h) => h(remote, conn),
                None if audio => conn.close(VarInt::from_u32(close_code::ERROR), b"no microphone"),
                None => conn.close(VarInt::from_u32(close_code::ERROR), b"no camera"),
            }
            return;
        }
        let _ = offers
            .send(ConnOffer {
                conn,
                dialled_by_us: false,
            })
            .await;
    }
}

/// Live connections by (our key, peer key). A global map so several nodes in one
/// test process stay apart.
static CURRENT: std::sync::LazyLock<Mutex<HashMap<(EndpointId, EndpointId), Connection>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// A spike (protocol 1) dialled this node. Answer in its own language so it shows
/// its "must run the same version" sentence, then close; nothing else is sent
/// (BUILD-PLAN M2 check 5).
async fn refuse_protocol_1(conn: &Connection, cfg: &NodeConfig) {
    let fut = async {
        let (mut send, mut recv) = conn.accept_bi().await?;
        let _theirs = link_proto::wire::read_msg(&mut recv).await?;
        let mut ours = link_proto::wire::Hello::local(&cfg.app_version, &cfg.device_name);
        ours.protocol = link_proto::PROTOCOL_VERSION;
        link_proto::wire::write_msg(&mut send, &link_proto::wire::Msg::Hello(ours)).await?;
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        anyhow::Ok(())
    };
    let _ = tokio::time::timeout(Duration::from_secs(15), fut).await;
    conn.close(
        VarInt::from_u32(close_code::VERSION_MISMATCH),
        b"version_mismatch",
    );
    tracing::info!("refused the connection test (protocol 1): different version");
}

struct Session {
    inner: Arc<Inner>,
    key: EndpointId,
    name: String,
    status: watch::Sender<PeerStatus>,
}

/// One connection being run, and how to talk to it.
struct Running {
    conn: Connection,
    dialled_by_us: bool,
    out: mpsc::Sender<Cmd>,
    task: tokio::task::JoinHandle<ConnEnd>,
}

/// The outage a session is in: since when, whether the peer said it was going to
/// sleep or quitting (slow start), and how many attempts were made.
struct Outage {
    since: Option<tokio::time::Instant>,
    slow: bool,
    attempts: u32,
}

impl Outage {
    fn start(slow: bool) -> Self {
        Outage {
            since: Some(tokio::time::Instant::now()),
            slow,
            attempts: 0,
        }
    }
}

/// Why the wait for a direct path ended without one.
enum WaitEnd {
    /// The connection closed.
    Closed,
    /// "Same network only" refused the path.
    OffNetwork(OffNetwork),
}

/// How a connection ended.
#[derive(Debug)]
enum ConnEnd {
    Lost,
    PeerSleeping,
    /// The peer said `Goodbye (quitting)`: it dials us when it starts again.
    PeerQuitting,
    PeerGoodbye,
    Unpaired,
    Refused {
        permanent: bool,
    },
    Stopped,
}

impl Session {
    fn set(&self, f: impl FnOnce(&mut PeerStatus)) {
        let mut changed = false;
        self.status.send_if_modified(|s| {
            let before = s.clone();
            f(s);
            changed = *s != before;
            changed
        });
        if changed {
            let _ = self
                .inner
                .events
                .send(NodeEvent::Peer(self.status.borrow().clone()));
        }
    }

    fn state(&self) -> LinkState {
        self.status.borrow().state
    }

    async fn run(self, mut cmds: mpsc::Receiver<Cmd>, mut offers: mpsc::Receiver<ConnOffer>) {
        // Held at start until the agent is wired (`NodeConfig::hold_links`).
        let _ = self
            .inner
            .links_open
            .subscribe()
            .wait_for(|open| *open)
            .await;
        let mut current: Option<Running> = None;
        let mut dialling: Option<tokio::task::JoinHandle<()>> = None;
        let (dial_tx, mut dial_rx) = mpsc::channel::<anyhow::Result<Connection>>(4);
        // The outage the session is in: never linked yet counts as one.
        let mut outage = Outage::start(false);
        let mut next_dial = tokio::time::Instant::now();
        self.plan_attempt(&outage, next_dial);
        loop {
            let want_dial = current.is_none() && dialling.as_ref().is_none_or(|d| d.is_finished());
            let dial_at = if want_dial {
                next_dial
            } else {
                tokio::time::Instant::now() + Duration::from_secs(3600)
            };
            tokio::select! {
                Some(cmd) = cmds.recv() => match cmd {
                    Cmd::Send(msg, done) => match &current {
                        Some(r) => { let _ = r.out.send(Cmd::Send(msg, done)).await; }
                        None => {
                            let _ = done.send(Err(anyhow::anyhow!(
                                "{} is not connected right now.", self.name
                            )));
                        }
                    },
                    Cmd::Goodbye(reason) => {
                        if let Some(r) = current.take() {
                            let _ = r.out.send(Cmd::Goodbye(reason)).await;
                            let _ = tokio::time::timeout(Duration::from_secs(2), r.task).await;
                            r.conn.close(VarInt::from_u32(close_code::GOODBYE), reason.tag().as_bytes());
                        }
                        self.forget_current();
                        self.set(|s| { s.state = LinkState::Connecting; s.path = PathStatus::AsleepOffline; });
                        // After a goodbye of our own (sleep, update), wait for the
                        // network-change hook or the slow end of the schedule.
                        outage = Outage::start(true);
                        next_dial = tokio::time::Instant::now() + self.inner.cfg.timing.retry.cap;
                        self.plan_attempt(&outage, next_dial);
                    }
                    Cmd::Unpair => {
                        if let Some(r) = current.take() {
                            let _ = r.out.send(Cmd::Unpair).await;
                            let _ = tokio::time::timeout(Duration::from_secs(2), r.task).await;
                            r.conn.close(VarInt::from_u32(close_code::UNPAIRED), b"unpaired");
                        }
                        self.forget_current();
                        self.set(|s| { s.state = LinkState::Closed; s.next_attempt_at = None; });
                        break;
                    }
                    Cmd::NetworkChanged => {
                        if current.is_none() {
                            // A wake or a new network: start the fast phase again.
                            outage = Outage::start(false);
                            next_dial = tokio::time::Instant::now();
                            self.plan_attempt(&outage, next_dial);
                        } else if let Some(r) = &current {
                            let _ = r.out.send(Cmd::NetworkChanged).await;
                        }
                    }
                    Cmd::Stop => {
                        if let Some(r) = current.take() {
                            r.task.abort();
                            r.conn.close(VarInt::from_u32(close_code::GOODBYE), b"quitting");
                        }
                        if let Some(d) = dialling.take() { d.abort(); }
                        self.forget_current();
                        break;
                    }
                },
                Some(offer) = offers.recv() => {
                    current = self.adopt(current, offer.conn, offer.dialled_by_us);
                    outage = Outage::start(false);
                    self.linked();
                }
                Some(res) = dial_rx.recv() => {
                    match res {
                        Ok(conn) => {
                            current = self.adopt(current, conn, true);
                            outage = Outage::start(false);
                            self.linked();
                        }
                        Err(e) => {
                            tracing::debug!("dialling {} failed: {e:#}", self.name);
                            // "Same network only" with no address of it on this
                            // network: say that, not "asleep or offline"; and keep a
                            // refusal's plain reason while the next tries fail.
                            let off = e.to_string().starts_with(scope::NOT_ON_THIS_NETWORK);
                            if current.is_none() && self.state() != LinkState::Asleep {
                                self.set(|s| {
                                    if off {
                                        s.state = LinkState::WaitingDirect;
                                        s.path = PathStatus::Waiting(scope::NOT_ON_THIS_NETWORK.to_string());
                                        s.detail = Some(scope::NOT_ON_THIS_NETWORK.to_string());
                                        s.refusal = Some(RefusalCode::NotOnThisNetwork);
                                        return;
                                    }
                                    if s.refusal == Some(RefusalCode::NotOnThisNetwork)
                                        && matches!(s.path, PathStatus::Waiting(_))
                                    {
                                        return;
                                    }
                                    s.state = if s.state == LinkState::Connecting { LinkState::Connecting } else { LinkState::Reconnecting };
                                    s.path = PathStatus::AsleepOffline;
                                });
                            }
                            if current.is_none() {
                                next_dial = tokio::time::Instant::now() + self.delay(&outage);
                                self.plan_attempt(&outage, next_dial);
                            }
                        }
                    }
                }
                end = async {
                    match current.as_mut() {
                        Some(r) => (&mut r.task).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let r = current.take();
                    if let Some(r) = &r { r.conn.close(VarInt::from_u32(close_code::DONE), b"closed"); }
                    self.forget_current();
                    let end = end.unwrap_or(ConnEnd::Lost);
                    tracing::debug!("link to {} ended: {end:?}", self.name);
                    let now = tokio::time::Instant::now();
                    match end {
                        ConnEnd::Unpaired => {
                            self.set(|s| { s.state = LinkState::Closed; s.next_attempt_at = None; });
                            let _ = self.inner.events.send(NodeEvent::Unpaired { peer: self.key, name: self.name.clone() });
                            if let Some(f) = self.inner.on_unpair.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                                f(self.key);
                            }
                            self.inner.unpaired.lock().unwrap_or_else(|p| p.into_inner()).insert(self.key);
                            self.inner.peers.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.key);
                            break;
                        }
                        ConnEnd::Stopped => break,
                        ConnEnd::PeerSleeping | ConnEnd::PeerQuitting => {
                            if matches!(end, ConnEnd::PeerSleeping) {
                                self.set(|s| { s.state = LinkState::Asleep; s.path = PathStatus::AsleepOffline; s.detail = Some(format!("{} is asleep. Jobs continue when it wakes.", s.name)); });
                            } else if self.state() != LinkState::Closed {
                                self.set(|s| { s.state = LinkState::Reconnecting; s.path = PathStatus::AsleepOffline; s.detail = Some(format!("{} closed Evani.Link.", s.name)); });
                            }
                            // It dials us when it is back: skip the fast phase.
                            outage = Outage::start(true);
                            next_dial = now + self.delay(&outage);
                        }
                        ConnEnd::Refused { permanent } => {
                            next_dial = now + if permanent { self.inner.cfg.timing.retry.cap } else { self.delay(&outage) };
                        }
                        ConnEnd::Lost | ConnEnd::PeerGoodbye => {
                            if self.state() != LinkState::Closed {
                                self.set(|s| { s.state = LinkState::Reconnecting; s.path = PathStatus::AsleepOffline; s.detail = Some(format!("Reconnecting to {}…", s.name)); });
                            }
                            // Updating or lost: at once, then the fast phase.
                            outage = Outage::start(false);
                            next_dial = now;
                        }
                    }
                    self.plan_attempt(&outage, next_dial);
                }
                _ = tokio::time::sleep_until(dial_at), if want_dial => {
                    let inner = self.inner.clone();
                    let key = self.key;
                    let tx = dial_tx.clone();
                    outage.attempts += 1;
                    let attempt = outage.attempts;
                    self.set(|s| { s.attempt = attempt; s.next_attempt_at = Some(SystemTime::now()); });
                    dialling = Some(tokio::spawn(async move {
                        let res = dial(&inner, key, attempt).await;
                        let _ = tx.send(res).await;
                    }));
                }
            }
        }
    }

    /// The link is up: the outage is over and the schedule starts afresh next time.
    fn linked(&self) {
        self.set(|s| {
            s.next_attempt_at = None;
            s.attempt = 0;
        });
    }

    /// The wait before the next attempt of this outage.
    fn delay(&self, outage: &Outage) -> Duration {
        let since = outage.since.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
        self.inner
            .cfg
            .timing
            .retry
            .delay(since, outage.slow, retry::random_unit())
    }

    /// Publishes when the next attempt starts (`next_attempt_at`, robustness 2).
    fn plan_attempt(&self, outage: &Outage, at: tokio::time::Instant) {
        let wait = at.saturating_duration_since(tokio::time::Instant::now());
        let when = SystemTime::now() + wait;
        let attempts = outage.attempts;
        self.set(|s| {
            if s.state.is_linked() || s.state == LinkState::Closed {
                return;
            }
            s.next_attempt_at = Some(when);
            s.attempt = attempts;
        });
    }

    fn forget_current(&self) {
        CURRENT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&(self.inner.me, self.key));
    }

    /// One connection per pair: keep the one dialled by the lower device key. Same
    /// dialler on both: keep the newer (the older one is most likely dead).
    fn adopt(
        &self,
        current: Option<Running>,
        conn: Connection,
        dialled_by_us: bool,
    ) -> Option<Running> {
        let dialler = |by_us: bool| if by_us { self.inner.me } else { self.key };
        if let Some(cur) = current {
            if cur.task.is_finished() {
                cur.conn
                    .close(VarInt::from_u32(close_code::DONE), b"closed");
            } else {
                let new_dialler = dialler(dialled_by_us);
                let cur_dialler = dialler(cur.dialled_by_us);
                let keep_current = cur_dialler.as_bytes() < new_dialler.as_bytes();
                if keep_current {
                    conn.close(VarInt::from_u32(close_code::DUPLICATE), b"duplicate");
                    return Some(cur);
                }
                cur.task.abort();
                cur.conn
                    .close(VarInt::from_u32(close_code::DUPLICATE), b"duplicate");
                // Everything that ran on the replaced connection (transfers, job
                // streams) breaks with it: say so as a drop, so the job engines pause
                // and compare journals again once the new connection is ready.
                // Without this a link that stayed "ready" across the swap left jobs
                // waiting for a reconnect that never came.
                if self.state().is_linked() {
                    self.set(|s| {
                        s.state = LinkState::Reconnecting;
                        s.path = PathStatus::AsleepOffline;
                    });
                }
            }
        }
        CURRENT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((self.inner.me, self.key), conn.clone());
        let (out_tx, out_rx) = mpsc::channel(64);
        let runner = ConnRunner {
            inner: self.inner.clone(),
            key: self.key,
            name: self.name.clone(),
            status: self.status.clone(),
            conn: conn.clone(),
            dialled_by_us,
        };
        let task = tokio::spawn(runner.run(out_rx));
        Some(Running {
            conn,
            dialled_by_us,
            out: out_tx,
            task,
        })
    }
}

/// The sentence when the introductions server's access check said no (BUILD-PLAN
/// M11a check 3). Matched on "a reason is present", never on the server's words.
pub const TURNED_AWAY: &str = "The introductions server turned this computer away";

/// True when the introductions server refused this computer.
pub fn refused_by_introductions(ep: &Endpoint) -> bool {
    ep.home_relay_status()
        .get()
        .iter()
        .any(|s| s.auth_denied_reason().is_some())
}

/// Dials a peer at every address this computer knows for it.
///
/// Every attempt gathers the candidates afresh (robustness 4): the remembered
/// addresses (which local discovery also feeds), the discovery hook, and the
/// introductions setting; all of them are tried. At most
/// [`retry::MAX_DIALS_IN_FLIGHT`] dials run at once across every peer.
async fn dial(inner: &Inner, key: EndpointId, attempt: u32) -> anyhow::Result<Connection> {
    if inner.sleeping.load(Ordering::SeqCst) {
        anyhow::bail!("this computer is going to sleep; it dials again when it wakes");
    }
    let _slot = inner
        .dial_slots
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("shutting down"))?;
    let now = inner.dials_now.fetch_add(1, Ordering::SeqCst) + 1;
    inner.dials_max.fetch_max(now, Ordering::SeqCst);
    inner.dials_total.fetch_add(1, Ordering::SeqCst);
    let (res, tried) = dial_once(inner, key, attempt).await;
    inner.dials_now.fetch_sub(1, Ordering::SeqCst);
    if res.is_err() && !tried.is_empty() {
        let mut all = inner.strikes.lock().unwrap_or_else(|p| p.into_inner());
        let st = all.entry(key).or_default();
        for a in tried {
            *st.entry(a).or_insert(0) += 1;
        }
    }
    res
}

/// The candidate addresses of one attempt, filtered by the adapter choice.
fn candidates(inner: &Inner, key: EndpointId, attempt: u32) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = inner.remembered.get(&key.to_string()).addrs;
    let hook = inner
        .lookup
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(h) = hook {
        for a in h(key, attempt) {
            if !out.contains(&a) {
                out.push(a);
            }
        }
    }
    if inner.bind_plan != BindPlan::Any {
        let ads = adapters::list_all();
        out.retain(|a| inner.bind_plan.allows_remote(a, &ads));
    }
    // "Same network only": only addresses on this computer's own networks.
    out.retain(|a| inner.scope.allows_addr(a));
    out
}

async fn dial_once(
    inner: &Inner,
    key: EndpointId,
    attempt: u32,
) -> (anyhow::Result<Connection>, Vec<SocketAddr>) {
    let known = inner.remembered.get(&key.to_string());
    let tried = candidates(inner, key, attempt);
    let mut addr = EndpointAddr::new(key);
    for a in &tried {
        addr = addr.with_ip_addr(*a);
    }
    let res = dial_addr(inner, key, addr, &known, tried.is_empty()).await;
    (res, tried)
}

async fn dial_addr(
    inner: &Inner,
    key: EndpointId,
    mut addr: EndpointAddr,
    known: &crate::remembered::PeerAddrs,
    no_addrs: bool,
) -> anyhow::Result<Connection> {
    let local = inner.scope.is_local();
    if local && no_addrs {
        anyhow::bail!(
            "{} No address of it on this network is known yet.",
            scope::NOT_ON_THIS_NETWORK
        );
    }
    match &inner.cfg.introductions {
        // "Same network only": no relay and no introductions, ever.
        _ if local => {}
        Introductions::Own(url) => addr = addr.with_relay_url(url.clone()),
        Introductions::N0Public => {
            if let Some(r) = known
                .relay
                .as_deref()
                .and_then(|r| r.parse::<RelayUrl>().ok())
            {
                addr = addr.with_relay_url(r);
            }
        }
        Introductions::Off => {
            if no_addrs {
                anyhow::bail!("no address known yet and the introductions server is off");
            }
        }
    }
    let started = Instant::now();
    match tokio::time::timeout(
        inner.cfg.timing.connect_timeout,
        inner.ep.connect(addr, link_proto::ALPN),
    )
    .await
    {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => {
            let detail = format!("{e:#}");
            let reason = if detail.contains("application protocol")
                || detail.contains("known protocol")
            {
                "The other computer runs an older Evani.Link (the connection test). Update it to \
                 this version; nothing was sent."
                    .to_string()
            } else if detail.contains("not_paired") || detail.contains("closed by peer: 5") {
                "The other computer refused this one: it is not on its list of paired computers. \
                 Pair the two again."
                    .to_string()
            } else if refused_by_introductions(&inner.ep) {
                format!(
                    "{TURNED_AWAY}, so the other computer can only be found on the same network or at an address it used before."
                )
            } else {
                "The other computer is asleep, offline or not reachable from here.".to_string()
            };
            log_failed(inner, key, &reason, started);
            Err(anyhow::anyhow!("{reason} ({detail})"))
        }
        Err(_) => {
            let reason = if refused_by_introductions(&inner.ep) {
                format!(
                    "{TURNED_AWAY}, so the other computer can only be found on the same network or at an address it used before."
                )
            } else {
                "The other computer is asleep, offline or not reachable from here.".to_string()
            };
            log_failed(inner, key, &reason, started);
            Err(anyhow::anyhow!(reason))
        }
    }
}

fn log_failed(inner: &Inner, key: EndpointId, reason: &str, _started: Instant) {
    inner.connlog.add(&Record {
        at: now_unix(),
        peer: link_trust::trust::fingerprint(&key),
        outcome: Outcome::Failed,
        reason: Some(reason.to_string()),
        ms_to_direct: None,
        port_mapping: None,
        ipv6: None,
        introductions_used: inner.cfg.introductions.is_on(),
        address_kind: None,
        adapter: None,
        adapter_kind: None,
    });
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct ConnRunner {
    inner: Arc<Inner>,
    key: EndpointId,
    name: String,
    status: watch::Sender<PeerStatus>,
    conn: Connection,
    dialled_by_us: bool,
}

impl ConnRunner {
    fn set(&self, f: impl FnOnce(&mut PeerStatus)) {
        let mut changed = false;
        self.status.send_if_modified(|s| {
            let before = s.clone();
            f(s);
            changed = *s != before;
            changed
        });
        if changed {
            let _ = self
                .inner
                .events
                .send(NodeEvent::Peer(self.status.borrow().clone()));
        }
    }

    fn apply(&self, ev: LinkEvent) {
        self.set(|s| s.state = handshake::next(s.state, &ev));
    }

    async fn run(self, mut out: mpsc::Receiver<Cmd>) -> ConnEnd {
        let started = Instant::now();
        self.apply(LinkEvent::Connected);
        let allow_relay = self.inner.cfg.relay_for_data();

        // SPEC 3.1 step 3: wait for a direct path before any application stream
        // (with "Same network only", one on the home network).
        let (path_kind, first_seen) = match self.wait_direct(started, allow_relay).await {
            Ok(p) => p,
            Err(WaitEnd::OffNetwork(off)) => return self.refuse_off_network(off, started),
            Err(WaitEnd::Closed) => {
                return if self.peer_refused_off_network() {
                    self.show_peer_off_network()
                } else {
                    ConnEnd::Lost
                };
            }
        };
        let status_path = PathStatus::from_kind(&path_kind).unwrap_or(PathStatus::AsleepOffline);
        let signalling_used = first_seen.is_relayed();
        if let PathKind::Direct(sa) = &path_kind {
            self.inner.remembered.remember(&self.key.to_string(), *sa);
            // Robustness 4: remembered addresses that kept failing while the peer
            // was reachable here are dead; drop them instead of trying forever.
            let struck = self
                .inner
                .strikes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&self.key)
                .unwrap_or_default();
            let dead: Vec<SocketAddr> = struck
                .into_iter()
                .filter(|(a, n)| *n >= STRIKES_TO_DROP && a != sa)
                .map(|(a, _)| a)
                .collect();
            if !dead.is_empty() {
                tracing::info!(
                    "dropped {} remembered address(es) of {} that no longer work",
                    dead.len(),
                    self.name
                );
                self.inner
                    .remembered
                    .drop_addrs(&self.key.to_string(), &dead);
            }
        }
        // Which address kind and which local adapter carried the first direct
        // path (robustness 4).
        let (address_kind, adapter, adapter_kind) = match &path_kind {
            PathKind::Direct(sa) => {
                let local = path::selected_local_ip(&self.conn);
                let all = adapters::list_all();
                let ad = local.and_then(|ip| adapters::adapter_for(ip, &all).cloned());
                (
                    Some(adapters::address_kind(sa).to_string()),
                    ad.as_ref().map(|a| a.name.clone()),
                    ad.map(|a| format!("{:?}", a.kind).to_ascii_lowercase()),
                )
            }
            PathKind::Relayed(_) => (Some("relay".to_string()), None, None),
            _ => (None, None, None),
        };
        self.inner.connlog.add(&Record {
            at: now_unix(),
            peer: link_trust::trust::fingerprint(&self.key),
            outcome: status_path.outcome(),
            reason: None,
            ms_to_direct: Some(started.elapsed().as_millis() as u64),
            port_mapping: None,
            ipv6: match &path_kind {
                PathKind::Direct(sa) => Some(sa.is_ipv6()),
                _ => None,
            },
            introductions_used: signalling_used,
            address_kind,
            adapter,
            adapter_kind,
        });
        self.set(|s| {
            s.path = status_path.clone();
            s.signalling_used = signalling_used;
            s.detail = None;
            if s.refusal == Some(RefusalCode::NotOnThisNetwork) {
                s.refusal = None;
            }
        });
        self.apply(LinkEvent::DirectPathOpen);
        let monitor = path::PathMonitor::start_guarded(
            &self.conn,
            allow_relay,
            Some(self.inner.scope.clone()),
        );

        // Robustness 1: from here to `ready` (or `update needed`) has a hard limit.
        let deadline = tokio::time::Instant::now() + self.inner.cfg.timing.handshake_limit;
        // The control stream: the dialler opens it, the other side accepts it.
        let (send, recv, mut extra) =
            match tokio::time::timeout_at(deadline, self.open_control()).await {
                Ok(Some(x)) => x,
                Ok(None) => return ConnEnd::Lost,
                Err(_) => return self.handshake_timed_out(),
            };
        let end = self
            .control_loop(send, recv, &mut out, &mut extra, deadline)
            .await;
        // The link left the home network mid-connection (moved to a relay or the
        // internet) with "Same network only" on: it was closed, and says why.
        let off = monitor.off_network();
        drop(monitor);
        if let Some(off) = off {
            return self.refuse_off_network(off, started);
        }
        if matches!(end, ConnEnd::Lost) && self.peer_refused_off_network() {
            return self.show_peer_off_network();
        }
        end
    }

    /// "Same network only" refused this connection's path: close it (if not yet),
    /// say so in the status and the connection log, and try again later (the other
    /// computer may come onto this network).
    fn refuse_off_network(&self, off: OffNetwork, started: Instant) -> ConnEnd {
        tracing::info!(
            "Same network only: the link to {} was refused ({}). {}",
            self.name,
            off.words(),
            self.inner.scope.explain(
                &path::selected(&self.conn),
                path::selected_local_ip(&self.conn)
            )
        );
        self.conn.close(
            VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK),
            b"not_on_this_network",
        );
        self.inner.connlog.add(&Record {
            at: now_unix(),
            peer: link_trust::trust::fingerprint(&self.key),
            outcome: Outcome::NoDirectPath,
            reason: Some(scope::NOT_ON_THIS_NETWORK.to_string()),
            ms_to_direct: Some(started.elapsed().as_millis() as u64),
            port_mapping: None,
            ipv6: None,
            introductions_used: off == OffNetwork::Relay,
            address_kind: None,
            adapter: None,
            adapter_kind: None,
        });
        self.mark_off_network(scope::NOT_ON_THIS_NETWORK)
    }

    /// The other computer closed with "not on this network" (its own setting).
    fn peer_refused_off_network(&self) -> bool {
        matches!(
            self.conn.close_reason(),
            Some(iroh::endpoint::ConnectionError::ApplicationClosed(c))
                if c.error_code == VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK)
        )
    }

    fn show_peer_off_network(&self) -> ConnEnd {
        tracing::info!("{}: {}", self.name, scope::PEER_SAME_NETWORK_ONLY);
        self.mark_off_network(scope::PEER_SAME_NETWORK_ONLY)
    }

    fn mark_off_network(&self, sentence: &str) -> ConnEnd {
        self.set(|s| {
            s.state = LinkState::WaitingDirect;
            s.path = PathStatus::Waiting(sentence.to_string());
            s.detail = Some(sentence.to_string());
            s.refusal = Some(RefusalCode::NotOnThisNetwork);
        });
        let _ = self.inner.events.send(NodeEvent::Refused {
            key: self.key,
            peer: Some(self.name.clone()),
            code: RefusalCode::NotOnThisNetwork,
        });
        ConnEnd::Refused { permanent: false }
    }

    /// The handshake ran past its limit: close with `handshake_timeout` and its
    /// plain sentence; no session is left half-open on either side.
    fn handshake_timed_out(&self) -> ConnEnd {
        let sentence = liveness::handshake_timeout_sentence(&self.name);
        tracing::info!("{sentence}");
        self.conn.close(
            VarInt::from_u32(close_code::HANDSHAKE_TIMEOUT),
            b"handshake_timeout",
        );
        self.set(|s| {
            s.detail = Some(sentence);
            s.refusal = Some(RefusalCode::HandshakeTimeout);
        });
        let _ = self.inner.events.send(NodeEvent::Refused {
            key: self.key,
            peer: Some(self.name.clone()),
            code: RefusalCode::HandshakeTimeout,
        });
        ConnEnd::Refused { permanent: false }
    }

    async fn wait_direct(
        &self,
        started: Instant,
        allow_relay: bool,
    ) -> Result<(PathKind, PathKind), WaitEnd> {
        let deadline = started + self.inner.cfg.timing.direct_wait;
        let mut stream = self.conn.paths_stream();
        let mut first_seen: Option<PathKind> = None;
        let mut logged_wait = false;
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            let next = if logged_wait {
                stream.next().await.map(Some)
            } else {
                match tokio::time::timeout(wait, stream.next()).await {
                    Ok(v) => v.map(Some),
                    Err(_) => Some(None),
                }
            };
            match next {
                None => return Err(WaitEnd::Closed),
                Some(Some(list)) => {
                    let k = path::selected_in(&list);
                    first_seen.get_or_insert_with(|| k.clone());
                    // "Same network only": a relay (the introductions server
                    // included) or an address off the home network is refused at
                    // once, before anything is sent.
                    match self.inner.scope.verdict(&k) {
                        Verdict::Refused(off) => return Err(WaitEnd::OffNetwork(off)),
                        Verdict::NotYet => continue,
                        Verdict::Allowed => {}
                    }
                    if k.is_direct() || (allow_relay && k.is_relayed()) {
                        return Ok((k, first_seen.unwrap_or(PathKind::None)));
                    }
                    if let PathKind::Relayed(url) = &k {
                        self.inner
                            .remembered
                            .set_relay(&self.key.to_string(), Some(url.clone()));
                    }
                }
                Some(None) => {
                    // No direct path within `direct_wait`: say so, log it, keep trying.
                    logged_wait = true;
                    let reason = match &first_seen {
                        Some(PathKind::Relayed(_)) => format!(
                            "Can't reach {} directly yet. Both computers found each other, but \
                             their networks block direct connections. Try putting both on the \
                             same network, turning on IPv6 or UPnP on the router, or another \
                             network than a phone hotspot.",
                            self.name
                        ),
                        _ => format!(
                            "Can't reach {} directly yet. Check that both computers are on and \
                             that the firewall allows Evani.Link.",
                            self.name
                        ),
                    };
                    self.inner.connlog.add(&Record {
                        at: now_unix(),
                        peer: link_trust::trust::fingerprint(&self.key),
                        outcome: Outcome::NoDirectPath,
                        reason: Some(reason.clone()),
                        ms_to_direct: None,
                        port_mapping: None,
                        ipv6: None,
                        introductions_used: matches!(first_seen, Some(PathKind::Relayed(_))),
                        address_kind: None,
                        adapter: None,
                        adapter_kind: None,
                    });
                    self.set(|s| s.path = PathStatus::Waiting(reason));
                    self.apply(LinkEvent::NoDirectPathYet);
                }
            }
        }
    }

    /// Opens or accepts the control stream. Other streams that arrive are handed to
    /// the stream handler by a background task (only once the link is ready).
    async fn open_control(&self) -> Option<(SendStream, RecvStream, tokio::task::JoinHandle<()>)> {
        let (send, recv) = if self.dialled_by_us {
            let (mut send, recv) = self.conn.open_bi().await.ok()?;
            let _ = send.set_priority(StreamKind::Control.priority());
            send.write_all(&[StreamKind::Control as u8]).await.ok()?;
            (send, recv)
        } else {
            let fut = async {
                loop {
                    let (send, mut recv) = self.conn.accept_bi().await.ok()?;
                    let mut b = [0u8; 1];
                    recv.read_exact(&mut b).await.ok()?;
                    if b[0] == StreamKind::Control as u8 {
                        let _ = send.set_priority(StreamKind::Control.priority());
                        return Some((send, recv));
                    }
                    // Nothing else is allowed before the handshake.
                    let _ = recv.stop(VarInt::from_u32(close_code::PROTOCOL_VIOLATION));
                }
            };
            tokio::time::timeout(self.inner.cfg.timing.hello_timeout, fut)
                .await
                .ok()??
        };
        let extra = self.spawn_stream_router();
        Some((send, recv, extra))
    }

    fn spawn_stream_router(&self) -> tokio::task::JoinHandle<()> {
        let conn = self.conn.clone();
        let inner = self.inner.clone();
        let key = self.key;
        let status = self.status.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    bi = conn.accept_bi() => {
                        let Ok((send, mut recv)) = bi else { break };
                        let mut b = [0u8; 1];
                        if recv.read_exact(&mut b).await.is_err() { continue; }
                        route(&inner, &status, key, b[0], Some(send), recv);
                    }
                    uni = conn.accept_uni() => {
                        let Ok(mut recv) = uni else { break };
                        let mut b = [0u8; 1];
                        if recv.read_exact(&mut b).await.is_err() { continue; }
                        route(&inner, &status, key, b[0], None, recv);
                    }
                }
            }
        })
    }

    fn our_hello(&self) -> Hello {
        let local = self.inner.local.borrow().clone();
        Hello {
            protocol: link_proto::PROTOCOL_VERSION,
            app_version: self.inner.cfg.app_version.clone(),
            os: std::env::consts::OS.into(),
            os_version: self.inner.cfg.os_version.clone(),
            arch: std::env::consts::ARCH.into(),
            device_name: self.inner.cfg.device_name.clone(),
            account_proof: local.account_proof,
            premium_claim: local.premium_claim,
            open: local.open,
            roster: local.roster,
        }
    }

    async fn control_loop(
        &self,
        mut send: SendStream,
        mut recv: RecvStream,
        out: &mut mpsc::Receiver<Cmd>,
        extra: &mut tokio::task::JoinHandle<()>,
        deadline: tokio::time::Instant,
    ) -> ConnEnd {
        let t = self.inner.cfg.timing.clone();
        if !t.test_hello_delay.is_zero() {
            tokio::time::sleep(t.test_hello_delay).await;
        }
        // Both send Hello at once (SPEC 3.1 step 4).
        let ours = self.our_hello();
        if write_frame(&mut send, &Msg::Hello(ours.clone()), MAX_FRAME)
            .await
            .is_err()
        {
            extra.abort();
            return ConnEnd::Lost;
        }
        let hello_by = deadline.min(tokio::time::Instant::now() + t.hello_timeout);
        let theirs =
            match tokio::time::timeout_at(hello_by, read_frame::<_, Msg>(&mut recv, MAX_FRAME))
                .await
            {
                Err(_) if tokio::time::Instant::now() >= deadline => {
                    extra.abort();
                    return self.handshake_timed_out();
                }
                Ok(Ok(Msg::Hello(h))) => h,
                Ok(Ok(other)) => {
                    tracing::info!("{} sent {} before Hello; closing", self.name, other.name());
                    self.conn.close(
                        VarInt::from_u32(close_code::PROTOCOL_VIOLATION),
                        b"hello first",
                    );
                    extra.abort();
                    return ConnEnd::Refused { permanent: false };
                }
                _ => {
                    extra.abort();
                    return ConnEnd::Lost;
                }
            };
        let outcome = handshake::evaluate_hello(
            &ours,
            &theirs,
            self.key.as_bytes(),
            &self.name,
            self.inner.ent.as_ref(),
        );
        self.set(|s| {
            s.version = Some(theirs.app_version.clone());
            s.os = Some(theirs.os.clone());
            s.open = theirs.open;
        });
        let detail = match &outcome {
            HelloOutcome::Ready => None,
            HelloOutcome::UpdateNeeded { message, .. }
            | HelloOutcome::PremiumNeeded { message } => Some(message.clone()),
            HelloOutcome::Disconnect { message, .. } => Some(message.clone()),
        };
        self.apply(LinkEvent::HellosExchanged(outcome.clone()));
        self.set(|s| s.detail = detail);
        if let HelloOutcome::Disconnect { code, message } = &outcome {
            tracing::info!("{message}");
            let _ = send.finish();
            // Let the other side read our Hello (it explains the refusal), then close.
            let _ = tokio::time::timeout(Duration::from_secs(2), self.conn.closed()).await;
            self.conn.close(VarInt::from_u32(*code), b"refused");
            extra.abort();
            return ConnEnd::Refused { permanent: true };
        }
        if outcome == HelloOutcome::Ready && self.send_reports(&mut send).await.is_err() {
            extra.abort();
            return ConnEnd::Lost;
        }

        let mut local_rx = self.inner.local.subscribe();
        // Robustness 1: any bytes received on any stream of this connection reset
        // the silence timer, not only control messages.
        let rx_frames = |c: &Connection| c.stats().frame_rx.stream;
        let mut live = Liveness::new(
            tokio::time::Instant::now(),
            rx_frames(&self.conn),
            t.silence,
        );
        let mut keepalive = tokio::time::interval(t.keepalive);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut check = tokio::time::interval(t.liveness_check);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n: u64 = 0;
        let (in_tx, mut in_rx) = mpsc::channel::<Result<Msg, link_proto::frame::FrameError>>(64);
        let reader = tokio::spawn(async move {
            loop {
                let r = read_frame::<_, Msg>(&mut recv, MAX_FRAME).await;
                let stop = r.is_err();
                if in_tx.send(r).await.is_err() || stop {
                    break;
                }
            }
        });
        let end = loop {
            tokio::select! {
                msg = in_rx.recv() => {
                    let Some(msg) = msg else { break ConnEnd::Lost };
                    let msg = match msg {
                        Ok(m) => m,
                        Err(link_proto::frame::FrameError::Malformed(e)) => {
                            tracing::warn!("{} sent a malformed message ({e}); closing", self.name);
                            self.conn.close(VarInt::from_u32(close_code::PROTOCOL_VIOLATION), b"malformed");
                            break ConnEnd::Lost;
                        }
                        Err(_) => break self.why_closed(),
                    };
                    live.heard(tokio::time::Instant::now());
                    if let Some(end) = self.on_message(&mut send, msg).await {
                        break end;
                    }
                }
                cmd = out.recv() => match cmd {
                    Some(Cmd::Send(msg, done)) => {
                        let r = self.send_checked(&mut send, msg).await;
                        let failed = r.is_err();
                        let _ = done.send(r);
                        if failed && self.conn.close_reason().is_some() { break ConnEnd::Lost; }
                    }
                    Some(Cmd::Goodbye(reason)) => {
                        let _ = write_frame(&mut send, &Msg::Goodbye { reason }, MAX_FRAME).await;
                        // Closing at once can drop the frame before it leaves (the
                        // other side then shows "reconnecting", not "asleep"): let
                        // the other side read it and close first, briefly.
                        let _ = send.finish();
                        let _ = tokio::time::timeout(Duration::from_millis(500), self.conn.closed()).await;
                        break ConnEnd::Stopped;
                    }
                    Some(Cmd::Unpair) => {
                        let _ = write_frame(&mut send, &Msg::Unpair { reason: "removed by the other computer".into() }, MAX_FRAME).await;
                        let _ = tokio::time::timeout(Duration::from_millis(500), self.conn.closed()).await;
                        break ConnEnd::Stopped;
                    }
                    Some(Cmd::NetworkChanged) => { live.heard(tokio::time::Instant::now()); }
                    Some(Cmd::Stop) | None => break ConnEnd::Stopped,
                },
                _ = check.tick() => {
                    let now = tokio::time::Instant::now();
                    live.observe(now, rx_frames(&self.conn));
                    if live.is_silent(now) {
                        tracing::info!("{} has been silent for {} s", self.name, t.silence.as_secs());
                        self.apply(LinkEvent::Silence);
                        break ConnEnd::Lost;
                    }
                }
                _ = keepalive.tick() => {
                    if t.mute_keepalive { continue; }
                    n += 1;
                    if write_frame(&mut send, &Msg::KeepAlive { n }, MAX_FRAME).await.is_err() {
                        break self.why_closed();
                    }
                }
                changed = local_rx.changed() => {
                    if changed.is_err() { break ConnEnd::Stopped; }
                    let local = local_rx.borrow_and_update().clone();
                    if self.status.borrow().state.is_linked() {
                        if let Some(os) = local.open_state.clone() {
                            let _ = write_frame(&mut send, &Msg::OpenState(os), MAX_FRAME).await;
                        }
                        if let Some(c) = local.premium_claim.clone() {
                            let _ = write_frame(&mut send, &Msg::PremiumClaim(c), MAX_FRAME).await;
                        }
                    }
                }
            }
        };
        reader.abort();
        extra.abort();
        end
    }

    fn why_closed(&self) -> ConnEnd {
        match self.conn.close_reason() {
            Some(iroh::endpoint::ConnectionError::ApplicationClosed(c)) => {
                let code = c.error_code;
                if code == VarInt::from_u32(close_code::UNPAIRED) {
                    ConnEnd::Unpaired
                } else if code == VarInt::from_u32(close_code::GOODBYE) {
                    // The close carries the goodbye's reason too, for when the
                    // `Goodbye` frame itself was lost with the connection.
                    if c.reason.as_ref() == GoodbyeReason::Sleeping.tag().as_bytes() {
                        self.apply(LinkEvent::GoodbyeSleeping);
                        ConnEnd::PeerSleeping
                    } else if c.reason.as_ref() == GoodbyeReason::Quitting.tag().as_bytes()
                        || c.reason.as_ref() == GoodbyeReason::Paused.tag().as_bytes()
                    {
                        ConnEnd::PeerQuitting
                    } else {
                        ConnEnd::PeerGoodbye
                    }
                } else if code == VarInt::from_u32(close_code::NOT_PAIRED) {
                    ConnEnd::Refused { permanent: true }
                } else {
                    ConnEnd::Lost
                }
            }
            _ => ConnEnd::Lost,
        }
    }

    async fn send_reports(&self, send: &mut SendStream) -> anyhow::Result<()> {
        let local = self.inner.local.borrow().clone();
        if let Some(c) = local.capabilities {
            write_frame(send, &Msg::Capabilities(c), MAX_FRAME).await?;
        }
        if let Some(r) = local.resources {
            write_frame(send, &Msg::Resources(r), MAX_FRAME).await?;
        }
        if let Some(o) = local.open_state {
            write_frame(send, &Msg::OpenState(o), MAX_FRAME).await?;
        }
        Ok(())
    }

    /// Sends a message only if the current state allows it (a requester never sends
    /// an offer in *update needed* or *Premium needed*).
    async fn send_checked(&self, send: &mut SendStream, msg: Msg) -> anyhow::Result<()> {
        let state = self.status.borrow().state;
        let running = msg.job().is_some_and(|j| {
            self.inner
                .active_jobs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&j)
        });
        if let Err(refused) = handshake::allowed(state, msg.class(), running) {
            let why = match refused {
                Refused::Decline(r) => r.sentence(&self.name),
                Refused::Drop(w) => format!("Not sent to {}: {w}.", self.name),
            };
            anyhow::bail!(why);
        }
        write_frame(send, &msg, MAX_FRAME)
            .await
            .map_err(|e| anyhow::anyhow!("Could not send to {}: {e}", self.name))
    }

    /// Handles one message from the peer. `Some` ends the connection.
    async fn on_message(&self, send: &mut SendStream, msg: Msg) -> Option<ConnEnd> {
        match msg {
            Msg::KeepAlive { n } => {
                if !self.inner.cfg.timing.mute_keepalive {
                    let _ = write_frame(send, &Msg::KeepAliveAck { n }, MAX_FRAME).await;
                }
                None
            }
            Msg::KeepAliveAck { .. } => None,
            Msg::Goodbye { reason } => {
                if reason == GoodbyeReason::Sleeping {
                    self.apply(LinkEvent::GoodbyeSleeping);
                    Some(ConnEnd::PeerSleeping)
                } else if matches!(reason, GoodbyeReason::Quitting | GoodbyeReason::Paused) {
                    self.apply(LinkEvent::GoodbyeOther);
                    Some(ConnEnd::PeerQuitting)
                } else {
                    self.apply(LinkEvent::GoodbyeOther);
                    Some(ConnEnd::PeerGoodbye)
                }
            }
            Msg::Unpair { .. } => Some(ConnEnd::Unpaired),
            Msg::PremiumClaim(c) => {
                if self.status.borrow().state == LinkState::PremiumNeeded
                    && self.inner.ent.check_premium(Some(&c)).is_ok()
                {
                    self.apply(LinkEvent::PremiumRenewed);
                    self.set(|s| s.detail = None);
                    let _ = self.send_reports(send).await;
                }
                let _ = self.inner.events.send(NodeEvent::Message {
                    peer: self.key,
                    msg: Msg::PremiumClaim(c),
                });
                None
            }
            Msg::OpenState(o) => {
                self.set(|s| s.open = o.open);
                let _ = self.inner.events.send(NodeEvent::Message {
                    peer: self.key,
                    msg: Msg::OpenState(o),
                });
                None
            }
            Msg::CredentialGrant { job, seq, .. } => {
                // Switched off in 1.0 (BUILD-PLAN 3.2): never kept, never used.
                tracing::info!("refused a credential grant for job {}", job.short());
                let _ = write_frame(
                    send,
                    &Msg::JobDecline {
                        job,
                        seq,
                        reason: DeclineReason::CredentialUnavailable,
                        message: "Passing sign-ins between computers is switched off.".into(),
                    },
                    MAX_FRAME,
                )
                .await;
                None
            }
            other => {
                let state = self.status.borrow().state;
                let running = other.job().is_some_and(|j| {
                    self.inner
                        .active_jobs
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .contains(&j)
                });
                match handshake::allowed(state, other.class(), running) {
                    Ok(()) => {
                        let _ = self.inner.events.send(NodeEvent::Message {
                            peer: self.key,
                            msg: other,
                        });
                    }
                    Err(Refused::Decline(reason)) => {
                        if let Msg::JobOffer(o) = &other {
                            let _ = write_frame(
                                send,
                                &Msg::JobDecline {
                                    job: o.job,
                                    seq: o.seq,
                                    reason,
                                    message: reason.sentence(&self.inner.cfg.device_name),
                                },
                                MAX_FRAME,
                            )
                            .await;
                        }
                    }
                    Err(Refused::Drop(why)) => {
                        tracing::info!("dropped {} from {}: {why}", other.name(), self.name);
                    }
                }
                None
            }
        }
    }
}

/// Hands a non-control stream to the handler, only while the link is ready.
fn route(
    inner: &Arc<Inner>,
    status: &watch::Receiver<PeerStatus>,
    key: EndpointId,
    kind_byte: u8,
    send: Option<SendStream>,
    mut recv: RecvStream,
) {
    let Some(kind) = StreamKind::from_byte(kind_byte) else {
        let _ = recv.stop(VarInt::from_u32(close_code::PROTOCOL_VIOLATION));
        return;
    };
    let st = status.borrow().clone();
    let path_ok = match st.path {
        PathStatus::Relayed => inner.cfg.relay_for_data(),
        PathStatus::Waiting(_) | PathStatus::AsleepOffline => false,
        _ => true,
    };
    let linked = st.state.is_linked() && kind != StreamKind::Control;
    let handler = inner
        .handler
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    match (linked && path_ok, handler, send) {
        (true, Some(h), Some(send)) => h.on_bi(key, kind, send, recv),
        (true, Some(h), None) => h.on_uni(key, kind, recv),
        _ => {
            let _ = recv.stop(VarInt::from_u32(close_code::PROTOCOL_VIOLATION));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.6.9 review: a refused incoming connection's long detail is logged once,
    /// then not again until the interval has passed (anyone can knock).
    #[test]
    fn the_refused_connection_detail_is_logged_at_most_every_interval() {
        let slot = Mutex::new(None);
        assert!(detail_due(&slot, Duration::from_secs(10)));
        for _ in 0..50 {
            assert!(!detail_due(&slot, Duration::from_secs(10)));
        }
        // Once the interval has passed it is due again, once.
        if let Some(old) = Instant::now().checked_sub(Duration::from_secs(11)) {
            *slot.lock().unwrap() = Some(old);
            assert!(detail_due(&slot, Duration::from_secs(10)));
            assert!(!detail_due(&slot, Duration::from_secs(10)));
        }
        assert_eq!(REFUSED_DETAIL_EVERY, Duration::from_secs(10));
    }
}
