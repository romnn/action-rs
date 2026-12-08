//! Fixtures shared by the tests of this crate.

use std::path::{Path, PathBuf};

/// A temporary directory to build a tree in, removed with its contents when dropped.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("action-glob-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).expect("create temporary directory");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// Returns the path of `relative`, whose components are separated by `/`.
    pub(crate) fn join(&self, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(self.0.clone(), |path, name| path.join(name))
    }

    /// Creates the file `relative` holding `contents`, and the directories above it.
    pub(crate) fn file(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.join(relative);
        let parent = path.parent().expect("file has a parent");
        std::fs::create_dir_all(parent).expect("create parent directories");
        std::fs::write(&path, contents).expect("write file");
        path
    }

    /// Creates the directory `relative` and the directories above it.
    pub(crate) fn dir(&self, relative: &str) -> PathBuf {
        let path = self.join(relative);
        std::fs::create_dir_all(&path).expect("create directory");
        path
    }

    /// Returns a pattern for `relative` below this directory.
    pub(crate) fn pattern(&self, relative: &str) -> String {
        format!("{}/{relative}", self.0.display())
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

/// Creates a symbolic link at `link` to `target`, and returns whether the platform permits it, so
/// a test can skip itself where it does not.
///
/// Windows permits symbolic links only to administrators and in developer mode.
pub(crate) fn symlink(target: &Path, link: &Path) -> bool {
    cfg_select! {
        windows => {
            const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
            let created = if target.is_dir() {
                std::os::windows::fs::symlink_dir(target, link)
            } else {
                std::os::windows::fs::symlink_file(target, link)
            };
            match created {
                Ok(()) => true,
                Err(err) if err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                    eprintln!("skipped: symbolic links are not permitted");
                    false
                }
                Err(err) => panic!("create symbolic link: {err}"),
            }
        }
        _ => {
            std::os::unix::fs::symlink(target, link).expect("create symbolic link");
            true
        }
    }
}
