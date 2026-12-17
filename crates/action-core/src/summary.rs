//! Building and writing a job summary, the Markdown shown on the summary page of a workflow run.
//!
//! [`Summary`] collects HTML and Markdown, and [`Summary::write`] appends it to the file the runner
//! names in [`ENV_VAR`].
//!
//! Text and attribute values are inserted as given, without HTML escaping, so they can carry
//! markup of their own.
//! Escape untrusted text, such as a commit message or an issue title, before adding it.
//!
//! # Examples
//!
//! ```no_run
//! # // Uses `no_run` because writing needs the summary file the runner provides.
//! use action_core::{env::OsEnv, summary::{HeadingLevel, ListKind, Summary}};
//!
//! Summary::default()
//!     .add_heading("Test results", HeadingLevel::H2)
//!     .add_list(["42 passed", "1 skipped"], ListKind::Unordered)
//!     .write(&OsEnv)?;
//! # Ok::<_, action_core::summary::SummaryError>(())
//! ```

use crate::{EOL, env};
use std::path::PathBuf;

/// Environment variable that names the file the job summary is appended to.
pub const ENV_VAR: &str = "GITHUB_STEP_SUMMARY";
/// Documentation of job summaries.
pub const DOCS_URL: &str = "https://docs.github.com/actions/using-workflows/workflow-commands-for-github-actions#adding-a-job-summary";

/// A cell of a summary table.
#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub struct TableCell {
    /// Cell content
    pub data: String,
    /// Render cell as header
    pub header: bool,
    /// Number of columns the cell extends
    pub colspan: usize,
    /// Number of rows the cell extends
    pub rowspan: usize,
}

impl TableCell {
    /// Creates a data cell spanning one row and column.
    #[must_use]
    pub fn new(data: String) -> Self {
        Self {
            data,
            ..Self::default()
        }
    }

    /// Creates a header cell spanning one row and column.
    #[must_use]
    pub fn header(data: String) -> Self {
        Self {
            data,
            header: true,
            ..Self::default()
        }
    }
}

impl Default for TableCell {
    fn default() -> Self {
        Self {
            data: String::new(),
            header: false,
            colspan: 1,
            rowspan: 1,
        }
    }
}

/// Size of an image in a summary.
#[derive(Default, Debug, PartialEq, Eq, Hash, Clone)]
pub struct ImageOptions {
    /// The width of the image in pixels, or `None` for its natural width.
    pub width: Option<usize>,

    /// The height of the image in pixels, or `None` for its natural height.
    pub height: Option<usize>,
}

/// Whether a list in a summary is numbered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListKind {
    /// A numbered list, rendered as `<ol>`.
    Ordered,
    /// A bulleted list, rendered as `<ul>`.
    Unordered,
}

/// The level of a section heading in a summary, from `<h1>` to `<h6>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HeadingLevel {
    /// The top level, rendered as `<h1>`.
    H1,
    /// Rendered as `<h2>`.
    H2,
    /// Rendered as `<h3>`.
    H3,
    /// Rendered as `<h4>`.
    H4,
    /// Rendered as `<h5>`.
    H5,
    /// The lowest level, rendered as `<h6>`.
    H6,
}

impl HeadingLevel {
    fn tag(self) -> &'static str {
        match self {
            Self::H1 => "h1",
            Self::H2 => "h2",
            Self::H3 => "h3",
            Self::H4 => "h4",
            Self::H5 => "h5",
            Self::H6 => "h6",
        }
    }
}

/// Failure to write the job summary.
#[derive(thiserror::Error, Debug)]
pub enum SummaryError {
    /// The environment names no summary file.
    #[error(
        "unable to find environment variable {var}, check if your runtime environment supports \
         job summaries",
        var = ENV_VAR
    )]
    Missing,

    /// Writing to the summary file failed, for example because it does not exist.
    #[error("failed to write summary file {path}")]
    Io {
        /// The summary file.
        path: PathBuf,
        /// Why writing failed.
        #[source]
        source: std::io::Error,
    },
}

/// A job summary under construction, built by value like [`crate::CommandBuilder`].
///
/// Each `add_*` method appends HTML or Markdown to the buffer, and every method but
/// [`Self::add_raw`] and [`Self::add_eol`] ends its element with a line ending.
/// [`Display`](std::fmt::Display) renders the buffer.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub struct Summary {
    buffer: String,
}

impl Summary {
    /// Appends `text` as is.
    #[must_use]
    pub fn add_raw(mut self, text: impl AsRef<str>) -> Self {
        self.buffer.push_str(text.as_ref());
        self
    }

