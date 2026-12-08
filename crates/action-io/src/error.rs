use std::io;
use std::path::PathBuf;

/// Failure to copy, move, remove or create a file or directory.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The metadata of a path cannot be read for a reason other than nothing being there.
    #[error("failed to read the metadata of {}", .path.display())]
    Metadata {
        /// The path whose metadata was read.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// The source of a copy does not exist.
    #[error("no such file or directory: {}", .path.display())]
    SourceNotFound {
        /// The missing source.
        path: PathBuf,
    },

    /// The source of a copy is a directory, but the copy is not recursive.
    #[error("failed to copy {}: it is a directory, and the copy is not recursive", .path.display())]
    SourceIsDirectory {
        /// The directory.
        path: PathBuf,
    },

    /// A file would be copied onto itself.
    #[error("{} and {} are the same file", .from.display(), .to.display())]
    SameFile {
        /// The source of the copy.
        from: PathBuf,
        /// The destination of the copy.
        to: PathBuf,
    },

    /// Copying a file failed.
    #[error("failed to copy {} to {}", .from.display(), .to.display())]
    Copy {
        /// The source of the copy.
        from: PathBuf,
        /// The destination of the copy.
        to: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// Reading a symbolic link or creating its copy failed.
    #[error("failed to copy the symbolic link {} to {}", .from.display(), .to.display())]
    CopyLink {
        /// The link that was copied.
        from: PathBuf,
        /// The destination of the copy.
        to: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// Listing the entries of a directory failed.
    #[error("failed to read the directory {}", .path.display())]
    ReadDir {
        /// The directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// Giving a copied directory the permissions of its source failed.
    #[error("failed to set the permissions of {}", .path.display())]
    SetPermissions {
        /// The copied directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// Creating a directory or one of its parents failed.
    #[error("failed to create the directory {}", .path.display())]
    CreateDir {
        /// The directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// The destination of a move exists, and the move must not replace it.
    #[error("failed to move to {}: the destination already exists", .path.display())]
    DestinationExists {
        /// The existing destination.
        path: PathBuf,
    },

    /// Moving a file or directory failed.
    #[error("failed to move {} to {}", .from.display(), .to.display())]
    Move {
        /// The source of the move.
        from: PathBuf,
        /// The destination of the move.
        to: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },

    /// Removing a file or directory failed.
    #[error("failed to remove {}", .path.display())]
    Remove {
        /// The path that was removed.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

/// No executable file is found for the tool [`which`](crate::which) looks for.
///
/// On Windows, an executable file has an extension listed in `PATHEXT`.
/// On other platforms, its mode must let the current user execute it.
#[derive(Debug, thiserror::Error)]
#[error("unable to locate the executable file {}", .tool.display())]
pub struct WhichError {
    /// The tool as it was given.
    pub tool: PathBuf,
}
