//! Fixtures shared by the tests of this crate.

use std::path::{Path, PathBuf};

/// A file as the runner creates for a file command or the job summary, removed when dropped.
pub(crate) struct TempFile(PathBuf);

impl TempFile {
    /// Creates the file holding `contents`.
    pub(crate) fn new(contents: &str) -> Self {
        let path = std::env::temp_dir().join(format!("action-core-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, contents).expect("create temporary file");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn contents(&self) -> String {
        std::fs::read_to_string(&self.0).expect("read temporary file")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let removed = std::fs::remove_file(&self.0);
        // A second panic while a failed test unwinds would abort and hide its message.
        if !std::thread::panicking() {
            removed.expect("remove temporary file");
        }
    }
}