    /// Appends the line ending of the platform, `\r\n` on Windows and `\n` elsewhere.
    #[must_use]
    pub fn add_eol(self) -> Self {
        self.add_raw(EOL)
    }

    /// Appends `code` as a preformatted block, highlighted as `language` when given.
    ///
    /// Like all text, `code` is inserted as HTML, so escape `<`, `>` and `&` in it: otherwise a
    /// snippet such as `Vec<T>` loses `<T>` as an unknown tag.
    #[must_use]
    pub fn add_code_block(self, code: impl AsRef<str>, language: Option<&str>) -> Self {
        let code = wrap("code", Some(code.as_ref()), &[]);
        self.add_element(&wrap("pre", Some(&code), &[("lang", language)]))
    }

    /// Appends a list with one entry per item.
    #[must_use]
    pub fn add_list(
        self,
        items: impl IntoIterator<Item = impl AsRef<str>>,
        kind: ListKind,
    ) -> Self {
        let tag = match kind {
            ListKind::Ordered => "ol",
            ListKind::Unordered => "ul",
        };
        let entries: String = items
            .into_iter()
            .map(|item| wrap("li", Some(item.as_ref()), &[]))
            .collect();
        self.add_element(&wrap(tag, Some(&entries), &[]))
    }

    /// Appends a table with one row per item of `rows`.
    ///
    /// A cell spanning more than one column or row gets a `colspan` or `rowspan` attribute.
    #[must_use]
    pub fn add_table(
        self,
        rows: impl IntoIterator<Item = impl IntoIterator<Item = TableCell>>,
    ) -> Self {
        let body: String = rows
            .into_iter()
            .map(|row| {
                let cells: String = row.into_iter().map(|cell| table_cell(&cell)).collect();
                wrap("tr", Some(&cells), &[])
            })
            .collect();
        self.add_element(&wrap("table", Some(&body), &[]))
    }

    /// Appends a collapsible section that shows `label` and reveals `content` when opened.
    #[must_use]
    pub fn add_details(self, label: impl AsRef<str>, content: impl AsRef<str>) -> Self {
        let summary = wrap("summary", Some(label.as_ref()), &[]);
        let details = format!("{summary}{}", content.as_ref());
        self.add_element(&wrap("details", Some(&details), &[]))
    }

    /// Appends the image at `src`, described by `alt`.
    #[must_use]
    pub fn add_image(
        self,
        src: impl AsRef<str>,
        alt: impl AsRef<str>,
        options: &ImageOptions,
    ) -> Self {
        let width = options.width.map(|width| width.to_string());
        let height = options.height.map(|height| height.to_string());
        let attributes = [
            ("src", Some(src.as_ref())),
            ("alt", Some(alt.as_ref())),
            ("width", width.as_deref()),
            ("height", height.as_deref()),
        ];
        self.add_element(&wrap("img", None, &attributes))
    }

    /// Appends a section heading.
    #[must_use]
    pub fn add_heading(self, text: impl AsRef<str>, level: HeadingLevel) -> Self {
        self.add_element(&wrap(level.tag(), Some(text.as_ref()), &[]))
    }

    /// Appends a thematic break, `<hr>`.
    #[must_use]
    pub fn add_separator(self) -> Self {
        self.add_element(&wrap("hr", None, &[]))
    }

    /// Appends a line break, `<br>`.
    #[must_use]
    pub fn add_break(self) -> Self {
        self.add_element(&wrap("br", None, &[]))
    }

    /// Appends a block quote, citing the URL `cite` when given.
    #[must_use]
    pub fn add_quote(self, text: impl AsRef<str>, cite: Option<&str>) -> Self {
        self.add_element(&wrap("blockquote", Some(text.as_ref()), &[("cite", cite)]))
    }

    /// Appends a link to `href`.
    #[must_use]
    pub fn add_link(self, text: impl AsRef<str>, href: impl AsRef<str>) -> Self {
        let attributes = [("href", Some(href.as_ref()))];
        self.add_element(&wrap("a", Some(text.as_ref()), &attributes))
    }

    /// Appends the summary to the file [`ENV_VAR`] names in `env`, then empties it.
    ///
    /// Emptying it lets a summary grow over the course of a step, writing each new part once.
    /// On error the summary keeps its content, so writing can be retried.
    ///
    /// # Errors
    /// Returns [`SummaryError::Missing`] when `env` names no summary file, and
    /// [`SummaryError::Io`] when the file does not exist or appending to it fails.
    pub fn write(&mut self, env: &impl env::Read) -> Result<(), SummaryError> {
        use std::io::Write as _;
        let path = file_path(env)?;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| file.write_all(self.buffer.as_bytes()))
            .map_err(|source| SummaryError::Io { path, source })?;
        self.buffer.clear();
        Ok(())
    }

    fn add_element(self, element: &str) -> Self {
        self.add_raw(element).add_eol()
    }
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.buffer)
    }
}

