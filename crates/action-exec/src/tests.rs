//! Tests that run real child processes: `sh` on Unix and `cmd` on Windows.

use crate::{Exec, ExecError, Output};
use action_core::env::{EnvMap, OsEnv};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Runs `unix` with `sh -c`, or `windows` with `cmd /D /C` on Windows.
fn shell<'a>(unix: &str, windows: &str) -> Exec<'a> {
    if cfg!(windows) {
        Exec::new("cmd").args(["/D", "/C", windows])
    } else {
        Exec::new("sh").args(["-c", unix])
    }
}

/// Splits captured output into lines, ignoring the line ending of the platform.
fn lines(output: &str) -> Vec<&str> {
    output.lines().collect()
}

/// A directory under the temporary directory, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("action-exec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).expect("create temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let removed = std::fs::remove_dir_all(&self.0);
        // A second panic while a failed test unwinds would abort and hide its message.
        if !std::thread::panicking() {
            removed.expect("remove temporary directory");
        }
    }
}

cfg_select! {
    unix => {
        /// Writes a script named `echo-arg` that prints its first argument.
        fn write_echo_script(dir: &Path) {
            use std::os::unix::fs::PermissionsExt as _;
            let path = dir.join("echo-arg");
            std::fs::write(&path, "#!/bin/sh\necho \"$1\"\n").expect("write script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("make script executable");
        }
    }
    windows => {
        /// Writes a script named `echo-arg.cmd` that prints its first argument without quotes.
        fn write_echo_script(dir: &Path) {
            std::fs::write(dir.join("echo-arg.cmd"), "@echo %~1\r\n").expect("write script");
        }
    }
}

#[tokio::test]
async fn returns_success() {
    let status = shell("exit 0", "exit 0").run(&OsEnv).await.expect("run");
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn fails_on_a_non_zero_exit_code() {
    let result = shell("exit 3", "exit 3").run(&OsEnv).await;
    let Err(ExecError::Failed { status, .. }) = result else {
        panic!("expected a failed exit status, got {result:?}");
    };
    assert_eq!(status.code(), Some(3));
}

#[tokio::test]
async fn returns_an_ignored_exit_code() {
    let output = shell("echo partial; exit 3", "echo partial& exit 3")
        .ignore_return_code()
        .output(&OsEnv)
        .await
        .expect("run");

    // The output of a failed tool is still returned when its exit code is ignored.
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(lines(&output.stdout), ["partial"]);
}

#[tokio::test]
async fn writes_input_to_stdin() {
    let output = shell("cat", "findstr /R .")
        .input("hello\nworld\n")
        .output(&OsEnv)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["hello", "world"]);
}

#[tokio::test]
async fn tolerates_a_tool_that_ignores_its_input() {
    // The tool exits without reading, so writing a large input hits a closed pipe.
    let input = vec![b'x'; 1024 * 1024];
    let status = shell("exit 0", "exit 0")
        .input(input)
        .run(&OsEnv)
        .await
        .expect("run");
    assert!(status.success());
}

#[tokio::test]
async fn captures_stdout_and_stderr() {
    let Output {
        status,
        stdout,
        stderr,
    } = shell("echo out; echo err >&2", "echo out& >&2 echo err")
        .silent()
        .output(&OsEnv)
        .await
        .expect("run");
    assert!(status.success());
    assert_eq!(lines(&stdout), ["out"]);
    assert_eq!(lines(&stderr), ["err"]);
}

#[tokio::test]
async fn passes_output_to_listeners() {
    let mut stdout_chunks = Vec::new();
    let mut stdout_lines = Vec::new();
    let mut stderr_chunks = Vec::new();
    let mut stderr_lines = Vec::new();
    shell(
        "echo one; echo two; echo err >&2",
        "echo one& echo two& >&2 echo err",
    )
    .on_stdout(|chunk| stdout_chunks.extend_from_slice(chunk))
    .on_stdout_line(|line| stdout_lines.push(line.to_owned()))
    .on_stderr(|chunk| stderr_chunks.extend_from_slice(chunk))
    .on_stderr_line(|line| stderr_lines.push(line.to_owned()))
    .run(&OsEnv)
    .await
    .expect("run");

    // Chunks hold the raw output with its line endings, while lines hold neither.
    let stdout = String::from_utf8(stdout_chunks).expect("utf-8 stdout");
    assert_eq!(lines(&stdout), ["one", "two"]);
    assert!(stdout.ends_with('\n'), "{stdout:?} keeps its line ending");
    assert_eq!(stdout_lines, ["one", "two"]);
    let stderr = String::from_utf8(stderr_chunks).expect("utf-8 stderr");
    assert_eq!(lines(&stderr), ["err"]);
    assert_eq!(stderr_lines, ["err"]);
}

/// Writes lines in pieces with pauses between, so they arrive in separate chunks.
#[cfg(unix)]
#[tokio::test]
async fn joins_lines_split_across_chunks() {
    let mut chunks = 0;
    let mut stdout_lines = Vec::new();
    let output = Exec::new("sh")
        .arg("-c")
        .arg(r"printf 'he'; sleep 0.2; printf 'llo\r\nwor'; sleep 0.2; printf 'ld'")
        .on_stdout(|_| chunks += 1)
        .on_stdout_line(|line| stdout_lines.push(line.to_owned()))
        .output(&OsEnv)
        .await
        .expect("run");

    assert!(chunks >= 3, "expected at least 3 chunks, got {chunks}");
    // The last line has no line ending and is passed when the tool exits.
    assert_eq!(stdout_lines, ["hello", "world"]);
    assert_eq!(output.stdout, "hello\r\nworld");
}

#[tokio::test]
async fn fails_on_stderr() {
    let result = shell("echo err >&2", ">&2 echo err")
        .fail_on_stderr()
        .run(&OsEnv)
        .await;
    assert!(
        matches!(result, Err(ExecError::WroteStderr { .. })),
        "expected a stderr failure, got {result:?}"
    );
}

#[tokio::test]
async fn reports_the_exit_code_before_stderr() {
    let result = shell("echo err >&2; exit 3", ">&2 echo err& exit 3")
        .fail_on_stderr()
        .run(&OsEnv)
        .await;
    assert!(
        matches!(result, Err(ExecError::Failed { .. })),
        "expected a failed exit status, got {result:?}"
    );
}

#[tokio::test]
async fn ignores_stderr_by_default() {
    let output = shell("echo err >&2", ">&2 echo err")
        .output(&OsEnv)
        .await
        .expect("run");
    assert_eq!(lines(&output.stderr), ["err"]);
}

#[tokio::test]
async fn runs_in_the_working_directory() {
    let dir = TempDir::new();
    std::fs::write(dir.path().join("marker.txt"), "marked\n").expect("write marker");

    // Reading the marker by its relative path only works from the working directory.
    let output = shell("cat marker.txt", "type marker.txt")
        .current_dir(dir.path())
        .output(&OsEnv)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["marked"]);
}

