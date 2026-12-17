//! Manifests (SPEC 6.4 "Manifest first"; BUILD-PLAN M6 "Manifest"): building one
//! from files on this computer, checking the shape of one that arrived, the
//! have-map, and the manifest digest the receiver's journal is keyed by.

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use link_proto::{FileEntry, Hash32, TransferId, TransferManifest, TransferPurpose};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::{
    disk,
    error::{Reason, TransferError},
    names,
};

/// Chunk size the spec proposes (SPEC 6.4): 4 MiB.
pub const DEFAULT_CHUNK_SIZE: u32 = 4 * 1024 * 1024;
/// Smallest chunk size a receiver accepts.
pub const MIN_CHUNK_SIZE: u32 = 64 * 1024;
/// Largest chunk size a receiver accepts (a chunk is held in memory whole).
pub const MAX_CHUNK_SIZE: u32 = 16 * 1024 * 1024;
/// Most files in one manifest.
pub const MAX_FILES: usize = 1_000_000;

/// Number of chunks of a file of `size` bytes. An empty file has none.
pub fn chunk_count(size: u64, chunk_size: u32) -> u64 {
    size.div_ceil(u64::from(chunk_size.max(1)))
}

/// Length of chunk `index` of a file of `size` bytes.
pub fn chunk_len(size: u64, chunk_size: u32, index: u64) -> u64 {
    let cs = u64::from(chunk_size);
    size.saturating_sub(index.saturating_mul(cs)).min(cs)
}

/// Where each file's chunks sit in the transfer-wide chunk numbering (the
/// have-map's bit order: file by file, chunk by chunk).
#[derive(Debug, Clone)]
pub struct Layout {
    first: Vec<u64>,
    /// Chunks in the whole transfer.
    pub total_chunks: u64,
    /// Bytes in the whole transfer.
    pub total_bytes: u64,
    pub chunk_size: u32,
}

impl Layout {
    /// Transfer-wide number of chunk `chunk` of file `file`.
    pub fn global(&self, file: usize, chunk: u64) -> u64 {
        self.first[file] + chunk
    }

    /// Number of chunks of file `file`.
    pub fn chunks_of(&self, file: usize) -> u64 {
        let end = self
            .first
            .get(file + 1)
            .copied()
            .unwrap_or(self.total_chunks);
        end - self.first[file]
    }

    /// The transfer-wide numbers of file `file`'s chunks.
    pub fn range_of(&self, file: usize) -> std::ops::Range<u64> {
        self.first[file]..self.first[file] + self.chunks_of(file)
    }

    /// Number of files.
    pub fn files(&self) -> usize {
        self.first.len()
    }
}

/// Checks the shape of a manifest (chunk size, chunk counts, sizes) and works out
/// its [`Layout`]. Path checks are separate ([`names::check_manifest_names`]).
/// The error is the part of a sentence after "the list of files is damaged: ".
pub fn check_structure(m: &TransferManifest) -> Result<Layout, String> {
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&m.chunk_size) {
        return Err(format!(
            "its chunk size ({} bytes) is outside the allowed {MIN_CHUNK_SIZE} to {MAX_CHUNK_SIZE} bytes",
            m.chunk_size
        ));
    }
    if m.files.len() > MAX_FILES {
        return Err(format!(
            "it has {} files, more than the {MAX_FILES} allowed",
            m.files.len()
        ));
    }
    let mut first = Vec::with_capacity(m.files.len());
    let mut total_chunks = 0u64;
    let mut total_bytes = 0u64;
    for f in &m.files {
        let want = chunk_count(f.size, m.chunk_size);
        if f.chunks.len() as u64 != want {
            return Err(format!(
                "\"{}\" lists {} chunks, but a file of {} bytes has {want}",
                f.path,
                f.chunks.len(),
                f.size
            ));
        }
        if want > u64::from(u32::MAX) {
            return Err(format!("\"{}\" is too large", f.path));
        }
        if f.mode > 0o7777 {
            return Err(format!("\"{}\" has invalid permission bits", f.path));
        }
        first.push(total_chunks);
        total_chunks += want;
        total_bytes = total_bytes
            .checked_add(f.size)
            .ok_or_else(|| "its sizes add up to more than a computer can hold".to_string())?;
    }
    Ok(Layout {
        first,
        total_chunks,
        total_bytes,
        chunk_size: m.chunk_size,
    })
}

