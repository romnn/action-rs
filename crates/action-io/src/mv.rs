use crate::{Error, entry_metadata, file_name, metadata, mkdir_p, parent, platform, rm_rf};
use std::io;
use std::path::{Path, PathBuf};

/// What [`mv`] does when its destination already exists.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExistingDestination {
    /// Replaces the destination, as `force: true` does in `@actions/io`.
    #[default]
    Replace,

    /// Fails with [`Error::DestinationExists`], as `force: false` does in `@actions/io`.
    Fail,
}

/// Moves the file or directory `source` to `dest`.
///
/// `dest` is followed when it is a link, as in `@actions/io`.
/// When `dest` is an existing directory, the source moves into it under its own name.
/// Otherwise `dest` is the new path of the source, and its missing parents are created.
/// An existing destination, a dangling link included, is replaced or kept as `existing` says.
///
/// The move is a rename, which replaces an existing file or link in one step, and fails when
/// `dest` is on another file system than `source`.
/// Only when a directory is in the way of the rename, or the source is a directory that cannot
/// replace a file, is the destination removed first and the rename tried again.
/// That happens only once the source is known to exist on the same file system, and neither one
/// holds the other.
/// Moving a file onto itself or onto another name for it does what the rename does: nothing, or
/// a change of case, and a hard link keeps both names.
///
/// A failed move always leaves `source` where it was.
/// A destination directory that was being replaced may then be partly or wholly removed.
///
/// # Errors
///
/// - [`Error::SourceWithoutName`] when `source` ends in `.`, `..` or a root, as in `src/.`.
/// - [`Error::DestinationExists`] when the destination exists and must be kept.
/// - [`Error::SameFile`] when `source` is a link to the destination, which the move would lose.
/// - [`Error::Move`] when the rename fails, for example because `source` does not exist, the
///   destination is on another file system, or one of the two holds the other.
/// - Another variant naming the operation and path when reading metadata, creating the parents of
///   the destination or removing a directory in the way fails.
pub async fn mv(
    source: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    existing: ExistingDestination,
) -> Result<(), Error> {
    let (source, dest) = (source.as_ref(), dest.as_ref());
    let Some(name) = file_name(source) else {
        return Err(Error::SourceWithoutName {
            path: source.to_path_buf(),
        });
    };
    let dest = if metadata(dest).await?.is_some_and(|dest| dest.is_dir()) {
        dest.join(name)
    } else {
        dest.to_path_buf()
    };

    let dest_entry = entry_metadata(&dest).await?;
    match (&dest_entry, existing) {
        (Some(_), ExistingDestination::Fail) => {
            return Err(Error::DestinationExists { path: dest });
        }
        (None, _) => mkdir_p(parent(&dest)).await?,
        (Some(_), ExistingDestination::Replace) => {}
    }
    // Replacing a file with a link to it would leave the link pointing at nothing.
    if dest_entry.is_some_and(|dest| !dest.is_symlink())
        && platform::is_same_file(source, &dest).await
        && entry_metadata(source)
            .await?
            .is_some_and(|source| source.is_symlink())
    {
        return Err(Error::SameFile {
            from: source.to_path_buf(),
            to: dest,
        });
    }

    let Err(err) = tokio::fs::rename(source, &dest).await else {
        return Ok(());
    };
    let move_error = |err| Error::Move {
        from: source.to_path_buf(),
        to: dest.clone(),
        source: err,
    };

    // Only a directory on either side of a collision can be removed out of the way.
    let (Some(from), Some(to)) = (entry_metadata(source).await?, entry_metadata(&dest).await?)
    else {
        return Err(move_error(err));
    };
    if existing == ExistingDestination::Fail
        || !(from.is_dir() || to.is_dir())
        || err.kind() == io::ErrorKind::CrossesDevices
    {
        return Err(move_error(err));
    }
    let Some(dest_name) = dest.file_name() else {
        return Err(move_error(err));
    };
    let from = canonical_parent(source).await?.join(name);
    let to = canonical_parent(&dest).await?.join(dest_name);
    if from.starts_with(&to) || to.starts_with(&from) {
        return Err(move_error(err));
    }

    rm_rf(&dest).await?;
    tokio::fs::rename(source, &dest).await.map_err(move_error)
}

