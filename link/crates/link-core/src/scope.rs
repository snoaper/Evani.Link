//! "Same network only" or "Over the internet" (0.6.1): the owner's one choice of
//! where links may run.
//!
//! With [`LinkScope::Local`] the node refuses, at the connection itself and on
//! both the dialling and the answering side:
//!
//! - any path through a relay (the introductions server or the owner's own relay);
//! - any direct path to an internet (public) address;
//! - any direct path to a private address that is not in one of this computer's
//!   own networks (another subnet, or a network reached through a VPN).
//!
//! Only this computer (loopback), private or link-local addresses inside a
//! subnet of one of this computer's non-VPN adapters (a link-local path only
//! through the adapter it runs on), and (0.6.8) a public IPv6 address inside the
//! on-link prefix (/64 or longer) of one of those adapters that is also on a
//! private IPv4 network (a home network behind a router) pass. The check runs before
//! any application stream is opened, again on every path change, and every 100 ms
//! while the link lives ([`crate::path::PathMonitor`]), so a link that moves from
//! the home network to a relay mid-connection is closed, not kept. Pairing goes
//! through the same check. In this mode the endpoint is also bound with no relay,
//! no port mapping and no introductions (see `node::bind_planned`).
//!
//! [`LinkScope::Local`] is the default (0.6.2): public internet linking stays off
//! until the owner chooses "Over the internet". [`saved_scope`] reads the choice
//! from the saved settings and fails closed: a file that can't be read or trusted,
//! or a value this version doesn't know, is "Same network only".

use std::{
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    adapters::{self, Adapter, AdapterKind},
    path::PathKind,
};

/// Where links may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkScope {
    /// "Same network only". The default (0.6.2): every new install, every file
    /// saved before 0.6.2 (except the owner's relay trial, see [`saved_scope`]), and
    /// every settings file that can't be read or trusted.
    #[default]
    Local,
    /// "Over the internet" (also the home network): only on the owner's choice.
    Internet,
}

impl LinkScope {
    pub fn tag(self) -> &'static str {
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

    pub fn parse(s: &str) -> Option<LinkScope> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" | "lan" | "same_network" => Some(LinkScope::Local),
            "internet" | "wan" => Some(LinkScope::Internet),
            _ => None,
        }
    }

    pub fn is_local(self) -> bool {
        self == LinkScope::Local
    }

    /// A saved `link_scope` value: only the exact word `"internet"` is "Over the
    /// internet". Anything else (`"local"`, no value, another type, a word this
    /// version doesn't know) is "Same network only".
    pub fn from_saved(v: Option<&serde_json::Value>) -> LinkScope {
        match v.and_then(serde_json::Value::as_str) {
            Some("internet") => LinkScope::Internet,
            _ => LinkScope::Local,
        }
    }
}

/// The settings file key that says its `link_scope` is the owner's own (written by
/// 0.6.2 or later). A file without it is from an earlier version.
pub const SETTINGS_VERSION_KEY: &str = "settings_version";
/// The settings version 0.6.2 writes: `link_scope` defaults to `local`.
pub const SETTINGS_VERSION: u32 = 2;

/// What the saved settings say about the scope, read before anything else
/// (0.6.2, fail closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedScope {
    pub scope: LinkScope,
    /// The file is there but can't be read or trusted: the plain sentence. The
    /// scope is "Same network only" and nothing may write over the file until the
    /// owner chooses a scope again.
    pub refused: Option<String>,
    /// A healthy file from before 0.6.2: it is written once more, with this scope
    /// made explicit and [`SETTINGS_VERSION`], so the move happens only once.
    pub migrate: bool,
}

/// The sentence for a settings file that can't be used (`why` in a few words).
pub fn settings_refused_sentence(why: &str) -> String {
    format!(
        "Evani.Link's settings file can't be used ({why}), so Same network only is on and the \
         file is left as it is. Choose Same network only or Over the internet in Settings to \
         start new settings."
    )
}

/// Reads the scope from the settings file as read from disk. Fails closed:
///
/// - no file (a new install): "Same network only";
/// - a file that can't be read, isn't JSON, isn't a JSON object, has a
///   `settings_version` that isn't a number, or a `link_scope` that isn't
///   `local` or `internet`: "Same network only", refused (left alone);
/// - a 0.6.2 file (`settings_version` 2 or more): its `link_scope`, missing being
///   "Same network only";
/// - a file from an earlier version: "Same network only", written once, except
///   the owner's private relay trial (introductions `own`, and no `link_scope`
///   `local`), which moves once to an explicit "Over the internet".
pub fn saved_scope(file: std::io::Result<String>) -> SavedScope {
    let refused = |why: &str| SavedScope {
        scope: LinkScope::Local,
        refused: Some(settings_refused_sentence(why)),
        migrate: false,
    };
    let text = match file {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return SavedScope {
                scope: LinkScope::Local,
                refused: None,
                migrate: false,
            };
        }
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return refused("it isn't text");
        }
        Err(_) => return refused("it can't be read"),
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return refused("it is damaged");
    };
    let raw = map.get("link_scope");
    if raw.is_some_and(|v| !matches!(v.as_str(), Some("local" | "internet"))) {
        return refused("its link_scope is not one this version knows");
    }
    let version = match map.get(SETTINGS_VERSION_KEY) {
        None => 0,
        Some(v) => match v.as_u64() {
            Some(n) => n,
            None => return refused("its settings_version is damaged"),
        },
    };
    if version >= u64::from(SETTINGS_VERSION) {
        return SavedScope {
            scope: LinkScope::from_saved(raw),
            refused: None,
            migrate: false,
        };
    }
    // Before 0.6.2 "internet" was the default and every saved file said so; only
    // the owner's private two-PC relay trial (introductions "own") had chosen it.
    let relay_trial = map
        .get("introductions")
        .and_then(|i| i.get("choice"))
        .and_then(serde_json::Value::as_str)
        == Some("own");
    let chose_local = raw.and_then(serde_json::Value::as_str) == Some("local");
    SavedScope {
        scope: if relay_trial && !chose_local {
            LinkScope::Internet
        } else {
            LinkScope::Local
        },
        refused: None,
        migrate: true,
    }
}

/// What this computer's status says when it refuses a path ("Same network only").
pub const NOT_ON_THIS_NETWORK: &str = "Same network only: the other PC is not on this network.";

/// What this computer says when the other one refused the path by its own
/// "Same network only" setting.
pub const PEER_SAME_NETWORK_ONLY: &str =
    "Same network only is on at the other PC, and this PC is not on its network.";

/// Pairing refused by "Same network only".
pub const PAIRING_NOT_ON_THIS_NETWORK: &str = "Same network only: the other PC is not on this \
     network, so it can't be paired. Put both PCs on the same network, or choose Over the \
     internet in Settings. Nothing was paired.";

/// Why a path is not on the home network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffNetwork {
    /// Through a relay (introductions server or own relay).
    Relay,
    /// A direct path to an internet address.
    Internet,
    /// A private address outside this computer's own networks.
    OtherSubnet,
    /// Some other transport.
    OtherTransport,
}

impl OffNetwork {
    /// A few words for the log (no addresses: [`refusal_detail`] gives them).
    pub fn words(self) -> &'static str {
        match self {
            OffNetwork::Relay => "the path goes through a relay",
            OffNetwork::Internet => "the path goes over the internet",
            OffNetwork::OtherSubnet => "the address is not in one of this PC's networks",
            OffNetwork::OtherTransport => "the path is not a network address",
        }
    }
}

/// The verdict on one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// No path selected yet.
    NotYet,
    Refused(OffNetwork),
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

/// A private or link-local address (RFC 1918, 169.254/16, fc00::/7, fe80::/10).
/// 100.64/10 (carrier-grade NAT, overlay networks) is not a home network address.
pub fn is_private_or_link_local(ip: IpAddr) -> bool {
    match canonical(ip) {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// The shortest IPv6 prefix that counts as one home network: a home router gives
/// each of its networks one /64, and every computer on it an address from it
/// (SLAAC). A shorter prefix on an adapter is not taken as "on this network".
pub const IPV6_ON_LINK_MIN_PREFIX: u8 = 64;

/// IPv6 ranges that are never one home network, whatever an adapter says:
/// Teredo (2001::/32: every user of one Teredo server shares a /64), 6to4
/// (2002::/16, tunnelled over the IPv4 internet) and NAT64 (64:ff9b::/32: an
/// IPv4 address translated by a gateway).
fn is_tunnel_or_translated_v6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    (s[0] == 0x2001 && s[1] == 0) || s[0] == 0x2002 || (s[0] == 0x64 && s[1] == 0xff9b)
}

/// Global unicast IPv6 (2000::/3), the only block internet providers hand out
/// (0.6.9 review): an address anywhere else (reserved, IPv4-compatible, discard,
/// multicast) is never a home network's public address, whatever an adapter lists.
fn is_global_unicast_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xe000) == 0x2000
}

