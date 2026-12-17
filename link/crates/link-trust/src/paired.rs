//! The product's list of paired computers (SPEC 2.2 step 6, 2.4, 2.5; BUILD-PLAN M2).
//!
//! A JSON file of public keys, `paired.json`, in the settings folder, sealed with a
//! keyed BLAKE3 MAC whose 32-byte key lives in the OS key store. A file changed
//! outside Evani.Link no longer matches its seal: it is refused with a plain message
//! and nothing connects, so a forged entry can never be dialled or answered.
//!
//! On first run the spike's `paired-devices.json` is imported (read only, left in
//! place), so the owner's test pairing carries over.
//!
//! The seal key of a list on disk is looked for patiently ([`Patience::at_start`]):
//! a busy Credential Manager was seen to answer "no entry" for a while, and a list
//! is never called changed because its key was slow to come. A seal that doesn't
//! match is refused at once, and a key that stays away is refused too
//! ([`PairedError::SealKeyMissing`]): fail closed either way.

use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
pub mod mac_keys;

use crate::keystore::{
    Ensured, Patience, SecretStore, StoreError, ensure_kept, get_expected, set_kept,
};
use crate::trust::{TRUST_FILE, TrustList, clean_name, fingerprint};

/// The product's paired list, inside the settings folder.
pub const PAIRED_FILE: &str = "paired.json";
/// Name of the seal key inside the key store.
pub const SEAL_KEY: &str = "paired-list-seal";
const FORMAT: u32 = 2;

/// One paired computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    /// The pinned device key, as Iroh writes it (64 hex characters).
    pub key: String,
    pub name: String,
    pub os: String,
    pub arch: String,
    /// Seconds since 1970-01-01 UTC.
    pub paired_at: u64,
    /// The account its proof named at pairing (SPEC 2.2 step 6), if known.
    #[serde(default)]
    pub account: Option<String>,
}

impl PairedDevice {
    pub fn endpoint_id(&self) -> Option<EndpointId> {
        self.key.parse().ok()
    }
    pub fn fingerprint(&self) -> String {
        self.endpoint_id()
            .map(|k| fingerprint(&k))
            .unwrap_or_else(|| "????".into())
    }
}

#[derive(Serialize, Deserialize)]
struct Sealed {
    format: u32,
    devices: Vec<PairedDevice>,
    seal: String,
}

/// Why the paired list could not be used.
#[derive(Debug, thiserror::Error)]
pub enum PairedError {
    #[error(
        "The list of paired computers was changed outside Evani.Link, so it is not trusted and \
         nothing will connect. Remove all pairings in Evani.Link and pair your computers again."
    )]
    Tampered,
    #[error(
        "The list of paired computers is damaged ({0}), so nothing will connect. Remove all \
         pairings in Evani.Link and pair your computers again."
    )]
    Damaged(String),
    #[error(
        "The list of paired computers is missing, although this computer had one, so it is \
         not trusted and nothing will connect. Remove all pairings in Evani.Link and pair your \
         computers again."
    )]
    Missing,
    /// The list is there but the key store still had no seal key for it after
    /// looking again patiently: it can't be checked, so it isn't trusted.
    #[error(
        "Evani.Link can't find the key that seals its list of paired computers in this \
         computer's key store, so the list can't be checked and nothing will connect. \
         Restart Evani.Link to look again; if this stays, remove all pairings in Evani.Link \
         and pair your computers again."
    )]
    SealKeyMissing,
    /// The key store had no device key although the list names other computers
    /// (identity [`crate::identity::KeySource::Missing`]): they wouldn't know this
    /// computer, so its pairings are refused until the key comes back or the person
    /// removes all pairings.
    #[error(
        "Evani.Link can't find this computer's own key in the key store, so the computers \
         it is paired with wouldn't know it and nothing will connect. Restart Evani.Link to \
         look again; if this stays, remove all pairings in Evani.Link and pair your \
         computers again."
    )]
    DeviceKeyMissing,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("Evani.Link can't read or write its settings folder: {0}")]
    Io(String),
    /// A save was asked for while the list on disk is refused: the file is kept
    /// exactly as it is (BUILD-PLAN M2, robustness 7). Carries the refusal's sentence.
    #[error("{0}")]
    Refused(String),
}

