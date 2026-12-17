//! The globber, which walks the file system for the paths that match its patterns.

use crate::pattern::{ItemPath, MatchKind, Pattern, PatternError};
use crate::platform::{self, IGNORE_CASE};
use action_core::env;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

/// Why walking the file system failed.
#[derive(Debug, thiserror::Error)]
pub enum GlobError {
    /// A symbolic link points to a path that does not exist, and
    /// [`GlobOptions::omit_broken_symbolic_links`] is off.
    #[error("no information found for the path {path:?}, which may be a broken symbolic link")]
    BrokenSymbolicLink {
        /// The symbolic link.
        path: PathBuf,
    },
    /// A path cannot be inspected or a directory cannot be read.
    #[error("failed to read {path:?}")]
    Io {
        /// The path that cannot be read.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

/// Options that control what a [`Globber`] matches, with the defaults of `@actions/glob`.
///
/// # Examples
///
/// ```
/// use action_glob::GlobOptions;
///
/// // Match only files, without following symbolic links below the literal start of a pattern.
/// let options = GlobOptions::default()
///     .match_directories(false)
///     .follow_symbolic_links(false);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobOptions {
    follow_symbolic_links: bool,
    implicit_descendants: bool,
    match_directories: bool,
    omit_broken_symbolic_links: bool,
    exclude_hidden_files: bool,
}

impl Default for GlobOptions {
    fn default() -> Self {
        Self {
            follow_symbolic_links: true,
            implicit_descendants: true,
            match_directories: true,
            omit_broken_symbolic_links: true,
            exclude_hidden_files: false,
        }
    }
}

impl GlobOptions {
    /// Sets whether to follow symbolic links, on by default.
    ///
    /// A followed link to a directory is searched like the directory, and a link that leads back
    /// to a directory already being searched is skipped.
    ///
    /// Off, the walk does not descend through links it finds, but the search path, the literal
    /// directory before the first glob of a pattern, is opened as the operating system resolves
    /// it.
    /// So `link/cache/*` lists the target of `link` even when links are not followed.
    /// Before deleting matches, make sure no component of that literal prefix is a link.
    #[must_use]
    pub fn follow_symbolic_links(mut self, follow: bool) -> Self {
        self.follow_symbolic_links = follow;
        self
    }

    /// Sets whether a pattern that matches a directory also matches its descendants, on by
    /// default.
    ///
    /// With it, `my-dir`, `my-dir/` and `my-dir/**` match the same paths.
    #[must_use]
    pub fn implicit_descendants(mut self, implicit: bool) -> Self {
        self.implicit_descendants = implicit;
        self
    }

    /// Sets whether matching directories are part of the result, on by default.
    #[must_use]
    pub fn match_directories(mut self, include: bool) -> Self {
        self.match_directories = include;
        self
    }

    /// Sets whether a symbolic link to a path that does not exist is left out of the result, on
    /// by default.
    ///
    /// Off, such a link fails the walk with [`GlobError::BrokenSymbolicLink`].
    /// It only matters while [`Self::follow_symbolic_links`] is on.
    #[must_use]
    pub fn omit_broken_symbolic_links(mut self, omit: bool) -> Self {
        self.omit_broken_symbolic_links = omit;
        self
    }

