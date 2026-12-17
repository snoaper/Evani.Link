//! Secrets in the operating system's key store (SPEC 2.1, 7.2; BUILD-PLAN M2).
//!
//! Windows: Credential Manager. macOS: the login Keychain. Both through the
//! `keyring` crate (MIT OR Apache-2.0). Each settings folder gets its own scope, so
//! two agents with two settings folders on one computer (the tests) never share a
//! key, and the default folder keeps the plain scope `default`.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The key-store service name every Evani.Link entry uses.
pub const SERVICE: &str = "Evani.Link";

/// Errors from the key store, in words a person can act on.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(
        "Evani.Link can't use this computer's key store ({0}). On Windows this is Credential \
         Manager; on a Mac it is the Keychain. Sign in to your user account normally and try again."
    )]
    Unavailable(String),
    #[error("A secret in the key store is damaged ({0}).")]
    Damaged(String),
}

/// Somewhere to keep small secrets.
pub trait SecretStore: Send + Sync + std::fmt::Debug {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError>;
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError>;
    fn delete(&self, name: &str) -> Result<(), StoreError>;
    /// How a write here is checked to have been kept ([`set_kept`]). The OS key
    /// store needs it (see [`Settle`]); a store in memory keeps what it is given.
    fn settle(&self) -> Settle {
        Settle::standard()
    }
}

impl<S: SecretStore + ?Sized> SecretStore for Arc<S> {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        (**self).get(name)
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        (**self).set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        (**self).delete(name)
    }
    fn settle(&self) -> Settle {
        (**self).settle()
    }
}

/// How a secret just written is checked to have been kept.
///
/// Windows' Credential Manager, with several programs of the same user writing to
/// it at once, was seen to accept a write and then drop it from what it answers:
/// about 0.3 s after a successful write, reads of the new entry said "no entry",
/// often for 15 to 20 s and sometimes for more than 40 s, although the entry came
/// back later. Deletes made meanwhile could be undone the same way: the entry came
/// back and stayed (2026-11-20, a throwaway probe with 14 processes starting at
/// once: 13 of 24 first writes dropped; 629 deleted probe entries came back and
/// filled the store until every write failed with error 8, "not enough memory").
/// Why Windows does it is not established; the 0.6.5 test runs lost a device key
/// and a seal key that way. So a write counts only once the entry has read back
/// unchanged for a while; until then it is written again. Only on Windows: a Mac's
/// Keychain keeps what it is given ([`OsStore`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settle {
    /// Time between looks.
    step: Duration,
    /// Looks in a row that must give the value back.
    good_looks: u32,
    /// At most this many writes in all.
    max_writes: u32,
    /// Stop checking after this long (the agent checks again while it runs).
    limit: Duration,
}

impl Settle {
    /// Written and believed (a store in memory).
    pub fn none() -> Self {
        Self {
            step: Duration::ZERO,
            good_looks: 0,
            max_writes: 1,
            limit: Duration::ZERO,
        }
    }

    /// The OS key store: the value must read back unchanged on every look, ten
    /// times 150 ms apart (1.5 s), after the last write; written again (up to 8
    /// writes) whenever it doesn't; checked for 20 s at most.
    pub fn standard() -> Self {
        Self {
            step: Duration::from_millis(150),
            good_looks: 10,
            max_writes: 8,
            limit: Duration::from_secs(20),
        }
    }

    /// `good_looks` looks with no wait, up to `max_writes` writes (tests).
    pub fn immediate(good_looks: u32, max_writes: u32) -> Self {
        Self {
            step: Duration::ZERO,
            good_looks,
            max_writes,
            limit: Duration::from_secs(60),
        }
    }
}

/// What [`set_kept`] saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    /// Writes made, the first included.
    pub writes: u32,
    /// The value read back unchanged on every look after the last write.
    pub held: bool,
}

/// Writes `value` as `name` and checks the store keeps it ([`Settle`]): while it
/// reads back missing or as something else, the same value is written again. Only
/// for a value the caller has just decided to write: it never chooses a value.
pub fn set_kept(store: &dyn SecretStore, name: &str, value: &[u8]) -> Result<Kept, StoreError> {
    Ok(settle_write(store, name, value, true)?.unwrap_or(Kept {
        writes: 0,
        held: false,
    }))
}

