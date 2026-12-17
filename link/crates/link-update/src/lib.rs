//! Evani.Link updates: release manifest checks (M9a), and later the update
//! courier and install hand-off (M9b).
//!
//! This crate holds the parts every computer runs before it installs anything
//! (SPEC 3.4, "Checks before installing"; SPEC 7.1, "A fake or tampered update"):
//!
//! - [`keys`]: the two release public keys built into every build, "current" and
//!   "next" (BUILD-PLAN M9a, D6), and explicit key rings for tests and the tool.
//! - [`manifest`]: the signed release manifest of SPEC 3.4, format 1.
//! - [`verify_manifest`]: the minisign signature check (Ed25519, via
//!   `minisign-verify`; no secret-key code is linked into the agent), the format
//!   rules and the trusted comment that ties a signature to one version.
//! - [`artifact`]: size, BLAKE3 and SHA-256 of a release file, and the check of
//!   a file against its manifest entry.
//! - [`version`]: SemVer comparison with pre-release ordering; never a downgrade
//!   (SPEC 3.3).
//!
//! Typical use on the computer being updated (M9b):
//!
//! ```no_run
//! # fn demo(manifest: &[u8], signature: &str, package: &std::path::Path) -> anyhow::Result<()> {
//! let verified = link_update::verify_manifest_with_built_in_keys(manifest, signature)?;
//! let check = verified.compare_with_running(env!("CARGO_PKG_VERSION"))?;
//! if !check.may_install() {
//!     println!("{}", check.message());
//!     return Ok(());
//! }
//! let artifact = verified
//!     .artifact_for(std::env::consts::OS, std::env::consts::ARCH, link_update::ArtifactKind::Installer)
//!     .ok_or_else(|| anyhow::anyhow!("This release has no installer for this computer."))?;
//! artifact.check_file(package)?;
//! // ...then the platform signature check and the install (M9b).
//! # Ok(()) }
//! ```

pub mod artifact;
pub mod keys;
pub mod manifest;
pub mod verify;
pub mod version;

pub use artifact::{ArtifactDigest, ArtifactError, ArtifactHasher, digest_bytes, digest_file};
pub use keys::{KeyError, KeyRing, TrustedKey};
pub use manifest::{
    ARCH_UNIVERSAL, Artifact, ArtifactKind, MANIFEST_FILE_NAME, MANIFEST_FORMAT,
    MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, ManifestError, PRODUCT, READABLE_FILE_NAME,
    ReleaseManifest, SIGNATURE_FILE_NAME, check_channel, format_release_time, parse_release_time,
    release_time_now, trusted_comment_for,
};
pub use verify::{
    VerifiedManifest, signature_path_for, verify_manifest, verify_manifest_files,
    verify_manifest_with_built_in_keys,
};
pub use version::{
    UpdateDecision, Version, VersionCheck, VersionError, compare_for_update, compare_versions,
    parse_release_version,
};
