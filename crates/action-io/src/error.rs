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

    /// A file would be copied or moved onto itself, also through a link or a hard link.
    #[error("{} and {} are the same file", .from.display(), .to.display())]
    SameFile {
        /// The source.
        from: PathBuf,
        /// The destination.
        to: PathBuf,
    },

    /// A directory would be copied or moved onto itself or into a directory inside it.
    #[error(
        "failed to put {} at {}: the destination is the directory itself or inside it",
        .from.display(),
        .to.display()
    )]
    IntoItself {
        /// The directory that was copied or moved.
        from: PathBuf,
        /// The destination.
        to: PathBuf,
    },

    /// A directory or file would be copied to a symbolic link found inside the destination,
    /// which the copy never follows.
    #[error("failed to copy to {}: it is a symbolic link inside the destination", .path.display())]
    DestinationIsLink {
        /// The link.
        path: PathBuf,
    },

    /// Copying a file or recreating a symbolic link failed, or a link would replace a directory.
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

    /// An empty path was given.
    #[error("the path is empty")]
    EmptyPath,

    /// The source of a move ends in `.`, `..` or a root rather than a name, as in `src/.`.
    #[error("failed to move {}: it does not end in a name", .path.display())]
    SourceWithoutName {
        /// The source.
        path: PathBuf,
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

/// Failure of [`which`](crate::which) to find a tool.
#[derive(Debug, thiserror::Error)]
pub enum WhichError {
    /// The tool name is empty.
    #[error("the tool name is empty")]
    EmptyTool,

    /// No executable file is found for the tool.
    ///
    /// On Windows, an executable file has an extension listed in `PATHEXT`.
    /// On other platforms, the system must let the current user execute it.
    #[error("unable to locate the executable file {}", .tool.display())]
    NotFound {
        /// The tool as it was given.
        tool: PathBuf,
    },
}
