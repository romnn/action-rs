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

use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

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

/// Whether `a` and `b` name the same existing file, through links and hard links alike.
async fn is_same_file(a: &Path, b: &Path) -> bool {
    let (a, b) = (a.to_path_buf(), b.to_path_buf());
    tokio::task::spawn_blocking(move || same_file::is_same_file(a, b))
        .await
        .is_ok_and(|same| same.unwrap_or(false))
}

/// Returns the final name of `path`, or `None` when its last raw component is `.`, `..` or a
/// root, as in `src/.`.
///
/// [`Path::file_name`] skips a trailing `.`, while `@actions/io` reads `src/.` as the contents of
/// `src`.
fn file_name(path: &Path) -> Option<&OsStr> {
    let mut bytes = path.as_os_str().as_encoded_bytes();
    while let Some((&last, rest)) = bytes.split_last()
        && is_separator(last)
    {
        bytes = rest;
    }
    let ends_in_dot = bytes
        .strip_suffix(b".")
        .is_some_and(|rest| rest.last().is_none_or(|&byte| is_separator(byte)));
    if ends_in_dot { None } else { path.file_name() }
}

fn is_separator(byte: u8) -> bool {
    std::path::is_separator(char::from(byte))
}

/// Returns an unused hidden name next to `path`, for an entry that is renamed onto `path` or
/// that holds what was at `path` until a replacement succeeds.
fn temporary_sibling(path: &Path) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}", uuid::Uuid::new_v4()));
    path.with_file_name(name)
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