    /// Sets whether files and directories whose names start with `.` are left out, along with
    /// everything the walk would find below them, off by default.
    ///
    /// Only the name of each path the walk visits is checked, and the walk starts at the search
    /// path, the literal directory before the first glob of a pattern.
    /// So `.hidden/sub/*` still matches the files in `.hidden/sub`.
    /// The hidden attribute of Windows does not count.
    #[must_use]
    pub fn exclude_hidden_files(mut self, exclude: bool) -> Self {
        self.exclude_hidden_files = exclude;
        self
    }
}

/// Finds the files and directories that match a list of patterns, as `@actions/glob` 0.7.0 does.
///
/// The patterns are text with one pattern per line, as `@actions/glob` takes them:
///
/// - Leading and trailing whitespace is trimmed as JavaScript trims it, and empty lines and
///   lines starting with `#` are ignored.
///   On Windows, a lone `\r` also ends a line.
/// - A leading `!` negates the pattern, removing what it matches from what earlier patterns
///   matched.
///   Later patterns win.
/// - `*` matches any characters in a name, `?` one character, and `[...]` one of a set of
///   characters, such as `[abc]`, `[a-z]` or `[!a-z]`.
///   `*` and `?` match a leading `.` too.
/// - `**` as a whole path component matches any number of directories.
/// - A pattern that ends with `/` matches only directories.
/// - `\` escapes the next character, except on Windows, where it separates path components as
///   `/` does.
/// - A leading `~` is the home directory, from `HOME`, or `USERPROFILE` on Windows.
/// - A relative pattern is rooted at the working directory.
///   `.` and `..` components are not allowed, except a leading `.`.
///
/// Names match without regard to case on Windows, and with case elsewhere, macOS included.
///
/// The walk starts at the search path of each pattern, the literal directory before its first
/// glob, so `/src/**/*.rs` reads only below `/src`.
/// The search path is inferred as `@actions/glob` infers it, which reads some bracket expressions
/// differently from the matcher: `[]x]` is the literal name `[]x]` and `[!]` the literal name `!`.
/// Where such a pattern sets the search path, as `[]x]/*` alone does, it matches nothing, as with
/// `@actions/glob`, because the walk starts at a path the matcher rejects.
/// Where another pattern starts the walk higher up, the matcher's reading applies: after
/// `Cargo.*`, the negation `![]C]argo.toml` removes `Cargo.toml`.
///
/// See the [crate documentation](crate) for where this port differs from `@actions/glob`.
#[derive(Debug, Clone)]
pub struct Globber {
    options: GlobOptions,
    patterns: Vec<Pattern>,
    search_paths: Vec<PathBuf>,
}

impl Globber {
    /// Parses `patterns`, one per line, for matching with `options`.
    ///
    /// `env` names the home directory a leading `~` stands for.
    ///
    /// # Errors
    ///
    /// Returns a [`PatternError`] for the first pattern that is invalid, such as one with a `..`
    /// component, or one starting with `~` when `env` names no home directory.
    pub fn new(
        patterns: &str,
        options: GlobOptions,
        env: &impl env::Read,
    ) -> Result<Self, PatternError> {
        // Windows also ends a line at a lone `\r`, and elsewhere trimming removes a `\r`.
        let lines = patterns
            .split(|c| c == '\n' || cfg!(windows) && c == '\r')
            .map(action_core::input::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let patterns = lines
            .map(|line| Pattern::parse(line, options.implicit_descendants, env))
            .collect::<Result<Vec<_>, _>>()?;
        let search_paths = search_paths(&patterns);
        Ok(Self {
            options,
            patterns,
            search_paths,
        })
    }

    /// Returns the directories the walk starts at: the search path of each pattern that is not
    /// negated.
    ///
    /// Duplicates and directories below another one are left out, so `/foo/*` and `/foo/bar/*`
    /// give `/foo`.
    #[must_use]
    pub fn search_paths(&self) -> &[PathBuf] {
        &self.search_paths
    }

    /// Returns the matching files and directories.
    ///
    /// The paths are in the order of [`Self::walk`].
    ///
    /// # Errors
    ///
    /// Returns a [`GlobError`] when a path cannot be read, or for a broken symbolic link while
    /// [`GlobOptions::omit_broken_symbolic_links`] is off.
    pub fn glob(&self) -> Result<Vec<PathBuf>, GlobError> {
        self.walk().collect()
    }

    /// Returns an iterator over the matching files and directories, which reads the file system
    /// as it goes.
    ///
    /// The walk is depth first, from each search path in turn, with a directory before its
    /// descendants.
    /// A directory is listed only when the walk moves past it, so a matching directory is
    /// yielded even if listing it then fails.
    /// On Unix the entries of a directory are in the order of their bytes, and on Windows in the
    /// order the file system lists them, as `@actions/glob` orders them.
    ///
    /// The file system is read with blocking calls; in async code, run the walk in
    /// `tokio::task::spawn_blocking` or a similar thread.
    ///
    /// The iterator ends after the first error.
    #[must_use]
    pub fn walk(&self) -> Walk<'_> {
        Walk {
            globber: self,
            search_paths: None,
            directories: Vec::new(),
        }
    }
}

/// Returns the search paths of the patterns that are not negated, in order, leaving out
/// duplicates and paths below another search path.
fn search_paths(patterns: &[Pattern]) -> Vec<PathBuf> {
    // `@actions/glob` compares the search paths in upper case on Windows.
    let key = |path: &Path| {
        if IGNORE_CASE {
            PathBuf::from(path.to_string_lossy().to_uppercase())
        } else {
            path.to_path_buf()
        }
    };
    let positive = || patterns.iter().filter(|pattern| !pattern.negate);

    // Whether each search path is in the result yet
    let mut included: HashMap<PathBuf, bool> = positive()
        .map(|pattern| (key(&pattern.search_path), false))
        .collect();
    let mut result = Vec::new();
    for pattern in positive() {
        let path_key = key(&pattern.search_path);
        let has_ancestor = path_key
            .ancestors()
            .skip(1)
            .any(|ancestor| included.contains_key(ancestor));
        if !has_ancestor && let Some(included @ false) = included.get_mut(&path_key) {
            *included = true;
            result.push(pattern.search_path.clone());
        }
    }
    result
}

/// An iterator over the matches of a [`Globber`], from [`Globber::walk`].
#[derive(Debug)]
pub struct Walk<'a> {
    globber: &'a Globber,
    /// The search paths that exist and are still to walk, read on the first call to `next`.
    search_paths: Option<std::vec::IntoIter<PathBuf>>,
    /// The directories from a search path down to the item being visited.
    directories: Vec<Directory>,
}

