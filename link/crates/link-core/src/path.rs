//! Which network path the link uses, and the "Direct only" gate.
//!
//! Iroh reports every open path of a connection and which one is selected for
//! application data (`Path::is_selected`, `is_ip`, `is_relay`). `docs/SPEC.md`
//! sections 1.5, 3.1 step 3 and 6.3 use that to keep job data off relays:
//! no application stream is opened until the selected path is direct, unless
//! the owner turned "Direct only" off, and every relayed link is flagged.
//!
//! With an introductions server the connection *starts* on its relay path (the
//! encrypted handshake and the hole-punch coordination go that way) and moves
//! to a direct path once hole punching works. Three things keep job data off
//! the server:
//!
//! 1. **The gate** ([`require_direct`]): no application stream is opened, so
//!    not one application byte is written, until the selected path is direct.
//!    If none opens in time, the link is closed and nothing was sent.
//! 2. **The transport**: once a direct path is selected, Iroh 1.4.1 marks
//!    every other path, the relay included, as a QUIC *backup* path, and its
//!    QUIC layer (noq 1.4) only puts data on a backup path when no validated
//!    available path is left.
//! 3. **The watch** ([`PathMonitor`]): if the relay is ever selected again, or
//!    a single application-data frame (QUIC STREAM frame) is ever counted on a
//!    relay path, the link is closed at once. The counts are reported at the
//!    end ([`HelperTraffic`]), so "no file data through the server" is
//!    measured, not assumed.

use std::{
    collections::HashMap,
    fmt,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    TransportAddr,
    endpoint::{Connection, PathEvent, PathId, PathList, VarInt},
};
use n0_future::StreamExt;
use tokio::task::JoinHandle;

use link_proto::close_code;

use crate::scope::{OffNetwork, ScopeGuard, Verdict};

/// The selected path of a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathKind {
    /// Straight to the other computer's IP address.
    Direct(SocketAddr),
    /// Through a relay server.
    Relayed(String),
    /// Some other transport (not used by Evani.Link).
    Other(String),
    /// No path selected yet.
    None,
}

impl PathKind {
    pub fn from_transport(addr: &TransportAddr) -> Self {
        match addr {
            TransportAddr::Ip(sa) => PathKind::Direct(*sa),
            TransportAddr::Relay(url) => PathKind::Relayed(url.to_string()),
            other => PathKind::Other(other.to_string()),
        }
    }

    pub fn is_direct(&self) -> bool {
        matches!(self, PathKind::Direct(_))
    }

    pub fn is_relayed(&self) -> bool {
        matches!(self, PathKind::Relayed(_))
    }

    /// One word for machine-readable output.
    pub fn tag(&self) -> &'static str {
        match self {
            PathKind::Direct(_) => "direct",
            PathKind::Relayed(_) => "relayed",
            PathKind::Other(_) => "other",
            PathKind::None => "none",
        }
    }
}

/// Status wording from SPEC 1.5 ("Direct, same network", "Direct, internet",
/// "Relayed (your relay)").
impl fmt::Display for PathKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathKind::Direct(sa) => {
                let where_ = match home_scope(sa.ip()) {
                    Scope::ThisComputer => "this computer (loopback)",
                    Scope::SameNetwork => "same network",
                    Scope::Internet => "internet",
                };
                write!(f, "Direct, {where_} [{sa}]")
            }
            PathKind::Relayed(url) => write!(f, "RELAYED through {url}"),
            PathKind::Other(s) => write!(f, "other transport [{s}]"),
            PathKind::None => write!(f, "no path yet"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    ThisComputer,
    SameNetwork,
    Internet,
}

pub fn network_scope(ip: IpAddr) -> Scope {
    let ip = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() {
                Scope::ThisComputer
            } else if v4.is_private()
                || v4.is_link_local()
                // 100.64.0.0/10, carrier-grade NAT and private overlay networks
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
            {
                Scope::SameNetwork
            } else {
                Scope::Internet
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                Scope::ThisComputer
            } else if v6.is_unique_local() || v6.is_unicast_link_local() {
                Scope::SameNetwork
            } else {
                Scope::Internet
            }
        }
    }
}

