//! Parsing a pattern line and matching it against paths, as `@actions/glob` does with minimatch.
//!
//! A pattern is an absolute root followed by segments, one per path component.
//! A segment is a literal name, a glob for one name, or `**`, which matches any number of names.

use crate::platform::{self, IGNORE_CASE, SEPARATOR};
use action_core::{env, utils::not_empty};
use std::path::PathBuf;

/// Why a pattern cannot be parsed.
#[derive(Debug, thiserror::Error)]
pub enum PatternError {
    /// The pattern is empty after its `!` negations.
    #[error("pattern {pattern:?} is empty")]
    Empty {
        /// The pattern line, trimmed.
        pattern: String,
    },
    /// A segment of the pattern is `.` or `..`, other than a leading `.`.
    #[error("invalid pattern {pattern:?}: relative pathing '.' and '..' is not allowed")]
    RelativePathing {
        /// The pattern line, trimmed.
        pattern: String,
    },
    /// The root of the pattern, such as the share of a UNC path, contains a glob.
    #[error("invalid pattern {pattern:?}: root segment must not contain globs")]
    GlobInRoot {
        /// The pattern line, trimmed.
        pattern: String,
    },
    /// The pattern starts with `~`, but the environment names no home directory.
    #[error("unable to determine the home directory for pattern {pattern:?}")]
    HomeUnset {
        /// The pattern line, trimmed.
        pattern: String,
    },
    /// The pattern is rooted at a home or working directory that is not an absolute path.
    #[error("expected {directory:?} to be an absolute path")]
    NotAbsolute {
        /// The home or working directory.
        directory: PathBuf,
    },
    /// The pattern is relative, and the working directory cannot be read.
    #[error("failed to read the working directory")]
    WorkingDirectory(#[source] std::io::Error),
}

/// An absolute path split into its root and the text after it.
pub(crate) struct Rooted<'a> {
    pub(crate) root: &'a str,
    pub(crate) rest: &'a str,
}

/// A pattern split into the absolute directory it is rooted at and the glob below it.
pub(crate) struct Anchored<'a> {
    pub(crate) directory: String,
    pub(crate) rest: &'a str,
}

/// The kinds of item a path matches as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MatchKind {
    pub(crate) directory: bool,
    pub(crate) file: bool,
}

impl MatchKind {
    const DIRECTORY: Self = Self {
        directory: true,
        file: false,
    };
    const ALL: Self = Self {
        directory: true,
        file: true,
    };

    pub(crate) fn any(self) -> bool {
        self.directory || self.file
    }

    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            directory: self.directory || other.directory,
            file: self.file || other.file,
        }
    }

    pub(crate) fn difference(self, other: Self) -> Self {
        Self {
            directory: self.directory && !other.directory,
            file: self.file && !other.file,
        }
    }
}

/// An absolute path, split as patterns are, to match it.
pub(crate) struct ItemPath<'a> {
    root: &'a str,
    names: Vec<&'a str>,
}

impl<'a> ItemPath<'a> {
    /// Splits an absolute path, or returns `None` for a relative one.
    pub(crate) fn parse(path: &'a str) -> Option<Self> {
        let Rooted { root, rest } = platform::split_absolute(path)?;
        let names = rest
            .split(SEPARATOR)
            .filter(|name| !name.is_empty())
            .collect();
        Some(Self { root, names })
    }
}

/// One pattern line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pattern {
    /// Whether matches are removed from the result instead of added.
    pub(crate) negate: bool,
    root: String,
    segments: Vec<Segment>,
    /// Whether the pattern ends with a separator, so it matches only directories.
    trailing_separator: bool,
    /// Whether the pattern is the `/**` added for implicit descendants, which matches only
    /// below the directory, not the directory itself.
    implicit: bool,
}

