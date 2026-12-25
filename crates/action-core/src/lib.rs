//! Toolkit for writing GitHub Actions in Rust: inputs, logging, annotations and workflow commands.
//!
//! It follows the `@actions/core` package of the JavaScript toolkit, without covering all of it.
//! Commands go to stdout, or to the files the runner names in `GITHUB_ENV`, `GITHUB_OUTPUT`,
//! `GITHUB_PATH` and `GITHUB_STATE` when it provides them.
//! A job summary goes to the file `GITHUB_STEP_SUMMARY` names.

pub mod env;
pub mod input;
pub mod summary;
pub mod utils;

#[cfg(test)]
mod test_support;

/// The line ending of the platform, which the runner expects in file commands and summaries.
const EOL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[cfg(feature = "derive")]
pub use action_derive::Action;

/// Severity of an annotation issued with [`issue_level`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Hash)]
pub enum LogLevel {
    /// A debug message, shown only when step debug logging is enabled.
    Debug,
    /// An error annotation.
    Error,
    /// A warning annotation.
    Warning,
    /// A notice annotation.
    Notice,
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            LogLevel::Debug => write!(f, "debug"),
            LogLevel::Error => write!(f, "error"),
            LogLevel::Warning => write!(f, "warning"),
            LogLevel::Notice => write!(f, "notice"),
        }
    }
}

/// Prepare key value message.
///
/// # Errors
/// If the value contains the randomly generated delimiter.
pub fn prepare_kv_message(key: &str, value: &str) -> Result<String, ValueError> {
    use uuid::Uuid;
    let delimiter = format!("ghadelimiter_{}", Uuid::new_v4());

    // These should realistically never happen,
    // but just in case someone finds a way to exploit
    // uuid generation let's not allow keys or values that
    // contain the delimiter.
    if key.contains(&delimiter) {
        return Err(ValueError::ContainsDelimiter { delimiter });
    }

    if value.contains(&delimiter) {
        return Err(ValueError::ContainsDelimiter { delimiter });
    }
    Ok(format!("{key}<<{delimiter}{EOL}{value}{EOL}{delimiter}"))
}

/// Exports a variable to the later steps of the job.
///
/// The variable is appended to the file `GITHUB_ENV` names in `env`, or issued as the legacy
/// `set-env` command when the runner provides no such file.
/// The current process environment stays unchanged, so pass the value on directly, for example
/// with [`std::process::Command::env`] for a child process.
///
/// # Errors
/// If the value contains the generated delimiter, or appending to the file fails.
pub fn export_var(
    env: &impl env::Read,
    name: impl AsRef<str>,
    value: impl Into<String>,
) -> Result<(), CommandError> {
    let value = value.into();
    if let Some(path) = file_command_path(env, "GITHUB_ENV") {
        let message = prepare_kv_message(name.as_ref(), &value)?;
        append_line(path, &message)?;
        return Ok(());
    }

    issue(
        &CommandBuilder::new("set-env", value)
            .property("name", name.as_ref())
            .build(),
    );
    Ok(())
}

/// Sets an output of the step, which later steps read as `steps.<id>.outputs.<name>`.
///
/// The output is appended to the file `GITHUB_OUTPUT` names in `env`, or issued as the legacy
/// `set-output` command when the runner provides no such file.
///
/// # Errors
/// If the value contains the generated delimiter, or appending to the file fails.
pub fn set_output(
    env: &impl env::Read,
    name: impl AsRef<str>,
    value: impl Into<String>,
) -> Result<(), CommandError> {
    let value = value.into();
    if let Some(path) = file_command_path(env, "GITHUB_OUTPUT") {
        let message = prepare_kv_message(name.as_ref(), &value)?;
        append_line(path, &message)?;
        return Ok(());
    }

    // The runner only reads a command at the start of a line, and earlier output may have left
    // the line unfinished.
    println!();
    issue(
        &CommandBuilder::new("set-output", value)
            .property("name", name.as_ref())
            .build(),
    );
    Ok(())
}

