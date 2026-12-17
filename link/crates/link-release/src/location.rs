//! Where a release secret key may live.
//!
//! BUILD-PLAN M9a and D6: the secret key is made "outside the repository". The
//! tool refuses any folder inside a Rust project (a folder with a `Cargo.toml` in
//! it or above it), which covers this repository's `link/` workspace wherever it
//! is checked out, and the source tree this tool was built from.

use std::path::{Component, Path, PathBuf};

use crate::error::ReleaseError;

/// Resolves `dir` to a full path (following links for the part that exists) and
/// refuses it if it is inside a Rust project. The folder need not exist yet.
pub fn check_key_folder(dir: &Path) -> Result<PathBuf, ReleaseError> {
    let resolved = resolve(dir)?;
    if let Some(project) = enclosing_code_folder(&resolved) {
        return Err(ReleaseError::KeyInsideCodeFolder {
            folder: display_path(&resolved),
            project: display_path(&project),
        });
    }
    Ok(resolved)
}

/// The nearest folder at or above `path` that is a Rust project, if any.
pub fn enclosing_code_folder(path: &Path) -> Option<PathBuf> {
    if let Some(found) = path.ancestors().find(|a| a.join("Cargo.toml").is_file()) {
        return Some(found.to_path_buf());
    }
    // The workspace this tool was built from, in case its Cargo.toml is hidden
    // from us (for example while another program holds it).
    let built_from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let built_from = std::fs::canonicalize(built_from).ok()?;
    path.starts_with(&built_from).then_some(built_from)
}

/// A full, link-free path for `dir`: relative paths start at the current folder,
/// `.` and `..` are resolved by name, and the longest part that exists is
/// canonicalised.
pub fn resolve(dir: &Path) -> Result<PathBuf, ReleaseError> {
    let unclear = || ReleaseError::UnclearFolder {
        path: display_path(dir),
    };
    let absolute = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| ReleaseError::io("find the current folder for", dir, e))?
            .join(dir)
    };
    let mut lexical = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !lexical.pop() {
                    return Err(unclear());
                }
            }
            other => lexical.push(other.as_os_str()),
        }
    }
    let mut existing = lexical.clone();
    let mut missing = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&existing) {
            let mut out = canonical;
            for name in missing.iter().rev() {
                out.push(name);
            }
            return Ok(out);
        }
        let name = existing.file_name().ok_or_else(unclear)?.to_os_string();
        missing.push(name);
        if !existing.pop() {
            return Err(unclear());
        }
    }
}

/// A path as people expect to read it: without Windows' `\\?\` prefix.
pub fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_dir() -> PathBuf {
        std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
    }

    #[test]
    fn refuses_the_workspace_and_any_folder_inside_it() {
        let link = link_dir();
        for dir in [
            link.clone(),
            link.join("crates/link-update/keys"),
            link.join("not-yet-made/keys"),
            link.join("crates/../docs/secret"),
        ] {
            match check_key_folder(&dir) {
                Err(ReleaseError::KeyInsideCodeFolder { project, .. }) => {
                    assert!(!project.starts_with(r"\\?\"));
                }
                other => panic!("{}: expected a refusal, got {other:?}", dir.display()),
            }
        }
    }

    #[test]
    fn allows_the_test_folder_outside_the_workspace() {
        let tmp = link_dir().join("../.evani/tmp/link-release/not-made-yet/keys");
        let resolved = check_key_folder(&tmp).expect("outside every Rust project");
        assert!(resolved.ends_with("link-release/not-made-yet/keys"));
        assert!(!resolved.to_string_lossy().contains(".."));
    }

    #[test]
    fn display_path_drops_the_verbatim_prefix() {
        assert_eq!(display_path(Path::new(r"\\?\C:\keys")), r"C:\keys");
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\nas\share")),
            r"\\nas\share"
        );
        assert_eq!(display_path(Path::new("/Volumes/USB")), "/Volumes/USB");
    }
}
