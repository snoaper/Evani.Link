//! Version comparison for updates.
//!
//! SPEC 3.2 (the same-version rule) and SPEC 3.3 ("the newer version always wins;
//! a laptop is never downgraded"); BUILD-PLAN M9a, "Version comparison with
//! pre-release ordering; never a downgrade".
//!
//! Versions follow Semantic Versioning 2.0.0, including its pre-release ordering
//! (`0.2.0-rc.1 < 0.2.0 < 0.2.1`). Build metadata (`+...`) is refused: two builds
//! that differ only in build metadata would count as "the same version" under
//! SemVer, which would break the exact-match rule of SPEC 3.2.

use std::cmp::Ordering;
use std::fmt;

pub use semver::Version;

/// Longest version text accepted. Real versions are a dozen characters.
pub const MAX_VERSION_LEN: usize = 64;

/// A version text that is not a valid Evani.Link release version.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "\"{shown}\" is not a valid Evani.Link version. A version looks like 0.2.1, or 0.2.1-rc.1 for a test release."
)]
pub struct VersionError {
    shown: String,
}

impl VersionError {
    fn new(text: &str) -> Self {
        VersionError {
            shown: printable_prefix(text, 40),
        }
    }
}

/// Parses a release version: `MAJOR.MINOR.PATCH`, optionally `-pre.release`, no
/// build metadata, no leading `v`, no spaces.
pub fn parse_release_version(text: &str) -> Result<Version, VersionError> {
    if text.is_empty() || text.len() > MAX_VERSION_LEN {
        return Err(VersionError::new(text));
    }
    let version = Version::parse(text).map_err(|_| VersionError::new(text))?;
    if !version.build.is_empty() {
        return Err(VersionError::new(text));
    }
    Ok(version)
}

/// What to do with an offered version, compared with the one this computer runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdateDecision {
    /// The offered version is newer: it may be installed (after every other check
    /// of SPEC 3.4 passes).
    Update,
    /// Already on this version: nothing to do (a no-op, not an error).
    SameVersion,
    /// The offered version is older: refused. Evani.Link never downgrades.
    Downgrade,
}

/// The result of comparing the running version with an offered one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionCheck {
    pub current: Version,
    pub offered: Version,
    pub decision: UpdateDecision,
}

impl VersionCheck {
    /// True only for [`UpdateDecision::Update`].
    pub fn may_install(&self) -> bool {
        self.decision == UpdateDecision::Update
    }

    /// A plain sentence for the user and the log.
    pub fn message(&self) -> String {
        match self.decision {
            UpdateDecision::Update => format!(
                "Version {} is newer than version {} on this computer, so it can be installed.",
                self.offered, self.current
            ),
            UpdateDecision::SameVersion => format!(
                "This computer already runs version {}, so there is nothing to install.",
                self.current
            ),
            UpdateDecision::Downgrade => format!(
                "Version {} is older than version {} on this computer. Evani.Link never goes back to an older version, so the update was refused.",
                self.offered, self.current
            ),
        }
    }
}

impl fmt::Display for VersionCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// Compares the version this computer runs with an offered one (SPEC 3.3).
///
/// Both must be valid release versions ([`parse_release_version`]).
pub fn compare_for_update(current: &str, offered: &str) -> Result<VersionCheck, VersionError> {
    let current = parse_release_version(current)?;
    let offered = parse_release_version(offered)?;
    Ok(compare_versions(current, offered))
}

/// Like [`compare_for_update`] for versions that are already parsed.
pub fn compare_versions(current: Version, offered: Version) -> VersionCheck {
    // Build metadata is refused at parse time, so precedence and full order agree;
    // precedence is used to follow SemVer 2.0.0 section 11 to the letter.
    let decision = match offered.cmp_precedence(&current) {
        Ordering::Greater => UpdateDecision::Update,
        Ordering::Equal => UpdateDecision::SameVersion,
        Ordering::Less => UpdateDecision::Downgrade,
    };
    VersionCheck {
        current,
        offered,
        decision,
    }
}

