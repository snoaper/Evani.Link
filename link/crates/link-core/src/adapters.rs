//! This computer's network adapters (BUILD-PLAN M2, plan 1.1 robustness 4).
//!
//! Used for three things:
//! - the connection log names the adapter (name and kind) that carried the first
//!   direct path, found from the local address of the winning path;
//! - `GET /v1/adapters` lists them for the "Use only this network adapter"
//!   setting (M4, M10);
//! - with that setting on, Evani.Link binds to and advertises only that adapter's
//!   addresses, and dials only addresses that adapter can reach.
//!
//! Windows reads `GetAdaptersAddresses`; macOS and Linux read `getifaddrs`.

use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::path::{Scope, network_scope};

/// What kind of adapter it is, as far as the name and type tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    Wifi,
    Ethernet,
    Vpn,
    Virtual,
    Loopback,
    Other,
}

impl AdapterKind {
    /// Plain words for the Settings list.
    pub fn text(self) -> &'static str {
        match self {
            AdapterKind::Wifi => "Wi-Fi",
            AdapterKind::Ethernet => "Ethernet",
            AdapterKind::Vpn => "VPN",
            AdapterKind::Virtual => "Virtual network",
            AdapterKind::Loopback => "This computer only",
            AdapterKind::Other => "Network",
        }
    }
}

/// One address of an adapter, with its network prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterAddr {
    pub ip: IpAddr,
    pub prefix: u8,
}

/// One network adapter that is up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    /// The name people see (Windows: the friendly name, like "Wi-Fi").
    pub name: String,
    pub kind: AdapterKind,
    /// The interface index (Windows: the IPv6 interface index), the scope id of a
    /// link-local path on this adapter. 0: not known.
    #[serde(default)]
    pub index: u32,
    pub addrs: Vec<AdapterAddr>,
}

impl Adapter {
    /// Whether `ip` is in one of this adapter's networks.
    pub fn reaches_locally(&self, ip: IpAddr) -> bool {
        self.addrs.iter().any(|a| same_network(a.ip, a.prefix, ip))
    }

    pub fn has(&self, ip: IpAddr) -> bool {
        self.addrs.iter().any(|a| a.ip == ip)
    }
}

pub(crate) fn same_network(net: IpAddr, prefix: u8, ip: IpAddr) -> bool {
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(i)) => {
            let p = u32::from(prefix.min(32));
            let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
            (u32::from(n) & mask) == (u32::from(i) & mask)
        }
        (IpAddr::V6(n), IpAddr::V6(i)) => {
            let p = u32::from(prefix.min(128));
            let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
            (u128::from(n) & mask) == (u128::from(i) & mask)
        }
        _ => false,
    }
}

/// macOS (KAME) puts a link-local address's interface index into bytes 2 and 3 of
/// the address getifaddrs returns (`fe80:4::1` for `fe80::1%en0`). Without
/// clearing it, a link-local peer (`fe80::...`) is never inside this computer's own
/// `fe80::/64`, so "Same network only" refused it (0.6.8).
pub fn without_embedded_scope(ip: std::net::Ipv6Addr) -> std::net::Ipv6Addr {
    if ip.is_unicast_link_local() {
        let mut o = ip.octets();
        o[2] = 0;
        o[3] = 0;
        std::net::Ipv6Addr::from(o)
    } else {
        ip
    }
}

/// The starts of macOS and Linux tunnel and overlay interface names.
const UNIX_TUNNEL_NAMES: &[&str] = &[
    "feth", "gif", "stf", "zt", "wg", "tun", "tap", "sit", "gre", "ip6tnl", "ip6gre", "ipip",
    "vti", "teredo",
];