/// A digest of everything in a manifest that decides the bytes on disk (transfer
/// ID, chunk size, and every file's path, size, mode and hashes). The receiver's
/// journal is only reused for a manifest with the same digest.
pub fn digest(m: &TransferManifest) -> Hash32 {
    let mut h = blake3::Hasher::new_derive_key("evani-link transfer manifest digest v1");
    h.update(&m.transfer.0);
    h.update(&m.chunk_size.to_le_bytes());
    h.update(&(m.files.len() as u64).to_le_bytes());
    for f in &m.files {
        h.update(&(f.path.len() as u64).to_le_bytes());
        h.update(f.path.as_bytes());
        h.update(&f.size.to_le_bytes());
        h.update(&f.mode.to_le_bytes());
        h.update(&f.blake3);
        h.update(&(f.chunks.len() as u64).to_le_bytes());
        for c in &f.chunks {
            h.update(c);
        }
    }
    *h.finalize().as_bytes()
}

/// A fresh random transfer ID (unique to the sender that makes it).
pub fn new_transfer_id() -> TransferId {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // No system randomness (should not happen): fall back to the clock and a
        // counter, which is still unique on this computer.
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut h = blake3::Hasher::new();
        h.update(&now.to_le_bytes());
        h.update(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        h.update(&std::process::id().to_le_bytes());
        b.copy_from_slice(&h.finalize().as_bytes()[..16]);
    }
    TransferId(b)
}

/// The have-map (SPEC 6.4 "Pre-flight"): one bit per chunk of the transfer, in
/// manifest order. Bit `i` is bit `i % 8` (least significant first) of byte `i / 8`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaveMap {
    bits: Vec<u8>,
    len: u64,
}

impl HaveMap {
    /// All clear.
    pub fn new(len: u64) -> Self {
        HaveMap {
            bits: vec![0; len.div_ceil(8) as usize],
            len,
        }
    }

    /// From the bytes of a `TransferHave`. `None` if the length does not fit.
    pub fn from_bytes(mut bits: Vec<u8>, len: u64) -> Option<Self> {
        if bits.len() as u64 != len.div_ceil(8) {
            return None;
        }
        // Spare bits past the end are ignored.
        if !len.is_multiple_of(8)
            && let Some(last) = bits.last_mut()
        {
            *last &= (1u8 << (len % 8)) - 1;
        }
        Some(HaveMap { bits, len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, i: u64) -> bool {
        i < self.len && self.bits[(i / 8) as usize] & (1 << (i % 8)) != 0
    }

    pub fn set(&mut self, i: u64) {
        if i < self.len {
            self.bits[(i / 8) as usize] |= 1 << (i % 8);
        }
    }

    pub fn clear(&mut self, i: u64) {
        if i < self.len {
            self.bits[(i / 8) as usize] &= !(1 << (i % 8));
        }
    }

    /// Number of set bits.
    pub fn count(&self) -> u64 {
        self.bits.iter().map(|b| u64::from(b.count_ones())).sum()
    }

    /// True when every chunk is held.
    pub fn is_full(&self) -> bool {
        self.count() == self.len
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bits
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bits
    }
}

/// A transfer ready to send: the manifest and where each of its files is on this
/// computer. Serializable, so the caller can keep it in its own journal and send
/// it again after a restart (SPEC 5.7): the same transfer ID resumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outgoing {
    pub manifest: TransferManifest,
    /// The file on this computer for each manifest entry, in the same order.
    pub sources: Vec<PathBuf>,
}

impl Outgoing {
    /// Every file under `root` (folders included, recursively), with paths relative
    /// to `root`. Links to other places are refused: a transfer carries plain files.
    pub async fn from_dir(
        transfer: TransferId,
        purpose: TransferPurpose,
        root: &Path,
    ) -> Result<Self, TransferError> {
        let root = root.to_path_buf();
        let files = tokio::task::spawn_blocking(move || walk(&root))
            .await
            .map_err(|e| {
                TransferError::Local(
                    Reason::ReadFailed,
                    format!("Listing the files failed: {e}."),
                )
            })??;
        Self::build(transfer, purpose, files, DEFAULT_CHUNK_SIZE).await
    }

