use crate::{Error, entry_metadata, file_name, is_same_file, mkdir_p, rm_rf, temporary_sibling};
use std::fs::Metadata;
use std::path::Path;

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
/// When `dest` is an existing directory, and not a symbolic link to one, the source moves into it
/// under its own name.
/// Otherwise `dest` is the new path of the source, and its missing parents are created.
/// An existing destination, a dangling link included, is replaced or kept as `existing` says.
///
/// A replaced destination is first renamed to a hidden name next to it, and only removed once the
/// source is in its place.
/// When the source cannot be moved, the destination is renamed back, so neither is lost.
/// The move is a rename, so it fails when `dest` is on another file system than `source`.
///
/// # Errors
///
/// - [`Error::SourceWithoutName`] when `source` ends in `.`, `..` or a root, as in `src/.`.
/// - [`Error::DestinationExists`] when the destination exists and must be kept.
/// - [`Error::SameFile`] when `source` is a link to the destination, which the move would lose.
/// - [`Error::Move`] when a rename fails, for example because `source` does not exist.
/// - Another variant naming the operation and path when reading metadata, creating the parents of
///   the destination or removing the replaced destination fails.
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

    let mut dest = dest.to_path_buf();
    let mut dest_entry = entry_metadata(&dest).await?;
    if dest_entry.as_ref().is_some_and(Metadata::is_dir) {
        dest.push(name);
        dest_entry = entry_metadata(&dest).await?;
    }

    let Some(dest_entry) = dest_entry else {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            mkdir_p(parent).await?;
        }
        return rename(source, &dest).await;
    };
    if existing == ExistingDestination::Fail {
        return Err(Error::DestinationExists { path: dest });
    }

    if is_same_file(source, &dest).await {
        // Replacing a file with a link to it would leave the link pointing at nothing.
        let source_is_link = entry_metadata(source)
            .await?
            .is_some_and(|source| source.is_symlink());
        if source_is_link && !dest_entry.is_symlink() {
            return Err(Error::SameFile {
                from: source.to_path_buf(),
                to: dest,
            });
        }
        // The rename does nothing, changes the case of the name, or replaces a link to the source.
        return rename(source, &dest).await;
    }

    let aside = temporary_sibling(&dest);
    rename(&dest, &aside).await?;
    if let Err(err) = rename(source, &dest).await {
        rename(&aside, &dest).await?;
        return Err(err);
    }
    rm_rf(&aside).await
}

async fn rename(from: &Path, to: &Path) -> Result<(), Error> {
    tokio::fs::rename(from, to)
        .await
        .map_err(|source| Error::Move {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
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
        let entries = std::fs::read_dir(&out).expect("read directory").count();
        assert_eq!(entries, 1, "no temporary entry is left behind");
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
        let entries = std::fs::read_dir(temp.path())
            .expect("read directory")
            .count();
        assert_eq!(entries, 1, "no temporary entry is left behind");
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
}