/// Registers a secret which will get masked from logs.
///
/// It first ends the current line of stdout, which leaves a blank line in the log when no output is
/// unfinished.
pub fn set_secret(secret: impl Into<String>) {
    // Anywhere but at the start of a line, the runner would print the command with the secret
    // instead of reading it.
    // The line is ended in the same write, so neither another thread nor a child process that shares
    // stdout can start a new one in between.
    // `println!` would write the two lines one by one.
    let lines = format!("\n{}\n", CommandBuilder::new("add-mask", secret).build());
    print!("{lines}");
}

/// Reads the inputs an action declares in its manifest, as implemented by the `Action` derive.
///
/// An input that is unset or blank maps to `None`, whatever its default in the manifest.
/// The runner passes the default of an input the workflow leaves out to JavaScript and Docker
/// actions, so a blank value there is one the workflow, or the default itself, asked for.
/// A composite action passes each input to its step itself, as in
/// `INPUT_TOKEN: ${{ inputs.token }}`.
pub trait Parse {
    /// The enum with one variant per declared input.
    type Input;

    /// Reads every declared input from the process environment.
    #[must_use]
    fn parse() -> HashMap<Self::Input, Option<String>> {
        Self::parse_from(&env::OsEnv)
    }

    /// Reads every declared input from `env`.
    #[must_use]
    fn parse_from<E: env::Read>(env: &E) -> HashMap<Self::Input, Option<String>>;
}

/// Enables or disables the echoing of commands into stdout for the rest of the step.
///
/// Echoing is disabled by default if `ACTIONS_STEP_DEBUG` is not set.
pub fn set_command_echo(enabled: bool) {
    issue(&CommandBuilder::new("echo", if enabled { "on" } else { "off" }).build());
}

/// Process exit code of an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Hash)]
pub enum ExitCode {
    /// A code indicating that the action was successful
    Success = 0,
    /// A code indicating that the action was a failure
    Failure = 1,
}

/// Sets the action status to failed.
///
/// When the action exits it will be with an exit code of 1.
pub fn fail(message: impl std::fmt::Display) {
    error!("{}", message);
    std::process::exit(ExitCode::Failure as i32);
}

/// Gets whether Actions Step Debug is on or not, as `RUNNER_DEBUG` in `env` says.
#[must_use]
pub fn is_debug(env: &impl env::Read) -> bool {
    env.get("RUNNER_DEBUG")
        .is_some_and(|value| value.to_string_lossy().trim() == "1")
}

/// Builds a [`Command`] from its name, message and properties.
#[derive(Debug)]
pub struct CommandBuilder {
    name: String,
    message: String,
    props: HashMap<String, String>,
}

impl CommandBuilder {
    /// Starts a command named `name` with `message`.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            props: HashMap::new(),
        }
    }

    /// Adds a property, replacing an earlier value for the same key.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.props.insert(key.into(), value.into());
        self
    }

    /// Adds every property of `props`, replacing earlier values for the same keys.
    #[must_use]
    pub fn properties(mut self, props: HashMap<String, String>) -> Self {
        self.props.extend(props);
        self
    }

    /// Returns the command with the name, message and properties set so far.
    #[must_use]
    pub fn build(self) -> Command {
        let Self {
            name,
            message,
            props,
        } = self;
        Command {
            name,
            message,
            props,
        }
    }
}

/// A workflow command, displayed as `::name key=value,...::message` for the runner to read.
///
/// Displaying escapes the message and the property values, and leaves out properties whose value
/// is empty.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Command {
    name: String,
    message: String,
    props: HashMap<String, String>,
}

impl Command {
    /// Creates a command from its name, raw message and raw property values.
    ///
    /// Displaying escapes the message and the property values, but not the name or property keys.
    #[must_use]
    pub fn new(name: String, message: String, props: HashMap<String, String>) -> Self {
        Self {
            name,
            message,
            props,
        }
    }
}

impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const CMD_STRING: &str = "::";
        write!(f, "{}{}", CMD_STRING, self.name)?;
        let mut props = self.props.iter().filter(|(_, value)| !value.is_empty());
        if let Some((key, value)) = props.next() {
            write!(f, " {key}={}", utils::escape_property(value))?;
        }
        for (key, value) in props {
            write!(f, ",{key}={}", utils::escape_property(value))?;
        }
        write!(f, "{}{}", CMD_STRING, utils::escape_data(&self.message))
    }
}

