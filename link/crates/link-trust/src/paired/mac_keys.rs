//! Optional single-item startup for the default Mac installation. Evani still
//! generates and validates two independent keys. Only their storage changes.
//! Both old entries are left untouched for rollback. There is no password UI
//! here and no change to Keychain access controls or interaction settings.

use super::{PairedList, SEAL_KEY};
use crate::{
    identity::{DEVICE_KEY, Identity, KeySource},
    keystore::{OsStore, SERVICE, SecretStore, Settle, StoreError},
};
use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
use std::path::Path;
use zeroize::Zeroizing;

const ACCOUNT: &str = "connection-keys-v1";
const HEADER: &[u8; 8] = b"ELKEYS01";
const MARKER: &str = "keychain-v1.enabled";

/// This snapshot cannot be printed, persisted as a file, or replaced under a
/// running agent. The in-memory copy is cleared when dropped.
pub struct Combined(Zeroizing<Vec<u8>>);

impl std::fmt::Debug for Combined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Combined(<redacted>)")
    }
}

impl SecretStore for Combined {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match name {
            DEVICE_KEY => Ok(Some(self.0[8..40].to_vec())),
            SEAL_KEY => Ok(Some(self.0[40..72].to_vec())),
            _ => Err(StoreError::Damaged(ACCOUNT.into())),
        }
    }
    fn set(&self, _: &str, _: &[u8]) -> Result<(), StoreError> {
        Err(StoreError::Unavailable(
            "Connection keys must not be overwritten.".into(),
        ))
    }
    fn delete(&self, _: &str) -> Result<(), StoreError> {
        Err(StoreError::Unavailable(
            "Use the explicit settings purge to remove these keys.".into(),
        ))
    }
    fn settle(&self) -> Settle {
        Settle::none()
    }
}

/// Never fall back to a second prompt on cancellation, denial or a damaged
/// item. A non-secret marker also prevents older entries from silently taking
/// over if the user later removes the combined item.
fn read(store: &dyn SecretStore, expected: bool) -> Result<Option<Combined>, StoreError> {
    let Some(bytes) = store.get(ACCOUNT)? else {
        return if expected {
            Err(StoreError::Damaged(ACCOUNT.into()))
        } else {
            Ok(None)
        };
    };
    let bytes = Zeroizing::new(bytes);
    if bytes.len() != 72 || !bytes.starts_with(HEADER) {
        return Err(StoreError::Damaged(ACCOUNT.into()));
    }
    Ok(Some(Combined(bytes)))
}

fn unavailable(e: impl std::fmt::Display) -> StoreError {
    StoreError::Unavailable(e.to_string())
}

fn mark(dir: &Path) -> Result<(), StoreError> {
    match std::fs::File::create_new(dir.join(MARKER)) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(unavailable(e)),
    }
}

pub fn open(dir: &Path) -> Result<Option<Combined>, StoreError> {
    let store = OsStore::for_config_dir(dir);
    if store.scope() != "default" {
        return Ok(None);
    }
    let expected = dir.join(MARKER).try_exists().map_err(unavailable)?;
    let snapshot = read(&store, expected)?;
    if snapshot.is_some() && !expected {
        mark(dir)?;
    }
    Ok(snapshot)
}

fn pack(identity: &Identity, peers: &PairedList) -> Result<Zeroizing<Vec<u8>>, StoreError> {
    if identity.source == KeySource::Missing
        || peers.refusal().is_some()
        || peers.devices().is_empty()
    {
        return Err(StoreError::Unavailable(
            "Pair a computer and verify its saved connection first.".into(),
        ));
    }
    let seal = peers
        .key
        .get()
        .ok_or_else(|| StoreError::Damaged(SEAL_KEY.into()))?;
    let mut record = Zeroizing::new(Vec::with_capacity(72));
    record.extend_from_slice(HEADER);
    let device = Zeroizing::new(identity.secret.to_bytes());
    record.extend_from_slice(&*device);
    record.extend_from_slice(&seal.0);
    Ok(record)
}

