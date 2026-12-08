//! Path conventions of Linux, macOS and other Unix-like systems.

use crate::pattern::{Anchored, Rooted};
use std::ffi::OsString;

/// The path separator.
pub(crate) const SEPARATOR: char = '/';

/// Whether names compare without regard to case.
///
/// `@actions/glob` matches case-insensitively only on Windows, so macOS matches with case even on
/// a case-insensitive file system.
pub(crate) const IGNORE_CASE: bool = false;

/// The variable naming the home directory, as Node.js `os.homedir()` reads it.
pub(crate) const HOME_VARIABLE: &str = "HOME";

/// Collapses repeated separators.
pub(crate) fn normalize_separators(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut previous_separator = false;
    for c in text.chars() {
        let is_separator = c == SEPARATOR;
        if !(is_separator && previous_separator) {
            normalized.push(c);
        }
        previous_separator = is_separator;
    }
    normalized
}

/// Splits a normalized absolute path into its root and the rest, or returns `None` for a relative
/// one.
pub(crate) fn split_absolute(path: &str) -> Option<Rooted<'_>> {
    let rest = path.strip_prefix(SEPARATOR)?;
    Some(Rooted { root: "/", rest })
}

/// Anchors a pattern rooted relative to the current drive, which Unix does not have.
pub(crate) fn anchor_drive_relative<'a>(_pattern: &'a str, _cwd: &str) -> Option<Anchored<'a>> {
    None
}

/// Orders the entries of a directory as Node.js `fs.readdir` lists them.
///
/// libuv sorts the entries of `scandir` by their bytes, and the order of the walk decides the hash
/// of `hash_files`.
pub(crate) fn order_entries(names: &mut [OsString]) {
    names.sort_unstable();
}
