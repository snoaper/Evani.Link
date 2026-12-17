//! Test helpers. Test files live under the project's `.evani/tmp/link-agent/` folder
//! (BUILD-PLAN section 1, shared-PC rules) and are deleted when the guard drops.

use std::path::PathBuf;

/// The folder all of this crate's test files go in.
pub(crate) fn test_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join(".evani")
        .join("tmp")
        .join("link-agent")
}

/// A fresh, empty folder that is deleted when the returned guard drops.
pub(crate) fn test_dir() -> tempfile::TempDir {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create the test folder");
    tempfile::Builder::new()
        .prefix("unit-")
        .tempdir_in(root)
        .expect("create a temporary test folder")
}