    /// The given files, each with its path in the transfer (relative, `/` between
    /// names). Uses the default 4 MiB chunks.
    pub async fn from_files(
        transfer: TransferId,
        purpose: TransferPurpose,
        files: Vec<(String, PathBuf)>,
    ) -> Result<Self, TransferError> {
        Self::build(transfer, purpose, files, DEFAULT_CHUNK_SIZE).await
    }

    /// As [`Outgoing::from_files`] with a chosen chunk size. Hashes every file on
    /// up to four disk threads (BLAKE3 per chunk and per file), so the network task
    /// never waits on the disk.
    pub async fn build(
        transfer: TransferId,
        purpose: TransferPurpose,
        files: Vec<(String, PathBuf)>,
        chunk_size: u32,
    ) -> Result<Self, TransferError> {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size) {
            return Err(TransferError::Local(
                Reason::Unsupported,
                format!(
                    "The chunk size must be between {MIN_CHUNK_SIZE} and {MAX_CHUNK_SIZE} bytes."
                ),
            ));
        }
        // Robustness 8: the item limit, before anything is hashed.
        if files.len() > crate::MAX_ITEMS {
            return Err(TransferError::Declined(
                Reason::TooManyItems,
                crate::recv::too_many_items_sentence(
                    "The other computer",
                    files.len(),
                    crate::MAX_ITEMS,
                ),
            ));
        }
        let files: Vec<(String, PathBuf)> = files
            .into_iter()
            .map(|(rel, src)| (rel.nfc().collect::<String>(), src))
            .collect();
        // Check the names before hashing gigabytes: the strictest rules, so the
        // problem shows here and not on the other computer.
        let probe: Vec<FileEntry> = files
            .iter()
            .map(|(rel, _)| FileEntry {
                path: rel.clone(),
                size: 0,
                mode: 0,
                blake3: [0; 32],
                chunks: vec![],
            })
            .collect();
        names::check_manifest_names(
            &probe,
            &names::NameRules::portable(),
            "The other computer",
            0,
        )
        .map_err(|e| TransferError::Declined(e.reason(), e.sentence()))?;
        let hashed = tokio::task::spawn_blocking({
            let sources: Vec<PathBuf> = files.iter().map(|(_, p)| p.clone()).collect();
            move || hash_all(&sources, chunk_size)
        })
        .await
        .map_err(|e| {
            TransferError::Local(
                Reason::ReadFailed,
                format!("Hashing the files failed: {e}."),
            )
        })?;
        let mut entries = Vec::with_capacity(files.len());
        let mut sources = Vec::with_capacity(files.len());
        for ((rel, src), result) in files.into_iter().zip(hashed) {
            let h = result.map_err(|e| {
                TransferError::Local(
                    Reason::ReadFailed,
                    format!("Can't read {} to send it: {e}.", src.display()),
                )
            })?;
            entries.push(FileEntry {
                path: rel,
                size: h.size,
                mode: h.mode,
                blake3: h.whole,
                chunks: h.chunks,
            });
            sources.push(src);
        }
        Ok(Outgoing {
            manifest: TransferManifest {
                transfer,
                purpose,
                chunk_size,
                files: entries,
            },
            sources,
        })
    }

    /// From a manifest and sources kept earlier (for example in the caller's
    /// journal). Checks they belong together.
    pub fn from_parts(
        manifest: TransferManifest,
        sources: Vec<PathBuf>,
    ) -> Result<Self, TransferError> {
        if manifest.files.len() != sources.len() {
            return Err(TransferError::Local(
                Reason::Unsupported,
                "The saved transfer is damaged: its file list and its sources differ in length."
                    .into(),
            ));
        }
        check_structure(&manifest).map_err(|e| {
            TransferError::Local(
                Reason::Unsupported,
                format!("The saved transfer is damaged: {e}."),
            )
        })?;
        Ok(Outgoing { manifest, sources })
    }

