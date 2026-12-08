use crate::{
    Error, entry_metadata, file_name, is_same_file, metadata, mkdir_p, platform, rm_rf,
    temporary_sibling,
};
use std::fs::{FileType, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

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
/// When `dest` is an existing directory, the copy goes into it as [`CopyOptions::into_directory`]
/// says.
/// A `source` whose last component is `.`, such as `src/.`, has no name of its own, so its
/// contents go straight into such a directory.
/// Otherwise `dest` is the path of the copy.
///
/// A directory is copied only with [`CopyOptions::recursive`], and never into itself.
/// The copy creates missing directories with the permissions of their source, and merges into
/// existing directories without changing their permissions.
/// It never copies a directory to a symbolic link.
///
/// A file or link that already exists at the destination is replaced or kept as
/// [`CopyOptions::existing`] says, and a dangling link counts as existing.
/// A file is copied with the platform's native copy, which keeps its permissions.
/// Whether it keeps its modification time depends on the platform: Linux gives the copy the time
/// it is made, while macOS and Windows usually keep the source's.
/// A symbolic link is copied as a new link to the same target.
/// On Windows, a link to a directory is copied as a junction, as in `@actions/io`, which needs no
/// privileges.
/// A link only replaces an existing file or link once the new link exists.
///
/// # Errors
///
/// - [`Error::SourceNotFound`] when `source` does not exist.
/// - [`Error::SourceIsDirectory`] when `source` is a directory and the copy is not recursive.
/// - [`Error::IntoItself`] when the destination of a directory is that directory or inside it.
/// - [`Error::SameFile`] when a file would be copied onto itself.
/// - [`Error::DestinationIsLink`] when a directory would be copied to a symbolic link.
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

    let dest_is_dir = metadata(dest).await?.is_some_and(|dest| dest.is_dir());
    let dest = match file_name(source) {
        Some(name) if dest_is_dir && into_directory == IntoDirectory::Nested => dest.join(name),
        _ => dest.to_path_buf(),
    };

    if !source_is_dir {
        return copy_entry(source, &dest, source_entry.file_type(), existing).await;
    }
    if !recursive {
        return Err(Error::SourceIsDirectory {
            path: source.to_path_buf(),
        });
    }
    // Check before creating anything, as a copy inside its own source would never end.
    if resolve(&dest).await?.starts_with(resolve(source).await?) {
        return Err(Error::IntoItself {
            from: source.to_path_buf(),
            to: dest,
        });
    }
    copy_dir(source, &dest, existing).await
}

/// Copies the directory tree `source` to `dest`, creating `dest` or merging into it.
async fn copy_dir(source: &Path, dest: &Path, existing: ExistingFile) -> Result<(), Error> {
    let dest_entry = entry_metadata(dest).await?;
    if dest_entry.as_ref().is_some_and(Metadata::is_symlink) {
        return Err(Error::DestinationIsLink {
            path: dest.to_path_buf(),
        });
    }
    let created = dest_entry.is_none();
    if !dest_entry.is_some_and(|dest| dest.is_dir()) {
        // This fails when a file is in the way.
        mkdir_p(dest).await?;
    }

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
        } else {
            copy_entry(&from, &to, file_type, existing).await?;
        }
    }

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

/// Copies the file or symbolic link `from`, of type `file_type`, to `to`.
async fn copy_entry(
    from: &Path,
    to: &Path,
    file_type: FileType,
    existing: ExistingFile,
) -> Result<(), Error> {
    if existing == ExistingFile::Skip && entry_metadata(to).await?.is_some() {
        return Ok(());
    }
    let copy_error = |source| Error::Copy {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source,
    };

    if file_type.is_symlink() {
        let target = tokio::fs::read_link(from).await.map_err(copy_error)?;
        // Create the link under a temporary name first, so whatever is at `to` stays when the
        // link cannot be created, and is replaced in one step when it can.
        let link = temporary_sibling(to);
        platform::symlink(&target, &link, file_type)
            .await
            .map_err(copy_error)?;
        if let Err(err) = tokio::fs::rename(&link, to).await {
            rm_rf(&link).await?;
            return Err(copy_error(err));
        }
        return Ok(());
    }

    // The native copy empties the destination before reading the source.
    if is_same_file(from, to).await {
        return Err(Error::SameFile {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        });
    }
    tokio::fs::copy(from, to).await.map_err(copy_error)?;
    Ok(())
}

/// Returns the canonical form of `path`, which need not exist.
///
/// The longest existing ancestor is canonicalized, and the rest is appended as written, with `..`
/// removing the name before it.
async fn resolve(path: &Path) -> Result<PathBuf, Error> {
    let metadata_error = |source| Error::Metadata {
        path: path.to_path_buf(),
        source,
    };
    let absolute = std::path::absolute(path).map_err(metadata_error)?;
    for existing in absolute.ancestors() {
        let mut resolved = match tokio::fs::canonicalize(existing).await {
            Ok(canonical) => canonical,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(metadata_error(err)),
        };
        let Ok(rest) = absolute.strip_prefix(existing) else {
            continue;
        };
        for component in rest.components() {
            match component {
                Component::ParentDir => {
                    resolved.pop();
                }
                Component::CurDir => {}
                component => resolved.push(component),
            }
        }
        return Ok(resolved);
    }
    Ok(absolute)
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
}
