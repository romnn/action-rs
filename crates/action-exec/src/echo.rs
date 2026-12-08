//! The command line echoed before a tool runs.

use std::borrow::Cow;
use std::ffi::OsString;
use std::path::Path;

/// Formats the command line as `[command]<tool> <args>`.
///
/// On Windows, the tool and the arguments are quoted as libuv quotes arguments for a process.
/// Elsewhere they are joined as they are, as the toolkit does.
pub(crate) fn command_line(tool: &Path, args: &[OsString]) -> String {
    let mut line = String::from("[command]");
    line.push_str(&quote(&tool.to_string_lossy()));
    for arg in args {
        line.push(' ');
        line.push_str(&quote(&arg.to_string_lossy()));
    }
    line
}

fn quote(arg: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        quote_windows_arg(arg)
    } else {
        Cow::Borrowed(arg)
    }
}

/// Quotes `arg` as libuv does for a Windows command line, which `@actions/exec` ports.
///
/// An argument with a space, tab or `"` is put in quotes.
/// Inside them, a `"` is escaped as `\"`, and the backslashes before a `"` or before the closing
/// quote are doubled.
fn quote_windows_arg(arg: &str) -> Cow<'_, str> {
    if arg.is_empty() {
        return Cow::Borrowed(r#""""#);
    }
    if !arg.contains([' ', '\t', '"']) {
        return Cow::Borrowed(arg);
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;
    for char in arg.chars() {
        match char {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', 2 * backslashes + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(char);
                backslashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', 2 * backslashes));
    quoted.push('"');
    Cow::Owned(quoted)
}

#[cfg(test)]
mod tests {
    use super::{command_line, quote_windows_arg};
    use std::ffi::OsString;
    use std::path::Path;

    #[test]
    fn prefixes_the_command_line() {
        let args = [OsString::from("-c"), OsString::from("echo")];
        let line = command_line(Path::new("sh"), &args);
        assert_eq!(line, "[command]sh -c echo");
    }

    /// The cases the toolkit lists for its port of the libuv quoting.
    #[test]
    fn quotes_windows_args_as_libuv() {
        let cases = [
            ("", r#""""#),
            ("hello", "hello"),
            ("hello world", r#""hello world""#),
            ("tab\there", "\"tab\there\""),
            (r#"hello"world"#, r#""hello\"world""#),
            (r#"hello""world"#, r#""hello\"\"world""#),
            (r"hello\world", r"hello\world"),
            (r"hello\\world", r"hello\\world"),
            (r#"hello\"world"#, r#""hello\\\"world""#),
            (r#"hello\\"world"#, r#""hello\\\\\"world""#),
            (r"hello world\", r#""hello world\\""#),
            (r"hello \world", r#""hello \world""#),
        ];
        for (arg, quoted) in cases {
            assert_eq!(quote_windows_arg(arg), quoted, "quoting {arg:?}");
        }
    }
}
