use crate::{Error, platform};
use std::io;
use std::path::{Path, PathBuf};

/// Removes the file, symbolic link or directory tree at `path`, as `rm -rf` does.
///
/// A missing `path` is not an error.
/// A symbolic link is removed itself, never what it points to, even when `path` ends in a
/// separator, as in `link/`.
///
/// On Windows, a removal that fails because another process holds the file open or because access
/// is denied is retried three times, 300 ms apart, as in `@actions/io`.
/// Before each retry after a denied access, the read-only attribute is cleared from `path` and
/// everything in it.
///
/// # Errors
///
/// Returns [`Error::Remove`] when something at `path` cannot be removed.
pub async fn rm_rf(path: impl AsRef<Path>) -> Result<(), Error> {
    let path = path.as_ref();
    // Rebuild the path from its components, which drops a trailing separator.
    // The OS resolves `link/` to the directory the link points to, and would empty it.
    let entry: PathBuf = path.components().collect();
    match platform::remove(&entry).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Remove {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::rm_rf;
    use crate::test_support::{TempDir, write};

    #[tokio::test]
    async fn removes_a_file() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        write(&file, "contents");

        rm_rf(&file).await.expect("remove file");
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn removes_a_directory_tree() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("a.txt"), "a");
        write(&dir.join("nested").join("b.txt"), "b");

        rm_rf(&dir).await.expect("remove directory");
        assert!(!dir.exists());
        assert!(temp.path().is_dir());
    }

    #[tokio::test]
    async fn ignores_a_missing_path() {
        let temp = TempDir::new();

        rm_rf(temp.path().join("missing"))
            .await
            .expect("remove missing path");
    }
}