/// [`network_scope`] for where a direct path runs, with a public IPv6 address on
/// this computer's own home /64 counted as the same network (0.6.9,
/// [`crate::scope::on_link_home_v6`]): "Same network only" already lets that path
/// through (0.6.8), and its status, screen view, camera and microphone, shared
/// input and file dragging now go by the same rule. Binding and adapter choices
/// keep using [`network_scope`].
pub fn home_scope(ip: IpAddr) -> Scope {
    home_scope_with(ip, crate::scope::on_link_home_v6)
}

fn home_scope_with(ip: IpAddr, on_link: impl FnOnce(IpAddr) -> bool) -> Scope {
    match network_scope(ip) {
        Scope::Internet if on_link(ip) => Scope::SameNetwork,
        s => s,
    }
}

/// Where the link to a peer runs, for the features that behave differently over
/// the internet (0.5.0): on the home network, shared input crosses screen edges and
/// files can be dragged across; over the internet the other PC is used through a
/// full-screen view opened by a hotkey, and dragging files across is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// A direct path on this network (or this computer, in tests).
    Home,
    /// A direct path across the internet.
    Internet,
}

impl Place {
    pub fn tag(self) -> &'static str {
        match self {
            Place::Home => "home",
            Place::Internet => "internet",
        }
    }

    /// The tray's words.
    pub fn words(self) -> &'static str {
        match self {
            Place::Home => "Home network",
            Place::Internet => "Internet",
        }
    }

    pub fn parse(s: &str) -> Option<Place> {
        match s.trim().to_ascii_lowercase().as_str() {
            "home" | "lan" | "home_network" => Some(Place::Home),
            "internet" | "wan" => Some(Place::Internet),
            _ => None,
        }
    }
}

/// Test hook: `internet` (or `home`) makes every direct path count as that place,
/// so the internet mode is tested on loopback. The owner's Settings override
/// ([`set_place_override`]) wins over it.
pub const TEST_PATH_ENV: &str = "EVANI_LINK_TEST_PATH";

/// 0 = from the address, 1 = home, 2 = internet.
static PLACE_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Makes every direct path count as `place` (`None`: from the address again).
/// Process-wide: the agent sets it from the Settings choice or the test hook.
pub fn set_place_override(place: Option<Place>) {
    let v = match place {
        None => 0,
        Some(Place::Home) => 1,
        Some(Place::Internet) => 2,
    };
    PLACE_OVERRIDE.store(v, Ordering::SeqCst);
}

pub fn place_override() -> Option<Place> {
    match PLACE_OVERRIDE.load(Ordering::SeqCst) {
        1 => Some(Place::Home),
        2 => Some(Place::Internet),
        _ => None,
    }
}

/// The test hook's place, if set.
pub fn test_place() -> Option<Place> {
    std::env::var(TEST_PATH_ENV)
        .ok()
        .and_then(|v| Place::parse(&v))
}

/// The place of a direct path to `ip`, with the override applied.
pub fn place_of(ip: IpAddr) -> Place {
    if let Some(p) = place_override() {
        return p;
    }
    match home_scope(ip) {
        Scope::ThisComputer | Scope::SameNetwork => Place::Home,
        Scope::Internet => Place::Internet,
    }
}

/// [`home_scope`] for the link's features (the override applied): what the
/// status words, screen sharing and shared input go by. Binding and adapter
/// choices keep using the real [`network_scope`].
pub fn link_scope(ip: IpAddr) -> Scope {
    match (place_override(), home_scope(ip)) {
        (Some(Place::Internet), _) => Scope::Internet,
        (Some(Place::Home), Scope::Internet) => Scope::SameNetwork,
        (_, s) => s,
    }
}

/// Where a live connection runs now: `None` when its selected path isn't direct
/// (a relay carries nothing for these features).
pub fn place(conn: &Connection) -> Option<Place> {
    match selected(conn) {
        PathKind::Direct(sa) => Some(place_of(sa.ip())),
        _ => None,
    }
}

/// The selected path in one snapshot of a connection's paths.
pub fn selected_in(list: &PathList<'_>) -> PathKind {
    list.iter()
        .find(|p| p.is_selected())
        .map(|p| PathKind::from_transport(p.remote_addr()))
        .unwrap_or(PathKind::None)
}

