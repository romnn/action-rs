use crate::{
    Error, entry_metadata, file_name, is_same_entry, link_reaches, metadata, mkdir_p, parent,
    plain_spelling, platform, reaches_into, rm_rf,
};
use std::fs::Metadata;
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
/// `dest` is followed when it is a link to a directory, and the source moves into that directory.
/// That is this port's choice, made so that `link` and `link/` behave alike: with `force`,
/// `@actions/io` replaces such a link instead.
/// When `dest` is an existing directory, the source moves into it under its own name.
/// Otherwise `dest` is the new path of the source, and its missing parents are created, unless
/// that would create a directory inside the source.
/// An existing destination, a dangling link included, is replaced or kept as `existing` says,
/// except that a directory never replaces a link, which the rename refuses.
///
/// The move is a rename, which replaces an existing file or link in one step, and fails when
/// `dest` is on another file system than `source`.
/// Only when the rename fails because a directory is in the way, or because a directory is to
/// replace a file, is the destination removed and the rename tried again, as `force` does in
/// `@actions/io`, and only when it is no mounted file system and neither path holds the other.
/// A link spelled as a directory, such as `link/`, is no directory here, so the rename error
/// stands.
/// Moving a file onto itself or onto another name for it does what the rename does: nothing, or
/// a change of case, and a hard link keeps both names.
///
/// A failed move always leaves a `source` that does not alias the destination where it was.
/// A destination directory that was being replaced may then be partly or wholly removed.
/// The crate docs list the aliases this does not cover.
///
/// # Errors
///
/// - [`Error::SourceWithoutName`] when `source` ends in `.`, `..` or a root, as in `src/.`.
/// - [`Error::DestinationExists`] when the destination exists and must be kept.
/// - [`Error::IntoItself`] when `source` is a directory and creating the parents of the
///   destination would create a directory inside it.
/// - [`Error::SameFile`] when `source` is a link that leads to the destination, which the move
///   would break.
/// - [`Error::Move`] when the rename fails, for example because `source` does not exist, the
///   destination is on another file system or is a file a directory would replace, or one of the
///   two holds the other.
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
    let plain_source = plain(source);
    let source_entry = entry_metadata(&plain_source).await?;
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
        (Some(_), ExistingDestination::Replace) => {}
        (None, _) => {
            // Check before creating the parents, which could otherwise land inside the source.
            if source_entry.as_ref().is_some_and(Metadata::is_dir)
                && reaches_into(&dest, &canonical(source).await?).await?
            {
                return Err(Error::IntoItself {
                    from: source.to_path_buf(),
                    to: dest,
                });
            }
            mkdir_p(parent(&dest)).await?;
        }
    }
    // A link that leads to the destination would be left pointing at itself or at nothing.
    if source_entry.as_ref().is_some_and(Metadata::is_symlink)
        && dest_entry.is_some()
        && link_reaches(&plain_source, &dest).await?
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

    // Only a directory the rename cannot replace, or a file a directory is to replace, is removed
    // out of the way, as `force` does upstream, and only when it is no mounted file system and
    // neither path holds the other.
    // Entries are classified without following links, so `link/` never counts as a directory.
    let in_the_way = entry_metadata(&plain(&dest)).await?;
    let source_is_dir = source_entry.as_ref().is_some_and(Metadata::is_dir);
    let replaceable = match &in_the_way {
        Some(dest) if dest.is_dir() => platform::is_directory_collision(&err),
        Some(dest) if dest.is_file() => {
            source_is_dir
                && (platform::is_directory_collision(&err)
                    || err.kind() == std::io::ErrorKind::NotADirectory)
        }
        _ => false,
    };
    if existing == ExistingDestination::Fail || !replaceable {
        return Err(move_error(err));
    }
    let is_mount_point =
        platform::is_mount_point(&dest)
            .await
            .map_err(|source| Error::Metadata {
                path: dest.clone(),
                source,
            })?;
    // Only a destination such as `new/..` has no name here.
    // It leads to a directory that could not be looked up until its parents were created, so the
    // caller did not name that directory as the one to replace.
    if is_mount_point
        || dest.file_name().is_none()
        || holds(&dest, parent(source)).await?
        || (source_is_dir && holds(source, &dest).await?)
    {
        return Err(move_error(err));
    }

    rm_rf(&dest).await?;
    tokio::fs::rename(source, &dest).await.map_err(move_error)
}

/// Returns `path` without a trailing separator or `.`, naming the entry itself.
fn plain(path: &Path) -> PathBuf {
    plain_spelling(path).unwrap_or_else(|| path.to_path_buf())
}

/// Whether the existing `path` is the directory `dir` or lies inside it.
///
/// Entries are compared rather than names, since two spellings of a name can be the same entry on a
/// volume that ignores case.
async fn holds(dir: &Path, path: &Path) -> Result<bool, Error> {
    for step in canonical(path).await?.ancestors() {
        if is_same_entry(step, dir).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns the canonical form of the existing `path`.
async fn canonical(path: &Path) -> Result<PathBuf, Error> {
    tokio::fs::canonicalize(path)
        .await
        .map_err(|source| Error::Metadata {
            path: path.to_path_buf(),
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

    /// The names of the two directories differ from the caller's spelling only in case, so this
    /// needs a volume that ignores case, as on macOS and Windows.
    #[tokio::test]
    async fn keeps_both_when_one_contains_the_other_in_another_case() {
        let temp = TempDir::new();
        let tool = temp.path().join("MyTool");
        let binary = tool.join("bin").join("mytool");
        write(&binary, "binary");
        if !temp.path().join("mytool").exists() {
            eprintln!("skipped: the volume distinguishes case");
            return;
        }

        // The destination `mytool` is the directory `MyTool`, which holds the source.
        let result = mv(&binary, temp.path(), ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&binary), "binary");

        // The destination `mytool/mytool` lies in the source, the directory `MyTool`.
        let nested = tool.join("mytool");
        write(&nested.join("kept.txt"), "kept");
        let source = temp.path().join("mytool");
        let result = mv(&source, &source, ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&nested.join("kept.txt")), "kept");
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
    async fn replaces_a_file_with_a_directory() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        let file = temp.path().join("file.txt");
        write(&dir.join("inner.txt"), "inner");
        write(&file, "replaced");

        // A directory replaces a file, as `force` does upstream.
        mv(&dir, &file, ExistingDestination::Replace)
            .await
            .expect("replace a file with a directory");
        assert_eq!(read(&file.join("inner.txt")), "inner");
        assert!(!dir.exists(), "the source is moved");
    }

    #[tokio::test]
    async fn replaces_a_directory_with_a_file() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let target = temp.path().join("target");
        write(&source, "new");
        write(&target.join("source.txt").join("old.txt"), "old");

        // A non-empty directory in the way inside the named directory is removed first.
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

    #[tokio::test]
    async fn creates_nothing_inside_the_source_for_a_move_into_itself() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");

        let result = mv(
            &source,
            source.join("new").join("child"),
            ExistingDestination::Replace,
        )
        .await;
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "unexpected result {result:?}"
        );
        assert!(!source.join("new").exists());
        assert_eq!(read(&source.join("file.txt")), "contents");
    }
}
