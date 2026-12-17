//! Which build of Evani.Link this is (the version alone is not enough: see
//! `link/README.md`, "Versions"). Filled in by `build.rs` when the program is built.

/// The product version (the workspace version in `link/Cargo.toml`). This is also the
/// version two computers compare when they connect.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The short git commit this program was built from (`+changes` after it when the
/// working copy had uncommitted edits).
pub const COMMIT: &str = env!("EVANI_BUILD_COMMIT_SHORT");

/// When this program was built (UTC).
pub const DATE: &str = env!("EVANI_BUILD_DATE_UTC");

/// The build line shown in About and `evani-link status`, for example
/// `build 22bd8a2, 2026-11-16 14:05 UTC`.
pub fn summary() -> String {
    format!("build {COMMIT}, {DATE}")
}

/// Version and build in one line, for example
/// `0.2.1 (build 22bd8a2, 2026-11-16 14:05 UTC)`.
pub fn full() -> String {
    format!("{VERSION} ({})", summary())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_build_line_names_the_commit_and_the_date() {
        assert!(!COMMIT.is_empty() && !DATE.is_empty());
        assert!(DATE.ends_with(" UTC") || DATE.len() > 4, "{DATE}");
        let s = summary();
        assert!(s.contains(COMMIT) && s.contains(DATE), "{s}");
        assert!(full().starts_with(VERSION));
    }
}
