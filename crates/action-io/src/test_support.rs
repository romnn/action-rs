//! Fixtures shared by the tests of this crate.

use std::path::{Path, PathBuf};

/// A fresh directory under the temporary directory, removed with everything in it when dropped.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("action-io-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).expect("create temporary directory");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let removed = std::fs::remove_dir_all(&self.0);
        // A second panic while a failed test unwinds would abort and hide its message.
        if !std::thread::panicking() {
            removed.expect("remove temporary directory");
        }
    }
}

/// Writes `contents` to the file `path`, creating its missing parents.
pub(crate) fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent directories");
    }
    std::fs::write(path, contents).expect("write file");
}

/// Reads the file `path` as text.
pub(crate) fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read file")
}
