//! The two roles of the connection test: listen-and-receive, and
//! connect-and-send. Both run the same handshake (SPEC 3.1): step 1 key, step 2
//! pin, step 3 path, step 4 `Hello`, then the version check and the Premium
//! check (a stub for now).
//!
//! Only paired computers get anywhere (SPEC 2.4). The dialler never dials a
//! key that is not on its paired list. The listener checks the dialler's key
//! the moment the encrypted handshake has proven it and, if it is not on the
//! list, closes the connection at once: nothing is sent to it and nothing it
//! sent is read.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
#[cfg(not(feature = "release-hints"))]
use iroh::address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey, Watcher,
    endpoint::{
        Builder, ConnectError, Connection, ConnectionError, PortmapperConfig, VarInt, presets,
    },
};

use crate::diag::{
    ALPN, close_code, entitlement,
    intro::Introductions,
    path::{self, HelperTraffic, PathKind, PathMonitor, Refusal},
    testdata,
    trust::{TrustList, fingerprint},
    wire::{Hello, Msg, check_versions, read_msg, write_msg},
};

/// How long the dialler tries before giving up on reaching the other side
/// when it has the other computer's addresses (a ticket, no server).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The same when the other computer is looked up by key through an
/// introductions server first: the lookup and the relay add a little.
pub const LOOKUP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default wait for a direct path after connecting. Hole punching across two
/// networks usually takes a few seconds; this leaves room for slow mobile links.
pub const DIRECT_WAIT: Duration = Duration::from_secs(30);
/// How long to wait for a message before treating the other side as gone.
pub const MSG_TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes per disk read or write, and per hand-over between the disk thread and
/// the network task.
const IO_CHUNK: usize = 1024 * 1024;
/// Chunks queued between the disk thread and the network task (16 MiB).
const QUEUE_CHUNKS: usize = 16;

/// Sender's disk thread: reads `path` in [`IO_CHUNK`] pieces into `tx` until
/// the end of the file, an error, or the network task hanging up.
fn read_ahead(path: &Path, tx: &tokio::sync::mpsc::Sender<std::io::Result<Bytes>>) {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.blocking_send(Err(e));
            return;
        }
    };
    loop {
        let mut buf = vec![0u8; IO_CHUNK];
        let mut filled = 0;
        while filled < buf.len() {
            match f.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
        if filled == 0 {
            return;
        }
        buf.truncate(filled);
        if tx.blocking_send(Ok(Bytes::from(buf))).is_err() || filled < IO_CHUNK {
            return;
        }
    }
}

/// Receiver's disk thread: hashes every chunk and writes it to `path`, then
/// forces it to disk. Returns the hash of everything that was written.
fn hash_and_write(
    path: &Path,
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
) -> std::io::Result<blake3::Hash> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    let mut hasher = blake3::Hasher::new();
    while let Some(buf) = rx.blocking_recv() {
        hasher.update(&buf);
        f.write_all(&buf)?;
    }
    f.sync_all()?;
    Ok(hasher.finalize())
}

#[derive(Debug, Clone)]
pub struct Options {
    /// App version sent in `Hello`. Normally [`crate::diag::APP_VERSION`].
    pub app_version: String,
    /// Name shown to the other side.
    pub device_name: String,
    /// Bind to this one address instead of all interfaces.
    pub bind: Option<SocketAddr>,
    /// The introductions server, if any ([`crate::diag::intro`]). Default: none.
    pub introductions: Introductions,
    /// "Direct only" off: allow job data over the relay, flagged. Has an
    /// effect only with the owner's own server; public servers never carry data.
    pub allow_relay: bool,
    /// Ask the home router for a port mapping (UPnP, NAT-PMP, PCP).
    pub portmap: bool,
    /// Device key. `None`: a fresh key for this run.
    pub secret_key: Option<SecretKey>,
    /// How long to wait for a direct path before refusing.
    pub direct_wait: Duration,
    /// The computers this one is paired with. Only these are dialled or
    /// answered. Empty by default: nobody gets in until pairing.
    pub trusted: TrustList,
    /// TEST ONLY: accept the self-signed certificate of a throwaway relay on
    /// this computer. Has an effect only in builds with the `relay-test` feature.
    pub insecure_relay_tls: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            app_version: crate::diag::APP_VERSION.to_string(),
            device_name: default_device_name(),
            bind: None,
            introductions: Introductions::Off,
            allow_relay: false,
            portmap: true,
            secret_key: None,
            direct_wait: DIRECT_WAIT,
            trusted: TrustList::new(),
            insecure_relay_tls: false,
        }
    }
}

