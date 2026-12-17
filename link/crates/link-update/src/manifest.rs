//! The release manifest (SPEC 3.4; BUILD-PLAN M9a).
//!
//! One small JSON document per release: the version, the channel, the release
//! time, and for each system and processor type the file's name, kind, size,
//! BLAKE3 and SHA-256. The signed bytes are the manifest's canonical JSON: compact,
//! fields in the order below, artifacts sorted by (os, arch, kind). A reader
//! re-serialises what it parsed and refuses anything that is not byte-for-byte
//! canonical, so there is exactly one way to write a given manifest.
//!
//! Example (readable copy; the signed `manifest.json` is the same on one line):
//!
//! ```json
//! {
//!   "format": 1,
//!   "product": "evani-link",
//!   "version": "0.2.1",
//!   "channel": "stable",
//!   "released": "2026-11-15T12:00:00Z",
//!   "artifacts": [
//!     { "os": "macos", "arch": "universal", "kind": "installer",
//!       "name": "Evani.Link_0.2.1_universal.dmg", "size": 123, "blake3": "…", "sha256": "…" },
//!     { "os": "windows", "arch": "x86_64", "kind": "installer",
//!       "name": "Evani.Link_0.2.1_x64-setup.exe", "size": 456, "blake3": "…", "sha256": "…" }
//!   ]
//! }
//! ```
//!
//! **Format 1 is frozen.** Every installed copy refuses an unknown field, kind or
//! format number, so a change here would strand older copies that can no longer
//! read the manifest of the release that would update them. A new format must be
//! published beside format 1, never instead of it.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::BorrowedFormatItem;
use time::macros::format_description;

use crate::version::{parse_release_version, printable_prefix};

/// The manifest format this code reads and writes.
pub const MANIFEST_FORMAT: u32 = 1;
/// The `product` field of every Evani.Link manifest.
pub const PRODUCT: &str = "evani-link";

/// File name of the signed, canonical manifest.
pub const MANIFEST_FILE_NAME: &str = "manifest.json";
/// File name of its minisign signature.
pub const SIGNATURE_FILE_NAME: &str = "manifest.json.minisig";
/// File name of the readable (indented) copy. It is not signed and never read
/// by Evani.Link; it is for people.
pub const READABLE_FILE_NAME: &str = "manifest.readable.json";

/// Largest manifest accepted. It travels inside `UpdateRequest` on the control
/// stream, whose frames are at most 64 KiB (`link_proto::MAX_FRAME`).
pub const MAX_MANIFEST_BYTES: usize = 32 * 1024;
/// Largest signature text accepted.
pub const MAX_SIGNATURE_BYTES: usize = 2 * 1024;
/// Most artifacts in one manifest.
pub const MAX_ARTIFACTS: usize = 32;
/// Largest artifact accepted (installers are tens of megabytes).
pub const MAX_ARTIFACT_SIZE: u64 = 4 * 1024 * 1024 * 1024;
/// Longest artifact file name.
pub const MAX_NAME_LEN: usize = 128;
/// Longest channel name.
pub const MAX_CHANNEL_LEN: usize = 32;

/// The architecture value of a build that runs on every processor type of its
/// system (the macOS universal build, BUILD-PLAN 3.2).
pub const ARCH_UNIVERSAL: &str = "universal";

/// The release time format: UTC, whole seconds, e.g. `2026-11-15T12:00:00Z`.
const RELEASE_TIME_FORMAT: &[BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");

/// What an artifact is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactKind {
    /// A full installer (`.exe` from NSIS on Windows, `.dmg` on macOS).
    Installer,
    /// The app alone, packed (`.app.tar.gz` on macOS), for the in-place swap of M9b.
    AppArchive,
}

impl ArtifactKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ArtifactKind::Installer => "installer",
            ArtifactKind::AppArchive => "app-archive",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "installer" => Some(ArtifactKind::Installer),
            "app-archive" => Some(ArtifactKind::AppArchive),
            _ => None,
        }
    }
}