/// A directory the walk is inside.
#[derive(Debug)]
struct Directory {
    path: PathBuf,
    /// The real path while symbolic links are followed, to detect cycles.
    real_path: Option<PathBuf>,
    /// The names still to visit, listed when the walk first moves past the directory.
    entries: Option<std::vec::IntoIter<OsString>>,
}

impl Directory {
    /// Returns the path of the next entry to visit, listing the directory first if needed.
    fn next_entry(&mut self) -> Result<Option<PathBuf>, GlobError> {
        if self.entries.is_none() {
            let mut names = fs::read_dir(&self.path)
                .and_then(|entries| {
                    entries
                        .map(|entry| entry.map(|entry| entry.file_name()))
                        .collect::<Result<Vec<_>, _>>()
                })
                .map_err(|source| GlobError::Io {
                    path: self.path.clone(),
                    source,
                })?;
            platform::order_entries(&mut names);
            self.entries = Some(names.into_iter());
        }
        let name = self.entries.as_mut().and_then(Iterator::next);
        Ok(name.map(|name| self.path.join(name)))
    }
}

impl Iterator for Walk<'_> {
    type Item = Result<PathBuf, GlobError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.step() {
            Ok(path) => path.map(Ok),
            Err(err) => {
                self.search_paths = Some(Vec::new().into_iter());
                self.directories.clear();
                Some(Err(err))
            }
        }
    }
}

