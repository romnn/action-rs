//! The parts that differ on Unix: removal, links, file identity and how a tool is found.

use action_core::env;
use std::ffi::OsStr;
use std::fs::FileType;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// Removes the file, symbolic link or directory tree `path`, never following a link.
///
/// A path spelled with a trailing separator or `.` must resolve as written, and is then removed by
/// its plain name.
pub(crate) async fn remove(path: &Path) -> io::Result<()> {
    let plain = crate::plain_spelling(path);
    if plain.is_some() {
        tokio::fs::symlink_metadata(path).await?;
    }
    let entry = plain.as_deref().unwrap_or(path);
    if tokio::fs::symlink_metadata(entry).await?.is_dir() {
        tokio::fs::remove_dir_all(entry).await
    } else {
        tokio::fs::remove_file(entry).await
    }
}

/// Creates the symbolic link `to` with the target text of the link `from`, relative or dangling
/// as it is.
pub(crate) async fn copy_link(from: &Path, to: &Path, _file_type: FileType) -> io::Result<()> {
    let target = tokio::fs::read_link(from).await?;
    tokio::fs::symlink(target, to).await
}

/// Whether `a` and `b` are the same file, following links.
///
/// It compares device and inode from `stat`, which never opens the file, so a FIFO cannot block
/// it.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> io::Result<bool> {
    let (a, b) = (tokio::fs::metadata(a).await?, tokio::fs::metadata(b).await?);
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

/// Whether `a` and `b` are the same entry, comparing a link itself rather than its target.
pub(crate) async fn is_same_entry(a: &Path, b: &Path) -> io::Result<bool> {
    let a = tokio::fs::symlink_metadata(a).await?;
    let b = tokio::fs::symlink_metadata(b).await?;
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

/// Whether the directory `path` is the root of a mounted file system, which lies on another
/// device than the directory holding it.
pub(crate) async fn is_mount_point(path: &Path) -> io::Result<bool> {
    let directory = tokio::fs::symlink_metadata(path).await?;
    let parent = tokio::fs::metadata(crate::parent(path)).await?;
    Ok(directory.dev() != parent.dev())
}

/// Whether the error of a rename says that the destination is a directory it cannot replace.
pub(crate) fn is_directory_collision(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::IsADirectory
    )
}

/// Whether `tool` starts at the root of the file system.
pub(crate) fn is_rooted(tool: &OsStr) -> bool {
    tool.as_encoded_bytes().starts_with(b"/")
}

/// Recognizes executable files by asking the system.
pub(crate) struct Executables;

impl Executables {
    pub(crate) fn from_env(_env: &impl env::Read) -> Self {
        Self
    }

    /// Returns `path` if it is an executable file.
    pub(crate) async fn find(&self, path: &Path) -> Option<PathBuf> {
        let metadata = tokio::fs::metadata(path).await.ok()?;
        (metadata.is_file() && is_executable(path)).then(|| path.to_path_buf())
    }
}

/// Whether the current process may execute the file, judged by its effective user and group.
fn is_executable(path: &Path) -> bool {
    use rustix::fs::{Access, AtFlags, CWD};
    may_execute(
        rustix::fs::accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS),
        || rustix::fs::access(path, Access::EXEC_OK),
    )
}

