//! A typed model of a GitHub Action's metadata file, `action.yml` or `action.yaml`.
//!
//! It follows GitHub's [metadata syntax] reference rather than a package of the `@actions`
//! toolkit, since the runner reads this file itself.
//! The `Action` derive of `action-core` generates its input accessors from this model.
//!
//! ```
//! use action_model::{Manifest, Node, Runs};
//!
//! let manifest: Manifest = "{
//!     name: Greet,
//!     description: Greets someone,
//!     inputs: { who: { description: Who to greet, default: world } },
//!     runs: { using: node24, main: dist/index.js },
//! }"
//! .parse()?;
//!
//! let who = manifest.inputs.get("who").and_then(|who| who.default.as_deref());
//! assert_eq!(who, Some("world"));
//! assert!(matches!(manifest.runs, Runs::JavaScript(ref js) if js.using == Node { major: 24 }));
//! # Ok::<_, serde_yaml::Error>(())
//! ```
//!
//! [metadata syntax]: https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax

mod runs;

pub use runs::{Composite, Docker, JavaScript, Node, Runs};

use indexmap::IndexMap;
use std::path::{Path, PathBuf};

/// An error reading a manifest from a file.
#[derive(thiserror::Error, Debug)]
pub enum Error {
    /// The file cannot be read.
    #[error("failed to read action manifest {}", path.display())]
    Read {
        /// The manifest file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The file is not a valid manifest.
    #[error("failed to parse action manifest {}", path.display())]
    Parse {
        /// The manifest file.
        path: PathBuf,
        /// The cause, which names the offending key and, where known, its line and column.
        #[source]
        source: serde_yaml::Error,
    },
}

/// The metadata of an action, as written in its `action.yml` or `action.yaml` file.
///
/// Parse one from a string with [`str::parse`], or from a file with [`Manifest::from_path`].
/// Keys the model does not know are ignored.
#[derive(PartialEq, Eq, Clone, Debug, serde::Deserialize)]
pub struct Manifest {
    /// The name of the action, shown in the Actions tab.
    pub name: String,
    /// A short description of the action.
    pub description: String,
    /// The author of the action.
    pub author: Option<String>,
    /// The inputs of the action by their ID, in manifest order.
    #[serde(default)]
    pub inputs: IndexMap<String, Input>,
    /// The outputs of the action by their ID, in manifest order.
    #[serde(default)]
    pub outputs: IndexMap<String, Output>,
    /// How the runner executes the action.
    pub runs: Runs,
    /// The icon and color of the action's badge on GitHub Marketplace.
    pub branding: Option<Branding>,
}

impl std::str::FromStr for Manifest {
    type Err = serde_yaml::Error;

