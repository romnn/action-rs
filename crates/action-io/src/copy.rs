use crate::{
    Error, entry_metadata, file_name, is_same_entry, is_same_file, link_reaches, metadata, mkdir_p,
    parent, platform, reaches_into, rm_rf,
};
use std::fs::{FileType, Metadata};
use std::io;
use std::path::Path;

/// Options of [`cp`].
///
/// The default copies a file but not a directory, replaces existing files, and copies into an
/// existing destination directory as a new entry.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CopyOptions {
    /// Whether a directory is copied with everything in it.
    ///
    /// Copying a directory fails without it.
    pub recursive: bool,

    /// What happens to a file that already exists at the destination.
    pub existing: ExistingFile,

    /// Where the source goes when the destination is an existing directory.
    pub into_directory: IntoDirectory,
}

/// What [`cp`] does with a file that already exists at the destination.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExistingFile {
    /// Replaces the file, as `force: true` does in `@actions/io`.
    #[default]
    Overwrite,

    /// Keeps the file and copies nothing over it, as `force: false` does in `@actions/io`.
    Skip,
}

/// Where [`cp`] puts the source when the destination is an existing directory.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntoDirectory {
    /// Copies the source to an entry named after it inside the destination, as
    /// `copySourceDirectory: true` does in `@actions/io`.
    #[default]
    Nested,

    /// Copies the contents of a source directory straight into the destination, as
    /// `copySourceDirectory: false` does in `@actions/io`.
    ///
    /// A source file then fails to copy, since the destination is a directory.
    Contents,
}

/// Copies the file or directory `source` to `dest`.
///
/// `dest` is followed when it is a link, so `link`, `link/` and `link/.` all name the directory
/// behind the link.
/// When `dest` is an existing directory, the copy goes into it as [`CopyOptions::into_directory`]
/// says.
/// A `source` whose last component is `.`, such as `src/.`, has no name of its own, so its
/// contents go straight into such a directory.
/// Otherwise `dest` is the path of the copy.
/// When `dest` is an existing entry other than a directory, a dangling link included, and the
/// copy keeps existing files, nothing is copied and `source` is not even looked at.
///
/// A directory is copied only with [`CopyOptions::recursive`], and never into itself, which is
/// checked before any directory is created.
/// A `source` that is a link to a directory is followed, and its directory is copied.
/// Links met while walking the tree are copied as links instead, so copying a junction directly
/// and copying it as part of a tree give different results.
/// The copy creates missing directories with the permissions of their source, and merges into
/// existing directories, keeping their permissions.
/// Entries found inside the destination are never followed: a link where a directory goes, or
/// where a file of the tree would be written, is an error.
///
/// Each file and link is kept or replaced as [`CopyOptions::existing`] says, and a dangling link
/// counts as existing.
/// A file is copied with the platform's native copy, in place over an existing file and through
/// a link to one, as in `@actions/io`, keeping its permissions.
/// Whether it keeps its modification time depends on the platform: Linux gives the copy the time
/// it is made, while macOS and Windows usually keep the source's.
/// A symbolic link is copied as a new link with the same target.
/// It replaces an existing file or link, but never a directory.
/// On Windows, a junction stays a junction and a symbolic link stays a symbolic link, which needs
/// the privilege to create symbolic links.
///
/// A failed copy never changes a `source` that does not alias the destination, but may leave the
/// destination partly written: a replaced file truncated, a replaced link removed, or a tree
/// partly copied.
/// The crate docs list the aliases this does not cover.
///
/// # Errors
///
/// - [`Error::SourceNotFound`] when `source` does not exist, or is a dangling link.
/// - [`Error::SourceIsDirectory`] when `source` is a directory and the copy is not recursive.
/// - [`Error::IntoItself`] when the destination of a directory is that directory or inside it.
/// - [`Error::SameFile`] when a file would replace itself, or a link would replace itself or an
///   entry it leads to.
/// - [`Error::DestinationIsLink`] when a directory, or a file of a tree, would be copied to a link
///   inside the destination.
/// - [`Error::CreateDir`] when a directory would replace a file.
/// - [`Error::Copy`] when a file or link cannot be copied, or a link would replace a directory.
/// - Another variant naming the operation and paths when the file system fails.
pub async fn cp(
    source: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    options: CopyOptions,
) -> Result<(), Error> {
    let (source, dest) = (source.as_ref(), dest.as_ref());
    let CopyOptions {
        recursive,
        existing,
        into_directory,
    } = options;

    let dest_is_dir = metadata(dest).await?.is_some_and(|dest| dest.is_dir());
    if existing == ExistingFile::Skip && !dest_is_dir && entry_metadata(dest).await?.is_some() {
        return Ok(());
    }

    let not_found = || Error::SourceNotFound {
        path: source.to_path_buf(),
    };
    let source_entry = entry_metadata(source).await?.ok_or_else(not_found)?;
    // A link to a directory is copied like the directory, as `@actions/io` follows it.
    let source_is_dir = if source_entry.is_symlink() {
        metadata(source).await?.ok_or_else(not_found)?.is_dir()
    } else {
        source_entry.is_dir()
    };

    let into = file_name(source).filter(|_| dest_is_dir && into_directory == IntoDirectory::Nested);
    let to = match into {
        Some(name) => dest.join(name),
        None => dest.to_path_buf(),
    };

    if !source_is_dir {
        let to_entry = entry_metadata(&to).await?;
        // The entry named after the source sits inside the destination, so a link there is
        // never written through.
        if into.is_some()
            && existing == ExistingFile::Overwrite
            && !source_entry.is_symlink()
            && to_entry.as_ref().is_some_and(Metadata::is_symlink)
        {
            return Err(Error::DestinationIsLink { path: to });
        }
        return copy_entry(source, &to, source_entry.file_type(), to_entry, existing).await;
    }
    if !recursive {
        return Err(Error::SourceIsDirectory {
            path: source.to_path_buf(),
        });
    }
    // Check before creating anything, as a copy inside its own source would never end.
    let canonical_source =
        tokio::fs::canonicalize(source)
            .await
            .map_err(|err| Error::Metadata {
                path: source.to_path_buf(),
                source: err,
            })?;
    if reaches_into(&to, &canonical_source).await? {
        return Err(Error::IntoItself {
            from: source.to_path_buf(),
            to,
        });
    }

    if dest_is_dir && into.is_none() {
        // Merge into the directory the caller named, following it if it is a link.
        return copy_entries(source, &to, existing).await;
    }
    mkdir_p(parent(&to)).await?;
    copy_dir(source, &to, existing).await
}