impl Walk<'_> {
    /// Visits paths until one matches, and returns it, or `None` when the walk is done.
    fn step(&mut self) -> Result<Option<PathBuf>, GlobError> {
        if self.search_paths.is_none() {
            self.search_paths = Some(existing_search_paths(&self.globber.search_paths)?);
        }
        loop {
            let path = if let Some(directory) = self.directories.last_mut() {
                let Some(path) = directory.next_entry()? else {
                    self.directories.pop();
                    continue;
                };
                path
            } else {
                let Some(path) = self.search_paths.as_mut().and_then(Iterator::next) else {
                    return Ok(None);
                };
                path
            };
            if let Some(path) = self.visit(path)? {
                return Ok(Some(path));
            }
        }
    }

    /// Visits one path, entering it if it is a directory, and returns it if it matches.
    fn visit(&mut self, path: PathBuf) -> Result<Option<PathBuf>, GlobError> {
        let options = self.globber.options;

        // Match
        let text = path.to_string_lossy();
        let Some(item) = ItemPath::parse(&text) else {
            return Ok(None);
        };
        let patterns = &self.globber.patterns;
        let kind = patterns.iter().fold(MatchKind::default(), |kind, pattern| {
            if pattern.negate {
                kind.difference(pattern.matches(&item))
            } else {
                kind.union(pattern.matches(&item))
            }
        });
        let partial_match = kind.any()
            || patterns
                .iter()
                .any(|pattern| !pattern.negate && pattern.partial_match(&item));
        if !partial_match {
            return Ok(None);
        }

        // Broken symbolic link, or no longer exists
        let Some(metadata) = self.stat(&path)? else {
            return Ok(None);
        };

        // Hidden file or directory
        let is_hidden = path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        if options.exclude_hidden_files && is_hidden {
            return Ok(None);
        }

        // File
        if !metadata.is_dir() {
            return Ok(kind.file.then_some(path));
        }

        // Directory, unless a symbolic link cycle leads back to an ancestor
        let real_path = if options.follow_symbolic_links {
            let real_path = fs::canonicalize(&path).map_err(|source| GlobError::Io {
                path: path.clone(),
                source,
            })?;
            let is_cycle = self
                .directories
                .iter()
                .any(|directory| directory.real_path.as_ref() == Some(&real_path));
            if is_cycle {
                return Ok(None);
            }
            Some(real_path)
        } else {
            None
        };
        let matched = kind.directory && options.match_directories;
        self.directories.push(Directory {
            path: path.clone(),
            real_path,
            entries: None,
        });
        Ok(matched.then_some(path))
    }

    /// Returns the metadata of a path, following symbolic links if the options say so, or `None`
    /// for a broken symbolic link that is omitted.
    fn stat(&self, path: &Path) -> Result<Option<Metadata>, GlobError> {
        let options = self.globber.options;
        let io_error = |source| GlobError::Io {
            path: path.to_path_buf(),
            source,
        };
        if !options.follow_symbolic_links {
            return fs::symlink_metadata(path).map(Some).map_err(io_error);
        }
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if options.omit_broken_symbolic_links {
                    Ok(None)
                } else {
                    Err(GlobError::BrokenSymbolicLink {
                        path: path.to_path_buf(),
                    })
                }
            }
            Err(err) => Err(io_error(err)),
        }
    }
}

/// Returns the search paths that exist, as `@actions/glob` checks them before the walk.
fn existing_search_paths(
    search_paths: &[PathBuf],
) -> Result<std::vec::IntoIter<PathBuf>, GlobError> {
    let mut existing = Vec::new();
    for path in search_paths {
        // A broken symbolic link is detected later, when following links.
        match fs::symlink_metadata(path) {
            Ok(_) => existing.push(path.clone()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(GlobError::Io {
                    path: path.clone(),
                    source,
                });
            }
        }
    }
    Ok(existing.into_iter())
}

#[cfg(test)]
mod tests {
    use super::{GlobError, GlobOptions, Globber};
    use crate::platform;
    use crate::test_support::{TempDir, symlink};
    use action_core::env::EnvMap;
    use indoc::{formatdoc, indoc};
    use std::path::PathBuf;