impl Options {
    /// Whether job data may go through a relay: only with "Direct only" off
    /// AND a relay the owner runs. n0's public servers never carry data.
    pub fn relay_for_data(&self) -> bool {
        self.allow_relay && matches!(self.introductions, Introductions::Own(_))
    }
}

/// Where to dial a paired computer: its key, plus the ticket's addresses if a
/// ticket was given, plus where the introductions server says it waits. With
/// n0's servers the relay it waits at is looked up by key (`dns.iroh.link`);
/// with the owner's own server both computers wait at that one relay.
pub fn target_for(
    peer: EndpointId,
    ticket: Option<EndpointAddr>,
    intro: &Introductions,
) -> anyhow::Result<EndpointAddr> {
    let mut addr = match ticket {
        Some(t) if t.id != peer => bail!("the ticket is for another computer"),
        Some(t) => t,
        None => EndpointAddr::new(peer),
    };
    match intro {
        Introductions::Off if addr.is_empty() => bail!(
            "The introductions server is off on this computer, so it cannot find the other \
             computer by its key alone. Give the ticket that the other computer prints, or turn \
             introductions on (`evani-link settings introductions n0`)."
        ),
        Introductions::Off | Introductions::N0Public => {}
        Introductions::Own(url) => addr = addr.with_relay_url(url.clone()),
    }
    Ok(addr)
}

/// The computer's name from the environment (Windows sets COMPUTERNAME; most
/// macOS and Linux shells set HOSTNAME), or a neutral fallback.
pub fn default_device_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| format!("{} computer", std::env::consts::OS))
}

/// Endpoint settings for Evani.Link. Starts from Iroh's `Minimal` preset: no
/// address lookup service and no relay. Then, by the introductions setting:
///
/// * `Off`: nothing is added, so no server at all is contacted.
/// * `N0Public`: n0's production relays, plus n0's address lookup: this
///   computer publishes a signed record of the relay it waits at (relay
///   address only, never its IP addresses: Iroh's `relay_only` filter) under
///   its key at `dns.iroh.link`, and looks the other computer up there.
/// * `Own(url)`: only that relay; nothing of n0's is contacted.
pub fn endpoint_builder(opts: &Options) -> anyhow::Result<Builder> {
    endpoint_builder_for(opts, ALPN)
}

/// [`endpoint_builder`] that answers only `alpn`: [`ALPN`] for the link,
/// [`crate::diag::pairing::PAIR_ALPN`] while pairing. A computer that is pairing
/// does not answer link connections, and the other way round.
pub fn endpoint_builder_for(opts: &Options, alpn: &[u8]) -> anyhow::Result<Builder> {
    let mut b = Endpoint::builder(presets::Minimal).alpns(vec![alpn.to_vec()]);
    if let Some(key) = &opts.secret_key {
        b = b.secret_key(key.clone());
    }
    b = b.relay_mode(opts.introductions.relay_mode());
    // Release builds (feature `release-hints`) never add n0's address lookups.
    #[cfg(not(feature = "release-hints"))]
    if opts.introductions == Introductions::N0Public {
        b = b
            .address_lookup(PkarrPublisher::n0_dns())
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns());
    }
    #[cfg(feature = "relay-test")]
    if opts.insecure_relay_tls {
        b = b.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify());
    }
    if let Some(addr) = opts.bind {
        b = b
            .clear_ip_transports()
            .bind_addr(addr)
            .with_context(|| format!("cannot use the address {addr}"))?;
    }
    if !opts.portmap {
        b = b.portmapper_config(PortmapperConfig::Disabled);
    }
    Ok(b)
}

