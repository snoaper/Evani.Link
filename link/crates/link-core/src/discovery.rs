//! Finding paired computers on the same network (SPEC 1.4, first way; BUILD-PLAN M2).
//!
//! Iroh 1.4.1 has no local-network lookup of its own, so this uses multicast DNS
//! (`mdns-sd`, MIT OR Apache-2.0). No outside service is involved; it works with no
//! internet at all.
//!
//! What is advertised: the service `_evanilink._udp.local.` with an instance name
//! and `id` that are a hash of the device key (`blake3("evani-link/mdns/v1" || key)`,
//! 16 hex characters), never the key itself, plus this computer's local addresses
//! and port. A paired computer knows the key, computes the same hash and recognises
//! it; anyone else on the network sees an opaque number. Answers to discovery are
//! only addresses: connecting still needs the pinned key (SPEC 2.4), so an unpaired
//! device that dials gets nothing (BUILD-PLAN 8.1 note 5).
//!
//! While pairing with the code only (same network), the computer showing the code
//! also advertises `_evanipair._udp.local.` with the code's number (the public part,
//! as in BUILD-PLAN 8.1 note 1) and its key, so the joiner can dial it; the words of
//! the code stay secret and only feed SPAKE2.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
};

use iroh::EndpointId;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::node::Node;

/// The link's local service type.
pub const SERVICE: &str = "_evanilink._udp.local.";
/// The pairing service type (only while a code is shown).
pub const PAIR_SERVICE: &str = "_evanipair._udp.local.";

/// The opaque local-network name of a device key.
pub fn lookup_id(key: &EndpointId) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"evani-link/mdns/v1");
    h.update(key.as_bytes());
    h.finalize().to_hex()[..16].to_string()
}

/// Local addresses worth advertising: the endpoint's own, skipping unspecified ones.
fn local_addrs(node: &Node) -> (Vec<IpAddr>, u16) {
    let addr = node.endpoint().addr();
    let mut ips = Vec::new();
    let mut port = 0;
    for sa in addr.ip_addrs() {
        if sa.ip().is_unspecified() {
            continue;
        }
        if port == 0 {
            port = sa.port();
        }
        if !ips.contains(&sa.ip()) {
            ips.push(sa.ip());
        }
    }
    (ips, port)
}

/// Local discovery for one node: advertises it and feeds the addresses of paired
/// computers it hears into the node's remembered addresses.
pub struct LocalDiscovery {
    daemon: ServiceDaemon,
    fullname: Option<String>,
}

impl std::fmt::Debug for LocalDiscovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalDiscovery")
            .field("fullname", &self.fullname)
            .finish()
    }
}

impl LocalDiscovery {
    /// Starts advertising and listening. Errors (no multicast on this network,
    /// blocked by the system) are plain and never stop the node: the other two ways
    /// of finding peers keep working.
    pub fn start(node: &Node) -> anyhow::Result<Self> {
        let daemon = ServiceDaemon::new().map_err(|e| {
            anyhow::anyhow!("Local network discovery is not available on this computer ({e}).")
        })?;
        let me = lookup_id(&node.id());
        let (ips, port) = local_addrs(node);
        let mut fullname = None;
        if port != 0 && !ips.is_empty() {
            let props = [("id", me.as_str()), ("v", "2")];
            let info = ServiceInfo::new(
                SERVICE,
                &me,
                &format!("{me}.local."),
                &ips[..],
                port,
                &props[..],
            )
            .map_err(|e| {
                anyhow::anyhow!("could not describe this computer for local discovery: {e}")
            })?;
            fullname = Some(info.get_fullname().to_string());
            daemon
                .register(info)
                .map_err(|e| anyhow::anyhow!("could not advertise on the local network: {e}"))?;
        }
        let rx = daemon
            .browse(SERVICE)
            .map_err(|e| anyhow::anyhow!("could not listen on the local network: {e}"))?;
        let node2 = node.clone();
        let handle = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("evani-link-mdns".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    let ServiceEvent::ServiceResolved(svc) = ev else {
                        continue;
                    };
                    let Some(id) = svc.get_property_val_str("id").map(str::to_string) else {
                        continue;
                    };
                    let port = svc.get_port();
                    let addrs: Vec<SocketAddr> = svc
                        .get_addresses()
                        .iter()
                        .map(|ip| SocketAddr::new(ip.to_ip_addr(), port))
                        .collect();
                    let ids: HashMap<String, EndpointId> = node2
                        .peers()
                        .into_iter()
                        .map(|p| (lookup_id(&p.key), p.key))
                        .collect();
                    if let Some(key) = ids.get(&id) {
                        node2.remembered().add_candidates(&key.to_string(), &addrs);
                        let n = node2.clone();
                        let k = *key;
                        handle.spawn(async move { n.dial_now(&k).await });
                    }
                }
            })
            .map_err(|e| anyhow::anyhow!("could not start local discovery: {e}"))?;
        Ok(Self { daemon, fullname })
    }

    /// Stops advertising (on sleep, quit, or "Never use the local network").
    pub fn stop(&self) {
        if let Some(f) = &self.fullname {
            let _ = self.daemon.unregister(f);
        }
        let _ = self.daemon.shutdown();
    }
}

