//! Port of the `@actions/glob` package of the GitHub Actions toolkit.
//!
//! A [`Globber`] finds the files and directories that match a list of patterns, one per line,
//! as `@actions/glob` 0.7.0 does: `*`, `?`, `[...]` and `**`, `!` negation where later patterns
//! win, `#` comments, and `~` for the home directory.
//! [`hash_files`] computes the hash of the `hashFiles()` expression of runner v2.338.2, which
//! cache keys depend on.
//! [ADR 4](https://github.com/romnn/action-rs/blob/main/adr/0004-glob-mirrors-actions-glob-and-hash-files-the-runner.md)
//! records why the two follow different references.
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
//!
//! # Differences from `@actions/glob` 0.7.0
//!
//! - POSIX classes such as `[[:alpha:]]` are not supported.
//!   The `[` and `:` in them are members of the bracket expression.
//! - `?` and a bracket expression match one Unicode scalar value, where JavaScript matches one
//!   UTF-16 code unit, so `?.txt` matches `😀.txt` here and `??.txt` matches it there.
//! - A name that is not valid UTF-8 is matched by its lossy conversion, but returned and read as
//!   it is, where Node.js holds the converted name and cannot open it.
//! - A leading `~` needs `HOME`, or `USERPROFILE` on Windows, in the environment the
//!   [`Globber`] is given, and is [`PatternError::HomeUnset`] without it, where Node.js also asks
//!   the account database.
//! - On Windows, a bracket expression compares characters by their single upper and lower case,
//!   which differs from JavaScript for the few whose case mappings are not one to one: `[kK]`
//!   matches the Kelvin sign `K` here, and `[ςa]` does not match `σ`.
//! - On Windows, a glob in the server or share of a UNC root is
//!   [`PatternError::GlobInRoot`], where `@actions/glob` reads `\\server\shar[e]` as the share
//!   `share`.
//!   `\\server\share\**\b` finds `b` in subdirectories of the share, which `@actions/glob`
//!   misses, and `C:foo` and `\foo` resolve against a working directory on a UNC share, which
//!   `@actions/glob` rejects.
//!
//! The walk starts at the literal directory before the first glob of each pattern, which the
//! operating system opens as it resolves it.
//! So a symbolic link in that prefix is followed even when links are not, a hidden directory in
//! it is not excluded, and a link to a file is read as its target.
//! Check the prefix before deleting matches or relying on the containment of
//! [`hash_files`].
//!
//! # Differences of `hash_files` from runner v2.338.2
//!
//! Each of these changes which files are hashed, and so the hash, besides the differences of the
//! [`Globber`] above other than POSIX classes, which the runner does not support either:
//!
//! - The runner matches with minimatch 3, which reads a bracket expression with a reversed range,
//!   such as `[z-a]`, as its literal text, where this port matches nothing for it, so `[z-al]`
//!   matches `l` here and the name `[z-al]` there.
//!   It reads `[!]` and `[^]` as any one character, where here they match their literal text, or
//!   nothing when they set the search path themselves.
//! - The runner does not follow symbolic links unless the expression passes
//!   `--follow-symbolic-links`, where [`hash_files`] follows them by default, as `@actions/glob`
//!   does.
//! - The runner takes its working directory as the workspace, where [`hash_files`] takes
//!   `GITHUB_WORKSPACE`, and the working directory only where that is unset or empty.
//!   The two are the same in an action unless the workflow changes the working directory.
//! - A workspace that ends with a separator contains the files below it, where the text
//!   comparison of `@actions/glob` 0.7.0 finds none.
//! - A matched path whose `..` components lead out of the workspace, as they can through `HOME`,
//!   is outside it, where the runner compares the text and hashes the file.
//!
//! [`hash_files`] documents how to reproduce the runner's hash.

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
