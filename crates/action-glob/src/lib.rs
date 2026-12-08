//! Port of the `@actions/glob` package of the GitHub Actions toolkit.
//!
//! A [`Globber`] finds the files and directories that match a list of patterns, one per line,
//! with the semantics of `@actions/glob`: `*`, `?`, `[...]` and `**`, `!` negation where later
//! patterns win, `#` comments, and `~` for the home directory.
//! [`hash_files`] hashes the matching files as the `hashFiles()` expression of a workflow does.
//!
//! # Examples
//!
//! ```
//! use action_core::env::OsEnv;
//! use action_glob::{GlobOptions, Globber};
//!
//! // Every Rust source below the working directory, except tests.
//! let patterns = ["**/*.rs", "!**/tests/**"].join("\n");
//! let globber = Globber::new(&patterns, GlobOptions::default().match_directories(false), &OsEnv)?;
//! for path in globber.walk() {
//!     println!("{}", path?.display());
//! }
//! # Ok::<_, Box<dyn std::error::Error>>(())
//! ```

mod globber;
mod hash_files;
mod pattern;
#[cfg(test)]
mod test_support;

cfg_select! {
    windows => {
        mod windows;
        use windows as platform;
    }
    _ => {
        mod unix;
        use unix as platform;
    }
}

pub use globber::{GlobError, GlobOptions, Globber, Walk};
pub use hash_files::{HashFilesError, HashFilesOptions, hash_files};
pub use pattern::PatternError;