impl Drop for LocalDiscovery {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Advertises a pairing offer on the local network while a code is shown.
pub struct PairAdvert {
    daemon: ServiceDaemon,
    fullname: String,
}

impl PairAdvert {
    /// `number` is the code's public part (1 to 99).
    pub fn start(node: &Node, number: u8) -> anyhow::Result<Self> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| anyhow::anyhow!("Local network discovery is not available ({e})."))?;
        let (ips, port) = local_addrs(node);
        if ips.is_empty() || port == 0 {
            anyhow::bail!("This computer has no local network address to pair on.");
        }
        let key = node.id().to_string();
        let instance = format!("pair-{}", lookup_id(&node.id()));
        let n = number.to_string();
        let props = [("n", n.as_str()), ("key", key.as_str()), ("v", "2")];
        let info = ServiceInfo::new(
            PAIR_SERVICE,
            &instance,
            &format!("{instance}.local."),
            &ips[..],
            port,
            &props[..],
        )
        .map_err(|e| anyhow::anyhow!("could not describe the pairing offer: {e}"))?;
        let fullname = info.get_fullname().to_string();
        daemon
            .register(info)
            .map_err(|e| anyhow::anyhow!("could not advertise the pairing offer: {e}"))?;
        Ok(Self { daemon, fullname })
    }
}

impl Drop for PairAdvert {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

/// Looks on the local network for computers showing a pairing code with `number`,
/// for up to `wait`. Returns each one's key and addresses.
pub async fn find_pair_offers(
    number: u8,
    wait: std::time::Duration,
) -> anyhow::Result<Vec<(EndpointId, Vec<SocketAddr>)>> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| anyhow::anyhow!("Local network discovery is not available ({e})."))?;
    let rx = daemon
        .browse(PAIR_SERVICE)
        .map_err(|e| anyhow::anyhow!("could not look for pairing offers: {e}"))?;
    let want = number.to_string();
    let found = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + wait;
        let mut out: Vec<(EndpointId, Vec<SocketAddr>)> = Vec::new();
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            let Ok(ev) = rx.recv_timeout(left) else { break };
            let ServiceEvent::ServiceResolved(svc) = ev else {
                continue;
            };
            if svc.get_property_val_str("n") != Some(want.as_str()) {
                continue;
            }
            let Some(key) = svc
                .get_property_val_str("key")
                .and_then(|k| k.parse::<EndpointId>().ok())
            else {
                continue;
            };
            let port = svc.get_port();
            let addrs = svc
                .get_addresses()
                .iter()
                .map(|ip| SocketAddr::new(ip.to_ip_addr(), port))
                .collect();
            if !out.iter().any(|(k, _)| *k == key) {
                out.push((key, addrs));
                // One answer is normally enough; keep listening a moment for others.
            }
        }
        out
    })
    .await
    .unwrap_or_default();
    let _ = daemon.shutdown();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_id_hides_the_key_and_is_stable() {
        let k = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let id = lookup_id(&k);
        assert_eq!(id.len(), 16);
        assert_eq!(id, lookup_id(&k));
        assert!(!k.to_string().contains(&id));
        let other = iroh::SecretKey::from_bytes(&[8; 32]).public();
        assert_ne!(id, lookup_id(&other));
    }
}