pub async fn bind(opts: &Options) -> anyhow::Result<Endpoint> {
    bind_for(opts, ALPN).await
}

/// [`bind`] for one protocol name (see [`endpoint_builder_for`]).
pub async fn bind_for(opts: &Options, alpn: &[u8]) -> anyhow::Result<Endpoint> {
    endpoint_builder_for(opts, alpn)?
        .bind()
        .await
        .context("could not open the network socket")
}

/// Dials `target` by its key, with plain words for the usual failures.
/// `intro` says how the other computer is being found (for the wording).
pub(crate) async fn dial(
    ep: &Endpoint,
    target: EndpointAddr,
    alpn: &[u8],
    intro: &Introductions,
) -> anyhow::Result<Connection> {
    let peer = target.id;
    // Only the key: the introductions server has to find it.
    let by_lookup = target.ip_addrs().next().is_none();
    let timeout = if intro.is_on() {
        LOOKUP_CONNECT_TIMEOUT
    } else {
        CONNECT_TIMEOUT
    };
    let e = match tokio::time::timeout(timeout, ep.connect(target, alpn)).await {
        Err(_) if by_lookup => bail!(
            "Could not reach the other computer within {} seconds through the introductions \
             server. Check that it is switched on, online and waiting (1-listen), that both \
             computers use the same introductions setting, and that the firewall allows \
             Evani.Link on both. Nothing was sent.",
            timeout.as_secs()
        ),
        Err(_) => bail!(
            "Could not reach the other computer within {} seconds. Check the ticket, that \
             both computers are switched on and online, and that the firewall allows Evani.Link.",
            timeout.as_secs()
        ),
        Ok(Ok(conn)) => return Ok(conn),
        Ok(Err(e)) => e,
    };
    if let ConnectError::Connection { source, .. } = &e
        && let Some(refusal) = peer_refusal(source, peer)
    {
        return Err(refusal.into());
    }
    let detail = format!("{e:#}");
    if detail.contains("peer certificate") {
        bail!(
            "Not connected: the computer at that address could not prove it holds the key \
             in the ticket, so it is not the computer you meant. Ask the other computer \
             for a fresh ticket."
        )
    }
    if detail.contains("application protocol") || detail.contains("known protocol") {
        if alpn == crate::diag::pairing::PAIR_ALPN {
            bail!(
                "Not paired: the other computer is not waiting to pair (it may be waiting for a \
                 file instead). Start pairing on it first, then use the new ticket and code."
            )
        }
        bail!(
            "Not connected: the other computer is not waiting for a file (it may be waiting to \
             pair instead). Start listening on it first, then use the new ticket."
        )
    }
    if by_lookup
        && (detail.contains("lookup")
            || detail.contains("addressing")
            || detail.contains("no addr"))
    {
        bail!(
            "Could not find the other computer through the introductions server ({}): it is not \
             waiting right now, or it uses a different introductions setting. Start 1-listen on \
             it first, then try again. Nothing was sent. (Detail: {detail})",
            intro.servers()
        )
    }
    bail!("could not connect to the other computer: {detail}")
}

/// If the other computer refused with one of the refusal codes, that refusal
/// in plain words.
fn peer_refusal(reason: &ConnectionError, peer: EndpointId) -> Option<Refusal> {
    let ConnectionError::ApplicationClosed(close) = reason else {
        return None;
    };
    let code = close.error_code;
    if code == VarInt::from_u32(close_code::NOT_PAIRED) {
        Some(Refusal::NotPaired(format!(
            "Not connected: the other computer (key {}) refused this computer, because this \
             computer is not on its list of paired computers (it may have been removed there). \
             No file was sent. Pair the two computers again.",
            fingerprint(&peer)
        )))
    } else if code == VarInt::from_u32(close_code::PAIRING_FAILED) {
        Some(Refusal::PairingFailed(
            "Pairing failed: the other computer says the pairing codes did not match. Nothing \
             was paired, and that code is now used up. Start pairing again on the computer that \
             shows the code, and type the new code carefully."
                .into(),
        ))
    } else {
        None
    }
}

