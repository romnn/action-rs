//! Runs command line tools from an action, as the `@actions/exec` package of the JavaScript
//! toolkit does.
//!
//! [`Exec`] runs a tool with arguments, either streaming its output with [`Exec::run`] or also
//! capturing it with [`Exec::output`].
//! Unless [`Exec::silent`] is set, the command line is echoed as `[command]…` and the output of
//! the tool is forwarded to the log of the step.
//! A non-zero exit code fails with [`ExecError::Failed`] unless it is ignored.
//!
//! Running a tool needs a Tokio runtime with the IO and time drivers enabled.
//! Why output is forwarded with blocking writes and tools resolve to absolute paths is recorded in
//! [ADR 2](https://github.com/romnn/action-rs/blob/main/adr/0002-action-exec-forwards-output-with-blocking-writes.md).
//!
//! ```no_run
//! # // Uses `no_run` because it needs `git` on the PATH.
//! use action_core::env::OsEnv;
//! use action_exec::Exec;
//!
//! # async fn example() -> Result<(), action_exec::ExecError> {
//! let output = Exec::new("git")
//!     .args(["rev-parse", "HEAD"])
//!     .silent()
//!     .output(&OsEnv)
//!     .await?;
//! println!("checked out {}", output.stdout.trim());
//! # Ok(())
//! # }
//! ```

mod console;
mod lines;
mod pipes;

#[cfg(test)]
mod tests;

use action_core::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

/// The line ending of the platform, which ends the echoed command line.
const EOL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// How long output is read after the tool exits, unless set with [`Exec::stream_close_timeout`].
const DEFAULT_STREAM_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Failure to run a tool.
#[derive(thiserror::Error, Debug)]
pub enum ExecError {
    /// The tool is neither an executable file at the given path nor in a directory of `PATH`.
    #[error("unable to locate executable file {}", .tool.display())]
    NotFound {
        /// The tool as given to [`Exec::new`].
        tool: PathBuf,
    },

    /// The working directory set with [`Exec::current_dir`] is not a directory.
    #[error("the working directory {} does not exist", .path.display())]
    MissingWorkingDirectory {
        /// The working directory.
        path: PathBuf,
    },

    /// The process could not be started.
    #[error("failed to start the process {}", .tool.display())]
    Spawn {
        /// The resolved path of the tool.
        tool: PathBuf,
        /// Why starting failed.
        #[source]
        source: io::Error,
    },

    /// Writing the input of the process, reading its output, or forwarding its output failed.
    #[error("failed to transfer the input or output of the process {}", .tool.display())]
    Io {
        /// The resolved path of the tool.
        tool: PathBuf,
        /// Why the transfer failed.
        #[source]
        source: io::Error,
    },

    /// The process exited with a non-zero code or was terminated by a signal.
    #[error("the process {} failed with {}", .tool.display(), .output.status)]
    Failed {
        /// The resolved path of the tool.
        tool: PathBuf,
        /// How the process exited, with its code in [`ExitStatus::code`], and what it wrote, which
        /// only [`Exec::output`] captures.
        output: Output,
    },

    /// The process wrote to stderr while [`Exec::fail_on_stderr`] was set.
    #[error("the process {} failed because it wrote to stderr", .tool.display())]
    WroteStderr {
        /// The resolved path of the tool.
        tool: PathBuf,
        /// How the process exited, which is a failure only if the exit code was ignored, and what
        /// it wrote, which only [`Exec::output`] captures.
        output: Output,
    },
}

/// The exit status and the output of a tool, returned by [`Exec::output`].
///
/// An error of [`Exec::run`], which does not capture the output, holds one with empty text.
/// Its [`Debug`] form gives only the size of the text, which may hold a secret, since Rust prints
/// that form of an error returned from `main` or unwrapped.
#[derive(Clone, PartialEq, Eq)]
pub struct Output {
    /// How the process exited.
    pub status: ExitStatus,
    /// What the process wrote to stdout, with invalid UTF-8 replaced by `U+FFFD`.
    pub stdout: String,
    /// What the process wrote to stderr, with invalid UTF-8 replaced by `U+FFFD`.
    pub stderr: String,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            status,
            stdout,
            stderr,
        } = self;
        f.debug_struct("Output")
            .field("status", status)
            .field("stdout", &format_args!("{} bytes", stdout.len()))
            .field("stderr", &format_args!("{} bytes", stderr.len()))
            .finish()
    }
}