/// The local IP address of the selected direct path, if known (which adapter
/// carries the link, robustness 4).
pub fn selected_local_ip(conn: &Connection) -> Option<std::net::IpAddr> {
    let list = conn.paths();
    let p = list.iter().find(|p| p.is_selected())?;
    match p.local_addr() {
        iroh::endpoint::LocalTransportAddr::Ip(ip) => *ip,
        _ => None,
    }
}

/// The connection's selected path right now.
pub fn selected(conn: &Connection) -> PathKind {
    selected_in(&conn.paths())
}

/// Every open path right now, for the report: (path, selected?).
pub fn all_open(conn: &Connection) -> Vec<(PathKind, bool)> {
    conn.paths()
        .iter()
        .map(|p| (PathKind::from_transport(p.remote_addr()), p.is_selected()))
        .collect()
}

/// One line of QUIC statistics for the selected path, for diagnosing speed:
/// round-trip time, packet size, congestion window and losses.
pub fn stats_line(conn: &Connection) -> String {
    let list = conn.paths();
    let Some(p) = list.iter().find(|p| p.is_selected()) else {
        return "no selected path".into();
    };
    let s = p.stats();
    format!(
        "rtt={:.2}ms mtu={} cwnd={}KiB sent_packets={} lost_packets={} congestion_events={}",
        s.rtt.as_secs_f64() * 1000.0,
        s.current_mtu,
        s.cwnd / 1024,
        s.sent_packets,
        s.lost_packets,
        s.congestion_events,
    )
}

/// A refusal the person at the computer should read in plain words.
#[derive(Debug)]
pub enum Refusal {
    VersionMismatch(String),
    NoDirectPath(String),
    ChecksumMismatch(String),
    /// The other computer is not on the paired list, or this one is not on its.
    NotPaired(String),
    /// Pairing did not complete: the codes did not match, or the code ran out.
    PairingFailed(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::VersionMismatch(m)
            | Refusal::NoDirectPath(m)
            | Refusal::ChecksumMismatch(m)
            | Refusal::NotPaired(m)
            | Refusal::PairingFailed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    pub fn exit_code(&self) -> u32 {
        match self {
            Refusal::VersionMismatch(_) => close_code::VERSION_MISMATCH,
            Refusal::NoDirectPath(_) => close_code::NO_DIRECT_PATH,
            Refusal::ChecksumMismatch(_) => close_code::CHECKSUM_MISMATCH,
            Refusal::NotPaired(_) => close_code::NOT_PAIRED,
            Refusal::PairingFailed(_) => close_code::PAIRING_FAILED,
        }
    }
}

/// What went over relay paths (the introductions server, or the owner's relay)
/// on one connection, as counted by this computer's QUIC layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HelperTraffic {
    /// Application-data frames (QUIC STREAM frames) sent over a relay path.
    /// Every message and every file byte travels in these, so 0 means no
    /// application data at all went through the server from this computer.
    pub stream_frames_sent: u64,
    /// Application-data frames received over a relay path.
    pub stream_frames_received: u64,
    /// Bytes sent and received over relay paths in total: the encrypted
    /// handshake, hole-punch coordination, keep-alives and acknowledgements.
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

impl HelperTraffic {
    /// No application data went through a relay, either way.
    pub fn no_app_data(&self) -> bool {
        self.stream_frames_sent == 0 && self.stream_frames_received == 0
    }

    pub fn total_bytes(&self) -> u64 {
        self.bytes_sent + self.bytes_received
    }

    fn add(&mut self, o: &HelperTraffic) {
        self.stream_frames_sent += o.stream_frames_sent;
        self.stream_frames_received += o.stream_frames_received;
        self.bytes_sent += o.bytes_sent;
        self.bytes_received += o.bytes_received;
    }