/// [`set_kept`]; with `over_other` false a different value that appears stops it
/// (`None`) and is left as it is (a put back, [`ensure_kept`]).
fn settle_write(
    store: &dyn SecretStore,
    name: &str,
    value: &[u8],
    over_other: bool,
) -> Result<Option<Kept>, StoreError> {
    let settle = store.settle();
    let started = Instant::now();
    store.set(name, value)?;
    let mut kept = Kept {
        writes: 1,
        held: settle.good_looks == 0,
    };
    let mut good = 0;
    while good < settle.good_looks && started.elapsed() < settle.limit {
        std::thread::sleep(settle.step);
        match store.get(name) {
            Ok(Some(v)) if v == value => good += 1,
            // A put back never writes over another value, whatever its age.
            Ok(Some(_)) if !over_other => return Ok(None),
            // Missing, or an older value shown again: the write was dropped.
            Ok(_) if kept.writes < settle.max_writes => {
                store.set(name, value)?;
                kept.writes += 1;
                good = 0;
            }
            // Every write used and still not kept: the running agent checks again.
            Ok(_) => break,
            Err(_) => good = 0,
        }
    }
    if settle.good_looks > 0 {
        kept.held = good >= settle.good_looks;
    }
    if !kept.held {
        tracing::warn!(
            "The key store still doesn't keep \"{name}\" reliably after {} write(s) over {} ms; \
             Evani.Link writes it again if it goes missing while it runs.",
            kept.writes,
            started.elapsed().as_millis()
        );
    } else if kept.writes > 1 {
        tracing::info!(
            "The key store dropped \"{name}\" just after it was written (the computer was busy); \
             it was written again and is kept ({} writes, {} ms).",
            kept.writes,
            started.elapsed().as_millis()
        );
    }
    Ok(Some(kept))
}

/// What [`ensure_kept`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ensured {
    /// The store gives the value back.
    Kept,
    /// The store said "no entry", so the same value was written back.
    PutBack(Kept),
    /// The store has another value under this name: left exactly as it is.
    Differs,
}

/// Checks the store still gives `value` for `name`, a secret this computer holds
/// and uses now, and writes the same value back only if the store answers "no
/// entry" (it dropped it, [`Settle`]). A different value there is never written
/// over, and nothing else is ever written.
pub fn ensure_kept(
    store: &dyn SecretStore,
    name: &str,
    value: &[u8],
) -> Result<Ensured, StoreError> {
    match store.get(name)? {
        Some(v) if v == value => Ok(Ensured::Kept),
        Some(_) => {
            tracing::warn!(
                "The key store has another \"{name}\" than the one this computer uses; it is \
                 left as it is."
            );
            Ok(Ensured::Differs)
        }
        None => match settle_write(store, name, value, false)? {
            Some(kept) => {
                tracing::warn!(
                    "The key store had lost \"{name}\" while Evani.Link was running (the \
                     computer was busy); the same one was put back."
                );
                Ok(Ensured::PutBack(kept))
            }
            None => Ok(Ensured::Differs),
        },
    }
}

/// A store that refuses every write and delete once closed; reads go on. The agent
/// closes its store when it stops (or its stop is cut short), so a check still
/// running then writes nothing more, and a purge after the stop is final.
#[derive(Debug)]
pub struct Closable<S> {
    inner: S,
    closed: std::sync::atomic::AtomicBool,
}

impl<S: SecretStore> Closable<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// Closes the store when the guard goes, however its scope ends.
    pub fn closing(&self) -> CloseGuard<'_, S> {
        CloseGuard(self)
    }
    fn refuse(&self) -> Result<(), StoreError> {
        if self.is_closed() {
            return Err(StoreError::Unavailable("Evani.Link is stopping".into()));
        }
        Ok(())
    }
}

/// See [`Closable::closing`].
pub struct CloseGuard<'a, S: SecretStore>(&'a Closable<S>);

