use crate::{WhichError, is_separator, platform};
use action_core::env;
use std::path::{Path, PathBuf};

/// Returns the absolute path the tool `tool` runs from: the first match [`find_in_path`] would
/// return.
///
/// It stops at the first match, without checking the remaining directories of `PATH`.
///
/// # Errors
///
/// - [`WhichError::EmptyTool`] when `tool` is empty.
/// - [`WhichError::NotFound`] when no executable file is found for `tool`.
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
    if tool.as_os_str().is_empty() {
        return Err(WhichError::EmptyTool);
    }
    let executables = platform::Executables::from_env(env);
    for candidate in candidates(env, tool) {
        if let Some(found) = executables.find(&candidate).await {
            return Ok(found);
        }
    }
    Err(WhichError::NotFound {
        tool: tool.to_path_buf(),
    })
}

/// Returns the absolute path of every executable file for the tool `tool` in the directories of
/// `PATH`, in their order.
///
/// `PATH` and, on Windows, `PATHEXT` are read from `env`.
/// A relative directory in `PATH` is taken relative to the current directory, so a path returned
/// for it still names the tool when it runs in another directory, unlike that of `@actions/io`.
/// An empty `tool` matches nothing.
///
/// A rooted `tool`, such as `/usr/bin/git`, or on Windows `\git.exe` or `C:git.exe`, is only
/// checked itself.
/// Any other `tool` with a path separator, such as `sub/tool`, matches nothing, and is never
/// searched in `PATH`.
/// The current directory is only searched when `PATH` lists it.
///
/// On Windows, a file is executable when its extension is listed in `PATHEXT`, ignoring case, and
/// each extension of `PATHEXT` is also tried appended to `tool`.
/// The file name is then returned as it is spelled on disk when the two differ only in ASCII
/// case, and as probed otherwise, such as for `Äpp.EXE` found as `äpp.exe`.
/// On other platforms, a file is executable when the system lets the effective user execute it,
/// where `@actions/io` guesses from the mode of the file.
/// Where the system cannot check the effective user, the real user counts.
/// A file whose metadata cannot be read counts as missing.
pub async fn find_in_path(env: &impl env::Read, tool: impl AsRef<Path>) -> Vec<PathBuf> {
    let executables = platform::Executables::from_env(env);
    let mut matches = Vec::new();
    for candidate in candidates(env, tool.as_ref()) {
        if let Some(found) = executables.find(&candidate).await {
            matches.push(found);
        }
    }
    matches
}

/// Returns the absolute paths to check for `tool`, in order.
fn candidates(env: &impl env::Read, tool: &Path) -> Vec<PathBuf> {
    let bytes = tool.as_os_str().as_encoded_bytes();
    if bytes.is_empty() {
        return Vec::new();
    }
    if platform::is_rooted(tool.as_os_str()) {
        return std::path::absolute(tool).into_iter().collect();
    }
    if bytes.iter().any(|&byte| is_separator(byte)) {
        return Vec::new();
    }
    let Some(path) = env.get("PATH") else {
        return Vec::new();
    };
    std::env::split_paths(&path)
        .filter(|directory| !directory.as_os_str().is_empty())
        .filter_map(|directory| std::path::absolute(directory.join(tool)).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{find_in_path, which};
    use crate::WhichError;
    use crate::platform::create_executable;
    use crate::test_support::{TempDir, write};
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
            matches!(&result, Err(WhichError::NotFound { tool }) if tool == Path::new("tool")),
            "unexpected result {result:?}"
        );
    }

    #[tokio::test]
    async fn skips_directories_named_like_the_tool() {
        let temp = TempDir::new();
        // On Windows, the name has an executable extension, so only the file type rejects it.
        let name = format!("tool{}", std::env::consts::EXE_SUFFIX);
        std::fs::create_dir(temp.path().join(name)).expect("create directory");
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

    #[tokio::test]
    async fn rejects_an_empty_tool() {
        let temp = TempDir::new();
        // On Windows, an empty name with `.EXE` appended would name this file.
        write(&temp.path().join(".EXE"), "");
        let env = env_with_path(&[temp.path()]);

        let result = which(&env, "").await;
        assert!(
            matches!(result, Err(WhichError::EmptyTool)),
            "unexpected result {result:?}"
        );
        assert_eq!(find_in_path(&env, "").await, Vec::<PathBuf>::new());
    }
}