    fn max(&self, o: &HelperTraffic) -> HelperTraffic {
        HelperTraffic {
            stream_frames_sent: self.stream_frames_sent.max(o.stream_frames_sent),
            stream_frames_received: self.stream_frames_received.max(o.stream_frames_received),
            bytes_sent: self.bytes_sent.max(o.bytes_sent),
            bytes_received: self.bytes_received.max(o.bytes_received),
        }
    }
}

/// `4.2 KB` style size for people.
pub fn human_bytes(n: u64) -> String {
    match n {
        0..1_000 => format!("{n} bytes"),
        1_000..1_000_000 => format!("{:.1} KB", n as f64 / 1e3),
        _ => format!("{:.1} MB", n as f64 / 1e6),
    }
}

impl fmt::Display for HelperTraffic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.total_bytes() == 0 {
            return f.write_str("nothing (the server was not used on this connection)");
        }
        let data = if self.no_app_data() {
            "no file or message data".to_string()
        } else {
            format!(
                "APPLICATION DATA: {} data frames sent, {} received",
                self.stream_frames_sent, self.stream_frames_received
            )
        };
        write!(
            f,
            "{} sent and {} received, all encrypted connection setup and hole-punch \
             coordination; {data}",
            human_bytes(self.bytes_sent),
            human_bytes(self.bytes_received)
        )
    }
}

/// Counts per open relay path right now.
fn relay_counts(conn: &Connection) -> Vec<(PathId, HelperTraffic)> {
    conn.paths()
        .iter()
        .filter(|p| p.is_relay())
        .map(|p| {
            let s = p.stats();
            (
                p.id(),
                HelperTraffic {
                    stream_frames_sent: s.frame_tx.stream,
                    stream_frames_received: s.frame_rx.stream,
                    bytes_sent: s.udp_tx.bytes,
                    bytes_received: s.udp_rx.bytes,
                },
            )
        })
        .collect()
}

/// What went over the relay paths that are open right now.
pub fn helper_traffic(conn: &Connection) -> HelperTraffic {
    let mut t = HelperTraffic::default();
    for (_, c) in relay_counts(conn) {
        t.add(&c);
    }
    t
}

/// The gate opened: the path that was selected when it opened, and how the
/// connection got there.
#[derive(Debug, Clone)]
pub struct GateOpen {
    /// Selected path when the gate opened (direct, or an allowed relay).
    pub path: PathKind,
    /// Selected path the first time the gate looked: `Relayed` when the
    /// connection was made through the introductions server.
    pub first_seen: PathKind,
    /// The relay paths seen while waiting, in order (empty if direct at once).
    pub relayed_while_waiting: Vec<PathKind>,
    /// How long the gate held before opening.
    pub waited: Duration,
    /// What crossed relay paths up to the moment the gate opened.
    pub helper_at_open: HelperTraffic,
}

impl GateOpen {
    /// The gate held while the only path went through a relay.
    pub fn held_while_relayed(&self) -> bool {
        !self.relayed_while_waiting.is_empty()
    }
}

/// SPEC 3.1 step 3: before any application message, the selected path must be
/// direct, or relaying must be allowed ("Direct only" off). Waits up to `wait`
/// for a direct path; if none appears, closes the connection and refuses with
/// plain words, saying nothing was sent.
pub async fn require_direct(
    conn: &Connection,
    allow_relay: bool,
    wait: Duration,
) -> Result<GateOpen, Refusal> {
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + wait;
    let mut last = PathKind::None;
    let mut first_seen = None;
    let mut relayed_while_waiting: Vec<PathKind> = Vec::new();
    {
        let mut snapshots = conn.paths_stream();
        loop {
            match tokio::time::timeout_at(deadline, snapshots.next()).await {
                Ok(Some(list)) => {
                    last = selected_in(&list);
                    first_seen.get_or_insert_with(|| last.clone());
                    if last.is_direct() || (allow_relay && last.is_relayed()) {
                        return Ok(GateOpen {
                            path: last,
                            first_seen: first_seen.unwrap_or(PathKind::None),
                            relayed_while_waiting,
                            waited: started.elapsed(),
                            helper_at_open: helper_traffic(conn),
                        });
                    }
                    if last.is_relayed() && relayed_while_waiting.last() != Some(&last) {
                        relayed_while_waiting.push(last.clone());
                    }
                }
                Ok(None) => {
                    return Err(Refusal::NoDirectPath(
                        "Could not open a direct path between the two computers: the connection \
                         closed before one was made. Nothing was sent."
                            .into(),
                    ));
                }
                Err(_elapsed) => break,
            }
        }
    }
    // Measured before closing, while the relay path still exists.
    let helper = helper_traffic(conn);
    conn.close(
        VarInt::from_u32(close_code::NO_DIRECT_PATH),
        b"no direct path",
    );
    Err(no_direct_path(wait, &last, &helper))
}

