//! Reading action inputs from their `INPUT_*` environment variables.

use crate::{env, utils::not_empty};
use std::ffi::{OsStr, OsString};

/// An input as the action manifest declares it.
#[derive(Default, Debug, Clone, PartialEq, Eq, Hash)]
pub struct Input<'a> {
    /// Description of the input.
    pub description: Option<&'a str>,
    /// Warning shown to workflows that still set a deprecated input.
    pub deprecation_message: Option<&'a str>,
    /// Value used when the workflow does not set the input.
    pub default: Option<&'a str>,
    /// Whether the manifest marks the input as required.
    pub required: Option<bool>,
}

/// Returns the environment variable the runner sets for input `name`.
///
/// That is `INPUT_` followed by `name`, with spaces replaced by `_` and letters uppercased.
/// Input names come from the UTF-8 action manifest, so invalid bytes are replaced.
pub fn env_var_name(name: impl AsRef<OsStr>) -> OsString {
    let name: String = name
        .as_ref()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c == ' ' {
                return '_';
            }
            // The runner uppercases with .NET's one-to-one mapping, which keeps a letter such as
            // `ß` whose full uppercase form has several letters.
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(upper), None) => upper,
                _ => c,
            }
        })
        .collect();
    format!("INPUT_{name}").into()
}

/// A type that input values can be parsed into.
pub trait Parse: Sized {
    /// Why a value cannot be parsed.
    type Error: std::error::Error;

    /// Parse input string to type T.
    ///
    /// # Errors
    /// When the string value cannot be parsed as `Self`.
    fn parse(value: OsString) -> Result<Self, Self::Error>;
}

/// An input value that is not valid for the requested type.
#[derive(thiserror::Error, Debug, PartialEq, Eq, Clone)]
pub enum ParseError {
    /// Not one of `true`, `t`, `yes`, `false`, `f` or `no`, compared case-insensitively.
    #[error(r#"invalid boolean value "{0:?}""#)]
    Bool(OsString),
    /// Not a valid unsigned integer.
    #[error(r#"invalid integer value "{value:?}""#)]
    Int {
        /// The rejected value.
        value: OsString,
        /// Why parsing failed.
        #[source]
        source: std::num::ParseIntError,
    },
}

impl Parse for String {
    type Error = std::convert::Infallible;

    fn parse(value: OsString) -> Result<Self, Self::Error> {
        Ok(value.to_string_lossy().to_string())
    }
}

impl Parse for OsString {
    type Error = std::convert::Infallible;

    fn parse(value: OsString) -> Result<Self, Self::Error> {
        Ok(value)
    }
}

impl Parse for bool {
    type Error = ParseError;
    fn parse(value: OsString) -> Result<Self, Self::Error> {
        match value.to_ascii_lowercase().as_os_str().as_encoded_bytes() {
            b"yes" | b"true" | b"t" => Ok(true),
            b"no" | b"false" | b"f" => Ok(false),
            _ => Err(ParseError::Bool(value)),
        }
    }
}

impl Parse for usize {
    type Error = ParseError;
    fn parse(value: OsString) -> Result<Self, Self::Error> {
        value
            .to_string_lossy()
            .to_string()
            .parse()
            .map_err(|source| ParseError::Int { value, source })
    }
}

/// Sets inputs in an environment, mainly to test actions.
pub trait SetInput {
    /// Sets an input.
    fn set_input(&self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>);
}

impl<E> SetInput for E
where
    E: env::Write,
{
    fn set_input(&self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) {
        self.set(env_var_name(name.as_ref()), value);
    }
}

/// Reads input values from an environment.
pub trait GetInput {
    /// Gets the value of an input with surrounding whitespace removed.
    ///
    /// Returns `None` when the input is unset, empty or only whitespace.
    /// A value that is not valid Unicode is returned unchanged, since only Unicode text has
    /// well-defined whitespace.
    fn get_input(&self, name: impl AsRef<OsStr>) -> Option<OsString>;
}

impl<E> GetInput for E
where
    E: env::Read,
{
    fn get_input(&self, name: impl AsRef<OsStr>) -> Option<OsString> {
        let value = self.get(env_var_name(name.as_ref()))?;
        let value = match value.to_str() {
            Some(text) => OsString::from(trim(text)),
            None => value,
        };
        not_empty(value)
    }
}

/// Trims the whitespace JavaScript's `String.prototype.trim` removes, as `@actions/core` does for
/// inputs.
///
/// That is Unicode white space and the byte order mark, but not U+0085, which Rust's
/// [`str::trim`] also removes.
#[must_use]
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

/// A required input that is missing or cannot be parsed.
#[derive(thiserror::Error, Debug, PartialEq, Eq, Clone)]
pub enum RequiredInputError<E> {
    /// The input is unset, empty or only whitespace.
    #[error("input required and not supplied: {}", .name.display())]
    Missing {
        /// The name of the input.
        name: OsString,
    },
    /// The value of the input cannot be parsed.
    #[error("invalid value for input {}", .name.display())]
    Parse {
        /// The name of the input.
        name: OsString,
        /// Why parsing failed.
        #[source]
        source: E,
    },
}

/// Reads and parses input values from an environment.
pub trait ParseInput {
    /// Parse the value of an input.
    ///
    /// Attempts to parse as T if a value is present, other returns `Ok(None)`.
    /// The value is read with [`GetInput::get_input`], so it is trimmed first.
    ///
    /// # Errors
    /// If the variable cannot be parsed.
    fn parse_input<T>(&self, name: impl AsRef<OsStr>) -> Result<Option<T>, <T as Parse>::Error>
    where
        T: Parse;

