//! `evani-link-release sign`: writes a release's signed manifest (BUILD-PLAN M9a,
//! SPEC 3.4).
//!
//! The files in the artifacts folder are named either with `--artifact` flags or
//! by these file-name patterns (the names Tauri's bundler gives, BUILD-PLAN 3.2),
//! checked in this order, case-insensitively:
//!
//! | File name ends with      | System / processor / kind       |
//! |--------------------------|---------------------------------|
//! | `_x64-setup.exe`         | `windows/x86_64/installer`      |
//! | `_arm64-setup.exe`       | `windows/aarch64/installer`     |
//! | `_aarch64.app.tar.gz`    | `macos/aarch64/app-archive`     |
//! | `_x64.app.tar.gz`        | `macos/x86_64/app-archive`      |
//! | `.app.tar.gz` (other)    | `macos/universal/app-archive`   |
//! | `_aarch64.dmg`           | `macos/aarch64/installer`       |
//! | `_x64.dmg`               | `macos/x86_64/installer`        |
//! | `.dmg` (other)           | `macos/universal/installer`     |
//!
//! Other files (the manifest itself, notes, signatures) are skipped and listed.
//!
//! Output, in `--out` (default: the artifacts folder): `manifest.json` (the signed
//! canonical bytes), `manifest.json.minisig` (the signature, whose trusted comment
//! is `evani-link-release version=<v> channel=<c>`), and
//! `manifest.readable.json` (an indented copy for people). Before anything is
//! written the new signature is checked with the agent's own verifier
//! (`link-update`, `minisign-verify`), and afterwards the written files are
//! checked again from disk, artifacts included.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use link_update::{
    Artifact, ArtifactKind, KeyRing, MANIFEST_FILE_NAME, READABLE_FILE_NAME, ReleaseManifest,
    SIGNATURE_FILE_NAME, TrustedKey, VerifiedManifest, check_channel, digest_file,
    parse_release_time, parse_release_version, release_time_now, trusted_comment_for,
    verify_manifest, verify_manifest_files,
};

use crate::error::ReleaseError;
use crate::keygen::{load_secret_key, public_key_of};
use crate::location::{check_key_folder, display_path};

/// One release file and what it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactSpec {
    /// The file name inside the artifacts folder.
    pub file_name: String,
    pub os: String,
    pub arch: String,
    pub kind: ArtifactKind,
}

impl ArtifactSpec {
    /// "windows/x86_64 installer".
    pub fn label(&self) -> String {
        format!("{}/{} {}", self.os, self.arch, self.kind.as_str())
    }
}

/// The documented file-name patterns, in the order they are tried.
pub const FILE_NAME_PATTERNS: &[(&str, &str, &str, ArtifactKind)] = &[
    (
        "_x64-setup.exe",
        "windows",
        "x86_64",
        ArtifactKind::Installer,
    ),
    (
        "_arm64-setup.exe",
        "windows",
        "aarch64",
        ArtifactKind::Installer,
    ),
    (
        "_aarch64.app.tar.gz",
        "macos",
        "aarch64",
        ArtifactKind::AppArchive,
    ),
    (
        "_x64.app.tar.gz",
        "macos",
        "x86_64",
        ArtifactKind::AppArchive,
    ),
    (
        ".app.tar.gz",
        "macos",
        "universal",
        ArtifactKind::AppArchive,
    ),
    ("_aarch64.dmg", "macos", "aarch64", ArtifactKind::Installer),
    ("_x64.dmg", "macos", "x86_64", ArtifactKind::Installer),
    (".dmg", "macos", "universal", ArtifactKind::Installer),
];

/// What a file is, from its name alone (see the table above).
pub fn classify_file_name(name: &str) -> Option<ArtifactSpec> {
    let lower = name.to_ascii_lowercase();
    FILE_NAME_PATTERNS
        .iter()
        .find(|(suffix, ..)| lower.ends_with(suffix) && lower.len() > suffix.len())
        .map(|(_, os, arch, kind)| ArtifactSpec {
            file_name: name.to_string(),
            os: (*os).into(),
            arch: (*arch).into(),
            kind: *kind,
        })
}