    pub fn id(&self) -> TransferId {
        self.manifest.transfer
    }

    /// Bytes in the whole transfer.
    pub fn total_bytes(&self) -> u64 {
        self.manifest.files.iter().map(|f| f.size).sum()
    }
}

/// Lists every plain file under `root`, sorted by relative path.
fn walk(root: &Path) -> Result<Vec<(String, PathBuf)>, TransferError> {
    let local = |what: &Path, e: io::Error| {
        TransferError::Local(
            Reason::ReadFailed,
            format!("Can't read {} to send it: {e}.", what.display()),
        )
    };
    let meta = std::fs::metadata(root).map_err(|e| local(root, e))?;
    if !meta.is_dir() {
        return Err(TransferError::Local(
            Reason::Unsupported,
            format!("{} is not a folder.", root.display()),
        ));
    }
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| local(&dir, e))? {
            let entry = entry.map_err(|e| local(&dir, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| local(&path, e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(TransferError::Declined(
                    Reason::InvalidName,
                    format!(
                        "{} has a name that isn't valid Unicode, so it can't be sent.",
                        path.display()
                    ),
                ));
            };
            let name: String = name.nfc().collect();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_symlink() {
                return Err(TransferError::Local(
                    Reason::Unsupported,
                    format!(
                        "{} is a link to another place. Transfers carry plain files and folders \
                         only.",
                        path.display()
                    ),
                ));
            } else if kind.is_dir() {
                stack.push((path, rel));
            } else if kind.is_file() {
                out.push((rel, path));
            } else {
                return Err(TransferError::Local(
                    Reason::Unsupported,
                    format!(
                        "{} is not a plain file, so it can't be sent.",
                        path.display()
                    ),
                ));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub(crate) struct Hashed {
    pub size: u64,
    pub mode: u32,
    pub whole: Hash32,
    pub chunks: Vec<Hash32>,
}

/// Hashes every file on up to four threads, keeping the order.
fn hash_all(sources: &[PathBuf], chunk_size: u32) -> Vec<io::Result<Hashed>> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4)
        .min(sources.len().max(1));
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<io::Result<Hashed>>>> =
        sources.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut buf = vec![0u8; chunk_size as usize];
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(src) = sources.get(i) else { break };
                    let r = hash_file(src, &mut buf);
                    *results[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                }
            });
        }
    });
    results
        .into_iter()
        .map(|m| {
            m.into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .unwrap_or_else(|| Err(io::Error::other("the file was not hashed")))
        })
        .collect()
}

/// BLAKE3 of the whole file and of each chunk (`buf.len()` bytes each).
pub(crate) fn hash_file(path: &Path, buf: &mut [u8]) -> io::Result<Hashed> {
    let mut f = File::open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("it is not a plain file"));
    }
    let mut whole = blake3::Hasher::new();
    let mut chunks = Vec::new();
    let mut size = 0u64;
    loop {
        let n = read_full(&mut f, buf)?;
        if n == 0 {
            break;
        }
        whole.update(&buf[..n]);
        chunks.push(*blake3::hash(&buf[..n]).as_bytes());
        size += n as u64;
        if n < buf.len() {
            break;
        }
    }
    if size != meta.len() {
        return Err(io::Error::other("it changed while it was being read"));
    }
    Ok(Hashed {
        size,
        mode: disk::local_mode(&meta),
        whole: *whole.finalize().as_bytes(),
        chunks,
    })
}