/// One release file for one system and processor type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// `std::env::consts::OS` of the system it is for: `windows`, `macos`.
    pub os: String,
    /// `std::env::consts::ARCH` (`x86_64`, `aarch64`), or [`ARCH_UNIVERSAL`].
    pub arch: String,
    pub kind: ArtifactKind,
    /// The file name alone, no folders.
    pub name: String,
    pub size: u64,
    /// BLAKE3 of the file, 64 lower-case hex digits.
    pub blake3: String,
    /// SHA-256 of the file, 64 lower-case hex digits.
    pub sha256: String,
}

impl Artifact {
    /// True when this file is for a computer of this system and processor type.
    pub fn suits(&self, os: &str, arch: &str) -> bool {
        self.os == os && (self.arch == arch || self.arch == ARCH_UNIVERSAL)
    }

    /// "windows/x86_64 installer", for messages.
    pub fn label(&self) -> String {
        format!("{}/{} {}", self.os, self.arch, self.kind.as_str())
    }

    fn sort_key(&self) -> (&str, &str, ArtifactKind) {
        (&self.os, &self.arch, self.kind)
    }
}

/// A release manifest. Read one only through
/// [`verify_manifest`](crate::verify_manifest), which checks the signature first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    /// Always [`MANIFEST_FORMAT`].
    pub format: u32,
    /// Always [`PRODUCT`].
    pub product: String,
    pub version: String,
    pub channel: String,
    /// Release time, UTC, e.g. `2026-11-15T12:00:00Z`.
    pub released: String,
    pub artifacts: Vec<Artifact>,
}

/// A manifest that breaks the rules of format 1, or one that could not be
/// verified. Every message is a sentence a person can read.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error(
        "The update list is {size} bytes, more than the {max} bytes allowed, so it was refused."
    )]
    TooLarge { size: usize, max: usize },
    #[error(
        "The signature that came with the update list could not be read, so the update list was refused."
    )]
    SignatureUnreadable,
    #[error(
        "The update list was signed in an old format that Evani.Link does not accept, so it was refused."
    )]
    OldSignatureFormat,
    #[error(
        "The update list was signed with a key this copy of Evani.Link does not trust, so it was refused."
    )]
    UnknownKey {
        /// The key ID the signature names, for the log (it is not trusted).
        key_id: Option<String>,
    },
    #[error(
        "The update list does not match its signature. It was changed or damaged after it was signed, so it was refused."
    )]
    BadSignature,
    #[error(
        "The signature was not made by the Evani.Link release tool, so the update list was refused."
    )]
    NotFromReleaseTool,
    #[error(
        "The signature was made for {signed}, but the update list is for {listed}, so it was refused."
    )]
    SignatureForOtherRelease { signed: String, listed: String },
    #[error("The update list is not in the expected format, so it was refused.")]
    Unreadable {
        /// The parser's own words, for the log.
        detail: String,
    },
    #[error(
        "The update list is not written in the exact form the release tool writes, so it was refused."
    )]
    NotCanonical,
    #[error(
        "The update list uses format {format}, which this version of Evani.Link cannot read, so it was refused."
    )]
    UnsupportedFormat { format: u32 },
    #[error("The update list is for \"{product}\", not for Evani.Link, so it was refused.")]
    WrongProduct { product: String },
    #[error("{problem}")]
    Invalid { problem: String },
    #[error(
        "The other computer said this update is version {claimed}, but the update list is for version {listed}, so it was refused."
    )]
    VersionDiffers { claimed: String, listed: String },
    #[error(
        "This computer follows the {expected} channel, but the update list is for the {listed} channel, so it was refused."
    )]
    ChannelDiffers { expected: String, listed: String },
    #[error("The file {path} could not be read: {reason}.")]
    Io {
        path: String,
        reason: String,
        #[source]
        source: std::io::Error,
    },
}

fn invalid(problem: impl Into<String>) -> ManifestError {
    ManifestError::Invalid {
        problem: problem.into(),
    }
}

