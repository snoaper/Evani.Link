//! The content-addressed cache (SPEC 6.4 "Cache"; BUILD-PLAN M6 "Cache"), so the
//! same large input is not sent twice.
//!
//! Files are kept under their whole-file BLAKE3 in `<dir>/blobs/<64 hex>`, with an
//! index (`<dir>/index.json`) of sizes and when each was last used. The cache has
//! a size cap; when it is over, the least recently used files go first. The user
//! can clear it.
//!
//! A received file enters the cache as a hard link when the cache and the
//! destination are on one volume (no extra disk space), else as a copy. A cached
//! file is never trusted blindly: when it is used, every chunk is hashed again
//! while it is copied, and a file that no longer matches is dropped from the cache
//! and its chunks are fetched instead. So a job that changes its own input file
//! through the hard link cannot spoil a later transfer.

use std::{
    collections::HashMap,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use link_proto::Hash32;
use serde::{Deserialize, Serialize};

/// Default size cap: 20 GiB.
pub const DEFAULT_CAP_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// Default smallest file worth keeping: 1 MiB ("large inputs", SPEC 6.4).
pub const DEFAULT_MIN_FILE_BYTES: u64 = 1024 * 1024;

/// How full the cache is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheUsage {
    pub files: u64,
    pub bytes: u64,
    pub cap_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexEntry {
    hash: String,
    size: u64,
    last_used: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct IndexFile {
    entries: Vec<IndexEntry>,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    size: u64,
    last_used: u64,
}

struct Inner {
    entries: HashMap<Hash32, Entry>,
    total: u64,
    cap: u64,
    min_file: u64,
    clock: u64,
}

/// The cache. Shared by every transfer of a [`crate::TransferHub`].
pub struct Cache {
    dir: PathBuf,
    blobs: PathBuf,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("dir", &self.dir)
            .field("usage", &self.usage())
            .finish()
    }
}

pub(crate) fn hex(h: &Hash32) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Hash32> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

impl Cache {
    /// Opens (or creates) the cache in `dir` with a size cap.
    pub fn open(dir: &Path, cap_bytes: u64) -> io::Result<Arc<Cache>> {
        let blobs = dir.join("blobs");
        std::fs::create_dir_all(&blobs)?;
        let index: IndexFile = std::fs::read(dir.join("index.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut entries = HashMap::new();
        let mut clock = 0;
        for e in index.entries {
            let Some(hash) = unhex(&e.hash) else { continue };
            // Keep only blobs that are still there with the right size.
            match std::fs::metadata(blobs.join(&e.hash)) {
                Ok(m) if m.is_file() && m.len() == e.size => {
                    clock = clock.max(e.last_used);
                    entries.insert(
                        hash,
                        Entry {
                            size: e.size,
                            last_used: e.last_used,
                        },
                    );
                }
                _ => {}
            }
        }
        // Blobs the index missed (a crash between linking and saving) count as
        // least recently used; leftover temporary files are removed.
        if let Ok(rd) = std::fs::read_dir(&blobs) {
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                match unhex(&name) {
                    Some(hash) if !entries.contains_key(&hash) => {
                        if let Ok(m) = item.metadata()
                            && m.is_file()
                        {
                            entries.insert(
                                hash,
                                Entry {
                                    size: m.len(),
                                    last_used: 0,
                                },
                            );
                        }
                    }
                    Some(_) => {}
                    None => {
                        let _ = std::fs::remove_file(item.path());
                    }
                }
            }
        }
        let total = entries.values().map(|e| e.size).sum();
        let cache = Cache {
            dir: dir.to_path_buf(),
            blobs,
            inner: Mutex::new(Inner {
                entries,
                total,
                cap: cap_bytes,
                min_file: DEFAULT_MIN_FILE_BYTES,
                clock,
            }),
        };
        {
            let mut inner = cache.lock();
            cache.evict(&mut inner, None);
            cache.save(&inner);
        }
        Ok(Arc::new(cache))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The cache folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Files smaller than this are not kept (default 1 MiB).
    pub fn set_min_file_bytes(&self, bytes: u64) {
        self.lock().min_file = bytes;
    }

    /// Changes the size cap; removes the least recently used files if now over.
    pub fn set_cap(&self, cap_bytes: u64) {
        let mut inner = self.lock();
        inner.cap = cap_bytes;
        self.evict(&mut inner, None);
        self.save(&inner);
    }

    pub fn usage(&self) -> CacheUsage {
        let inner = self.lock();
        CacheUsage {
            files: inner.entries.len() as u64,
            bytes: inner.total,
            cap_bytes: inner.cap,
        }
    }

    /// True if a file with this hash and size is cached.
    pub fn contains(&self, hash: &Hash32, size: u64) -> bool {
        self.lock()
            .entries
            .get(hash)
            .is_some_and(|e| e.size == size)
    }

    /// Removes everything (the user's "Clear cache"). Returns what was removed.
    pub fn clear(&self) -> io::Result<CacheUsage> {
        let mut inner = self.lock();
        let removed = CacheUsage {
            files: inner.entries.len() as u64,
            bytes: inner.total,
            cap_bytes: inner.cap,
        };
        let mut first_err = None;
        for hash in inner.entries.keys() {
            if let Err(e) = remove_blob(&self.blobs.join(hex(hash)))
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        inner.entries.clear();
        inner.total = 0;
        self.save(&inner);
        match first_err {
            Some(e) => Err(e),
            None => Ok(removed),
        }
    }

    /// The cached file for this hash and size, marked as just used.
    pub(crate) fn lookup(&self, hash: &Hash32, size: u64) -> Option<PathBuf> {
        let mut inner = self.lock();
        inner.clock += 1;
        let now = inner.clock;
        let e = inner.entries.get_mut(hash)?;
        if e.size != size {
            return None;
        }
        e.last_used = now;
        self.save(&inner);
        Some(self.blobs.join(hex(hash)))
    }

    /// Drops one file (it no longer matched its hash).
    pub(crate) fn remove(&self, hash: &Hash32) {
        let mut inner = self.lock();
        if let Some(e) = inner.entries.remove(hash) {
            inner.total -= e.size;
            let _ = remove_blob(&self.blobs.join(hex(hash)));
            self.save(&inner);
        }
    }

    /// Keeps a checked file (`src`, whose whole-file hash is `hash`). Hard link when
    /// possible, else a copy. Returns false when the file is too small or too large
    /// to keep.
    pub(crate) fn insert_from(&self, hash: &Hash32, size: u64, src: &Path) -> io::Result<bool> {
        {
            let mut inner = self.lock();
            if size < inner.min_file || size > inner.cap {
                return Ok(false);
            }
            inner.clock += 1;
            let now = inner.clock;
            if let Some(e) = inner.entries.get_mut(hash)
                && e.size == size
            {
                e.last_used = now;
                self.save(&inner);
                return Ok(true);
            }
        }
        // Link or copy outside the lock: a copy of a large file takes a while.
        let name = hex(hash);
        let tmp = self.blobs.join(format!(
            "{name}.tmp-{}",
            crate::manifest::new_transfer_id().hex()
        ));
        if std::fs::hard_link(src, &tmp).is_err() {
            if let Err(e) = std::fs::copy(src, &tmp) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            File::open(&tmp)?.sync_all().ok();
        }
        let blob = self.blobs.join(&name);
        let mut inner = self.lock();
        if let Err(e) = std::fs::rename(&tmp, &blob) {
            let _ = std::fs::remove_file(&tmp);
            // Another transfer put the same file in at the same moment.
            if inner.entries.contains_key(hash) {
                return Ok(true);
            }
            return Err(e);
        }
        inner.clock += 1;
        let now = inner.clock;
        if let Some(old) = inner.entries.insert(
            *hash,
            Entry {
                size,
                last_used: now,
            },
        ) {
            inner.total -= old.size;
        }
        inner.total += size;
        self.evict(&mut inner, Some(hash));
        self.save(&inner);
        Ok(true)
    }

    /// Removes least recently used files until the cache is under its cap.
    fn evict(&self, inner: &mut Inner, keep: Option<&Hash32>) {
        while inner.total > inner.cap {
            let victim = inner
                .entries
                .iter()
                .filter(|(h, _)| Some(*h) != keep)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(h, _)| *h);
            let Some(victim) = victim else { break };
            if let Some(e) = inner.entries.remove(&victim) {
                inner.total -= e.size;
                let _ = remove_blob(&self.blobs.join(hex(&victim)));
            }
        }
    }

    /// Writes the index (to a temporary file, then renamed into place).
    fn save(&self, inner: &Inner) {
        let mut entries: Vec<IndexEntry> = inner
            .entries
            .iter()
            .map(|(h, e)| IndexEntry {
                hash: hex(h),
                size: e.size,
                last_used: e.last_used,
            })
            .collect();
        entries.sort_by_key(|e| e.last_used);
        let Ok(bytes) = serde_json::to_vec(&IndexFile { entries }) else {
            return;
        };
        let tmp = self.dir.join("index.json.tmp");
        if std::fs::write(&tmp, bytes).is_ok()
            && std::fs::rename(&tmp, self.dir.join("index.json")).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn remove_blob(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => {
            // A read-only blob (a hard link to a read-only file): make it writable first.
            if let Ok(meta) = std::fs::metadata(path) {
                let mut p = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                let _ = std::fs::set_permissions(path, p);
                return std::fs::remove_file(path);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> PathBuf {
        let d = crate::test_dir("cache").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(dir: &Path, name: &str, bytes: &[u8]) -> (PathBuf, Hash32) {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        (p, *blake3::hash(bytes).as_bytes())
    }

    #[test]
    fn keeps_finds_and_evicts_least_recently_used() {
        let d = setup("lru");
        let cache = Cache::open(&d.join("cache"), 2500).unwrap();
        cache.set_min_file_bytes(1);
        let (a, ha) = file(&d, "a", &[1u8; 1000]);
        let (b, hb) = file(&d, "b", &[2u8; 1000]);
        let (c, hc) = file(&d, "c", &[3u8; 1000]);
        assert!(cache.insert_from(&ha, 1000, &a).unwrap());
        assert!(cache.insert_from(&hb, 1000, &b).unwrap());
        // Use "a", so "b" is now the least recently used.
        assert!(cache.lookup(&ha, 1000).is_some());
        assert!(cache.insert_from(&hc, 1000, &c).unwrap());
        assert!(cache.contains(&ha, 1000));
        assert!(!cache.contains(&hb, 1000), "b was least recently used");
        assert!(cache.contains(&hc, 1000));
        assert_eq!(cache.usage().bytes, 2000);
        // Wrong size: not found.
        assert!(cache.lookup(&ha, 999).is_none());
        // Reopen: the index survives.
        drop(cache);
        let cache = Cache::open(&d.join("cache"), 2500).unwrap();
        assert_eq!(cache.usage().files, 2);
        // Too large for the cap, and too small: not kept.
        let (big, hbig) = file(&d, "big", &[4u8; 3000]);
        assert!(!cache.insert_from(&hbig, 3000, &big).unwrap());
        cache.set_min_file_bytes(2000);
        let (small, hs) = file(&d, "small", &[5u8; 10]);
        assert!(!cache.insert_from(&hs, 10, &small).unwrap());
        // Clear.
        let removed = cache.clear().unwrap();
        assert_eq!(removed.files, 2);
        assert_eq!(cache.usage().files, 0);
        assert_eq!(std::fs::read_dir(d.join("cache/blobs")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lowering_the_cap_evicts_and_missing_blobs_are_forgotten() {
        let d = setup("cap");
        let cache = Cache::open(&d.join("cache"), 10_000).unwrap();
        cache.set_min_file_bytes(1);
        let (a, ha) = file(&d, "a", &[1u8; 1000]);
        let (b, hb) = file(&d, "b", &[2u8; 1000]);
        cache.insert_from(&ha, 1000, &a).unwrap();
        cache.insert_from(&hb, 1000, &b).unwrap();
        cache.set_cap(1500);
        assert_eq!(cache.usage().files, 1);
        assert!(cache.contains(&hb, 1000), "the newer one stays");
        drop(cache);
        std::fs::remove_file(d.join("cache/blobs").join(hex(&hb))).unwrap();
        let cache = Cache::open(&d.join("cache"), 1500).unwrap();
        assert_eq!(cache.usage().files, 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
