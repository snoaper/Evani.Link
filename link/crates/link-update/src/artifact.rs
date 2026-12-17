//! Release files ("artifacts"): size, BLAKE3 and SHA-256, and checking a file
//! against its manifest entry.
//!
//! SPEC 3.4: "installer hash against the manifest" is one of the checks before
//! installing. BUILD-PLAN M9a: each artifact carries its size, BLAKE3 and SHA-256;
//! both hashes are checked (BLAKE3 is our own transfer hash, SHA-256 is what
//! outside tools and download pages show).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::manifest::Artifact;

/// Size and both hashes of one file, hashes as lower-case hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDigest {
    pub size: u64,
    pub blake3: String,
    pub sha256: String,
}

/// Hashes a file as it streams past (for example while it arrives over the link
/// in M9b), computing the size and both hashes in one pass.
#[derive(Clone, Default)]
pub struct ArtifactHasher {
    size: u64,
    blake3: blake3::Hasher,
    sha256: Sha256,
}

impl ArtifactHasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.size = self.size.saturating_add(bytes.len() as u64);
        self.blake3.update(bytes);
        self.sha256.update(bytes);
    }

    /// Bytes seen so far.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn finish(self) -> ArtifactDigest {
        ArtifactDigest {
            size: self.size,
            blake3: self.blake3.finalize().to_hex().to_string(),
            sha256: hex::encode(self.sha256.finalize()),
        }
    }
}

/// Size and hashes of bytes in memory.
pub fn digest_bytes(bytes: &[u8]) -> ArtifactDigest {
    let mut h = ArtifactHasher::new();
    h.update(bytes);
    h.finish()
}

/// Size and hashes of a whole file, read in 1 MiB pieces.
pub fn digest_file(path: &Path) -> io::Result<ArtifactDigest> {
    let mut file = File::open(path)?;
    digest_reader(&mut file, u64::MAX)
}

/// Hashes at most `limit` bytes of `reader` (one more is read to notice a longer
/// file, and counted in the size).
fn digest_reader(reader: &mut dyn Read, limit: u64) -> io::Result<ArtifactDigest> {
    let mut hasher = ArtifactHasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut limited = reader.take(limit.saturating_add(1));
    loop {
        let n = match limited.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish())
}

/// A release file that does not match its manifest entry, or could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error(
        "The file {name} is {found} bytes, but the update list says {expected} bytes. It was refused as incomplete or changed."
    )]
    SizeMismatch {
        name: String,
        expected: u64,
        found: u64,
    },
    #[error(
        "The file {name} does not match its {hash} checksum in the update list. It was refused as damaged or changed."
    )]
    HashMismatch { name: String, hash: &'static str },
    #[error("The file {name} could not be read: {reason}.")]
    Unreadable {
        name: String,
        reason: String,
        #[source]
        source: io::Error,
    },
}

impl ArtifactError {
    pub(crate) fn unreadable(name: &str, source: io::Error) -> Self {
        ArtifactError::Unreadable {
            name: name.into(),
            reason: plain_io_reason(&source),
            source,
        }
    }
}

/// A short plain reason for an I/O error.
pub(crate) fn plain_io_reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "it is missing".into(),
        io::ErrorKind::PermissionDenied => "access to it was denied".into(),
        io::ErrorKind::IsADirectory => "it is a folder, not a file".into(),
        _ => format!("the system reported \"{e}\""),
    }
}

impl Artifact {
    /// Checks a size and hashes against this entry: size first, then BLAKE3,
    /// then SHA-256.
    pub fn check_digest(&self, digest: &ArtifactDigest) -> Result<(), ArtifactError> {
        if digest.size != self.size {
            return Err(ArtifactError::SizeMismatch {
                name: self.name.clone(),
                expected: self.size,
                found: digest.size,
            });
        }
        if !digest.blake3.eq_ignore_ascii_case(&self.blake3) {
            return Err(ArtifactError::HashMismatch {
                name: self.name.clone(),
                hash: "BLAKE3",
            });
        }
        if !digest.sha256.eq_ignore_ascii_case(&self.sha256) {
            return Err(ArtifactError::HashMismatch {
                name: self.name.clone(),
                hash: "SHA-256",
            });
        }
        Ok(())
    }

    /// Checks a file on disk against this entry. A file of the wrong size is
    /// refused before any hashing, and never more than `size + 1` bytes are read.
    pub fn check_file(&self, path: &Path) -> Result<ArtifactDigest, ArtifactError> {
        let meta = std::fs::metadata(path).map_err(|e| ArtifactError::unreadable(&self.name, e))?;
        if meta.is_dir() {
            return Err(ArtifactError::unreadable(
                &self.name,
                io::Error::from(io::ErrorKind::IsADirectory),
            ));
        }
        if meta.len() != self.size {
            return Err(ArtifactError::SizeMismatch {
                name: self.name.clone(),
                expected: self.size,
                found: meta.len(),
            });
        }
        let mut file = File::open(path).map_err(|e| ArtifactError::unreadable(&self.name, e))?;
        let digest = digest_reader(&mut file, self.size)
            .map_err(|e| ArtifactError::unreadable(&self.name, e))?;
        self.check_digest(&digest)?;
        Ok(digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hashes_of_empty_and_abc() {
        let d = digest_bytes(b"");
        assert_eq!(d.size, 0);
        assert_eq!(
            d.sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            d.blake3,
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        let d = digest_bytes(b"abc");
        assert_eq!(
            d.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            d.blake3,
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
    }

    #[test]
    fn streaming_equals_one_shot() {
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut h = ArtifactHasher::new();
        for piece in data.chunks(4099) {
            h.update(piece);
        }
        assert_eq!(h.size(), data.len() as u64);
        assert_eq!(h.finish(), digest_bytes(&data));
    }
}