/// Reads an `--artifact` value: `file-name=os/arch/kind`.
pub fn parse_artifact_flag(text: &str) -> Result<ArtifactSpec, ReleaseError> {
    let bad = || ReleaseError::BadArtifactFlag { text: text.into() };
    let (name, target) = text.rsplit_once('=').ok_or_else(bad)?;
    let mut parts = target.split('/');
    let (Some(os), Some(arch), Some(kind), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let kind = ArtifactKind::parse(kind).ok_or_else(bad)?;
    if !link_update::manifest::is_safe_file_name(name) || os.is_empty() || arch.is_empty() {
        return Err(bad());
    }
    Ok(ArtifactSpec {
        file_name: name.into(),
        os: os.into(),
        arch: arch.into(),
        kind,
    })
}

/// The release files found in a folder by name, and the names that were skipped.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub found: Vec<ArtifactSpec>,
    pub skipped: Vec<String>,
}

/// Finds release files in `dir` by the file-name patterns.
pub fn discover_artifacts(dir: &Path) -> Result<Discovery, ReleaseError> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| ReleaseError::io("read the folder", dir, e))?;
    let mut discovery = Discovery::default();
    for entry in entries {
        let entry = entry.map_err(|e| ReleaseError::io("read the folder", dir, e))?;
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_file {
            continue;
        }
        if [MANIFEST_FILE_NAME, SIGNATURE_FILE_NAME, READABLE_FILE_NAME].contains(&name.as_str()) {
            continue;
        }
        match classify_file_name(&name) {
            Some(spec) => discovery.found.push(spec),
            None => discovery.skipped.push(name),
        }
    }
    discovery
        .found
        .sort_by(|a, b| a.file_name.cmp(&b.file_name));
    discovery.skipped.sort();
    Ok(discovery)
}

/// Everything `sign` needs.
#[derive(Debug, Clone)]
pub struct SignOptions {
    /// The folder with the release files.
    pub artifacts_dir: PathBuf,
    /// Explicit release files; empty means "find them by name".
    pub artifacts: Vec<ArtifactSpec>,
    pub version: String,
    pub channel: String,
    /// Release time (`2026-11-15T12:00:00Z`); `None` means now.
    pub released: Option<String>,
    /// The passphrase-protected secret key file.
    pub key_file: PathBuf,
    /// Where to write the manifest; `None` means the artifacts folder.
    pub out_dir: Option<PathBuf>,
    /// Write over an existing manifest.
    pub replace: bool,
}

/// What `sign` wrote.
#[derive(Debug, Clone)]
pub struct SignOutcome {
    pub verified: VerifiedManifest,
    pub manifest_path: PathBuf,
    pub signature_path: PathBuf,
    pub readable_path: PathBuf,
    /// Key ID of the signing key.
    pub key_id: String,
    /// "current" or "next" when the signing key is built into this build of
    /// Evani.Link; `None` when installed copies would refuse the manifest.
    pub built_in_key: Option<String>,
    /// Files in the artifacts folder that matched no pattern.
    pub skipped: Vec<String>,
}

