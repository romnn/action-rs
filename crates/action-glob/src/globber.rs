//! The globber, which walks the file system for the paths that match its patterns.

use crate::pattern::{ItemPath, MatchKind, Pattern, PatternError, fold_case};
use crate::platform;
use action_core::env;
use std::collections::HashSet;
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
/// // Match only files, and do not follow symbolic links, as when deleting the matches.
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
    /// Turn it off when deleting the matches, so the targets of links are not touched.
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
    /// everything below them, off by default.
    ///
    /// The hidden attribute of Windows does not count.
    #[must_use]
    pub fn exclude_hidden_files(mut self, exclude: bool) -> Self {
        self.exclude_hidden_files = exclude;
        self
    }
}

/// Finds the files and directories that match a list of patterns.
///
/// The patterns are text with one pattern per line, as `@actions/glob` takes them:
///
/// - Leading and trailing whitespace is trimmed, and empty lines and lines starting with `#` are
///   ignored.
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
/// The walk starts at the literal directory before the first glob of each pattern, so
/// `/src/**/*.rs` reads only below `/src`.
#[derive(Debug, Clone)]
pub struct Globber {
    options: GlobOptions,
    /// The patterns as matched: each parsed pattern, followed by its implicit descendants.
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
        let mut parsed = Vec::new();
        for line in patterns.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let pattern = Pattern::parse(line, env)?;
            let descendants = options
                .implicit_descendants
                .then(|| pattern.implicit_descendants())
                .flatten();
            parsed.push(pattern);
            parsed.extend(descendants);
        }
        let search_paths = search_paths(&parsed);
        Ok(Self {
            options,
            patterns: parsed,
            search_paths,
        })
    }

    /// Returns the directories the walk starts at: the literal directory before the first glob of
    /// each pattern that is not negated.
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
            pending_search_paths: Some(&self.search_paths),
            stack: Vec::new(),
            traversal_chain: Vec::new(),
        }
    }
}

/// Returns the search paths of the patterns that are not negated, leaving out duplicates and paths
/// below another search path.
fn search_paths(patterns: &[Pattern]) -> Vec<PathBuf> {
    let paths: Vec<PathBuf> = patterns
        .iter()
        .filter(|pattern| !pattern.negate)
        .map(Pattern::search_path)
        .collect();
    let key = |path: &Path| PathBuf::from(fold_case(&path.to_string_lossy()));
    let candidates: HashSet<PathBuf> = paths.iter().map(|path| key(path)).collect();
    let mut included = HashSet::new();
    let mut result = Vec::new();
    for path in paths {
        let path_key = key(&path);
        let has_ancestor = path_key
            .ancestors()
            .skip(1)
            .any(|ancestor| candidates.contains(ancestor));
        if !has_ancestor && included.insert(path_key) {
            result.push(path);
        }
    }
    result
}

/// An iterator over the matches of a [`Globber`], from [`Globber::walk`].
#[derive(Debug)]
pub struct Walk<'a> {
    globber: &'a Globber,
    /// The search paths, until the first call to `next` checks which exist.
    pending_search_paths: Option<&'a [PathBuf]>,
    /// The paths still to visit, the next one last.
    stack: Vec<SearchState>,
    /// The real paths of the directories from a search path down to the current item, to detect
    /// symbolic link cycles.
    traversal_chain: Vec<PathBuf>,
}

#[derive(Debug)]
struct SearchState {
    path: PathBuf,
    /// The depth below the search path, which is at depth 1.
    level: usize,
}

impl Iterator for Walk<'_> {
    type Item = Result<PathBuf, GlobError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(search_paths) = self.pending_search_paths.take()
            && let Err(err) = self.push_search_paths(search_paths)
        {
            return Some(Err(err));
        }
        while let Some(item) = self.stack.pop() {
            match self.visit(item) {
                Ok(Some(path)) => return Some(Ok(path)),
                Ok(None) => {}
                Err(err) => {
                    self.stack.clear();
                    return Some(Err(err));
                }
            }
        }
        None
    }
}