impl PairedError {
    /// The typed refusal code every peer gets while the list can't be trusted
    /// (BUILD-PLAN M2 robustness 7; `API.md` lists it with its sentence).
    pub const CODE: &'static str = "trust_list_unreadable";

    /// The typed code for this error: always [`PairedError::CODE`], since any
    /// failure to read or check the list means "refuse everyone".
    pub fn code(&self) -> &'static str {
        Self::CODE
    }
}

/// The paired list plus where it lives.
#[derive(Debug, Clone)]
pub struct PairedList {
    path: PathBuf,
    devices: Vec<PairedDevice>,
    /// Set when the file on disk could not be read or trusted: the list is empty
    /// in memory, every peer is refused, and [`PairedList::save`] never writes.
    refused: Option<String>,
    /// The seal key this list was checked or first sealed with, kept so a save never
    /// asks the key store again: a busy store's "no key" there would make a new key,
    /// and a list saved with it (or not saved after it) would look changed later.
    key: OnceLock<SealKey>,
}

/// A seal key in memory; never printed.
#[derive(Clone)]
struct SealKey([u8; 32]);

impl std::fmt::Debug for SealKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SealKey(..)")
    }
}

impl PairedList {
    /// Loads (or imports, or starts) the list in `config_dir`. The seal key of a list
    /// on disk is looked for patiently ([`Patience::at_start`]).
    pub fn load(config_dir: &Path, store: &dyn SecretStore) -> Result<Self, PairedError> {
        Self::load_with(config_dir, store, &Patience::at_start())
    }

