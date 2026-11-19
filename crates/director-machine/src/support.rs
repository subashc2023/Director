//! Helpers shared by the tests of several modules.

use std::path::{Path, PathBuf};

/// Folders `a`, `b` and `with space` in a temporary directory, resolved.
pub(crate) fn folders() -> (tempfile::TempDir, [PathBuf; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let made = ["a", "b", "with space"].map(|name| {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        dunce::canonicalize(dir.path().join(name)).unwrap()
    });
    (dir, made)
}

pub(crate) fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}