impl Pattern {
    /// Parses one pattern line that is neither empty nor a comment.
    ///
    /// A relative pattern is rooted at the working directory, and a leading `~` at the home
    /// directory `env` names.
    pub(crate) fn parse(line: &str, env: &impl env::Read) -> Result<Self, PatternError> {
        let line = line.trim();
        let mut text = line;
        let mut negate = false;
        while let Some(rest) = text.strip_prefix('!') {
            negate = !negate;
            text = rest.trim();
        }
        if text.is_empty() {
            return Err(PatternError::Empty {
                pattern: line.to_owned(),
            });
        }

        let text = platform::normalize_separators(text);
        let trailing_separator = text.ends_with(SEPARATOR);
        let Anchored { directory, rest } = anchor(&text, line, env)?;

        // Names of the directory the pattern is rooted at, matched literally
        let directory = platform::normalize_separators(&directory);
        let Some(Rooted {
            root,
            rest: directory_rest,
        }) = platform::split_absolute(&directory)
        else {
            return Err(PatternError::NotAbsolute {
                directory: PathBuf::from(directory),
            });
        };
        let mut segments: Vec<Segment> = directory_rest
            .split(SEPARATOR)
            .filter(|name| !name.is_empty())
            .map(|name| Segment::Literal(name.to_owned()))
            .collect();

        // Segments of the pattern below that directory
        for text in rest.split(SEPARATOR).filter(|text| !text.is_empty()) {
            let segment = Segment::parse(text);
            if matches!(&segment, Segment::Literal(name) if name == "." || name == "..") {
                return Err(PatternError::RelativePathing {
                    pattern: line.to_owned(),
                });
            }
            segments.push(segment);
        }

        Ok(Self {
            negate,
            root: root.to_owned(),
            segments,
            trailing_separator,
            implicit: false,
        })
    }

    /// Returns the pattern for the descendants of what this pattern matches, unless it already
    /// ends with `**`.
    pub(crate) fn implicit_descendants(&self) -> Option<Self> {
        let ends_in_globstar = matches!(self.segments.last(), Some(Segment::Globstar));
        (self.trailing_separator || !ends_in_globstar).then(|| {
            let mut segments = self.segments.clone();
            segments.push(Segment::Globstar);
            Self {
                negate: self.negate,
                root: self.root.clone(),
                segments,
                trailing_separator: false,
                implicit: true,
            }
        })
    }

    /// Returns the directory to search: the root and the literal segments before the first glob.
    pub(crate) fn search_path(&self) -> PathBuf {
        let mut path = PathBuf::from(&self.root);
        for segment in &self.segments {
            let Segment::Literal(name) = segment else {
                break;
            };
            path.push(name);
        }
        path
    }

    /// Returns the kinds of item `item` matches this pattern as.
    pub(crate) fn matches(&self, item: &ItemPath<'_>) -> MatchKind {
        // A trailing `**` matches the directory before it too, as minimatch does once the
        // official globber appends a separator to the path, but not in an implicit pattern.
        let trailing_globstar_minimum = usize::from(self.implicit);
        let matched = eq_text(&self.root, item.root)
            && match_segments(&self.segments, &item.names, trailing_globstar_minimum);
        match (matched, self.trailing_separator) {
            (false, _) => MatchKind::default(),
            (true, true) => MatchKind::DIRECTORY,
            (true, false) => MatchKind::ALL,
        }
    }

    /// Returns whether the descendants of `item` may match this pattern.
    pub(crate) fn partial_match(&self, item: &ItemPath<'_>) -> bool {
        if !eq_text(&self.root, item.root) {
            return false;
        }
        for (segment, name) in self.segments.iter().zip(&item.names) {
            match segment {
                Segment::Globstar => return true,
                segment if !segment.matches(name) => return false,
                _ => {}
            }
        }
        item.names.len() <= self.segments.len()
    }
}

/// Anchors a normalized pattern at the home directory, the working directory or its own root.
fn anchor<'a>(
    text: &'a str,
    line: &str,
    env: &impl env::Read,
) -> Result<Anchored<'a>, PatternError> {
    // Home directory
    if let Some(rest) = strip_leading_segment(text, "~") {
        let home = env
            .get(platform::HOME_VARIABLE)
            .and_then(not_empty)
            .ok_or_else(|| PatternError::HomeUnset {
                pattern: line.to_owned(),
            })?;
        return Ok(Anchored {
            directory: home.to_string_lossy().into_owned(),
            rest,
        });
    }

    // Working directory
    if let Some(rest) = strip_leading_segment(text, ".") {
        return Ok(Anchored {
            directory: working_directory()?,
            rest,
        });
    }

    // Absolute
    if let Some(Rooted { root, rest }) = platform::split_absolute(text) {
        if root.contains(['*', '?', '[']) {
            return Err(PatternError::GlobInRoot {
                pattern: line.to_owned(),
            });
        }
        return Ok(Anchored {
            directory: root.to_owned(),
            rest,
        });
    }

    // Relative to the working directory or to its drive
    let working_directory = working_directory()?;
    Ok(
        match platform::anchor_drive_relative(text, &working_directory) {
            Some(anchored) => anchored,
            None => Anchored {
                directory: working_directory,
                rest: text,
            },
        },
    )
}

