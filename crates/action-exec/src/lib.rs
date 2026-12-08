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

mod echo;
mod lines;
mod which;

#[cfg(test)]
mod tests;

use action_core::env;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin};

/// The line ending of the platform, which ends the echoed command line.
const EOL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// How long the output of a tool is still read after it exits.
///
/// A descendant of the tool that inherited its stdout or stderr, such as a daemon it started,
/// keeps the stream open after the tool exits.
/// The toolkit stops waiting for such streams after the same delay.
const STREAMS_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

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
    #[error("the process {} failed with {status}", .tool.display())]
    Failed {
        /// The resolved path of the tool.
        tool: PathBuf,
        /// How the process exited, with its code in [`ExitStatus::code`].
        status: ExitStatus,
    },

    /// The process wrote to stderr while [`Exec::fail_on_stderr`] was set.
    #[error("the process {} failed because it wrote to stderr", .tool.display())]
    WroteStderr {
        /// The resolved path of the tool.
        tool: PathBuf,
    },
}

/// The exit status and the whole output of a tool, returned by [`Exec::output`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// How the process exited.
    pub status: ExitStatus,
    /// Everything the process wrote to stdout, with invalid UTF-8 replaced by `U+FFFD`.
    pub stdout: String,
    /// Everything the process wrote to stderr, with invalid UTF-8 replaced by `U+FFFD`.
    pub stderr: String,
}

type ChunkListener<'a> = Box<dyn FnMut(&[u8]) + Send + 'a>;
type LineListener<'a> = Box<dyn FnMut(&str) + Send + 'a>;

/// The callbacks for the output on one stream.
#[derive(Default)]
struct Listeners<'a> {
    on_chunk: Option<ChunkListener<'a>>,
    on_line: Option<LineListener<'a>>,
}