    /// [`PairedList::load`] with the patience given (tests).
    pub fn load_with(
        config_dir: &Path,
        store: &dyn SecretStore,
        patience: &Patience,
    ) -> Result<Self, PairedError> {
        let path = config_dir.join(PAIRED_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The seal key is written with the first list, so a key with no
                // list means the list was lost: refuse, never start empty.
                if seal_key(store, false)?.is_some() {
                    return Err(PairedError::Missing);
                }
                let list = Self::import_spike(config_dir, path)?;
                if !list.devices.is_empty() {
                    list.save(store)?;
                }
                return Ok(list);
            }
            Err(e) => return Err(PairedError::Io(e.to_string())),
        };
        let sealed: Sealed =
            serde_json::from_str(&text).map_err(|e| PairedError::Damaged(e.to_string()))?;
        if sealed.format != FORMAT {
            return Err(PairedError::Damaged(format!(
                "format {} is not known to this version",
                sealed.format
            )));
        }
        // Only the key store's "no key", asked again patiently, is waited out; a seal
        // that doesn't match its key is refused at once.
        let key = seal_key_of(get_expected(store, SEAL_KEY, patience)?)?
            .ok_or(PairedError::SealKeyMissing)?;
        if seal(&key, &sealed.devices) != sealed.seal {
            return Err(PairedError::Tampered);
        }
        for d in &sealed.devices {
            if d.endpoint_id().is_none() {
                return Err(PairedError::Damaged(format!(
                    "{:?} is not a device key",
                    d.key
                )));
            }
        }
        Ok(Self {
            path,
            devices: sealed.devices,
            refused: None,
            key: OnceLock::from(SealKey(key)),
        })
    }

    fn import_spike(config_dir: &Path, path: PathBuf) -> Result<Self, PairedError> {
        let spike = config_dir.join(TRUST_FILE);
        let mut devices = Vec::new();
        if spike.exists() {
            let old = TrustList::load(&spike).map_err(|e| PairedError::Damaged(e.to_string()))?;
            for d in old.devices() {
                devices.push(PairedDevice {
                    key: d.key.to_string(),
                    name: d.name.clone(),
                    os: d.os.clone(),
                    arch: d.arch.clone(),
                    paired_at: d.paired_at,
                    account: None,
                });
            }
        }
        Ok(Self {
            path,
            devices,
            refused: None,
            key: OnceLock::new(),
        })
    }

    /// Writes the list and its seal (temporary file, then rename). A refused list
    /// ([`PairedList::refused`]) is never written: the file on disk stays as it is.
    pub fn save(&self, store: &dyn SecretStore) -> Result<(), PairedError> {
        if let Some(why) = &self.refused {
            return Err(PairedError::Refused(why.clone()));
        }
        let key = match self.key.get() {
            Some(k) => k.0,
            None => {
                let k = seal_key(store, true)?.ok_or(PairedError::Tampered)?;
                let _ = self.key.set(SealKey(k));
                k
            }
        };
        let sealed = Sealed {
            format: FORMAT,
            seal: seal(&key, &self.devices),
            devices: self.devices.clone(),
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| PairedError::Io(e.to_string()))?;
        }
        let text = serde_json::to_string_pretty(&sealed)
            .map_err(|e| PairedError::Io(e.to_string()))?
            + "\n";
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| PairedError::Io(e.to_string()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| PairedError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn devices(&self) -> &[PairedDevice] {
        &self.devices
    }
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }
    pub fn get(&self, key: &EndpointId) -> Option<&PairedDevice> {
        let k = key.to_string();
        self.devices.iter().find(|d| d.key == k)
    }
    pub fn contains(&self, key: &EndpointId) -> bool {
        self.get(key).is_some()
    }
    pub fn keys(&self) -> Vec<EndpointId> {
        self.devices
            .iter()
            .filter_map(|d| d.endpoint_id())
            .collect()
    }

    /// Pins a computer, or refreshes its record if it was paired before.
    pub fn pin(&mut self, mut device: PairedDevice) {
        device.name = clean_name(&device.name);
        match self.devices.iter_mut().find(|d| d.key == device.key) {
            Some(d) => *d = device,
            None => self.devices.push(device),
        }
    }

    /// Removes a computer by key. Returns it if it was there.
    pub fn unpin(&mut self, key: &EndpointId) -> Option<PairedDevice> {
        let k = key.to_string();
        let at = self.devices.iter().position(|d| d.key == k)?;
        Some(self.devices.remove(at))
    }

    /// An empty list in memory, written nowhere: what the agent uses while a
    /// refused (changed or damaged) list stays on disk untouched until the person
    /// chooses to remove all pairings ([`PairedList::reset`]).
    pub fn empty(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(PAIRED_FILE),
            devices: Vec::new(),
            refused: None,
            key: OnceLock::new(),
        }
    }

    /// The list to use when [`PairedList::load`] failed (BUILD-PLAN M2, robustness
    /// 7): empty in memory, so every peer is refused at the pin check, and it can
    /// never be saved, so the file on disk is never written over. Only
    /// [`PairedList::reset`] (the person's "Remove all pairings") replaces it.
    pub fn refused(config_dir: &Path, why: &PairedError) -> Self {
        Self {
            path: config_dir.join(PAIRED_FILE),
            devices: Vec::new(),
            refused: Some(why.to_string()),
            key: OnceLock::new(),
        }
    }

    /// The refusal sentence when this list is refused (see [`PairedList::refused`]).
    pub fn refusal(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// While the agent runs: checks the key store still has the seal key this list
    /// was checked or sealed with, and puts the same key back only if the store says
    /// it has none (it can drop an entry, [`crate::keystore::Settle`]). `None` when
    /// there is nothing to check: a refused list, or one not sealed yet. Another key
    /// there is never written over.
    pub fn ensure_seal_kept(&self, store: &dyn SecretStore) -> Option<Result<Ensured, StoreError>> {
        if self.refused.is_some() {
            return None;
        }
        let key = self.key.get()?;
        Some(ensure_kept(store, SEAL_KEY, &key.0))
    }

    /// Removes every pairing (after a damaged or tampered list, or on request).
    pub fn reset(config_dir: &Path, store: &dyn SecretStore) -> Result<Self, PairedError> {
        let list = Self {
            path: config_dir.join(PAIRED_FILE),
            devices: Vec::new(),
            refused: None,
            key: OnceLock::new(),
        };
        list.save(store)?;
        Ok(list)
    }
}