/// Works out the kind from the adapter's name, description and (Windows) type.
pub fn classify(name: &str, description: &str, if_type: Option<u32>) -> AdapterKind {
    let text = format!("{name} {description}").to_ascii_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| text.contains(x));
    if if_type == Some(24) || name == "lo" || name.starts_with("lo0") || has(&["loopback"]) {
        return AdapterKind::Loopback;
    }
    // macOS and Linux tunnel and overlay interfaces by name (no type there): ZeroTier
    // (feth on a Mac, zt on Linux), generic and 6to4 tunnels (gif, stf, sit, gre,
    // ip6tnl, ipip, vti, tun, tap), WireGuard (wg) and Teredo. What they reach is
    // another network, across the internet (0.6.8).
    let lower_name = name.to_ascii_lowercase();
    let unix_tunnel =
        if_type.is_none() && UNIX_TUNNEL_NAMES.iter().any(|p| lower_name.starts_with(p));
    if unix_tunnel
        || has(&[
            "vpn",
            "wireguard",
            "openvpn",
            "tap-windows",
            "tailscale",
            "zerotier",
            "nordlynx",
            "anyconnect",
            "fortinet",
            "globalprotect",
            "utun",
            "ipsec",
            "ppp",
        ])
        || if_type == Some(23)
        || if_type == Some(131)
    {
        return AdapterKind::Vpn;
    }
    if has(&[
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "virtualbox",
        "vboxnet",
        "vmware",
        "vmnet",
        "virtual",
        "bridge",
        "veth",
        "virbr",
    ]) || if_type == Some(53)
    {
        return AdapterKind::Virtual;
    }
    if if_type == Some(71) || has(&["wi-fi", "wifi", "wlan", "wireless", "802.11", "airport"]) {
        return AdapterKind::Wifi;
    }
    if if_type == Some(6) || has(&["ethernet", "eth", "en0", "en1", "en2", "lan"]) {
        return AdapterKind::Ethernet;
    }
    AdapterKind::Other
}

/// Every adapter that is up, loopback included.
pub fn list_all() -> Vec<Adapter> {
    let mut v = sys::list();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// The adapters a person may choose in Settings: up, with an address, not loopback.
pub fn list() -> Vec<Adapter> {
    list_all()
        .into_iter()
        .filter(|a| a.kind != AdapterKind::Loopback && !a.addrs.is_empty())
        .collect()
}

/// The adapter that holds `local` (the local address of a path).
pub fn adapter_for(local: IpAddr, adapters: &[Adapter]) -> Option<&Adapter> {
    adapters.iter().find(|a| a.has(local))
}

/// The kind of a peer address, for the connection log.
pub fn address_kind(addr: &SocketAddr) -> &'static str {
    match network_scope(addr.ip()) {
        Scope::ThisComputer => "this_computer",
        Scope::SameNetwork => "lan",
        Scope::Internet if addr.is_ipv6() => "internet_v6",
        Scope::Internet => "internet_v4",
    }
}

/// The "Use only this network adapter" choice, applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindPlan {
    /// Any adapter (the default): Iroh binds every interface.
    Any,
    /// Only these local addresses (the chosen adapter's).
    Only { adapter: String, ips: Vec<IpAddr> },
}

/// The sentence when the chosen adapter is missing or has no address.
pub fn adapter_missing_sentence(name: &str) -> String {
    format!(
        "Waiting for the network adapter \"{name}\". It isn't connected right now. Connect it, \
         or choose Any in Settings."
    )
}

/// Works out what to bind for a choice. `Err` is the plain sentence.
pub fn bind_plan(choice: Option<&str>, adapters: &[Adapter]) -> Result<BindPlan, String> {
    let Some(name) = choice.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(BindPlan::Any);
    };
    let Some(a) = adapters.iter().find(|a| a.name == name) else {
        return Err(adapter_missing_sentence(name));
    };
    let ips: Vec<IpAddr> = a
        .addrs
        .iter()
        .map(|x| x.ip)
        // Link-local IPv6 needs a scope id to bind; skip it.
        .filter(|ip| !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()))
        .collect();
    if ips.is_empty() {
        return Err(adapter_missing_sentence(name));
    }
    Ok(BindPlan::Only {
        adapter: a.name.clone(),
        ips,
    })
}

impl BindPlan {
    /// Whether a local address may be bound or advertised.
    pub fn allows_local(&self, ip: IpAddr) -> bool {
        match self {
            BindPlan::Any => true,
            BindPlan::Only { ips, .. } => ips.contains(&ip),
        }
    }