    /// Parses the value of an input that must be set.
    ///
    /// The value is read with [`GetInput::get_input`], so it is trimmed first.
    ///
    /// # Errors
    /// Returns [`RequiredInputError::Missing`] when the input is unset, empty or only whitespace,
    /// and [`RequiredInputError::Parse`] when its value cannot be parsed as `T`.
    fn parse_required_input<T>(
        &self,
        name: impl AsRef<OsStr>,
    ) -> Result<T, RequiredInputError<<T as Parse>::Error>>
    where
        T: Parse,
    {
        let name = name.as_ref();
        match self.parse_input::<T>(name) {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(RequiredInputError::Missing {
                name: name.to_os_string(),
            }),
            Err(source) => Err(RequiredInputError::Parse {
                name: name.to_os_string(),
                source,
            }),
        }
    }
}

impl<E> ParseInput for E
where
    E: env::Read,
{
    fn parse_input<T>(&self, name: impl AsRef<OsStr>) -> Result<Option<T>, <T as Parse>::Error>
    where
        T: Parse,
    {
        match self.get_input(name) {
            Some(input) => Some(T::parse(input)).transpose(),
            None => Ok(None),
        }
    }
}

/// Gets the lines of a multiline input, each trimmed, leaving out empty lines.
///
/// Returns `None` when the input is unset, empty or only whitespace.
pub fn get_multiline(env: &impl env::Read, name: impl AsRef<OsStr>) -> Option<Vec<String>> {
    let value = env.get_input(name)?;
    let lines = value
        .to_string_lossy()
        .lines()
        .map(trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::{GetInput, ParseError, ParseInput, RequiredInputError, SetInput};
    use crate::env::{EnvMap, Read};
    use similar_asserts::assert_eq as sim_assert_eq;

    #[test]
    fn test_env_name() {
        sim_assert_eq!(super::env_var_name("some-input"), "INPUT_SOME-INPUT");
        sim_assert_eq!(super::env_var_name("some input"), "INPUT_SOME_INPUT");
        sim_assert_eq!(super::env_var_name("café"), "INPUT_CAFÉ");
        sim_assert_eq!(super::env_var_name("straße"), "INPUT_STRAßE");

        // The runner prefixes every name, including one that already starts with `INPUT_`.
        sim_assert_eq!(super::env_var_name("INPUT_token"), "INPUT_INPUT_TOKEN");
    }

    #[test]
    fn test_get_non_empty_input() {
        let env = EnvMap::default();
        env.set_input("some-input", "SET");
        sim_assert_eq!(env.get("INPUT_SOME-INPUT"), Some("SET".into()));
        sim_assert_eq!(env.get_input("some-input"), Some("SET".into()));
    }

    #[test]
    fn test_get_empty_input() {
        let env = EnvMap::default();
        let input_name = "some-input";
        sim_assert_eq!(env.parse_input::<String>(input_name), Ok(None));
        env.set_input(input_name, "");
        sim_assert_eq!(env.parse_input::<String>(input_name), Ok(None));
        // A value of only whitespace is as good as unset.
        env.set_input(input_name, " \n\t");
        sim_assert_eq!(env.parse_input::<String>(input_name), Ok(None));
    }

    #[test]
    fn get_multiline_trims_lines_and_skips_empty_ones() {
        let env = EnvMap::default();
        env.set_input("paths", "  a\n\n  b  \r\n \n");
        sim_assert_eq!(
            super::get_multiline(&env, "paths"),
            Some(vec!["a".to_string(), "b".to_string()])
        );
    }

    #[test]
    fn get_input_trims_whitespace() {
        let env = EnvMap::default();
        env.set_input("some-input", "  a value \n");
        sim_assert_eq!(env.get_input("some-input"), Some("a value".into()));

        // Like JavaScript, a byte order mark is trimmed and U+0085 is kept.
        env.set_input("some-input", "\u{feff}42\u{85}");
        sim_assert_eq!(env.get_input("some-input"), Some("42\u{85}".into()));
    }

    #[cfg(unix)]
    #[test]
    fn get_input_keeps_a_non_unicode_value() {
        use std::os::unix::ffi::OsStringExt as _;
        let value = std::ffi::OsString::from_vec(b" \xff ".to_vec());
        let env = EnvMap::default();
        env.set_input("some-input", &value);
        sim_assert_eq!(env.get_input("some-input"), Some(value));
    }

    #[test]
    fn parse_required_input() {
        let env = EnvMap::default();

        // Missing, then only whitespace
        let missing = Err(RequiredInputError::Missing {
            name: "count".into(),
        });
        sim_assert_eq!(env.parse_required_input::<usize>("count"), missing);
        env.set_input("count", " ");
        sim_assert_eq!(env.parse_required_input::<usize>("count"), missing);

        // Present and valid after trimming
        env.set_input("count", " 3\n");
        sim_assert_eq!(env.parse_required_input::<usize>("count"), Ok(3));

        // Present but invalid, reporting the input name and the parse error as its source
        env.set_input("count", "three");
        let err = env
            .parse_required_input::<usize>("count")
            .expect_err("invalid count");
        sim_assert_eq!(err.to_string(), "invalid value for input count");
        assert!(matches!(
            err,
            RequiredInputError::Parse {
                source: ParseError::Int { .. },
                ..
            }
        ));
    }
}
