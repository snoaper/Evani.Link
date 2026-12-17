//! Signature checks for release manifests (SPEC 3.4, 7.1 "A fake or tampered
//! update", 7.2; BUILD-PLAN M9a).
//!
//! Order of checks, cheapest and safest first: sizes, then the minisign
//! signature over the exact bytes (before any JSON is parsed), then the format
//! rules, then the trusted comment, which must name the manifest's own version
//! and channel so a signature cannot be moved to another release.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::artifact::{ArtifactDigest, ArtifactError, plain_io_reason};
use crate::keys::{KeyRing, signature_key_id};
use crate::manifest::{
    Artifact, ArtifactKind, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, ManifestError,
    ReleaseManifest, SIGNATURE_FILE_NAME, check_trusted_comment,
};
use crate::version::{VersionCheck, VersionError, compare_versions, parse_release_version};

/// A manifest whose signature, format and trusted comment have all been checked.
/// The only way to get one is [`verify_manifest`] (or its file and built-in key
/// variants).
#[derive(Debug, Clone)]
pub struct VerifiedManifest {
    manifest: ReleaseManifest,
    signer: String,
    signer_key_id: String,
    bytes: Vec<u8>,
    signature: String,
}

impl VerifiedManifest {
    pub fn manifest(&self) -> &ReleaseManifest {
        &self.manifest
    }

    pub fn version(&self) -> &str {
        &self.manifest.version
    }

    pub fn channel(&self) -> &str {
        &self.manifest.channel
    }

    /// Name of the key that signed it ("current", "next", or the name given to
    /// an explicit key).
    pub fn signer(&self) -> &str {
        &self.signer
    }

    /// Key ID of the key that signed it, 16 upper-case hex digits.
    pub fn signer_key_id(&self) -> &str {
        &self.signer_key_id
    }

    /// The signed bytes, unchanged, to pass on to a peer (`UpdateRequest.manifest`).
    pub fn signed_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The signature text, unchanged, to pass on to a peer (`UpdateRequest.signature`).
    pub fn signature_text(&self) -> &str {
        &self.signature
    }

    /// Refuses the manifest when a peer announced a different version for it
    /// (`UpdateRequest.version`, `UpdatePull.version`).
    pub fn require_version(&self, claimed: &str) -> Result<(), ManifestError> {
        if claimed == self.manifest.version {
            Ok(())
        } else {
            Err(ManifestError::VersionDiffers {
                claimed: crate::version::printable_prefix(claimed, 40),
                listed: self.manifest.version.clone(),
            })
        }
    }

    /// Refuses the manifest when it is for another channel than this computer's.
    pub fn require_channel(&self, expected: &str) -> Result<(), ManifestError> {
        if expected == self.manifest.channel {
            Ok(())
        } else {
            Err(ManifestError::ChannelDiffers {
                expected: crate::version::printable_prefix(expected, 40),
                listed: self.manifest.channel.clone(),
            })
        }
    }

    /// Compares this release with the version the computer runs (SPEC 3.3): only
    /// [`UpdateDecision::Update`](crate::UpdateDecision::Update) may be installed.
    pub fn compare_with_running(&self, current: &str) -> Result<VersionCheck, VersionError> {
        let current = parse_release_version(current)?;
        let offered = parse_release_version(&self.manifest.version)?;
        Ok(compare_versions(current, offered))
    }

    /// The artifact of this kind for this system and processor type.
    pub fn artifact_for(&self, os: &str, arch: &str, kind: ArtifactKind) -> Option<&Artifact> {
        self.manifest.artifact_for(os, arch, kind)
    }

    /// Checks one artifact's file: size, BLAKE3 and SHA-256.
    pub fn check_artifact_file(
        &self,
        artifact: &Artifact,
        path: &Path,
    ) -> Result<ArtifactDigest, ArtifactError> {
        artifact.check_file(path)
    }

    /// Checks every artifact against the file of the same name in `dir`.
    pub fn check_artifacts_in(
        &self,
        dir: &Path,
    ) -> Vec<(Artifact, Result<ArtifactDigest, ArtifactError>)> {
        self.manifest
            .artifacts
            .iter()
            .map(|a| (a.clone(), a.check_file(&dir.join(&a.name))))
            .collect()
    }
}

