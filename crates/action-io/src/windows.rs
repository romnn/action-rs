//! The parts that differ on Windows: removal, links, file identity and how a tool is found.

use action_core::env;
use std::ffi::{OsStr, OsString};
use std::fs::FileType;
use std::io;
use std::os::windows::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often a removal is retried after a transient failure, as in `@actions/io`.
const REMOVE_RETRIES: u32 = 3;

/// How long a removal waits before its first retry, and how much longer before each next one, as
/// Node.js does for `@actions/io`.
const REMOVE_RETRY_DELAY: Duration = Duration::from_millis(300);

/// The Windows error for a file another process holds open without sharing it.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// Removes the file, symbolic link, junction or directory tree `path`, never following a link.
///
/// A removal that fails because access is denied, a directory is not empty yet, or another
/// process holds a file open, is retried after 300, 600 and 900 ms.
/// Read-only files are left to the standard library, which removes them on NTFS.
pub(crate) async fn remove(path: &Path) -> io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut retries = 0;
        loop {
            let err = match remove_once(&path) {
                Ok(()) => return Ok(()),
                Err(err) => err,
            };
            let transient = matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::DirectoryNotEmpty
            ) || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION);
            if retries == REMOVE_RETRIES || !transient {
                return Err(err);
            }
            retries += 1;
            std::thread::sleep(REMOVE_RETRY_DELAY * retries);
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

/// Creates the link `to` of the same kind as the link `from`, of type `file_type`.
///
/// A file symbolic link and a directory symbolic link keep their target as written, and need the
/// privilege to create symbolic links.
/// A junction is copied as a junction to the same absolute target, which needs no privilege.
/// `@actions/io` turns every link into a junction, which does not work for a file.
pub(crate) async fn copy_link(from: &Path, to: &Path, file_type: FileType) -> io::Result<()> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    tokio::task::spawn_blocking(move || {
        if !file_type.is_symlink_dir() {
            return std::os::windows::fs::symlink_file(std::fs::read_link(&from)?, &to);
        }
        // The standard library reports junctions and directory symbolic links alike, while
        // `get_target` reads the reparse point itself and only succeeds for a junction.
        match junction::get_target(&from) {
            Ok(target) => junction::create(target, &to),
            Err(_) => std::os::windows::fs::symlink_dir(std::fs::read_link(&from)?, &to),
        }
    })
    .await
    .map_err(io::Error::other)?
}

/// Whether `a` and `b` are the same existing file, through links and hard links alike.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> bool {
    let (a, b) = (a.to_path_buf(), b.to_path_buf());
    tokio::task::spawn_blocking(move || same_file::is_same_file(a, b))
        .await
        .is_ok_and(|same| same.unwrap_or(false))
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
    use crate::{CopyOptions, ExistingFile, IntoDirectory, cp, find_in_path, rm_rf};
    use action_core::env::EnvMap;
    use std::ffi::OsStr;
    use std::os::windows::fs::{FileTypeExt as _, OpenOptionsExt as _, symlink_dir, symlink_file};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const RECURSIVE: CopyOptions = CopyOptions {
        recursive: true,
        existing: ExistingFile::Overwrite,
        into_directory: IntoDirectory::Nested,
    };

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
    async fn copies_a_junction_as_a_junction_twice() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("dir").join("file.txt"), "contents");
        junction::create(source.join("dir"), source.join("link")).expect("create junction");

        // The second copy replaces the junction the first one made.
        cp(&source, &dest, RECURSIVE).await.expect("copy tree");
        let contents = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, contents).await.expect("copy tree again");

        // The copy is a junction to the same directory, not a copy of its contents.
        let target = junction::get_target(dest.join("link")).expect("read junction");
        assert!(same_file::is_same_file(target, source.join("dir")).expect("compare targets"));
        assert_eq!(read(&dest.join("link").join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn copies_symbolic_links_as_symbolic_links() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("dir").join("file.txt"), "contents");
        symlink_dir("dir", source.join("dir-link")).expect("create directory link");
        symlink_file(r"dir\file.txt", source.join("file-link")).expect("create file link");

        cp(&source, &dest, RECURSIVE).await.expect("copy tree");

        // Each link keeps its kind and its relative target, and is no junction.
        for (link, target) in [("dir-link", "dir"), ("file-link", r"dir\file.txt")] {
            let copied = dest.join(link);
            assert!(copied.symlink_metadata().expect("read link").is_symlink());
            assert_eq!(
                std::fs::read_link(&copied).expect("read link"),
                Path::new(target)
            );
            assert!(
                junction::get_target(&copied).is_err(),
                "{link} is no junction"
            );
        }
        assert!(
            dest.join("dir-link")
                .symlink_metadata()
                .expect("read link")
                .file_type()
                .is_symlink_dir()
        );
        assert!(
            dest.join("file-link")
                .symlink_metadata()
                .expect("read link")
                .file_type()
                .is_symlink_file()
        );
        assert_eq!(read(&dest.join("file-link")), "contents");
    }

    #[tokio::test]
    async fn removes_a_directory_symbolic_link_but_not_its_target() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("file.txt"), "contents");
        let link = temp.path().join("link");
        symlink_dir(&dir, &link).expect("create directory link");

        rm_rf(&link).await.expect("remove link");
        assert!(link.symlink_metadata().is_err());
        assert_eq!(read(&dir.join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn retries_removing_a_file_another_process_holds_open() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        write(&file, "contents");

        // Hold the file without sharing it for 1.2 s, longer than a fixed 300 ms between the
        // three retries, but shorter than the 1.8 s of the growing delays.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .expect("open file without sharing");
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            drop(held);
        });

        rm_rf(&file).await.expect("remove file once released");
        holder.join().expect("release file");
        assert!(!file.exists());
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