/// Whether the adapter is a home or office network behind a router: it also holds
/// a private IPv4 address (RFC 1918). A computer plugged straight into the internet
/// provider's line has a public or carrier-grade IPv4 address there instead, and
/// the provider's /64 on that line can be shared with the neighbours.
fn is_behind_a_router(a: &Adapter) -> bool {
    a.addrs
        .iter()
        .any(|x| matches!(x.ip, IpAddr::V4(v4) if v4.is_private()))
}

/// Whether a public IPv6 address `ip` is inside the on-link prefix (/64 or
/// longer) of one of `adapters` (no VPN or loopback adapter, and only an adapter
/// that also holds a private IPv4 address, see [`is_behind_a_router`]). On a home
/// network with IPv6 from the internet provider, every computer also has a public
/// IPv6 address from the router's one /64, and Iroh prefers IPv6 paths: two PCs on
/// the same Wi-Fi then link over it, straight across the home network, never
/// through the internet. Refusing it closed same-Wi-Fi links (first seen on a Mac,
/// 0.6.7). Teredo, 6to4 and NAT64 addresses, and anything outside global unicast
/// (2000::/3), never pass.
///
/// The prefix comes only from this computer's own adapters, never from the other
/// PC. A path to an address passes only once the other PC answered QUIC's path
/// check at it, and this computer sends to its own /64 straight onto that adapter's
/// network, so passing means the other PC really is on it.
fn on_link_public_v6(ip: IpAddr, adapters: &[Adapter]) -> bool {
    let IpAddr::V6(v6) = ip else {
        return false;
    };
    if !is_global_unicast_v6(v6)
        || v6.is_multicast()
        || v6.is_unspecified()
        || is_tunnel_or_translated_v6(v6)
    {
        return false;
    }
    adapters
        .iter()
        .filter(|a| !matches!(a.kind, AdapterKind::Vpn | AdapterKind::Loopback))
        .filter(|a| is_behind_a_router(a))
        .flat_map(|a| a.addrs.iter())
        .any(|own| {
            let public_v6 = match own.ip {
                IpAddr::V6(o) => !o.is_loopback() && !is_private_or_link_local(own.ip),
                IpAddr::V4(_) => false,
            };
            public_v6
                && own.prefix >= IPV6_ON_LINK_MIN_PREFIX
                && adapters::same_network(own.ip, own.prefix, ip)
        })
}

/// Whether `ip` is this computer, a private or link-local address inside a
/// subnet of one of `adapters`, or a public IPv6 address inside the on-link /64
/// of one of them behind a router ([`on_link_public_v6`]; VPN adapters don't
/// count: what they reach is another network, across the internet).
pub fn on_home_network(ip: IpAddr, adapters: &[Adapter]) -> Result<(), OffNetwork> {
    let ip = canonical(ip);
    if ip.is_loopback() {
        return Ok(());
    }
    if !is_private_or_link_local(ip) {
        if on_link_public_v6(ip, adapters) {
            return Ok(());
        }
        return Err(OffNetwork::Internet);
    }
    let reached = adapters
        .iter()
        .filter(|a| !matches!(a.kind, AdapterKind::Vpn | AdapterKind::Loopback))
        .any(|a| a.reaches_locally(ip));
    if reached {
        Ok(())
    } else {
        Err(OffNetwork::OtherSubnet)
    }
}

/// The scope id (interface index) of a link-local IPv6 path, when it has one.
fn link_local_scope(sa: &SocketAddr) -> Option<u32> {
    match sa {
        SocketAddr::V6(v6) if v6.ip().is_unicast_link_local() && v6.scope_id() != 0 => {
            Some(v6.scope_id())
        }
        _ => None,
    }
}

/// Whether the direct path to `sa` stays on this computer's own networks. Every
/// adapter has the same link-local network (fe80::/64), so a link-local path with
/// a scope id is checked against the one adapter it runs on (0.6.8): through a VPN
/// or overlay adapter it is refused, as its other networks are.
fn direct_on_home_network(sa: &SocketAddr, adapters: &[Adapter]) -> Result<(), OffNetwork> {
    match link_local_scope(sa) {
        Some(index) => match adapters.iter().find(|a| a.index == index) {
            Some(a) => on_home_network(sa.ip(), std::slice::from_ref(a)),
            None => Err(OffNetwork::OtherSubnet),
        },
        None => on_home_network(sa.ip(), adapters),
    }
}

/// The verdict on a path for "Same network only", against `adapters`.
pub fn local_verdict(kind: &PathKind, adapters: &[Adapter]) -> Verdict {
    match kind {
        PathKind::Direct(sa) => match direct_on_home_network(sa, adapters) {
            Ok(()) => Verdict::Allowed,
            Err(off) => Verdict::Refused(off),
        },
        PathKind::Relayed(_) => Verdict::Refused(OffNetwork::Relay),
        PathKind::Other(_) => Verdict::Refused(OffNetwork::OtherTransport),
        PathKind::None => Verdict::NotYet,
    }
}

/// This computer's adapters for [`on_link_home_v6`], read again at most every
/// [`ADAPTERS_FRESH`] (and at once after a network change, see
/// [`ScopeGuard::adapters_changed`]).
static HOME_ADAPTERS: AdapterCache = RwLock::new(None);

/// A kept adapter list and when it was read.
type AdapterCache = RwLock<Option<(Instant, Arc<Vec<Adapter>>)>>;

/// A kept adapter list (`slot`), read again with `read` once it is
/// [`ADAPTERS_FRESH`] old or was cleared.
fn cached_adapters(slot: &AdapterCache, read: impl FnOnce() -> Vec<Adapter>) -> Arc<Vec<Adapter>> {
    if let Some((at, list)) = slot.read().unwrap_or_else(|p| p.into_inner()).as_ref()
        && at.elapsed() < ADAPTERS_FRESH
    {
        return list.clone();
    }
    let list = Arc::new(read());
    *slot.write().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), list.clone()));
    list
}

#[cfg(test)]
thread_local! {
    /// TEST ONLY: the adapter list [`on_link_home_v6`] sees on this test's thread,
    /// so the features' rule is tested against made-up networks without racing
    /// other tests (never compiled into a shipped program).
    static TEST_HOME_ADAPTERS: std::cell::RefCell<Option<Arc<Vec<Adapter>>>> =
        const { std::cell::RefCell::new(None) };
}

/// TEST ONLY: see [`TEST_HOME_ADAPTERS`]; `None` reads this computer's again.
#[cfg(test)]
pub(crate) fn set_test_home_adapters(list: Option<Vec<Adapter>>) {
    TEST_HOME_ADAPTERS.with(|t| *t.borrow_mut() = list.map(Arc::new));
}

fn home_adapters() -> Arc<Vec<Adapter>> {
    #[cfg(test)]
    if let Some(list) = TEST_HOME_ADAPTERS.with(|t| t.borrow().clone()) {
        return list;
    }
    cached_adapters(&HOME_ADAPTERS, adapters::list_all)
}

/// [`on_link_home_v6`] against a given adapter list.
pub(crate) fn on_link_home_v6_among(ip: IpAddr, adapters: &[Adapter]) -> bool {
    match canonical(ip) {
        IpAddr::V6(v6) if !is_private_or_link_local(IpAddr::V6(v6)) && !v6.is_loopback() => {
            on_link_public_v6(IpAddr::V6(v6), adapters)
        }
        _ => false,
    }
}

/// Whether a public IPv6 address is on this computer's home network: inside the
/// on-link /64 of one of its own adapters behind a router, the same rule by which
/// "Same network only" lets the path through ([`on_link_public_v6`]). The link's
/// features (the status words, the screen view, the camera and microphone, shared
/// input, file dragging) go by it too (0.6.9, [`crate::path::home_scope`]): with
/// 0.6.8 such a link stayed up but still counted as "Direct, internet", so "Same
/// network only" refused its screen view, camera and microphone. IPv4 and every
/// other address: false (the adapters aren't read).
pub fn on_link_home_v6(ip: IpAddr) -> bool {
    matches!(canonical(ip), IpAddr::V6(_)) && on_link_home_v6_among(ip, &home_adapters())
}

/// The family of an address, for the log.
fn family_words(ip: IpAddr) -> &'static str {
    match ip {
        IpAddr::V4(_) => "IPv4",
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some() => "IPv4 in IPv6",
        IpAddr::V6(_) => "IPv6",
    }
}

/// What kind of address it is, for the log.
fn address_words(ip: IpAddr) -> &'static str {
    match canonical(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() {
                "this computer"
            } else if v4.is_private() {
                "private"
            } else if v4.is_link_local() {
                "link-local"
            } else if o[0] == 100 && (o[1] & 0xC0) == 64 {
                "carrier-grade NAT or overlay"
            } else {
                "public"
            }
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if v6.is_loopback() {
                "this computer"
            } else if v6.is_unicast_link_local() {
                "link-local"
            } else if v6.is_unique_local() {
                "unique local"
            } else if s[0] == 0x2001 && s[1] == 0 {
                "Teredo"
            } else if s[0] == 0x2002 {
                "6to4"
            } else if s[0] == 0x64 && s[1] == 0xff9b {
                "NAT64"
            } else if v6.is_multicast() {
                "multicast"
            } else {
                "public"
            }
        }
    }
}