    /// Whether a peer address may be dialled: with one adapter chosen, a
    /// same-network address must be in that adapter's network (an internet
    /// address goes out through it anyway, because only it is bound).
    pub fn allows_remote(&self, remote: &SocketAddr, adapters: &[Adapter]) -> bool {
        match self {
            BindPlan::Any => true,
            BindPlan::Only { adapter, ips } => match network_scope(remote.ip()) {
                Scope::Internet => ips.iter().any(|ip| ip.is_ipv4() == remote.is_ipv4()),
                Scope::ThisComputer => true,
                Scope::SameNetwork => adapters
                    .iter()
                    .find(|a| &a.name == adapter)
                    .is_some_and(|a| a.reaches_locally(remote.ip())),
            },
        }
    }
}

#[cfg(windows)]
mod sys {
    use super::{Adapter, AdapterAddr, classify};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    const ERROR_BUFFER_OVERFLOW: u32 = 111;

    pub fn list() -> Vec<Adapter> {
        // u64 elements keep the buffer aligned for the structures.
        let mut size: u32 = 32 * 1024;
        let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        for _ in 0..4 {
            // SAFETY: `buf` is a writable buffer of at least `size` bytes, aligned
            // for IP_ADAPTER_ADDRESSES_LH; `size` is a valid pointer.
            let r = unsafe {
                GetAdaptersAddresses(
                    u32::from(AF_UNSPEC.0),
                    flags,
                    None,
                    Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                    &mut size,
                )
            };
            if r == ERROR_BUFFER_OVERFLOW {
                buf = vec![0; (size as usize).div_ceil(8)];
                continue;
            }
            if r != 0 {
                return Vec::new();
            }
            return walk(buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>());
        }
        Vec::new()
    }

    fn walk(mut p: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
        let mut out = Vec::new();
        while !p.is_null() {
            // SAFETY: `p` points into the buffer GetAdaptersAddresses filled; the
            // list and its strings live as long as the buffer, which outlives this.
            let a = unsafe { &*p };
            p = a.Next;
            if a.OperStatus != IfOperStatusUp {
                continue;
            }
            // SAFETY: FriendlyName and Description are NUL-terminated wide strings.
            let name = unsafe { a.FriendlyName.to_string() }.unwrap_or_default();
            let desc = unsafe { a.Description.to_string() }.unwrap_or_default();
            let mut addrs = Vec::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                // SAFETY: as above, a node of the unicast list.
                let ua = unsafe { &*u };
                u = ua.Next;
                let sa = ua.Address.lpSockaddr;
                if sa.is_null() {
                    continue;
                }
                // SAFETY: lpSockaddr points to a SOCKADDR of the given family.
                let fam = unsafe { (*sa).sa_family };
                let ip = if fam == AF_INET {
                    let s = unsafe { &*sa.cast::<SOCKADDR_IN>() };
                    let b = unsafe { s.sin_addr.S_un.S_un_b };
                    IpAddr::V4(Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4))
                } else if fam == AF_INET6 {
                    let s = unsafe { &*sa.cast::<SOCKADDR_IN6>() };
                    IpAddr::V6(Ipv6Addr::from(unsafe { s.sin6_addr.u.Byte }))
                } else {
                    continue;
                };
                addrs.push(AdapterAddr {
                    ip,
                    prefix: ua.OnLinkPrefixLength,
                });
            }
            let kind = classify(&name, &desc, Some(a.IfType));
            out.push(Adapter {
                name,
                kind,
                index: a.Ipv6IfIndex,
                addrs,
            });
        }
        out
    }
}