/// When a step fails because the other computer closed the link with a
/// refusal code, the refusal in plain words instead of the low-level error.
/// Waits up to 2 seconds for the close to arrive.
pub(crate) async fn explain_peer_close(conn: &Connection, err: anyhow::Error) -> anyhow::Error {
    let reason = match conn.close_reason() {
        Some(r) => r,
        None => match tokio::time::timeout(Duration::from_secs(2), conn.closed()).await {
            Ok(r) => r,
            Err(_) => return err,
        },
    };
    match peer_refusal(&reason, conn.remote_id()) {
        Some(refusal) => refusal.into(),
        None => err,
    }
}

/// This endpoint's key and addresses, once the local addresses are known (and
/// the home relay, if one is set). Gives up waiting after `wait`.
pub async fn local_addr(ep: &Endpoint, want_relay: bool, wait: Duration) -> EndpointAddr {
    let mut w = ep.watch_addr();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let addr = w.get();
        let has_ip = addr.ip_addrs().next().is_some();
        let has_relay = addr.relay_urls().next().is_some();
        if has_ip && (!want_relay || has_relay) {
            return addr;
        }
        match tokio::time::timeout_at(deadline, w.updated()).await {
            Ok(Ok(_)) => continue,
            _ => return w.get(),
        }
    }
}

/// What one side saw, for the summary.
#[derive(Debug, Clone)]
pub struct Report {
    pub peer_id: EndpointId,
    pub peer: Hello,
    /// The introductions setting in force ([`Introductions::tag`]).
    pub introductions: &'static str,
    /// Dialler only: the other computer was found by its key alone, through
    /// the introductions server (no ticket addresses).
    pub found_by_key: bool,
    /// Selected path the moment the connection was up, before the gate:
    /// `Relayed` when it was made through the introductions server.
    pub path_at_connect: PathKind,
    /// How long the gate held (nothing sent) until the path was direct.
    pub direct_after: Duration,
    /// Selected path when the gate opened and the first message was sent.
    pub path_at_start: PathKind,
    pub path_at_end: PathKind,
    /// Job data went through a relay: a relay was selected after the gate, or
    /// application data was counted on a relay path.
    pub relay_used: bool,
    /// What went over relay paths on this connection, from this computer's side.
    pub helper: HelperTraffic,
    pub file: PathBuf,
    pub bytes: u64,
    pub hash: blake3::Hash,
    /// Time the file took on the network. Sender: from opening the file stream
    /// until the receiver acknowledged the last byte. Receiver: from the first
    /// byte arriving until the last byte was written to disk. Checksum work
    /// before and after is not counted.
    pub transfer_time: Duration,
    /// QUIC statistics of the selected path at the end ([`path::stats_line`]).
    pub link_stats: String,
}

/// Speed figures for one transfer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Speed {
    pub bytes: u64,
    pub seconds: f64,
}

impl Speed {
    fn secs(&self) -> f64 {
        self.seconds.max(1e-9)
    }
    /// Megabytes (1,000,000 bytes) per second.
    pub fn mb_per_s(&self) -> f64 {
        self.bytes as f64 / 1e6 / self.secs()
    }
    /// Mebibytes (1,048,576 bytes) per second.
    pub fn mib_per_s(&self) -> f64 {
        self.bytes as f64 / (1024.0 * 1024.0) / self.secs()
    }
    /// Megabits per second, as network speeds are usually quoted.
    pub fn mbit_per_s(&self) -> f64 {
        self.mb_per_s() * 8.0
    }
}

impl std::fmt::Display for Speed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:.2} MB ({} bytes) in {:.3} s = {:.1} MB/s ({:.1} MiB/s, {:.0} Mbit/s)",
            self.bytes as f64 / 1e6,
            self.bytes,
            self.seconds,
            self.mb_per_s(),
            self.mib_per_s(),
            self.mbit_per_s()
        )
    }
}

impl Report {
    pub fn speed(&self) -> Speed {
        Speed {
            bytes: self.bytes,
            seconds: self.transfer_time.as_secs_f64(),
        }
    }
}

fn describe(h: &Hello) -> String {
    format!(
        "the other computer ({}, {} {})",
        h.device_name, h.os, h.arch
    )
}

