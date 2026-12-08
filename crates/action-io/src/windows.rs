//! The parts that differ on Windows: removal, links and how a tool is found.

use action_core::env;
use std::ffi::{OsStr, OsString};
use std::fs::FileType;
use std::io;
use std::os::windows::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often a removal is retried after a transient failure, as in `@actions/io`.
const REMOVE_RETRIES: u32 = 3;

/// How long a removal waits before each retry, as in `@actions/io`.
const REMOVE_RETRY_DELAY: Duration = Duration::from_millis(300);

/// The Windows error for a file another process holds open without sharing it.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// Removes the file, symbolic link, junction or directory tree `path`, never following a link.
///
/// A removal that fails because the file is held open or access is denied is retried.
/// Before each retry after a denied access, the read-only attribute is cleared from `path` and
/// everything in it, which the standard library cannot remove on file systems such as FAT32.
pub(crate) async fn remove(path: &Path) -> io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut retries = 0;
        loop {
            let err = match remove_once(&path) {
                Ok(()) => return Ok(()),
                Err(err) => err,
            };
            let denied = err.kind() == io::ErrorKind::PermissionDenied;
            if retries == REMOVE_RETRIES
                || !(denied || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
            {
                return Err(err);
            }
            retries += 1;
            std::thread::sleep(REMOVE_RETRY_DELAY);
            if denied {
                clear_read_only(&path)?;
            }
        }
    })
    .await
    .map_err(io::Error::other)?
}

fn remove_once(path: &Path) -> io::Result<()> {
    let file_type = std::fs::symlink_metadata(path)?.file_type();
    if file_type.is_dir() {
        std::fs::remove_dir_all(path)
    } else if file_type.is_symlink_dir() {
        // A link to a directory, a junction included, is removed like an empty directory.
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Clears the read-only attribute of `path` and of everything in it, without following links.
fn clear_read_only(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(());
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            clear_read_only(&entry?.path())?;
        }
    }
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "on Windows this only clears the read-only attribute, so the entry can be removed"
        )]
        permissions.set_readonly(false);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// Creates the link `link` to `target`, of the same kind as the link of type `file_type` it
/// copies.
///
/// A link to a directory becomes a junction, as in `@actions/io`, since a directory symbolic link
/// needs privileges a normal account lacks.
/// The junction gets an absolute target, resolving a relative one from the directory of `link`.
pub(crate) async fn symlink(target: &Path, link: &Path, file_type: FileType) -> io::Result<()> {
    if !file_type.is_symlink_dir() {
        return tokio::fs::symlink_file(target, link).await;
    }
    let target = match link.parent() {
        Some(parent) => parent.join(target),
        None => target.to_path_buf(),
    };
    let target = std::path::absolute(target)?;
    let link = link.to_path_buf();
    tokio::task::spawn_blocking(move || junction::create(target, link))
        .await
        .map_err(io::Error::other)?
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
///
/// An entry spelled exactly like `path` wins, as in a case-sensitive directory only that entry
/// can be the file that was found.
async fn spelled_on_disk(path: &Path) -> PathBuf {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    let Ok(mut entries) = tokio::fs::read_dir(directory).await else {
        return path.to_path_buf();
    };
    let mut spelled = None;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let entry_name = entry.file_name();
        if entry_name == name {
            return path.to_path_buf();
        }
        if spelled.is_none() && entry_name.eq_ignore_ascii_case(name) {
            spelled = Some(directory.join(entry_name));
        }
    }
    spelled.unwrap_or_else(|| path.to_path_buf())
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
    use crate::test_support::{TempDir, read, write};
    use crate::{CopyOptions, cp, find_in_path, rm_rf};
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

    #[tokio::test]
    async fn copies_a_junction_as_a_junction() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("dir").join("file.txt"), "contents");
        junction::create(source.join("dir"), source.join("link")).expect("create junction");

        let options = CopyOptions {
            recursive: true,
            ..CopyOptions::default()
        };
        cp(&source, &dest, options).await.expect("copy tree");

        // The copy is a junction to the same directory, not a copy of its contents.
        assert!(junction::exists(dest.join("link")).expect("check junction"));
        assert!(
            same_file::is_same_file(
                junction::get_target(dest.join("link")).expect("read junction"),
                source.join("dir")
            )
            .expect("compare targets")
        );
        assert_eq!(read(&dest.join("link").join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn removes_a_junction_but_not_its_target() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("file.txt"), "contents");
        let link = temp.path().join("link");
        junction::create(&dir, &link).expect("create junction");

        rm_rf(&link).await.expect("remove junction");
        assert!(link.symlink_metadata().is_err());
        assert_eq!(read(&dir.join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn removes_read_only_files() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        let dir = temp.path().join("dir");
        let nested = dir.join("nested.txt");
        write(&file, "contents");
        write(&nested, "contents");
        for path in [&file, &nested] {
            let mut permissions = std::fs::metadata(path)
                .expect("read metadata")
                .permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(path, permissions).expect("make read-only");
        }

        rm_rf(&file).await.expect("remove read-only file");
        rm_rf(&dir)
            .await
            .expect("remove directory with a read-only file");
        assert!(!file.exists());
        assert!(!dir.exists());
    }
}