type ChunkListener<'a> = Box<dyn FnMut(&[u8]) + Send + 'a>;
type LineListener<'a> = Box<dyn FnMut(&str) + Send + 'a>;

/// The callbacks for the output on one stream.
#[derive(Default)]
struct Listeners<'a> {
    on_chunk: Option<ChunkListener<'a>>,
    on_line: Option<LineListener<'a>>,
}

/// An environment variable set for the tool.
struct EnvVar {
    key: OsString,
    value: OsString,
}

/// Runs a tool, built by value like [`action_core::CommandBuilder`].
///
/// The tool is a file name looked up in the directories of `PATH`, or a path to an executable
/// file.
/// A relative path is taken relative to the working directory.
/// On Windows, a tool without an extension also matches files with an extension listed in
/// `PATHEXT`, so `npm` runs `npm.cmd`.
/// Rust starts such a script through `cmd.exe`, but it first tries the name with `.exe` appended,
/// so a `deploy.cmd.exe` next to `deploy.cmd` runs instead.
///
/// The process inherits the environment of the current process, with the variables set by
/// [`Self::env`] added.
/// It reads its stdin from the [`Self::input`], or from an empty stream without one.
///
/// Unless [`Self::silent`] is set, the command line is written to stdout as
/// `[command]<tool> <args>` before the tool starts.
/// While it runs, its stdout is forwarded to stdout, and its stderr is forwarded to stdout as well,
/// or to stderr when [`Self::fail_on_stderr`] is set.
/// The output is forwarded as raw bytes, except to a Windows console, which only accepts UTF-8
/// and gets each stream decoded with invalid UTF-8 replaced by `U+FFFD`.
/// An MSYS or Cygwin pseudo-terminal, such as mintty, counts as a console too.
///
/// Forwarding writes block the task that drives the process, as listeners do, so listeners must
/// return promptly.
/// While the stdout or stderr of the current process is blocked, for example by a log reader that
/// stalls, the tool stalls too.
/// The runner always reads the log, so this only matters when the output is redirected elsewhere.
///
/// Dropping the future of [`Self::run`] or [`Self::output`] kills the tool, but not the processes
/// the tool started.
///
/// On Windows, Tokio reads the output on a blocking thread that the
/// [stream close timeout](Self::stream_close_timeout) cannot stop.
/// When a process the tool started keeps a stream open past the timeout, that read continues
/// until the process exits, which delays the shutdown of the Tokio runtime ([#34]).
///
/// [#34]: https://github.com/romnn/action-rs/issues/34
pub struct Exec<'a> {
    tool: PathBuf,
    args: Vec<OsString>,
    current_dir: Option<PathBuf>,
    env: Vec<EnvVar>,
    input: Option<Vec<u8>>,
    silent: bool,
    ignore_return_code: bool,
    fail_on_stderr: bool,
    stream_close_timeout: Duration,
    stdout: Listeners<'a>,
    stderr: Listeners<'a>,
}

impl<'a> Exec<'a> {
    /// Starts running `tool`, without arguments.
    #[must_use]
    pub fn new(tool: impl AsRef<OsStr>) -> Self {
        Self {
            tool: PathBuf::from(tool.as_ref()),
            args: Vec::new(),
            current_dir: None,
            env: Vec::new(),
            input: None,
            silent: false,
            ignore_return_code: false,
            fail_on_stderr: false,
            stream_close_timeout: DEFAULT_STREAM_CLOSE_TIMEOUT,
            stdout: Listeners::default(),
            stderr: Listeners::default(),
        }
    }

    /// Adds an argument, passed to the tool as is.
    #[must_use]
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    /// Adds arguments, passed to the tool as they are.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }

    /// Runs the tool in `dir` instead of the working directory of the current process.
    #[must_use]
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Sets an environment variable for the tool.
    ///
    /// Variables are set in the order of the calls, so a later value for the same key wins, with
    /// keys compared as the platform does, ignoring case on Windows.
    /// The variable does not change where the tool is looked up, which only depends on the
    /// environment given to [`Self::run`] or [`Self::output`].
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env.push(EnvVar {
            key: key.as_ref().to_os_string(),
            value: value.as_ref().to_os_string(),
        });
        self
    }

    /// Sets environment variables for the tool, as [`Self::env`] does for each in order.
    #[must_use]
    pub fn envs(
        mut self,
        vars: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) -> Self {
        self.env.extend(vars.into_iter().map(|(key, value)| EnvVar {
            key: key.as_ref().to_os_string(),
            value: value.as_ref().to_os_string(),
        }));
        self
    }

    /// Writes `input` to the stdin of the tool, and closes it after.
    ///
    /// The tool may close its stdin or exit before reading all of it.
    #[must_use]
    pub fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = Some(input.into());
        self
    }

    /// Neither echoes the command line nor forwards the output of the tool.
    ///
    /// Listeners still receive the output.
    #[must_use]
    pub fn silent(mut self) -> Self {
        self.silent = true;
        self
    }

    /// Returns the exit status of the tool instead of failing when it is not successful.
    #[must_use]
    pub fn ignore_return_code(mut self) -> Self {
        self.ignore_return_code = true;
        self
    }

    /// Fails with [`ExecError::WroteStderr`] when the tool writes anything to stderr.
    ///
    /// A failing exit status takes precedence, unless [`Self::ignore_return_code`] is set.
    #[must_use]
    pub fn fail_on_stderr(mut self) -> Self {
        self.fail_on_stderr = true;
        self
    }

    /// Sets how long the output of the tool is still read after it exits, 10 seconds by default.
    ///
    /// A process the tool started, such as a daemon, can inherit its stdout or stderr and keep the
    /// stream open after the tool exits.
    /// Whatever arrives on a stream after this timeout is not read.
    #[must_use]
    pub fn stream_close_timeout(mut self, timeout: Duration) -> Self {
        self.stream_close_timeout = timeout;
        self
    }

    /// Calls `listener` with each chunk of bytes the tool writes to stdout, as it arrives.
    ///
    /// The chunks are as the operating system delivers them, so a line or a UTF-8 character can
    /// span several.
    /// It replaces an earlier listener for stdout chunks.
    #[must_use]
    pub fn on_stdout(mut self, listener: impl FnMut(&[u8]) + Send + 'a) -> Self {
        self.stdout.on_chunk = Some(Box::new(listener));
        self
    }

    /// Calls `listener` with each chunk of bytes the tool writes to stderr, as [`Self::on_stdout`]
    /// does for stdout.
    #[must_use]
    pub fn on_stderr(mut self, listener: impl FnMut(&[u8]) + Send + 'a) -> Self {
        self.stderr.on_chunk = Some(Box::new(listener));
        self
    }

    /// Calls `listener` with each line the tool writes to stdout, as soon as the line is complete.
    ///
    /// Lines end at `\n`, which is removed along with a `\r` before it.
    /// A last line without a `\n` is passed as it is when the output ends.
    /// Invalid UTF-8 is replaced by `U+FFFD`.
    /// It replaces an earlier listener for stdout lines.
    #[must_use]
    pub fn on_stdout_line(mut self, listener: impl FnMut(&str) + Send + 'a) -> Self {
        self.stdout.on_line = Some(Box::new(listener));
        self
    }

    /// Calls `listener` with each line the tool writes to stderr, as [`Self::on_stdout_line`] does
    /// for stdout.
    #[must_use]
    pub fn on_stderr_line(mut self, listener: impl FnMut(&str) + Send + 'a) -> Self {
        self.stderr.on_line = Some(Box::new(listener));
        self
    }

    /// Runs the tool to completion, streaming its output, and returns how it exited.
    ///
    /// The tool is looked up with the `PATH` of `env`, and with its `PATHEXT` on Windows.
    /// The output ends when the tool has exited and its streams are closed, or when the
    /// [stream close timeout](Self::stream_close_timeout) has passed after it exited.
    ///
    /// # Errors
    ///
    /// Returns [`ExecError::Failed`] when the tool does not exit successfully, unless
    /// [`Self::ignore_return_code`] is set.
    /// Otherwise returns [`ExecError::WroteStderr`] when the tool wrote to stderr while
    /// [`Self::fail_on_stderr`] is set.
    /// Fails before the tool starts with [`ExecError::NotFound`] when the tool cannot be located,
    /// and with [`ExecError::MissingWorkingDirectory`] when the working directory does not exist.
    pub async fn run(self, env: &impl env::Read) -> Result<ExitStatus, ExecError> {
        let Self {
            tool,
            args,
            current_dir,
            env: vars,
            input,
            silent,
            ignore_return_code,
            fail_on_stderr,
            stream_close_timeout,
            stdout,
            stderr,
        } = self;

        // Resolve the tool
        let Some(resolved) = locate(&tool, current_dir.as_deref(), env).await else {
            return Err(ExecError::NotFound { tool });
        };
        let tool = resolved;
        let io_error = |source| ExecError::Io {
            tool: tool.clone(),
            source,
        };

        if !silent {
            let line = format!("{}{EOL}", command_line(&tool, &args));
            console::Console::Stdout
                .write(line.as_bytes())
                .map_err(io_error)?;
        }
        if let Some(dir) = &current_dir
            && !is_dir(dir).await
        {
            return Err(ExecError::MissingWorkingDirectory { path: dir.clone() });
        }

        // Start the process
        let mut command = tokio::process::Command::new(&tool);
        command
            .args(&args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for EnvVar { key, value } in &vars {
            command.env(key, value);
        }
        if let Some(dir) = &current_dir {
            command.current_dir(dir);
        }
        let mut child = command.spawn().map_err(|source| ExecError::Spawn {
            tool: tool.clone(),
            source,
        })?;

        // Transfer input and output until the process exits
        let stderr_console = if fail_on_stderr {
            console::Console::Stderr
        } else {
            console::Console::Stdout
        };
        let mut stdout = pipes::Sink::new(stdout, (!silent).then_some(console::Console::Stdout));
        let mut stderr = pipes::Sink::new(stderr, (!silent).then_some(stderr_console));
        let status = pipes::communicate(
            &mut child,
            input,
            &mut stdout,
            &mut stderr,
            stream_close_timeout,
        )
        .await
        .map_err(io_error)?;

        // Judge the outcome
        let output = Output {
            status,
            stdout: String::new(),
            stderr: String::new(),
        };
        if !status.success() && !ignore_return_code {
            return Err(ExecError::Failed { tool, output });
        }
        if fail_on_stderr && stderr.received() {
            return Err(ExecError::WroteStderr { tool, output });
        }
        Ok(status)
    }

    /// Runs the tool to completion as [`Self::run`] does, and also returns its output.
    ///
    /// The output holds what the tool wrote until its streams closed, or until the
    /// [stream close timeout](Self::stream_close_timeout) passed after it exited.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::run`] does, with the captured output in [`ExecError::Failed`] and
    /// [`ExecError::WroteStderr`], unlike `getExecOutput` of `@actions/exec`, which drops it.
    /// Neither their message nor their [`Debug`] form shows it, since the output of a
    /// [`Self::silent`] tool may hold a secret, so report it from the error where that is safe.
    pub async fn output(self, env: &impl env::Read) -> Result<Output, ExecError> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exec = self;
        exec.stdout.on_chunk = Some(capture_into(&mut stdout, exec.stdout.on_chunk.take()));
        exec.stderr.on_chunk = Some(capture_into(&mut stderr, exec.stderr.on_chunk.take()));
        let result = exec.run(env).await;
        let (stdout, stderr) = (decode(stdout), decode(stderr));
        match result {
            Ok(status) => Ok(Output {
                status,
                stdout,
                stderr,
            }),
            Err(mut err) => {
                if let ExecError::Failed { output, .. } | ExecError::WroteStderr { output, .. } =
                    &mut err
                {
                    output.stdout = stdout;
                    output.stderr = stderr;
                }
                Err(err)
            }
        }
    }
}