impl ReleaseManifest {
    /// Builds a format 1 manifest: sorts the artifacts into canonical order and
    /// checks every rule.
    pub fn new(
        version: &str,
        channel: &str,
        released: &str,
        mut artifacts: Vec<Artifact>,
    ) -> Result<Self, ManifestError> {
        artifacts.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        let manifest = ReleaseManifest {
            format: MANIFEST_FORMAT,
            product: PRODUCT.into(),
            version: version.into(),
            channel: channel.into(),
            released: released.into(),
            artifacts,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// The exact bytes that are signed: compact JSON, fields in declaration order.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        serde_json::to_vec(self).map_err(|e| ManifestError::Unreadable {
            detail: e.to_string(),
        })
    }

    /// The readable copy: indented JSON with a final newline.
    pub fn to_readable_json(&self) -> Result<String, ManifestError> {
        let mut s = serde_json::to_string_pretty(self).map_err(|e| ManifestError::Unreadable {
            detail: e.to_string(),
        })?;
        s.push('\n');
        Ok(s)
    }

    /// Parses signed bytes and checks they are canonical and valid. Only
    /// [`verify_manifest`](crate::verify_manifest) calls this, after the signature.
    pub(crate) fn from_signed_bytes(bytes: &[u8]) -> Result<Self, ManifestError> {
        // Look at the format number alone first, so a manifest of a later format
        // is named as such rather than as unreadable.
        #[derive(Deserialize)]
        struct FormatOnly {
            format: Option<u32>,
        }
        if let Ok(FormatOnly {
            format: Some(format),
        }) = serde_json::from_slice::<FormatOnly>(bytes)
            && format != MANIFEST_FORMAT
        {
            return Err(ManifestError::UnsupportedFormat { format });
        }
        let manifest: ReleaseManifest =
            serde_json::from_slice(bytes).map_err(|e| ManifestError::Unreadable {
                detail: e.to_string(),
            })?;
        if manifest.format != MANIFEST_FORMAT {
            return Err(ManifestError::UnsupportedFormat {
                format: manifest.format,
            });
        }
        if manifest.to_canonical_bytes()? != bytes {
            return Err(ManifestError::NotCanonical);
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks every rule of format 1.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.format != MANIFEST_FORMAT {
            return Err(ManifestError::UnsupportedFormat {
                format: self.format,
            });
        }
        if self.product != PRODUCT {
            return Err(ManifestError::WrongProduct {
                product: printable_prefix(&self.product, 40),
            });
        }
        parse_release_version(&self.version).map_err(|e| invalid(e.to_string()))?;
        check_channel(&self.channel)?;
        parse_release_time(&self.released)?;
        if self.artifacts.is_empty() {
            return Err(invalid(
                "The update list names no release files, so it was refused.",
            ));
        }
        if self.artifacts.len() > MAX_ARTIFACTS {
            return Err(invalid(format!(
                "The update list names {} release files, more than the {MAX_ARTIFACTS} allowed, so it was refused.",
                self.artifacts.len()
            )));
        }
        for artifact in &self.artifacts {
            check_artifact(artifact)?;
        }
        for pair in self.artifacts.windows(2) {
            match pair[0].sort_key().cmp(&pair[1].sort_key()) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => {
                    return Err(invalid(format!(
                        "The update list names two {} files, so it was refused.",
                        pair[0].label()
                    )));
                }
                std::cmp::Ordering::Greater => return Err(ManifestError::NotCanonical),
            }
        }
        let mut names: Vec<String> = self
            .artifacts
            .iter()
            .map(|a| a.name.to_ascii_lowercase())
            .collect();
        names.sort();
        if names.windows(2).any(|p| p[0] == p[1]) {
            return Err(invalid(
                "The update list names the same file twice, so it was refused.",
            ));
        }
        Ok(())
    }

    /// The artifact of this kind for a computer of this system and processor type.
    /// An exact processor match wins over a universal build.
    pub fn artifact_for(&self, os: &str, arch: &str, kind: ArtifactKind) -> Option<&Artifact> {
        let mut candidates = self
            .artifacts
            .iter()
            .filter(|a| a.kind == kind && a.suits(os, arch));
        let first = candidates.next()?;
        if first.arch == arch {
            return Some(first);
        }
        candidates.find(|a| a.arch == arch).or(Some(first))
    }

    /// Every artifact for a computer of this system and processor type.
    pub fn artifacts_for<'a>(
        &'a self,
        os: &'a str,
        arch: &'a str,
    ) -> impl Iterator<Item = &'a Artifact> + 'a {
        self.artifacts.iter().filter(move |a| a.suits(os, arch))
    }

    /// The release time.
    pub fn released_at(&self) -> Option<OffsetDateTime> {
        parse_release_time(&self.released).ok()
    }

    /// "version 0.2.1 on the stable channel", for messages.
    pub fn describe(&self) -> String {
        describe_release(&self.version, &self.channel)
    }
}

