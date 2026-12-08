use crate::Error;
use std::path::Path;

/// Creates the directory `path` and every missing parent.
///
/// An existing directory is left as it is.
///
/// # Errors
///
/// - [`Error::EmptyPath`] when `path` is empty, which the standard library would accept as done.
/// - [`Error::CreateDir`] when a directory cannot be created, for example because `path` or one of
///   its parents is a file.
pub async fn mkdir_p(path: impl AsRef<Path>) -> Result<(), Error> {
    let path = path.as_ref();
    if path.as_os_str().is_empty() {
        return Err(Error::EmptyPath);
    }
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|source| Error::CreateDir {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::mkdir_p;
    use crate::Error;
    use crate::test_support::TempDir;

    #[tokio::test]
    async fn creates_nested_directories() {
        let temp = TempDir::new();
        let nested = temp.path().join("a").join("b").join("c");

        mkdir_p(&nested).await.expect("create nested directories");
        assert!(nested.is_dir());

        // A second call finds the directories in place and succeeds.
        mkdir_p(&nested).await.expect("create existing directories");
        assert!(nested.is_dir());
    }

    #[tokio::test]
    async fn fails_below_a_file() {
        let temp = TempDir::new();
        let file = temp.path().join("file");
        std::fs::write(&file, "").expect("write file");

        let result = mkdir_p(file.join("dir")).await;
        assert!(
            matches!(result, Err(Error::CreateDir { .. })),
            "unexpected result {result:?}"
        );
    }

    #[tokio::test]
    async fn rejects_an_empty_path() {
        let result = mkdir_p("").await;
        assert!(
            matches!(result, Err(Error::EmptyPath)),
            "unexpected result {result:?}"
        );
    }
}
