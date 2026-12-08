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
pub use mv::{ExistingDestination, MoveOptions, mv};
pub use remove::rm_rf;
pub use which::{find_in_path, which};

use std::fs::Metadata;
use std::path::{Path, PathBuf};

/// Reads the metadata of `path`, following symbolic links, or `None` when nothing is there.
async fn metadata(path: &Path) -> Result<Option<Metadata>, Error> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Metadata {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Returns the entry named after `source` inside the directory `dir`.
///
/// A `source` without a final name, such as `..`, stands for `dir` itself.
fn entry_in(dir: &Path, source: &Path) -> PathBuf {
    match source.file_name() {
        Some(name) => dir.join(name),
        None => dir.to_path_buf(),
    }
}