/// The plain refusal when no direct path opened in time.
fn no_direct_path(wait: Duration, last: &PathKind, helper: &HelperTraffic) -> Refusal {
    let secs = wait.as_secs();
    let msg = match last {
        PathKind::Relayed(url) => format!(
            "Could not open a direct path between the two computers within {secs} seconds; \
             nothing was sent. The two computers found each other through the introductions \
             server ({url}), but their networks did not let a direct connection through. This \
             is common when one computer is on a phone hotspot or mobile data, whose operator \
             hides it behind its own router. \"Direct only\" is on, so nothing was sent through \
             the server either (through it: {}). What to try: another network for one of the \
             computers (home Wi-Fi instead of the hotspot, or a different phone), turning on \
             UPnP or IPv6 on the home router, or both computers on the same network.",
            human_bytes(helper.total_bytes())
        ),
        _ => format!(
            "Could not open a direct path between the two computers within {secs} seconds; \
             nothing was sent. \"Direct only\" is on, so nothing was sent. Try putting both \
             computers on the same network, or check that the firewall allows Evani.Link."
        ),
    };
    Refusal::NoDirectPath(msg)
}

/// How often the watch reads the relay paths' counters.
const WATCH_EVERY: Duration = Duration::from_millis(100);

/// Watches the connection for as long as it lives:
///
/// * path changes: records whether a relay was ever selected, prints a warning
///   when it is, and with "Direct only" on closes the link at once so job data
///   never continues over a relay (SPEC 6.3: "Path drops to relay mid-job: not
///   possible");
/// * the relay paths' counters: with "Direct only" on, a single
///   application-data frame on a relay path closes the link at once. The
///   largest counts seen are kept for the report, since a relay path's
///   counters go away when Iroh closes that path.
pub struct PathMonitor {
    relay_selected: Arc<AtomicBool>,
    app_data_on_relay: Arc<AtomicBool>,
    seen: Arc<Mutex<HashMap<PathId, HelperTraffic>>>,
    /// Set when "Same network only" closed the link, with why.
    off_network: Arc<Mutex<Option<OffNetwork>>>,
    task: JoinHandle<()>,
    watch: JoinHandle<()>,
}

/// "Same network only" closes the link: records why and closes with its code. The
/// log line says which path it was and why it was refused ([`ScopeGuard::explain`]).
fn close_off_network(
    conn: &Connection,
    slot: &Mutex<Option<OffNetwork>>,
    off: OffNetwork,
    guard: &ScopeGuard,
    kind: &PathKind,
) {
    let first = {
        let mut s = slot.lock().unwrap_or_else(|p| p.into_inner());
        let first = s.is_none();
        s.get_or_insert(off);
        first
    };
    if first {
        tracing::info!(
            "Same network only: closing the link ({}). {}",
            off.words(),
            guard.explain(kind, selected_local_ip(conn))
        );
    }
    conn.close(
        VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK),
        b"not_on_this_network",
    );
}

impl PathMonitor {
    pub fn start(conn: &Connection, allow_relay: bool) -> Self {
        Self::start_guarded(conn, allow_relay, None)
    }

