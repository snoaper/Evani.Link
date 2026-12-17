//! `evani-link diag`: the spike's connection test, copied from `spike/connection-test/src/main.rs`
//! with only its import paths changed. Run as `evani-link diag <command>`.
//!
//!
//!   evani-link pair                         show a pairing code and a ticket, wait for the other computer
//!   evani-link join    <ticket> <code>      pair with the computer that shows the code
//!   evani-link listen  [options]            wait for a paired computer, receive a test file
//!   evani-link connect [ticket] [options]   dial a paired computer by its key, send a test file
//!   evani-link devices                      list the paired computers
//!   evani-link forget  <name or key>        remove a computer from the list
//!   evani-link settings [introductions <v>] show or change the introductions server
//!   evani-link firewall                     is this program allowed through the firewall?
//!
//! Run `evani-link help` for every option.

use std::{net::SocketAddr, path::PathBuf, process::ExitCode, str::FromStr, time::Duration};

use anyhow::{Context, anyhow, bail};
use iroh::{EndpointAddr, RelayUrl};
use link_core::diag::{
    APP_VERSION, PROTOCOL_VERSION, close_code,
    code::PairCode,
    firewall,
    intro::{self, Introductions, Source},
    link::{self, Options, Report},
    pairing::{self, Paired},
    path::Refusal,
    testdata, ticket,
    trust::{self, TrustList, fingerprint},
};

const HELP: &str = "\
Evani.Link connection test: two computers pair once, then connect directly over Iroh and
pass a test file. Only paired computers are ever dialled or answered.

USAGE
  evani-link diag pair  [options]               Pair, step 1 (this computer shows the code): prints
                                           a ticket and a short code, then waits 10 minutes
                                           for one attempt.
  evani-link diag join <TICKET> <CODE> [options]
                                           Pair, step 2 (on the other computer): type the code
                                           shown on the first computer.
  evani-link diag listen  [options]             Wait for a paired computer and receive a file.
                                           Also prints a ticket, needed only when the
                                           introductions server is off.
  evani-link diag connect [TICKET] [options]    Dial a paired computer by its key and send a file.
                                           Without a ticket the paired computer is found by
                                           its key through the introductions server (if this
                                           computer has more than one paired, add --to).
  evani-link diag devices                       List the computers this one is paired with.
  evani-link diag forget <NAME or KEY>          Remove a computer from the list; it can no longer
                                           connect. Give its name or the start of its key.
  evani-link diag settings                      Show the introductions setting.
  evani-link diag settings introductions <off|n0|URL>
                                           Change it (kept in the settings folder):
                                             n0   n0's free public servers (the default of this
                                                  test build), for introductions only
                                             URL  the https:// address of a relay you run
                                                  (iroh-relay); both computers use the same one
                                             off  no server at all: direct or nothing, and
                                                  connect needs the other computer's ticket
  evani-link diag firewall                      Say whether this program is allowed through the
                                           firewall (Windows; changes nothing).
  evani-link diag help | --help                 This text.
  evani-link diag version | --version           Show the app and protocol version.

THE INTRODUCTIONS SERVER
  Helps two paired computers on different networks find each other and punch a direct
  path through their routers. It sees the two keys and encrypted connection-setup packets,
  never job data: nothing is sent until Iroh reports a direct path, and if none opens
  within --direct-wait seconds the run stops and says so. Every run prints which server is
  used. Public servers never carry data, even with --allow-relay.

OPTIONS (all)
  --config-dir <DIR>      Where this computer's key, its paired list and its settings are kept.
                          Default: the per-user settings folder (Windows:
                          %LOCALAPPDATA%\\Evani.Link, macOS: ~/Library/Application Support/
                          Evani.Link), or $EVANI_LINK_CONFIG_DIR if set.

