//! The short in-memory decision cache (BUILD-PLAN M11a: "It stores nothing beyond a
//! short cache").
//!
//! Used in front of the account service (D8), so a computer that reconnects to the
//! relay many times a minute does not cause as many account lookups. It lives in
//! memory only, holds at most [`DecisionCache::CAPACITY`] entries, and every entry
//! ends after its time to live. Nothing is ever written to disk.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::key::DeviceKey;

/// A bounded map from device key to "let in or not", each entry with an expiry.
#[derive(Debug)]
pub struct DecisionCache {
    allow_ttl: Duration,
    deny_ttl: Duration,
    entries: Mutex<HashMap<DeviceKey, (bool, Instant)>>,
}

impl DecisionCache {
    /// Most entries kept. When full, expired entries are dropped first; if that is
    /// not enough the whole cache is cleared (simple, and it only costs lookups).
    pub const CAPACITY: usize = 10_000;

    /// A cache that remembers "let in" for `allow_ttl` and "turned away" for
    /// `deny_ttl`. A zero time turns that half off.
    pub fn new(allow_ttl: Duration, deny_ttl: Duration) -> Self {
        DecisionCache {
            allow_ttl,
            deny_ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The cached answer for `key`, if one is still fresh.
    pub fn get(&self, key: &DeviceKey) -> Option<bool> {
        let mut map = self.lock();
        match map.get(key) {
            Some(&(allowed, until)) if Instant::now() < until => Some(allowed),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    /// Remembers an answer.
    pub fn put(&self, key: DeviceKey, allowed: bool) {
        let ttl = if allowed {
            self.allow_ttl
        } else {
            self.deny_ttl
        };
        if ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let mut map = self.lock();
        if map.len() >= Self::CAPACITY && !map.contains_key(&key) {
            map.retain(|_, &mut (_, until)| now < until);
            if map.len() >= Self::CAPACITY {
                map.clear();
            }
        }
        map.insert(key, (allowed, now + ttl));
    }

    /// Number of entries held (fresh or not yet swept).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// True if nothing is held.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<DeviceKey, (bool, Instant)>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u32) -> DeviceKey {
        let mut b = [0u8; 32];
        b[..4].copy_from_slice(&n.to_le_bytes());
        DeviceKey::from_bytes(b)
    }

    #[test]
    fn entries_expire() {
        let c = DecisionCache::new(Duration::from_millis(30), Duration::ZERO);
        c.put(key(1), true);
        c.put(key(2), false); // deny half is off
        assert_eq!(c.get(&key(1)), Some(true));
        assert_eq!(c.get(&key(2)), None);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(c.get(&key(1)), None);
        assert!(c.is_empty());
    }

    #[test]
    fn stays_bounded() {
        let c = DecisionCache::new(Duration::from_secs(60), Duration::from_secs(60));
        for n in 0..(DecisionCache::CAPACITY as u32 + 10) {
            c.put(key(n), n % 2 == 0);
        }
        assert!(c.len() <= DecisionCache::CAPACITY);
    }
}