    /// Like [`PathMonitor::start`], and with a "Same network only" guard: the link
    /// is closed as soon as its selected path leaves the home network (a move to a
    /// relay or to an internet address), on the path change itself and, should a
    /// change be missed or the setting change, within [`WATCH_EVERY`].
    pub fn start_guarded(
        conn: &Connection,
        allow_relay: bool,
        guard: Option<Arc<ScopeGuard>>,
    ) -> Self {
        let relay_selected = Arc::new(AtomicBool::new(selected(conn).is_relayed()));
        let app_data_on_relay = Arc::new(AtomicBool::new(false));
        let seen: Arc<Mutex<HashMap<PathId, HelperTraffic>>> =
            Arc::new(Mutex::new(relay_counts(conn).into_iter().collect()));
        let off_network: Arc<Mutex<Option<OffNetwork>>> = Arc::new(Mutex::new(None));
        let flag = relay_selected.clone();
        let mut events = conn.path_events();
        let handle = conn.weak_handle();
        let event_guard = guard.clone();
        let event_off = off_network.clone();
        let task = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                let PathEvent::Selected { remote_addr, .. } = event else {
                    continue;
                };
                let kind = PathKind::from_transport(&remote_addr);
                if let Some(g) = &event_guard
                    && let Verdict::Refused(off) = g.verdict(&kind)
                {
                    if kind.is_relayed() {
                        flag.store(true, Ordering::SeqCst);
                    }
                    if let Some(conn) = handle.upgrade() {
                        close_off_network(&conn, &event_off, off, g, &kind);
                    }
                    break;
                }
                if kind.is_relayed() {
                    flag.store(true, Ordering::SeqCst);
                    eprintln!("WARNING: the link moved to a relay: {kind}.");
                    if !allow_relay {
                        eprintln!(
                            "\"Direct only\" is on: closing the link so no data goes through the relay."
                        );
                        if let Some(conn) = handle.upgrade() {
                            conn.close(
                                VarInt::from_u32(close_code::NO_DIRECT_PATH),
                                b"direct path lost",
                            );
                        }
                        break;
                    }
                } else {
                    eprintln!("Path changed: {kind}.");
                }
            }
        });
        let watch = {
            let handle = conn.weak_handle();
            let seen = seen.clone();
            let tripped = app_data_on_relay.clone();
            let off_network = off_network.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(WATCH_EVERY).await;
                    let Some(conn) = handle.upgrade() else { break };
                    let now_path = selected(&conn);
                    if let Some(g) = &guard
                        && let Verdict::Refused(off) = g.verdict(&now_path)
                    {
                        close_off_network(&conn, &off_network, off, g, &now_path);
                        break;
                    }
                    let now = relay_counts(&conn);
                    let mut leaked = false;
                    {
                        let mut seen = seen.lock().expect("watch lock");
                        for (id, c) in now {
                            let e = seen.entry(id).or_default();
                            *e = e.max(&c);
                            leaked |= !e.no_app_data();
                        }
                    }
                    if leaked && !tripped.swap(true, Ordering::SeqCst) {
                        eprintln!(
                            "WARNING: application data was counted on the path through the \
                             server."
                        );
                        if !allow_relay {
                            eprintln!("\"Direct only\" is on: closing the link at once.");
                            conn.close(
                                VarInt::from_u32(close_code::NO_DIRECT_PATH),
                                b"data on relay path",
                            );
                            break;
                        }
                    }
                }
            })
        };
        Self {
            relay_selected,
            app_data_on_relay,
            seen,
            off_network,
            task,
            watch,
        }
    }

    /// Why "Same network only" closed the link, if it did.
    pub fn off_network(&self) -> Option<OffNetwork> {
        *self.off_network.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// True if a relay path was selected at any time while monitored.
    pub fn relay_was_selected(&self) -> bool {
        self.relay_selected.load(Ordering::SeqCst)
    }

    /// True if application data was ever counted on a relay path.
    pub fn app_data_on_relay(&self) -> bool {
        self.app_data_on_relay.load(Ordering::SeqCst)
    }

    /// Everything counted on relay paths for this connection so far,
    /// including paths Iroh has closed since. Reads the open ones once more.
    pub fn helper_traffic(&self, conn: &Connection) -> HelperTraffic {
        let mut seen = self.seen.lock().expect("watch lock");
        for (id, c) in relay_counts(conn) {
            let e = seen.entry(id).or_default();
            *e = e.max(&c);
        }
        let mut t = HelperTraffic::default();
        for c in seen.values() {
            t.add(c);
        }
        if !t.no_app_data() {
            self.app_data_on_relay.store(true, Ordering::SeqCst);
        }
        t
    }
}