OPTIONS (pair, join, listen, connect)
  --introductions <off|n0|URL>
                          The introductions server for this run only (otherwise the setting,
                          or $EVANI_LINK_INTRODUCTIONS if set).
  --bind <IP:PORT>        Listen on this address only (default: all interfaces, any port).
                          Example: --bind 127.0.0.1:0 for a test on one computer.
  --no-portmap            Do not ask the home router to open a port (UPnP, NAT-PMP, PCP).
  --key-file <FILE>       Keep this computer's key in FILE instead of the settings folder.
  --name <NAME>           Name shown to the other computer (default: the computer name).
  --direct-wait <SECS>    How long to wait for a direct path after connecting before refusing
                          (default 30).
  --relay <URL>           Same as --introductions <URL>: a relay server YOU run.
  --allow-relay           Turn \"Direct only\" off for listen and connect: if no direct path
                          opens, send through YOUR relay (only with --introductions <URL>).
                          Every relayed connection is flagged. Pairing is always direct only.
  --app-version <V>       TEST ONLY: pretend to run app version V, to try the version check.
  --ticket-file <FILE>    pair and listen: also write the ticket to FILE.

OPTIONS (listen)
  --out-dir <DIR>         Where the received file goes (default: <temp>/evani-link-received).

OPTIONS (connect)
  --to <NAME or KEY>      Which paired computer to dial when there is no ticket and more
                          than one is paired.
  --file <FILE>           Send this file.
  --size-mb <N>           Otherwise make a test file of N MiB and send it (default 8).
  --work-dir <DIR>        Where the made test file goes (default: <temp>/evani-link-test).

EXIT CODES
  0 done                       2 app versions differ        3 no direct path (\"Direct only\" on;
  4 checksum mismatch          5 not paired (refused)         nothing was sent)
  6 pairing failed (code did not match or ran out)          1 any other error
";

#[derive(Debug, Default)]
struct Args {
    command: String,
    /// Words that are not options: the ticket, the code, a name to forget.
    positional: Vec<String>,
    config_dir: Option<PathBuf>,
    bind: Option<SocketAddr>,
    portmap: bool,
    key_file: Option<PathBuf>,
    name: Option<String>,
    direct_wait: Option<u64>,
    introductions: Option<Introductions>,
    allow_relay: bool,
    app_version: Option<String>,
    out_dir: Option<PathBuf>,
    ticket_file: Option<PathBuf>,
    to: Option<String>,
    file: Option<PathBuf>,
    size_mb: Option<u64>,
    work_dir: Option<PathBuf>,
    /// TEST ONLY (builds with the relay-test feature): trust a throwaway local relay.
    insecure_relay_tls: bool,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> anyhow::Result<Args> {
    let mut a = Args {
        portmap: true,
        ..Default::default()
    };
    a.command = it.next().unwrap_or_else(|| "help".into());
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .ok_or_else(|| anyhow!("{flag} needs a value (see `evani-link help`)"))
        };
        match arg.as_str() {
            "--config-dir" => a.config_dir = Some(value("--config-dir")?.into()),
            "--bind" => {
                let v = value("--bind")?;
                a.bind = Some(SocketAddr::from_str(&v).with_context(|| format!("--bind {v}"))?);
            }
            "--no-portmap" => a.portmap = false,
            "--key-file" => a.key_file = Some(value("--key-file")?.into()),
            "--name" => a.name = Some(value("--name")?),
            "--direct-wait" => {
                a.direct_wait = Some(value("--direct-wait")?.parse().context("--direct-wait")?)
            }
            "--relay" => {
                let v = value("--relay")?;
                let url = RelayUrl::from_str(&v).with_context(|| format!("--relay {v}"))?;
                a.introductions = Some(Introductions::Own(url));
            }
            "--introductions" => {
                let v = value("--introductions")?;
                a.introductions =
                    Some(Introductions::parse(&v).map_err(|m| anyhow!("--introductions: {m}"))?);
            }
            "--allow-relay" => a.allow_relay = true,
            "--app-version" => a.app_version = Some(value("--app-version")?),
            "--out-dir" => a.out_dir = Some(value("--out-dir")?.into()),
            "--ticket-file" => a.ticket_file = Some(value("--ticket-file")?.into()),
            "--to" => a.to = Some(value("--to")?),
            "--file" => a.file = Some(value("--file")?.into()),
            "--size-mb" => a.size_mb = Some(value("--size-mb")?.parse().context("--size-mb")?),
            "--work-dir" => a.work_dir = Some(value("--work-dir")?.into()),
            #[cfg(feature = "relay-test")]
            "--insecure-relay-tls-for-tests" => a.insecure_relay_tls = true,
            s if s.starts_with("--") => bail!("unknown option {s} (see `evani-link help`)"),
            s => a.positional.push(s.to_string()),
        }
    }
    let allowed = match a.command.as_str() {
        "connect" => 1,
        "join" | "settings" => 2,
        // A name may have spaces and arrive as several words.
        "forget" => usize::MAX,
        _ => 0,
    };
    if a.positional.len() > allowed {
        bail!(
            "unexpected argument {:?} (see `evani-link help`)",
            a.positional[allowed]
        );
    }
    Ok(a)
}