impl<S: SecretStore> Drop for CloseGuard<'_, S> {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl<S: SecretStore> SecretStore for Closable<S> {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        self.inner.get(name)
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        self.refuse()?;
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.refuse()?;
        self.inner.delete(name)
    }
    fn settle(&self) -> Settle {
        self.inner.settle()
    }
}

/// How patiently to look again for a secret this computer is known to have made.
///
/// On a very busy PC, Windows' Credential Manager was seen to answer "no such
/// entry" for a secret that was there (the 0.6.5 clipboard runs: a restarted agent
/// lost its device key once and called its own paired list "changed outside
/// Evani.Link" once). A single "no entry" must never be taken as "the secret is
/// gone" when the settings folder shows it was made: the store is asked again,
/// with these waits between, before that answer is believed. (Why it happens, and
/// how a write is made to stick: [`Settle`].)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patience {
    /// One more look after each wait, in order.
    waits: Vec<Duration>,
}

impl Patience {
    /// One look, believed at once.
    pub fn none() -> Self {
        Self { waits: Vec::new() }
    }

    /// At the agent's start: looks again after 0.1, 0.2, 0.4, 0.8, 1.6 and 3.2 s,
    /// then every 5 s, about 26 s in all. Only a secret that stays away that long
    /// counts as missing.
    pub fn at_start() -> Self {
        let mut waits: Vec<Duration> = (0..6).map(|i| Duration::from_millis(100 << i)).collect();
        waits.extend([Duration::from_secs(5); 4]);
        Self { waits }
    }

    /// `looks` more looks with no wait between (tests).
    pub fn immediate(looks: usize) -> Self {
        Self {
            waits: vec![Duration::ZERO; looks],
        }
    }

    /// How many looks in all, the first included.
    pub fn looks(&self) -> usize {
        self.waits.len() + 1
    }
}

/// Reads a secret this computer is known to have made. A "no entry" or a key store
/// that can't be used right now is asked again, after each of `patience`'s waits,
/// before the answer is believed. On macOS an access error is final for this
/// attempt. A damaged secret is always reported at once. A found
/// secret is returned as found: nothing here can make one up.
pub fn get_expected(
    store: &dyn SecretStore,
    name: &str,
    patience: &Patience,
) -> Result<Option<Vec<u8>>, StoreError> {
    let started = Instant::now();
    let mut waits = patience.waits.iter();
    let mut look = 1;
    loop {
        let answer = store.get(name);
        match &answer {
            Ok(Some(_)) => {
                if look > 1 {
                    tracing::info!(
                        "The key store had \"{name}\" on look {look}, after {} ms (the \
                         computer was busy).",
                        started.elapsed().as_millis()
                    );
                }
                return answer;
            }
            Err(StoreError::Damaged(_)) => return answer,
            // A denied or cancelled Keychain read can open another password
            // dialog on every attempt. Keep the missing-item checks below.
            Err(StoreError::Unavailable(_)) if cfg!(target_os = "macos") => return answer,
            Ok(None) | Err(StoreError::Unavailable(_)) => {}
        }
        let Some(wait) = waits.next() else {
            if look > 1 {
                tracing::warn!(
                    "The key store still didn't have \"{name}\" after {look} looks over {} ms.",
                    started.elapsed().as_millis()
                );
            }
            return answer;
        };
        std::thread::sleep(*wait);
        look += 1;
    }
}

/// The scope for a settings folder: `default` for the per-user default folder,
/// otherwise 16 hex characters of a hash of the folder's full path.
pub fn scope_for(config_dir: &Path, default_dir: Option<&Path>) -> String {
    if default_dir.is_some_and(|d| same_path(d, config_dir)) {
        return "default".into();
    }
    let full = std::path::absolute(config_dir).unwrap_or_else(|_| config_dir.to_path_buf());
    let text = full.to_string_lossy().to_lowercase();
    blake3::hash(text.as_bytes()).to_hex()[..16].to_string()
}