/// Judges the effective-ID check, falling back to the real-ID check when the effective one cannot
/// run at all.
///
/// `faccessat2` is missing before Linux 5.8 and refused by some container policies, and then every
/// candidate would look missing.
fn may_execute(
    effective: rustix::io::Result<()>,
    real: impl FnOnce() -> rustix::io::Result<()>,
) -> bool {
    match effective {
        Ok(()) => true,
        Err(rustix::io::Errno::ACCESS) => false,
        Err(_) => real().is_ok(),
    }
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
        rm_rf, which,
    };
    use action_core::env::EnvMap;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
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
    async fn finds_only_files_the_system_lets_run() {
        let temp = TempDir::new();
        let env = EnvMap::from_iter([("PATH", temp.path())]);
        let tool = create_executable(temp.path(), "tool");

        // Executable by the owner, which is the current user
        set_mode(&tool, 0o700);
        assert_eq!(find_in_path(&env, "tool").await, vec![tool.clone()]);

        // Not executable
        set_mode(&tool, 0o644);
        assert_eq!(find_in_path(&env, "tool").await, Vec::<PathBuf>::new());
    }

    #[test]
    fn falls_back_only_when_the_effective_check_cannot_run() {
        use super::may_execute;
        use rustix::io::Errno;

        // A denial by the effective IDs stands.
        assert!(!may_execute(Err(Errno::ACCESS), || Ok(())));
        // An unavailable check falls back to the real IDs.
        assert!(may_execute(Err(Errno::PERM), || Ok(())));
        assert!(may_execute(Err(Errno::NOSYS), || Ok(())));
        assert!(!may_execute(Err(Errno::NOSYS), || Err(Errno::ACCESS)));
        assert!(may_execute(Ok(()), || Err(Errno::ACCESS)));
    }

    #[tokio::test]
    async fn resolves_relative_path_entries_to_absolute_paths() {
        let temp = TempDir::new();
        let tool = std::path::absolute(create_executable(temp.path(), "tool"))
            .expect("absolute temporary directory");

        // The entry leads from the current directory up to the root and down to the tool, so it
        // names the tool only from there.
        let current_dir = std::env::current_dir().expect("current directory");
        let mut entry: PathBuf = current_dir.components().skip(1).map(|_| "..").collect();
        entry.extend(crate::parent(&tool).components().skip(1));
        let env = EnvMap::from_iter([("PATH", entry)]);

        // An absolute path still names the tool when it runs in another directory.
        let resolved = which(&env, "tool").await.expect("find tool");
        assert!(resolved.is_absolute(), "{resolved:?} is absolute");
        assert_eq!(
            std::fs::canonicalize(&resolved).expect("canonical resolved path"),
            std::fs::canonicalize(&tool).expect("canonical tool path"),
        );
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
    async fn removes_a_link_spelled_as_its_directory() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        write(&dir.join("file.txt"), "contents");

        // `link/` and `link/.` name the directory behind the link, which must survive.
        for suffix in ["/", "/."] {
            let link = temp.path().join("link");
            symlink(&dir, &link).expect("create directory link");
            let mut spelled = link.clone().into_os_string();
            spelled.push(suffix);
            rm_rf(&spelled).await.expect("remove link");
            assert!(
                link.symlink_metadata().is_err(),
                "{suffix} removes the link"
            );
            assert_eq!(read(&dir.join("file.txt")), "contents");
        }
    }

    #[tokio::test]
    async fn keeps_a_file_spelled_as_a_directory() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        write(&file, "contents");

        // `file/` does not resolve, so nothing is removed.
        for suffix in ["/", "/."] {
            let mut spelled = file.clone().into_os_string();
            spelled.push(suffix);
            let result = rm_rf(&spelled).await;
            assert!(
                matches!(result, Err(Error::Remove { .. })),
                "unexpected result {result:?}"
            );
            assert_eq!(read(&file), "contents");
        }
    }

    #[tokio::test]
    async fn removes_a_dangling_link() {
        let temp = TempDir::new();
        let link = temp.path().join("link");
        symlink("missing", &link).expect("create dangling link");

        rm_rf(&link).await.expect("remove dangling link");
        assert!(link.symlink_metadata().is_err());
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

        // A link never replaces a directory, so the copy fails.
        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        let result = cp(&source, &dest, options).await;
        assert!(
            matches!(result, Err(Error::Copy { .. })),
            "unexpected result {result:?}"
        );

        // The directory stays as it was.
        assert_eq!(read(&dest.join("entry").join("kept.txt")), "kept");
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

    #[tokio::test]
    async fn refuses_to_copy_a_link_onto_its_referent() {
        let temp = TempDir::new();
        let release = temp.path().join("release.txt");
        let current = temp.path().join("current");
        write(&release, "release");
        symlink("release.txt", &current).expect("create link");

        // The link would replace the only copy of the file it points to.
        let result = cp(&current, &release, CopyOptions::default()).await;
        assert!(
            matches!(result, Err(Error::SameFile { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&release), "release");
    }

    #[tokio::test]
    async fn refuses_to_copy_a_file_onto_a_link_to_itself() {
        let temp = TempDir::new();
        let file = temp.path().join("file.txt");
        let link = temp.path().join("link");
        write(&file, "contents");
        symlink("file.txt", &link).expect("create link");

        let result = cp(&file, &link, CopyOptions::default()).await;
        assert!(
            matches!(result, Err(Error::SameFile { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&file), "contents");
    }

    #[tokio::test]
    async fn overwrites_the_file_behind_a_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let referent = temp.path().join("referent.txt");
        let link = temp.path().join("link");
        write(&source, "new");
        write(&referent, "old");
        symlink("referent.txt", &link).expect("create link");

        // As in `@actions/io`, the copy writes through the link and keeps it.
        cp(&source, &link, CopyOptions::default())
            .await
            .expect("copy through link");
        assert_eq!(read(&referent), "new");
        assert!(link.symlink_metadata().expect("read link").is_symlink());
    }

    #[tokio::test]
    async fn replaces_a_link_with_a_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("file.txt"), "contents");
        symlink("file.txt", source.join("entry")).expect("create link");
        write(&dest.join("other.txt"), "other");
        symlink("other.txt", dest.join("entry")).expect("create link");

        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, options).await.expect("copy tree");
        assert_eq!(
            std::fs::read_link(dest.join("entry")).expect("read link"),
            Path::new("file.txt")
        );
        assert_eq!(read(&dest.join("other.txt")), "other");
    }

    #[tokio::test]
    async fn copies_a_tree_with_links_twice() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("dir").join("file.txt"), "contents");
        symlink("dir", source.join("relative")).expect("create relative link");
        symlink(source.join("dir"), source.join("absolute")).expect("create absolute link");

        // The second copy replaces each link with a link to the same directory, which is no
        // conflict, though both resolve to one directory for the absolute link.
        cp(&source, &dest, RECURSIVE).await.expect("copy tree");
        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        cp(&source, &dest, options).await.expect("copy tree again");
        assert_eq!(
            std::fs::read_link(dest.join("absolute")).expect("read link"),
            source.join("dir")
        );
        assert_eq!(read(&dest.join("relative").join("file.txt")), "contents");
    }

    #[tokio::test]
    async fn refuses_a_copy_into_itself_through_a_parent_directory() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");
        symlink(&source, temp.path().join("alias")).expect("create directory link");

        // `alias` is resolved after the `..`, which lands the destination inside the source.
        let dest = temp
            .path()
            .join("missing")
            .join("..")
            .join("alias")
            .join("backup");
        let result = cp(&source, &dest, RECURSIVE).await;
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "unexpected result {result:?}"
        );
        assert!(!source.join("backup").exists());
        assert!(!temp.path().join("missing").exists());
    }

    #[tokio::test]
    async fn copies_contents_into_a_named_link_in_either_spelling() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");
        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };

        // The destination the caller names is followed, with or without a trailing slash.
        for (name, suffix) in [("plain", ""), ("slash", "/")] {
            let target = temp.path().join(format!("{name}-target"));
            std::fs::create_dir(&target).expect("create target");
            let link = temp.path().join(name);
            symlink(&target, &link).expect("create directory link");
            let mut spelled = link.into_os_string();
            spelled.push(suffix);

            cp(&source, &spelled, options)
                .await
                .expect("copy into link");
            assert_eq!(read(&target.join("file.txt")), "contents");
        }
    }

    #[tokio::test]
    async fn moves_a_file_over_a_link_and_a_dangling_link() {
        let temp = TempDir::new();
        let referent = temp.path().join("referent.txt");
        write(&referent, "referent");

        for target in ["referent.txt", "missing"] {
            let source = temp.path().join("source.txt");
            let link = temp.path().join("link");
            write(&source, "new");
            symlink(target, &link).expect("create link");

            // The rename replaces the link itself.
            mv(&source, &link, ExistingDestination::Replace)
                .await
                .expect("move over link");
            assert!(!link.symlink_metadata().expect("read entry").is_symlink());
            assert_eq!(read(&link), "new");
            std::fs::remove_file(&link).expect("remove moved file");
        }
        assert_eq!(read(&referent), "referent");
    }

    #[tokio::test]
    async fn keeps_a_directory_named_through_a_missing_one() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let tools = temp.path().join("tools");
        write(&source, "source");
        write(&tools.join("kept.txt"), "kept");

        // Nothing is at `tools/new/..` until the move creates `tools/new`.
        let dest = tools.join("new").join("..");
        let result = mv(&source, &dest, ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&source), "source");
        assert_eq!(read(&tools.join("kept.txt")), "kept");
    }

    #[tokio::test]
    async fn moves_into_a_directory_through_a_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source.txt");
        let dir = temp.path().join("dir");
        let link = temp.path().join("link");
        write(&source, "contents");
        std::fs::create_dir(&dir).expect("create directory");
        symlink(&dir, &link).expect("create directory link");

        mv(&source, &link, ExistingDestination::Replace)
            .await
            .expect("move into linked directory");
        assert_eq!(read(&dir.join("source.txt")), "contents");
    }

    /// Apple targets lack `mkfifoat`.
    #[cfg(not(target_vendor = "apple"))]
    #[test]
    fn moves_a_fifo_without_opening_it() {
        use std::os::unix::fs::FileTypeExt as _;

        let temp = TempDir::new();
        let fifo = temp.path().join("fifo");
        let dest = temp.path().join("dest");
        write(&dest, "old");
        let user_read_write = rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR;
        rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, user_read_write).expect("create FIFO");

        // Opening the FIFO to compare identities would wait for a writer forever.
        // The move runs on its own thread, which is left behind if it blocks, so the test fails
        // instead of waiting for it.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn({
            let (fifo, dest) = (fifo.clone(), dest.clone());
            move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("build runtime");
                let moved = runtime.block_on(mv(&fifo, &dest, ExistingDestination::Replace));
                sender.send(moved).expect("report the move");
            }
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("move without blocking")
            .expect("move FIFO");

        assert!(!fifo.exists());
        assert!(
            dest.symlink_metadata()
                .expect("read entry")
                .file_type()
                .is_fifo()
        );
    }

    /// On a case-insensitive volume, the default on macOS, a destination spelled in another case
    /// is still inside the source.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn refuses_a_copy_into_itself_spelled_in_another_case() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        write(&source.join("file.txt"), "contents");
        if !temp.path().join("SOURCE").exists() {
            // A case-sensitive volume has no such alias.
            return;
        }

        let result = cp(
            &source,
            temp.path().join("SOURCE").join("backup"),
            RECURSIVE,
        )
        .await;
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "unexpected result {result:?}"
        );
        assert!(!source.join("backup").exists());
    }

    #[tokio::test]
    async fn refuses_to_write_a_file_through_a_nested_link() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        let shared = temp.path().join("shared.txt");
        write(&source.join("config"), "new");
        write(&shared, "shared");
        std::fs::create_dir(&dest).expect("create destination");
        symlink(&shared, dest.join("config")).expect("create link");

        let options = CopyOptions {
            into_directory: IntoDirectory::Contents,
            ..RECURSIVE
        };
        let result = cp(&source, &dest, options).await;
        assert!(
            matches!(&result, Err(Error::DestinationIsLink { path }) if *path == dest.join("config")),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&shared), "shared");
    }

    #[tokio::test]
    async fn refuses_to_write_a_file_through_a_link_named_after_it() {
        let temp = TempDir::new();
        let config = temp.path().join("config");
        let dest = temp.path().join("dest");
        let shared = temp.path().join("shared.txt");
        write(&config, "new");
        write(&shared, "shared");
        std::fs::create_dir(&dest).expect("create destination");
        symlink(&shared, dest.join("config")).expect("create link");

        // The caller names `dest`; the entry for `config` inside it is a link, so it is refused.
        let result = cp(&config, &dest, CopyOptions::default()).await;
        assert!(
            matches!(&result, Err(Error::DestinationIsLink { path }) if *path == dest.join("config")),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&shared), "shared");
    }

    #[tokio::test]
    async fn copies_a_link_through_a_file_twice() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        write(&source.join("plain"), "plain");
        // The target runs through a regular file, so the link dangles with `ENOTDIR`.
        symlink("plain/child", source.join("link")).expect("create link");

        // Both copies nest into the existing `dest`, so the second replaces the first one's link.
        std::fs::create_dir(&dest).expect("create destination");
        for _ in 0..2 {
            cp(&source, &dest, RECURSIVE).await.expect("copy the tree");
        }
        assert_eq!(
            std::fs::read_link(dest.join("source/link")).expect("read link"),
            std::path::Path::new("plain/child")
        );
    }

    #[tokio::test]
    async fn refuses_to_copy_a_link_onto_itself() {
        let temp = TempDir::new();
        let release = temp.path().join("release.txt");
        let current = temp.path().join("current");
        write(&release, "release");
        symlink("release.txt", &current).expect("create link");

        let result = cp(&current, &current, CopyOptions::default()).await;
        assert!(
            matches!(result, Err(Error::SameFile { .. })),
            "unexpected result {result:?}"
        );
        // The link is not removed before the copy reads it.
        assert_eq!(
            std::fs::read_link(&current).expect("read link"),
            Path::new("release.txt")
        );
    }

    #[tokio::test]
    async fn refuses_to_replace_a_link_the_source_leads_through() {
        let temp = TempDir::new();
        let release = temp.path().join("release.txt");
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        write(&release, "release");
        symlink("release.txt", &b).expect("create link");
        symlink("b", &a).expect("create link to link");

        // `a` reaches `release.txt` through `b`, so `a` replacing `b` would leave `b -> b`.
        let copied = cp(&a, &b, CopyOptions::default()).await;
        assert!(
            matches!(copied, Err(Error::SameFile { .. })),
            "unexpected result {copied:?}"
        );
        let moved = mv(&a, &b, ExistingDestination::Replace).await;
        assert!(
            matches!(moved, Err(Error::SameFile { .. })),
            "unexpected result {moved:?}"
        );
        assert_eq!(
            std::fs::read_link(&b).expect("read link"),
            Path::new("release.txt")
        );
        assert_eq!(read(&a), "release");
    }

    #[tokio::test]
    async fn keeps_a_file_a_link_spelled_as_a_directory_cannot_replace() {
        let temp = TempDir::new();
        let dir = temp.path().join("dir");
        let link = temp.path().join("link");
        let file = temp.path().join("file.txt");
        write(&dir.join("inner.txt"), "inner");
        write(&file, "kept");
        symlink(&dir, &link).expect("create directory link");

        // `link/` reads as a directory, but the rename fails with `ENOTDIR`, which no removal
        // can resolve.
        let mut spelled = link.clone().into_os_string();
        spelled.push("/");
        let result = mv(&spelled, &file, ExistingDestination::Replace).await;
        assert!(
            matches!(result, Err(Error::Move { .. })),
            "unexpected result {result:?}"
        );
        assert_eq!(read(&file), "kept");
        assert_eq!(read(&link.join("inner.txt")), "inner");
    }

    #[tokio::test]
    async fn recognizes_mount_points() {
        let temp = TempDir::new();
        std::fs::create_dir(temp.path().join("dir")).expect("create directory");

        // `/dev` is a file system of its own on Linux and macOS.
        assert!(
            super::is_mount_point(Path::new("/dev"))
                .await
                .expect("check /dev")
        );
        assert!(
            !super::is_mount_point(&temp.path().join("dir"))
                .await
                .expect("check directory")
        );
    }
}