/// Removes everything written to the summary file [`ENV_VAR`] names in `env`.
///
/// # Errors
/// Returns [`SummaryError::Missing`] when `env` names no summary file, and [`SummaryError::Io`]
/// when the file does not exist or truncating it fails.
pub fn clear(env: &impl env::Read) -> Result<(), SummaryError> {
    let path = file_path(env)?;
    std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path)
        .map_err(|source| SummaryError::Io { path, source })?;
    Ok(())
}

fn file_path(env: &impl env::Read) -> Result<PathBuf, SummaryError> {
    // An empty variable means the runtime provides no summary file, as an unset one does.
    env.get(ENV_VAR)
        .and_then(crate::utils::not_empty)
        .map(PathBuf::from)
        .ok_or(SummaryError::Missing)
}

fn table_cell(cell: &TableCell) -> String {
    let TableCell {
        data,
        header,
        colspan,
        rowspan,
    } = cell;
    let tag = if *header { "th" } else { "td" };
    // A span of one is the default, so it needs no attribute.
    let colspan = (*colspan != 1).then(|| colspan.to_string());
    let rowspan = (*rowspan != 1).then(|| rowspan.to_string());
    let attributes = [
        ("colspan", colspan.as_deref()),
        ("rowspan", rowspan.as_deref()),
    ];
    wrap(tag, Some(data), &attributes)
}

