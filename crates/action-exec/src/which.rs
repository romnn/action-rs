//! Locating the executable file of a tool, as `which` of `@actions/io` does.

use action_core::env;
use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

/// Returns the absolute path of the executable file that runs `tool`.
///
/// A tool with a directory, such as `./build.sh`, is taken relative to `current_dir`, itself
/// relative to the working directory of the process.
/// A bare file name is looked up in the directories of the `PATH` of `env`, in order, but never in
/// the working directory.
/// A relative directory in `PATH` is taken relative to the working directory of the process, where
/// it is checked, and not to `current_dir`, where the tool runs.
/// On Windows, the extensions in the `PATHEXT` of `env` are also tried after the name.
pub(crate) async fn which(
    tool: &Path,
    current_dir: Option<&Path>,
    env: &impl env::Read,
) -> Option<PathBuf> {
    let extensions = if cfg!(windows) {
        path_extensions(env)
    } else {
        Vec::new()
    };

    let has_directory = tool.is_absolute() || tool.components().nth(1).is_some();
    if has_directory {
        let path = current_dir.map_or_else(|| tool.to_path_buf(), |dir| dir.join(tool));
        let path = std::path::absolute(path).ok()?;
        return find_executable(&path, &extensions).await;
    }

    for dir in std::env::split_paths(&env.get("PATH")?) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let Ok(path) = std::path::absolute(dir.join(tool)) else {
            continue;
        };
        if let Some(path) = find_executable(&path, &extensions).await {
            return Some(path);
        }
    }
    None
}

/// The extensions listed in `PATHEXT`, such as `.EXE` and `.CMD`.
fn path_extensions(env: &impl env::Read) -> Vec<OsString> {
    env.get("PATHEXT")
        .map(|value| {
            value
                .to_string_lossy()
                .split(';')
                .filter(|extension| !extension.is_empty())
                .map(OsString::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Returns `path` if it is an executable file, or else `path` with the first of `extensions`
/// appended that names one.
async fn find_executable(path: &Path, extensions: &[OsString]) -> Option<PathBuf> {
    let with_extensions = extensions.iter().map(|extension| {
        let mut candidate = path.as_os_str().to_os_string();
        candidate.push(extension);
        PathBuf::from(candidate)
    });
    for candidate in std::iter::once(path.to_path_buf()).chain(with_extensions) {
        if let Ok(metadata) = tokio::fs::metadata(&candidate).await
            && metadata.is_file()
            && is_executable(&candidate, &metadata, extensions)
        {
            return Some(candidate);
        }
    }
    None
}

cfg_select! {
    unix => {
        /// Whether the current process may execute the file, judged by its effective user and group.
        fn is_executable(path: &Path, _metadata: &Metadata, _extensions: &[OsString]) -> bool {
            use rustix::fs::{Access, AtFlags, CWD};
            may_execute(
                rustix::fs::accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS),
                || rustix::fs::access(path, Access::EXEC_OK),
            )
        }

        /// Judges the effective-ID check, falling back to the real-ID check when the effective one
        /// cannot run at all.
        ///
        /// `faccessat2` is missing before Linux 5.8 and refused by some container policies, and
        /// then every candidate would look missing.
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
    }
    _ => {
        /// Whether the extension of the file is one of `extensions`, ignoring case.
        fn is_executable(path: &Path, _metadata: &Metadata, extensions: &[OsString]) -> bool {
            let Some(extension) = path.extension() else {
                return false;
            };
            extensions.iter().any(|listed| {
                listed
                    .to_string_lossy()
                    .strip_prefix('.')
                    .is_some_and(|listed| extension.eq_ignore_ascii_case(listed))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::path_extensions;
    use action_core::env::EnvMap;
    use std::ffi::OsString;

    #[test]
    fn splits_path_extensions() {
        let env = EnvMap::from_iter([("PATHEXT", ".COM;.EXE;;.CMD")]);
        let extensions = path_extensions(&env);
        assert_eq!(extensions, [".COM", ".EXE", ".CMD"].map(OsString::from));
    }

    #[test]
    fn has_no_path_extensions_without_pathext() {
        assert_eq!(path_extensions(&EnvMap::default()), Vec::<OsString>::new());
    }

    #[cfg(unix)]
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
}
