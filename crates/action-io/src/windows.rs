//! The parts that differ on Windows: removal, links, file identity and how a tool is found.

use action_core::env;
use std::ffi::{OsStr, OsString};
use std::fs::FileType;
use std::io;
use std::os::windows::fs::{FileTypeExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often a removal is retried after a transient failure, as in `@actions/io`.
const REMOVE_RETRIES: u32 = 3;

/// How long a removal waits before its first retry, and how much longer before each next one, as
/// Node.js does for `@actions/io`.
const REMOVE_RETRY_DELAY: Duration = Duration::from_millis(300);

/// The Windows error for a file another process holds open without sharing it.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// The access right to read the attributes of a file, its index included.
const FILE_READ_ATTRIBUTES: u32 = 0x80;

/// Opens a directory as well as a file.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// Opens a link itself rather than its target.
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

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

/// Removes `path` once, after checking that a spelling with a trailing separator or `.`
/// resolves, which is retried like the removal itself.
fn remove_once(path: &Path) -> io::Result<()> {
    let plain = crate::plain_spelling(path);
    if plain.is_some() {
        std::fs::symlink_metadata(path)?;
    }
    let entry = plain.as_deref().unwrap_or(path);
    let file_type = std::fs::symlink_metadata(entry)?.file_type();
    if file_type.is_dir() {
        std::fs::remove_dir_all(entry)
    } else if file_type.is_symlink_dir() {
        // A link to a directory, a junction included, is removed like an empty directory.
        std::fs::remove_dir(entry)
    } else {
        std::fs::remove_file(entry)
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
        // `get_target` reads the reparse point itself.
        // It reports another kind of link with an error of its own, without an OS error code,
        // and any OS error means the kind is unknown, so no link is created.
        match junction::get_target(&from) {
            Ok(target) => junction::create(target, &to),
            Err(err) if err.raw_os_error().is_none() => {
                std::os::windows::fs::symlink_dir(std::fs::read_link(&from)?, &to)
            }
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(io::Error::other)?
}

/// Whether `a` and `b` are the same file, following links, by their volume and file index.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> io::Result<bool> {
    let (a, b) = (a.to_path_buf(), b.to_path_buf());
    tokio::task::spawn_blocking(move || same_file::is_same_file(a, b))
        .await
        .map_err(io::Error::other)?
}

/// Whether `a` and `b` are the same entry, comparing a link itself rather than its target.
pub(crate) async fn is_same_entry(a: &Path, b: &Path) -> io::Result<bool> {
    let (a, b) = (a.to_path_buf(), b.to_path_buf());
    tokio::task::spawn_blocking(move || Ok(open_entry(&a)? == open_entry(&b)?))
        .await
        .map_err(io::Error::other)?
}

/// Opens the entry `path` itself, a link or a directory included, for its file index.
fn open_entry(path: &Path) -> io::Result<same_file::Handle> {
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    same_file::Handle::from_file(file)
}

/// Whether the directory `path` is the root of a mounted file system, which never holds on
/// Windows.
///
/// A volume mounted in a folder is a reparse point, which `symlink_metadata` reports as a link,
/// so it is never treated as a directory in the way of a move.
#[expect(
    clippy::unused_async,
    reason = "the Unix version, with the same signature, reads metadata"
)]
pub(crate) async fn is_mount_point(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

/// Whether the error of a rename says that the destination is a directory it cannot replace.
pub(crate) fn is_directory_collision(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::AlreadyExists
    )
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
/// Names are matched in ASCII case only, so a name differing in another letter's case, such as
/// `Ä` and `ä`, keeps the spelling of `path`.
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
    use super::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, is_rooted};
    use crate::test_support::{TempDir, read, write};
    use crate::{CopyOptions, Error, ExistingFile, IntoDirectory, cp, find_in_path, rm_rf};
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

    /// Keeps `file` open on another thread for `duration`, then closes it.
    fn close_after(file: std::fs::File, duration: Duration) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let _file = file;
            std::thread::sleep(duration);
        })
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

        cp(&source, &dest, RECURSIVE).await.expect("copy tree");

        // Point the copied junction elsewhere, so the second copy must replace it.
        let other = temp.path().join("other");
        write(&other.join("other.txt"), "other");
        std::fs::remove_dir(dest.join("link")).expect("remove copied junction");
        junction::create(&other, dest.join("link")).expect("create other junction");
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
        let holder = close_after(held, Duration::from_millis(1200));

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

    #[tokio::test]
    async fn fails_when_the_identity_of_a_file_cannot_be_read() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "new");
        write(&dest, "old");

        // A handle that shares nothing keeps the identity check from opening the destination,
        // which must not count as a different file.
        let result = {
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&dest)
                .expect("open file without sharing");
            cp(&source, &dest, CopyOptions::default()).await
        };
        assert!(
            matches!(result, Err(Error::Metadata { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&dest), "old");
    }

    #[tokio::test]
    async fn creates_no_link_when_a_junction_cannot_be_read() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("dir").join("file.txt"), "contents");
        junction::create(source.join("dir"), source.join("link")).expect("create junction");

        // A handle on the junction itself keeps the junction probe, which shares nothing, from
        // opening it, which must not turn the junction into a symbolic link.
        let result = {
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(source.join("link"))
                .expect("open junction");
            cp(&source, &dest, RECURSIVE).await
        };
        assert!(
            matches!(result, Err(Error::Copy { .. })),
            "unexpected result {result:?}"
        );
        assert!(dest.join("link").symlink_metadata().is_err());
    }

    #[tokio::test]
    async fn keeps_the_probed_spelling_beyond_ascii_case() {
        let temp = TempDir::new();
        write(&temp.path().join("äpp.exe"), "");
        let env = env_with_path(temp.path(), ".EXE");

        // NTFS finds `äpp.exe` for `Äpp.EXE`, but only ASCII case is matched to the directory.
        assert_eq!(
            find_in_path(&env, "Äpp").await,
            vec![temp.path().join("Äpp.EXE")]
        );
    }
}
