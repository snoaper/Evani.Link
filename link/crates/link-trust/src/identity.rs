//! This computer's device key, kept in the OS key store (SPEC 2.1, 7.2;
//! BUILD-PLAN M2 and 3.2 "Data folder").
//!
//! On first run the key the spike kept in `device.key` is imported, so the owner's
//! test pairing carries over, and the file is left exactly where it was (M14 offers
//! to delete it). From then on the key lives only in the key store: no new key file
//! is ever written.
//!
//! A computer with pairings depends on its key: the other computers know it by it.
//! So when the key store has no key although the paired list names a computer, it
//! is asked again patiently ([`Patience::at_start`]: a busy Credential Manager was
//! seen to answer "no entry" for a while), and if the key still isn't there a key
//! is made for this run only and never written over the missing one
//! ([`KeySource::Missing`]).
//!
//! The key store can also drop a key just after it was written (Credential Manager
//! with several programs writing at once, [`crate::keystore::Settle`]): a key is
//! written with [`set_kept`], which writes it again until it stays, and the running
//! agent checks it is still there with [`ensure`] and puts the same key back if the
//! store lost it.

use std::path::Path;

use iroh::SecretKey;

use crate::keystore::{
    Ensured, Patience, SecretStore, StoreError, ensure_kept, get_expected, set_kept,
};

/// Name of the device key inside the key store.
pub const DEVICE_KEY: &str = "device-key";

/// How the device key was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// Already in the key store.
    KeyStore,
    /// Imported from the spike's `device.key` (left in place).
    ImportedFromSpike,
    /// Made now, at first run.
    New,
    /// The key store had no key, although this computer's paired list names other
    /// computers that know it by its key, and it still had none after looking again
    /// patiently. This key is for this run only and is **not** saved: the missing
    /// key is never written over (it may come back at the next start). The agent
    /// refuses its pairings meanwhile; "Remove all pairings" keeps this key
    /// ([`keep`]).
    Missing,
}

/// This computer's identity.
#[derive(Debug, Clone)]
pub struct Identity {
    pub secret: SecretKey,
    pub source: KeySource,
}

impl Identity {
    pub fn public(&self) -> iroh::EndpointId {
        self.secret.public()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(
        "This computer's Evani.Link key in the key store is damaged. Remove the \"Evani.Link\" \
         entries from the key store and pair your computers again."
    )]
    Damaged,
    #[error("The old key file {0} could not be read: {1}")]
    SpikeFile(String, String),
}

/// Reads the device key from the key store; imports the spike's key file if the
/// store has none; otherwise makes a new key. Never writes a key file. When the
/// paired list names a computer, the store is asked again patiently before its
/// "no key" is believed, and a key it still doesn't have is not replaced
/// ([`KeySource::Missing`]).
pub fn load_or_create(
    config_dir: &Path,
    store: &dyn SecretStore,
) -> Result<Identity, IdentityError> {
    load_or_create_with(config_dir, store, &Patience::at_start())
}

/// [`load_or_create`] with the patience given (tests).
pub fn load_or_create_with(
    config_dir: &Path,
    store: &dyn SecretStore,
    patience: &Patience,
) -> Result<Identity, IdentityError> {
    let paired = has_pairings(config_dir);
    let none = Patience::none();
    let patience = if paired { patience } else { &none };
    if let Some(bytes) = get_expected(store, DEVICE_KEY, patience)? {
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| IdentityError::Damaged)?;
        return Ok(Identity {
            secret: SecretKey::from_bytes(&arr),
            source: KeySource::KeyStore,
        });
    }
    let spike_file = config_dir.join(crate::trust::KEY_FILE);
    if spike_file.exists() {
        let text = std::fs::read_to_string(&spike_file).map_err(|e| {
            IdentityError::SpikeFile(spike_file.display().to_string(), e.to_string())
        })?;
        let secret = text.trim().parse::<SecretKey>().map_err(|e| {
            IdentityError::SpikeFile(spike_file.display().to_string(), e.to_string())
        })?;
        set_kept(store, DEVICE_KEY, &secret.to_bytes())?;
        return Ok(Identity {
            secret,
            source: KeySource::ImportedFromSpike,
        });
    }
    let secret = SecretKey::generate();
    if paired {
        return Ok(Identity {
            secret,
            source: KeySource::Missing,
        });
    }
    set_kept(store, DEVICE_KEY, &secret.to_bytes())?;
    Ok(Identity {
        secret,
        source: KeySource::New,
    })
}

