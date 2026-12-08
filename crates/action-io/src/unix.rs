//! The parts that differ on Unix: links, file identity and how a tool is found.

use action_core::env;
use std::ffi::OsStr;
use std::fs::{FileType, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// Whether `file_type` is a link that must be removed like a directory, which never holds on Unix.
pub(crate) fn is_dir_link(_file_type: FileType) -> bool {
    false
}

/// Creates the symbolic link `link` to `target`, like the link of type `_file_type` it copies.
pub(crate) async fn symlink(target: &Path, link: &Path, _file_type: FileType) -> io::Result<()> {
    tokio::fs::symlink(target, link).await
}

/// Whether `a` and `b` are the same existing file, also through links.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> bool {
    match (tokio::fs::metadata(a).await, tokio::fs::metadata(b).await) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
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
    use crate::{CopyOptions, find_in_path, rm_rf};
    use action_core::env::EnvMap;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    use std::path::{Path, PathBuf};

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

        let options = CopyOptions {
            recursive: true,
            ..CopyOptions::default()
        };
        crate::cp(&source, &dest, options).await.expect("copy tree");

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

        let options = CopyOptions {
            recursive: true,
            ..CopyOptions::default()
        };
        crate::cp(&source, temp.path().join("dest"), options)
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
}