/// Copies the directory tree `source` to `dest`, creating `dest` or merging into it.
async fn copy_dir(source: &Path, dest: &Path, existing: ExistingFile) -> Result<(), Error> {
    let created = match tokio::fs::create_dir(dest).await {
        Ok(()) => true,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            match entry_metadata(dest).await? {
                Some(entry) if entry.is_dir() => false,
                Some(entry) if entry.is_symlink() => {
                    return Err(Error::DestinationIsLink {
                        path: dest.to_path_buf(),
                    });
                }
                _ => {
                    return Err(Error::CreateDir {
                        path: dest.to_path_buf(),
                        source: err,
                    });
                }
            }
        }
        Err(err) => {
            return Err(Error::CreateDir {
                path: dest.to_path_buf(),
                source: err,
            });
        }
    };

    copy_entries(source, dest, existing).await?;
    if !created {
        return Ok(());
    }
    // Set the permissions last, so a read-only source does not keep its copy from being filled.
    let permissions = tokio::fs::metadata(source)
        .await
        .map_err(|err| Error::Metadata {
            path: source.to_path_buf(),
            source: err,
        })?
        .permissions();
    tokio::fs::set_permissions(dest, permissions)
        .await
        .map_err(|source| Error::SetPermissions {
            path: dest.to_path_buf(),
            source,
        })
}

/// Copies every entry of the directory `source` into the existing directory `dest`.
async fn copy_entries(source: &Path, dest: &Path, existing: ExistingFile) -> Result<(), Error> {
    let read_dir_error = |err| Error::ReadDir {
        path: source.to_path_buf(),
        source: err,
    };
    let mut entries = tokio::fs::read_dir(source).await.map_err(read_dir_error)?;
    while let Some(entry) = entries.next_entry().await.map_err(read_dir_error)? {
        let from = entry.path();
        let to = dest.join(entry.file_name());
        let file_type = entry.file_type().await.map_err(|source| Error::Metadata {
            path: from.clone(),
            source,
        })?;
        if file_type.is_dir() {
            Box::pin(copy_dir(&from, &to, existing)).await?;
            continue;
        }
        let to_entry = entry_metadata(&to).await?;
        // A file is never written through a link found inside the destination.
        if existing == ExistingFile::Overwrite
            && !file_type.is_symlink()
            && to_entry.as_ref().is_some_and(Metadata::is_symlink)
        {
            return Err(Error::DestinationIsLink { path: to });
        }
        copy_entry(&from, &to, file_type, to_entry, existing).await?;
    }
    Ok(())
}