/// Returns the canonical path of the directory `path` is in.
async fn canonical_parent(path: &Path) -> Result<PathBuf, Error> {
    let directory = parent(path);
    tokio::fs::canonicalize(directory)
        .await
        .map_err(|source| Error::Metadata {
            path: directory.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::{ExistingDestination, mv};
    use crate::Error;
    use crate::test_support::{TempDir, read, write};

    #[tokio::test]
    async fn moves_a_file_to_a_new_name() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "contents");

        mv(&source, &dest, ExistingDestination::Replace)
            .await
            .expect("move file");
        assert!(!source.exists());
        assert_eq!(read(&dest), "contents");
    }

    #[tokio::test]
    async fn moves_a_directory_to_a_new_name_with_missing_parents() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("a").join("b").join("dest");
        write(&source.join("nested").join("file.txt"), "contents");

        mv(&source, &dest, ExistingDestination::Replace)
            .await
            .expect("move directory");
        assert!(!source.exists());
        assert_eq!(read(&dest.join("nested").join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn moves_into_an_existing_directory() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest");
        write(&source, "contents");
        std::fs::create_dir(&dest).expect("create destination");

        mv(&source, &dest, ExistingDestination::Replace)
            .await
            .expect("move file");
        assert!(!source.exists());
        assert_eq!(read(&dest.join("source.txt")), "contents");
    }

    #[tokio::test]
    async fn replaces_an_existing_destination() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("new.txt"), "new");
        write(&dest.join("source").join("old.txt"), "old");

        // The existing `dest/source` is removed with its contents, not merged.
        mv(&source, &dest, ExistingDestination::Replace)
            .await
            .expect("move directory");
        assert_eq!(read(&dest.join("source").join("new.txt")), "new");
        assert!(!dest.join("source").join("old.txt").exists());
    }

    #[tokio::test]
    async fn fails_on_an_existing_destination_without_force() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "new");
        write(&dest, "old");

        let result = mv(&source, &dest, ExistingDestination::Fail).await;
        assert!(
            matches!(result, Err(Error::DestinationExists { .. })),
            "unexpected result {result:?}"
        );
        // Both files stay as they were.
        assert_eq!(read(&source), "new");
        assert_eq!(read(&dest), "old");
    }

    #[tokio::test]
    async fn keeps_a_file_moved_onto_itself() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        write(&file, "contents");

        mv(&file, &file, ExistingDestination::Replace)
            .await
            .expect("move file onto itself");
        assert_eq!(read(&file), "contents");
    }

    #[tokio::test]
    async fn keeps_both_when_the_destination_contains_the_source() {
        let temp = TempDir::new();
        let out = temp.path().join("out");
        let source = out.join("tool").join("tool");
        write(&source.join("bin"), "binary");

        // `out/tool` is the destination and holds the source, so the source cannot move there.
        let result = mv(&source, &out, ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&source.join("bin")), "binary");
    }

    #[tokio::test]
    async fn keeps_the_destination_when_the_source_is_missing() {
        let temp = TempDir::new();
        let dest = temp.path().join("dest.txt");
        write(&dest, "kept");

        let result = mv(
            temp.path().join("missing"),
            &dest,
            ExistingDestination::Replace,
        )
        .await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&dest), "kept");
    }

    #[tokio::test]
    async fn rejects_a_source_without_a_name() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");

        for unnamed in [source.join("."), source.join("..")] {
            let result = mv(
                &unnamed,
                temp.path().join("dest"),
                ExistingDestination::Replace,
            )
            .await;
            assert!(
                matches!(result, Err(Error::SourceWithoutName { .. })),
                "unexpected result {result:?}"
            );
        }
        assert_eq!(read(&source.join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn replaces_a_file_with_a_file() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "new");
        write(&dest, "old");

        mv(&source, &dest, ExistingDestination::Replace)
            .await
            .expect("move file");
        assert!(!source.exists());
        assert_eq!(read(&dest), "new");
    }

    #[tokio::test]
    async fn replaces_a_file_with_a_directory_and_a_directory_with_a_file() {
        let temp = TempDir::new();

        // A directory replaces a file.
        let dir = temp.path().join("dir");
        let file = temp.path().join("file.txt");
        write(&dir.join("inner.txt"), "inner");
        write(&file, "old");
        mv(&dir, &file, ExistingDestination::Replace)
            .await
            .expect("move directory onto file");
        assert_eq!(read(&file.join("inner.txt")), "inner");

        // A file replaces a non-empty directory in its way inside the named directory.
        let source = temp.path().join("source.txt");
        let target = temp.path().join("target");
        write(&source, "new");
        write(&target.join("source.txt").join("old.txt"), "old");
        mv(&source, &target, ExistingDestination::Replace)
            .await
            .expect("move file onto directory");
        assert_eq!(read(&target.join("source.txt")), "new");
    }

    #[tokio::test]
    async fn keeps_an_existing_directory_when_the_source_is_missing() {
        let temp = TempDir::new();
        let dest = temp.path().join("dest");
        write(&dest.join("missing").join("kept.txt"), "kept");

        // `dest/missing` would be replaced, but the rename fails before anything is removed.
        let result = mv(
            temp.path().join("missing"),
            &dest,
            ExistingDestination::Replace,
        )
        .await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&dest.join("missing").join("kept.txt")), "kept");
    }

    #[tokio::test]
    async fn keeps_both_when_the_source_contains_the_destination() {
        let temp = TempDir::new();
        let source = temp.path().join("a");
        write(&source.join("a").join("kept.txt"), "kept");

        // `mv(a, a)` resolves the destination to `a/a`, inside the source.
        let result = mv(&source, &source, ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&source.join("a").join("kept.txt")), "kept");
    }
}