/// Wraps `listener` in one that also appends each chunk to `buffer`.
fn capture_into<'b>(
    buffer: &'b mut Vec<u8>,
    mut listener: Option<ChunkListener<'b>>,
) -> ChunkListener<'b> {
    Box::new(move |chunk| {
        buffer.extend_from_slice(chunk);
        if let Some(listener) = &mut listener {
            listener(chunk);
        }
    })
}

fn decode(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

/// Formats the command line as `[command]<tool> <args>`, for the log only.
fn command_line(tool: &Path, args: &[OsString]) -> String {
    let mut line = format!("[command]{}", tool.display());
    for arg in args {
        line.push(' ');
        line.push_str(&arg.to_string_lossy());
    }
    line
}

/// Returns the absolute path of the executable file that runs `tool`.
///
/// A tool with a directory, such as `./build.sh`, is taken relative to `current_dir`, itself
/// relative to the working directory of the process.
/// A bare file name is looked up in the `PATH` of `env`.
async fn locate(tool: &Path, current_dir: Option<&Path>, env: &impl env::Read) -> Option<PathBuf> {
    let has_directory = tool.components().nth(1).is_some();
    let tool = if has_directory {
        let path = current_dir.map_or_else(|| tool.to_path_buf(), |dir| dir.join(tool));
        std::path::absolute(path).ok()?
    } else {
        tool.to_path_buf()
    };
    action_io::which(env, tool).await.ok()
}

async fn is_dir(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
}