/// At most `max` characters of `text`, with control characters replaced, for
/// quoting untrusted text inside a sentence.
pub(crate) fn printable_prefix(text: &str, max: usize) -> String {
    let mut out: String = text
        .chars()
        .take(max)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide(current: &str, offered: &str) -> UpdateDecision {
        match compare_for_update(current, offered) {
            Ok(check) => check.decision,
            Err(e) => panic!("{current} / {offered}: {e}"),
        }
    }

    #[test]
    fn pc2_newer_version_is_an_update() {
        assert_eq!(decide("0.2.0", "0.2.1"), UpdateDecision::Update);
        assert_eq!(decide("0.2.9", "0.3.0"), UpdateDecision::Update);
        assert_eq!(decide("0.9.9", "1.0.0"), UpdateDecision::Update);
        // Numeric, not text, comparison.
        assert_eq!(decide("0.2.9", "0.2.10"), UpdateDecision::Update);
    }

    #[test]
    fn pc2_downgrade_is_refused() {
        let check = compare_for_update("0.2.1", "0.2.0").unwrap();
        assert_eq!(check.decision, UpdateDecision::Downgrade);
        assert!(!check.may_install());
        assert!(
            check
                .message()
                .contains("never goes back to an older version")
        );
        assert_eq!(decide("1.0.0", "0.9.9"), UpdateDecision::Downgrade);
        assert_eq!(decide("0.2.10", "0.2.9"), UpdateDecision::Downgrade);
        // From a final release back to its own release candidate is a downgrade.
        assert_eq!(decide("0.2.0", "0.2.0-rc.1"), UpdateDecision::Downgrade);
    }

    #[test]
    fn pc2_same_version_is_a_no_op() {
        let check = compare_for_update("0.2.1", "0.2.1").unwrap();
        assert_eq!(check.decision, UpdateDecision::SameVersion);
        assert!(!check.may_install());
        assert_eq!(
            check.message(),
            "This computer already runs version 0.2.1, so there is nothing to install."
        );
        assert_eq!(
            decide("0.2.0-rc.1", "0.2.0-rc.1"),
            UpdateDecision::SameVersion
        );
    }

    #[test]
    fn pc2_prerelease_ordering_rc_then_final_then_patch() {
        // The order named in the milestone: 0.2.0-rc.1 < 0.2.0 < 0.2.1.
        assert_eq!(decide("0.2.0-rc.1", "0.2.0"), UpdateDecision::Update);
        assert_eq!(decide("0.2.0", "0.2.1"), UpdateDecision::Update);
        assert_eq!(decide("0.2.0-rc.1", "0.2.1"), UpdateDecision::Update);
        assert_eq!(decide("0.2.1", "0.2.0-rc.1"), UpdateDecision::Downgrade);
    }

    #[test]
    fn pc2_prerelease_ordering_follows_semver_section_11() {
        // The example chain of SemVer 2.0.0, section 11, each newer than the last.
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1-rc.1",
            "1.0.1",
        ];
        for pair in chain.windows(2) {
            assert_eq!(decide(pair[0], pair[1]), UpdateDecision::Update, "{pair:?}");
            assert_eq!(
                decide(pair[1], pair[0]),
                UpdateDecision::Downgrade,
                "{pair:?}"
            );
        }
    }

    #[test]
    fn update_message_is_a_plain_sentence() {
        let check = compare_for_update("0.2.0", "0.2.1").unwrap();
        assert!(check.may_install());
        assert_eq!(
            check.message(),
            "Version 0.2.1 is newer than version 0.2.0 on this computer, so it can be installed."
        );
    }

    #[test]
    fn malformed_versions_are_refused() {
        for bad in [
            "",
            "v0.2.1",
            "0.2",
            "0.2.1.4",
            " 0.2.1",
            "0.2.1 ",
            "00.2.1",
            "0.2.1+build.5",
            "0.2.1-",
            "0.2.1-rc.01",
            "zero.two.one",
            "0.2.1\n",
        ] {
            let err = parse_release_version(bad).unwrap_err();
            assert!(
                err.to_string()
                    .contains("is not a valid Evani.Link version")
            );
        }
        let long = format!("0.2.1-{}", "a".repeat(MAX_VERSION_LEN));
        assert!(parse_release_version(&long).is_err());
        assert!(compare_for_update("0.2.0", "latest").is_err());
        assert!(compare_for_update("current", "0.2.0").is_err());
    }

    #[test]
    fn error_text_quotes_untrusted_input_safely() {
        let err = parse_release_version("0.2.1\u{1b}[31m").unwrap_err();
        assert!(!err.to_string().contains('\u{1b}'));
        let err = parse_release_version(&"9".repeat(200)).unwrap_err();
        assert!(err.to_string().chars().count() < 200);
    }
}
