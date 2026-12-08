use crate::{Error, platform};
use std::io;
use std::path::{Path, PathBuf};

/// Removes the file, symbolic link or directory tree at `path`, as `rm -rf` does.
///
/// A missing `path` is not an error.
/// A symbolic link is removed itself, never what it points to, also when `path` ends in a
/// separator or `.`, as in `link/` or `link/.`.
/// Such a spelling must still resolve, so `file/` fails rather than remove the file.
/// For `.`, `..`, a path ending in `..` or a root, the outcome is whatever the OS does.
///
/// On Windows, a removal that fails because access is denied, a directory is not empty yet, or
/// another process holds a file open, is retried after 300, 600 and 900 ms, as in `@actions/io`.
/// Read-only files are removed on NTFS and other file systems with POSIX deletion, but not on
/// file systems without it, such as FAT32.
///
/// # Errors
///
/// Returns [`Error::Remove`] when something at `path` cannot be removed, or `path` does not
/// resolve as written.
pub async fn rm_rf(path: impl AsRef<Path>) -> Result<(), Error> {
    let path = path.as_ref();
    let remove_error = |source| Error::Remove {
        path: path.to_path_buf(),
        source,
    };
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(remove_error(err)),
    }
    // The OS resolves `link/` to the directory behind the link, so remove the entry by its plain
    // name, which only drops trailing separators and `.` from a path that resolved as written.
    let entry: PathBuf = path.components().collect();
    match platform::remove(&entry).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(remove_error(err)),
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

    #[tokio::test]
    async fn removes_a_directory_spelled_with_a_trailing_separator() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("file.txt"), "contents");

        let mut spelled = dir.clone().into_os_string();
        spelled.push(std::path::MAIN_SEPARATOR_STR);
        rm_rf(&spelled).await.expect("remove directory");
        assert!(!dir.exists());
    }
}