/// `ip/prefix` with the host part cleared (an IPv6 network shows no interface id).
fn network_words(ip: IpAddr, prefix: u8) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{v4}/{prefix}"),
        IpAddr::V6(v6) => {
            let p = u32::from(prefix.min(128));
            let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
            format!("{}/{prefix}", Ipv6Addr::from(u128::from(v6) & mask))
        }
    }
}

/// This computer's adapters in one line: each home adapter's networks (its own IPv4
/// address, its IPv6 networks), then the VPN and tunnel adapters by name only.
fn adapters_words(adapters: &[Adapter]) -> String {
    let mut home = Vec::new();
    let mut vpn = Vec::new();
    for a in adapters
        .iter()
        .filter(|a| a.kind != AdapterKind::Loopback && !a.addrs.is_empty())
    {
        if a.kind == AdapterKind::Vpn {
            vpn.push(a.name.clone());
            continue;
        }
        let mut nets: Vec<String> = Vec::new();
        for x in &a.addrs {
            let w = match x.ip {
                IpAddr::V4(_) => format!("{}/{}", x.ip, x.prefix),
                IpAddr::V6(_) => network_words(x.ip, x.prefix),
            };
            if !nets.contains(&w) {
                nets.push(w);
            }
        }
        home.push(format!(
            "{} [{} #{}] {}",
            a.name,
            a.kind.text(),
            a.index,
            nets.join(", ")
        ));
    }
    let mut s = if home.is_empty() {
        "no home adapter with an address".to_string()
    } else {
        home.join("; ")
    };
    if !vpn.is_empty() {
        s.push_str(&format!("; VPN or tunnel, not counted: {}", vpn.join(", ")));
    }
    s
}

/// Why a public IPv6 address isn't on this computer's network.
fn public_v6_why(ip: IpAddr, adapters: &[Adapter]) -> String {
    let mut own_home = 0;
    for a in adapters.iter().filter(|a| a.kind != AdapterKind::Loopback) {
        for own in &a.addrs {
            let public_v6 = matches!(own.ip, IpAddr::V6(o) if !o.is_loopback())
                && !is_private_or_link_local(own.ip);
            if !public_v6 {
                continue;
            }
            if a.kind != AdapterKind::Vpn {
                own_home += 1;
            }
            if !adapters::same_network(own.ip, own.prefix, ip) {
                continue;
            }
            let net = network_words(own.ip, own.prefix);
            if a.kind == AdapterKind::Vpn {
                return format!("it is inside {net} of {}, a VPN or tunnel adapter", a.name);
            }
            if own.prefix < IPV6_ON_LINK_MIN_PREFIX {
                return format!(
                    "it is inside {net} of {}, which is wider than /{IPV6_ON_LINK_MIN_PREFIX}",
                    a.name
                );
            }
            if !is_behind_a_router(a) {
                return format!(
                    "it is inside {net} of {}, but that adapter has no private IPv4 address (not \
                     behind a home router)",
                    a.name
                );
            }
        }
    }
    if own_home == 0 {
        "this PC has no public IPv6 address of its own on a home adapter, so the other PC's \
         public IPv6 address can't be on its network"
            .to_string()
    } else {
        "it is outside every IPv6 network of this PC's home adapters".to_string()
    }
}

/// Why a direct path to `sa` is refused, in full.
fn direct_why(sa: &SocketAddr, adapters: &[Adapter]) -> String {
    let ip = canonical(sa.ip());
    if let Some(index) = link_local_scope(sa) {
        return match adapters.iter().find(|a| a.index == index) {
            None => format!(
                "a link-local path through interface #{index}, which this PC's adapter list doesn't have"
            ),
            Some(a) if a.kind == AdapterKind::Vpn || a.kind == AdapterKind::Loopback => {
                format!(
                    "a link-local path through {}, a VPN or tunnel adapter",
                    a.name
                )
            }
            Some(a) => format!("a link-local path through {} (#{index})", a.name),
        };
    }
    match ip {
        IpAddr::V4(_) if address_words(ip) == "public" => {
            "a public IPv4 address: Same network only never links to one".to_string()
        }
        IpAddr::V4(_) if address_words(ip) == "carrier-grade NAT or overlay" => {
            "a carrier-grade NAT or overlay address (100.64.0.0/10) is never one home network"
                .to_string()
        }
        IpAddr::V6(v6) if is_tunnel_or_translated_v6(v6) => {
            format!("a {} address is never one home network", address_words(ip))
        }
        IpAddr::V6(v6)
            if !is_private_or_link_local(ip) && !v6.is_loopback() && !is_global_unicast_v6(v6) =>
        {
            "an IPv6 address outside global unicast (2000::/3) is never one home network"
                .to_string()
        }
        IpAddr::V6(_) if !is_private_or_link_local(ip) => public_v6_why(ip, adapters),
        _ => match adapters
            .iter()
            .find(|a| a.kind == AdapterKind::Vpn && a.reaches_locally(ip))
        {
            Some(a) => format!(
                "it is inside a network of {}, a VPN or tunnel adapter",
                a.name
            ),
            None => {
                "a private address outside every network of this PC's home adapters".to_string()
            }
        },
    }
}

/// The full reason a path is (or would be) refused by "Same network only", for the
/// log (0.6.9): the other PC's address and its family, this PC's local address and
/// the adapter holding it, why, and this PC's own networks, so a report from a PC
/// that closed a link says which path it was.
pub fn refusal_detail(kind: &PathKind, local: Option<IpAddr>, adapters: &[Adapter]) -> String {
    let local_words = |peer: Option<IpAddr>| -> String {
        let by_peer = || {
            peer.and_then(|p| {
                adapters
                    .iter()
                    .filter(|a| a.kind != AdapterKind::Loopback)
                    .find(|a| a.reaches_locally(canonical(p)))
            })
        };
        match local.map(canonical) {
            Some(ip) if !ip.is_unspecified() => match adapters::adapter_for(ip, adapters) {
                Some(a) => format!("local {ip} on {} [{} #{}]", a.name, a.kind.text(), a.index),
                None => format!("local {ip} (no adapter of this PC holds it now)"),
            },
            _ => match by_peer() {
                Some(a) => format!(
                    "local address not known (this PC's adapter for that network: {} [{} #{}])",
                    a.name,
                    a.kind.text(),
                    a.index
                ),
                None => "local address not known".to_string(),
            },
        }
    };
    let (path, why) = match kind {
        PathKind::Direct(sa) => (
            format!(
                "peer {sa} ({}, {}); {}",
                family_words(sa.ip()),
                address_words(sa.ip()),
                local_words(Some(sa.ip()))
            ),
            match direct_on_home_network(sa, adapters) {
                Ok(()) => {
                    "it is on this network now (the network may have just changed)".to_string()
                }
                Err(_) => direct_why(sa, adapters),
            },
        ),
        PathKind::Relayed(url) => (
            format!("relay {url}; {}", local_words(None)),
            "Same network only never uses a relay".to_string(),
        ),
        PathKind::Other(s) => (
            format!("other transport {s}"),
            "not a network address".to_string(),
        ),
        PathKind::None => (
            "no path yet".to_string(),
            "no path was selected".to_string(),
        ),
    };
    format!(
        "Path: {path}. Why: {why}. This PC: {}.",
        adapters_words(adapters)
    )
}

/// TEST ONLY: changes the path a guard sees (a loopback path made to look like an
/// internet address or a relay), so the refusals are tested on loopback. Only in
/// this crate's own tests and with the `test-hooks` feature, which no shipped
/// program turns on (`tests/test_hooks_not_shipped.rs` proves it).
#[cfg(any(test, feature = "test-hooks"))]
pub type PathMap = Arc<dyn Fn(&PathKind) -> PathKind + Send + Sync>;

/// How long the adapter list is reused before it is read again.
const ADAPTERS_FRESH: Duration = Duration::from_secs(5);

/// The live "Same network only" switch of one node, shared with its path watches.
pub struct ScopeGuard {
    local: AtomicBool,
    adapters: RwLock<Option<(Instant, Arc<Vec<Adapter>>)>>,
    #[cfg(any(test, feature = "test-hooks"))]
    test_map: RwLock<Option<PathMap>>,
}

impl std::fmt::Debug for ScopeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopeGuard")
            .field("scope", &self.scope())
            .finish()
    }
}

impl ScopeGuard {
    pub fn new(scope: LinkScope) -> Arc<Self> {
        Arc::new(ScopeGuard {
            local: AtomicBool::new(scope.is_local()),
            adapters: RwLock::new(None),
            #[cfg(any(test, feature = "test-hooks"))]
            test_map: RwLock::new(None),
        })
    }

