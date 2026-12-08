use crate::{Error, entry_in, metadata, mkdir_p, platform, rm_rf};
use std::path::Path;

/// Options of [`mv`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MoveOptions {
    /// What happens when the destination already exists.
    pub existing: ExistingDestination,
}

/// What [`mv`] does when its destination already exists.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExistingDestination {
    /// Removes the destination first, as `force: true` does in `@actions/io`.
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
/// An existing destination is removed with everything in it or kept as
/// [`MoveOptions::existing`] says, unless it is the source itself.
///
/// The move is a rename, so it fails when `dest` is on another file system than `source`.
///
/// # Errors
///
/// - [`Error::DestinationExists`] when the destination exists and must be kept.
/// - [`Error::Move`] when the rename fails, for example because `source` does not exist.
/// - Another variant naming the operation and path when removing the destination or creating its
///   parents fails.
pub async fn mv(
    source: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    options: MoveOptions,
) -> Result<(), Error> {
    let (source, dest) = (source.as_ref(), dest.as_ref());

    let mut dest = dest.to_path_buf();
    if metadata(&dest).await?.is_some() {
        let dest_is_dir = tokio::fs::symlink_metadata(&dest)
            .await
            .map_err(|source| Error::Metadata {
                path: dest.clone(),
                source,
            })?
            .is_dir();
        let dest_exists = if dest_is_dir {
            dest = entry_in(&dest, source);
            metadata(&dest).await?.is_some()
        } else {
            true
        };

        if dest_exists {
            match options.existing {
                // Removing the source as its own destination would lose it.
                ExistingDestination::Replace if platform::is_same_file(source, &dest).await => {}
                ExistingDestination::Replace => rm_rf(&dest).await?,
                ExistingDestination::Fail => {
                    return Err(Error::DestinationExists { path: dest });
                }
            }
        }
    }

    if let Some(parent) = dest.parent() {
        mkdir_p(parent).await?;
    }
    tokio::fs::rename(source, &dest)
        .await
        .map_err(|err| Error::Move {
            from: source.to_path_buf(),
            to: dest,
            source: err,
        })
}

#[cfg(test)]
mod tests {
    use super::{ExistingDestination, MoveOptions, mv};
    use crate::Error;
    use crate::test_support::{TempDir, read, write};

    const FAIL: MoveOptions = MoveOptions {
        existing: ExistingDestination::Fail,
    };

    #[tokio::test]
    async fn moves_a_file_to_a_new_name() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "contents");

        mv(&source, &dest, MoveOptions::default())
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

        mv(&source, &dest, MoveOptions::default())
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

        mv(&source, &dest, MoveOptions::default())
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
        mv(&source, &dest, MoveOptions::default())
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

        let result = mv(&source, &dest, FAIL).await;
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

        mv(&file, &file, MoveOptions::default())
            .await
            .expect("move file onto itself");
        assert_eq!(read(&file), "contents");
    }
}