/// Returns the text after a leading `segment`, or `None` if the text does not start with it.
fn strip_leading_segment<'a>(text: &'a str, segment: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(segment)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix(SEPARATOR)
    }
}

fn working_directory() -> Result<String, PatternError> {
    let directory = std::env::current_dir().map_err(PatternError::WorkingDirectory)?;
    Ok(directory.to_string_lossy().into_owned())
}

/// Returns whether `segments` match all of `names`.
///
/// A `**` matches any number of names, but a trailing one at least `trailing_globstar_minimum`.
fn match_segments(segments: &[Segment], names: &[&str], trailing_globstar_minimum: usize) -> bool {
    let Some((segment, segments_rest)) = segments.split_first() else {
        return names.is_empty();
    };
    if let Segment::Globstar = segment {
        if segments_rest.is_empty() {
            return names.len() >= trailing_globstar_minimum;
        }
        return (0..=names.len()).any(|skipped| {
            names.get(skipped..).is_some_and(|names_rest| {
                match_segments(segments_rest, names_rest, trailing_globstar_minimum)
            })
        });
    }
    let Some((name, names_rest)) = names.split_first() else {
        return false;
    };
    segment.matches(name) && match_segments(segments_rest, names_rest, trailing_globstar_minimum)
}

/// One path component of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// A name without globs, after escapes are resolved.
    Literal(String),
    /// A name with globs.
    Glob(Vec<Token>),
    /// `**`, which matches any number of names.
    Globstar,
}

impl Segment {
    /// Parses one segment as minimatch does with the options of `@actions/glob`: without braces,
    /// extended globs or comments, and with `*` matching a leading `.`.
    ///
    /// A `\` escapes the next character.
    /// On Windows, `\` separates segments, so no segment contains one.
    fn parse(text: &str) -> Self {
        if text == "**" {
            return Self::Globstar;
        }
        let chars: Vec<char> = text.chars().collect();
        let mut tokens = Vec::new();
        let mut index = 0;
        while let Some(&c) = chars.get(index) {
            index += 1;
            let token = match c {
                '\\' => match chars.get(index) {
                    Some(&escaped) => {
                        index += 1;
                        Token::Char(escaped)
                    }
                    None => Token::Char('\\'),
                },
                '*' if tokens.last() == Some(&Token::AnyString) => continue,
                '*' => Token::AnyString,
                '?' => Token::AnyChar,
                '[' => match parse_class(&chars, index) {
                    Some(ParsedClass { class, end }) => {
                        index = end;
                        class.into_token()
                    }
                    None => Token::Char('['),
                },
                c => Token::Char(c),
            };
            tokens.push(token);
        }

        let literal: Option<String> = tokens
            .iter()
            .map(|token| match token {
                Token::Char(c) => Some(*c),
                _ => None,
            })
            .collect();
        match literal {
            Some(name) => Self::Literal(name),
            None => Self::Glob(tokens),
        }
    }

    /// Returns whether a name matches this segment, which must not be `**`.
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Literal(literal) => eq_text(literal, name),
            Self::Glob(tokens) => {
                let name: Vec<char> = name.chars().collect();
                match_tokens(tokens, &name)
            }
            Self::Globstar => true,
        }
    }
}

/// One element of a glob segment.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Char(char),
    /// `?`
    AnyChar,
    /// `*`
    AnyString,
    /// `[...]`
    Class(Class),
}

impl Token {
    /// Returns whether `c` matches this token, which must not be `*`.
    fn matches(&self, c: char) -> bool {
        match self {
            Self::Char(expected) => fold(*expected) == fold(c),
            Self::AnyChar | Self::AnyString => true,
            Self::Class(class) => class.matches(c),
        }
    }
}

/// Returns whether all of `name` matches `tokens`.
///
/// Each `*` backtracks to the latest one, which suffices because `*` is the only token that
/// matches more than one character.
fn match_tokens(tokens: &[Token], name: &[char]) -> bool {
    struct Backtrack {
        token_index: usize,
        name_index: usize,
    }

    let mut token_index = 0;
    let mut name_index = 0;
    let mut backtrack: Option<Backtrack> = None;
    while let Some(&c) = name.get(name_index) {
        match tokens.get(token_index) {
            Some(Token::AnyString) => {
                token_index += 1;
                backtrack = Some(Backtrack {
                    token_index,
                    name_index,
                });
            }
            Some(token) if token.matches(c) => {
                token_index += 1;
                name_index += 1;
            }
            _ => {
                // Let the latest `*` take one more character
                let Some(backtrack) = backtrack.as_mut() else {
                    return false;
                };
                backtrack.name_index += 1;
                token_index = backtrack.token_index;
                name_index = backtrack.name_index;
            }
        }
    }
    tokens
        .get(token_index..)
        .is_some_and(|rest| rest.iter().all(|token| *token == Token::AnyString))
}