/// Signs a release: hashes the files, builds the manifest, signs it, checks the
/// signature, writes the three files and checks them again from disk.
pub fn sign_release(opts: &SignOptions, passphrase: &str) -> Result<SignOutcome, ReleaseError> {
    parse_release_version(&opts.version)?;
    check_channel(&opts.channel)?;
    let released = match &opts.released {
        Some(t) => {
            parse_release_time(t)?;
            t.clone()
        }
        None => release_time_now()?,
    };
    if let Some(parent) = opts.key_file.parent() {
        check_key_folder(parent)?;
    }

    let (specs, skipped) = if opts.artifacts.is_empty() {
        let d = discover_artifacts(&opts.artifacts_dir)?;
        (d.found, d.skipped)
    } else {
        (opts.artifacts.clone(), Vec::new())
    };
    if specs.is_empty() {
        return Err(ReleaseError::NoArtifacts {
            dir: display_path(&opts.artifacts_dir),
        });
    }
    check_unique(&specs)?;

    let mut artifacts = Vec::with_capacity(specs.len());
    for spec in &specs {
        let path = opts.artifacts_dir.join(&spec.file_name);
        if !path.is_file() {
            return Err(ReleaseError::ArtifactMissing {
                name: spec.file_name.clone(),
                dir: display_path(&opts.artifacts_dir),
            });
        }
        let digest = digest_file(&path).map_err(|e| ReleaseError::io("read", &path, e))?;
        artifacts.push(Artifact {
            os: spec.os.clone(),
            arch: spec.arch.clone(),
            kind: spec.kind,
            name: spec.file_name.clone(),
            size: digest.size,
            blake3: digest.blake3,
            sha256: digest.sha256,
        });
    }
    let manifest = ReleaseManifest::new(&opts.version, &opts.channel, &released, artifacts)?;

    let out_dir = opts
        .out_dir
        .clone()
        .unwrap_or_else(|| opts.artifacts_dir.clone());
    let manifest_path = out_dir.join(MANIFEST_FILE_NAME);
    let signature_path = out_dir.join(SIGNATURE_FILE_NAME);
    let readable_path = out_dir.join(READABLE_FILE_NAME);
    if !opts.replace {
        for path in [&manifest_path, &signature_path, &readable_path] {
            if path.exists() {
                return Err(ReleaseError::OutputExists {
                    path: display_path(path),
                });
            }
        }
    }
    let secret = load_secret_key(&opts.key_file, passphrase)?;
    let (bytes, signature) = sign_manifest(&manifest, &secret)?;
    let public = TrustedKey::from_base64("signing key", &public_key_of(&secret)?.to_base64())?;
    let own_ring = KeyRing::new(vec![public.clone()]);
    verify_manifest(&bytes, &signature, &own_ring).map_err(ReleaseError::SelfCheck)?;

    std::fs::create_dir_all(&out_dir)
        .map_err(|e| ReleaseError::io("make the folder", &out_dir, e))?;
    let readable = manifest.to_readable_json()?;
    // The signature goes last, so a half-written set never looks signed.
    let _ = std::fs::remove_file(&signature_path);
    write_replacing(&manifest_path, &bytes)?;
    write_replacing(&readable_path, readable.as_bytes())?;
    write_replacing(&signature_path, signature.as_bytes())?;

    // Check what is on disk, the way a receiving computer would.
    let verified = verify_manifest_files(&manifest_path, Some(&signature_path), &own_ring)
        .map_err(ReleaseError::SelfCheck)?;
    for artifact in &verified.manifest().artifacts {
        artifact.check_file(&opts.artifacts_dir.join(&artifact.name))?;
    }

    let built_in_key = KeyRing::built_in().ok().and_then(|ring| {
        ring.find_by_key_id(&public.key_id())
            .map(|k| k.name().to_string())
    });
    Ok(SignOutcome {
        verified,
        manifest_path,
        signature_path,
        readable_path,
        key_id: public.key_id(),
        built_in_key,
        skipped,
    })
}

/// Signs a manifest's canonical bytes with an opened secret key. Returns the
/// bytes and the signature text (minisign format, pre-hashed, with the trusted
/// comment of [`trusted_comment_for`]).
pub fn sign_manifest(
    manifest: &ReleaseManifest,
    secret: &minisign::SecretKey,
) -> Result<(Vec<u8>, String), ReleaseError> {
    let bytes = manifest.to_canonical_bytes()?;
    let public = public_key_of(secret)?;
    let comment = trusted_comment_for(&manifest.version, &manifest.channel);
    let untrusted = format!(
        "evani-link release signature, key {}",
        TrustedKey::from_base64("signing key", &public.to_base64())?.key_id()
    );
    let signature = minisign::sign(
        Some(&public),
        secret,
        Cursor::new(&bytes),
        Some(&comment),
        Some(&untrusted),
    )
    .map_err(|e| ReleaseError::Signing {
        detail: e.to_string(),
    })?
    .into_string();
    Ok((bytes, signature))
}