/// Renders an element with the attributes that have a value, in order.
///
/// An element without `content` is left unclosed, as void elements such as `<br>` are.
fn wrap(tag: &str, content: Option<&str>, attributes: &[(&str, Option<&str>)]) -> String {
    let attributes: String = attributes
        .iter()
        .filter_map(|(key, value)| Some(format!(r#" {key}="{}""#, (*value)?)))
        .collect();
    match content {
        Some(content) => format!("<{tag}{attributes}>{content}</{tag}>"),
        None => format!("<{tag}{attributes}>"),
    }
}

#[cfg(test)]
mod tests {
    use super::{EOL, HeadingLevel, ImageOptions, ListKind, Summary, SummaryError, TableCell};
    use crate::env::EnvMap;
    use crate::test_support::TempFile;
    use indoc::formatdoc;
    use similar_asserts::assert_eq as sim_assert_eq;

    /// Renders a summary holding only what `add` appends, without its trailing line ending.
    fn element(add: impl FnOnce(Summary) -> Summary) -> String {
        let rendered = add(Summary::default()).to_string();
        rendered
            .strip_suffix(EOL)
            .expect("element ends with a line ending")
            .to_string()
    }

    #[test]
    fn raw_and_eol() {
        let summary = Summary::default()
            .add_raw("**bold**")
            .add_eol()
            .add_raw("tail");
        sim_assert_eq!(summary.to_string(), format!("**bold**{EOL}tail"));
    }

    #[test]
    fn code_block() {
        sim_assert_eq!(
            element(|summary| summary.add_code_block("let a = 1;", Some("rust"))),
            r#"<pre lang="rust"><code>let a = 1;</code></pre>"#
        );
        sim_assert_eq!(
            element(|summary| summary.add_code_block("ls", None)),
            "<pre><code>ls</code></pre>"
        );
    }

    #[test]
    fn list() {
        sim_assert_eq!(
            element(|summary| summary.add_list(["a", "b"], ListKind::Unordered)),
            "<ul><li>a</li><li>b</li></ul>"
        );
        sim_assert_eq!(
            element(|summary| summary.add_list(vec!["a".to_string()], ListKind::Ordered)),
            "<ol><li>a</li></ol>"
        );
        // An empty list is still closed.
        sim_assert_eq!(
            element(|summary| summary.add_list(Vec::<String>::new(), ListKind::Ordered)),
            "<ol></ol>"
        );
    }

    #[test]
    fn table() {
        let rows = [
            vec![
                TableCell::header("File".to_string()),
                TableCell::header("Result".to_string()),
            ],
            vec![
                TableCell::new("lib.rs".to_string()),
                TableCell {
                    rowspan: 2,
                    ..TableCell::new("ok".to_string())
                },
            ],
            vec![TableCell {
                colspan: 3,
                header: true,
                ..TableCell::new("total".to_string())
            }],
        ];
        // Spans of one are left out, as they are the default.
        sim_assert_eq!(
            element(|summary| summary.add_table(rows)),
            concat!(
                "<table>",
                "<tr><th>File</th><th>Result</th></tr>",
                r#"<tr><td>lib.rs</td><td rowspan="2">ok</td></tr>"#,
                r#"<tr><th colspan="3">total</th></tr>"#,
                "</table>",
            )
        );
    }

    #[test]
    fn details() {
        sim_assert_eq!(
            element(|summary| summary.add_details("Logs", "line 1")),
            "<details><summary>Logs</summary>line 1</details>"
        );
    }

    #[test]
    fn image() {
        sim_assert_eq!(
            element(|summary| summary.add_image("a.png", "A", &ImageOptions::default())),
            r#"<img src="a.png" alt="A">"#
        );
        let options = ImageOptions {
            width: Some(32),
            height: Some(16),
        };
        sim_assert_eq!(
            element(|summary| summary.add_image("a.png", "A", &options)),
            r#"<img src="a.png" alt="A" width="32" height="16">"#
        );
    }

    #[test]
    fn heading() {
        sim_assert_eq!(
            element(|summary| summary.add_heading("Title", HeadingLevel::H1)),
            "<h1>Title</h1>"
        );
        sim_assert_eq!(
            element(|summary| summary.add_heading("Detail", HeadingLevel::H6)),
            "<h6>Detail</h6>"
        );
    }

    #[test]
    fn separator_and_break() {
        sim_assert_eq!(element(Summary::add_separator), "<hr>");
        sim_assert_eq!(element(Summary::add_break), "<br>");
    }

    #[test]
    fn quote() {
        sim_assert_eq!(
            element(|summary| summary.add_quote("Ship it", Some("https://example.com"))),
            r#"<blockquote cite="https://example.com">Ship it</blockquote>"#
        );
        sim_assert_eq!(
            element(|summary| summary.add_quote("Ship it", None)),
            "<blockquote>Ship it</blockquote>"
        );
    }

    #[test]
    fn link() {
        sim_assert_eq!(
            element(|summary| summary.add_link("docs", "https://docs.rs")),
            r#"<a href="https://docs.rs">docs</a>"#
        );
    }

    #[test]
    fn text_is_not_escaped() {
        // Markup in the text reaches the summary, so callers can nest elements.
        sim_assert_eq!(
            element(|summary| summary.add_heading("<code>a & b</code>", HeadingLevel::H2)),
            "<h2><code>a & b</code></h2>"
        );
    }

    #[test]
    fn write_appends_to_the_summary_file() {
        // Content from an earlier step or write must survive.
        let file = TempFile::new("earlier\n");
        let env = EnvMap::from_iter([(super::ENV_VAR, file.path())]);
        let mut summary = Summary::default().add_raw("first").add_eol();
        summary.write(&env).expect("write summary");

        // A written part is not written again when the summary grows.
        let mut summary = summary.add_raw("second").add_eol();
        summary.write(&env).expect("write summary again");
        sim_assert_eq!(
            file.contents(),
            formatdoc! {"
                earlier
                first{EOL}second{EOL}"}
        );
        sim_assert_eq!(summary.to_string(), "");
    }

    #[test]
    fn clear_empties_the_summary_file() {
        let file = TempFile::new("earlier\n");
        let env = EnvMap::from_iter([(super::ENV_VAR, file.path())]);
        super::clear(&env).expect("clear summary");
        sim_assert_eq!(file.contents(), "");
    }

    #[test]
    fn write_needs_a_summary_file() {
        let mut summary = Summary::default().add_raw("text");

        // No variable, or an empty one
        let result = summary.write(&EnvMap::default());
        assert!(matches!(result, Err(SummaryError::Missing)), "{result:?}");
        let result = summary.write(&EnvMap::from_iter([(super::ENV_VAR, "")]));
        assert!(matches!(result, Err(SummaryError::Missing)), "{result:?}");
        let result = super::clear(&EnvMap::default());
        assert!(matches!(result, Err(SummaryError::Missing)), "{result:?}");

        // A variable naming a file that does not exist, which is not created
        let path = std::env::temp_dir().join(format!("action-core-{}", uuid::Uuid::new_v4()));
        let env = EnvMap::from_iter([(super::ENV_VAR, &path)]);
        let result = summary.write(&env);
        assert!(
            matches!(&result, Err(SummaryError::Io { path: err_path, .. }) if *err_path == path),
            "{result:?}"
        );
        assert!(!path.exists());
    }
}