    pub fn scope(&self) -> LinkScope {
        if self.is_local() {
            LinkScope::Local
        } else {
            LinkScope::Internet
        }
    }

    pub fn is_local(&self) -> bool {
        self.local.load(Ordering::SeqCst)
    }

    /// Changes the scope at once: with `Local`, every live link off the home
    /// network is closed by its watch within about 100 ms.
    pub fn set_scope(&self, scope: LinkScope) {
        self.local.store(scope.is_local(), Ordering::SeqCst);
    }

    /// TEST ONLY: see [`PathMap`].
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_test_map(&self, map: Option<PathMap>) {
        *self.test_map.write().unwrap_or_else(|p| p.into_inner()) = map;
    }

    /// The network changed: read the adapters again next time.
    pub fn adapters_changed(&self) {
        *self.adapters.write().unwrap_or_else(|p| p.into_inner()) = None;
        *HOME_ADAPTERS.write().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// The full reason for the log when a path is refused ([`refusal_detail`]),
    /// with the adapters read now. `local`: this PC's address on that path, if known.
    pub fn explain(&self, kind: &PathKind, local: Option<IpAddr>) -> String {
        refusal_detail(&self.seen(kind), local, &self.adapters(true))
    }

    fn adapters(&self, fresh: bool) -> Arc<Vec<Adapter>> {
        if !fresh
            && let Some((at, list)) = self
                .adapters
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
            && at.elapsed() < ADAPTERS_FRESH
        {
            return list.clone();
        }
        let list = Arc::new(adapters::list_all());
        *self.adapters.write().unwrap_or_else(|p| p.into_inner()) =
            Some((Instant::now(), list.clone()));
        list
    }

    /// The path as this guard sees it (in test builds, the test map applied; in
    /// shipped programs, always the path itself).
    pub fn seen(&self, kind: &PathKind) -> PathKind {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(m) = self
            .test_map
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            return m(kind);
        }
        kind.clone()
    }

    /// The verdict on a path: always `Allowed` with "Over the internet".
    pub fn verdict(&self, kind: &PathKind) -> Verdict {
        if !self.is_local() {
            return Verdict::Allowed;
        }
        let kind = self.seen(kind);
        match local_verdict(&kind, &self.adapters(false)) {
            // A network that just came up may not be in the list yet: read it again
            // once before refusing.
            Verdict::Refused(OffNetwork::OtherSubnet) => local_verdict(&kind, &self.adapters(true)),
            v => v,
        }
    }