pub(crate) fn describe_release(version: &str, channel: &str) -> String {
    format!(
        "version {} on the {} channel",
        printable_prefix(version, 40),
        printable_prefix(channel, 40)
    )
}

/// The trusted comment the release tool signs, which ties a signature to one
/// version and channel: `evani-link-release version=0.2.1 channel=stable`.
pub fn trusted_comment_for(version: &str, channel: &str) -> String {
    format!("{TRUSTED_COMMENT_TOOL} version={version} channel={channel}")
}

/// First word of every trusted comment the release tool writes.
pub const TRUSTED_COMMENT_TOOL: &str = "evani-link-release";

/// Checks that a signature's trusted comment names exactly this manifest's
/// version and channel. Other `key=value` words are allowed (they are signed too)
/// so a later release tool can add some; `version` and `channel` must each appear
/// exactly once.
pub(crate) fn check_trusted_comment(
    comment: &str,
    manifest: &ReleaseManifest,
) -> Result<(), ManifestError> {
    let mut words = comment.split_whitespace();
    if words.next() != Some(TRUSTED_COMMENT_TOOL) {
        return Err(ManifestError::NotFromReleaseTool);
    }
    let mut version = None;
    let mut channel = None;
    for word in words {
        let (key, value) = word
            .split_once('=')
            .ok_or(ManifestError::NotFromReleaseTool)?;
        let slot = match key {
            "version" => &mut version,
            "channel" => &mut channel,
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return Err(ManifestError::NotFromReleaseTool);
        }
    }
    let (Some(version), Some(channel)) = (version, channel) else {
        return Err(ManifestError::NotFromReleaseTool);
    };
    if version != manifest.version || channel != manifest.channel {
        return Err(ManifestError::SignatureForOtherRelease {
            signed: describe_release(version, channel),
            listed: manifest.describe(),
        });
    }
    Ok(())
}

/// Channel names: 1 to 32 characters, lower-case letters, digits and `-`,
/// starting with a letter (`stable`, `preview`, `test`).
pub fn check_channel(channel: &str) -> Result<(), ManifestError> {
    let ok = !channel.is_empty()
        && channel.len() <= MAX_CHANNEL_LEN
        && channel.starts_with(|c: char| c.is_ascii_lowercase())
        && channel
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "\"{}\" is not a valid channel name. Use lower-case letters, digits and dashes, for example \"stable\".",
            printable_prefix(channel, 40)
        )))
    }
}

/// Formats a time as a release time (UTC, whole seconds).
pub fn format_release_time(at: OffsetDateTime) -> Result<String, ManifestError> {
    let utc = at
        .to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .map_err(|_| invalid("The release time could not be written."))?;
    utc.format(RELEASE_TIME_FORMAT)
        .map_err(|_| invalid("The release time could not be written."))
}

/// The current time as a release time.
pub fn release_time_now() -> Result<String, ManifestError> {
    format_release_time(OffsetDateTime::now_utc())
}

/// Parses a release time; only the exact canonical form is accepted.
pub fn parse_release_time(text: &str) -> Result<OffsetDateTime, ManifestError> {
    let bad = || {
        invalid(format!(
            "\"{}\" is not a valid release time. Write it like 2026-11-15T12:00:00Z (UTC).",
            printable_prefix(text, 40)
        ))
    };
    let parsed = time::PrimitiveDateTime::parse(text, RELEASE_TIME_FORMAT)
        .map_err(|_| bad())?
        .assume_utc();
    // Refuse anything that does not write back to the same text.
    if format_release_time(parsed).ok().as_deref() != Some(text) {
        return Err(bad());
    }
    Ok(parsed)
}

fn is_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 16
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// Windows device names that cannot be file names on any folder.
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// True for a plain file name that is safe on Windows and macOS: letters, digits,
/// `.`, `-`, `_`, `+`; no folders; not starting with `.` or `-`; not a device name.
pub fn is_safe_file_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return false;
    }
    if name.starts_with(['.', '-']) || name.ends_with('.') || name.contains("..") {
        return false;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    !RESERVED_NAMES.contains(&stem.as_str())
}