async fn recv_msg(recv: &mut iroh::endpoint::RecvStream) -> anyhow::Result<Msg> {
    tokio::time::timeout(MSG_TIMEOUT, read_msg(recv))
        .await
        .map_err(|_| anyhow!("the other computer stopped answering"))?
}

fn close(conn: &Connection, code: u32, reason: &[u8]) {
    conn.close(VarInt::from_u32(code), reason);
}

/// SPEC 3.1 step 3 with words for the person at the computer: says when the
/// connection came in through the introductions server and the gate is
/// holding, and when the direct path opened. Nothing is sent or read before
/// this returns `Ok`.
pub(crate) async fn wait_for_direct(
    conn: &Connection,
    opts: &Options,
    what: &str,
) -> Result<path::GateOpen, Refusal> {
    let now = path::selected(conn);
    let allow = opts.relay_for_data();
    if !now.is_direct() && !(allow && now.is_relayed()) {
        println!(
            "Connected, for now only {} ({}). Waiting up to {} s for a direct path; nothing is \
             {what} until it opens...",
            match now {
                PathKind::Relayed(_) => "through the introductions server",
                _ => "without a selected path",
            },
            now,
            opts.direct_wait.as_secs()
        );
    }
    let gate = path::require_direct(conn, allow, opts.direct_wait).await?;
    if gate.held_while_relayed() {
        println!(
            "Direct path open after {:.1} s: {}. Only now does anything get {what}.",
            gate.waited.as_secs_f64(),
            gate.path
        );
    }
    Ok(gate)
}

/// Dials the other computer by its key, runs the handshake and sends `file`.
pub async fn connect_and_send(
    ep: &Endpoint,
    target: EndpointAddr,
    opts: &Options,
    file: &Path,
) -> anyhow::Result<Report> {
    let peer_id = target.id;
    // Step 2, this side: only a paired computer is ever dialled (SPEC 1.4).
    if !opts.trusted.contains(&peer_id) {
        return Err(Refusal::NotPaired(format!(
            "Not connected: this computer is not paired with the computer in that ticket (key \
             {}), so it was not contacted and nothing was sent. Pair them first: start pairing \
             on that computer, then join it from this one with the code it shows.",
            fingerprint(&peer_id)
        ))
        .into());
    }
    let found_by_key = target.ip_addrs().next().is_none();
    // Step 1: QUIC + TLS handshake proves the far end holds the key in the ticket.
    let conn = dial(ep, target, ALPN, &opts.introductions).await?;
    debug_assert_eq!(conn.remote_id(), peer_id);
    match send_on(&conn, peer_id, opts, file, found_by_key).await {
        Ok(report) => Ok(report),
        // The other computer may have refused this one (step 2, its side).
        Err(e) => Err(explain_peer_close(&conn, e).await),
    }
}

