//! The hash of the files that match a list of patterns, as the `hashFiles()` expression computes it.

use crate::globber::{GlobError, GlobOptions, Globber};
use crate::pattern::PatternError;
use action_core::env;
use sha2::{Digest as _, Sha256};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

/// Why the files cannot be hashed.
#[derive(Debug, thiserror::Error)]
pub enum HashFilesError {
    /// A pattern is invalid.
    #[error(transparent)]
    Pattern(#[from] PatternError),
    /// Walking the file system failed.
    #[error(transparent)]
    Glob(#[from] GlobError),
    /// The workspace is not given, and the working directory it defaults to cannot be read.
    #[error("failed to read the working directory")]
    WorkingDirectory(#[source] io::Error),
    /// A matching file cannot be read.
    #[error("failed to read {path:?}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

/// Options for [`hash_files`], which follow symbolic links by default as `@actions/glob` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashFilesOptions {
    follow_symbolic_links: bool,
    workspace: Option<PathBuf>,
}

impl Default for HashFilesOptions {
    fn default() -> Self {
        Self {
            follow_symbolic_links: true,
            workspace: None,
        }
    }
}

impl HashFilesOptions {
    /// Sets whether to follow symbolic links, on by default as in `@actions/glob`.
    ///
    /// The `hashFiles()` expression of the runner turns it off unless its first argument is
    /// `--follow-symbolic-links`, so turn it off to reproduce the runner.
    #[must_use]
    pub fn follow_symbolic_links(mut self, follow: bool) -> Self {
        self.follow_symbolic_links = follow;
        self
    }

    /// Sets the workspace, the directory the hashed files must be below.
    ///
    /// Without it, or when it is empty, the workspace is the working directory, as in the runner.
    /// A relative workspace, such as `.`, is below the working directory.
    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<PathBuf>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }
}

/// Returns the SHA-256 hash of the files that match `patterns`, in lowercase hex, or `None` when no
/// file matches.
///
/// The hash is the one the `hashFiles()` expression of runner v2.338.2 computes: the SHA-256 of
/// the SHA-256 digests of the matching files, concatenated in the order of [`Globber::walk`].
/// Only files below the workspace count; directories and paths outside it are skipped.
/// The [crate documentation](crate) lists the cases where the hash differs from the runner's.
///
/// The patterns are those of [`Globber`], and `env` gives the home directory for `~`.
/// Files are read with blocking calls; in async code, call this in `tokio::task::spawn_blocking`
/// or a similar thread.
///
/// Whether a path is below the workspace is decided from the path the walk matched, after
/// resolving `.` and `..` in it, not from where symbolic links lead.
/// A matching link to a file is hashed as its target, even when the target is outside the
/// workspace, as the runner does.
///
/// # Reproducing the runner
///
/// The runner evaluates `hashFiles()` in a process whose working directory is the workspace,
/// so relative patterns are rooted there, and it does not follow symbolic links by default.
/// To get its hash, call this from a process whose working directory is the workspace, as an
/// action's is unless the workflow changes it, and turn off
/// [`HashFilesOptions::follow_symbolic_links`] unless the expression passes
/// `--follow-symbolic-links`.
///
/// # Errors
///
/// Returns [`HashFilesError::Pattern`] for an invalid pattern, [`HashFilesError::Glob`] when the
/// walk fails, and [`HashFilesError::Read`] when a matching file cannot be read, as for a broken
/// symbolic link while links are not followed.
///
/// # Examples
///
/// ```
/// use action_core::env::OsEnv;
/// use action_glob::{HashFilesOptions, hash_files};
///
/// // `${{ hashFiles('**/Cargo.lock') }}`, evaluated as the runner does.
/// let options = HashFilesOptions::default().follow_symbolic_links(false);
/// let hash = hash_files("**/Cargo.lock", options, &OsEnv)?;
/// let key = format!("cargo-{}", hash.unwrap_or_default());
/// # Ok::<_, action_glob::HashFilesError>(())
/// ```
pub fn hash_files(
    patterns: &str,
    options: HashFilesOptions,
    env: &impl env::Read,
) -> Result<Option<String>, HashFilesError> {
    let HashFilesOptions {
        follow_symbolic_links,
        workspace,
    } = options;
    let glob_options = GlobOptions::default().follow_symbolic_links(follow_symbolic_links);
    let globber = Globber::new(patterns, glob_options, env)?;
    // Relative patterns are rooted at the working directory too, so the two agree on its spelling
    // where a symbolic link leads to it, unlike `GITHUB_WORKSPACE`.
    let workspace = match workspace.filter(|workspace| !workspace.as_os_str().is_empty()) {
        Some(workspace) => workspace,
        None => std::env::current_dir().map_err(HashFilesError::WorkingDirectory)?,
    };
    // A relative workspace is below the working directory, so `.` does not resolve to an empty
    // path, which every path starts with.
    let workspace = std::path::absolute(&workspace).map_err(HashFilesError::WorkingDirectory)?;
    let workspace = resolve_dots(&workspace);

    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut matched = false;
    for path in globber.walk() {
        let path = path?;
        let resolved = resolve_dots(&path);
        if resolved == workspace || !resolved.starts_with(&workspace) {
            continue;
        }
        let read_error = |source| HashFilesError::Read {
            path: path.clone(),
            source,
        };
        if fs::metadata(&path).map_err(read_error)?.is_dir() {
            continue;
        }
        let file_hash = hash_file(&path, &mut buffer).map_err(read_error)?;
        hash.update(file_hash);
        matched = true;
    }
    if !matched {
        return Ok(None);
    }

    let hex = hash
        .finalize()
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0xf])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .collect();
    Ok(Some(hex))
}