/// Checks a release manifest against a ring of trusted keys.
///
/// `bytes` are the signed bytes (`manifest.json`), `signature` the text of
/// `manifest.json.minisig`. A manifest signed by any key of the ring is accepted.
pub fn verify_manifest(
    bytes: &[u8],
    signature: &str,
    keys: &KeyRing,
) -> Result<VerifiedManifest, ManifestError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::TooLarge {
            size: bytes.len(),
            max: MAX_MANIFEST_BYTES,
        });
    }
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(ManifestError::SignatureUnreadable);
    }
    let sig = minisign_verify::Signature::decode(signature)
        .map_err(|_| ManifestError::SignatureUnreadable)?;

    // Try every key: a key ID is only a hint, so a key whose ID matches but whose
    // check fails does not stop the search (two keys could share an ID).
    let mut signer = None;
    let mut matched_but_failed = None;
    for key in keys.keys() {
        match key.public_key().verify(bytes, &sig, false) {
            Ok(()) => {
                signer = Some(key);
                break;
            }
            Err(minisign_verify::Error::UnexpectedKeyId) => {}
            Err(minisign_verify::Error::UnexpectedAlgorithm) => {
                matched_but_failed.get_or_insert(ManifestError::OldSignatureFormat);
            }
            Err(_) => {
                matched_but_failed = Some(ManifestError::BadSignature);
            }
        }
    }
    let Some(signer) = signer else {
        return Err(matched_but_failed.unwrap_or(ManifestError::UnknownKey {
            key_id: signature_key_id(signature),
        }));
    };

    let manifest = ReleaseManifest::from_signed_bytes(bytes)?;
    check_trusted_comment(sig.trusted_comment(), &manifest)?;
    Ok(VerifiedManifest {
        manifest,
        signer: signer.name().to_string(),
        signer_key_id: crate::keys::format_key_id(signer.raw_key_id()),
        bytes: bytes.to_vec(),
        signature: signature.to_string(),
    })
}

/// [`verify_manifest`] with the two keys built into this build (D6).
pub fn verify_manifest_with_built_in_keys(
    bytes: &[u8],
    signature: &str,
) -> Result<VerifiedManifest, ManifestError> {
    let keys = KeyRing::built_in().map_err(|e| ManifestError::Invalid {
        problem: e.to_string(),
    })?;
    verify_manifest(bytes, signature, &keys)
}

/// The signature file that belongs to a manifest file: `<manifest>.minisig`.
pub fn signature_path_for(manifest: &Path) -> PathBuf {
    match manifest.file_name() {
        Some(name) => {
            let mut name = name.to_os_string();
            name.push(".minisig");
            manifest.with_file_name(name)
        }
        None => manifest.join(SIGNATURE_FILE_NAME),
    }
}

/// Reads a manifest and its signature from disk (never more than the limits)
/// and checks them. `signature` defaults to [`signature_path_for`].
pub fn verify_manifest_files(
    manifest: &Path,
    signature: Option<&Path>,
    keys: &KeyRing,
) -> Result<VerifiedManifest, ManifestError> {
    let signature_path = signature
        .map(Path::to_path_buf)
        .unwrap_or_else(|| signature_path_for(manifest));
    let bytes = read_capped(manifest, MAX_MANIFEST_BYTES)?;
    let sig_bytes = match read_capped(&signature_path, MAX_SIGNATURE_BYTES) {
        Err(ManifestError::TooLarge { .. }) => return Err(ManifestError::SignatureUnreadable),
        other => other?,
    };
    let sig_text = String::from_utf8(sig_bytes).map_err(|_| ManifestError::SignatureUnreadable)?;
    verify_manifest(&bytes, &sig_text, keys)
}

/// Reads a whole file, refusing one larger than `max` without reading it all.
fn read_capped(path: &Path, max: usize) -> Result<Vec<u8>, ManifestError> {
    let io_err = |source: std::io::Error| ManifestError::Io {
        path: shown_path(path),
        reason: plain_io_reason(&source),
        source,
    };
    let file = std::fs::File::open(path).map_err(io_err)?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_err)?;
    if bytes.len() > max {
        let size = std::fs::metadata(path)
            .map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX))
            .unwrap_or(bytes.len());
        return Err(ManifestError::TooLarge { size, max });
    }
    Ok(bytes)
}

/// A path as people expect to read it: without Windows' `\\?\` prefix.
fn shown_path(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => rest.to_string(),
        None => text,
    }
}