async fn send_on(
    conn: &Connection,
    peer_id: EndpointId,
    opts: &Options,
    file: &Path,
    found_by_key: bool,
) -> anyhow::Result<Report> {
    // Step 3: no application data until the path is direct (or relay allowed).
    let gate = wait_for_direct(conn, opts, "sent").await?;
    let monitor = PathMonitor::start(conn, opts.relay_for_data());

    // Step 4: Hello both ways on the control stream.
    let (mut send, mut recv) = conn.open_bi().await?;
    let ours = Hello::local(&opts.app_version, &opts.device_name);
    write_msg(&mut send, &Msg::Hello(ours.clone())).await?;
    let theirs = match recv_msg(&mut recv).await? {
        Msg::Hello(h) => h,
        other => bail!("expected Hello from the other computer, got {other:?}"),
    };

    // Version check first: identical app versions, or refuse.
    if let Some(msg) = check_versions(&ours, &theirs).message(&describe(&theirs)) {
        close(conn, close_code::VERSION_MISMATCH, b"version_mismatch");
        return Err(Refusal::VersionMismatch(msg).into());
    }
    // Then Premium (SPEC 2.7; a stub that always passes for now).
    if !entitlement::premium_ok(&peer_id) {
        close(conn, close_code::ERROR, b"premium_needed");
        bail!(entitlement::PREMIUM_NEEDED);
    }

    // Transfer: manifest first (SPEC 6.4), then the bytes on their own stream.
    let (size, hash) = testdata::hash_file_async(file)
        .await
        .with_context(|| format!("cannot read {}", file.display()))?;
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("the test file needs a plain UTF-8 name"))?
        .to_string();
    write_msg(
        &mut send,
        &Msg::TransferManifest {
            name,
            size,
            blake3: *hash.as_bytes(),
        },
    )
    .await?;

    let started = Instant::now();
    let mut data = conn.open_uni().await?;
    // A separate thread reads the file ahead into a short queue, so the
    // network never waits on the disk and the disk never waits on the network.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(QUEUE_CHUNKS);
    let path = file.to_path_buf();
    let reader = tokio::task::spawn_blocking(move || read_ahead(&path, &tx));
    let mut sent = 0u64;
    while let Some(chunk) = rx.recv().await {
        let chunk = chunk.with_context(|| format!("cannot read {}", file.display()))?;
        sent += chunk.len() as u64;
        data.write_chunk(chunk)
            .await
            .context("the link broke while sending")?;
    }
    reader.await?;
    data.finish()?;
    if sent != size {
        bail!("the test file changed while it was being sent");
    }
    // Speed is measured until the other computer has acknowledged every byte,
    // not when the last byte left this computer's buffers.
    tokio::time::timeout(MSG_TIMEOUT, data.stopped())
        .await
        .map_err(|_| anyhow!("the other computer stopped acknowledging the file"))?
        .context("the link broke while sending")?;
    let transfer_time = started.elapsed();

    let verdict = recv_msg(&mut recv).await?;
    let (ok, their_size, their_hash) = match verdict {
        Msg::TransferComplete { ok, size, blake3 } => (ok, size, blake3::Hash::from_bytes(blake3)),
        other => bail!("expected the transfer result, got {other:?}"),
    };
    let _ = write_msg(
        &mut send,
        &Msg::Goodbye {
            reason: "done".into(),
        },
    )
    .await;
    let _ = send.finish();

    let helper = monitor.helper_traffic(conn);
    let report = Report {
        peer_id,
        peer: theirs,
        introductions: opts.introductions.tag(),
        found_by_key,
        path_at_connect: gate.first_seen,
        direct_after: gate.waited,
        path_at_start: gate.path,
        path_at_end: path::selected(conn),
        relay_used: monitor.relay_was_selected() || monitor.app_data_on_relay(),
        helper,
        file: file.to_path_buf(),
        bytes: sent,
        hash,
        transfer_time,
        link_stats: path::stats_line(conn),
    };
    // Wait briefly for the receiver to close, so our Goodbye is delivered.
    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
    close(conn, close_code::DONE, b"done");

    if !ok || their_size != size || their_hash != hash {
        return Err(Refusal::ChecksumMismatch(format!(
            "The file arrived damaged: sent {size} bytes with checksum {hash}, the other computer \
             has {their_size} bytes with checksum {their_hash}."
        ))
        .into());
    }
    Ok(report)
}