    fn glob_with(patterns: &str, options: GlobOptions) -> Result<Vec<PathBuf>, GlobError> {
        Globber::new(patterns, options, &EnvMap::default())
            .expect("valid patterns")
            .glob()
    }

    fn glob(patterns: &str) -> Vec<PathBuf> {
        glob_with(patterns, GlobOptions::default()).expect("glob")
    }

    /// A bracket expression the search-path parser reads as a literal name still matches as a
    /// class when another pattern starts the walk.
    #[test]
    fn bracket_search_paths_apply_only_to_their_own_pattern() {
        let dir = TempDir::new();
        dir.file("Cargo.toml", "");
        let lock = dir.file("Cargo.lock", "");

        // Alone, the walk starts at the missing directory `[]C]argo.toml`
        assert_eq!(glob(&dir.pattern("[]C]argo.toml")), [] as [PathBuf; 0]);

        // After `Cargo.*`, the class `[]C]` matches the `C` of `Cargo.toml`
        let patterns = formatdoc! {"
            {}
            !{}",
            dir.pattern("Cargo.*"),
            dir.pattern("[]C]argo.toml"),
        };
        assert_eq!(glob(&patterns), [lock]);
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "");
        dir.file("b.txt", "");
        let patterns = format!(
            "# {}\n\n   \n  {}  \n",
            dir.pattern("b.txt"),
            dir.pattern("a.txt")
        );
        assert_eq!(glob(&patterns), [a]);
    }

    #[test]
    fn later_patterns_win_over_negations() {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "");
        let b = dir.file("b.txt", "");
        dir.file("c.log", "");
        let all_text = &dir.pattern("*.txt");
        let not_b = &format!("!{}", dir.pattern("b.txt"));
        let b_again = &dir.pattern("b.txt");

        // A negation removes a match of an earlier pattern
        assert_eq!(
            glob(&[all_text, not_b].map(String::as_str).join("\n")),
            std::slice::from_ref(&a)
        );

        // A later pattern adds it back
        assert_eq!(
            glob(&[all_text, not_b, b_again].map(String::as_str).join("\n")),
            [a.clone(), b]
        );

        // A negation does not remove what a later pattern matches
        assert_eq!(
            glob(&[not_b, all_text].map(String::as_str).join("\n")).len(),
            2
        );
    }

    #[test]
    fn globstar_finds_files_at_any_depth_in_walk_order() {
        let dir = TempDir::new();
        let top = dir.file("a1.txt", "");
        let nested = dir.file("a10/b/c.txt", "");
        let shallow = dir.file("a2.txt", "");
        dir.file("a10/b/c.log", "");

        // Depth first, with names in the same order on every platform
        let found = glob_with(
            &dir.pattern("**/*.txt"),
            GlobOptions::default().match_directories(false),
        )
        .expect("glob");
        assert_eq!(found, [top, nested, shallow]);
    }

    #[test]
    fn a_directory_comes_before_its_descendants() {
        let dir = TempDir::new();
        let a = dir.dir("a");
        let x = dir.file("a/x", "");
        let a_txt = dir.file("a.txt", "");
        assert_eq!(
            glob(&dir.pattern("*")),
            [a, x, a_txt],
            "`a` sorts before `a.txt`, and its descendant `a/x` follows it"
        );
    }

    #[test]
    fn a_directory_matches_its_descendants_implicitly() {
        let dir = TempDir::new();
        let parent = dir.dir("parent");
        let child = dir.file("parent/child.txt", "");
        let grandchild = dir.file("parent/sub/grandchild.txt", "");
        let sub = dir.join("parent/sub");

        let expected = [parent.clone(), child, sub, grandchild];
        assert_eq!(glob(&dir.pattern("parent")), expected);
        assert_eq!(glob(&dir.pattern("parent/")), expected);
        assert_eq!(glob(&dir.pattern("parent/**")), expected);

        // Without implicit descendants, only the directory itself
        let options = GlobOptions::default().implicit_descendants(false);
        assert_eq!(
            glob_with(&dir.pattern("parent"), options).expect("glob"),
            [parent]
        );
    }

    #[test]
    fn trailing_separator_matches_only_directories() {
        let dir = TempDir::new();
        let sub = dir.dir("sub");
        dir.file("file", "");
        let options = GlobOptions::default().implicit_descendants(false);
        assert_eq!(glob_with(&dir.pattern("*/"), options).expect("glob"), [sub]);
    }

    #[test]
    fn match_directories_off_leaves_out_directories() {
        let dir = TempDir::new();
        dir.dir("empty");
        let file = dir.file("sub/file", "");
        let options = GlobOptions::default().match_directories(false);
        assert_eq!(
            glob_with(&dir.pattern("**"), options).expect("glob"),
            [file]
        );
    }

    #[test]
    fn hidden_files_are_excluded_on_request() {
        let dir = TempDir::new();
        let env_file = dir.file(".env", "");
        let hidden_child = dir.file(".hidden/child", "");
        let visible = dir.file("visible", "");
        let hidden_dir = dir.join(".hidden");
        let options = GlobOptions::default().match_directories(false);

        // Included by default
        assert_eq!(
            glob_with(&dir.pattern("**"), options).expect("glob"),
            [env_file, hidden_child, visible.clone()]
        );

        // Excluded with everything below a hidden directory
        let options = options.exclude_hidden_files(true);
        assert_eq!(
            glob_with(&dir.pattern("**"), options).expect("glob"),
            [visible]
        );

        // Even when the pattern names the hidden directory
        assert_eq!(
            glob_with(&hidden_dir.display().to_string(), options).expect("glob"),
            [] as [PathBuf; 0]
        );
    }

    #[test]
    fn missing_search_paths_match_nothing() {
        let dir = TempDir::new();
        assert_eq!(glob(&dir.pattern("missing/**")), [] as [PathBuf; 0]);
    }

    #[test]
    fn search_paths_leave_out_duplicates_and_descendants() {
        let dir = TempDir::new();
        let patterns = [
            dir.pattern("foo/bar/*"),
            dir.pattern("foo/*"),
            dir.pattern("foo/*.txt"),
            format!("!{}", dir.pattern("other/*")),
            dir.pattern("baz/**"),
        ]
        .join("\n");
        let globber = Globber::new(&patterns, GlobOptions::default(), &EnvMap::default())
            .expect("valid patterns");
        assert_eq!(globber.search_paths(), [dir.join("foo"), dir.join("baz")]);
    }

    #[test]
    fn names_match_without_case_on_windows_only() {
        let dir = TempDir::new();
        let file = dir.file("a.txt", "");
        let found = glob(&dir.pattern("*.TXT"));
        if cfg!(windows) {
            assert_eq!(found, [file]);
        } else {
            assert_eq!(found, [] as [PathBuf; 0], "macOS and Linux match with case");
        }
    }

    #[test]
    fn tilde_is_the_home_directory() {
        let home = TempDir::new();
        let file = home.file("projects/a.txt", "");
        let env = EnvMap::from_iter([(platform::HOME_VARIABLE, home.path().as_os_str())]);
        let globber =
            Globber::new("~/projects/*.txt", GlobOptions::default(), &env).expect("valid patterns");
        assert_eq!(globber.glob().expect("glob"), [file]);
    }

    #[test]
    fn relative_patterns_are_rooted_at_the_working_directory() {
        // Tests run in the directory of the crate.
        let cwd = std::env::current_dir().expect("working directory");
        let found = glob(indoc! {"
            src/lib.r[s]
            ./Cargo.toml"});
        assert_eq!(
            found,
            [cwd.join("src").join("lib.rs"), cwd.join("Cargo.toml")]
        );
    }

    #[test]
    fn symbolic_links_are_followed_by_default() {
        let dir = TempDir::new();
        let target = dir.file("target/file", "");
        let link = dir.join("link");
        if !symlink(&dir.join("target"), &link) {
            return;
        }
        let options = GlobOptions::default().match_directories(false);

        // Followed, the link is searched like the directory it points to
        let found = glob_with(&dir.pattern("**"), options).expect("glob");
        assert_eq!(found, [link.join("file"), target.clone()]);

        // Not followed, the link is a match of its own
        let options = options.follow_symbolic_links(false);
        let found = glob_with(&dir.pattern("**"), options).expect("glob");
        assert_eq!(found, [link, target]);
    }

    #[test]
    fn broken_symbolic_links_are_omitted_by_default() {
        let dir = TempDir::new();
        let link = dir.join("broken");
        if !symlink(&dir.join("missing"), &link) {
            return;
        }
        let file = dir.file("file", "");

        assert_eq!(glob(&dir.pattern("*")), std::slice::from_ref(&file));

        // An error when not omitted
        let options = GlobOptions::default().omit_broken_symbolic_links(false);
        assert!(matches!(
            glob_with(&dir.pattern("*"), options),
            Err(GlobError::BrokenSymbolicLink { path }) if path == link
        ));

        // A match of its own when links are not followed
        let options = options.follow_symbolic_links(false);
        assert_eq!(
            glob_with(&dir.pattern("*"), options).expect("glob"),
            [link, file]
        );
    }

    #[test]
    fn symbolic_link_cycles_are_not_followed() {
        let dir = TempDir::new();
        let file = dir.file("parent/file", "");
        let link = dir.join("parent/loop");
        if !symlink(&dir.join("parent"), &link) {
            return;
        }

        // The link leads back to its own ancestor, so the walk skips it
        let found = glob(&dir.pattern("**"));
        assert_eq!(found, [dir.path().to_path_buf(), dir.join("parent"), file]);
    }

    /// A matching directory is yielded before the walk lists it, so it is returned even when
    /// listing it fails, which the next call reports.
    #[cfg(unix)]
    #[test]
    fn a_matching_directory_is_yielded_before_listing_it_fails() {
        use std::fs::{self, Permissions};
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new();
        let locked = dir.dir("locked");
        fs::set_permissions(&locked, Permissions::from_mode(0o000)).expect("lock directory");
        let unlock = || {
            fs::set_permissions(&locked, Permissions::from_mode(0o755)).expect("unlock directory");
        };
        if fs::read_dir(&locked).is_ok() {
            unlock();
            eprintln!("skipped: permissions are not enforced for this user");
            return;
        }

        let globber = Globber::new(
            &dir.pattern("locked"),
            GlobOptions::default(),
            &EnvMap::default(),
        )
        .expect("valid patterns");
        let mut walk = globber.walk();
        let first = walk.next();
        let second = walk.next();
        let third = walk.next();
        unlock();

        assert!(matches!(first, Some(Ok(path)) if path == locked));
        assert!(matches!(second, Some(Err(GlobError::Io { path, .. })) if path == locked));
        assert!(third.is_none(), "the walk ends after an error");
    }

    #[test]
    fn lines_are_split_and_trimmed_as_the_official_globber_does() {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "");
        let b = dir.file("b.txt", "");

        // A byte order mark and surrounding whitespace are trimmed, and `\r\n` ends a line
        let patterns = formatdoc! {"
            \u{feff}{}\r
            \t{}\r
            ",
            dir.pattern("a.txt"),
            dir.pattern("b.txt"),
        };
        assert_eq!(glob(&patterns), [a.clone(), b.clone()]);

        // A lone `\r` ends a line only on Windows
        let patterns = format!("{}\r{}", dir.pattern("a.txt"), dir.pattern("b.txt"));
        let expected = if cfg!(windows) { vec![a, b] } else { vec![] };
        assert_eq!(glob(&patterns), expected);
    }
}