/// Writes a workflow command to stdout, where the runner reads it.
pub fn issue(cmd: &Command) {
    println!("{cmd}");
}

/// A key or value that cannot be written as a file command.
#[derive(thiserror::Error, Debug)]
pub enum ValueError {
    /// The key or value contains the delimiter generated for this message.
    #[error("should not contain delimiter `{delimiter}`")]
    ContainsDelimiter {
        /// The delimiter generated for this message.
        delimiter: String,
    },
}

/// Failure to issue a file command.
#[derive(thiserror::Error, Debug)]
pub enum FileCommandError {
    /// The environment names no file for this command.
    #[error("missing env variable for file command {cmd}")]
    Missing {
        /// The file command, such as `ENV` or `PATH`.
        cmd: String,
    },
    /// Appending to the command file failed, for example because it does not exist.
    #[error("failed to append to file command file {}", .path.display())]
    Io {
        /// The command file.
        path: PathBuf,
        /// Why appending failed.
        #[source]
        source: std::io::Error,
    },

    /// The message cannot be written as a file command.
    #[error(transparent)]
    Value(#[from] ValueError),
}

/// Failure to issue a workflow command.
#[derive(thiserror::Error, Debug)]
pub enum CommandError {
    /// Issuing the file command failed.
    #[error(transparent)]
    File(#[from] FileCommandError),

    /// The key or value cannot be written as a file command.
    #[error(transparent)]
    Value(#[from] ValueError),
}

/// Appends `message` to the file of a file command, such as `ENV` or `PATH`.
///
/// The file is the one the `GITHUB_*` variable for `command` names in `env`.
///
/// # Errors
/// When `env` names no file for the command, or appending to it fails.
pub fn issue_file_command(
    env: &impl env::Read,
    command: impl AsRef<str>,
    message: impl AsRef<str>,
) -> Result<(), FileCommandError> {
    let command = command.as_ref();
    let path = file_command_path(env, format!("GITHUB_{command}")).ok_or_else(|| {
        FileCommandError::Missing {
            cmd: command.to_string(),
        }
    })?;
    append_line(path, message.as_ref())
}

/// Returns the file `env` names in `var`, treating an empty value as no file, as the runner does.
fn file_command_path(env: &impl env::Read, var: impl AsRef<std::ffi::OsStr>) -> Option<PathBuf> {
    env.get(var).and_then(utils::not_empty).map(PathBuf::from)
}

/// Appends `line` and the platform line ending to the existing file at `path`.
fn append_line(path: PathBuf, line: &str) -> Result<(), FileCommandError> {
    use std::io::Write;
    // Write the record and its line ending from one buffer, so another append can only land
    // between them if the OS accepts the record in parts.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut file| file.write_all(format!("{line}{EOL}").as_bytes()))
        .map_err(|source| FileCommandError::Io { path, source })
}

/// Failure to add a directory to `PATH`.
#[derive(thiserror::Error, Debug)]
pub enum AddPathError {
    /// Persisting the directory for later steps failed.
    #[error(transparent)]
    File(#[from] FileCommandError),

    /// The directory cannot be joined into `PATH`, for example because it contains the path
    /// separator.
    #[error(transparent)]
    Join(#[from] std::env::JoinPathsError),
}

/// Prepends a directory to `PATH` for the later steps of the job.
///
/// The directory is appended to the file `GITHUB_PATH` names in `env`, or issued as the legacy
/// `add-path` command when the runner provides no such file.
/// The `PATH` of the current process stays unchanged, so run a tool from the directory by its full
/// path.
///
/// # Errors
/// If [`std::env::join_paths`] rejects the directory, such as one containing `:` on Unix or `"` on
/// Windows, or appending to the file fails.
pub fn add_path(env: &impl env::Read, path: impl AsRef<Path>) -> Result<(), AddPathError> {
    let path = path.as_ref();
    // Rejects a directory that later steps would split into several `PATH` entries, as far as
    // the platform's `join_paths` detects it.
    std::env::join_paths([path])?;

    let path = path.to_string_lossy();
    if let Some(file) = file_command_path(env, "GITHUB_PATH") {
        append_line(file, &path)?;
    } else {
        issue(&CommandBuilder::new("add-path", path).build());
    }
    Ok(())
}

// pub fn issue_command(
//     command: impl AsRef<str>,
//     message: impl std::fmt::Display,
//     props: HashMap<String, String>,
// ) {
//     let cmd= Command::new(command.as_ref(), message.to_string(), props);
//     issue();
// }

/// The title of an annotation and the source range it points at.
#[derive(Default, Debug, Hash, PartialEq, Eq)]
pub struct AnnotationProperties {
    /// Title of the annotation.
    pub title: Option<String>,
    /// Path of the annotated file.
    pub file: Option<String>,
    /// First line of the annotated range, starting at 1.
    pub start_line: Option<usize>,
    /// Last line of the annotated range.
    pub end_line: Option<usize>,
    /// First column of the annotated range, starting at 1.
    pub start_column: Option<usize>,
    /// Last column of the annotated range.
    pub end_column: Option<usize>,
}

impl<H> From<AnnotationProperties> for HashMap<String, String, H>
where
    H: std::hash::BuildHasher + Default,
{
    fn from(props: AnnotationProperties) -> Self {
        [
            ("title".to_string(), props.title),
            ("file".to_string(), props.file),
            (
                "line".to_string(),
                props.start_line.map(|line| line.to_string()),
            ),
            (
                "endLine".to_string(),
                props.end_line.map(|line| line.to_string()),
            ),
            (
                "col".to_string(),
                props.start_column.map(|col| col.to_string()),
            ),
            (
                "endColumn".to_string(),
                props.end_column.map(|col| col.to_string()),
            ),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect()
    }
}

/// Issues an annotation at `level`, optionally pointing at a source range.
///
/// A [`LogLevel::Debug`] message is a log line rather than an annotation, so the runner ignores
/// its properties.
pub fn issue_level(
    level: LogLevel,
    message: impl Into<String>,
    props: Option<AnnotationProperties>,
) {
    let props = props.unwrap_or_default();
    issue(
        &CommandBuilder::new(level.to_string(), message)
            .properties(props.into())
            .build(),
    );
}

// /// Writes debug message to user log.
// pub fn debug(message: impl std::fmt::Display) {
//     issue_command("debug", message, HashMap::new())
// }

// /// Adds an error issue.
// pub fn error(message: impl ToString, props: AnnotationProperties) {
//     issue_level(LogLevel::Error, message, props);
// }

/// Writes a debug message, shown only when step debug logging is enabled.
///
/// Takes the same arguments as [`format!`].
#[macro_export]
macro_rules! debug {
        ($($arg:tt)*) => {{
            $crate::issue_level(
                $crate::LogLevel::Debug,
                format!($($arg)*),
                None,
            );
        }};
    }

/// Issues a warning annotation.
///
/// Takes the same arguments as [`format!`].
#[macro_export]
macro_rules! warning {
    ($($arg:tt)*) => {{
        $crate::issue_level(
            $crate::LogLevel::Warning,
            format!($($arg)*),
            None,
        );
    }};
}

/// Issues an error annotation.
///
/// Takes the same arguments as [`format!`].
#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => {{
        $crate::issue_level(
            $crate::LogLevel::Error,
            format!($($arg)*),
            None,
        );
    }};
}

/// Issues a notice annotation.
///
/// Takes the same arguments as [`format!`].
#[macro_export]
macro_rules! notice {
    ($($arg:tt)*) => {{
        $crate::issue_level(
            $crate::LogLevel::Notice,
            format!($($arg)*),
            None,
        );
    }};
}

/// Writes a line to the log.
///
/// Takes the same arguments as [`println!`].
#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { println!($($arg)*); };
}

// /// Adds a warning issue.
// pub fn issue_warning(message: impl ToString, props: AnnotationProperties) {
//     issue_level(LogLevel::Warning, message, props);
// }
//
// /// Adds a notice issue
// pub fn notice(message: impl std::fmt::Display, props: AnnotationProperties) {
//     issue_level(LogLevel::Notice, message, props);
// }

/// Begin an output group.
///
/// Output until the next `group_end` will be foldable in this group.
pub fn start_group(name: impl Into<String>) {
    issue(&CommandBuilder::new("group", name).build());
}

/// End an output group.
pub fn end_group() {
    issue(&CommandBuilder::new("endgroup", "").build());
}

/// Saves state for current action, the state can only be retrieved by this action's post job execution.
///
/// # Errors
/// If the file command fails.
pub fn save_state(
    env: &impl env::Read,
    name: impl AsRef<str>,
    value: impl Into<String>,
) -> Result<(), CommandError> {
    if let Some(path) = file_command_path(env, "GITHUB_STATE") {
        let message = prepare_kv_message(name.as_ref(), &value.into())?;
        append_line(path, &message)?;
        return Ok(());
    }

    issue(
        &CommandBuilder::new("save-state", value)
            .property("name", name.as_ref())
            .build(),
    );
    Ok(())
}

/// Gets the value of a state set by this action's main execution, which the runner passes in `env`.
///
/// Returns `None` when the state is not set or not valid Unicode.
#[must_use]
pub fn get_state(env: &impl env::Read, name: impl AsRef<str>) -> Option<String> {
    env.get(format!("STATE_{}", name.as_ref()))
        .and_then(|value| value.into_string().ok())
}

/// Wrap an asynchronous function call in a group.
///
/// Returns the same type as the function itself.
pub async fn group<T>(name: impl Into<String>, fut: impl std::future::Future<Output = T>) -> T {
    start_group(name);
    let res: T = fut.await;

    end_group();
    res
}

#[cfg(test)]
mod tests {
    use super::{CommandBuilder, CommandError, EOL, FileCommandError};
    use crate::env::EnvMap;
    use crate::test_support::TempFile;
    use indoc::{formatdoc, indoc};
    use similar_asserts::assert_eq as sim_assert_eq;

