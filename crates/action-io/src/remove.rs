use crate::{Error, platform};
use std::fs::FileType;
use std::io;
use std::path::Path;

/// Removes the file, symbolic link or directory tree at `path`, as `rm -rf` does.
///
/// A missing `path` is not an error.
/// A symbolic link is removed itself, never what it points to.
///
/// On Windows, the standard library retries removing an entry that another process briefly holds
/// open, which is what the retries of `@actions/io` are for.
///
/// # Errors
///
/// Returns [`Error::Remove`] when something at `path` cannot be removed.
pub async fn rm_rf(path: impl AsRef<Path>) -> Result<(), Error> {
    let path = path.as_ref();
    match remove(path).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Remove {
            path: path.to_path_buf(),
            source,
        }),
    }
}

async fn remove(path: &Path) -> io::Result<()> {
    let file_type = tokio::fs::symlink_metadata(path).await?.file_type();
    if file_type.is_dir() {
        tokio::fs::remove_dir_all(path).await
    } else {
        remove_entry(path, file_type).await
    }
}

/// Removes the file or symbolic link `path` of type `file_type`.
///
/// A directory fails to be removed, so its contents are never lost.
pub(crate) async fn remove_entry(path: &Path, file_type: FileType) -> io::Result<()> {
    // Windows removes a link to a directory like a directory.
    if platform::is_dir_link(file_type) {
        tokio::fs::remove_dir(path).await
    } else {
        tokio::fs::remove_file(path).await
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
