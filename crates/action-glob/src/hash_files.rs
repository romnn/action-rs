//! The hash of the files that match a list of patterns, as the `hashFiles()` expression computes it.

use crate::globber::{GlobError, GlobOptions, Globber};
use crate::pattern::PatternError;
use action_core::{env, utils::not_empty};
use sha2::{Digest as _, Sha256};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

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

/// Options for [`hash_files`], with the defaults of `@actions/glob`.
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
    /// Sets whether to follow symbolic links, on by default.
    ///
    /// The `hashFiles()` expression of the runner turns it off unless its first argument is
    /// `--follow-symbolic-links`.
    #[must_use]
    pub fn follow_symbolic_links(mut self, follow: bool) -> Self {
        self.follow_symbolic_links = follow;
        self
    }

    /// Sets the workspace, the directory the hashed files must be below.
    ///
    /// By default it is `GITHUB_WORKSPACE`, or the working directory where that is unset.
    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<PathBuf>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }
}

/// Returns the SHA-256 hash of the files that match `patterns`, in lowercase hex, or `None` when no
/// file matches.
///
/// The hash is the one `hashFiles` of `@actions/glob` and the `hashFiles()` expression of the runner
/// compute: the SHA-256 of the SHA-256 digests of the matching files, concatenated in the order of
/// [`Globber::walk`].
/// Only files below the workspace count; directories and paths outside it are skipped.
///
/// The patterns are those of [`Globber`], and `env` gives the home directory for `~` and the
/// `GITHUB_WORKSPACE` default of the workspace.
/// Files are read with blocking calls; in async code, call this in `tokio::task::spawn_blocking`
/// or a similar thread.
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
/// // Hash the lock files of a Rust workspace for a cache key, as `hashFiles('**/Cargo.lock')`.
/// let hash = hash_files("**/Cargo.lock", HashFilesOptions::default(), &OsEnv)?;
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
    let workspace = match workspace {
        Some(workspace) => workspace,
        None => match env.get("GITHUB_WORKSPACE").and_then(not_empty) {
            Some(workspace) => PathBuf::from(workspace),
            None => std::env::current_dir().map_err(HashFilesError::WorkingDirectory)?,
        },
    };

    let mut hash = Sha256::new();
    let mut matched = false;
    for path in globber.walk() {
        let path = path?;
        if path == workspace || !path.starts_with(&workspace) {
            continue;
        }
        let read_error = |source| HashFilesError::Read {
            path: path.clone(),
            source,
        };
        if fs::metadata(&path).map_err(read_error)?.is_dir() {
            continue;
        }
        let file_hash = hash_file(&path).map_err(read_error)?;
        hash.update(file_hash);
        matched = true;
    }

    let hex = hash
        .finalize()
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0xf])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .collect();
    Ok(matched.then_some(hex))
}

fn hash_file(path: &Path) -> io::Result<impl AsRef<[u8]>> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        hash.update(buffer.get(..read).unwrap_or_default());
    }
    Ok(hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::{HashFilesOptions, hash_files};
    use crate::test_support::{TempDir, symlink};
    use action_core::env::EnvMap;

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
    /// `hashFiles` of `@actions/glob` 0.7.0 gives the same hash for the same tree.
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

    #[test]
    fn workspace_defaults_to_github_workspace() {
        let dir = workspace_tree();
        let env = EnvMap::from_iter([("GITHUB_WORKSPACE", dir.join("ws").as_os_str())]);
        let hash = hash_files(&dir.pattern("**/*.txt"), HashFilesOptions::default(), &env)
            .expect("hash files");
        assert_eq!(hash.as_deref(), Some(EXPECTED_HASH));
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

    #[test]
    fn symbolic_links_are_hashed_as_their_targets() {
        let dir = workspace_tree();
        let link = dir.join("ws/link.txt");
        if !symlink(&dir.join("ws/a.txt"), &link) {
            return;
        }
        let options = HashFilesOptions::default().workspace(dir.join("ws"));
        let with_link = hash_files(
            &dir.pattern("ws/link.txt"),
            options.clone(),
            &EnvMap::default(),
        )
        .expect("hash files");
        let with_target =
            hash_files(&dir.pattern("ws/a.txt"), options, &EnvMap::default()).expect("hash files");
        assert_eq!(with_link, with_target);
    }
}
