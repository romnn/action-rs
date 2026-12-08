//! Port of the [`@actions/io`] package of the GitHub Actions toolkit.
//!
//! It copies, moves and removes files and directory trees, and finds tools in `PATH`.
//! The functions are async and run on tokio.
//!
//! ```
//! use action_core::env::OsEnv;
//! use action_io::{CopyOptions, cp, mkdir_p, rm_rf, which};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let dir = std::env::temp_dir().join(format!("action-io-example-{}", std::process::id()));
//! mkdir_p(dir.join("config")).await?;
//! tokio::fs::write(dir.join("config/settings.toml"), "").await?;
//!
//! let options = CopyOptions {
//!     recursive: true,
//!     ..CopyOptions::default()
//! };
//! cp(dir.join("config"), dir.join("backup"), options).await?;
//! assert!(dir.join("backup/settings.toml").is_file());
//! rm_rf(&dir).await?;
//!
//! if let Ok(git) = which(&OsEnv, "git").await {
//!     println!("git is at {}", git.display());
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Guarantees and limits
//!
//! The reasons are recorded in [ADR 3](https://github.com/romnn/action-rs/blob/main/adr/0003-io-mutates-forward-only-on-native-primitives.md).
//!
//! A failed [`cp`] or [`mv`] never loses or changes a source that does not alias the destination.
//! A destination that was being replaced may be left partly written or removed, as with `cp`,
//! `mv -f` and `@actions/io`.
//!
//! These aliases are known limits, which `@actions/io` has too:
//!
//! - a destination that names the source in another case on a case-insensitive volume;
//! - a destination file that is a hard link to a file of the source;
//! - a source link whose target lies in a directory that [`mv`] replaces.
//!
//! The operations are not atomic against other writers.
//! Keeping or refusing an existing destination, and refusing to copy a file onto itself, are
//! checks made before the change, so callers sharing a destination must take turns.
//! Sockets, FIFOs and devices are copied with the platform's native copy, which may fail or
//! block, as in `@actions/io`.
//!
//! [`@actions/io`]: https://github.com/actions/toolkit/tree/main/packages/io

mod copy;
mod error;
mod mkdir;
mod mv;
mod remove;
mod which;

#[cfg(test)]
mod test_support;

cfg_select! {
    unix => {
        mod unix;
        use unix as platform;
    }
    windows => {
        mod windows;
        use windows as platform;
    }
}

pub use copy::{CopyOptions, ExistingFile, IntoDirectory, cp};
pub use error::{Error, WhichError};
pub use mkdir::mkdir_p;
pub use mv::{ExistingDestination, mv};
pub use remove::rm_rf;
pub use which::{find_in_path, which};

use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Reads the metadata of `path`, following symbolic links, or `None` when nothing is there.
async fn metadata(path: &Path) -> Result<Option<Metadata>, Error> {
    found(path, tokio::fs::metadata(path).await)
}

/// Reads the metadata of the entry `path` itself, or `None` when there is no such entry.
///
/// A symbolic link is described itself, so a dangling link counts as an entry.
async fn entry_metadata(path: &Path) -> Result<Option<Metadata>, Error> {
    found(path, tokio::fs::symlink_metadata(path).await)
}