fn check_artifact(a: &Artifact) -> Result<(), ManifestError> {
    if !is_identifier(&a.os) || !is_identifier(&a.arch) {
        return Err(invalid(
            "The update list names a system or processor type in an unknown form, so it was refused.",
        ));
    }
    if !is_safe_file_name(&a.name) {
        return Err(invalid(format!(
            "The update list names a release file with an unsafe name (\"{}\"), so it was refused.",
            printable_prefix(&a.name, 60)
        )));
    }
    if a.size == 0 || a.size > MAX_ARTIFACT_SIZE {
        return Err(invalid(format!(
            "The update list gives the file {} a size of {} bytes, which is not allowed, so it was refused.",
            a.name, a.size
        )));
    }
    if !is_hex64(&a.blake3) || !is_hex64(&a.sha256) {
        return Err(invalid(format!(
            "The update list gives the file {} a checksum in the wrong form, so it was refused.",
            a.name
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn artifact(os: &str, arch: &str, kind: ArtifactKind, name: &str) -> Artifact {
        Artifact {
            os: os.into(),
            arch: arch.into(),
            kind,
            name: name.into(),
            size: 10,
            blake3: "ab".repeat(32),
            sha256: "cd".repeat(32),
        }
    }

    fn sample() -> ReleaseManifest {
        ReleaseManifest::new(
            "0.2.1",
            "stable",
            "2026-11-15T12:00:00Z",
            vec![
                artifact(
                    "windows",
                    "x86_64",
                    ArtifactKind::Installer,
                    "Evani.Link_0.2.1_x64-setup.exe",
                ),
                artifact(
                    "macos",
                    "universal",
                    ArtifactKind::Installer,
                    "Evani.Link_0.2.1_universal.dmg",
                ),
                artifact(
                    "macos",
                    "aarch64",
                    ArtifactKind::AppArchive,
                    "Evani.Link_0.2.1_aarch64.app.tar.gz",
                ),
                artifact(
                    "macos",
                    "universal",
                    ArtifactKind::AppArchive,
                    "Evani.Link_0.2.1_universal.app.tar.gz",
                ),
            ],
        )
        .unwrap()
    }

    #[test]
    fn new_sorts_artifacts_and_round_trips_canonically() {
        let m = sample();
        let order: Vec<String> = m.artifacts.iter().map(Artifact::label).collect();
        assert_eq!(
            order,
            [
                "macos/aarch64 app-archive",
                "macos/universal installer",
                "macos/universal app-archive",
                "windows/x86_64 installer",
            ]
        );
        let bytes = m.to_canonical_bytes().unwrap();
        assert!(!bytes.contains(&b'\n'));
        assert!(bytes.starts_with(br#"{"format":1,"product":"evani-link","version":"0.2.1""#));
        assert_eq!(ReleaseManifest::from_signed_bytes(&bytes).unwrap(), m);
    }

    #[test]
    fn readable_copy_has_the_same_content() {
        let m = sample();
        let readable = m.to_readable_json().unwrap();
        assert!(readable.contains("\n  \"version\": \"0.2.1\""));
        let back: ReleaseManifest = serde_json::from_str(&readable).unwrap();
        assert_eq!(back, m);
        // But the readable copy is not what is signed.
        assert!(matches!(
            ReleaseManifest::from_signed_bytes(readable.as_bytes()),
            Err(ManifestError::NotCanonical)
        ));
    }

    #[test]
    fn non_canonical_forms_are_refused() {
        let bytes = sample().to_canonical_bytes().unwrap();
        let text = String::from_utf8(bytes).unwrap();
        for variant in [
            format!("{text}\n"),
            format!(" {text}"),
            text.replacen("\"version\":\"0.2.1\"", "\"version\":\"0.2\\u002e1\"", 1),
            text.replacen("{\"format\":1,", "{\"format\":1 ,", 1),
        ] {
            assert!(
                matches!(
                    ReleaseManifest::from_signed_bytes(variant.as_bytes()),
                    Err(ManifestError::NotCanonical)
                ),
                "{variant}"
            );
        }
        // Unsorted artifacts.
        let mut m = sample();
        m.artifacts.swap(0, 3);
        let bytes = m.to_canonical_bytes().unwrap();
        assert!(matches!(
            ReleaseManifest::from_signed_bytes(&bytes),
            Err(ManifestError::NotCanonical)
        ));
    }

    #[test]
    fn unknown_fields_and_duplicates_are_refused() {
        let text = String::from_utf8(sample().to_canonical_bytes().unwrap()).unwrap();
        let extra = text.replacen("{\"format\":1,", "{\"format\":1,\"extra\":true,", 1);
        assert!(matches!(
            ReleaseManifest::from_signed_bytes(extra.as_bytes()),
            Err(ManifestError::Unreadable { .. })
        ));
        let dup = text.replacen(
            "\"version\":\"0.2.1\",",
            "\"version\":\"0.2.1\",\"version\":\"9.9.9\",",
            1,
        );
        assert!(matches!(
            ReleaseManifest::from_signed_bytes(dup.as_bytes()),
            Err(ManifestError::Unreadable { .. })
        ));
        let kind = text.replacen("\"installer\"", "\"script\"", 1);
        assert!(ReleaseManifest::from_signed_bytes(kind.as_bytes()).is_err());
    }

    #[test]
    fn other_formats_and_products_are_refused() {
        let mut m = sample();
        m.format = 2;
        let bytes = m.to_canonical_bytes().unwrap();
        assert!(matches!(
            ReleaseManifest::from_signed_bytes(&bytes),
            Err(ManifestError::UnsupportedFormat { format: 2 })
        ));
        let mut m = sample();
        m.product = "evani-app".into();
        let bytes = m.to_canonical_bytes().unwrap();
        let err = ReleaseManifest::from_signed_bytes(&bytes).unwrap_err();
        assert_eq!(
            err.to_string(),
            "The update list is for \"evani-app\", not for Evani.Link, so it was refused."
        );
    }

    #[test]
    fn rules_for_fields() {
        let ok = artifact("windows", "x86_64", ArtifactKind::Installer, "a.exe");
        let build =
            |a: Artifact| ReleaseManifest::new("0.2.1", "stable", "2026-11-15T12:00:00Z", vec![a]);
        assert!(build(ok.clone()).is_ok());
        for name in [
            "",
            "../a.exe",
            "dir/a.exe",
            "dir\\a.exe",
            ".hidden",
            "-rf",
            "a b.exe",
            "CON.exe",
            "nul",
            "a..exe",
            "trailing.",
            "é.exe",
        ] {
            let mut a = ok.clone();
            a.name = name.into();
            assert!(build(a).is_err(), "{name:?}");
        }
        let mut a = ok.clone();
        a.size = 0;
        assert!(build(a).is_err());
        let mut a = ok.clone();
        a.size = MAX_ARTIFACT_SIZE + 1;
        assert!(build(a).is_err());
        let mut a = ok.clone();
        a.blake3 = "AB".repeat(32);
        assert!(build(a).is_err());
        let mut a = ok.clone();
        a.sha256 = "cd".repeat(31);
        assert!(build(a).is_err());
        let mut a = ok.clone();
        a.os = "Windows".into();
        assert!(build(a).is_err());
        let mut a = ok.clone();
        a.arch = "x86 64".into();
        assert!(build(a).is_err());
        assert!(ReleaseManifest::new("0.2.1", "stable", "2026-11-15T12:00:00Z", vec![]).is_err());
        assert!(
            ReleaseManifest::new("v0.2.1", "stable", "2026-11-15T12:00:00Z", vec![ok.clone()])
                .is_err()
        );
        assert!(
            ReleaseManifest::new("0.2.1", "Stable", "2026-11-15T12:00:00Z", vec![ok.clone()])
                .is_err()
        );
        assert!(
            ReleaseManifest::new("0.2.1", "a b", "2026-11-15T12:00:00Z", vec![ok.clone()]).is_err()
        );
        for t in [
            "2026-11-15 12:00:00Z",
            "2026-11-15T12:00:00",
            "2026-11-15T12:00:00+01:00",
            "2026-11-15T12:00:00.5Z",
            "2026-13-15T12:00:00Z",
            "26-11-15T12:00:00Z",
        ] {
            assert!(
                ReleaseManifest::new("0.2.1", "stable", t, vec![ok.clone()]).is_err(),
                "{t}"
            );
        }
        let too_many: Vec<Artifact> = (0..=MAX_ARTIFACTS)
            .map(|i| {
                artifact(
                    "windows",
                    &format!("a{i}"),
                    ArtifactKind::Installer,
                    &format!("f{i}.exe"),
                )
            })
            .collect();
        assert!(ReleaseManifest::new("0.2.1", "stable", "2026-11-15T12:00:00Z", too_many).is_err());
    }

    #[test]
    fn duplicates_are_refused() {
        let a = artifact("windows", "x86_64", ArtifactKind::Installer, "a.exe");
        let b = artifact("windows", "x86_64", ArtifactKind::Installer, "b.exe");
        let err = ReleaseManifest::new("0.2.1", "stable", "2026-11-15T12:00:00Z", vec![a, b])
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("two windows/x86_64 installer files")
        );
        let a = artifact("windows", "x86_64", ArtifactKind::Installer, "a.exe");
        let b = artifact("windows", "aarch64", ArtifactKind::Installer, "A.EXE");
        assert!(
            ReleaseManifest::new("0.2.1", "stable", "2026-11-15T12:00:00Z", vec![a, b]).is_err()
        );
    }

    #[test]
    fn artifact_lookup_prefers_exact_processor() {
        let m = sample();
        let pick = |os, arch, kind| m.artifact_for(os, arch, kind).map(|a| a.name.as_str());
        assert_eq!(
            pick("windows", "x86_64", ArtifactKind::Installer),
            Some("Evani.Link_0.2.1_x64-setup.exe")
        );
        assert_eq!(pick("windows", "aarch64", ArtifactKind::Installer), None);
        assert_eq!(
            pick("macos", "x86_64", ArtifactKind::Installer),
            Some("Evani.Link_0.2.1_universal.dmg")
        );
        assert_eq!(
            pick("macos", "aarch64", ArtifactKind::AppArchive),
            Some("Evani.Link_0.2.1_aarch64.app.tar.gz")
        );
        assert_eq!(
            pick("macos", "x86_64", ArtifactKind::AppArchive),
            Some("Evani.Link_0.2.1_universal.app.tar.gz")
        );
        assert_eq!(m.artifacts_for("macos", "aarch64").count(), 3);
    }

    #[test]
    fn trusted_comment_rules() {
        let m = sample();
        let ok = trusted_comment_for("0.2.1", "stable");
        assert_eq!(ok, "evani-link-release version=0.2.1 channel=stable");
        assert!(check_trusted_comment(&ok, &m).is_ok());
        assert!(
            check_trusted_comment(
                "evani-link-release channel=stable version=0.2.1 timestamp=1",
                &m
            )
            .is_ok()
        );
        let err = check_trusted_comment(&trusted_comment_for("0.2.0", "stable"), &m).unwrap_err();
        assert_eq!(
            err.to_string(),
            "The signature was made for version 0.2.0 on the stable channel, but the update list is for version 0.2.1 on the stable channel, so it was refused."
        );
        assert!(matches!(
            check_trusted_comment(&trusted_comment_for("0.2.1", "preview"), &m),
            Err(ManifestError::SignatureForOtherRelease { .. })
        ));
        for bad in [
            "",
            "timestamp:1700000000\tfile:manifest.json",
            "evani-link-release",
            "evani-link-release version=0.2.1",
            "evani-link-release version=0.2.1 version=0.2.1 channel=stable",
            "evani-link-release version=0.2.1 channel=stable channel=stable",
            "evani-link-release version=0.2.1 channel=stable junk",
            "other-tool version=0.2.1 channel=stable",
        ] {
            assert!(
                matches!(
                    check_trusted_comment(bad, &m),
                    Err(ManifestError::NotFromReleaseTool)
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn release_time_round_trip() {
        let t = parse_release_time("2026-11-15T12:34:56Z").unwrap();
        assert_eq!(format_release_time(t).unwrap(), "2026-11-15T12:34:56Z");
        let now = release_time_now().unwrap();
        assert!(parse_release_time(&now).is_ok());
        assert_eq!(
            sample().released_at(),
            Some(t.replace_time(time::macros::time!(12:00:00)))
        );
    }
}