/// The settings folder and the files in it.
struct Config {
    dir: PathBuf,
    trust_file: PathBuf,
    settings_file: PathBuf,
}

fn config(a: &Args) -> anyhow::Result<Config> {
    let dir = trust::config_dir(a.config_dir.as_deref())?;
    Ok(Config {
        trust_file: dir.join(trust::TRUST_FILE),
        settings_file: dir.join(intro::SETTINGS_FILE),
        dir,
    })
}

/// The options for this run, and where the introductions setting came from.
fn options(a: &Args, c: &Config) -> anyhow::Result<(Options, Source)> {
    let mut o = Options::default();
    if let Some(v) = &a.app_version {
        o.app_version = v.clone();
    }
    if let Some(n) = &a.name {
        o.device_name = n.clone();
    }
    o.bind = a.bind;
    o.portmap = a.portmap;
    let (introductions, source) = intro::resolve(a.introductions.as_ref(), &c.settings_file)?;
    o.introductions = introductions;
    o.allow_relay = a.allow_relay;
    o.insecure_relay_tls = a.insecure_relay_tls;
    if let Some(s) = a.direct_wait {
        o.direct_wait = Duration::from_secs(s);
    }
    // The device key stays the same between runs: pairing pins it.
    let key_file = a
        .key_file
        .clone()
        .unwrap_or_else(|| c.dir.join(trust::KEY_FILE));
    o.secret_key = Some(trust::load_or_create_key(&key_file)?);
    o.trusted = TrustList::load(&c.trust_file)?;
    Ok((o, source))
}

fn print_setup(o: &Options, c: &Config, source: Source) {
    println!(
        "Evani.Link connection test {APP_VERSION} (protocol {PROTOCOL_VERSION}) on {} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    if o.app_version != APP_VERSION {
        println!("TEST MODE: pretending to run app version {}", o.app_version);
    }
    println!(
        "Settings folder: {} (this computer's key and its {} paired computer{})",
        c.dir.display(),
        o.trusted.len(),
        if o.trusted.len() == 1 { "" } else { "s" }
    );
    // The one-line flag on every run: which server, if any, is contacted.
    println!("{}", o.introductions.banner(o.relay_for_data()));
    println!(
        "Introductions setting: {} (from {source}; change it with `evani-link settings \
         introductions off|n0|<your server's address>`).",
        o.introductions
    );
    let wait = o.direct_wait.as_secs();
    if o.relay_for_data() {
        println!(
            "Direct only: OFF. If no direct path opens within {wait} s, test data goes through \
             your relay and is flagged RELAYED."
        );
    } else {
        if o.allow_relay {
            println!(
                "--allow-relay has no effect: only a relay you run yourself (--introductions \
                 <URL>) may ever carry data, never a public server."
            );
        }
        println!(
            "Direct only: on. Nothing is sent until there is a direct path between the two \
             computers (waits up to {wait} s after connecting)."
        );
    }
    if let Some(line) = firewall::check().line() {
        println!("{line}");
    }
}

