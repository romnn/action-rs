use crate::{WhichError, platform};
use action_core::env;
use std::path::{Path, PathBuf};

/// Returns the path the tool `tool` runs from, as a shell would find it in `PATH`.
///
/// It is the first match [`find_in_path`] returns.
///
/// # Errors
///
/// Returns [`WhichError`] when no executable file is found for `tool`.
///
/// # Examples
///
/// ```
/// use action_core::env::EnvMap;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// // An empty `PATH` has no tools.
/// let env = EnvMap::from_iter([("PATH", "")]);
/// assert!(action_io::which(&env, "git").await.is_err());
/// # }
/// ```
pub async fn which(env: &impl env::Read, tool: impl AsRef<Path>) -> Result<PathBuf, WhichError> {
    let tool = tool.as_ref();
    find_in_path(env, tool)
        .await
        .into_iter()
        .next()
        .ok_or_else(|| WhichError {
            tool: tool.to_path_buf(),
        })
}

/// Returns every executable file for the tool `tool` in the directories of `PATH`, in their
/// order.
///
/// `PATH` and, on Windows, `PATHEXT` are read from `env`.
///
/// A rooted `tool`, such as `/usr/bin/git`, or on Windows `\git.exe` or `C:git.exe`, is only
/// checked itself.
/// Any other `tool` with a path separator matches nothing, and the current directory is never
/// searched.
///
/// On Windows, a file is executable when its extension is listed in `PATHEXT`, ignoring case, and
/// each extension of `PATHEXT` is also tried appended to `tool`, returning the file name as it is
/// spelled on disk.
/// On other platforms, a file is executable when its mode lets the current user, the current
/// group, or anybody execute it, judged by the owner and group of the file alone.
/// A file whose metadata cannot be read counts as missing.
pub async fn find_in_path(env: &impl env::Read, tool: impl AsRef<Path>) -> Vec<PathBuf> {
    let tool = tool.as_ref();
    let executables = platform::Executables::from_env(env);

    if platform::is_rooted(tool.as_os_str()) {
        return executables.find(tool).await.into_iter().collect();
    }
    let has_separator = tool
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|&byte| std::path::is_separator(char::from(byte)));
    if has_separator {
        return Vec::new();
    }

    let Some(path) = env.get("PATH") else {
        return Vec::new();
    };
    let mut matches = Vec::new();
    for directory in std::env::split_paths(&path) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        if let Some(found) = executables.find(&directory.join(tool)).await {
            matches.push(found);
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::{find_in_path, which};
    use crate::WhichError;
    use crate::platform::create_executable;
    use crate::test_support::TempDir;
    use action_core::env::EnvMap;
    use std::path::{Path, PathBuf};

    /// An environment whose `PATH` holds `directories`, and whose `PATHEXT` holds the extension
    /// [`create_executable`] gives on Windows.
    fn env_with_path(directories: &[&Path]) -> EnvMap {
        let path = std::env::join_paths(directories).expect("join PATH");
        EnvMap::from_iter([("PATH", path), ("PATHEXT", ".COM;.EXE".into())])
    }

    #[tokio::test]
    async fn finds_every_match_in_path_order() {
        let temp = TempDir::new();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let empty = temp.path().join("empty");
        std::fs::create_dir(&empty).expect("create directory");
        let first_tool = create_executable(&first, "tool");
        let second_tool = create_executable(&second, "tool");
        let env = env_with_path(&[&empty, &first, &second]);

        assert_eq!(
            find_in_path(&env, "tool").await,
            vec![first_tool.clone(), second_tool]
        );
        assert_eq!(which(&env, "tool").await.expect("find tool"), first_tool);
    }

    #[tokio::test]
    async fn fails_when_the_tool_is_not_found() {
        let temp = TempDir::new();
        create_executable(temp.path(), "other");
        let env = env_with_path(&[temp.path()]);

        assert_eq!(find_in_path(&env, "tool").await, Vec::<PathBuf>::new());
        let result = which(&env, "tool").await;
        assert!(
            matches!(&result, Err(WhichError { tool }) if tool == Path::new("tool")),
            "unexpected result {result:?}"
        );
    }

    #[tokio::test]
    async fn skips_directories_named_like_the_tool() {
        let temp = TempDir::new();
        std::fs::create_dir(temp.path().join("tool")).expect("create directory");
        let env = env_with_path(&[temp.path()]);

        assert_eq!(find_in_path(&env, "tool").await, Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn checks_a_rooted_tool_without_path() {
        let temp = TempDir::new();
        let tool = create_executable(temp.path(), "tool");
        let env = EnvMap::from_iter([("PATHEXT", ".COM;.EXE")]);

        assert_eq!(find_in_path(&env, &tool).await, vec![tool.clone()]);
        assert_eq!(
            find_in_path(&env, temp.path().join("missing")).await,
            Vec::<PathBuf>::new()
        );
    }

    #[tokio::test]
    async fn finds_nothing_for_a_relative_path_with_a_separator() {
        let temp = TempDir::new();
        create_executable(&temp.path().join("sub"), "tool");
        let env = env_with_path(&[temp.path()]);

        // `sub/tool` exists below a `PATH` directory, but only plain names are searched.
        let relative = Path::new("sub").join("tool");
        assert_eq!(find_in_path(&env, &relative).await, Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn finds_nothing_without_path() {
        assert_eq!(
            find_in_path(&EnvMap::default(), "tool").await,
            Vec::<PathBuf>::new()
        );
    }
}