impl Drop for PathMonitor {
    fn drop(&mut self) {
        self.task.abort();
        self.watch.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_follow_the_address_and_the_override() {
        // One test owns the process-wide override, so nothing races it.
        set_place_override(None);
        let lan: IpAddr = "192.168.1.4".parse().unwrap();
        let wan: IpAddr = "8.8.8.8".parse().unwrap();
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(place_of(lan), Place::Home);
        assert_eq!(place_of(lo), Place::Home);
        assert_eq!(place_of(wan), Place::Internet);
        assert_eq!(link_scope(lo), Scope::ThisComputer);
        set_place_override(Some(Place::Internet));
        assert_eq!(place_of(lan), Place::Internet);
        assert_eq!(place_of(lo), Place::Internet);
        assert_eq!(link_scope(lo), Scope::Internet);
        // The real scope (for binding) never changes.
        assert_eq!(network_scope(lo), Scope::ThisComputer);
        set_place_override(Some(Place::Home));
        assert_eq!(place_of(wan), Place::Home);
        assert_eq!(link_scope(wan), Scope::SameNetwork);
        set_place_override(None);
        assert_eq!(place_of(wan), Place::Internet);

        // 0.6.9: a public IPv6 path in this PC's own home /64 is the home network
        // for the features (place, link scope); the next /64 isn't; the owner's
        // "internet" choice still wins.
        crate::scope::set_test_home_adapters(Some(vec![home_v6_adapter()]));
        let on: IpAddr = "2a02:8070:61c0:1f00::5".parse().unwrap();
        let off: IpAddr = "2a02:8070:61c0:1f01::5".parse().unwrap();
        assert_eq!(place_of(on), Place::Home);
        assert_eq!(link_scope(on), Scope::SameNetwork);
        assert_eq!(place_of(off), Place::Internet);
        assert_eq!(link_scope(off), Scope::Internet);
        set_place_override(Some(Place::Internet));
        assert_eq!(place_of(on), Place::Internet);
        assert_eq!(link_scope(on), Scope::Internet);
        set_place_override(None);
        crate::scope::set_test_home_adapters(None);

        assert_eq!(Place::parse("Internet"), Some(Place::Internet));
        assert_eq!(Place::parse("lan"), Some(Place::Home));
        assert_eq!(Place::parse("auto"), None);
    }

    #[test]
    fn an_on_link_public_ipv6_path_counts_as_the_same_network() {
        let v6: IpAddr = "2601:640:8a00:1f::5".parse().unwrap();
        assert_eq!(home_scope_with(v6, |_| true), Scope::SameNetwork);
        assert_eq!(home_scope_with(v6, |_| false), Scope::Internet);
        // Only an address network_scope calls the internet is ever asked about.
        for ip in ["192.168.1.4", "127.0.0.1", "fe80::1", "fd00::1"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!(
                home_scope_with(ip, |_| panic!("asked about {ip}")),
                network_scope(ip)
            );
        }
        // Public IPv4 never moves.
        let wan: IpAddr = "8.8.8.8".parse().unwrap();
        assert_eq!(home_scope(wan), Scope::Internet);

        // Against this PC's adapters (made up here): the home /64 is the same
        // network, in the status words too; the next /64 and NAT64 stay the internet.
        crate::scope::set_test_home_adapters(Some(vec![home_v6_adapter()]));
        let on: SocketAddr = "[2a02:8070:61c0:1f00::5]:4433".parse().unwrap();
        assert_eq!(home_scope(on.ip()), Scope::SameNetwork);
        assert!(
            PathKind::Direct(on)
                .to_string()
                .starts_with("Direct, same network")
        );
        for off in ["[2a02:8070:61c0:1f01::5]:4433", "[64:ff9b::a00:5]:4433"] {
            let off: SocketAddr = off.parse().unwrap();
            assert_eq!(home_scope(off.ip()), Scope::Internet, "{off}");
            assert!(
                PathKind::Direct(off)
                    .to_string()
                    .starts_with("Direct, internet"),
                "{off}"
            );
        }
        // Without a private IPv4 on that adapter (straight on the provider's line): no.
        let mut line = home_v6_adapter();
        line.addrs.retain(|a| a.ip.is_ipv6());
        crate::scope::set_test_home_adapters(Some(vec![line]));
        assert_eq!(home_scope(on.ip()), Scope::Internet);
        crate::scope::set_test_home_adapters(None);
    }

    /// A home adapter behind a router: a private IPv4 address and the router's
    /// public /64.
    fn home_v6_adapter() -> crate::adapters::Adapter {
        let addr = |ip: &str, prefix| crate::adapters::AdapterAddr {
            ip: ip.parse().unwrap(),
            prefix,
        };
        crate::adapters::Adapter {
            name: "en5".into(),
            kind: crate::adapters::AdapterKind::Ethernet,
            index: 7,
            addrs: vec![
                addr("10.0.0.12", 24),
                addr("fe80::1c2:3", 64),
                addr("2a02:8070:61c0:1f00::9", 64),
            ],
        }
    }

    #[test]
    fn scopes() {
        assert_eq!(
            network_scope("127.0.0.1".parse().unwrap()),
            Scope::ThisComputer
        );
        assert_eq!(network_scope("::1".parse().unwrap()), Scope::ThisComputer);
        assert_eq!(
            network_scope("192.168.1.4".parse().unwrap()),
            Scope::SameNetwork
        );
        assert_eq!(
            network_scope("10.0.0.9".parse().unwrap()),
            Scope::SameNetwork
        );
        assert_eq!(
            network_scope("100.101.1.2".parse().unwrap()),
            Scope::SameNetwork
        );
        assert_eq!(
            network_scope("fe80::1".parse().unwrap()),
            Scope::SameNetwork
        );
        assert_eq!(
            network_scope("fd12::1".parse().unwrap()),
            Scope::SameNetwork
        );
        assert_eq!(
            network_scope("::ffff:192.168.0.2".parse().unwrap()),
            Scope::SameNetwork
        );
        assert_eq!(network_scope("8.8.8.8".parse().unwrap()), Scope::Internet);
        assert_eq!(
            network_scope("2001:db8::1".parse().unwrap()),
            Scope::Internet
        );
    }

    #[test]
    fn kinds_and_wording() {
        let d = PathKind::from_transport(&TransportAddr::Ip("192.168.1.4:5000".parse().unwrap()));
        assert!(d.is_direct() && !d.is_relayed());
        assert_eq!(d.tag(), "direct");
        assert_eq!(d.to_string(), "Direct, same network [192.168.1.4:5000]");

        let r = PathKind::from_transport(&TransportAddr::Relay(
            "https://relay.example.org./".parse().unwrap(),
        ));
        assert!(r.is_relayed() && !r.is_direct());
        assert_eq!(r.tag(), "relayed");
        assert!(
            r.to_string()
                .starts_with("RELAYED through https://relay.example.org")
        );
    }

    #[test]
    fn helper_traffic_wording_and_the_refusal() {
        let none = HelperTraffic::default();
        assert!(none.no_app_data());
        assert!(none.to_string().starts_with("nothing"));
        let setup = HelperTraffic {
            bytes_sent: 4_200,
            bytes_received: 3_900,
            ..Default::default()
        };
        assert!(setup.no_app_data());
        let s = setup.to_string();
        assert!(
            s.contains("4.2 KB sent and 3.9 KB received") && s.ends_with("no file or message data"),
            "{s}"
        );
        let leak = HelperTraffic {
            stream_frames_sent: 2,
            ..setup
        };
        assert!(!leak.no_app_data());
        assert!(
            leak.to_string()
                .contains("APPLICATION DATA: 2 data frames sent")
        );
        assert_eq!(human_bytes(999), "999 bytes");
        assert_eq!(human_bytes(1_500_000), "1.5 MB");

        // The refusal says in plain words that no direct path opened and nothing was sent.
        let r = no_direct_path(
            Duration::from_secs(30),
            &PathKind::Relayed("https://relay.example.org./".into()),
            &setup,
        );
        let m = r.to_string();
        assert!(m.starts_with("Could not open a direct path between the two computers within 30 seconds; nothing was sent."), "{m}");
        assert!(
            m.contains("\"Direct only\" is on, so nothing was sent through the server either"),
            "{m}"
        );
        assert!(m.contains("phone hotspot"), "{m}");
        assert_eq!(r.exit_code(), close_code::NO_DIRECT_PATH);
    }
}