#[cfg(unix)]
mod sys {
    use super::{Adapter, AdapterAddr, classify};
    use std::collections::BTreeMap;
    use std::ffi::CStr;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    fn prefix_of(mask: *const libc::sockaddr) -> u8 {
        if mask.is_null() {
            return 0;
        }
        // SAFETY: a netmask sockaddr from getifaddrs, of the address's family.
        unsafe {
            match i32::from((*mask).sa_family) {
                libc::AF_INET => {
                    let m = &*mask.cast::<libc::sockaddr_in>();
                    u32::from_be(m.sin_addr.s_addr).count_ones() as u8
                }
                libc::AF_INET6 => {
                    let m = &*mask.cast::<libc::sockaddr_in6>();
                    m.sin6_addr
                        .s6_addr
                        .iter()
                        .map(|b| b.count_ones())
                        .sum::<u32>() as u8
                }
                _ => 0,
            }
        }
    }

    pub fn list() -> Vec<Adapter> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: getifaddrs fills `head`; freed with freeifaddrs below.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return Vec::new();
        }
        // Name -> (interface index, addresses).
        let mut by_name: BTreeMap<String, (u32, Vec<AdapterAddr>)> = BTreeMap::new();
        let mut p = head;
        while !p.is_null() {
            // SAFETY: a node of the list getifaddrs returned.
            let ifa = unsafe { &*p };
            p = ifa.ifa_next;
            if ifa.ifa_flags & (libc::IFF_UP as u32) == 0 || ifa.ifa_name.is_null() {
                continue;
            }
            // SAFETY: ifa_name is a NUL-terminated C string.
            let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            let entry = by_name.entry(name).or_insert_with(|| {
                // SAFETY: ifa_name is a NUL-terminated C string (checked above).
                let index = unsafe { libc::if_nametoindex(ifa.ifa_name) };
                (index, Vec::new())
            });
            let sa = ifa.ifa_addr;
            if sa.is_null() {
                continue;
            }
            // SAFETY: ifa_addr points to a sockaddr of the given family.
            let ip = unsafe {
                match i32::from((*sa).sa_family) {
                    libc::AF_INET => {
                        let s = &*sa.cast::<libc::sockaddr_in>();
                        IpAddr::V4(Ipv4Addr::from(u32::from_be(s.sin_addr.s_addr)))
                    }
                    libc::AF_INET6 => {
                        let s = &*sa.cast::<libc::sockaddr_in6>();
                        let v6 = Ipv6Addr::from(s.sin6_addr.s6_addr);
                        #[cfg(any(target_os = "macos", target_os = "ios"))]
                        let v6 = super::without_embedded_scope(v6);
                        IpAddr::V6(v6)
                    }
                    _ => continue,
                }
            };
            entry.1.push(AdapterAddr {
                ip,
                prefix: prefix_of(ifa.ifa_netmask),
            });
        }
        // SAFETY: `head` came from getifaddrs.
        unsafe { libc::freeifaddrs(head) };
        by_name
            .into_iter()
            .map(|(name, (index, addrs))| Adapter {
                kind: classify(&name, "", None),
                name,
                index,
                addrs,
            })
            .collect()
    }
}

#[cfg(not(any(windows, unix)))]
mod sys {
    pub fn list() -> Vec<super::Adapter> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ad(name: &str, kind: AdapterKind, addrs: &[(&str, u8)]) -> Adapter {
        Adapter {
            name: name.into(),
            kind,
            index: 0,
            addrs: addrs
                .iter()
                .map(|(ip, p)| AdapterAddr {
                    ip: ip.parse().unwrap(),
                    prefix: *p,
                })
                .collect(),
        }
    }

    fn sample() -> Vec<Adapter> {
        vec![
            ad("Wi-Fi", AdapterKind::Wifi, &[("192.168.1.20", 24)]),
            ad(
                "vEthernet (WSL)",
                AdapterKind::Virtual,
                &[("172.20.0.1", 20)],
            ),
            ad("NordLynx", AdapterKind::Vpn, &[("10.5.0.2", 16)]),
        ]
    }