/// Waits for one connection, runs the handshake and receives one file into `out_dir`.
pub async fn accept_and_receive(
    ep: &Endpoint,
    opts: &Options,
    out_dir: &Path,
) -> anyhow::Result<Report> {
    let conn = loop {
        let incoming = ep
            .accept()
            .await
            .ok_or_else(|| anyhow!("stopped listening"))?;
        // An attempt that does not get through the encrypted handshake (one
        // that wanted to pair, or a wrong key) does not end the wait.
        match incoming.await {
            Ok(conn) => break conn,
            Err(e) => eprintln!(
                "Ignored a connection attempt that did not complete the encrypted handshake \
                 (it may have been trying to pair instead): {e}"
            ),
        }
    };
    // Step 1 is done: the encrypted handshake proved the dialler holds this key.
    let peer_id = conn.remote_id();
    // Step 2: the key must be on the paired list. If not, close straight away,
    // before any stream is accepted: nothing is sent to it, nothing it sent is read.
    let Some(known) = opts.trusted.get(&peer_id) else {
        close(&conn, close_code::NOT_PAIRED, b"not_paired");
        return Err(Refusal::NotPaired(format!(
            "Refused a connection from an unknown computer (key {}). It is not on this \
             computer's list of paired computers, so nothing was sent to it and nothing it sent \
             was read. If it is your other computer, pair the two first.",
            fingerprint(&peer_id)
        ))
        .into());
    };
    println!("Connection from key {peer_id}");
    println!(
        "It is a paired computer: {} (key {}).",
        known.name,
        fingerprint(&peer_id)
    );

    let gate = wait_for_direct(&conn, opts, "read or sent").await?;
    let monitor = PathMonitor::start(&conn, opts.relay_for_data());

    let (mut send, mut recv) = tokio::time::timeout(MSG_TIMEOUT, conn.accept_bi())
        .await
        .map_err(|_| anyhow!("the other computer connected but sent nothing"))??;
    let theirs = match recv_msg(&mut recv).await? {
        Msg::Hello(h) => h,
        other => bail!("expected Hello from the other computer, got {other:?}"),
    };
    let ours = Hello::local(&opts.app_version, &opts.device_name);
    // Always answer with our Hello, so the dialler can show its own plain message.
    write_msg(&mut send, &Msg::Hello(ours.clone())).await?;

    if let Some(msg) = check_versions(&ours, &theirs).message(&describe(&theirs)) {
        // The dialler reads our Hello and closes; give it a moment, then close too.
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        close(&conn, close_code::VERSION_MISMATCH, b"version_mismatch");
        return Err(Refusal::VersionMismatch(msg).into());
    }
    // Then Premium (SPEC 2.7; a stub that always passes for now).
    if !entitlement::premium_ok(&peer_id) {
        close(&conn, close_code::ERROR, b"premium_needed");
        bail!(entitlement::PREMIUM_NEEDED);
    }

    let (name, size, want) = match recv_msg(&mut recv).await? {
        Msg::TransferManifest { name, size, blake3 } => {
            (name, size, blake3::Hash::from_bytes(blake3))
        }
        other => bail!("expected a transfer manifest, got {other:?}"),
    };
    let name = testdata::safe_file_name(&name)
        .map_err(|e| anyhow!(e))?
        .to_string();
    tokio::fs::create_dir_all(out_dir)
        .await
        .with_context(|| format!("cannot create {}", out_dir.display()))?;
    let final_path = out_dir.join(&name);
    let partial = out_dir.join(format!("{name}.partial"));

    let mut data = tokio::time::timeout(MSG_TIMEOUT, conn.accept_uni())
        .await
        .map_err(|_| anyhow!("the file never started to arrive"))??;
    // The stream shows up here once its first bytes have arrived.
    let started = Instant::now();
    // A separate thread hashes and writes to disk from a short queue, so a slow
    // disk write does not stop the network reads (and with them the sender).
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(QUEUE_CHUNKS);
    let writer = {
        let partial = partial.clone();
        tokio::task::spawn_blocking(move || hash_and_write(&partial, rx))
    };
    let mut buf = vec![0u8; IO_CHUNK];
    let mut filled = 0usize;
    let mut got = 0u64;
    let mut writer_gone = false;
    loop {
        let read = data
            .read(&mut buf[filled..])
            .await
            .context("the link broke while receiving")?;
        let done = match read {
            Some(n) => {
                got += n as u64;
                filled += n;
                if got > size {
                    bail!("the other computer sent more than the {size} bytes it announced");
                }
                false
            }
            None => true,
        };
        if filled == buf.len() || (done && filled > 0) {
            buf.truncate(filled);
            let full = std::mem::replace(&mut buf, vec![0u8; IO_CHUNK]);
            filled = 0;
            if tx.send(full).await.is_err() {
                // The writer stopped: its own error is reported below.
                writer_gone = true;
                break;
            }
        }
        if done {
            break;
        }
    }
    drop(tx);
    let stream_hash = writer
        .await?
        .with_context(|| format!("cannot write {}", partial.display()))?;
    if writer_gone {
        bail!("the received file could not be written");
    }
    let transfer_time = started.elapsed();

    // Check what actually landed on disk, not only what passed through memory.
    let (disk_size, disk_hash) = testdata::hash_file_async(&partial).await?;
    let ok = got == size && disk_size == size && stream_hash == want && disk_hash == want;
    if ok {
        tokio::fs::rename(&partial, &final_path).await?;
    }
    write_msg(
        &mut send,
        &Msg::TransferComplete {
            ok,
            size: disk_size,
            blake3: *disk_hash.as_bytes(),
        },
    )
    .await?;
    let _ = send.finish();
    // The sender answers with Goodbye; wait for it so our verdict surely arrived.
    let _ = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut recv)).await;

    let helper = monitor.helper_traffic(&conn);
    let report = Report {
        peer_id,
        peer: theirs,
        introductions: opts.introductions.tag(),
        found_by_key: false,
        path_at_connect: gate.first_seen,
        direct_after: gate.waited,
        path_at_start: gate.path,
        path_at_end: path::selected(&conn),
        relay_used: monitor.relay_was_selected() || monitor.app_data_on_relay(),
        helper,
        file: if ok { final_path } else { partial },
        bytes: disk_size,
        hash: disk_hash,
        transfer_time,
        link_stats: path::stats_line(&conn),
    };
    close(&conn, close_code::DONE, b"done");

    if !ok {
        return Err(Refusal::ChecksumMismatch(format!(
            "The file arrived damaged: expected {size} bytes with checksum {want}, received \
             {got} bytes; on disk {disk_size} bytes with checksum {disk_hash}. It was kept as {}.",
            report.file.display()
        ))
        .into());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{Introductions, Speed, target_for};
    use iroh::{EndpointAddr, SecretKey};

    #[test]
    fn dialling_a_paired_computer_needs_no_ticket_with_an_introductions_server() {
        let peer = SecretKey::from_bytes(&[3u8; 32]).public();
        // n0: the key alone; Iroh looks the relay up at dns.iroh.link.
        let t = target_for(peer, None, &Introductions::N0Public).unwrap();
        assert_eq!(t, EndpointAddr::new(peer));
        // Own server: both computers wait at that relay.
        let url: iroh::RelayUrl = "https://relay.example.org".parse().unwrap();
        let t = target_for(peer, None, &Introductions::Own(url.clone())).unwrap();
        assert_eq!(t.relay_urls().next(), Some(&url));
        assert!(t.ip_addrs().next().is_none());
        // No server at all: a ticket is needed, said in plain words.
        let e = target_for(peer, None, &Introductions::Off)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("cannot find the other computer by its key alone"),
            "{e}"
        );
        let ticket = EndpointAddr::new(peer).with_ip_addr("192.168.1.9:4000".parse().unwrap());
        assert_eq!(
            target_for(peer, Some(ticket.clone()), &Introductions::Off).unwrap(),
            ticket
        );
        let other = SecretKey::from_bytes(&[4u8; 32]).public();
        assert!(target_for(other, Some(ticket), &Introductions::Off).is_err());
    }

    #[test]
    fn public_servers_never_carry_data() {
        let mut o = super::Options {
            allow_relay: true,
            introductions: Introductions::N0Public,
            ..Default::default()
        };
        assert!(!o.relay_for_data());
        o.introductions = Introductions::Off;
        assert!(!o.relay_for_data());
        o.introductions = Introductions::Own("https://relay.example.org".parse().unwrap());
        assert!(o.relay_for_data());
        o.allow_relay = false;
        assert!(!o.relay_for_data());
    }

    #[test]
    fn speed_units() {
        let s = Speed {
            bytes: 100_000_000,
            seconds: 2.0,
        };
        assert!((s.mb_per_s() - 50.0).abs() < 1e-9);
        assert!((s.mbit_per_s() - 400.0).abs() < 1e-9);
        assert!((s.mib_per_s() - 47.68).abs() < 0.01);
        assert_eq!(
            s.to_string(),
            "100.00 MB (100000000 bytes) in 2.000 s = 50.0 MB/s (47.7 MiB/s, 400 Mbit/s)"
        );
    }
}