    #[test]
    fn export_var_appends_to_the_env_file() {
        let file = TempFile::new("");
        let env = EnvMap::from_iter([("GITHUB_ENV", file.path())]);
        super::export_var(&env, "NAME", "value").expect("export variable");

        // A heredoc record: `NAME<<delimiter`, the value, then the delimiter on its own line.
        let contents = file.contents();
        assert!(contents.ends_with('\n'), "{contents:?}");
        let mut lines = contents.lines();
        let delimiter = lines
            .next()
            .and_then(|line| line.strip_prefix("NAME<<"))
            .expect("record header");
        sim_assert_eq!(lines.next(), Some("value"));
        sim_assert_eq!(lines.next(), Some(delimiter));
        sim_assert_eq!(lines.next(), None);
    }

    #[test]
    fn set_output_keeps_a_trailing_carriage_return() {
        // The record ends with the platform line ending after the value's own `\r`, so the
        // runner on Windows does not take the `\r` for part of the record separator.
        let file = TempFile::new("");
        let env = EnvMap::from_iter([("GITHUB_OUTPUT", file.path())]);
        super::set_output(&env, "progress", "50%\r").expect("set output");
        assert!(file.contents().contains(&format!("50%\r{EOL}")));
    }

    #[test]
    fn set_output_treats_an_empty_variable_as_no_file() {
        // An empty `GITHUB_OUTPUT` selects the legacy command rather than opening an empty path.
        let env = EnvMap::from_iter([("GITHUB_OUTPUT", "")]);
        super::set_output(&env, "name", "value").expect("set output");
    }