/// Returns the SHA-256 digest of a file, read through `buffer`.
fn hash_file(path: &Path, buffer: &mut [u8]) -> io::Result<impl AsRef<[u8]>> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    loop {
        let read = match file.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        hash.update(buffer.get(..read).unwrap_or_default());
    }
    Ok(hash.finalize())
}

/// Resolves `.` and `..` components without touching the file system, so a path such as
/// `/ws/../outside` is not taken for one below `/ws`.
fn resolve_dots(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            component => resolved.push(component),
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::{HashFilesOptions, hash_files};
    use crate::test_support::{TempDir, symlink};
    use action_core::env::EnvMap;
    use indoc::formatdoc;

    /// The hash of the files of [`workspace_tree`] that `**/*.txt` matches in the workspace.
    ///
    /// Computed with Python, from the SHA-256 digests of the contents in walk order:
    ///
    /// ```python
    /// import hashlib
    /// contents = [b"alpha\n", b"charlie\n", b"bravo\n"]
    /// digests = b"".join(hashlib.sha256(c).digest() for c in contents)
    /// print(hashlib.sha256(digests).hexdigest())
    /// ```
    ///
    /// `hashFiles` of `@actions/glob` 0.7.0 and the `hashFiles()` script of runner v2.338.2 give
    /// the same hash for the same tree.
    const EXPECTED_HASH: &str = "d15c0f2c3aa2682b30ad7e0447fd94c906e3d8491700f017259e67f5f90e3e6e";

    /// Builds a workspace `ws` with three text files, a log file and a directory named like a text
    /// file, next to a text file outside it.
    ///
    /// The walk visits `a.txt`, `dir/c.txt`, `dir.txt` and `empty.txt` in this order on every
    /// platform.
    fn workspace_tree() -> TempDir {
        let dir = TempDir::new();
        dir.file("outside.txt", "outside\n");
        dir.file("ws/a.txt", "alpha\n");
        dir.file("ws/dir/c.txt", "charlie\n");
        dir.file("ws/dir.txt", "bravo\n");
        dir.dir("ws/empty.txt");
        dir.file("ws/skip.log", "skip\n");
        dir
    }

    #[test]
    fn hashes_the_digests_of_the_files_below_the_workspace() {
        let dir = workspace_tree();
        let options = HashFilesOptions::default().workspace(dir.join("ws"));

        // The pattern also matches `outside.txt` and the directory `empty.txt`, which are skipped
        let hash =
            hash_files(&dir.pattern("**/*.txt"), options, &EnvMap::default()).expect("hash files");
        assert_eq!(hash.as_deref(), Some(EXPECTED_HASH));
    }

    /// `GITHUB_WORKSPACE` keeps a symbolic link in the path of the workspace, which the operating
    /// system resolves in the working directory.
    #[test]
    fn workspace_defaults_to_the_working_directory() {
        let cwd = std::env::current_dir().expect("working directory");
        let dir = TempDir::new();
        let link = dir.join("ws");
        if !symlink(&cwd, &link) {
            return;
        }
        let env = EnvMap::from_iter([("GITHUB_WORKSPACE", link.as_os_str())]);
        let options = HashFilesOptions::default();
        let expected =
            hash_files("Cargo.toml", options.clone().workspace(cwd), &env).expect("hash files");
        assert!(expected.is_some());

        for options in [options.clone(), options.workspace("")] {
            let hash = hash_files("Cargo.toml", options, &env).expect("hash files");
            assert_eq!(hash, expected);
        }
    }

    #[test]
    fn no_matching_file_gives_no_hash() {
        let dir = workspace_tree();
        let options = HashFilesOptions::default().workspace(dir.join("ws"));

        // Only a file outside the workspace
        let outside = hash_files(
            &dir.pattern("outside.txt"),
            options.clone(),
            &EnvMap::default(),
        )
        .expect("hash files");
        assert_eq!(outside, None);

        // Only an empty directory
        let directory = hash_files(
            &dir.pattern("ws/empty.txt"),
            options.clone(),
            &EnvMap::default(),
        )
        .expect("hash files");
        assert_eq!(directory, None);

        // Nothing at all
        let nothing =
            hash_files(&dir.pattern("ws/*.md"), options, &EnvMap::default()).expect("hash files");
        assert_eq!(nothing, None);
    }

    /// A link to a file is hashed as its target.
    ///
    /// The hash is that of `ws/a.txt` alone, computed with Python as
    /// `hashlib.sha256(hashlib.sha256(b"alpha\n").digest()).hexdigest()`.
    #[test]
    fn symbolic_links_are_hashed_as_their_targets() {
        const ALPHA_HASH: &str = "4bb706b95c7ea23f44bc5d035ad8841af479871295d2ae0c685d07174705c880";
        let dir = workspace_tree();
        let link = dir.join("ws/link.txt");
        if !symlink(&dir.join("ws/a.txt"), &link) {
            return;
        }
        let options = HashFilesOptions::default().workspace(dir.join("ws"));
        let hash = hash_files(&dir.pattern("ws/link.txt"), options, &EnvMap::default())
            .expect("hash files");
        assert_eq!(hash.as_deref(), Some(ALPHA_HASH));
    }

    /// Files are hashed in the order of the search paths, which the hash depends on.
    ///
    /// The expected hashes come from the `hashFiles()` script of runner v2.338.2
    /// (`src/Misc/layoutbin/hashFiles/index.js`), run with Node.js in the workspace of the same
    /// tree, with the same absolute patterns in the `patterns` environment variable.
    #[test]
    fn files_are_hashed_in_search_path_order() {
        let dir = TempDir::new();
        dir.file("ws/a/y.txt", "yankee\n");
        dir.file("ws/b/z.txt", "zulu\n");
        dir.file("ws/c/x.txt", "xray\n");
        let options = HashFilesOptions::default()
            .follow_symbolic_links(false)
            .workspace(dir.join("ws"));
        let three_roots = [
            dir.pattern("ws/c/**"),
            dir.pattern("ws/a/*"),
            dir.pattern("ws/[b]/*"),
        ]
        .join("\n");

        // Three disjoint search paths, walked in the order of the patterns: `c`, `a`, then `b`
        let hash =
            hash_files(&three_roots, options.clone(), &EnvMap::default()).expect("hash files");
        assert_eq!(
            hash.as_deref(),
            Some("97da58083e62c73badedcebe9bec961888068763d419d22dfcd3ef17d336ccf8")
        );

        // `[z-ab]` is a glob to the search-path parser, so the search path is `ws`, which holds
        // the others, and the walk visits `a`, `b`, then `c`
        let one_root = formatdoc! {"
            {three_roots}
            {}",
            dir.pattern("ws/[z-ab]/*"),
        };
        let hash = hash_files(&one_root, options, &EnvMap::default()).expect("hash files");
        assert_eq!(
            hash.as_deref(),
            Some("6093f668fed2d5cdf10644324ed463e9cd1bd1cc99bc1fc31086ec0e615a78df")
        );
    }

    /// A relative workspace is anchored at the working directory, which tests run in, so `.`
    /// holds the crate's own files but not a file in a temporary directory.
    #[test]
    fn relative_workspace_is_below_the_working_directory() {
        let cwd = std::env::current_dir().expect("working directory");
        let hash_with = |pattern: &str, workspace: &std::path::Path| {
            let options = HashFilesOptions::default().workspace(workspace);
            hash_files(pattern, options, &EnvMap::default()).expect("hash files")
        };
        let in_workspace = hash_with("Cargo.toml", &cwd);
        assert!(in_workspace.is_some());
        assert_eq!(hash_with("Cargo.toml", ".".as_ref()), in_workspace);
        assert_eq!(hash_with("Cargo.toml", "src/..".as_ref()), in_workspace);

        // An absolute path outside the working directory
        let dir = workspace_tree();
        assert_eq!(hash_with(&dir.pattern("outside.txt"), ".".as_ref()), None);
        assert_eq!(
            hash_with(&dir.pattern("outside.txt"), "src/..".as_ref()),
            None
        );
    }

    /// A path through `..` that leaves the workspace is outside it, though its text starts with
    /// the workspace.
    #[test]
    fn dot_dot_does_not_escape_the_workspace() {
        let dir = workspace_tree();
        let home = dir.join("ws").join("..");
        let env = EnvMap::from_iter([(crate::platform::HOME_VARIABLE, home.as_os_str())]);
        let options = HashFilesOptions::default().workspace(dir.join("ws"));
        let hash = hash_files("~/outside.txt", options, &env).expect("hash files");
        assert_eq!(hash, None);
    }
}