fn print_report(role: &str, r: &Report) {
    println!(
        "Other computer: {} ({} {}), app version {}",
        r.peer.device_name, r.peer.os, r.peer.arch, r.peer.app_version
    );
    println!("Other computer's key: {}", r.peer_id);
    if role == "sender" {
        println!(
            "Found by: {}",
            if r.found_by_key {
                "its key, through the introductions server (no ticket, no typed address)"
            } else {
                "the address in the ticket"
            }
        );
    }
    println!("Path at connect: {}", r.path_at_connect);
    if r.path_at_connect.is_relayed() && r.path_at_start.is_direct() {
        println!(
            "Direct path opened {:.1} s after connecting; nothing was sent before that.",
            r.direct_after.as_secs_f64()
        );
    }
    println!("Path at start: {}", r.path_at_start);
    println!("Path at end:   {}", r.path_at_end);
    let relayed = r.relay_used || r.path_at_start.is_relayed() || r.path_at_end.is_relayed();
    if relayed {
        println!("FLAG: RELAYED. Some or all of the test data went through a relay.");
    } else {
        println!(
            "Relay used: no. The whole test file and every message went directly between the \
             two computers."
        );
    }
    println!("Through the introductions server: {}", r.helper);
    println!("File: {}", r.file.display());
    let speed = r.speed();
    let measured = if role == "sender" {
        "first byte sent until the other computer acknowledged the last"
    } else {
        "first byte received until the last was on disk"
    };
    println!("Speed: {speed}  [{measured}]");
    println!("BLAKE3 checksum: {} (matches on both ends)", r.hash);
    println!("Link stats: {}", r.link_stats);
    println!(
        "RESULT role={role} status=ok path={} relay_used={} introductions={} path_at_connect={} \
         direct_after_s={:.1} helper_bytes={} helper_data_frames={} bytes={} seconds={:.3} \
         mb_per_s={:.1} blake3={}",
        r.path_at_start.tag(),
        if relayed { "yes" } else { "no" },
        r.introductions,
        r.path_at_connect.tag(),
        r.direct_after.as_secs_f64(),
        r.helper.total_bytes(),
        r.helper.stream_frames_sent + r.helper.stream_frames_received,
        r.bytes,
        speed.seconds,
        speed.mb_per_s(),
        r.hash
    );
}

/// Waits until this computer's addresses are known and, with an
/// introductions server, until it is reachable through it. Says which.
async fn announce(ep: &iroh::Endpoint, o: &Options) -> anyhow::Result<EndpointAddr> {
    let want_relay = o.introductions.is_on();
    let wait = Duration::from_secs(if want_relay { 10 } else { 5 });
    let addr = link::local_addr(ep, want_relay, wait).await;
    if addr.ip_addrs().next().is_none() && addr.relay_urls().next().is_none() {
        bail!("no network address is available to listen on");
    }
    if want_relay {
        match addr.relay_urls().next() {
            Some(url) => println!(
                "Reachable by key through the introductions server (waiting at {url}). The other \
                 computer needs no ticket."
            ),
            None => println!(
                "Could not reach the introductions server ({}) within {} s. The other computer \
                 can still connect on the same network, with the ticket below.",
                o.introductions.servers(),
                wait.as_secs()
            ),
        }
    }
    Ok(addr)
}

fn print_paired(role: &str, p: &Paired, c: &Config) {
    let d = &p.device;
    println!(
        "PAIRED with {} ({} {}), key {}",
        d.name,
        d.os,
        d.arch,
        fingerprint(&d.key)
    );
    println!("Other computer's key: {}", d.key);
    println!("Path: {}", p.path);
    println!(
        "Saved in {}. From now on these two computers connect without a code, and other \
         computers are refused.",
        c.trust_file.display()
    );
    println!("RESULT role={role} status=paired peer_key={}", d.key);
}