    #[test]
    fn set_output_names_a_missing_file() {
        let path = std::env::temp_dir().join(format!("action-core-{}", uuid::Uuid::new_v4()));
        let env = EnvMap::from_iter([("GITHUB_OUTPUT", &path)]);
        let result = super::set_output(&env, "name", "value");
        assert!(
            matches!(
                &result,
                Err(CommandError::File(FileCommandError::Io { path: err_path, .. }))
                    if *err_path == path
            ),
            "{result:?}"
        );
    }

    #[test]
    fn set_output_appends_to_the_output_file() {
        let file = TempFile::new("");
        let env = EnvMap::from_iter([("GITHUB_OUTPUT", file.path())]);
        let value = indoc! {"
            sha256:abc
            second line"};
        super::set_output(&env, "digest", value).expect("set output");

        // A heredoc record keeps a multiline value intact.
        let contents = file.contents();
        assert!(contents.ends_with('\n'), "{contents:?}");
        let mut lines = contents.lines();
        let delimiter = lines
            .next()
            .and_then(|line| line.strip_prefix("digest<<"))
            .expect("record header");
        sim_assert_eq!(lines.next(), Some("sha256:abc"));
        sim_assert_eq!(lines.next(), Some("second line"));
        sim_assert_eq!(lines.next(), Some(delimiter));
        sim_assert_eq!(lines.next(), None);
    }

    /// Run in a process of its own by [`set_secret_starts_a_line`], which reads its stdout.
    #[test]
    #[ignore = "only writes the output another test checks"]
    fn set_secret_after_an_unfinished_line() {
        print!("fetching the token... ");
        super::set_secret("example-secret");
    }

    #[test]
    fn set_secret_starts_a_line() {
        let test = "tests::set_secret_after_an_unfinished_line";
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([test, "--exact", "--ignored", "--nocapture"])
            .output()
            .expect("run the test binary");
        let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");

        // The runner registers the mask, and keeps the secret out of the log, only for a command
        // at the start of a line.
        let commands: Vec<&str> = stdout
            .lines()
            .filter(|line| line.contains("example-secret"))
            .collect();
        sim_assert_eq!(commands, ["::add-mask::example-secret"]);
    }

    #[test]
    fn add_path_appends_to_the_path_file() {
        // An earlier call in the same step may already have added an entry, which must survive.
        let file = TempFile::new("/opt/earlier/bin\n");
        let env = EnvMap::from_iter([("GITHUB_PATH", file.path())]);
        super::add_path(&env, "/opt/tool/bin").expect("add path");
        sim_assert_eq!(
            file.contents(),
            formatdoc! {"
                /opt/earlier/bin
                /opt/tool/bin{EOL}"}
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_path_rejects_the_path_separator() {
        let file = TempFile::new("");
        let env = EnvMap::from_iter([("GITHUB_PATH", file.path())]);
        let result = super::add_path(&env, "/opt/a:/opt/b");
        assert!(matches!(result, Err(super::AddPathError::Join(_))));
        sim_assert_eq!(file.contents(), "");
    }

    #[test]
    fn reads_state_and_debug_mode_from_the_environment() {
        let env = EnvMap::from_iter([("STATE_pid", "42"), ("RUNNER_DEBUG", "1")]);
        sim_assert_eq!(super::get_state(&env, "pid"), Some("42".to_string()));
        assert!(super::is_debug(&env));

        let env = EnvMap::default();
        sim_assert_eq!(super::get_state(&env, "pid"), None);
        assert!(!super::is_debug(&env));
    }

    #[test]
    fn issue_file_command_needs_a_file() {
        let env = EnvMap::default();
        let result = super::issue_file_command(&env, "OUTPUT", "name=value");
        assert!(matches!(
            result,
            Err(super::FileCommandError::Missing { cmd }) if cmd == "OUTPUT"
        ));
    }

    #[test]
    fn command_without_properties() {
        let cmd = CommandBuilder::new("endgroup", "").build();
        sim_assert_eq!(cmd.to_string(), "::endgroup::");
    }

    #[test]
    fn command_skips_empty_properties() {
        // Empty values must not leave separators behind, wherever the map places them.
        let cmd = CommandBuilder::new("notice", "message")
            .property("title", "")
            .property("file", "src/lib.rs")
            .property("line", "")
            .property("col", "3")
            .build();
        let displayed = cmd.to_string();
        assert!(
            displayed == "::notice file=src/lib.rs,col=3::message"
                || displayed == "::notice col=3,file=src/lib.rs::message",
            "{displayed}"
        );

        let cmd = CommandBuilder::new("notice", "message")
            .property("title", "")
            .build();
        sim_assert_eq!(cmd.to_string(), "::notice::message");
    }

    #[test]
    fn command_escapes_message_and_properties() {
        // A newline in the message would otherwise end the command early.
        let message = indoc! {"
            100% failed
            see log"};
        let cmd = CommandBuilder::new("error", message)
            .property("title", "a,b: c")
            .build();
        sim_assert_eq!(
            cmd.to_string(),
            "::error title=a%2Cb%3A c::100%25 failed%0Asee log"
        );
    }
}
