//! The parts that differ on Windows: links, file identity and how a tool is found.

use action_core::env;
use std::ffi::{OsStr, OsString};
use std::fs::FileType;
use std::io;
use std::os::windows::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};

/// Whether `file_type` is a link to a directory, which Windows removes like a directory.
pub(crate) fn is_dir_link(file_type: FileType) -> bool {
    file_type.is_symlink_dir()
}

/// Creates the symbolic link `link` to `target`, of the same kind as the link of type
/// `file_type` it copies.
///
/// `@actions/io` creates a junction instead, which only works for a directory.
pub(crate) async fn symlink(target: &Path, link: &Path, file_type: FileType) -> io::Result<()> {
    if file_type.is_symlink_dir() {
        tokio::fs::symlink_dir(target, link).await
    } else {
        tokio::fs::symlink_file(target, link).await
    }
}

/// Whether `a` and `b` are the same existing file, also through links.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> bool {
    match (
        tokio::fs::canonicalize(a).await,
        tokio::fs::canonicalize(b).await,
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether `tool` is rooted, like `\tool`, `\\server\share\tool`, `C:tool` or `C:\tool`, with
/// either slash.
pub(crate) fn is_rooted(tool: &OsStr) -> bool {
    match tool.as_encoded_bytes() {
        [b'\\' | b'/', ..] => true,
        [drive, b':', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Recognizes executable files by the extensions in `PATHEXT`.
pub(crate) struct Executables {
    /// The extensions in `PATHEXT`, each with its leading dot.
    extensions: Vec<OsString>,
}

impl Executables {
    pub(crate) fn from_env(env: &impl env::Read) -> Self {
        let extensions = env
            .get("PATHEXT")
            .map(|pathext| {
                std::env::split_paths(&pathext)
                    .map(PathBuf::into_os_string)
                    .filter(|extension| !extension.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self { extensions }
    }

    /// Returns `path` if it is a file with an executable extension, or else the first file named
    /// `path` with an extension of `PATHEXT` appended.
    pub(crate) async fn find(&self, path: &Path) -> Option<PathBuf> {
        if is_file(path).await && self.has_executable_extension(path) {
            return Some(path.to_path_buf());
        }
        for extension in &self.extensions {
            let mut candidate = path.as_os_str().to_os_string();
            candidate.push(extension);
            let candidate = PathBuf::from(candidate);
            if is_file(&candidate).await {
                return Some(spelled_on_disk(&candidate).await);
            }
        }
        None
    }

    fn has_executable_extension(&self, path: &Path) -> bool {
        let Some(extension) = path.extension() else {
            return false;
        };
        let mut dotted = OsString::from(".");
        dotted.push(extension);
        self.extensions
            .iter()
            .any(|executable| executable.eq_ignore_ascii_case(&dotted))
    }
}

async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file())
}

/// Returns `path` with its file name as the directory spells it, since an extension from
/// `PATHEXT` may differ from it in case.
async fn spelled_on_disk(path: &Path) -> PathBuf {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    let Ok(mut entries) = tokio::fs::read_dir(directory).await else {
        return path.to_path_buf();
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let entry_name = entry.file_name();
        if entry_name.eq_ignore_ascii_case(name) {
            return directory.join(entry_name);
        }
    }
    path.to_path_buf()
}

/// Creates the executable file `name` with the extension `.exe` in `dir`, creating `dir` if
/// needed, and returns its path.
#[cfg(test)]
pub(crate) fn create_executable(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}.exe"));
    crate::test_support::write(&path, "");
    path
}

#[cfg(test)]
mod tests {
    use super::is_rooted;
    use crate::find_in_path;
    use crate::test_support::{TempDir, write};
    use action_core::env::EnvMap;
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    fn env_with_path(path: &Path, pathext: &str) -> EnvMap {
        EnvMap::from_iter([("PATH", path.as_os_str()), ("PATHEXT", OsStr::new(pathext))])
    }

    #[test]
    fn recognizes_rooted_paths() {
        for rooted in [
            r"\tool",
            r"\\server\share\tool",
            "/tool",
            "C:tool",
            r"c:\tool",
        ] {
            assert!(is_rooted(OsStr::new(rooted)), "{rooted} is rooted");
        }
        for relative in ["tool", r"bin\tool", "1:tool"] {
            assert!(!is_rooted(OsStr::new(relative)), "{relative} is relative");
        }
    }

    #[tokio::test]
    async fn appends_extensions_from_pathext_in_order() {
        let temp = TempDir::new();
        write(&temp.path().join("tool.cmd"), "");
        write(&temp.path().join("tool.bat"), "");

        // The first extension of `PATHEXT` with a file wins, spelled as on disk.
        let env = env_with_path(temp.path(), ".EXE;.CMD;.BAT");
        assert_eq!(
            find_in_path(&env, "tool").await,
            vec![temp.path().join("tool.cmd")]
        );
    }

    #[tokio::test]
    async fn accepts_a_tool_with_an_executable_extension() {
        let temp = TempDir::new();
        write(&temp.path().join("tool.Exe"), "");
        write(&temp.path().join("notes.txt"), "");
        let env = env_with_path(temp.path(), ".com;.exe");

        // The extension matches `PATHEXT` ignoring case.
        assert_eq!(
            find_in_path(&env, "tool.EXE").await,
            vec![temp.path().join("tool.EXE")]
        );
        // A file with an extension outside `PATHEXT` is not executable.
        assert_eq!(find_in_path(&env, "notes.txt").await, Vec::<PathBuf>::new());
        assert_eq!(find_in_path(&env, "notes").await, Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn checks_a_rooted_tool_with_forward_slashes() {
        let temp = TempDir::new();
        write(&temp.path().join("tool.exe"), "");
        let env = EnvMap::from_iter([("PATHEXT", ".EXE")]);

        let rooted = format!("{}/tool", temp.path().display());
        assert_eq!(
            find_in_path(&env, &rooted).await,
            vec![temp.path().join("tool.exe")]
        );
    }

    #[tokio::test]
    async fn finds_nothing_without_pathext() {
        let temp = TempDir::new();
        write(&temp.path().join("tool.exe"), "");
        let env = EnvMap::from_iter([("PATH", temp.path())]);

        assert_eq!(find_in_path(&env, "tool").await, Vec::<PathBuf>::new());
    }
}