fn write_ticket_file(path: &Option<PathBuf>, t: &str) -> anyhow::Result<()> {
    if let Some(p) = path {
        std::fs::write(p, format!("{t}\n"))
            .with_context(|| format!("cannot write {}", p.display()))?;
    }
    Ok(())
}

async fn pair(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    let (mut o, source) = options(a, &c)?;
    if o.allow_relay {
        println!("Pairing is always direct only; --allow-relay is ignored.");
        o.allow_relay = false;
    }
    print_setup(&o, &c, source);
    let ep = link::bind_for(&o, pairing::PAIR_ALPN).await?;
    let addr = announce(&ep, &o).await?;
    let code = PairCode::generate()?;
    let t = ticket::encode(&addr);
    println!("This computer's key: {}", ep.id());
    println!("On the other computer, choose join and give it this ticket:");
    println!("TICKET {t}");
    write_ticket_file(&a.ticket_file, &t)?;
    println!(
        "Then type this code there (read it off this screen; do not send it with the ticket):"
    );
    println!("PAIR CODE {code}");
    println!(
        "The code works once, for {} minutes. Waiting for the other computer...",
        pairing::CODE_LIFETIME.as_secs() / 60
    );
    let result = pairing::offer(&ep, &o, &code, pairing::CODE_LIFETIME, &c.trust_file).await;
    ep.close().await;
    print_paired("pair", &result?, &c);
    Ok(())
}

async fn join(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    let (mut o, source) = options(a, &c)?;
    o.allow_relay = false;
    // The ticket starts with evlink1:, so the two can come in either order.
    let (t, code) = match a.positional.as_slice() {
        [x, y] if x.trim().starts_with("evlink1:") => (x, y),
        [x, y] if y.trim().starts_with("evlink1:") => (y, x),
        [_, _] => bail!("join needs the ticket (it starts with evlink1:) and the code"),
        _ => bail!("join needs the ticket and the code shown on the other computer"),
    };
    // Check the code before touching the network, so a typo costs nothing.
    let code = PairCode::parse(code).map_err(|m| anyhow!(m))?;
    let t = ticket::decode(t)?;
    let target = link::target_for(t.id, Some(t), &o.introductions)?;
    print_setup(&o, &c, source);
    let ep = link::bind_for(&o, pairing::PAIR_ALPN).await?;
    println!("This computer's key: {}", ep.id());
    println!("Pairing with key {} ...", target.id);
    let result = pairing::join(&ep, target, &o, &code, &c.trust_file).await;
    ep.close().await;
    print_paired("join", &result?, &c);
    Ok(())
}

async fn listen(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    let (o, source) = options(a, &c)?;
    print_setup(&o, &c, source);
    if o.trusted.is_empty() {
        println!(
            "No paired computers yet, so every connection will be refused. Pair first: run \
             `evani-link pair` here and `evani-link join` on the other computer."
        );
    }
    let ep = link::bind(&o).await?;
    let addr = announce(&ep, &o).await?;
    let t = ticket::encode(&addr);
    println!("This computer's key: {}", ep.id());
    if o.introductions.is_on() {
        println!(
            "On the other computer just run connect (2-connect.cmd). This ticket is needed only \
             if its introductions server is off:"
        );
    } else {
        println!("Give this ticket to the other computer:");
    }
    println!("TICKET {t}");
    write_ticket_file(&a.ticket_file, &t)?;
    println!("Waiting for a paired computer...");
    let out_dir = a
        .out_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("evani-link-received"));
    // A stranger knocking does not end the wait for the paired computer.
    let result = loop {
        match link::accept_and_receive(&ep, &o, &out_dir).await {
            Err(e) if matches!(e.downcast_ref::<Refusal>(), Some(Refusal::NotPaired(_))) => {
                println!("REFUSED: {e}");
                println!("Still waiting for a paired computer...");
            }
            other => break other,
        }
    };
    ep.close().await;
    let r = result?;
    println!("Received and checked.");
    print_report("receiver", &r);
    Ok(())
}