/// Runs a tool, built by value like [`action_core::CommandBuilder`].
///
/// The tool is a file name looked up in the directories of `PATH`, or a path to an executable
/// file.
/// A relative path is taken relative to the working directory.
/// On Windows, a tool without an extension also matches files with an extension listed in
/// `PATHEXT`, so `npm` runs `npm.cmd`.
///
/// The process inherits the environment of the current process, with the variables set by
/// [`Self::env`] added.
/// It reads its stdin from the [`Self::input`], or from an empty stream without one.
///
/// Unless [`Self::silent`] is set, the command line is written to stdout as
/// `[command]<tool> <args>` before the tool starts.
/// While it runs, its stdout is forwarded to stdout, and its stderr is forwarded to stdout as well,
/// or to stderr when [`Self::fail_on_stderr`] is set.
///
/// Dropping the future of [`Self::run`] or [`Self::output`] kills the process.
pub struct Exec<'a> {
    tool: PathBuf,
    args: Vec<OsString>,
    current_dir: Option<PathBuf>,
    env: HashMap<OsString, OsString>,
    input: Option<Vec<u8>>,
    silent: bool,
    ignore_return_code: bool,
    fail_on_stderr: bool,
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
            env: HashMap::new(),
            input: None,
            silent: false,
            ignore_return_code: false,
            fail_on_stderr: false,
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

    /// Sets an environment variable for the tool, replacing an earlier value for the same key.
    ///
    /// The variable does not change where the tool is looked up, which only depends on the
    /// environment given to [`Self::run`] or [`Self::output`].
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env
            .insert(key.as_ref().to_os_string(), value.as_ref().to_os_string());
        self
    }

    /// Sets environment variables for the tool, as [`Self::env`] does for each.
    #[must_use]
    pub fn envs(
        mut self,
        vars: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) -> Self {
        self.env.extend(
            vars.into_iter()
                .map(|(key, value)| (key.as_ref().to_os_string(), value.as_ref().to_os_string())),
        );
        self
    }

    /// Writes `input` to the stdin of the tool, and closes it after.
    ///
    /// The tool may exit before reading all of it.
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
    /// A failing exit status takes precedence.
    #[must_use]
    pub fn fail_on_stderr(mut self) -> Self {
        self.fail_on_stderr = true;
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
    /// A last line without a line ending is passed when the tool exits.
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
    ///
    /// # Errors
    ///
    /// Returns [`ExecError::Failed`] when the tool does not exit successfully, unless
    /// [`Self::ignore_return_code`] is set, and [`ExecError::WroteStderr`] when it writes to stderr
    /// while [`Self::fail_on_stderr`] is set.
    /// Fails before the tool starts with [`ExecError::NotFound`] when the tool cannot be located,
    /// and with [`ExecError::MissingWorkingDirectory`] when the working directory does not exist.
    pub async fn run(self, env: &impl env::Read) -> Result<ExitStatus, ExecError> {
        let Output { status, .. } = self.execute(env, false).await?;
        Ok(status)
    }

    /// Runs the tool to completion as [`Self::run`] does, and also returns its whole output.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::run`] does.
    pub async fn output(self, env: &impl env::Read) -> Result<Output, ExecError> {
        self.execute(env, true).await
    }

    async fn execute(self, env: &impl env::Read, capture: bool) -> Result<Output, ExecError> {
        let Self {
            tool,
            args,
            current_dir,
            env: vars,
            input,
            silent,
            ignore_return_code,
            fail_on_stderr,
            stdout,
            stderr,
        } = self;

        // Resolve the tool
        let Some(resolved) = which::which(&tool, current_dir.as_deref(), env).await else {
            return Err(ExecError::NotFound { tool });
        };
        let tool = resolved;
        let io_error = |source| ExecError::Io {
            tool: tool.clone(),
            source,
        };

        if !silent {
            let line = format!("{}{EOL}", echo::command_line(&tool, &args));
            Console::Stdout.write(line.as_bytes()).map_err(io_error)?;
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
            .envs(&vars)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = &current_dir {
            command.current_dir(dir);
        }
        let mut child = command.spawn().map_err(|source| ExecError::Spawn {
            tool: tool.clone(),
            source,
        })?;

        // Transfer input and output until the process exits
        let stderr_console = if fail_on_stderr {
            Console::Stderr
        } else {
            Console::Stdout
        };
        let mut stdout = Sink::new(stdout, (!silent).then_some(Console::Stdout), capture);
        let mut stderr = Sink::new(stderr, (!silent).then_some(stderr_console), capture);
        let status = communicate(&mut child, input, &mut stdout, &mut stderr)
            .await
            .map_err(io_error)?;
        stdout.finish();
        stderr.finish();

        // Judge the outcome
        if !status.success() && !ignore_return_code {
            return Err(ExecError::Failed { tool, status });
        }
        if fail_on_stderr && stderr.received {
            return Err(ExecError::WroteStderr { tool });
        }
        Ok(Output {
            status,
            stdout: stdout.into_captured(),
            stderr: stderr.into_captured(),
        })
    }
}

async fn is_dir(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
}

/// Writes the input of `child` and reads its output until it exits and its streams close.
async fn communicate(
    child: &mut Child,
    input: Option<Vec<u8>>,
    stdout: &mut Sink<'_>,
    stderr: &mut Sink<'_>,
) -> io::Result<ExitStatus> {
    let stdin = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let mut streams = std::pin::pin!(async {
        tokio::try_join!(
            write_input(stdin, input),
            drain(stdout_pipe, stdout),
            drain(stderr_pipe, stderr),
        )
    });

    let exited = tokio::select! {
        status = child.wait() => Some(status?),
        streams = &mut streams => {
            streams?;
            None
        }
    };
    match exited {
        Some(status) => {
            // Streams still open after the timeout are held by a descendant of the tool, and
            // what it writes later is not part of the output.
            if let Ok(streams) = tokio::time::timeout(STREAMS_CLOSE_TIMEOUT, &mut streams).await {
                streams?;
            }
            Ok(status)
        }
        None => child.wait().await,
    }
}

async fn write_input(stdin: Option<ChildStdin>, input: Option<Vec<u8>>) -> io::Result<()> {
    let (Some(mut stdin), Some(input)) = (stdin, input) else {
        return Ok(());
    };
    match stdin.write_all(&input).await {
        // The tool closed its stdin, or exited, before reading all of the input.
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

async fn drain(pipe: Option<impl AsyncRead + Unpin>, sink: &mut Sink<'_>) -> io::Result<()> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };
    let mut chunk = Vec::with_capacity(8 * 1024);
    loop {
        chunk.clear();
        if pipe.read_buf(&mut chunk).await? == 0 {
            return Ok(());
        }
        sink.write(&chunk)?;
    }
}

/// A stream of the current process that output of the tool is forwarded to.
#[derive(Debug, Clone, Copy)]
enum Console {
    Stdout,
    Stderr,
}

impl Console {
    /// Writes `bytes` and flushes them, so a partial line shows up in the log right away.
    fn write(self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Stdout => {
                let mut stdout = io::stdout().lock();
                stdout.write_all(bytes)?;
                stdout.flush()
            }
            Self::Stderr => {
                let mut stderr = io::stderr().lock();
                stderr.write_all(bytes)?;
                stderr.flush()
            }
        }
    }
}

/// Where the output on one stream of the tool goes.
struct Sink<'a> {
    listeners: Listeners<'a>,
    console: Option<Console>,
    lines: lines::LineBuffer,
    captured: Option<Vec<u8>>,
    received: bool,
}

impl<'a> Sink<'a> {
    fn new(listeners: Listeners<'a>, console: Option<Console>, capture: bool) -> Self {
        Self {
            listeners,
            console,
            lines: lines::LineBuffer::default(),
            captured: capture.then(Vec::new),
            received: false,
        }
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.received = true;
        if let Some(on_chunk) = &mut self.listeners.on_chunk {
            on_chunk(chunk);
        }
        if let Some(console) = self.console {
            console.write(chunk)?;
        }
        if let Some(on_line) = &mut self.listeners.on_line {
            self.lines.push(chunk, on_line);
        }
        if let Some(captured) = &mut self.captured {
            captured.extend_from_slice(chunk);
        }
        Ok(())
    }

    /// Passes on the last line, which has no line ending.
    fn finish(&mut self) {
        if let Some(on_line) = &mut self.listeners.on_line {
            self.lines.finish(on_line);
        }
    }

    fn into_captured(self) -> String {
        let captured = self.captured.unwrap_or_default();
        String::from_utf8(captured)
            .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
    }
}
