//! Remembered addresses (SPEC 1.4, second way): the last direct addresses that
//! worked for each paired computer, and the relay it waits at, kept in
//! `addresses.json` in the settings folder and tried on every reconnect. Nothing
//! here leaves the computer.

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

pub const FILE: &str = "addresses.json";
/// At most this many addresses are kept per computer, newest first.
const KEEP: usize = 8;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerAddrs {
    pub addrs: Vec<SocketAddr>,
    #[serde(default)]
    pub relay: Option<String>,
    #[serde(default)]
    pub updated: u64,
}

#[derive(Debug)]
pub struct Remembered {
    path: PathBuf,
    map: Mutex<HashMap<String, PeerAddrs>>,
}

impl Remembered {
    /// Loads `addresses.json` from the settings folder (missing or damaged: empty).
    pub fn load(config_dir: &Path) -> Self {
        let path = config_dir.join(FILE);
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self {
            path,
            map: Mutex::new(map),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, PeerAddrs>> {
        self.map.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, peer: &str) -> PeerAddrs {
        self.lock().get(peer).cloned().unwrap_or_default()
    }

    /// Puts `addr` first for `peer` and saves. Loopback and unspecified addresses
    /// are kept too (they are what tests on one computer use).
    pub fn remember(&self, peer: &str, addr: SocketAddr) {
        if addr.port() == 0 || addr.ip().is_unspecified() {
            return;
        }
        let snapshot = {
            let mut m = self.lock();
            let e = m.entry(peer.to_string()).or_default();
            e.addrs.retain(|a| *a != addr);
            e.addrs.insert(0, addr);
            e.addrs.truncate(KEEP);
            e.updated = now();
            m.clone()
        };
        self.save(&snapshot);
    }

    /// Adds addresses learned another way (pairing, local discovery) after the
    /// remembered ones, without saving them as "worked".
    pub fn add_candidates(&self, peer: &str, addrs: &[SocketAddr]) {
        let snapshot = {
            let mut m = self.lock();
            let e = m.entry(peer.to_string()).or_default();
            for a in addrs {
                if !e.addrs.contains(a) && a.port() != 0 && !a.ip().is_unspecified() {
                    e.addrs.push(*a);
                }
            }
            e.addrs.truncate(KEEP * 2);
            m.clone()
        };
        self.save(&snapshot);
    }

    pub fn set_relay(&self, peer: &str, relay: Option<String>) {
        let snapshot = {
            let mut m = self.lock();
            m.entry(peer.to_string()).or_default().relay = relay;
            m.clone()
        };
        self.save(&snapshot);
    }

    /// Drops addresses that no longer work (robustness 4).
    pub fn drop_addrs(&self, peer: &str, dead: &[SocketAddr]) {
        let snapshot = {
            let mut m = self.lock();
            let Some(e) = m.get_mut(peer) else { return };
            e.addrs.retain(|a| !dead.contains(a));
            m.clone()
        };
        self.save(&snapshot);
    }

    pub fn forget(&self, peer: &str) {
        let snapshot = {
            let mut m = self.lock();
            m.remove(peer);
            m.clone()
        };
        self.save(&snapshot);
    }

    fn save(&self, map: &HashMap<String, PeerAddrs>) {
        let Ok(text) = serde_json::to_string_pretty(map) else {
            return;
        };
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_and_persisted() {
        let d = std::env::temp_dir().join("evani-link-unit-remembered");
        let _ = std::fs::remove_dir_all(&d);
        let r = Remembered::load(&d);
        let a: SocketAddr = "192.168.1.5:4000".parse().unwrap();
        let b: SocketAddr = "192.168.1.6:4001".parse().unwrap();
        r.remember("k", a);
        r.remember("k", b);
        r.remember("k", a);
        assert_eq!(r.get("k").addrs, vec![a, b]);
        r.remember("k", "0.0.0.0:5".parse().unwrap());
        let again = Remembered::load(&d);
        assert_eq!(again.get("k").addrs, vec![a, b]);
        again.forget("k");
        assert!(Remembered::load(&d).get("k").addrs.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