/// Whether the paired list in `config_dir` names any computer. A list that can't be
/// read or understood counts as yes: it may still be someone's pairings.
fn has_pairings(config_dir: &Path) -> bool {
    match std::fs::read(config_dir.join(crate::paired::PAIRED_FILE)) {
        Ok(bytes) => crate::paired::names_any_device(&bytes),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Saves `secret` as this computer's key from now on: after "Remove all pairings"
/// when the key was [`KeySource::Missing`] (no pairing depends on the old key any
/// more).
pub fn keep(store: &dyn SecretStore, secret: &SecretKey) -> Result<(), StoreError> {
    set_kept(store, DEVICE_KEY, &secret.to_bytes()).map(|_| ())
}

/// While the agent runs: checks the key store still has `secret`, this computer's
/// key from the store (or made and kept here), and puts the same key back only if
/// the store says it has none. Never for a key made for this run only
/// ([`KeySource::Missing`]: the caller passes only a kept key), and never over
/// another key.
pub fn ensure(store: &dyn SecretStore, secret: &SecretKey) -> Result<Ensured, StoreError> {
    ensure_kept(store, DEVICE_KEY, &secret.to_bytes())
}

/// Removes the device key from the key store ("Also delete my pairings and
/// settings" when uninstalling).
pub fn forget(store: &dyn SecretStore) -> Result<(), StoreError> {
    store.delete(DEVICE_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keystore::MemoryStore;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir()
            .join("evani-link-unit-identity")
            .join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn files_in(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// BUILD-PLAN M2 check 4 (first half): no new key file; the key survives a restart.
    #[test]
    fn new_key_goes_to_the_store_and_no_file_is_written() {
        let d = dir("new");
        let store = MemoryStore::new();
        let a = load_or_create(&d, &store).unwrap();
        assert_eq!(a.source, KeySource::New);
        assert!(files_in(&d).is_empty(), "no key file: {:?}", files_in(&d));
        let b = load_or_create(&d, &store).unwrap();
        assert_eq!(b.source, KeySource::KeyStore);
        assert_eq!(a.public(), b.public(), "the key survives a restart");
    }

    /// BUILD-PLAN M2 check 4: the spike's device.key is imported and left in place.
    #[test]
    fn spike_key_is_imported_and_left_in_place() {
        let d = dir("import");
        let spike = SecretKey::from_bytes(&[42u8; 32]);
        let hex: String = spike
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let file = d.join(crate::trust::KEY_FILE);
        std::fs::write(&file, format!("{hex}\n")).unwrap();
        let before = std::fs::read(&file).unwrap();

        let store = MemoryStore::new();
        let id = load_or_create(&d, &store).unwrap();
        assert_eq!(id.source, KeySource::ImportedFromSpike);
        assert_eq!(id.public(), spike.public());
        assert_eq!(
            std::fs::read(&file).unwrap(),
            before,
            "left exactly as it was"
        );
        assert_eq!(files_in(&d), vec![crate::trust::KEY_FILE.to_string()]);
        // Next start reads the store, not the file.
        let again = load_or_create(&d, &store).unwrap();
        assert_eq!(again.source, KeySource::KeyStore);
        assert_eq!(again.public(), spike.public());
    }

    /// A paired list naming one computer, sealed with `store`'s seal key.
    fn paired_with_one(d: &Path, store: &MemoryStore) {
        let mut list = crate::paired::PairedList::load(d, store).unwrap();
        list.pin(crate::paired::PairedDevice {
            key: SecretKey::from_bytes(&[7; 32]).public().to_string(),
            name: "Omen".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            paired_at: 1,
            account: None,
        });
        list.save(store).unwrap();
    }

    /// The 0.6.5 clipboard runs: a busy key store answered "no entry" at a restart
    /// and the computer made itself a new key, so its partner refused it. Looked for
    /// again, the key is there and kept.
    #[test]
    fn a_busy_key_store_at_restart_keeps_the_key() {
        let d = dir("busy");
        let store = MemoryStore::new();
        let first = load_or_create(&d, &store).unwrap();
        paired_with_one(&d, &store);
        let busy = crate::keystore::MissesFirst::new(store.clone(), 3);
        let again = load_or_create_with(&d, &busy, &Patience::immediate(5)).unwrap();
        assert_eq!(again.source, KeySource::KeyStore);
        assert_eq!(again.public(), first.public(), "the same key");
    }

    /// A key that stays away while pairings depend on it is never written over: a
    /// key for this run only, and the store left as it was.
    #[test]
    fn a_missing_key_with_pairings_is_never_replaced() {
        let d = dir("missing");
        let store = MemoryStore::new();
        load_or_create(&d, &store).unwrap();
        paired_with_one(&d, &store);
        let busy = crate::keystore::MissesFirst::new(store.clone(), 100);
        let id = load_or_create_with(&d, &busy, &Patience::immediate(3)).unwrap();
        assert_eq!(id.source, KeySource::Missing);
        let kept = store.get(DEVICE_KEY).unwrap().unwrap();
        assert_ne!(
            kept,
            id.secret.to_bytes().to_vec(),
            "the stored key is untouched"
        );
        assert!(files_in(&d).iter().all(|f| f != crate::trust::KEY_FILE));

        // "Remove all pairings" keeps this run's key from then on.
        keep(&store, &id.secret).unwrap();
        let next = load_or_create(&d, &store).unwrap();
        assert_eq!(next.public(), id.public());
    }

    /// With no pairing depending on it (none yet, or all removed), a first look
    /// that finds nothing makes and keeps a key at once, as before.
    #[test]
    fn without_pairings_a_new_key_is_made_at_once() {
        let d = dir("nopairs");
        let store = MemoryStore::new();
        crate::paired::PairedList::reset(&d, &store).unwrap();
        let id = load_or_create(&d, &store).unwrap();
        assert_eq!(id.source, KeySource::New);
        assert_eq!(
            store.get(DEVICE_KEY).unwrap(),
            Some(id.secret.to_bytes().to_vec())
        );
    }

    /// The 0.6.5 runs again: Credential Manager said "done" to the new key and then
    /// dropped it, so the next start had no key although pairings depended on it.
    /// The key is written again until it stays, so the next start finds it.
    #[test]
    fn a_dropped_new_key_is_written_again_and_found_at_the_next_start() {
        use crate::keystore::{DropsWrites, Settle, WithSettle};
        let d = dir("dropped");
        let mem = MemoryStore::new();
        let store = WithSettle(DropsWrites::new(mem.clone(), 1), Settle::immediate(3, 8));
        let first = load_or_create(&d, &store).unwrap();
        assert_eq!(first.source, KeySource::New);
        paired_with_one(&d, &mem);
        let next = load_or_create_with(&d, &mem, &Patience::immediate(3)).unwrap();
        assert_eq!(next.source, KeySource::KeyStore);
        assert_eq!(next.public(), first.public(), "the same key");
    }

    /// While the agent runs, a key the store lost is put back (the same key), and a
    /// different key there is never written over.
    #[test]
    fn ensure_puts_back_only_the_same_key() {
        use crate::keystore::{Ensured, Settle, WithSettle};
        let d = dir("ensure");
        let mem = MemoryStore::new();
        let store = WithSettle(mem.clone(), Settle::immediate(2, 4));
        let id = load_or_create(&d, &store).unwrap();
        assert_eq!(ensure(&store, &id.secret).unwrap(), Ensured::Kept);
        mem.delete(DEVICE_KEY).unwrap();
        assert!(matches!(
            ensure(&store, &id.secret).unwrap(),
            Ensured::PutBack(_)
        ));
        assert_eq!(
            mem.get(DEVICE_KEY).unwrap(),
            Some(id.secret.to_bytes().to_vec())
        );
        let other = SecretKey::from_bytes(&[9; 32]);
        mem.set(DEVICE_KEY, &other.to_bytes()).unwrap();
        assert_eq!(ensure(&store, &id.secret).unwrap(), Ensured::Differs);
        assert_eq!(
            mem.get(DEVICE_KEY).unwrap(),
            Some(other.to_bytes().to_vec()),
            "left as it is"
        );
    }

    #[test]
    fn damaged_store_entry_is_reported() {
        let d = dir("damaged");
        let store = MemoryStore::new();
        store.set(DEVICE_KEY, b"short").unwrap();
        let err = load_or_create(&d, &store).unwrap_err();
        assert!(matches!(err, IdentityError::Damaged), "{err}");
    }
}