    /// Parses a manifest from its YAML text.
    fn from_str(manifest: &str) -> Result<Self, Self::Err> {
        serde_yaml::from_str(manifest)
    }
}

impl Manifest {
    /// Reads and parses the manifest at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Read`] when the file cannot be read and [`Error::Parse`] when it is not
    /// a valid manifest.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let manifest = std::fs::read(path).map_err(|source| Error::Read {
            path: path.to_path_buf(),
            source,
        })?;
        serde_yaml::from_slice(&manifest).map_err(|source| Error::Parse {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// An input parameter of an action.
#[derive(PartialEq, Eq, Clone, Debug, serde::Deserialize)]
pub struct Input {
    /// A description of the input.
    pub description: Option<String>,
    /// Whether a workflow must set the input.
    ///
    /// The runner does not enforce it.
    pub required: Option<bool>,
    /// The value the runner uses when a workflow does not set the input.
    ///
    /// It may hold an expression such as `${{ github.token }}`, which the runner evaluates.
    pub default: Option<String>,
    /// A warning the runner logs when a workflow sets the input.
    #[serde(rename = "deprecationMessage")]
    pub deprecation_message: Option<String>,
}

/// An output parameter of an action.
#[derive(PartialEq, Eq, Clone, Debug, serde::Deserialize)]
pub struct Output {
    /// A description of the output.
    pub description: Option<String>,
    /// The value of the output, usually an expression such as `${{ steps.build.outputs.path }}`.
    ///
    /// Composite actions need it, while other actions set their outputs while they run.
    pub value: Option<String>,
}

/// The badge of an action on GitHub Marketplace.
#[derive(PartialEq, Eq, Clone, Debug, serde::Deserialize)]
pub struct Branding {
    /// The name of the [Feather] icon on the badge, such as `box`.
    ///
    /// [Feather]: https://feathericons.com/
    pub icon: Option<String>,
    /// The background color of the badge.
    pub color: Option<Color>,
}

/// A background color of an action's [`Branding`].
#[derive(PartialEq, Eq, Hash, Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Color {
    /// `white`
    White,
    /// `black`
    Black,
    /// `yellow`
    Yellow,
    /// `blue`
    Blue,
    /// `green`
    Green,
    /// `orange`
    Orange,
    /// `red`
    Red,
    /// `purple`
    Purple,
    /// `gray-dark`
    GrayDark,
}

#[cfg(test)]
mod tests {
    use super::{Error, Manifest};
    use similar_asserts::assert_eq as sim_assert_eq;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A file in the temporary directory, removed when dropped.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(contents: &str) -> Self {
            let path = unique_temp_path();
            std::fs::write(&path, contents).expect("create temporary file");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let removed = std::fs::remove_file(&self.0);
            // A second panic while a failed test unwinds would abort and hide its message.
            if !std::thread::panicking() {
                removed.expect("remove temporary file");
            }
        }
    }

    /// A path in the temporary directory that no other test, nor test process, uses.
    fn unique_temp_path() -> PathBuf {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("action-model-{}-{count}", std::process::id()))
    }

    #[test]
    fn parses_a_minimal_manifest() {
        let manifest: Manifest = "{name: a, description: b, runs: {using: node20, main: index.js}}"
            .parse()
            .expect("parse manifest");
        sim_assert_eq!(manifest.author, None);
        assert!(manifest.inputs.is_empty());
        assert!(manifest.outputs.is_empty());
        sim_assert_eq!(manifest.branding, None);
    }

    #[test]
    fn rejects_a_manifest_without_a_name() {
        let err = "{description: b, runs: {using: node20, main: index.js}}"
            .parse::<Manifest>()
            .expect_err("a manifest needs a name");
        sim_assert_eq!(err.to_string(), "missing field `name`");
    }

    #[test]
    fn rejects_a_manifest_without_a_description() {
        let err = "{name: a, runs: {using: node20, main: index.js}}"
            .parse::<Manifest>()
            .expect_err("a manifest needs a description");
        sim_assert_eq!(err.to_string(), "missing field `description`");
    }

    #[test]
    fn rejects_an_unknown_branding_color() {
        let err = "{name: a, description: b, runs: {using: node20, main: index.js}, \
                   branding: {color: grey}}"
            .parse::<Manifest>()
            .expect_err("`grey` is not a branding color");
        assert!(
            err.to_string()
                .starts_with("branding.color: unknown variant `grey`"),
            "{err}"
        );
    }

    #[test]
    fn names_a_file_that_cannot_be_read() {
        let path = unique_temp_path();
        let err = Manifest::from_path(&path).expect_err("the file does not exist");
        let Error::Read {
            path: err_path,
            source,
        } = err
        else {
            panic!("expected a read error, got {err:?}");
        };
        sim_assert_eq!(err_path, path);
        sim_assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn names_a_file_that_is_not_a_manifest() {
        let file = TempFile::new("{name: a, description: b, runs: {using: python, main: x}}");
        let err = Manifest::from_path(file.path()).expect_err("`python` is not a runtime");
        sim_assert_eq!(
            err.to_string(),
            format!("failed to parse action manifest {}", file.path().display())
        );
        let Error::Parse { path, source } = err else {
            panic!("expected a parse error, got {err:?}");
        };
        sim_assert_eq!(path, file.path());
        // The cause names the offending key and its position, so the derive's compile error can.
        let cause = source.to_string();
        assert!(
            cause.contains("unknown `using` value `python`") && cause.contains("at line 1 column"),
            "{cause}"
        );
    }
}