/// A bracket expression, such as `[a-z]` or `[!0-9]`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Class {
    negated: bool,
    /// The members, which minimatch leaves empty for an expression that matches nothing, such as
    /// `[z-a]`, even when it is negated.
    members: Vec<ClassMember>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassMember {
    Char(char),
    Range { first: char, last: char },
}

impl ClassMember {
    fn contains(self, c: char) -> bool {
        match self {
            Self::Char(member) => member == c,
            Self::Range { first, last } => (first..=last).contains(&c),
        }
    }
}

impl Class {
    fn matches(&self, c: char) -> bool {
        let contains = |member: &ClassMember| {
            member.contains(c)
                || IGNORE_CASE && (member.contains(fold(c)) || member.contains(lowercase(c)))
        };
        !self.members.is_empty() && self.members.iter().any(contains) != self.negated
    }

    /// Returns the token for this class, a literal character for a class of one, such as `[*]`.
    fn into_token(self) -> Token {
        match self.members.as_slice() {
            [ClassMember::Char(c)] if !self.negated => Token::Char(*c),
            _ => Token::Class(self),
        }
    }
}

struct ParsedClass {
    class: Class,
    /// The index after the closing `]`.
    end: usize,
}

/// Parses the bracket expression whose `[` precedes `start`, as minimatch does, or returns `None`
/// when it is not closed, so the `[` is literal.
///
/// A leading `!` or `^` negates the expression, a `]` right after it is a member, and a `\` escapes
/// the next character.
/// POSIX classes such as `[:alpha:]` are not supported.
fn parse_class(chars: &[char], start: usize) -> Option<ParsedClass> {
    let mut index = start;
    let mut negated = false;
    let mut members = Vec::new();
    let mut saw_member = false;
    let mut escaping = false;
    let mut range_first: Option<char> = None;
    while let Some(&c) = chars.get(index) {
        if (c == '!' || c == '^') && index == start {
            negated = true;
            index += 1;
            continue;
        }
        if c == ']' && saw_member && !escaping {
            return Some(ParsedClass {
                class: Class { negated, members },
                end: index + 1,
            });
        }
        saw_member = true;
        if c == '\\' && !escaping {
            escaping = true;
            index += 1;
            continue;
        }
        escaping = false;

        // End of a range, which minimatch drops when it is reversed
        if let Some(first) = range_first.take() {
            if c >= first {
                members.push(ClassMember::Range { first, last: c });
            }
            index += 1;
            continue;
        }

        // Start of a range, unless the `-` is the last member
        let next = chars.get(index + 1);
        let after_next = chars.get(index + 2);
        if next == Some(&'-') && after_next == Some(&']') {
            members.push(ClassMember::Char(c));
            members.push(ClassMember::Char('-'));
            index += 2;
        } else if next == Some(&'-') {
            range_first = Some(c);
            index += 2;
        } else {
            members.push(ClassMember::Char(c));
            index += 1;
        }
    }
    None
}

/// Returns whether two names are equal, without regard to case where the platform ignores it.
fn eq_text(left: &str, right: &str) -> bool {
    left.chars().map(fold).eq(right.chars().map(fold))
}

/// Folds the case of `text` where the platform ignores case, to compare it.
pub(crate) fn fold_case(text: &str) -> String {
    text.chars().map(fold).collect()
}

/// Folds the case of `c` where the platform ignores case, as a JavaScript regular expression with
/// the `i` flag does: to its upper case, unless that is several characters, or ASCII for a
/// non-ASCII character.
fn fold(c: char) -> char {
    if !IGNORE_CASE {
        return c;
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) if upper.is_ascii() == c.is_ascii() => upper,
        _ => c,
    }
}

