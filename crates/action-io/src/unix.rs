//! The parts that differ on Unix: removal, links and how a tool is found.

use action_core::env;
use std::ffi::OsStr;
use std::fs::{FileType, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// Removes the file, symbolic link or directory tree `path`, never following a link.
pub(crate) async fn remove(path: &Path) -> io::Result<()> {
    if tokio::fs::symlink_metadata(path).await?.is_dir() {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    }
}

/// Creates the symbolic link `link` to `target`, like the link of type `_file_type` it copies.
pub(crate) async fn symlink(target: &Path, link: &Path, _file_type: FileType) -> io::Result<()> {
    tokio::fs::symlink(target, link).await
}

/// Whether `tool` starts at the root of the file system.
pub(crate) fn is_rooted(tool: &OsStr) -> bool {
    tool.as_encoded_bytes().starts_with(b"/")
}

/// Recognizes executable files by their mode.
pub(crate) struct Executables;

impl Executables {
    pub(crate) fn from_env(_env: &impl env::Read) -> Self {
        Self
    }

    /// Returns `path` if it is an executable file.
    pub(crate) async fn find(&self, path: &Path) -> Option<PathBuf> {
        let metadata = tokio::fs::metadata(path).await.ok()?;
        (metadata.is_file() && is_executable(&metadata)).then(|| path.to_path_buf())
    }
}

/// Whether the mode of a file lets anybody execute it, or its owner or group when that is the
/// current user or group, as `@actions/io` checks it.
fn is_executable(metadata: &Metadata) -> bool {
    let mode = metadata.mode();
    mode & 0o001 != 0
        || (mode & 0o010 != 0 && metadata.gid() == rustix::process::getgid().as_raw())
        || (mode & 0o100 != 0 && metadata.uid() == rustix::process::getuid().as_raw())
}

/// Creates the executable file `name` in `dir`, creating `dir` if needed, and returns its path.
#[cfg(test)]
pub(crate) fn create_executable(dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let path = dir.join(name);
    crate::test_support::write(&path, "");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make file executable");
    path
}

#[cfg(test)]
mod tests {
    use super::create_executable;
    use crate::test_support::{TempDir, read, write};
    use crate::{
        CopyOptions, Error, ExistingDestination, ExistingFile, IntoDirectory, cp, find_in_path, mv,
        rm_rf,
    };
    use action_core::env::EnvMap;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    use std::path::{Path, PathBuf};

    const RECURSIVE: CopyOptions = CopyOptions {
        recursive: true,
        existing: ExistingFile::Overwrite,
        into_directory: IntoDirectory::Nested,
    };

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("set mode");
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("read metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[tokio::test]
    async fn finds_only_files_the_mode_lets_run() {
        let temp = TempDir::new();
        let env = EnvMap::from_iter([("PATH", temp.path())]);
        let tool = create_executable(temp.path(), "tool");

        // Executable by others
        set_mode(&tool, 0o601);
        assert_eq!(find_in_path(&env, "tool").await, vec![tool.clone()]);

        // Executable by the owner, which is the current user
        set_mode(&tool, 0o700);
        assert_eq!(find_in_path(&env, "tool").await, vec![tool.clone()]);

        // Executable by the group, which only counts for the current group.
        // New files take the group of their directory on some systems, such as macOS.
        set_mode(&tool, 0o610);
        let current_group = std::fs::metadata(&tool).expect("read metadata").gid()
            == rustix::process::getgid().as_raw();
        let expected = if current_group {
            vec![tool.clone()]
        } else {
            Vec::new()
        };
        assert_eq!(find_in_path(&env, "tool").await, expected);

        // Not executable
        set_mode(&tool, 0o644);
        assert_eq!(find_in_path(&env, "tool").await, Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn copies_symbolic_links_as_links() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("file.txt"), "contents");
        symlink("file.txt", source.join("file-link")).expect("create file link");
        symlink("missing", source.join("dangling")).expect("create dangling link");
        std::fs::create_dir(source.join("dir")).expect("create directory");
        symlink("dir", source.join("dir-link")).expect("create directory link");

        cp(&source, &dest, RECURSIVE).await.expect("copy tree");

        // Each link is recreated with its relative target, even when the target is missing.
        for (link, target) in [
            ("file-link", "file.txt"),
            ("dangling", "missing"),
            ("dir-link", "dir"),
        ] {
            let copied = dest.join(link);
            assert!(copied.symlink_metadata().expect("read link").is_symlink());
            assert_eq!(
                std::fs::read_link(&copied).expect("read link"),
                Path::new(target)
            );
        }
        assert_eq!(read(&dest.join("file-link")), "contents");
    }

    #[tokio::test]
    async fn copies_directory_permissions() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");
        set_mode(&source, 0o750);

        cp(&source, temp.path().join("dest"), RECURSIVE)
            .await
            .expect("copy tree");

        assert_eq!(mode(&temp.path().join("dest")), 0o750);
    }

    #[tokio::test]
    async fn removes_a_link_but_not_its_target() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("file.txt"), "contents");
        let link = temp.path().join("link");
        symlink(&dir, &link).expect("create directory link");

        rm_rf(&link).await.expect("remove link");
        assert!(link.symlink_metadata().is_err());
        assert_eq!(read(&dir.join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn removes_a_link_spelled_with_a_trailing_slash() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("file.txt"), "contents");
        let link = temp.path().join("link");
        symlink(&dir, &link).expect("create directory link");

        // `link/` names the directory the link points to, which must survive.
        let mut spelled = link.clone().into_os_string();
        spelled.push("/");
        rm_rf(&spelled).await.expect("remove link");
        assert!(link.symlink_metadata().is_err());
        assert_eq!(read(&dir.join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn keeps_the_permissions_of_merged_directories() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("nested").join("file.txt"), "contents");
        write(&source.join("created").join("file.txt"), "contents");
        std::fs::create_dir_all(dest.join("nested")).expect("create destination");
        set_mode(&source, 0o755);
        set_mode(&source.join("nested"), 0o755);
        set_mode(&source.join("created"), 0o750);
        set_mode(&dest, 0o700);
        set_mode(&dest.join("nested"), 0o700);

        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, options).await.expect("merge tree");

        // Existing directories keep their mode, and only the created one takes its source's.
        assert_eq!(mode(&dest), 0o700);
        assert_eq!(mode(&dest.join("nested")), 0o700);
        assert_eq!(mode(&dest.join("created")), 0o750);
        assert_eq!(read(&dest.join("nested").join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn refuses_to_copy_a_directory_through_a_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        let shared = temp.path().join("shared");
        write(&source.join("cache").join("file.txt"), "new");
        std::fs::create_dir(&shared).expect("create shared directory");
        std::fs::create_dir(&dest).expect("create destination");
        symlink(&shared, dest.join("cache")).expect("create directory link");

        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        let result = cp(&source, &dest, options).await;
        assert!(
            matches!(&result, Err(Error::DestinationIsLink { path }) if *path == dest.join("cache")),
            "unexpected result {result:?}"
        );
        // Nothing is written through the link.
        assert!(!shared.join("file.txt").exists());
    }

    #[tokio::test]
    async fn refuses_to_copy_a_directory_into_itself_through_a_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");
        let alias = temp.path().join("alias");
        symlink(&source, &alias).expect("create directory link");

        let result = cp(&source, alias.join("backup"), RECURSIVE).await;
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "unexpected result {result:?}"
        );
        // The check comes before the copy creates anything.
        assert!(!source.join("backup").exists());
    }

    #[tokio::test]
    async fn keeps_existing_entries_and_dangling_links_with_skip() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("file.txt"), "new");
        symlink("file.txt", source.join("link")).expect("create link");
        write(&dest.join("link"), "old");
        symlink("missing", dest.join("file.txt")).expect("create dangling link");

        let options = CopyOptions {
            existing: ExistingFile::Skip,
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, options)
            .await
            .expect("copy without force");

        // A source link does not replace the existing file.
        assert_eq!(read(&dest.join("link")), "old");
        // The dangling link counts as existing, so nothing is written to where it points.
        assert_eq!(
            std::fs::read_link(dest.join("file.txt")).expect("read link"),
            Path::new("missing")
        );
        assert!(!dest.join("missing").exists());
    }

    #[tokio::test]
    async fn fails_to_move_onto_a_dangling_link_without_force() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest.txt");
        write(&source, "contents");
        symlink("missing", &dest).expect("create dangling link");

        let result = mv(&source, &dest, ExistingDestination::Fail).await;
        assert!(
            matches!(result, Err(Error::DestinationExists { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&source), "contents");
    }

    #[tokio::test]
    async fn keeps_an_entry_a_link_cannot_replace() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("file.txt"), "contents");
        symlink("file.txt", source.join("entry")).expect("create link");
        write(&dest.join("entry").join("kept.txt"), "kept");

        // A link cannot be renamed onto a directory, so the copy fails.
        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        let result = cp(&source, &dest, options).await;
        assert!(
            matches!(result, Err(Error::Copy { .. })),
            "unexpected result {result:?}"
        );

        // The directory stays as it was, and no temporary link is left next to it.
        assert_eq!(read(&dest.join("entry").join("kept.txt")), "kept");
        let temporary = std::fs::read_dir(&dest)
            .expect("read destination")
            .map(|entry| entry.expect("read entry").file_name())
            .find(|name| name.to_string_lossy().starts_with('.'));
        assert_eq!(temporary, None);
    }

    #[tokio::test]
    async fn replaces_a_file_with_a_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("file.txt"), "contents");
        symlink("file.txt", source.join("entry")).expect("create link");
        write(&dest.join("entry"), "old");

        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, options).await.expect("copy tree");
        assert_eq!(
            std::fs::read_link(dest.join("entry")).expect("read link"),
            Path::new("file.txt")
        );
    }

    #[tokio::test]
    async fn refuses_to_move_a_link_onto_its_target() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        let link = temp.path().join("link");
        write(&file, "contents");
        symlink(&file, &link).expect("create link");

        let result = mv(&link, &file, ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::SameFile { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&file), "contents");
        assert!(link.symlink_metadata().expect("read link").is_symlink());
    }
}