fn same_path(a: &Path, b: &Path) -> bool {
    let a = std::path::absolute(a).unwrap_or_else(|_| a.to_path_buf());
    let b = std::path::absolute(b).unwrap_or_else(|_| b.to_path_buf());
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// The operating system's key store.
#[derive(Debug, Clone)]
pub struct OsStore {
    scope: String,
}

impl OsStore {
    pub fn new(scope: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
        }
    }

    /// The store for a settings folder.
    pub fn for_config_dir(config_dir: &Path) -> Self {
        let default = crate::trust::default_config_dir();
        Self::new(scope_for(config_dir, default.as_deref()))
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    fn entry(&self, name: &str) -> Result<keyring::Entry, StoreError> {
        keyring::Entry::new(SERVICE, &format!("{}/{name}", self.scope))
            .map_err(|e| StoreError::Unavailable(e.to_string()))
    }
}

impl SecretStore for OsStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match self.entry(name)?.get_secret() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(keyring::Error::BadEncoding(_)) => Err(StoreError::Damaged(name.into())),
            Err(e) => Err(StoreError::Unavailable(e.to_string())),
        }
    }

    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        self.entry(name)?
            .set_secret(value)
            .map_err(|e| StoreError::Unavailable(e.to_string()))
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        match self.entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(StoreError::Unavailable(e.to_string())),
        }
    }
    /// Windows' Credential Manager drops writes under load ([`Settle`]); the Mac's
    /// Keychain was never seen to, and each extra read there can ask the person.
    fn settle(&self) -> Settle {
        if cfg!(windows) {
            Settle::standard()
        } else {
            Settle::none()
        }
    }
}

/// A store in memory, for tests and for `diag` runs that must not touch the
/// real key store.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore {
    inner: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.lock().get(name).cloned())
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        self.lock().insert(name.into(), value.to_vec());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.lock().remove(name);
        Ok(())
    }
    fn settle(&self) -> Settle {
        Settle::none()
    }
}

impl MemoryStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<u8>>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// TEST ONLY (`EVANI_LINK_TEST_KEYSTORE_MISSES`): a key store as busy as Windows'
/// Credential Manager was seen to be on a loaded PC (the 0.6.5 clipboard runs): the
/// first `misses` reads of each secret answer "no entry" although it is there.
/// Writes and deletes go straight through. It can only hide a secret for a while,
/// never invent or change one, so it can't make anything trusted.
#[derive(Debug)]
pub struct MissesFirst<S> {
    inner: S,
    misses: u32,
    reads: Mutex<HashMap<String, u32>>,
}

impl<S: SecretStore> MissesFirst<S> {
    pub fn new(inner: S, misses: u32) -> Self {
        Self {
            inner,
            misses,
            reads: Mutex::new(HashMap::new()),
        }
    }
}

impl<S: SecretStore> SecretStore for MissesFirst<S> {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        {
            let mut reads = self.reads.lock().unwrap_or_else(|p| p.into_inner());
            let n = reads.entry(name.to_string()).or_insert(0);
            *n += 1;
            if *n <= self.misses {
                return Ok(None);
            }
        }
        self.inner.get(name)
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.inner.delete(name)
    }
    fn settle(&self) -> Settle {
        self.inner.settle()
    }
}

/// TEST ONLY (`EVANI_LINK_TEST_KEYSTORE_DROPS`): a key store that drops writes as
/// Windows' Credential Manager did with several programs writing at once: the first
/// `drops` writes of each secret are answered "done" and not kept. Reads and
/// deletes go straight through. It can only lose a write, never invent or change a
/// secret, so it can't make anything trusted.
#[derive(Debug)]
pub struct DropsWrites<S> {
    inner: S,
    drops: u32,
    writes: Mutex<HashMap<String, u32>>,
}

impl<S: SecretStore> DropsWrites<S> {
    pub fn new(inner: S, drops: u32) -> Self {
        Self {
            inner,
            drops,
            writes: Mutex::new(HashMap::new()),
        }
    }
}

impl<S: SecretStore> SecretStore for DropsWrites<S> {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        self.inner.get(name)
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        {
            let mut writes = self.writes.lock().unwrap_or_else(|p| p.into_inner());
            let n = writes.entry(name.to_string()).or_insert(0);
            *n += 1;
            if *n <= self.drops {
                return Ok(());
            }
        }
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.inner.delete(name)
    }
    fn settle(&self) -> Settle {
        self.inner.settle()
    }
}