impl Walk<'_> {
    /// Pushes the search paths that exist, the first one last so it is visited first.
    fn push_search_paths(&mut self, search_paths: &[PathBuf]) -> Result<(), GlobError> {
        for path in search_paths.iter().rev() {
            // A broken symbolic link is detected later, when following links.
            match fs::symlink_metadata(path) {
                Ok(_) => self.stack.push(SearchState {
                    path: path.clone(),
                    level: 1,
                }),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    self.stack.clear();
                    return Err(GlobError::Io {
                        path: path.clone(),
                        source,
                    });
                }
            }
        }
        Ok(())
    }

    /// Visits one path, pushing its children to visit, and returns it if it matches.
    fn visit(&mut self, item: SearchState) -> Result<Option<PathBuf>, GlobError> {
        let options = self.globber.options;

        // Match
        let text = item.path.to_string_lossy();
        let Some(item_path) = ItemPath::parse(&text) else {
            return Ok(None);
        };
        let kind = self.match_kind(&item_path);
        let partial_match = kind.any()
            || self
                .globber
                .patterns
                .iter()
                .any(|pattern| !pattern.negate && pattern.partial_match(&item_path));
        if !partial_match {
            return Ok(None);
        }

        // Broken symbolic link, symbolic link cycle, or no longer exists
        let Some(metadata) = self.stat(&item)? else {
            return Ok(None);
        };

        // Hidden file or directory
        let is_hidden = item
            .path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        if options.exclude_hidden_files && is_hidden {
            return Ok(None);
        }

        // File
        if !metadata.is_dir() {
            return Ok(kind.file.then_some(item.path));
        }

        // Directory, whose children are visited in order after it
        let mut names = fs::read_dir(&item.path)
            .and_then(|entries| {
                entries
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| GlobError::Io {
                path: item.path.clone(),
                source,
            })?;
        platform::order_entries(&mut names);
        self.stack
            .extend(names.iter().rev().map(|name| SearchState {
                path: item.path.join(name),
                level: item.level + 1,
            }));
        Ok((kind.directory && options.match_directories).then_some(item.path))
    }

    /// Returns the kinds of item a path matches as, with later patterns winning.
    fn match_kind(&self, item: &ItemPath<'_>) -> MatchKind {
        self.globber
            .patterns
            .iter()
            .fold(MatchKind::default(), |kind, pattern| {
                if pattern.negate {
                    kind.difference(pattern.matches(item))
                } else {
                    kind.union(pattern.matches(item))
                }
            })
    }

    /// Returns the metadata of a path, or `None` for a broken symbolic link that is omitted or a
    /// directory that a symbolic link cycle leads back to.
    fn stat(&mut self, item: &SearchState) -> Result<Option<Metadata>, GlobError> {
        let io_error = |source| GlobError::Io {
            path: item.path.clone(),
            source,
        };
        let options = self.globber.options;
        if !options.follow_symbolic_links {
            return fs::symlink_metadata(&item.path).map(Some).map_err(io_error);
        }

        let metadata = match fs::metadata(&item.path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if options.omit_broken_symbolic_links {
                    return Ok(None);
                }
                return Err(GlobError::BrokenSymbolicLink {
                    path: item.path.clone(),
                });
            }
            Err(err) => return Err(io_error(err)),
        };
        if metadata.is_dir() {
            // Keep the real paths of the ancestors of this item only
            let real_path = fs::canonicalize(&item.path).map_err(io_error)?;
            self.traversal_chain.truncate(item.level.saturating_sub(1));
            if self.traversal_chain.contains(&real_path) {
                return Ok(None);
            }
            self.traversal_chain.push(real_path);
        }
        Ok(Some(metadata))
    }
}

#[cfg(test)]
mod tests {
    use super::{GlobError, GlobOptions, Globber};
    use crate::platform;
    use crate::test_support::{TempDir, symlink};
    use action_core::env::EnvMap;
    use std::path::PathBuf;

    fn glob_with(patterns: &str, options: GlobOptions) -> Result<Vec<PathBuf>, GlobError> {
        Globber::new(patterns, options, &EnvMap::default())
            .expect("valid patterns")
            .glob()
    }

    fn glob(patterns: &str) -> Vec<PathBuf> {
        glob_with(patterns, GlobOptions::default()).expect("glob")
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
        let found = glob("src/lib.r[s]\n./Cargo.toml");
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

    #[test]
    fn walk_yields_matches_one_at_a_time() {
        let dir = TempDir::new();
        let a = dir.file("a", "");
        let b = dir.file("b", "");
        let globber = Globber::new(
            &dir.pattern("*"),
            GlobOptions::default(),
            &EnvMap::default(),
        )
        .expect("valid patterns");
        let mut walk = globber.walk();
        assert_eq!(walk.next().transpose().expect("walk"), Some(a));
        assert_eq!(walk.next().transpose().expect("walk"), Some(b));
        assert_eq!(walk.next().transpose().expect("walk"), None);
    }
}