/// Called only by the explicit “Use one Keychain item” command. Use the same
/// user-domain Keychain as keyring. Add-only is deliberate. No update, delete,
/// re-read, export or access-control-list change occurs during conversion.
pub fn combine(dir: &Path, identity: &Identity, peers: &PairedList) -> Result<(), StoreError> {
    let store = OsStore::for_config_dir(dir);
    if store.scope() != "default" || peers.path() != dir.join(super::PAIRED_FILE) {
        return Err(StoreError::Unavailable(
            "Use the standard Mac installation.".into(),
        ));
    }
    let bytes = pack(identity, peers)?;
    let chain = SecKeychain::default_for_domain(SecPreferencesDomain::User).map_err(unavailable)?;
    chain
        .add_generic_password(SERVICE, &format!("{}/{ACCOUNT}", store.scope()), &bytes)
        .map_err(unavailable)?;
    mark(dir)
}

/// Only for the existing explicit uninstall-with-purge path.
pub fn purge(dir: &Path) -> Result<(), StoreError> {
    let store = OsStore::for_config_dir(dir);
    if store.scope() != "default" {
        return Ok(());
    }
    store.delete(ACCOUNT)?;
    match std::fs::remove_file(dir.join(MARKER)) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(unavailable(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{keystore::MemoryStore, paired::PairedDevice};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct Counting {
        attempts: AtomicUsize,
        inner: MemoryStore,
        denied: bool,
    }
    impl SecretStore for Counting {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            if self.denied {
                return Err(StoreError::Unavailable("cancelled".into()));
            }
            self.inner.get(name)
        }
        fn set(&self, _: &str, _: &[u8]) -> Result<(), StoreError> {
            panic!("unexpected write")
        }
        fn delete(&self, _: &str) -> Result<(), StoreError> {
            panic!("unexpected delete")
        }
    }

    #[test]
    fn one_read_opens_the_same_identity_and_verified_pairing_and_preserves_legacy_keys() {
        let path = std::env::temp_dir().join(format!(
            "evani-mac-test-{}",
            iroh::SecretKey::generate().public()
        ));
        std::fs::create_dir(&path).unwrap();
        let db = Counting::default();
        let identity = crate::identity::load_or_create(&path, &db.inner).unwrap();
        let mut list = PairedList::load(&path, &db.inner).unwrap();
        assert!(pack(&identity, &list).is_err());
        list.pin(PairedDevice {
            key: iroh::SecretKey::generate().public().to_string(),
            name: "Other".into(),
            os: "macos".into(),
            arch: "arm64".into(),
            paired_at: 42,
            account: None,
        });
        list.save(&db.inner).unwrap();
        let before = std::fs::read(list.path()).unwrap();
        db.inner
            .set(ACCOUNT, &pack(&identity, &list).unwrap())
            .unwrap();
        let snapshot = read(&db, true).unwrap().unwrap();
        let restored = crate::identity::load_or_create(&path, &snapshot).unwrap();
        assert_eq!(identity.public(), restored.public());
        let peers = PairedList::load(&path, &snapshot).unwrap();
        assert_eq!(list.keys(), peers.keys());
        assert_eq!(db.attempts.load(Ordering::Relaxed), 1);
        assert_eq!(format!("{snapshot:?}"), "Combined(<redacted>)");
        assert!(snapshot.set(DEVICE_KEY, &[0; 32]).is_err());
        assert!(snapshot.delete(SEAL_KEY).is_err());
        assert_eq!(
            PairedList::load(&path, &db.inner).unwrap().keys(),
            list.keys()
        );
        assert_eq!(before, std::fs::read(list.path()).unwrap());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn no_second_request_or_legacy_fallback_on_denial_damage_or_missing_item() {
        let denied = Counting {
            denied: true,
            ..Default::default()
        };
        assert!(read(&denied, false).is_err());
        assert_eq!(denied.attempts.load(Ordering::Relaxed), 1);
        let db = Counting::default();
        assert!(read(&db, false).unwrap().is_none());
        assert!(read(&db, true).is_err());
        for malformed in [vec![0; 72], HEADER.to_vec(), vec![0; 73]] {
            db.inner.set(ACCOUNT, &malformed).unwrap();
            assert!(read(&db, false).is_err());
        }
        assert_eq!(db.attempts.load(Ordering::Relaxed), 5);
    }
}