fn check_unique(specs: &[ArtifactSpec]) -> Result<(), ReleaseError> {
    for (i, a) in specs.iter().enumerate() {
        for b in &specs[i + 1..] {
            if (a.os == b.os && a.arch == b.arch && a.kind == b.kind)
                || a.file_name.eq_ignore_ascii_case(&b.file_name)
            {
                return Err(ReleaseError::DuplicateArtifact {
                    label: a.label(),
                    first: a.file_name.clone(),
                    second: b.file_name.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Writes a file through a temporary name, then renames it into place.
fn write_replacing(path: &Path, bytes: &[u8]) -> Result<(), ReleaseError> {
    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    tmp_name.push(".partial");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes).map_err(|e| ReleaseError::io("write", &tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        ReleaseError::io("write", path, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(name: &str) -> Option<String> {
        classify_file_name(name).map(|s| s.label())
    }

    #[test]
    fn file_name_patterns() {
        assert_eq!(
            class("Evani.Link_0.2.1_x64-setup.exe").as_deref(),
            Some("windows/x86_64 installer")
        );
        assert_eq!(
            class("Evani.Link_0.2.1_arm64-setup.exe").as_deref(),
            Some("windows/aarch64 installer")
        );
        assert_eq!(
            class("Evani.Link_0.2.1_universal.dmg").as_deref(),
            Some("macos/universal installer")
        );
        assert_eq!(
            class("Evani.Link_0.2.1_aarch64.dmg").as_deref(),
            Some("macos/aarch64 installer")
        );
        assert_eq!(
            class("Evani.Link_0.2.1_x64.dmg").as_deref(),
            Some("macos/x86_64 installer")
        );
        assert_eq!(
            class("Evani.Link.app.tar.gz").as_deref(),
            Some("macos/universal app-archive")
        );
        assert_eq!(
            class("Evani.Link_aarch64.app.tar.gz").as_deref(),
            Some("macos/aarch64 app-archive")
        );
        assert_eq!(
            class("EVANI.LINK_0.2.1_X64-SETUP.EXE").as_deref(),
            Some("windows/x86_64 installer")
        );
        for other in [
            "manifest.json",
            "notes.txt",
            "Evani.Link_0.2.1_x64-setup.exe.sig",
            "Evani.Link_0.2.1_x64-setup.nsis.zip",
            ".dmg",
            "setup.exe",
        ] {
            assert_eq!(class(other), None, "{other}");
        }
    }

    #[test]
    fn artifact_flags() {
        let spec =
            parse_artifact_flag("Evani.Link_0.2.1_x64-setup.exe=windows/x86_64/installer").unwrap();
        assert_eq!(spec.file_name, "Evani.Link_0.2.1_x64-setup.exe");
        assert_eq!(spec.label(), "windows/x86_64 installer");
        let spec =
            parse_artifact_flag("Evani.Link.app.tar.gz=macos/universal/app-archive").unwrap();
        assert_eq!(spec.kind, ArtifactKind::AppArchive);
        for bad in [
            "",
            "a.exe",
            "a.exe=windows/x86_64",
            "a.exe=windows/x86_64/installer/extra",
            "a.exe=windows/x86_64/script",
            "../a.exe=windows/x86_64/installer",
            "dir/a.exe=windows/x86_64/installer",
            "=windows/x86_64/installer",
            "a.exe=/x86_64/installer",
        ] {
            let err = parse_artifact_flag(bad).unwrap_err();
            assert!(
                err.to_string().contains("is not a valid --artifact value"),
                "{bad}"
            );
        }
    }

    #[test]
    fn duplicates_are_named() {
        let a = classify_file_name("A_0.2.1_x64-setup.exe").unwrap();
        let b = classify_file_name("B_0.2.1_x64-setup.exe").unwrap();
        let err = check_unique(&[a, b]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Both A_0.2.1_x64-setup.exe and B_0.2.1_x64-setup.exe would be the windows/x86_64 installer. Keep one of them, or list the files with --artifact."
        );
    }
}