/// Copies the file or symbolic link `from`, of type `file_type`, to `to`, whose entry is
/// `to_entry`.
async fn copy_entry(
    from: &Path,
    to: &Path,
    file_type: FileType,
    to_entry: Option<Metadata>,
    existing: ExistingFile,
) -> Result<(), Error> {
    let Some(to_entry) = to_entry else {
        return copy_new_entry(from, to, file_type).await;
    };
    if existing == ExistingFile::Skip {
        return Ok(());
    }
    // A file must not replace itself, as the native copy empties the destination first.
    // A link must not replace itself or an entry it leads to, while replacing an independent
    // link to the same file loses nothing.
    let same = if file_type.is_symlink() {
        is_same_entry(from, to).await? || link_reaches(from, to).await?
    } else {
        is_same_file(from, to).await?
    };
    if same {
        return Err(Error::SameFile {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        });
    }
    if file_type.is_symlink() {
        if to_entry.is_dir() {
            return Err(Error::Copy {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                source: io::ErrorKind::IsADirectory.into(),
            });
        }
        rm_rf(to).await?;
    }
    copy_new_entry(from, to, file_type).await
}

/// Copies the file or symbolic link `from`, of type `file_type`, to `to`, which holds no link.
async fn copy_new_entry(from: &Path, to: &Path, file_type: FileType) -> Result<(), Error> {
    let copied = if file_type.is_symlink() {
        platform::copy_link(from, to, file_type).await
    } else {
        tokio::fs::copy(from, to).await.map(|_| ())
    };
    copied.map_err(|source| Error::Copy {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::{CopyOptions, ExistingFile, IntoDirectory, cp};
    use crate::Error;
    use crate::test_support::{TempDir, read, write};

    const RECURSIVE: CopyOptions = CopyOptions {
        recursive: true,
        existing: ExistingFile::Overwrite,
        into_directory: IntoDirectory::Nested,
    };

    #[tokio::test]
    async fn copies_a_file_to_a_new_path() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "contents");

        cp(&source, &dest, CopyOptions::default())
            .await
            .expect("copy file");
        assert_eq!(read(&dest), "contents");
        assert_eq!(read(&source), "contents");
    }

    #[tokio::test]
    async fn copies_a_file_into_an_existing_directory() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest");
        write(&source, "contents");
        std::fs::create_dir(&dest).expect("create destination");

        cp(&source, &dest, CopyOptions::default())
            .await
            .expect("copy file");
        assert_eq!(read(&dest.join("source.txt")), "contents");
    }

    #[tokio::test]
    async fn overwrites_or_keeps_an_existing_file() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "new");
        write(&dest, "old");

        // Skip
        let skip = CopyOptions {
            existing: ExistingFile::Skip,
            ..CopyOptions::default()
        };
        cp(&source, &dest, skip).await.expect("copy without force");
        assert_eq!(read(&dest), "old");

        // Overwrite
        cp(&source, &dest, CopyOptions::default())
            .await
            .expect("copy with force");
        assert_eq!(read(&dest), "new");
    }

    #[tokio::test]
    async fn fails_on_a_directory_without_recursive() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");

        let result = cp(&source, temp.path().join("dest"), CopyOptions::default()).await;
        assert!(
            matches!(result, Err(Error::SourceIsDirectory { .. })),
            "unexpected result {result:?}"
        );
        assert!(!temp.path().join("dest").exists());
    }

    #[tokio::test]
    async fn fails_on_a_missing_source() {
        let temp = TempDir::new();

        let result = cp(
            temp.path().join("missing"),
            temp.path().join("dest"),
            CopyOptions::default(),
        )
        .await;
        assert!(
            matches!(result, Err(Error::SourceNotFound { .. })),
            "unexpected result {result:?}"
        );
    }

    #[tokio::test]
    async fn fails_on_a_copy_onto_itself() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        write(&file, "contents");

        let result = cp(&file, &file, CopyOptions::default()).await;
        assert!(
            matches!(result, Err(Error::SameFile { .. })),
            "unexpected result {result:?}"
        );
        // The failed copy leaves the file intact.
        assert_eq!(read(&file), "contents");
    }

    #[tokio::test]
    async fn copies_a_directory_tree_to_a_new_path() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("parent").join("dest");
        write(&source.join("a.txt"), "a");
        write(&source.join("nested").join("b.txt"), "b");
        std::fs::create_dir(source.join("empty")).expect("create empty directory");

        cp(&source, &dest, RECURSIVE).await.expect("copy tree");

        // A new destination becomes the copy itself, with its missing parents created.
        assert_eq!(read(&dest.join("a.txt")), "a");
        assert_eq!(read(&dest.join("nested").join("b.txt")), "b");
        assert!(dest.join("empty").is_dir());
    }

    #[tokio::test]
    async fn copies_a_directory_tree_into_an_existing_directory() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("nested").join("file.txt"), "contents");
        std::fs::create_dir(&dest).expect("create destination");

        cp(&source, &dest, RECURSIVE).await.expect("copy tree");

        // An existing destination receives the source directory under its own name.
        assert_eq!(
            read(&dest.join("source").join("nested").join("file.txt")),
            "contents"
        );
    }

    #[tokio::test]
    async fn copies_the_contents_of_a_directory_into_an_existing_directory() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("nested").join("file.txt"), "contents");
        write(&dest.join("kept.txt"), "kept");

        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, options).await.expect("copy contents");

        // The contents merge with what the destination already holds.
        assert_eq!(read(&dest.join("nested").join("file.txt")), "contents");
        assert_eq!(read(&dest.join("kept.txt")), "kept");
        assert!(!dest.join("source").exists());
    }

    #[tokio::test]
    async fn overwrites_or_keeps_existing_files_in_a_tree() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("nested").join("file.txt"), "new");
        write(&source.join("added.txt"), "added");
        write(&dest.join("nested").join("file.txt"), "old");
        let contents = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };

        // Skip keeps the existing file but still copies the missing one.
        let skip = CopyOptions {
            existing: ExistingFile::Skip,
            ..contents
        };
        cp(&source, &dest, skip).await.expect("copy without force");
        assert_eq!(read(&dest.join("nested").join("file.txt")), "old");
        assert_eq!(read(&dest.join("added.txt")), "added");

        // Overwrite
        cp(&source, &dest, contents).await.expect("copy with force");
        assert_eq!(read(&dest.join("nested").join("file.txt")), "new");
    }

    #[tokio::test]
    async fn fails_on_a_copy_onto_a_hard_link_of_itself() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        let hard_link = temp.path().join("hard-link.txt");
        write(&file, "contents");
        std::fs::hard_link(&file, &hard_link).expect("create hard link");

        // Two names for one file are still the same file, which the copy would empty.
        let result = cp(&file, &hard_link, CopyOptions::default()).await;
        assert!(
            matches!(result, Err(Error::SameFile { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&file), "contents");
    }

    #[tokio::test]
    async fn fails_on_a_copy_into_itself() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");

        // Into a directory inside the source
        let result = cp(&source, source.join("backup"), RECURSIVE).await;
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "unexpected result {result:?}"
        );
        assert!(!source.join("backup").exists());

        // Onto itself, as the parent directory already holds the source under its name
        let result = cp(&source, temp.path(), RECURSIVE).await;
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&source.join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn copies_the_contents_of_a_source_ending_in_a_dot() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("file.txt"), "contents");
        std::fs::create_dir(&dest).expect("create destination");

        // `source/.` has no name of its own, so its contents go straight into `dest`.
        cp(source.join("."), &dest, RECURSIVE)
            .await
            .expect("copy contents");
        assert_eq!(read(&dest.join("file.txt")), "contents");
        assert!(!dest.join("source").exists());
    }

    #[tokio::test]
    async fn keeps_an_existing_file_without_looking_at_the_source() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        let dir = temp.path().join("dir");
        write(&file, "kept");
        write(&dir.join("inner.txt"), "inner");
        let skip = CopyOptions {
            existing: ExistingFile::Skip,
            ..RECURSIVE
        };

        // A directory source and a missing source both leave the file as it is.
        cp(&dir, &file, skip)
            .await
            .expect("copy directory onto file");
        cp(temp.path().join("missing"), &file, skip)
            .await
            .expect("copy missing source onto file");
        assert_eq!(read(&file), "kept");
    }

    #[tokio::test]
    async fn fails_to_replace_a_file_with_a_directory() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        let dir = temp.path().join("dir");
        write(&file, "kept");
        write(&dir.join("inner.txt"), "inner");

        let result = cp(&dir, &file, RECURSIVE).await;
        assert!(
            matches!(result, Err(Error::CreateDir { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&file), "kept");
    }

    #[tokio::test]
    async fn creates_nothing_inside_the_source_on_the_way_out() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let occupied = temp.path().join("occupied");
        write(&source.join("file.txt"), "contents");
        write(&occupied, "occupied");

        // The spelling passes through `source/new`, which the copy would have to create.
        let dest = source.join("new").join("..").join("..").join("occupied");
        let result = cp(&source, &dest, RECURSIVE).await;
        assert!(result.is_err(), "unexpected result {result:?}");
        assert!(!source.join("new").exists());
        assert_eq!(read(&occupied), "occupied");
    }
}
