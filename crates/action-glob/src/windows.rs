//! Path conventions of Windows.

use crate::pattern::{Anchored, Rooted};
use std::ffi::OsString;

/// The path separator, which `/` in a pattern is converted to.
pub(crate) const SEPARATOR: char = '\\';

/// Whether names compare without regard to case.
pub(crate) const IGNORE_CASE: bool = true;

/// The variable naming the home directory, as Node.js `os.homedir()` reads it.
pub(crate) const HOME_VARIABLE: &str = "USERPROFILE";

/// Converts `/` to `\` and collapses repeated separators, keeping the leading `\\` of a UNC path.
pub(crate) fn normalize_separators(text: &str) -> String {
    let text = text.replace('/', r"\");
    let without_leading = text.trim_start_matches(SEPARATOR);
    let is_unc = text.len() - without_leading.len() >= 2 && !without_leading.is_empty();
    let mut normalized = String::with_capacity(text.len() + 1);
    if is_unc {
        normalized.push(SEPARATOR);
    }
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
///
/// A root is a drive, such as `C:\`, or a UNC share, such as `\\server\share`.
pub(crate) fn split_absolute(path: &str) -> Option<Rooted<'_>> {
    // UNC root, such as `\\server\share`
    if let Some(unc) = path.strip_prefix(r"\\") {
        let mut parts = unc.splitn(3, SEPARATOR);
        let host = parts.next().unwrap_or_default();
        let share = parts.next().unwrap_or_default();
        let rest = parts.next().unwrap_or_default();
        let share_len = if share.is_empty() { 0 } else { share.len() + 1 };
        let root = path.get(..2 + host.len() + share_len)?;
        return Some(Rooted { root, rest });
    }

    // Drive root, such as `C:\`
    let root = path.get(..3)?;
    let mut chars = root.chars();
    let is_drive_root = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.next() == Some(':')
        && chars.next() == Some(SEPARATOR);
    is_drive_root.then(|| Rooted {
        root,
        rest: path.get(3..).unwrap_or_default(),
    })
}

/// Anchors a pattern rooted relative to the current drive, such as `C:foo` or `\foo`, as Node.js
/// resolves it against the working directory `cwd`.
///
/// `C:foo` is rooted at the working directory when it is on drive `C:`, and at `C:\` otherwise.
/// `\foo` is rooted at the root of the working directory.
pub(crate) fn anchor_drive_relative<'a>(pattern: &'a str, cwd: &str) -> Option<Anchored<'a>> {
    let mut chars = pattern.chars();
    let first = chars.next()?;

    // Drive without a root, such as `C:` or `C:foo`
    if first.is_ascii_alphabetic() && chars.next() == Some(':') {
        let rest = pattern.get(2..)?;
        let mut cwd_chars = cwd.chars();
        let same_drive = cwd_chars
            .next()
            .is_some_and(|drive| drive.eq_ignore_ascii_case(&first))
            && cwd_chars.next() == Some(':');
        let below_root = if same_drive {
            cwd.get(3..).unwrap_or_default()
        } else {
            ""
        };
        return Some(Anchored {
            directory: format!(r"{first}:\{below_root}"),
            rest,
        });
    }

    // Root of the current drive, such as `\` or `\foo`
    let rest = pattern.strip_prefix(SEPARATOR)?;
    let Rooted { root, .. } = split_absolute(cwd)?;
    Some(Anchored {
        directory: root.to_owned(),
        rest,
    })
}

/// Orders the entries of a directory as Node.js `fs.readdir` lists them.
///
/// libuv keeps the order Windows returns, which is the order of the directory index on NTFS, and
/// the order of the walk decides the hash of `hash_files`.
pub(crate) fn order_entries(_names: &mut [OsString]) {}