/// Returns the lower case of `c` where it is a single character.
fn lowercase(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::{ItemPath, MatchKind, Pattern, PatternError};
    use crate::platform::{self, IGNORE_CASE};
    use action_core::env::EnvMap;
    use std::path::PathBuf;

    /// The root of the absolute paths in these tests.
    const ROOT: &str = if cfg!(windows) { r"C:\" } else { "/" };

    fn parse(pattern: &str) -> Pattern {
        Pattern::parse(&format!("{ROOT}{pattern}"), &EnvMap::default()).expect("valid pattern")
    }

    fn kind(pattern: &Pattern, path: &str) -> MatchKind {
        let path = platform::normalize_separators(&format!("{ROOT}{path}"));
        pattern.matches(&ItemPath::parse(&path).expect("absolute path"))
    }

    fn matches(pattern: &str, path: &str) -> bool {
        kind(&parse(pattern), path).any()
    }

    fn partial_match(pattern: &str, path: &str) -> bool {
        let path = platform::normalize_separators(&format!("{ROOT}{path}"));
        parse(pattern).partial_match(&ItemPath::parse(&path).expect("absolute path"))
    }

    fn search_path(pattern: &str) -> PathBuf {
        parse(pattern).search_path()
    }

    fn absolute(path: &str) -> PathBuf {
        PathBuf::from(platform::normalize_separators(&format!("{ROOT}{path}")))
    }

    #[test]
    fn star_matches_any_characters_within_one_name() {
        assert!(matches("src/*.rs", "src/lib.rs"));
        assert!(matches("src/*.rs", "src/.rs"));
        assert!(matches("src/*", "src/.hidden"));
        assert!(matches("src/a*b*c", "src/abbbc"));
        assert!(matches("src/a**c", "src/abc"));

        // A star stops at the separator
        assert!(!matches("src/*.rs", "src/nested/lib.rs"));
        assert!(!matches("src/*.rs", "src/lib.rsx"));
    }

    #[test]
    fn question_mark_matches_one_character() {
        assert!(matches("file?.txt", "file1.txt"));
        assert!(!matches("file?.txt", "file.txt"));
        assert!(!matches("file?.txt", "file10.txt"));
    }

    #[test]
    fn brackets_match_one_character_of_a_set() {
        // Members and ranges
        assert!(matches("file[abc].txt", "fileb.txt"));
        assert!(matches("file[a-c].txt", "filec.txt"));
        assert!(!matches("file[a-c].txt", "filed.txt"));

        // Negation with `!` or `^`
        assert!(matches("file[!a-c].txt", "filed.txt"));
        assert!(!matches("file[!a-c].txt", "fileb.txt"));
        assert!(matches("file[^a].txt", "fileb.txt"));

        // A leading `]` and a trailing `-` are members
        assert!(matches("file[]a].txt", "file].txt"));
        assert!(matches("file[a-].txt", "file-.txt"));

        // A reversed range matches nothing, even negated
        assert!(!matches("file[z-a].txt", "filez.txt"));
        assert!(!matches("file[!z-a].txt", "fileb.txt"));

        // An unclosed bracket is literal
        assert!(matches("file[ab.txt", "file[ab.txt"));
    }

    #[test]
    fn globstar_matches_any_number_of_directories() {
        // Between other segments, zero or more names
        assert!(matches("a/**/c", "a/c"));
        assert!(matches("a/**/c", "a/b/c"));
        assert!(matches("a/**/c", "a/b/b/c"));
        assert!(!matches("a/**/c", "a/b/d"));

        // At the end, the directory before it and everything below
        assert!(matches("a/**", "a"));
        assert!(matches("a/**", "a/b/c"));
        assert!(!matches("a/**", "b"));

        // Only as a whole segment
        assert!(!matches("a/b**/c", "a/b/x/c"));
    }

    #[test]
    fn implicit_descendants_match_only_below_the_directory() {
        let implicit = parse("a")
            .implicit_descendants()
            .expect("a literal pattern has implicit descendants");
        assert!(!kind(&implicit, "a").any());
        assert!(kind(&implicit, "a/b").any());
        assert!(kind(&implicit, "a/b/c").any());

        // A pattern ending with `**` already matches its descendants
        assert_eq!(parse("a/**").implicit_descendants(), None);
        assert!(parse("a/**/").implicit_descendants().is_some());
    }

    #[test]
    fn trailing_separator_matches_only_directories() {
        assert_eq!(kind(&parse("a/"), "a"), MatchKind::DIRECTORY);
        assert_eq!(kind(&parse("a"), "a"), MatchKind::ALL);
    }

    #[test]
    fn partial_match_tells_whether_descendants_may_match() {
        // A prefix of the pattern
        assert!(partial_match("a/*/c", "a"));
        assert!(partial_match("a/*/c", "a/b"));
        assert!(partial_match("a/*/c", "a/b/c"));
        assert!(!partial_match("a/*/c", "x"));
        assert!(!partial_match("a/*/c", "a/b/c/d"));

        // Anything below a globstar
        assert!(partial_match("a/**/c", "a/x/y/z"));
        assert!(!partial_match("a/**/c", "b/x"));
    }

    #[cfg(unix)]
    #[test]
    fn backslash_escapes_the_next_character() {
        assert!(matches(r"a/\*", "a/*"));
        assert!(!matches(r"a/\*", "a/b"));
        assert!(matches(r"a/[\]]", "a/]"));
        assert_eq!(search_path(r"a/\*/b"), absolute("a/*/b"));
    }

    #[test]
    fn names_match_without_case_on_windows_only() {
        assert_eq!(matches("src/*.RS", "src/lib.rs"), IGNORE_CASE);
        assert_eq!(matches("SRC/lib.rs", "src/lib.rs"), IGNORE_CASE);
        assert_eq!(matches("src/[A-C].rs", "src/b.rs"), IGNORE_CASE);
        assert_eq!(cfg!(windows), IGNORE_CASE);
    }

    #[test]
    fn search_path_is_the_literal_prefix() {
        assert_eq!(search_path("a/b/*.txt"), absolute("a/b"));
        assert_eq!(search_path("a/**/b"), absolute("a"));
        assert_eq!(search_path("a/b/c"), absolute("a/b/c"));
        assert_eq!(search_path("a/b/"), absolute("a/b"));

        // A bracket of one character is literal
        assert_eq!(search_path("a/[b]/c?"), absolute("a/b"));
        assert_eq!(search_path("*"), absolute(""));
    }

    #[test]
    fn negation_is_toggled_by_each_leading_exclamation_mark() {
        let env = EnvMap::default();
        let negated = |pattern: &str| {
            Pattern::parse(&format!("{pattern}{ROOT}a"), &env)
                .expect("valid pattern")
                .negate
        };
        assert!(negated("!"));
        assert!(negated("! "));
        assert!(!negated("!!"));
        assert!(negated("!!!"));
        assert!(!negated(""));
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        let env = EnvMap::default();
        let parse = |pattern: &str| Pattern::parse(pattern, &env);
        assert!(matches!(parse("!"), Err(PatternError::Empty { .. })));
        assert!(matches!(
            parse("a/../b"),
            Err(PatternError::RelativePathing { .. })
        ));
        assert!(matches!(
            parse("a/./b"),
            Err(PatternError::RelativePathing { .. })
        ));
        assert!(matches!(
            parse(&format!("{ROOT}.")),
            Err(PatternError::RelativePathing { .. })
        ));
    }

    #[test]
    fn tilde_is_the_home_directory_from_the_environment() {
        let home = absolute("home/user");
        let env = EnvMap::from_iter([(platform::HOME_VARIABLE, home.as_os_str())]);
        let pattern = Pattern::parse("~/projects/*", &env).expect("valid pattern");
        assert_eq!(pattern.search_path(), home.join("projects"));
        let pattern = Pattern::parse("~", &env).expect("valid pattern");
        assert_eq!(pattern.search_path(), home);

        // Only a whole leading segment
        let pattern = Pattern::parse(&format!("{ROOT}a/~"), &env).expect("valid pattern");
        assert_eq!(pattern.search_path(), absolute("a/~"));

        // Without a home directory
        assert!(matches!(
            Pattern::parse("~/projects", &EnvMap::default()),
            Err(PatternError::HomeUnset { .. })
        ));
        let env = EnvMap::from_iter([(platform::HOME_VARIABLE, "relative")]);
        assert!(matches!(
            Pattern::parse("~/projects", &env),
            Err(PatternError::NotAbsolute { .. })
        ));
    }

    #[test]
    fn relative_patterns_are_rooted_at_the_working_directory() {
        let cwd = std::env::current_dir().expect("working directory");
        let env = EnvMap::default();
        let search_path = |pattern: &str| {
            Pattern::parse(pattern, &env)
                .expect("valid pattern")
                .search_path()
        };
        assert_eq!(search_path("src/*.rs"), cwd.join("src"));
        assert_eq!(search_path("./src/*.rs"), cwd.join("src"));
        assert_eq!(search_path("."), cwd);
        assert_eq!(search_path("**"), cwd);
    }
}