/// Whether a paired list file's bytes name any computer. Bytes that can't be
/// understood count as yes (they may still be someone's pairings): the device key
/// is then never replaced on a "no key" answer ([`crate::identity`]).
pub(crate) fn names_any_device(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Sealed>(bytes).map_or(true, |s| !s.devices.is_empty())
}

fn seal_key_of(value: Option<Vec<u8>>) -> Result<Option<[u8; 32]>, PairedError> {
    value
        .map(|v| {
            <[u8; 32]>::try_from(v.as_slice())
                .map_err(|_| PairedError::Damaged("the seal key is the wrong size".into()))
        })
        .transpose()
}

fn seal_key(store: &dyn SecretStore, create: bool) -> Result<Option<[u8; 32]>, PairedError> {
    if let Some(arr) = seal_key_of(store.get(SEAL_KEY)?)? {
        return Ok(Some(arr));
    }
    if !create {
        return Ok(None);
    }
    let mut k = [0u8; 32];
    getrandom::fill(&mut k).map_err(|e| PairedError::Io(e.to_string()))?;
    set_kept(store, SEAL_KEY, &k)?;
    Ok(Some(k))
}

fn seal(key: &[u8; 32], devices: &[PairedDevice]) -> String {
    let bytes = serde_json::to_vec(devices).unwrap_or_default();
    blake3::keyed_hash(key, &bytes).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keystore::MemoryStore;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir()
            .join("evani-link-unit-paired")
            .join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn device(seed: u8, name: &str) -> PairedDevice {
        PairedDevice {
            key: iroh::SecretKey::from_bytes(&[seed; 32])
                .public()
                .to_string(),
            name: name.into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            paired_at: 1_763_200_000,
            account: None,
        }
    }

    #[test]
    fn round_trips_with_its_seal() {
        let d = dir("roundtrip");
        let store = MemoryStore::new();
        let mut list = PairedList::load(&d, &store).unwrap();
        assert!(list.is_empty());
        list.pin(device(1, "Omen 16"));
        list.save(&store).unwrap();
        let back = PairedList::load(&d, &store).unwrap();
        assert_eq!(back.devices(), list.devices());
    }

    /// BUILD-PLAN M2 check 4: a hand-edited file gives a plain message, and a forged
    /// entry is never accepted.
    #[test]
    fn hand_edited_file_is_refused_in_plain_words() {
        let d = dir("tampered");
        let store = MemoryStore::new();
        let mut list = PairedList::load(&d, &store).unwrap();
        list.pin(device(1, "Omen 16"));
        list.save(&store).unwrap();

        let path = d.join(PAIRED_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        let forged = text.replace(
            &device(1, "x").key,
            &iroh::SecretKey::from_bytes(&[9; 32]).public().to_string(),
        );
        std::fs::write(&path, forged).unwrap();
        let err = PairedList::load(&d, &store).unwrap_err();
        assert!(matches!(err, PairedError::Tampered), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("changed outside Evani.Link"), "{msg}");
        assert!(msg.contains("nothing will connect"), "{msg}");
    }

    /// A list whose seal key stays away, even after looking again, is not trusted
    /// (fail closed), and is kept as it is.
    #[test]
    fn a_list_without_its_seal_key_is_not_trusted() {
        let (d, _store, bytes) = saved("nokey");
        let other = MemoryStore::new();
        let err = PairedList::load_with(&d, &other, &Patience::immediate(3)).unwrap_err();
        assert!(matches!(err, PairedError::SealKeyMissing), "{err}");
        assert!(err.to_string().contains("Restart Evani.Link to look again"));
        assert_refused_and_untouched(&d, &other, err, Some(&bytes));
    }

    /// The 0.6.5 clipboard runs: a busy key store answered "no entry" for the seal
    /// key at a restart, and the list was called "changed outside Evani.Link".
    /// Looked for again, the key is there and the list is trusted.
    #[test]
    fn a_busy_key_store_at_restart_keeps_the_list_trusted() {
        let (d, store, bytes) = saved("busy");
        let busy = crate::keystore::MissesFirst::new(store.clone(), 3);
        let once = PairedList::load_with(&d, &busy, &Patience::none()).unwrap_err();
        assert!(
            matches!(once, PairedError::SealKeyMissing),
            "one look only: {once}"
        );
        let busy = crate::keystore::MissesFirst::new(store.clone(), 3);
        let list = PairedList::load_with(&d, &busy, &Patience::immediate(5)).unwrap();
        assert_eq!(list.devices().len(), 1);
        assert!(list.refusal().is_none());
        assert_eq!(std::fs::read(d.join(PAIRED_FILE)).unwrap(), bytes);
    }

    /// Real outside changes are still refused at once on a busy PC: a forged entry
    /// and a bad seal never pass because the key came late.
    #[test]
    fn a_busy_key_store_never_lets_an_edited_list_through() {
        let (d, store, bytes) = saved("busy-forged");
        let text = String::from_utf8(bytes).unwrap();
        let forged = text.replace(&device(1, "x").key, &device(9, "x").key);
        std::fs::write(d.join(PAIRED_FILE), &forged).unwrap();
        let busy = crate::keystore::MissesFirst::new(store.clone(), 3);
        let err = PairedList::load_with(&d, &busy, &Patience::immediate(5)).unwrap_err();
        assert!(matches!(err, PairedError::Tampered), "{err}");
        assert_refused_and_untouched(&d, &store, err, Some(forged.as_bytes()));
    }

    /// A save never asks the key store again: a busy store's "no key" there used to
    /// make a new seal key, which a list saved (or not saved) after it no longer
    /// matched.
    #[test]
    fn a_save_on_a_busy_pc_keeps_the_seal_key() {
        let (d, store, _) = saved("busy-save");
        let key_before = store.get(SEAL_KEY).unwrap();
        let mut list = PairedList::load(&d, &store).unwrap();
        list.pin(device(2, "Laptop"));
        let busy = crate::keystore::MissesFirst::new(store.clone(), 100);
        list.save(&busy).unwrap();
        assert_eq!(
            store.get(SEAL_KEY).unwrap(),
            key_before,
            "the same seal key"
        );
        assert_eq!(PairedList::load(&d, &store).unwrap().devices().len(), 2);
        assert!(!format!("{list:?}").contains(&format!("{:?}", key_before.unwrap())));
    }

    /// The 0.6.5 runs: Credential Manager said "done" to a new seal key and then
    /// dropped it, so the next start called the list "changed". The key is written
    /// again until it stays, and the next start trusts the list.
    #[test]
    fn a_dropped_seal_key_write_is_written_again() {
        use crate::keystore::{DropsWrites, Settle, WithSettle};
        let d = dir("dropped-seal");
        let mem = MemoryStore::new();
        let store = WithSettle(DropsWrites::new(mem.clone(), 2), Settle::immediate(3, 8));
        let mut list = PairedList::load(&d, &store).unwrap();
        list.pin(device(1, "Omen 16"));
        list.save(&store).unwrap();
        let next = PairedList::load_with(&d, &mem, &Patience::immediate(3)).unwrap();
        assert_eq!(next.devices().len(), 1);
    }

    /// While the agent runs, a seal key the store lost is put back (the same key);
    /// another key there is never written over; a refused list checks nothing.
    #[test]
    fn ensure_seal_kept_puts_back_only_the_same_key() {
        use crate::keystore::{Ensured, Settle, WithSettle};
        let (d, mem, bytes) = saved("ensure-seal");
        let store = WithSettle(mem.clone(), Settle::immediate(2, 4));
        let list = PairedList::load(&d, &store).unwrap();
        let key = mem.get(SEAL_KEY).unwrap();
        assert_eq!(
            list.ensure_seal_kept(&store).unwrap().unwrap(),
            Ensured::Kept
        );
        mem.delete(SEAL_KEY).unwrap();
        assert!(matches!(
            list.ensure_seal_kept(&store).unwrap().unwrap(),
            Ensured::PutBack(_)
        ));
        assert_eq!(mem.get(SEAL_KEY).unwrap(), key);
        assert_eq!(
            PairedList::load(&d, &mem).unwrap().devices().len(),
            1,
            "trusted again"
        );
        mem.set(SEAL_KEY, &[3; 32]).unwrap();
        assert_eq!(
            list.ensure_seal_kept(&store).unwrap().unwrap(),
            Ensured::Differs
        );
        assert_eq!(
            mem.get(SEAL_KEY).unwrap(),
            Some(vec![3; 32]),
            "left as it is"
        );
        let refused = PairedList::refused(&d, &PairedError::Tampered);
        assert!(refused.ensure_seal_kept(&store).is_none());
        assert!(PairedList::empty(&d).ensure_seal_kept(&store).is_none());
        assert_eq!(std::fs::read(d.join(PAIRED_FILE)).unwrap(), bytes);
    }

    /// A saved one-computer list, its file's bytes, and its store.
    fn saved(name: &str) -> (PathBuf, MemoryStore, Vec<u8>) {
        let d = dir(name);
        let store = MemoryStore::new();
        let mut list = PairedList::load(&d, &store).unwrap();
        list.pin(device(1, "Omen 16"));
        list.save(&store).unwrap();
        let bytes = std::fs::read(d.join(PAIRED_FILE)).unwrap();
        (d, store, bytes)
    }

    /// What the agent does after a failed load: a refused list that refuses every
    /// peer, can't be saved, and leaves the file byte-identical.
    fn assert_refused_and_untouched(
        d: &Path,
        store: &MemoryStore,
        err: PairedError,
        before: Option<&[u8]>,
    ) {
        assert_eq!(err.code(), "trust_list_unreadable");
        let msg = err.to_string();
        assert!(
            msg.contains("nothing will connect") || msg.contains("can't read"),
            "{msg}"
        );
        let mut list = PairedList::refused(d, &err);
        assert!(list.is_empty(), "every peer is refused");
        assert_eq!(list.refusal(), Some(msg.as_str()));
        list.pin(device(2, "New"));
        let saved = list.save(store).unwrap_err();
        assert!(
            matches!(saved, PairedError::Refused(ref s) if *s == msg),
            "{saved}"
        );
        assert_eq!(std::fs::read(d.join(PAIRED_FILE)).ok().as_deref(), before);
    }

    /// BUILD-PLAN M2 check 14 (robustness 7): cut short.
    #[test]
    fn m2_check14_a_list_cut_short_is_refused_and_kept() {
        let (d, store, bytes) = saved("cut");
        std::fs::write(d.join(PAIRED_FILE), &bytes[..bytes.len() / 2]).unwrap();
        let cut = std::fs::read(d.join(PAIRED_FILE)).unwrap();
        let err = PairedList::load(&d, &store).unwrap_err();
        assert!(matches!(err, PairedError::Damaged(_)), "{err}");
        assert_refused_and_untouched(&d, &store, err, Some(&cut));
    }

    /// BUILD-PLAN M2 check 14: bad MAC (the seal doesn't match).
    #[test]
    fn m2_check14_a_list_with_a_bad_seal_is_refused_and_kept() {
        let (d, store, bytes) = saved("badmac");
        let text = String::from_utf8(bytes).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let seal = v["seal"].as_str().unwrap().to_string();
        let flipped = format!(
            "{}{}",
            if seal.starts_with('0') { "1" } else { "0" },
            &seal[1..]
        );
        let bad = text.replace(&seal, &flipped);
        std::fs::write(d.join(PAIRED_FILE), &bad).unwrap();
        let err = PairedList::load(&d, &store).unwrap_err();
        assert!(matches!(err, PairedError::Tampered), "{err}");
        assert_refused_and_untouched(&d, &store, err, Some(bad.as_bytes()));
    }

    /// BUILD-PLAN M2 check 14: missing while the key store says one was written.
    #[test]
    fn m2_check14_a_missing_list_with_its_seal_key_present_is_refused() {
        let (d, store, _) = saved("missing");
        std::fs::remove_file(d.join(PAIRED_FILE)).unwrap();
        let err = PairedList::load(&d, &store).unwrap_err();
        assert!(matches!(err, PairedError::Missing), "{err}");
        assert!(err.to_string().contains("missing"));
        assert_refused_and_untouched(&d, &store, err, None);
    }

    /// BUILD-PLAN M2 check 14: a first run (no file, no key-store marker) starts
    /// empty, and "Remove all pairings" (reset) replaces a refused list.
    #[test]
    fn m2_check14_first_run_starts_empty_and_reset_recovers() {
        let d = dir("first");
        let store = MemoryStore::new();
        let list = PairedList::load(&d, &store).unwrap();
        assert!(list.is_empty());
        assert!(list.refusal().is_none());

        let (d, store, _) = saved("reset");
        std::fs::write(d.join(PAIRED_FILE), "{").unwrap();
        assert!(PairedList::load(&d, &store).is_err());
        let mut list = PairedList::reset(&d, &store).unwrap();
        list.pin(device(3, "Again"));
        list.save(&store).unwrap();
        assert_eq!(PairedList::load(&d, &store).unwrap().devices().len(), 1);
    }

    /// BUILD-PLAN M2 check 14: locked by another program (Windows share mode 0).
    #[cfg(windows)]
    #[test]
    fn m2_check14_a_locked_list_is_refused_and_kept() {
        use std::os::windows::fs::OpenOptionsExt;
        let (d, store, bytes) = saved("locked");
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(d.join(PAIRED_FILE))
            .unwrap();
        let err = PairedList::load(&d, &store).unwrap_err();
        assert!(matches!(err, PairedError::Io(_)), "{err}");
        let mut list = PairedList::refused(&d, &err);
        list.pin(device(2, "New"));
        assert!(matches!(list.save(&store), Err(PairedError::Refused(_))));
        drop(lock);
        assert_eq!(std::fs::read(d.join(PAIRED_FILE)).unwrap(), bytes);
    }

    /// BUILD-PLAN M2 check 14: permission denied (Unix; skipped as root, which
    /// can read anything).
    #[cfg(unix)]
    #[test]
    fn m2_check14_an_unreadable_list_is_refused_and_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (d, store, bytes) = saved("denied");
        let p = d.join(PAIRED_FILE);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&p).is_ok() {
            return; // running as root
        }
        let err = PairedList::load(&d, &store).unwrap_err();
        assert!(matches!(err, PairedError::Io(_)), "{err}");
        let mut list = PairedList::refused(&d, &err);
        list.pin(device(2, "New"));
        assert!(matches!(list.save(&store), Err(PairedError::Refused(_))));
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
    }

    #[test]
    fn imports_the_spike_list_and_leaves_it_in_place() {
        let d = dir("import");
        let mut old = TrustList::new();
        old.pin(crate::trust::TrustedDevice {
            key: iroh::SecretKey::from_bytes(&[3; 32]).public(),
            name: "Omen 16".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            paired_at: 5,
        });
        old.save(&d.join(TRUST_FILE)).unwrap();
        let before = std::fs::read(d.join(TRUST_FILE)).unwrap();

        let store = MemoryStore::new();
        let list = PairedList::load(&d, &store).unwrap();
        assert_eq!(list.devices().len(), 1);
        assert_eq!(list.devices()[0].name, "Omen 16");
        assert_eq!(std::fs::read(d.join(TRUST_FILE)).unwrap(), before);
        assert!(d.join(PAIRED_FILE).exists());
        // Unpinning in the product does not touch the spike's file.
        let mut list = PairedList::load(&d, &store).unwrap();
        let k = list.keys()[0];
        assert!(list.unpin(&k).is_some());
        list.save(&store).unwrap();
        assert_eq!(std::fs::read(d.join(TRUST_FILE)).unwrap(), before);
        assert!(PairedList::load(&d, &store).unwrap().is_empty());
    }
}