/// Reads until `buf` is full or the file ends. Returns the bytes read.
pub(crate) fn read_full(f: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(sizes: &[u64], chunk_size: u32) -> TransferManifest {
        TransferManifest {
            transfer: TransferId([1; 16]),
            purpose: TransferPurpose::Diagnostic,
            chunk_size,
            files: sizes
                .iter()
                .enumerate()
                .map(|(i, &size)| FileEntry {
                    path: format!("f{i}"),
                    size,
                    mode: 0o644,
                    blake3: [0; 32],
                    chunks: vec![[0; 32]; chunk_count(size, chunk_size) as usize],
                })
                .collect(),
        }
    }

    #[test]
    fn chunk_arithmetic() {
        let cs = 4 * 1024 * 1024;
        assert_eq!(chunk_count(0, cs), 0);
        assert_eq!(chunk_count(1, cs), 1);
        assert_eq!(chunk_count(u64::from(cs), cs), 1);
        assert_eq!(chunk_count(u64::from(cs) + 1, cs), 2);
        assert_eq!(chunk_len(u64::from(cs) + 1, cs, 0), u64::from(cs));
        assert_eq!(chunk_len(u64::from(cs) + 1, cs, 1), 1);
        assert_eq!(chunk_len(10, cs, 5), 0);
    }

    #[test]
    fn layout_numbers_chunks_file_by_file() {
        let cs = MIN_CHUNK_SIZE;
        let m = manifest(&[0, u64::from(cs) * 2, 1, u64::from(cs) + 7], cs);
        let l = check_structure(&m).unwrap();
        assert_eq!(l.total_chunks, 5);
        assert_eq!(l.chunks_of(0), 0);
        assert_eq!(l.range_of(1), 0..2);
        assert_eq!(l.global(2, 0), 2);
        assert_eq!(l.range_of(3), 3..5);
        assert_eq!(l.total_bytes, u64::from(cs) * 3 + 8);
    }

    #[test]
    fn damaged_manifests_are_refused() {
        let mut m = manifest(&[100], DEFAULT_CHUNK_SIZE);
        m.files[0].chunks.push([0; 32]);
        assert!(check_structure(&m).unwrap_err().contains("lists 2 chunks"));
        let m = manifest(&[100], 1000);
        assert!(check_structure(&m).unwrap_err().contains("chunk size"));
        let mut m = manifest(&[100], DEFAULT_CHUNK_SIZE);
        m.files[0].mode = 0o100000;
        assert!(check_structure(&m).is_err());
        // A huge size with a short chunk list is refused without allocating.
        let mut m = manifest(&[0, 1], MAX_CHUNK_SIZE);
        m.files[0].size = u64::MAX;
        assert!(check_structure(&m).is_err());
    }

    #[test]
    fn have_map_bits() {
        let mut h = HaveMap::new(11);
        assert_eq!(h.as_bytes().len(), 2);
        h.set(0);
        h.set(10);
        h.set(99);
        assert!(h.get(0) && h.get(10) && !h.get(1) && !h.get(99));
        assert_eq!(h.count(), 2);
        assert_eq!(h.as_bytes(), &[0b0000_0001, 0b0000_0100]);
        h.clear(0);
        assert_eq!(h.count(), 1);
        // Spare bits past the end are ignored; a wrong length is refused.
        let h = HaveMap::from_bytes(vec![0xff, 0xff], 11).unwrap();
        assert_eq!(h.count(), 11);
        assert!(h.is_full());
        assert!(HaveMap::from_bytes(vec![0xff], 11).is_none());
        assert!(HaveMap::from_bytes(vec![], 0).unwrap().is_full());
    }

    #[test]
    fn digest_changes_with_any_file_detail() {
        let a = manifest(&[1, 2], DEFAULT_CHUNK_SIZE);
        let mut b = a.clone();
        assert_eq!(digest(&a), digest(&b));
        b.files[1].mode = 0o755;
        assert_ne!(digest(&a), digest(&b));
        let mut c = a.clone();
        c.files[0].path = "g0".into();
        assert_ne!(digest(&a), digest(&c));
        let mut d = a.clone();
        d.transfer = TransferId([2; 16]);
        assert_ne!(digest(&a), digest(&d));
    }

    #[test]
    fn transfer_ids_differ() {
        assert_ne!(new_transfer_id(), new_transfer_id());
    }
}
