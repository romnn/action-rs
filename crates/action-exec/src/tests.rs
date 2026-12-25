//! Tests that run real child processes: `sh` on Unix and `cmd` on Windows.

use crate::{Exec, ExecError, Output, command_line};
use action_core::env::{EnvMap, OsEnv};
use indoc::indoc;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
            let script = indoc! {r#"
                #!/bin/sh
                echo "$1"
            "#};
            std::fs::write(&path, script).expect("write script");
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

#[test]
fn echoes_the_command_line() {
    let args = ["-c", "echo a b"].map(OsString::from);
    let line = command_line(Path::new("/bin/sh"), &args);
    assert_eq!(line, "[command]/bin/sh -c echo a b");
}

#[tokio::test]
async fn returns_success() {
    let status = shell("exit 0", "exit 0").run(&OsEnv).await.expect("run");
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn fails_on_a_non_zero_exit_code() {
    let result = shell("exit 3", "exit 3").run(&OsEnv).await;
    let Err(ExecError::Failed { output, .. }) = result else {
        panic!("expected a failed exit status, got {result:?}");
    };
    assert_eq!(output.status.code(), Some(3));
}

#[tokio::test]
async fn returns_the_output_of_a_failed_tool() {
    // Without the output, the reason of a silent failure would be lost.
    let result = shell(
        "echo partial; echo reason >&2; exit 3",
        "echo partial& >&2 echo reason& exit 3",
    )
    .silent()
    .output(&OsEnv)
    .await;
    let Err(ExecError::Failed { output, .. }) = result else {
        panic!("expected a failed exit status, got {result:?}");
    };
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(lines(&output.stdout), ["partial"]);
    assert_eq!(lines(&output.stderr), ["reason"]);
    // The log would show the debug form of an error returned from `main`.
    let debug = format!("{output:?}");
    assert!(
        !debug.contains("partial") && !debug.contains("reason"),
        "{debug}"
    );

    // A failure for writing to stderr says what was written.
    let result = shell("echo reason >&2", ">&2 echo reason")
        .silent()
        .fail_on_stderr()
        .output(&OsEnv)
        .await;
    let Err(ExecError::WroteStderr { output, .. }) = result else {
        panic!("expected a stderr failure, got {result:?}");
    };
    assert_eq!(lines(&output.stderr), ["reason"]);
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
        .input(indoc! {"
            hello
            world
        "})
        .output(&OsEnv)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["hello", "world"]);
}

#[tokio::test]
async fn tolerates_a_tool_that_closes_its_input() {
    // The tool closes its stdin without reading, and the input is larger than a pipe holds, so
    // writing it fails with a broken pipe.
    let input = vec![b'x'; 1024 * 1024];
    let status = shell("exec 0<&-; sleep 0.1", "exit 0")
        .input(input)
        .run(&OsEnv)
        .await
        .expect("run");
    assert!(status.success());
}

#[tokio::test]
async fn writes_input_while_reading_output() {
    // The tool fills its stdout pipe before it reads its stdin, so writing all of the input before
    // reading any output would deadlock.
    let output_bytes = 256 * 1024;
    let unix = "dd if=/dev/zero bs=1024 count=256 2>/dev/null; cat >/dev/null";
    let windows = "(for /L %i in (1,1,4096) do @echo \
                   012345678901234567890123456789012345678901234567890123456789012)\
                   & findstr /R . >nul";
    let run = shell(unix, windows)
        .input("x\n".repeat(128 * 1024))
        .silent()
        .output(&OsEnv);
    let output = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("no deadlock")
        .expect("run");
    assert!(
        output.stdout.len() >= output_bytes,
        "expected at least {output_bytes} bytes, got {}",
        output.stdout.len()
    );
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

#[cfg(unix)]
#[tokio::test]
async fn passes_a_last_line_without_a_newline() {
    let mut stdout_lines = Vec::new();
    let output = Exec::new("sh")
        .arg("-c")
        .arg(r"printf 'one\r\nprogress\r'")
        .on_stdout_line(|line| stdout_lines.push(line.to_owned()))
        .output(&OsEnv)
        .await
        .expect("run");

    // The last line is passed when the output ends, and keeps its `\r` since no `\n` follows.
    assert_eq!(stdout_lines, ["one", "progress\r"]);
    assert_eq!(
        output.stdout,
        indoc! {"
            one\r
            progress\r"}
    );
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
async fn fails_on_stderr_with_an_ignored_exit_code() {
    let result = shell("echo err >&2; exit 3", ">&2 echo err& exit 3")
        .ignore_return_code()
        .fail_on_stderr()
        .run(&OsEnv)
        .await;
    let Err(ExecError::WroteStderr { output, .. }) = result else {
        panic!("expected a stderr failure, got {result:?}");
    };
    assert_eq!(output.status.code(), Some(3));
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
async fn sets_environment_variables_in_order() {
    // The keys differ in case, which Windows ignores, so there only the later value is set.
    let output = shell(r#"echo "$ACTION_EXEC_ORDER""#, "echo %ACTION_EXEC_ORDER%")
        .env("Action_Exec_Order", "first")
        .env("ACTION_EXEC_ORDER", "second")
        .output(&OsEnv)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["second"]);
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

#[cfg(unix)]
#[tokio::test]
async fn skips_candidates_that_cannot_be_executed() {
    let not_executable = TempDir::new();
    let script = indoc! {"
        #!/bin/sh
        echo wrong
    "};
    std::fs::write(not_executable.path().join("echo-arg"), script).expect("write script");
    let executable = TempDir::new();
    write_echo_script(executable.path());

    let path = std::env::join_paths([not_executable.path(), executable.path()]).expect("join");
    let env = EnvMap::from_iter([("PATH", path)]);
    let output = Exec::new("echo-arg")
        .arg("right")
        .output(&env)
        .await
        .expect("run");
    assert_eq!(lines(&output.stdout), ["right"]);
}

#[cfg(unix)]
#[tokio::test]
async fn stops_reading_streams_a_descendant_keeps_open() {
    // The background `sleep` inherits stdout and keeps it open after the shell exits.
    let started = std::time::Instant::now();
    let output = Exec::new("sh")
        .arg("-c")
        .arg("sleep 3 & echo done")
        .stream_close_timeout(Duration::from_millis(200))
        .output(&OsEnv)
        .await
        .expect("run");
    let elapsed = started.elapsed();

    assert_eq!(output.stdout, "done\n");
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
}
