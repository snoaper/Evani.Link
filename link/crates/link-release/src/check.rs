//! `evani-link-release verify`: checks a signed manifest and every release file
//! it names, with the same code the agent uses (`link-update`; BUILD-PLAN M9a).

use std::path::{Path, PathBuf};

use link_update::{
    Artifact, ArtifactDigest, ArtifactError, KeyRing, ManifestError, TrustedKey, VerifiedManifest,
    verify_manifest_files,
};

use crate::error::ReleaseError;

/// Where `verify` takes its trusted keys from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PubKeySource {
    /// The "current" and "next" keys built into this build.
    BuiltIn,
    /// A minisign `.pub` file.
    File(PathBuf),
}

impl PubKeySource {
    /// `built-in` or a file path.
    pub fn parse(text: &str) -> Self {
        if text.eq_ignore_ascii_case("built-in") {
            PubKeySource::BuiltIn
        } else {
            PubKeySource::File(PathBuf::from(text))
        }
    }
}

/// Builds one ring from several sources. An empty list means the built-in keys.
pub fn load_key_ring(sources: &[PubKeySource]) -> Result<KeyRing, ReleaseError> {
    if sources.is_empty() {
        return Ok(KeyRing::built_in()?);
    }
    let mut keys = Vec::new();
    for source in sources {
        match source {
            PubKeySource::BuiltIn => keys.extend(KeyRing::built_in()?.keys().iter().cloned()),
            PubKeySource::File(path) => {
                let text = read_small(path)?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| crate::location::display_path(path));
                keys.push(TrustedKey::from_public_key_text(&name, &text)?);
            }
        }
    }
    Ok(KeyRing::new(keys))
}

fn read_small(path: &Path) -> Result<String, ReleaseError> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| ReleaseError::io("read", path, e))?;
    let mut text = String::new();
    file.take(4096)
        .read_to_string(&mut text)
        .map_err(|e| ReleaseError::io("read", path, e))?;
    Ok(text)
}

/// The result of checking one release.
#[derive(Debug)]
pub struct VerifyOutcome {
    /// The signature check; when it fails, no artifact is checked.
    pub manifest: Result<VerifiedManifest, ManifestError>,
    /// Each artifact and its check, in manifest order (empty when the files
    /// were not asked for or the signature failed).
    pub artifacts: Vec<(Artifact, Result<ArtifactDigest, ArtifactError>)>,
}

impl VerifyOutcome {
    /// True when the signature and every artifact checked out.
    pub fn all_good(&self) -> bool {
        self.manifest.is_ok() && self.artifacts.iter().all(|(_, r)| r.is_ok())
    }
}

/// Checks `manifest` (and `signature`, by default `<manifest>.minisig`) against
/// `keys`, then, when `artifacts_dir` is given, every artifact's size and both
/// hashes.
pub fn verify_release(
    manifest: &Path,
    signature: Option<&Path>,
    keys: &KeyRing,
    artifacts_dir: Option<&Path>,
) -> VerifyOutcome {
    let verified = verify_manifest_files(manifest, signature, keys);
    let artifacts = match (&verified, artifacts_dir) {
        (Ok(v), Some(dir)) => v.check_artifacts_in(dir),
        _ => Vec::new(),
    };
    VerifyOutcome {
        manifest: verified,
        artifacts,
    }
}