#[tokio::test]
async fn fails_without_the_working_directory() {
    let dir = TempDir::new();
    let missing = dir.path().join("missing");
    let result = shell("exit 0", "exit 0")
        .current_dir(&missing)
        .run(&OsEnv)
        .await;
    let Err(ExecError::MissingWorkingDirectory { path }) = result else {
        panic!("expected a missing working directory, got {result:?}");
    };
    assert_eq!(path, missing);
}

#[tokio::test]
async fn sets_environment_variables() {
    let output = shell(r#"echo "$ACTION_EXEC_TEST""#, "echo %ACTION_EXEC_TEST%")
        .env("ACTION_EXEC_TEST", "from test")
        .output(&OsEnv)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["from test"]);
}

#[tokio::test]
async fn fails_for_a_missing_tool() {
    let result = Exec::new("action-exec-missing-tool").run(&OsEnv).await;
    let Err(ExecError::NotFound { tool }) = result else {
        panic!("expected a missing tool, got {result:?}");
    };
    assert_eq!(tool, Path::new("action-exec-missing-tool"));
}

#[tokio::test]
async fn looks_up_tools_in_the_path_of_the_environment() {
    let dir = TempDir::new();
    write_echo_script(dir.path());

    // Only the given environment names the directory, and on Windows the script is found by
    // its extension from `PATHEXT`.
    let env = EnvMap::from_iter([
        ("PATH", dir.path().as_os_str()),
        ("PATHEXT", OsStr::new(".COM;.EXE;.BAT;.CMD")),
    ]);
    let output = Exec::new("echo-arg")
        .arg("a b")
        .output(&env)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["a b"]);
}

#[tokio::test]
async fn resolves_relative_tools_against_the_working_directory() {
    let dir = TempDir::new();
    write_echo_script(dir.path());

    let env = EnvMap::from_iter([("PATHEXT", ".COM;.EXE;.BAT;.CMD")]);
    let output = Exec::new(Path::new(".").join("echo-arg"))
        .arg("relative")
        .current_dir(dir.path())
        .output(&env)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["relative"]);
}