/// TEST ONLY: a store whose writes are checked with the [`Settle`] given (a store
/// in memory checked as the OS key store is, with no waits).
#[derive(Debug)]
pub struct WithSettle<S>(pub S, pub Settle);

impl<S: SecretStore> SecretStore for WithSettle<S> {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        self.0.get(name)
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        self.0.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.0.delete(name)
    }
    fn settle(&self) -> Settle {
        self.1.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_differ_per_folder_and_default_is_plain() {
        let a = scope_for(Path::new("C:/tmp/a"), None);
        let b = scope_for(Path::new("C:/tmp/b"), None);
        assert_ne!(a, b);
        assert_eq!(a.len(), 16);
        assert_eq!(
            scope_for(
                Path::new("C:/x/Evani.Link"),
                Some(Path::new("C:/x/Evani.Link"))
            ),
            "default"
        );
    }

    #[test]
    fn a_secret_hidden_for_a_while_is_found_by_looking_again() {
        let store = MissesFirst::new(MemoryStore::new(), 3);
        store.set("k", b"v").unwrap();
        // Believed at once, a busy store's answer loses the secret ...
        assert_eq!(get_expected(&store, "k", &Patience::none()).unwrap(), None);
        // ... looked for again, it is there.
        assert_eq!(
            get_expected(&store, "k", &Patience::immediate(5))
                .unwrap()
                .as_deref(),
            Some(&b"v"[..])
        );
    }

    #[test]
    fn a_secret_that_stays_away_is_missing_after_the_patience() {
        let store = MissesFirst::new(MemoryStore::new(), 10);
        store.set("k", b"v").unwrap();
        assert_eq!(
            get_expected(&store, "k", &Patience::immediate(4)).unwrap(),
            None
        );
        let empty = MemoryStore::new();
        assert_eq!(
            get_expected(&empty, "k", &Patience::immediate(4)).unwrap(),
            None
        );
    }

    #[test]
    fn keychain_access_failure_does_not_repeat_the_prompt() {
        #[derive(Debug, Default)]
        struct Denied(Mutex<usize>);
        impl SecretStore for Denied {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>, StoreError> {
                *self.0.lock().unwrap() += 1;
                Err(StoreError::Unavailable("denied".into()))
            }
            fn set(&self, _: &str, _: &[u8]) -> Result<(), StoreError> {
                panic!("never replace an inaccessible key")
            }
            fn delete(&self, _: &str) -> Result<(), StoreError> {
                panic!("never delete an inaccessible key")
            }
        }
        let store = Denied::default();
        let result = get_expected(&store, "key", &Patience::immediate(10));
        assert!(matches!(result, Err(StoreError::Unavailable(_))));
        assert_eq!(
            *store.0.lock().unwrap(),
            if cfg!(target_os = "macos") { 1 } else { 11 }
        );
    }

    /// A damaged secret is never looked for again; the start patience is bounded.
    #[test]
    fn damaged_is_reported_at_once_and_the_start_patience_is_bounded() {
        #[derive(Debug)]
        struct Broken(Mutex<u32>);
        impl SecretStore for Broken {
            fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
                *self.0.lock().unwrap() += 1;
                Err(StoreError::Damaged(name.into()))
            }
            fn set(&self, _: &str, _: &[u8]) -> Result<(), StoreError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), StoreError> {
                Ok(())
            }
        }
        let b = Broken(Mutex::new(0));
        assert!(matches!(
            get_expected(&b, "k", &Patience::immediate(5)),
            Err(StoreError::Damaged(_))
        ));
        assert_eq!(*b.0.lock().unwrap(), 1, "one look");

        let p = Patience::at_start();
        let total: Duration = p.waits.iter().sum();
        assert_eq!(p.looks(), 11);
        assert!(
            total > Duration::from_secs(20) && total < Duration::from_secs(30),
            "{total:?}"
        );
    }

    #[test]
    fn memory_store_round_trips() {
        let s = MemoryStore::new();
        assert_eq!(s.get("k").unwrap(), None);
        s.set("k", b"v").unwrap();
        assert_eq!(s.get("k").unwrap().as_deref(), Some(&b"v"[..]));
        s.delete("k").unwrap();
        assert_eq!(s.get("k").unwrap(), None);
    }

    #[test]
    fn a_dropped_write_is_written_again_until_it_is_kept() {
        // Believed at once, a dropped write is lost although it said "done" ...
        let lost = MemoryStore::new();
        DropsWrites::new(lost.clone(), 1).set("k", b"v").unwrap();
        assert_eq!(lost.get("k").unwrap(), None);
        // ... checked, it is written again until it reads back every time.
        let mem = MemoryStore::new();
        let store = WithSettle(DropsWrites::new(mem.clone(), 2), Settle::immediate(3, 8));
        let kept = set_kept(&store, "k", b"v").unwrap();
        assert_eq!(
            kept,
            Kept {
                writes: 3,
                held: true
            }
        );
        assert_eq!(mem.get("k").unwrap().as_deref(), Some(&b"v"[..]));
    }

    #[test]
    fn a_store_that_never_keeps_it_is_bounded_and_said() {
        let mem = MemoryStore::new();
        let store = WithSettle(DropsWrites::new(mem.clone(), 100), Settle::immediate(3, 4));
        let kept = set_kept(&store, "k", b"v").unwrap();
        assert_eq!(
            kept,
            Kept {
                writes: 4,
                held: false
            }
        );
        assert_eq!(mem.get("k").unwrap(), None);
        // A store in memory keeps what it is given: one write, no looks.
        let plain = MemoryStore::new();
        assert_eq!(
            set_kept(&plain, "k", b"v").unwrap(),
            Kept {
                writes: 1,
                held: true
            }
        );
    }

    /// An older value shown again just after a write is the write dropped too.
    #[test]
    fn an_older_value_shown_again_is_written_over_with_the_new_one() {
        #[derive(Debug)]
        struct ShowsOld {
            mem: MemoryStore,
            stale: Mutex<u32>,
        }
        impl SecretStore for ShowsOld {
            fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
                let mut s = self.stale.lock().unwrap();
                if *s > 0 {
                    *s -= 1;
                    return Ok(Some(b"old".to_vec()));
                }
                self.mem.get(name)
            }
            fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
                self.mem.set(name, value)
            }
            fn delete(&self, name: &str) -> Result<(), StoreError> {
                self.mem.delete(name)
            }
            fn settle(&self) -> Settle {
                Settle::immediate(3, 8)
            }
        }
        let s = ShowsOld {
            mem: MemoryStore::new(),
            stale: Mutex::new(1),
        };
        let kept = set_kept(&s, "k", b"new").unwrap();
        assert_eq!(
            kept,
            Kept {
                writes: 2,
                held: true
            }
        );
        assert_eq!(s.mem.get("k").unwrap().as_deref(), Some(&b"new"[..]));
    }

    #[test]
    fn a_lost_secret_is_put_back_and_another_is_never_written_over() {
        let mem = MemoryStore::new();
        let store = WithSettle(mem.clone(), Settle::immediate(2, 4));
        store.set("k", b"v").unwrap();
        assert_eq!(ensure_kept(&store, "k", b"v").unwrap(), Ensured::Kept);
        // The store drops it: the same value goes back.
        mem.delete("k").unwrap();
        assert!(matches!(
            ensure_kept(&store, "k", b"v").unwrap(),
            Ensured::PutBack(Kept { held: true, .. })
        ));
        assert_eq!(mem.get("k").unwrap().as_deref(), Some(&b"v"[..]));
        // Another value there is left exactly as it is.
        mem.set("k", b"other").unwrap();
        assert_eq!(ensure_kept(&store, "k", b"v").unwrap(), Ensured::Differs);
        assert_eq!(mem.get("k").unwrap().as_deref(), Some(&b"other"[..]));
        // A store that can't be used is said, and nothing is written.
        #[derive(Debug)]
        struct Down;
        impl SecretStore for Down {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>, StoreError> {
                Err(StoreError::Unavailable("down".into()))
            }
            fn set(&self, _: &str, _: &[u8]) -> Result<(), StoreError> {
                panic!("nothing is written to a store that can't be read")
            }
            fn delete(&self, _: &str) -> Result<(), StoreError> {
                Ok(())
            }
        }
        assert!(ensure_kept(&Down, "k", b"v").is_err());
    }

    /// A put back stops at another value that appears meanwhile and leaves it.
    #[test]
    fn a_put_back_never_writes_over_a_value_that_appears_meanwhile() {
        #[derive(Debug)]
        struct NewKeyArrives {
            mem: MemoryStore,
            reads: Mutex<u32>,
        }
        impl SecretStore for NewKeyArrives {
            fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
                let mut r = self.reads.lock().unwrap();
                *r += 1;
                if *r == 2 {
                    // "Remove all pairings" made and wrote a new key just now.
                    self.mem.set(name, b"new")?;
                }
                self.mem.get(name)
            }
            fn set(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
                if *self.reads.lock().unwrap() >= 2 {
                    panic!("never written over the new key");
                }
                self.mem.set(name, value)
            }
            fn delete(&self, name: &str) -> Result<(), StoreError> {
                self.mem.delete(name)
            }
            fn settle(&self) -> Settle {
                Settle::immediate(3, 8)
            }
        }
        let s = NewKeyArrives {
            mem: MemoryStore::new(),
            reads: Mutex::new(0),
        };
        assert_eq!(ensure_kept(&s, "k", b"old").unwrap(), Ensured::Differs);
        assert_eq!(s.mem.get("k").unwrap().as_deref(), Some(&b"new"[..]));
    }

    /// Once closed (the agent stopped), nothing is written or deleted; reads go on.
    #[test]
    fn a_closed_store_writes_nothing_more() {
        let mem = MemoryStore::new();
        let store = Closable::new(WithSettle(mem.clone(), Settle::immediate(2, 4)));
        store.set("k", b"v").unwrap();
        {
            let _closing = store.closing();
        }
        assert!(store.is_closed());
        mem.delete("k").unwrap(); // purged after the stop
        assert!(ensure_kept(&store, "k", b"v").is_err(), "no put back");
        assert!(store.delete("k").is_err());
        assert_eq!(mem.get("k").unwrap(), None, "stays purged");
        assert_eq!(store.get("j").unwrap(), None);
    }

    /// The real key store, with its first write dropped: written again and kept.
    #[test]
    fn os_store_dropped_write_is_written_again() {
        let scope = format!("test-{}", blake3::hash(b"os_store_dropped_write").to_hex());
        let os = OsStore::new(&scope[..21]);
        let name = "selftest";
        let _ = os.delete(name);
        let store = DropsWrites::new(os.clone(), 1);
        match set_kept(&store, name, &[4, 5, 6]) {
            // At least twice (a busy store may drop the second write too).
            Ok(kept) => assert!(kept.held && kept.writes >= 2, "{kept:?}"),
            Err(StoreError::Unavailable(why)) => {
                eprintln!("key store not available here: {why}");
                return;
            }
            Err(e) => panic!("{e}"),
        }
        assert_eq!(os.get(name).unwrap().as_deref(), Some(&[4u8, 5, 6][..]));
        os.delete(name).unwrap();
    }

    /// The real key store: a throwaway scope, cleaned up afterwards.
    #[test]
    fn os_store_round_trips_and_cleans_up() {
        let scope = format!("test-{}", blake3::hash(b"os_store_round_trips").to_hex());
        let s = OsStore::new(&scope[..21]);
        let name = "selftest";
        let _ = s.delete(name);
        match s.set(name, &[1, 2, 3]) {
            Ok(()) => {}
            // A build machine without a usable key store: say so, don't fail.
            Err(StoreError::Unavailable(why)) => {
                eprintln!("key store not available here: {why}");
                return;
            }
            Err(e) => panic!("{e}"),
        }
        assert_eq!(s.get(name).unwrap().as_deref(), Some(&[1u8, 2, 3][..]));
        s.delete(name).unwrap();
        assert_eq!(s.get(name).unwrap(), None);
    }
}
