use crate::remove::remove_entry;
use crate::{Error, entry_in, metadata, mkdir_p, platform};
use std::fs::{FileType, Metadata};
use std::io;
use std::path::Path;

/// How deep [`cp`] copies a directory tree, as in `@actions/io`, so a copy into its own source
/// ends.
const MAX_DEPTH: usize = 255;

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
/// Otherwise `dest` is the path of the copy.
///
/// A directory is copied only with [`CopyOptions::recursive`].
/// The copy creates the destination directory and its missing parents and gives each copied
/// directory the permissions of its source.
/// A directory 255 or more levels below `source` is left out.
///
/// A file that already exists at the destination is replaced or kept as
/// [`CopyOptions::existing`] says, and when `dest` itself is an existing file that is kept,
/// nothing is copied at all.
/// A symbolic link is copied as a new link to the same target, replacing whatever file or link is
/// at the destination.
/// A file found to be the destination of its own copy inside a directory tree is left as it is.
///
/// # Errors
///
/// - [`Error::SourceNotFound`] when `source` does not exist.
/// - [`Error::SourceIsDirectory`] when `source` is a directory and the copy is not recursive.
/// - [`Error::SameFile`] when `source` is a file and its destination is that same file.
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

    let dest_metadata = metadata(dest).await?;
    if existing == ExistingFile::Skip && dest_metadata.as_ref().is_some_and(Metadata::is_file) {
        return Ok(());
    }
    let dest = match dest_metadata {
        Some(dest_metadata)
            if dest_metadata.is_dir() && into_directory == IntoDirectory::Nested =>
        {
            entry_in(dest, source)
        }
        _ => dest.to_path_buf(),
    };

    let Some(source_metadata) = metadata(source).await? else {
        return Err(Error::SourceNotFound {
            path: source.to_path_buf(),
        });
    };
    if source_metadata.is_dir() {
        if !recursive {
            return Err(Error::SourceIsDirectory {
                path: source.to_path_buf(),
            });
        }
        return copy_dir(source, &dest, 0, existing).await;
    }

    if platform::is_same_file(source, &dest).await {
        return Err(Error::SameFile {
            from: source.to_path_buf(),
            to: dest,
        });
    }
    copy_file(source, &dest, existing).await
}

/// Copies the directory tree `source`, which is `depth` levels below the source of [`cp`], to
/// `dest`.
async fn copy_dir(
    source: &Path,
    dest: &Path,
    depth: usize,
    existing: ExistingFile,
) -> Result<(), Error> {
    if depth >= MAX_DEPTH {
        return Ok(());
    }
    mkdir_p(dest).await?;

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
            Box::pin(copy_dir(&from, &to, depth + 1, existing)).await?;
        } else {
            copy_file(&from, &to, existing).await?;
        }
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

/// Copies the file or symbolic link `from` to `to`.
async fn copy_file(from: &Path, to: &Path, existing: ExistingFile) -> Result<(), Error> {
    let file_type = tokio::fs::symlink_metadata(from)
        .await
        .map_err(|source| Error::Metadata {
            path: from.to_path_buf(),
            source,
        })?
        .file_type();
    if file_type.is_symlink() {
        return copy_link(from, to, file_type)
            .await
            .map_err(|source| Error::CopyLink {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                source,
            });
    }

    if existing == ExistingFile::Skip && metadata(to).await?.is_some() {
        return Ok(());
    }
    // Copying a file onto itself would empty it, while Node.js, which `@actions/io` runs on,
    // copies nothing then.
    if platform::is_same_file(from, to).await {
        return Ok(());
    }
    tokio::fs::copy(from, to)
        .await
        .map_err(|source| Error::Copy {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            source,
        })?;
    Ok(())
}

/// Creates the link `to` with the target of the link `from`, of type `file_type`.
async fn copy_link(from: &Path, to: &Path, file_type: FileType) -> io::Result<()> {
    match tokio::fs::symlink_metadata(to).await {
        Ok(existing) => remove_entry(to, existing.file_type()).await?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let target = tokio::fs::read_link(from).await?;
    platform::symlink(&target, to, file_type).await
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
}