    #[test]
    fn a_macs_embedded_link_local_scope_is_cleared() {
        let kame: std::net::Ipv6Addr = "fe80:4::1c2:3ff:fe04:506".parse().unwrap();
        assert_eq!(
            without_embedded_scope(kame),
            "fe80::1c2:3ff:fe04:506"
                .parse::<std::net::Ipv6Addr>()
                .unwrap()
        );
        // An interface index over 255 fills both bytes; both are cleared.
        let big: std::net::Ipv6Addr = "fe80:10a::1".parse().unwrap();
        assert_eq!(
            without_embedded_scope(big),
            "fe80::1".parse::<std::net::Ipv6Addr>().unwrap()
        );
        // Only bytes 2 and 3: the rest of the address stays.
        let full: std::net::Ipv6Addr = "fe80:ffff:1:2:3:4:5:6".parse().unwrap();
        assert_eq!(
            without_embedded_scope(full),
            "fe80:0:1:2:3:4:5:6".parse::<std::net::Ipv6Addr>().unwrap()
        );
        // Anything else is left as it is, including public, private and multicast
        // addresses whose bytes 2 and 3 are set.
        for a in [
            "2a02:1234:5678:9a00::10",
            "fd00:1::10",
            "::1",
            "fe80::7",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "ff02:4::1",
            "fec0:4::1",
        ] {
            let ip: std::net::Ipv6Addr = a.parse().unwrap();
            assert_eq!(without_embedded_scope(ip), ip, "{a}");
        }
        // With it cleared, a link-local peer is on this Mac's own fe80::/64.
        let own = ad("en0", AdapterKind::Wifi, &[("fe80::1c2:3ff:fe04:506", 64)]);
        assert!(own.reaches_locally("fe80::aa:bb".parse().unwrap()));
    }

    #[test]
    fn kinds_from_names_and_types() {
        assert_eq!(
            classify("Wi-Fi", "Intel Wi-Fi 6E AX211", Some(71)),
            AdapterKind::Wifi
        );
        assert_eq!(
            classify("Ethernet", "Realtek PCIe GbE", Some(6)),
            AdapterKind::Ethernet
        );
        assert_eq!(
            classify(
                "vEthernet (WSL)",
                "Hyper-V Virtual Ethernet Adapter",
                Some(6)
            ),
            AdapterKind::Virtual
        );
        assert_eq!(
            classify("NordLynx", "NordLynx Tunnel", Some(53)),
            AdapterKind::Vpn
        );
        assert_eq!(
            classify("Tailscale", "Tailscale Tunnel", Some(53)),
            AdapterKind::Vpn
        );
        assert_eq!(classify("docker0", "", None), AdapterKind::Virtual);
        assert_eq!(classify("utun3", "", None), AdapterKind::Vpn);
        assert_eq!(classify("en0", "", None), AdapterKind::Ethernet);
        assert_eq!(
            classify("Loopback Pseudo-Interface 1", "", Some(24)),
            AdapterKind::Loopback
        );
        assert_eq!(classify("lo", "", None), AdapterKind::Loopback);
    }

    /// 0.6.8: tunnel and overlay interfaces on a Mac (or Linux) are VPNs, so
    /// neither their networks nor their public IPv6 prefixes count as "this
    /// network": ZeroTier's feth, generic and 6to4 tunnels, WireGuard, Teredo.
    #[test]
    fn mac_and_linux_tunnels_are_vpns() {
        for n in [
            "feth4192",
            "gif0",
            "stf0",
            "utun4",
            "ipsec0",
            "ppp0",
            "zt3jnxxxxx",
            "wg0",
            "tun0",
            "tap1",
            "sit1",
            "gre0",
            "ip6tnl0",
            "ipip0",
            "vti0",
            "teredo",
        ] {
            assert_eq!(classify(n, "", None), AdapterKind::Vpn, "{n}");
        }
        // Ordinary Mac and Linux interfaces keep their kinds.
        for (n, k) in [
            ("en0", AdapterKind::Ethernet),
            ("en1", AdapterKind::Ethernet),
            ("eth0", AdapterKind::Ethernet),
            ("wlan0", AdapterKind::Wifi),
            ("bridge100", AdapterKind::Virtual),
            ("lo0", AdapterKind::Loopback),
            ("awdl0", AdapterKind::Other),
        ] {
            assert_eq!(classify(n, "", None), k, "{n}");
        }
        // On Windows (a type is known) names are not read this way: a Wi-Fi adapter
        // someone renamed "tun" stays Wi-Fi.
        assert_eq!(
            classify("tunnel room", "Intel Wi-Fi", Some(71)),
            AdapterKind::Wifi
        );
    }