fn found(path: &Path, metadata: io::Result<Metadata>) -> Result<Option<Metadata>, Error> {
    match metadata {
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Metadata {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Returns the directory `path` is in, or `.` when `path` names no directory, as `x` does.
fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Returns the final name of `path`, or `None` when its last raw component is `.`, `..` or a
/// root, as in `src/.`.
///
/// [`Path::file_name`] skips a trailing `.`, while `@actions/io` reads `src/.` as the contents of
/// `src`.
fn file_name(path: &Path) -> Option<&OsStr> {
    if ends_in_dot(trim_separators(path)) {
        None
    } else {
        path.file_name()
    }
}

/// Returns `path` rebuilt from its components when it is spelled with a trailing separator or
/// `.`, as `link/` or `link/.` are, so that it names the entry itself.
fn plain_spelling(path: &Path) -> Option<PathBuf> {
    let trimmed = trim_separators(path);
    let trailing = trimmed.len() < path.as_os_str().len() || ends_in_dot(trimmed);
    trailing.then(|| path.components().collect())
}

/// Returns the bytes of `path` without its trailing separators.
fn trim_separators(path: &Path) -> &[u8] {
    let mut bytes = path.as_os_str().as_encoded_bytes();
    while let Some((&last, rest)) = bytes.split_last()
        && is_separator(last)
    {
        bytes = rest;
    }
    bytes
}

/// Whether the last component of the path spelled `bytes` is `.`.
fn ends_in_dot(bytes: &[u8]) -> bool {
    bytes
        .strip_suffix(b".")
        .is_some_and(|rest| rest.last().is_none_or(|&byte| is_separator(byte)))
}

fn is_separator(byte: u8) -> bool {
    std::path::is_separator(char::from(byte))
}

/// Whether the link `from` leads to the entry `to`, which replacing `to` would break.
///
/// It follows the chain of links from `from`, and checks every path on the way, with each
/// directory in it, against the entry `to` itself.
async fn link_reaches(from: &Path, to: &Path) -> Result<bool, Error> {
    /// As many links as Linux follows before it reports a loop.
    const MAX_LINKS: usize = 40;

    let mut link = from.to_path_buf();
    for _ in 0..MAX_LINKS {
        let target = tokio::fs::read_link(&link)
            .await
            .map_err(|source| Error::Metadata {
                path: link.clone(),
                source,
            })?;
        link = parent(&link).join(target);
        for step in link.ancestors() {
            if is_same_entry(step, to).await? {
                return Ok(true);
            }
        }
        // The chain ends at anything but a link, a path through a file included.
        match tokio::fs::symlink_metadata(&link).await {
            Ok(metadata) if metadata.is_symlink() => {}
            Ok(_) => return Ok(false),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(false);
            }
            Err(source) => return Err(Error::Metadata { path: link, source }),
        }
    }
    Ok(false)
}

/// Whether `a` and `b` name the same existing file, following links, or `false` when either is
/// missing.
async fn is_same_file(a: &Path, b: &Path) -> Result<bool, Error> {
    identity(b, platform::is_same_file(a, b).await)
}

/// Whether `a` and `b` are the same entry, a link compared as itself, or `false` when either is
/// missing.
async fn is_same_entry(a: &Path, b: &Path) -> Result<bool, Error> {
    identity(b, platform::is_same_entry(a, b).await)
}

fn identity(path: &Path, same: io::Result<bool>) -> Result<bool, Error> {
    match same {
        Ok(same) => Ok(same),
        // A path that does not exist, or runs through a file, names no entry.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(source) => Err(Error::Metadata {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Whether `path`, or a directory created on the way to it, is the canonical directory `dir` or
/// lies inside it.
///
/// Each existing part of `path` is resolved by the file system, and a missing part is a directory
/// created at that place, so `dir/new/../..` counts as inside `dir`.
async fn reaches_into(path: &Path, dir: &Path) -> Result<bool, Error> {
    let metadata_error = |source| Error::Metadata {
        path: path.to_path_buf(),
        source,
    };
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)
        .map_err(metadata_error)?
        .components()
    {
        match component {
            // `resolved` holds no links, so its parent is the directory before it.
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match tokio::fs::canonicalize(&resolved).await {
                    Ok(canonical) => resolved = canonical,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if resolved.starts_with(dir) {
                            return Ok(true);
                        }
                    }
                    Err(err) => return Err(metadata_error(err)),
                }
            }
            other => resolved.push(other),
        }
    }
    Ok(resolved.starts_with(dir))
}

#[cfg(test)]
mod tests {
    use super::file_name;
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn reads_a_trailing_dot_as_no_name() {
        // Names
        assert_eq!(file_name(Path::new("src")), Some(OsStr::new("src")));
        assert_eq!(file_name(Path::new("a/src/")), Some(OsStr::new("src")));
        assert_eq!(
            file_name(Path::new("a/.hidden")),
            Some(OsStr::new(".hidden"))
        );

        // No name
        for path in [".", "src/.", "src/./", "..", "src/..", "/"] {
            assert_eq!(file_name(Path::new(path)), None, "{path} has no name");
        }
    }
}