    /// Whether an address may be dialled (always with "Over the internet").
    pub fn allows_addr(&self, addr: &SocketAddr) -> bool {
        self.verdict(&PathKind::Direct(*addr)) == Verdict::Allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::AdapterAddr;

    fn adapter(name: &str, kind: AdapterKind, addrs: &[(&str, u8)]) -> Adapter {
        Adapter {
            name: name.into(),
            kind,
            index: 0,
            addrs: addrs
                .iter()
                .map(|(ip, prefix)| AdapterAddr {
                    ip: ip.parse().unwrap(),
                    prefix: *prefix,
                })
                .collect(),
        }
    }

    fn home() -> Vec<Adapter> {
        vec![
            adapter(
                "Wi-Fi",
                AdapterKind::Wifi,
                &[("192.168.1.10", 24), ("fe80::1", 64), ("fd00:1::10", 64)],
            ),
            adapter("Office VPN", AdapterKind::Vpn, &[("10.8.0.2", 24)]),
            adapter("Tailscale", AdapterKind::Vpn, &[("100.101.1.2", 10)]),
        ]
    }

    fn direct(s: &str) -> PathKind {
        PathKind::Direct(s.parse().unwrap())
    }

    #[test]
    fn a_lan_address_on_this_subnet_is_allowed() {
        let a = home();
        assert_eq!(
            local_verdict(&direct("192.168.1.4:5000"), &a),
            Verdict::Allowed
        );
        assert_eq!(
            local_verdict(&direct("[fe80::7]:5000"), &a),
            Verdict::Allowed
        );
        assert_eq!(
            local_verdict(&direct("[fd00:1::7]:5000"), &a),
            Verdict::Allowed
        );
        assert_eq!(
            local_verdict(&direct("[::ffff:192.168.1.4]:5000"), &a),
            Verdict::Allowed
        );
        // This computer (loopback) never leaves it.
        assert_eq!(
            local_verdict(&direct("127.0.0.1:5000"), &a),
            Verdict::Allowed
        );
        assert_eq!(local_verdict(&direct("[::1]:5000"), &a), Verdict::Allowed);
    }

    #[test]
    fn a_relay_path_is_refused() {
        let r = PathKind::Relayed("https://relay.example.org./".into());
        assert_eq!(
            local_verdict(&r, &home()),
            Verdict::Refused(OffNetwork::Relay)
        );
        assert_eq!(
            local_verdict(&PathKind::Other("x".into()), &home()),
            Verdict::Refused(OffNetwork::OtherTransport)
        );
        assert_eq!(local_verdict(&PathKind::None, &home()), Verdict::NotYet);
    }

    #[test]
    fn a_public_direct_path_is_refused() {
        let a = home();
        for p in ["8.8.8.8:5000", "[2001:db8::1]:5000", "81.2.69.160:41641"] {
            assert_eq!(
                local_verdict(&direct(p), &a),
                Verdict::Refused(OffNetwork::Internet),
                "{p}"
            );
        }
        // Carrier-grade NAT and overlay networks are not the home network, even
        // through an adapter that has that range.
        assert_eq!(
            local_verdict(&direct("100.64.3.4:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
    }

    /// 0.6.8: a home network with IPv6 from the internet provider. Both PCs have a
    /// public IPv6 address from the router's one /64, and Iroh prefers that path.
    #[test]
    fn a_public_ipv6_address_on_this_pcs_own_64_is_on_this_network() {
        let mut a = home();
        a[0].addrs.push(AdapterAddr {
            ip: "2a02:1234:5678:9a00::10".parse().unwrap(),
            prefix: 64,
        });
        assert_eq!(
            local_verdict(&direct("[2a02:1234:5678:9a00:c1d:ffee:1:2]:5000"), &a),
            Verdict::Allowed
        );
        // Another /64 of the same provider (a neighbour, or the internet): refused.
        assert_eq!(
            local_verdict(&direct("[2a02:1234:5678:9a01::7]:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
        // Anywhere else on the internet: refused.
        assert_eq!(
            local_verdict(&direct("[2001:db8::1]:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
        // Public IPv4 stays refused, even with that IPv6 address.
        assert_eq!(
            local_verdict(&direct("8.8.8.8:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
    }

    #[test]
    fn a_public_ipv6_prefix_through_a_vpn_or_wider_than_64_is_not_this_network() {
        let mut a = home();
        // The VPN adapter holds a public /64: what it reaches is another network.
        a[1].addrs.push(AdapterAddr {
            ip: "2a02:aaaa:bbbb:cccc::2".parse().unwrap(),
            prefix: 64,
        });
        assert_eq!(
            local_verdict(&direct("[2a02:aaaa:bbbb:cccc::9]:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
        // A prefix wider than /64 on the Wi-Fi is not taken as one home network.
        a[0].addrs.push(AdapterAddr {
            ip: "2a02:dddd::10".parse().unwrap(),
            prefix: 32,
        });
        assert_eq!(
            local_verdict(&direct("[2a02:dddd:1::9]:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
        // A private or link-local prefix on the adapter makes no public address local.
        assert_eq!(
            local_verdict(&direct("[2a02:1::1]:5000"), &a),
            Verdict::Refused(OffNetwork::Internet)
        );
    }

    const OWN_V6: &str = "2a02:1234:5678:9a00::10";
    const PEER_V6: &str = "[2a02:1234:5678:9a00:c1d:ffee:1:2]:5000";

    /// Review of 0.6.8: a PC plugged straight into the internet provider's line
    /// (no home router) can share the provider's /64 with the neighbours. Its
    /// IPv4 address there is public or carrier-grade, never private, so only an
    /// adapter that is also on a private IPv4 network lends its /64.
    #[test]
    fn a_public_ipv6_64_counts_only_on_an_adapter_behind_a_router() {
        let v = |addrs: &[(&str, u8)]| {
            local_verdict(
                &direct(PEER_V6),
                &[adapter("Ethernet", AdapterKind::Ethernet, addrs)],
            )
        };
        let refused = Verdict::Refused(OffNetwork::Internet);
        // Behind a home router (any private IPv4 range): this network.
        for home in ["192.168.1.10", "10.0.0.5", "172.16.4.2"] {
            assert_eq!(v(&[(home, 24), (OWN_V6, 64)]), Verdict::Allowed, "{home}");
        }
        // Straight on the provider's line: a public or carrier-grade IPv4
        // address, only a self-assigned one, or no IPv4 at all: refused.
        for line in [
            vec![("81.2.69.10", 24), (OWN_V6, 64)],
            vec![("100.72.1.10", 10), (OWN_V6, 64)],
            vec![("169.254.3.4", 16), (OWN_V6, 64)],
            vec![(OWN_V6, 64), ("fe80::10", 64), ("fd00:1::10", 64)],
        ] {
            assert_eq!(v(&line), refused, "{line:?}");
        }
        // The private IPv4 network must be on the same adapter as the /64.
        let two = [
            adapter("Wi-Fi", AdapterKind::Wifi, &[("192.168.1.10", 24)]),
            adapter(
                "Ethernet",
                AdapterKind::Ethernet,
                &[("81.2.69.10", 24), (OWN_V6, 64)],
            ),
        ];
        assert_eq!(local_verdict(&direct(PEER_V6), &two), refused);
    }

    /// Review of 0.6.8: tunnelled and translated IPv6 never counts, even when an
    /// adapter that is not recognised as a tunnel holds such a /64.
    #[test]
    fn tunnelled_translated_and_special_ipv6_is_never_this_network() {
        let refused = Verdict::Refused(OffNetwork::Internet);
        for (own, peer) in [
            // Teredo: every user of one Teredo server shares this /64.
            (
                "2001:0:4136:e378:8000:63bf:3fff:fdd2",
                "[2001:0:4136:e378:8000:1111:2222:3333]:5000",
            ),
            // 6to4.
            ("2002:5102:45a0:1::10", "[2002:5102:45a0:1::99]:5000"),
            // NAT64: an IPv4 address (here 8.8.8.8 and 192.168.1.4) translated by
            // a gateway.
            ("64:ff9b::c0a8:10a", "[64:ff9b::808:808]:5000"),
            ("64:ff9b::c0a8:10a", "[64:ff9b::c0a8:104]:5000"),
            ("64:ff9b:1::10", "[64:ff9b:1::99]:5000"),
        ] {
            let a = [adapter(
                "Wi-Fi",
                AdapterKind::Wifi,
                &[("192.168.1.10", 24), (own, 64)],
            )];
            assert_eq!(local_verdict(&direct(peer), &a), refused, "{peer}");
        }
        let mut a = home();
        a[0].addrs.push(AdapterAddr {
            ip: OWN_V6.parse().unwrap(),
            prefix: 64,
        });
        for peer in [
            // Multicast, even one built from this /64, and the unspecified address.
            "[ff02::1]:5000",
            "[ff0e::1]:5000",
            "[ff3e:40:2a02:1234:5678:9a00:0:1]:5000",
            "[::]:5000",
            // IPv4 written as IPv6: public stays public.
            "[::ffff:8.8.8.8]:5000",
            "[::808:808]:5000",
        ] {
            assert_eq!(local_verdict(&direct(peer), &a), refused, "{peer}");
        }
    }

    /// Review of 0.6.8: the /64 bounds, a wider or longer prefix, and adapters
    /// that never lend their prefix.
    #[test]
    fn the_on_link_prefix_bounds() {
        let with = |kind: AdapterKind, prefix: u8| {
            vec![adapter(
                "x",
                kind,
                &[("192.168.1.10", 24), (OWN_V6, prefix)],
            )]
        };
        let v = |peer: &str, a: &[Adapter]| local_verdict(&direct(peer), a);
        let refused = Verdict::Refused(OffNetwork::Internet);
        let a = with(AdapterKind::Wifi, 64);
        assert_eq!(
            v("[2a02:1234:5678:9a00:ffff:ffff:ffff:ffff]:1", &a),
            Verdict::Allowed
        );
        assert_eq!(v("[2a02:1234:5678:9a00::]:1", &a), Verdict::Allowed);
        assert_eq!(v("[2a02:1234:5678:9a01::]:1", &a), refused);
        assert_eq!(
            v("[2a02:1234:5678:99ff:ffff:ffff:ffff:ffff]:1", &a),
            refused
        );
        // /63 (or any prefix wider than /64): not one home network, even for an
        // address inside this PC's own /64.
        let a = with(AdapterKind::Wifi, 63);
        assert_eq!(v(PEER_V6, &a), refused);
        assert_eq!(v("[2a02:1234:5678:9a01::7]:1", &a), refused);
        // /80: only inside the /80.
        let a = with(AdapterKind::Wifi, 80);
        assert_eq!(v("[2a02:1234:5678:9a00:0:1:2:3]:1", &a), Verdict::Allowed);
        assert_eq!(v("[2a02:1234:5678:9a00:1::3]:1", &a), refused);
        // /128 (Windows lists a DHCPv6 address so): only this PC's own address.
        let a = with(AdapterKind::Ethernet, 128);
        assert_eq!(v("[2a02:1234:5678:9a00::10]:1", &a), Verdict::Allowed);
        assert_eq!(v("[2a02:1234:5678:9a00::11]:1", &a), refused);
        // VPN and loopback adapters never lend their prefix.
        for k in [AdapterKind::Vpn, AdapterKind::Loopback] {
            assert_eq!(v(PEER_V6, &with(k, 64)), refused, "{k:?}");
        }
        // Like their IPv4 networks, a virtual adapter's (Hyper-V's external switch
        // carries the PC's own network) and an unrecognised one's do.
        for k in [
            AdapterKind::Virtual,
            AdapterKind::Other,
            AdapterKind::Ethernet,
        ] {
            assert_eq!(v(PEER_V6, &with(k, 64)), Verdict::Allowed, "{k:?}");
        }
    }

    /// Review of 0.6.8: "Same network only" is as strict as before for IPv4: a
    /// public or carrier-grade address is refused even inside this PC's own
    /// subnet, and with an on-link IPv6 /64 next to it.
    #[test]
    fn public_ipv4_stays_refused_even_on_this_pcs_own_subnet() {
        let a = [adapter(
            "Ethernet",
            AdapterKind::Ethernet,
            &[
                ("81.2.69.10", 24),
                ("100.72.1.10", 10),
                ("192.168.1.10", 24),
                (OWN_V6, 64),
            ],
        )];
        for p in [
            "81.2.69.11:5000",
            "100.72.1.11:5000",
            "[::ffff:81.2.69.11]:5000",
        ] {
            assert_eq!(
                local_verdict(&direct(p), &a),
                Verdict::Refused(OffNetwork::Internet),
                "{p}"
            );
        }
        assert_eq!(
            local_verdict(&direct("192.168.2.4:5000"), &a),
            Verdict::Refused(OffNetwork::OtherSubnet)
        );
        assert_eq!(
            local_verdict(&direct("192.168.1.4:5000"), &a),
            Verdict::Allowed
        );
    }

    fn link_local(ip: &str, scope: u32) -> PathKind {
        PathKind::Direct(SocketAddr::V6(std::net::SocketAddrV6::new(
            ip.parse().unwrap(),
            5000,
            0,
            scope,
        )))
    }

    /// Review of 0.6.8: every adapter has the same fe80::/64, so a link-local path
    /// counts only through the adapter it runs on (its scope id). Through a VPN
    /// or overlay adapter (a Mac's utun, ZeroTier's feth), loopback or an
    /// adapter that isn't there, it is refused.
    #[test]
    fn a_link_local_path_counts_only_through_the_adapter_it_runs_on() {
        let mut a = vec![
            adapter(
                "en0",
                AdapterKind::Ethernet,
                // As a Mac lists it once the embedded scope is cleared.
                &[("192.168.1.10", 24), ("fe80::1c2:3ff:fe04:506", 64)],
            ),
            adapter("utun4", AdapterKind::Vpn, &[("fe80::2", 64)]),
            adapter(
                "feth4192",
                adapters::classify("feth4192", "", None),
                &[("10.147.17.5", 24), ("fe80::3", 64)],
            ),
            adapter("lo0", AdapterKind::Loopback, &[("fe80::1", 64)]),
        ];
        for (ad, index) in a.iter_mut().zip([4, 12, 15, 1]) {
            ad.index = index;
        }
        let refused = Verdict::Refused(OffNetwork::OtherSubnet);
        assert_eq!(
            local_verdict(&link_local("fe80::aa", 4), &a),
            Verdict::Allowed
        );
        for scope in [12, 15, 1, 99] {
            assert_eq!(
                local_verdict(&link_local("fe80::aa", scope), &a),
                refused,
                "%{scope}"
            );
        }
        // Without a scope id the adapter can't be told: as before 0.6.8, any
        // non-VPN adapter's link.
        assert_eq!(
            local_verdict(&link_local("fe80::aa", 0), &a),
            Verdict::Allowed
        );
        // A link-local address outside fe80::/64 is refused on every adapter.
        assert_eq!(local_verdict(&link_local("fe80:1::aa", 4), &a), refused);
        // ZeroTier's own IPv4 network is another network too (feth is a VPN).
        assert_eq!(local_verdict(&direct("10.147.17.9:5000"), &a), refused);
        // The scope id only matters for link-local addresses.
        let scoped_lan = PathKind::Direct(SocketAddr::V6(std::net::SocketAddrV6::new(
            "::ffff:192.168.1.4".parse().unwrap(),
            5000,
            0,
            12,
        )));
        assert_eq!(local_verdict(&scoped_lan, &a), Verdict::Allowed);
    }

    #[test]
    fn another_subnet_or_a_vpn_is_refused() {
        let a = home();
        // Private, but not one of this PC's networks.
        assert_eq!(
            local_verdict(&direct("192.168.2.4:5000"), &a),
            Verdict::Refused(OffNetwork::OtherSubnet)
        );
        assert_eq!(
            local_verdict(&direct("172.16.0.9:5000"), &a),
            Verdict::Refused(OffNetwork::OtherSubnet)
        );
        // Reached through a VPN adapter: another network.
        assert_eq!(
            local_verdict(&direct("10.8.0.7:5000"), &a),
            Verdict::Refused(OffNetwork::OtherSubnet)
        );
    }

    #[test]
    fn the_guard_follows_the_switch_and_the_test_map() {
        let g = ScopeGuard::new(LinkScope::Internet);
        let relay = PathKind::Relayed("https://relay.example.org./".into());
        assert_eq!(g.verdict(&relay), Verdict::Allowed, "today's behaviour");
        assert!(g.allows_addr(&"8.8.8.8:1".parse().unwrap()));
        g.set_scope(LinkScope::Local);
        assert_eq!(g.scope(), LinkScope::Local);
        assert_eq!(g.verdict(&relay), Verdict::Refused(OffNetwork::Relay));
        assert!(!g.allows_addr(&"8.8.8.8:1".parse().unwrap()));
        assert!(g.allows_addr(&"127.0.0.1:1".parse().unwrap()));
        let lo = direct("127.0.0.1:9");
        assert_eq!(g.verdict(&lo), Verdict::Allowed);
        g.set_test_map(Some(Arc::new(|k: &PathKind| match k {
            PathKind::Direct(sa) => {
                PathKind::Direct(SocketAddr::new([8, 8, 8, 8].into(), sa.port()))
            }
            k => k.clone(),
        })));
        assert_eq!(g.verdict(&lo), Verdict::Refused(OffNetwork::Internet));
        g.set_test_map(None);
        g.set_scope(LinkScope::Internet);
        assert_eq!(g.verdict(&lo), Verdict::Allowed);
    }

    #[test]
    fn the_status_words() {
        assert_eq!(
            NOT_ON_THIS_NETWORK,
            "Same network only: the other PC is not on this network."
        );
        assert!(PEER_SAME_NETWORK_ONLY.starts_with("Same network only"));
        assert!(PAIRING_NOT_ON_THIS_NETWORK.ends_with("Nothing was paired."));
        // 0.6.2 (S1): "Same network only" is the default.
        assert_eq!(LinkScope::default(), LinkScope::Local);
        assert_eq!(LinkScope::parse("LOCAL"), Some(LinkScope::Local));
        assert_eq!(LinkScope::parse("internet"), Some(LinkScope::Internet));
        assert_eq!(LinkScope::parse("auto"), None);
        assert_eq!(
            serde_json::to_string(&LinkScope::Local).unwrap(),
            "\"local\""
        );
        assert_eq!(LinkScope::Local.words(), "Same network only");
    }

    fn read(text: &str) -> SavedScope {
        saved_scope(Ok(text.to_string()))
    }

    fn local_refused(s: &SavedScope) -> bool {
        s.scope == LinkScope::Local && s.refused.is_some() && !s.migrate
    }

    /// 0.6.2, M1: a settings file that can't be read or trusted is "Same network
    /// only" and is refused (nothing writes over it).
    #[test]
    fn an_unreadable_or_damaged_settings_file_is_same_network_only() {
        let unreadable = saved_scope(Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "locked",
        )));
        assert!(local_refused(&unreadable), "{unreadable:?}");
        let words = unreadable.refused.as_deref().unwrap();
        assert!(words.contains("Same network only is on"), "{words}");
        assert!(words.contains("left as it is"), "{words}");
        let not_text = saved_scope(Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not UTF-8",
        )));
        assert!(local_refused(&not_text), "{not_text:?}");
        for bad in [
            // Truncated mid-write.
            r#"{"settings_version":2,"link_scope":"internet","direct_on"#,
            // Not JSON at all.
            "this is not json",
            "",
            // JSON, but not the settings object.
            r#"["internet"]"#,
            r#""internet""#,
            "null",
            // A value this version doesn't know, in a 0.6.2 file or an older one.
            r#"{"settings_version":2,"link_scope":"tailnet"}"#,
            r#"{"settings_version":2,"link_scope":"INTERNET"}"#,
            r#"{"settings_version":2,"link_scope":1}"#,
            r#"{"settings_version":2,"link_scope":null}"#,
            r#"{"link_scope":"wan","introductions":{"choice":"own","servers":[]}}"#,
            // A damaged version number.
            r#"{"settings_version":"2","link_scope":"internet"}"#,
            r#"{"settings_version":-1,"link_scope":"internet"}"#,
        ] {
            let s = read(bad);
            assert!(local_refused(&s), "{bad}: {s:?}");
        }
    }

    /// 0.6.2, S1: no file starts "Same network only"; a 0.6.2 file is taken as
    /// written, with no value meaning "Same network only".
    #[test]
    fn no_file_or_a_new_file_reads_as_written() {
        let none = saved_scope(Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "gone",
        )));
        assert_eq!(
            none,
            SavedScope {
                scope: LinkScope::Local,
                refused: None,
                migrate: false
            }
        );
        let internet = read(r#"{"settings_version":2,"link_scope":"internet"}"#);
        assert_eq!(internet.scope, LinkScope::Internet);
        assert!(internet.refused.is_none() && !internet.migrate);
        let local = read(r#"{"settings_version":2,"link_scope":"local"}"#);
        assert_eq!(local.scope, LinkScope::Local);
        assert!(!local.migrate);
        let missing = read(r#"{"settings_version":2}"#);
        assert_eq!(missing.scope, LinkScope::Local);
        // A later version's file is read the same way.
        let later = read(r#"{"settings_version":3,"link_scope":"internet"}"#);
        assert_eq!(later.scope, LinkScope::Internet);
        // A 0.6.2 file with introductions "own" is not moved again: it says local.
        let own_local = read(
            r#"{"settings_version":2,"link_scope":"local","introductions":{"choice":"own","servers":["https://relay.evani.app/"]}}"#,
        );
        assert_eq!(own_local.scope, LinkScope::Local);
        assert!(!own_local.migrate);
        assert_eq!(LinkScope::from_saved(None), LinkScope::Local);
        assert_eq!(
            LinkScope::from_saved(Some(&serde_json::json!("internet"))),
            LinkScope::Internet
        );
        assert_eq!(
            LinkScope::from_saved(Some(&serde_json::json!(true))),
            LinkScope::Local
        );
    }

    /// 0.6.2, S1: files from before 0.6.2 start "Same network only", except the
    /// owner's private relay trial (introductions "own"), which moves once to an
    /// explicit "Over the internet".
    #[test]
    fn older_files_move_to_same_network_only_except_the_relay_trial() {
        let trial = r#"{"introductions":{"choice":"own","servers":["https://relay.evani.app/"]},
            "direct_only":false,"own_relay_url":"https://relay.evani.app/"}"#;
        let t = read(trial);
        assert_eq!(t.scope, LinkScope::Internet, "{t:?}");
        assert!(t.migrate && t.refused.is_none());
        // 0.6.1 wrote "internet" into every file it saved; with "own" it stays.
        let t061 = read(
            r#"{"introductions":{"choice":"own","servers":["https://relay.evani.app/"]},"link_scope":"internet"}"#,
        );
        assert_eq!(t061.scope, LinkScope::Internet);
        assert!(t061.migrate);
        // The owner chose local on 0.6.1 on a trial PC: local stays local.
        let chose = read(
            r#"{"introductions":{"choice":"own","servers":["https://relay.evani.app/"]},"link_scope":"local"}"#,
        );
        assert_eq!(chose.scope, LinkScope::Local);
        assert!(chose.migrate);
        // Every other PC: "Same network only", whatever 0.6.1 wrote.
        for other in [
            r#"{"introductions":{"choice":"built_in","servers":[]},"direct_only":true}"#,
            r#"{"introductions":{"choice":"built_in","servers":[]},"link_scope":"internet"}"#,
            r#"{"introductions":{"choice":"built_in","servers":[]},"link_scope":"local"}"#,
            r#"{"direct_only":true}"#,
            "{}",
        ] {
            let s = read(other);
            assert_eq!(s.scope, LinkScope::Local, "{other}");
            assert!(s.migrate && s.refused.is_none(), "{other}");
        }
    }

    #[test]
    fn the_test_map_is_compiled_only_for_tests() {
        // `cfg(test)` in this crate's own tests; shipped programs are proved in
        // tests/test_hooks_not_shipped.rs.
        let g = ScopeGuard::new(LinkScope::Local);
        g.set_test_map(None);
        assert_eq!(g.seen(&PathKind::None), PathKind::None);
    }

    /// A Mac on a USB Ethernet adapter (en5, private IPv4 from the router) with the
    /// system's always-present utun tunnels, as in a 0.6.7 report.
    fn mac(v6: &[(&str, u8)]) -> Vec<Adapter> {
        let mut en5: Vec<(&str, u8)> = vec![("10.0.0.12", 24), ("fe80::1c2:3", 64)];
        en5.extend_from_slice(v6);
        let mut list = vec![adapter("en5", AdapterKind::Other, &en5)];
        list[0].index = 7;
        for (i, n) in ["utun0", "utun1", "utun6"].into_iter().enumerate() {
            let mut u = adapter(n, AdapterKind::Vpn, &[("fe80::ce81:b1c", 64)]);
            u.index = 20 + i as u32;
            list.push(u);
        }
        list.push(adapter("lo0", AdapterKind::Loopback, &[("127.0.0.1", 8)]));
        list
    }

    /// 0.6.9: a public IPv6 path that "Same network only" lets through (this PC's
    /// own home /64) is the home network for the link's features too; nothing else
    /// moves (IPv4, other /64s, tunnels, NAT64, a /64 without a private IPv4).
    #[test]
    fn an_on_link_public_ipv6_path_is_the_home_network_for_the_features() {
        let a = mac(&[("2601:640:8a00:1f::9", 64)]);
        let on = |s: &str| on_link_home_v6_among(s.parse().unwrap(), &a);
        assert!(on("2601:640:8a00:1f::5"));
        for off in [
            "2601:640:8a00:2e::5",
            "81.2.69.160",
            "10.0.0.5",
            "::ffff:81.2.69.160",
            "64:ff9b::a00:5",
            "fe80::5",
            "::1",
        ] {
            assert!(!on(off), "{off}");
        }
        // The same /64 on a tunnel, or on an adapter with no private IPv4: no.
        let mut t = mac(&[]);
        t[1].addrs.push(AdapterAddr {
            ip: "2601:640:8a00:1f::9".parse().unwrap(),
            prefix: 64,
        });
        assert!(!on_link_home_v6_among(
            "2601:640:8a00:1f::5".parse().unwrap(),
            &t
        ));
        let line = vec![adapter(
            "en0",
            AdapterKind::Ethernet,
            &[("81.2.69.161", 24), ("2601:640:8a00:1f::9", 64)],
        )];
        assert!(!on_link_home_v6_among(
            "2601:640:8a00:1f::5".parse().unwrap(),
            &line
        ));
        // For public IPv6 paths it agrees with the "Same network only" verdict.
        for p in ["[2601:640:8a00:1f::5]:1", "[2601:640:8a00:2e::5]:1"] {
            let k = direct(p);
            let PathKind::Direct(sa) = k else {
                unreachable!()
            };
            assert_eq!(
                on_link_home_v6_among(sa.ip(), &a),
                local_verdict(&k, &a) == Verdict::Allowed,
                "{p}"
            );
        }
    }

    /// 0.6.9: the closing log line says which path it was, its family, this PC's
    /// side of it and why, so the next report settles what happened.
    #[test]
    fn the_refusal_detail_names_the_path_the_family_and_why() {
        let peer = direct("[2601:640:8a00:1f::5]:4433");
        let local: Option<IpAddr> = Some("2601:640:8a00:1f::9".parse().unwrap());

        // The Mac has no public IPv6 of its own: the other PC's can't be on its network.
        let a = mac(&[]);
        assert_eq!(
            local_verdict(&peer, &a),
            Verdict::Refused(OffNetwork::Internet)
        );
        let d = refusal_detail(&peer, None, &a);
        assert!(
            d.contains("peer [2601:640:8a00:1f::5]:4433 (IPv6, public)"),
            "{d}"
        );
        assert!(d.contains("local address not known"), "{d}");
        assert!(d.contains("no public IPv6 address of its own"), "{d}");
        assert!(
            d.contains("en5 [Network #7] 10.0.0.12/24, fe80::/64"),
            "{d}"
        );
        assert!(
            d.contains("VPN or tunnel, not counted: utun0, utun1, utun6"),
            "{d}"
        );
        assert!(!d.contains("lo0"), "{d}");

        // Another /64: outside every IPv6 network of the home adapters.
        let a = mac(&[("2601:640:8a00:2e::9", 64)]);
        let d = refusal_detail(&peer, local, &a);
        assert!(d.contains("outside every IPv6 network"), "{d}");
        assert!(d.contains("2601:640:8a00:2e::/64"), "{d}");
        assert!(d.contains("(no adapter of this PC holds it now)"), "{d}");

        // The same /64: allowed (0.6.8), and the system's utun tunnels don't change it.
        let a = mac(&[("2601:640:8a00:1f::9", 64)]);
        assert_eq!(local_verdict(&peer, &a), Verdict::Allowed);
        let d = refusal_detail(&peer, local, &a);
        assert!(
            d.contains("local 2601:640:8a00:1f::9 on en5 [Network #7]"),
            "{d}"
        );
        assert!(d.contains("on this network now"), "{d}");

        // The /64 held by a tunnel: says so.
        let mut a = mac(&[]);
        a[1].addrs.push(AdapterAddr {
            ip: "2601:640:8a00:1f::77".parse().unwrap(),
            prefix: 64,
        });
        let d = refusal_detail(&peer, None, &a);
        assert!(d.contains("of utun0, a VPN or tunnel adapter"), "{d}");

        // Public and carrier-grade IPv4, NAT64, a relay, a link-local path through a tunnel.
        let d = refusal_detail(&direct("81.2.69.160:41641"), None, &mac(&[]));
        assert!(
            d.contains("(IPv4, public)") && d.contains("a public IPv4 address"),
            "{d}"
        );
        let d = refusal_detail(&direct("100.70.1.2:5000"), None, &mac(&[]));
        assert!(d.contains("carrier-grade NAT"), "{d}");
        let d = refusal_detail(&direct("[64:ff9b::a00:1]:5000"), None, &mac(&[]));
        assert!(
            d.contains("a NAT64 address is never one home network"),
            "{d}"
        );
        let d = refusal_detail(
            &PathKind::Relayed("https://relay.example.org./".into()),
            None,
            &mac(&[]),
        );
        assert!(
            d.contains("relay https://relay.example.org./") && d.contains("never uses a relay"),
            "{d}"
        );
        let ll = PathKind::Direct(SocketAddr::V6(std::net::SocketAddrV6::new(
            "fe80::ce81:b1d".parse().unwrap(),
            4433,
            0,
            20,
        )));
        assert_eq!(
            local_verdict(&ll, &mac(&[])),
            Verdict::Refused(OffNetwork::OtherSubnet)
        );
        let d = refusal_detail(&ll, None, &mac(&[]));
        assert!(d.contains("a link-local path through utun0"), "{d}");
        // An IPv4 path names the local adapter by the peer's network when the local
        // address isn't known.
        let d = refusal_detail(&direct("10.0.1.5:4433"), None, &mac(&[]));
        assert!(d.contains("outside every network"), "{d}");
        let d = refusal_detail(&direct("10.0.0.5:4433"), None, &mac(&[]));
        assert!(d.contains("this PC's adapter for that network: en5"), "{d}");
    }

    /// The home /64 address of every made-up network in [`attack_networks`].
    const OWN: &str = "2a02:8070:61c0:1f00::9";

    /// 0.6.9 review: the networks tried against the features' rule, each with the
    /// public IPv6 address [`OWN`] somewhere it must (or must not) count.
    fn attack_networks() -> Vec<(&'static str, Vec<Adapter>)> {
        let wifi = |v6: &[(&'static str, u8)]| {
            let mut addrs: Vec<(&str, u8)> = vec![("192.168.1.10", 24), ("fe80::1", 64)];
            addrs.extend_from_slice(v6);
            vec![adapter("Wi-Fi", AdapterKind::Wifi, &addrs)]
        };
        vec![
            // The real case: a Mac on Ethernet behind a router, with system tunnels.
            ("mac", mac(&[(OWN, 64)])),
            // Windows on Wi-Fi with a temporary address beside the stable one.
            (
                "windows wifi",
                wifi(&[(OWN, 64), ("2a02:8070:61c0:1f00:abcd::77", 64)]),
            ),
            // Straight on the provider's line: public or carrier-grade IPv4, no router.
            (
                "provider line",
                vec![adapter(
                    "Ethernet",
                    AdapterKind::Ethernet,
                    &[("81.2.69.161", 24), (OWN, 64)],
                )],
            ),
            (
                "cgnat line",
                vec![adapter(
                    "Ethernet",
                    AdapterKind::Ethernet,
                    &[("100.72.1.2", 10), (OWN, 64)],
                )],
            ),
            // The private IPv4 on one adapter, the /64 on another with no IPv4.
            (
                "split adapters",
                vec![
                    adapter("Wi-Fi", AdapterKind::Wifi, &[("192.168.1.10", 24)]),
                    adapter("Ethernet", AdapterKind::Ethernet, &[(OWN, 64)]),
                ],
            ),
            // A VPN holding the /64 and a private IPv4 of its own.
            (
                "vpn with both",
                vec![
                    adapter("Wi-Fi", AdapterKind::Wifi, &[("192.168.1.10", 24)]),
                    adapter("wg0", AdapterKind::Vpn, &[("10.8.0.2", 24), (OWN, 64)]),
                ],
            ),
            // Loopback holding it.
            (
                "loopback",
                vec![
                    adapter("Wi-Fi", AdapterKind::Wifi, &[("192.168.1.10", 24)]),
                    adapter(
                        "lo0",
                        AdapterKind::Loopback,
                        &[("127.0.0.1", 8), ("10.0.0.1", 8), (OWN, 64)],
                    ),
                ],
            ),
            // Wider than a /64, narrower (/80), and Windows' DHCPv6 /128.
            ("wide /56", wifi(&[(OWN, 56)])),
            ("wide /63", wifi(&[(OWN, 63)])),
            ("narrow /80", wifi(&[(OWN, 80)])),
            ("dhcpv6 /128", wifi(&[(OWN, 128)])),
            // Teredo, 6to4 and NAT64 networks on an adapter that looks like a home one.
            (
                "teredo /64",
                wifi(&[("2001:0:4136:e378:8000:63bf:3fff:fdd2", 64)]),
            ),
            ("6to4 /64", wifi(&[("2002:5102:45a1:1::9", 64)])),
            ("nat64 /64", wifi(&[("64:ff9b::a00:9", 64)])),
            ("local nat64 /64", wifi(&[("64:ff9b:1::9", 64)])),
            // An adapter listing an address outside global unicast as its own: the
            // IPv4-compatible block, a reserved block, the discard block, multicast.
            ("reserved ::/64", wifi(&[("::9", 64)])),
            ("reserved 4000::/64", wifi(&[("4000::9", 64)])),
            ("discard 100::/64", wifi(&[("100::9", 64)])),
            ("multicast ff02::/64", wifi(&[("ff02::9", 64)])),
            // No public IPv6 at all (a ULA and link-local only).
            ("ula only", home()),
            // Nothing.
            ("no adapters", Vec::new()),
        ]
    }

    /// Every address the other side of a path could have, honest or not.
    const ATTACK_PEERS: [&str; 28] = [
        // Inside the home /64: another PC, a temporary address, the router, this PC.
        "2a02:8070:61c0:1f00::5",
        "2a02:8070:61c0:1f00:1c2:3ff:fe4:5",
        "2a02:8070:61c0:1f00::1",
        "2a02:8070:61c0:1f00::9",
        // Inside the /64 but outside the /80.
        "2a02:8070:61c0:1f00:1::5",
        // The next /64, the rest of the /56, the provider's block.
        "2a02:8070:61c0:1f01::5",
        "2a02:8070:61c0:1fff::5",
        "2a02:8070::5",
        // Translated, tunnelled and special addresses.
        "64:ff9b::a00:5",
        "64:ff9b:1::5",
        "2001:0:4136:e378:8000:63bf:3fff:fdd3",
        "2002:5102:45a1:1::5",
        "ff02::1",
        "ff0e::1",
        "ff02::1:ff00:5",
        "::",
        "::1",
        "::ffff:81.2.69.160",
        "::81.2.69.160",
        "4000::5",
        "100::5",
        "2001:db8::5",
        "fe80::5",
        "fd00:1::5",
        // IPv4.
        "81.2.69.160",
        "100.72.1.3",
        "192.168.1.4",
        "8.8.8.8",
    ];

    /// What the review expects: which made-up network lets which address count as
    /// home for the features.
    fn expected_home(net: &str, peer: &str) -> bool {
        const INSIDE_64: [&str; 5] = [
            "2a02:8070:61c0:1f00::5",
            "2a02:8070:61c0:1f00:1c2:3ff:fe4:5",
            "2a02:8070:61c0:1f00::1",
            "2a02:8070:61c0:1f00::9",
            "2a02:8070:61c0:1f00:1::5",
        ];
        match net {
            "mac" | "windows wifi" => INSIDE_64.contains(&peer),
            "narrow /80" => INSIDE_64[..4].contains(&peer) && peer != INSIDE_64[1],
            "dhcpv6 /128" => peer == OWN,
            _ => false,
        }
    }

    /// 0.6.9 review: the features' rule says yes for exactly the public IPv6
    /// addresses expected, on every made-up network, and for each address the path
    /// watch would call the internet it gives the same answer as the "Same network
    /// only" verdict (whatever port or scope id the path carries).
    #[test]
    fn the_features_and_the_verdict_share_one_rule_for_every_internet_address() {
        let mut passed = 0;
        for (net, a) in attack_networks() {
            for peer in ATTACK_PEERS {
                let ip: IpAddr = peer.parse().unwrap();
                let home = on_link_home_v6_among(ip, &a);
                assert_eq!(home, expected_home(net, peer), "{net}: {peer}");
                passed += usize::from(home);
                if crate::path::network_scope(ip) != crate::path::Scope::Internet {
                    continue;
                }
                let mut paths = vec![PathKind::Direct(SocketAddr::new(ip, 4433))];
                if let IpAddr::V6(v6) = ip {
                    for i in [0, 7, 20, 21, 99] {
                        paths.push(PathKind::Direct(SocketAddr::V6(
                            std::net::SocketAddrV6::new(v6, 1, 0, i),
                        )));
                    }
                }
                for p in paths {
                    assert_eq!(
                        home,
                        local_verdict(&p, &a) == Verdict::Allowed,
                        "{net}: {p:?}"
                    );
                }
            }
        }
        // Not vacuous: the home cases did pass (5 + 5 + 3 + 1).
        assert_eq!(passed, 14);
        // And the log says why a reserved address was refused.
        let d = refusal_detail(&direct("[4000::5]:4433"), None, &mac(&[]));
        assert!(d.contains("outside global unicast (2000::/3)"), "{d}");
    }

    /// 0.6.9 review: [`crate::path::home_scope`] reads the rule against this PC's
    /// adapters (here the made-up ones), so the status, screen, camera,
    /// microphone and input go by exactly [`expected_home`]; every other address
    /// keeps what [`crate::path::network_scope`] says.
    #[test]
    fn the_features_scope_follows_the_rule_on_every_made_up_network() {
        use crate::path::{Scope, home_scope, network_scope};
        for (net, a) in attack_networks() {
            set_test_home_adapters(Some(a));
            for peer in ATTACK_PEERS {
                let ip: IpAddr = peer.parse().unwrap();
                let want = match network_scope(ip) {
                    Scope::Internet if expected_home(net, peer) => Scope::SameNetwork,
                    s => s,
                };
                assert_eq!(home_scope(ip), want, "{net}: {peer}");
            }
        }
        set_test_home_adapters(None);
    }

    /// 0.6.9 review: the features' adapter list is kept for 5 s at most and read
    /// again after that or once cleared.
    #[test]
    fn the_features_adapter_list_is_kept_briefly() {
        assert_eq!(ADAPTERS_FRESH, Duration::from_secs(5));
        let slot = RwLock::new(None);
        let first = cached_adapters(&slot, || mac(&[]));
        let again = cached_adapters(&slot, || panic!("read again while fresh"));
        assert!(Arc::ptr_eq(&first, &again));
        // Older than 5 s: read again.
        if let Some(old) = Instant::now().checked_sub(ADAPTERS_FRESH + Duration::from_millis(5)) {
            slot.write().unwrap().as_mut().unwrap().0 = old;
            let mut read = false;
            let next = cached_adapters(&slot, || {
                read = true;
                Vec::new()
            });
            assert!(read && next.is_empty());
        }
        // Cleared: read again.
        *slot.write().unwrap() = None;
        let mut read = false;
        cached_adapters(&slot, || {
            read = true;
            Vec::new()
        });
        assert!(read);
    }

    /// 0.6.9 review: a network change drops the features' adapter list at once, so
    /// a /64 this PC just left never counts as home again.
    #[test]
    fn a_network_change_drops_the_features_adapter_list() {
        let marker = adapter("review-marker", AdapterKind::Wifi, &[("192.168.77.1", 24)]);
        *HOME_ADAPTERS.write().unwrap() = Some((Instant::now(), Arc::new(vec![marker])));
        ScopeGuard::new(LinkScope::Local).adapters_changed();
        let left = HOME_ADAPTERS.read().unwrap().clone();
        assert!(
            left.is_none_or(|(_, l)| !l.iter().any(|a| a.name == "review-marker")),
            "the old list survived a network change"
        );
    }
}