/// The paired computer to dial: the one in the ticket, the one `--to` names,
/// or the only one on the list.
fn pick_peer(
    o: &Options,
    ticket: Option<&EndpointAddr>,
    to: Option<&str>,
) -> anyhow::Result<iroh::EndpointId> {
    if let Some(t) = ticket {
        return Ok(t.id);
    }
    if let Some(q) = to {
        return Ok(o.trusted.find(q).map_err(|m| anyhow!(m))?.key);
    }
    match o.trusted.devices() {
        [] => Err(Refusal::NotPaired(
            "Not connected: this computer is not paired with any computer yet, so there is \
             nobody to dial and nothing was sent. Pair them first: start pairing on the other \
             computer, then join it from this one with the code it shows."
                .into(),
        )
        .into()),
        [one] => Ok(one.key),
        many => bail!(
            "This computer is paired with {} computers; say which one to send to with --to \
             <name>: {}.",
            many.len(),
            many.iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

async fn connect(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    let (o, source) = options(a, &c)?;
    let ticket = a
        .positional
        .first()
        .map(|t| ticket::decode(t))
        .transpose()?;
    let peer = pick_peer(&o, ticket.as_ref(), a.to.as_deref())?;
    let target = match link::target_for(peer, ticket, &o.introductions) {
        Ok(t) => t,
        // Not paired at all: refuse as before, without touching the network.
        Err(_) if !o.trusted.contains(&peer) => {
            return Err(Refusal::NotPaired(format!(
                "Not connected: this computer is not paired with the computer in that ticket \
                 (key {}), so it was not contacted and nothing was sent.",
                fingerprint(&peer)
            ))
            .into());
        }
        Err(e) => return Err(e),
    };
    print_setup(&o, &c, source);

    let file = match &a.file {
        Some(f) => f.clone(),
        None => {
            let mib = a.size_mb.unwrap_or(8);
            if mib == 0 {
                bail!("--size-mb must be at least 1");
            }
            let dir = a
                .work_dir
                .clone()
                .unwrap_or_else(|| std::env::temp_dir().join("evani-link-test"));
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
            let path = dir.join(format!("evani-link-test-{mib}MiB.bin"));
            let seed = format!("{}-{}", std::process::id(), mib);
            let size = mib * 1024 * 1024;
            let p = path.clone();
            let hash =
                tokio::task::spawn_blocking(move || testdata::generate(&p, size, &seed)).await??;
            println!(
                "Made test file {} ({size} bytes, BLAKE3 {hash})",
                path.display()
            );
            path
        }
    };

    let ep = link::bind(&o).await?;
    println!("This computer's key: {}", ep.id());
    let name = o
        .trusted
        .get(&target.id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "an unpaired computer".into());
    println!("Dialling key {} ...", target.id);
    if target.ip_addrs().next().is_none() {
        println!(
            "Looking up {name} by its key through the introductions server (no ticket, no \
             address typed)..."
        );
    } else {
        println!("Dialling {name} at the addresses in the ticket...");
    }
    let result = link::connect_and_send(&ep, target, &o, &file).await;
    ep.close().await;
    let r = result?;
    println!("Sent and confirmed by the other computer.");
    print_report("sender", &r);
    Ok(())
}

fn settings(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    match a.positional.as_slice() {
        [] => {}
        [what, value] if what.eq_ignore_ascii_case("introductions") => {
            let i = Introductions::parse(value).map_err(|m| anyhow!(m))?;
            intro::save(&c.settings_file, &i)?;
            println!(
                "Saved: introductions server {i}, in {}.",
                c.settings_file.display()
            );
        }
        [what] if what.eq_ignore_ascii_case("introductions") => {
            bail!("say off, n0 or your server's https:// address after `settings introductions`")
        }
        [other, ..] => bail!("unknown setting {other:?}; the one setting is introductions"),
    }
    let (i, source) = intro::resolve(a.introductions.as_ref(), &c.settings_file)?;
    println!("Introductions setting: {i} (from {source})");
    println!("{}", i.banner(false));
    println!("RESULT role=settings introductions={i}");
    Ok(())
}

fn firewall_status() -> anyhow::Result<()> {
    let r = firewall::check_report();
    let s = &r.status;
    match (s.line(), s) {
        (Some(l), _) => println!("{l}"),
        (None, firewall::Status::NotChecked(why)) => println!("Firewall: not checked ({why})."),
        (None, _) => {}
    }
    println!(
        "RESULT role=firewall status={} active={} covered={}",
        s.tag(),
        r.active.names().join("+"),
        r.covered.names().join("+")
    );
    Ok(())
}

fn devices(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    let (o, _) = options(a, &c)?;
    let me = o
        .secret_key
        .as_ref()
        .map(|k| k.public())
        .expect("set by options");
    println!(
        "This computer: {}, key {} ({})",
        o.device_name,
        fingerprint(&me),
        me
    );
    println!("Settings folder: {}", c.dir.display());
    if o.trusted.is_empty() {
        println!("Paired computers: none yet.");
    } else {
        println!("Paired computers ({}):", o.trusted.len());
        for d in o.trusted.devices() {
            println!("  {}", d.summary());
        }
    }
    println!("RESULT role=devices count={}", o.trusted.len());
    Ok(())
}

fn forget(a: &Args) -> anyhow::Result<()> {
    let c = config(a)?;
    let query = a.positional.join(" ");
    if query.trim().is_empty() {
        bail!(
            "forget needs the name of a paired computer, or the start of its key (see `evani-link devices`)"
        );
    }
    let mut list = TrustList::load(&c.trust_file)?;
    let gone = list.remove(&query).map_err(|m| anyhow!(m))?;
    list.save(&c.trust_file)?;
    println!(
        "Removed {} (key {}) from this computer's paired list. It can no longer connect to this \
         computer, and this computer will not dial it. To link them again, pair them again.",
        gone.name,
        fingerprint(&gone.key)
    );
    println!("RESULT role=forget status=removed peer_key={}", gone.key);
    Ok(())
}

pub fn main(argv: Vec<String>) -> ExitCode {
    let args = match parse_args(argv.into_iter()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e:#}");
            return ExitCode::from(close_code::ERROR as u8);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("cannot start: {e}");
            return ExitCode::from(close_code::ERROR as u8);
        }
    };
    let result = rt.block_on(async {
        match args.command.as_str() {
            "pair" => pair(&args).await,
            "join" => join(&args).await,
            "listen" => listen(&args).await,
            "connect" => connect(&args).await,
            "devices" => devices(&args),
            "forget" => forget(&args),
            "settings" => settings(&args),
            "firewall" => firewall_status(),
            "version" | "--version" | "-V" => {
                println!("evani-link {APP_VERSION} (protocol {PROTOCOL_VERSION})");
                Ok(())
            }
            "help" | "--help" | "-h" => {
                print!("{HELP}");
                Ok(())
            }
            other => Err(anyhow!("unknown command {other:?}\n\n{HELP}")),
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(refusal) = e.downcast_ref::<Refusal>() {
                println!("REFUSED: {refusal}");
                println!("RESULT status=refused code={}", refusal.exit_code());
                ExitCode::from(refusal.exit_code() as u8)
            } else {
                eprintln!("ERROR: {e:#}");
                println!("RESULT status=error code={}", close_code::ERROR);
                ExitCode::from(close_code::ERROR as u8)
            }
        }
    }
}