    #[test]
    fn address_kinds_for_the_log() {
        let k = |s: &str| address_kind(&s.parse().unwrap());
        assert_eq!(k("192.168.1.4:5000"), "lan");
        assert_eq!(k("81.2.69.160:5000"), "internet_v4");
        assert_eq!(k("[2a00:1450:4009:81f::200e]:5000"), "internet_v6");
        assert_eq!(k("127.0.0.1:5000"), "this_computer");
    }

    #[test]
    fn winning_adapter_is_found_from_the_local_address() {
        let a = sample();
        let w = adapter_for("192.168.1.20".parse().unwrap(), &a).unwrap();
        assert_eq!((w.name.as_str(), w.kind), ("Wi-Fi", AdapterKind::Wifi));
        assert!(adapter_for("8.8.8.8".parse().unwrap(), &a).is_none());
    }

    /// BUILD-PLAN M2 check 13, the adapter filter: with "only this adapter" set,
    /// addresses of other adapters are neither bound nor advertised nor dialled.
    #[test]
    fn m2_check13_only_this_adapter_filters_bind_advertise_and_dial() {
        let a = sample();
        assert_eq!(bind_plan(None, &a), Ok(BindPlan::Any));
        assert_eq!(bind_plan(Some("  "), &a), Ok(BindPlan::Any));
        let plan = bind_plan(Some("Wi-Fi"), &a).unwrap();
        assert_eq!(
            plan,
            BindPlan::Only {
                adapter: "Wi-Fi".into(),
                ips: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))]
            }
        );
        // Bound and advertised: only the Wi-Fi address.
        for other in ["172.20.0.1", "10.5.0.2"] {
            assert!(!plan.allows_local(other.parse().unwrap()), "{other}");
        }
        assert!(plan.allows_local("192.168.1.20".parse().unwrap()));
        // Dialled: a peer on the Wi-Fi network yes; one only the VPN or WSL
        // network reaches, no; internet addresses go out through Wi-Fi.
        let r = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert!(plan.allows_remote(&r("192.168.1.33:4000"), &a));
        assert!(!plan.allows_remote(&r("172.20.5.9:4000"), &a));
        assert!(!plan.allows_remote(&r("10.5.3.3:4000"), &a));
        assert!(plan.allows_remote(&r("81.2.69.160:4000"), &a));
        // No IPv6 on the chosen adapter: no IPv6 internet dial.
        assert!(!plan.allows_remote(&r("[2a00:1450:4009:81f::200e]:4000"), &a));
        // Any allows everything.
        assert!(BindPlan::Any.allows_remote(&r("10.5.3.3:4000"), &a));
    }

    #[test]
    fn a_missing_adapter_says_so_plainly() {
        let e = bind_plan(Some("Ethernet 2"), &sample()).unwrap_err();
        assert!(
            e.contains("\"Ethernet 2\"") && e.contains("choose Any"),
            "{e}"
        );
        let empty = vec![ad("Ethernet 2", AdapterKind::Ethernet, &[])];
        assert!(bind_plan(Some("Ethernet 2"), &empty).is_err());
    }

    #[test]
    fn this_computers_adapters_can_be_read() {
        let all = list_all();
        // Every machine has a loopback adapter holding 127.0.0.1 (Windows lists it
        // as "Loopback Pseudo-Interface 1"); some CI sandboxes list nothing.
        if all.is_empty() {
            return;
        }
        let lo = adapter_for(IpAddr::V4(Ipv4Addr::LOCALHOST), &all);
        assert!(
            lo.is_some_and(|a| a.kind == AdapterKind::Loopback),
            "{all:#?}"
        );
        assert!(list().iter().all(|a| a.kind != AdapterKind::Loopback));
    }
}
