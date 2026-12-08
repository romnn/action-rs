//! The `runs` section of a manifest, which says how the runner executes the action.

use indexmap::IndexMap;

/// How the runner executes an action, chosen by the `using` key.
///
/// See [`runs` for JavaScript actions][javascript], [composite actions][composite] and
/// [Docker container actions][docker].
///
/// [javascript]: https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax#runs-for-javascript-actions
/// [composite]: https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax#runs-for-composite-actions
/// [docker]: https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax#runs-for-docker-container-actions
#[derive(PartialEq, Eq, Clone, Debug, serde::Deserialize)]
#[serde(try_from = "RawRuns")]
pub enum Runs {
    /// A JavaScript action, `using: node24` or another [`Node`] version.
    JavaScript(JavaScript),
    /// A composite action, `using: composite`.
    Composite(Composite),
    /// A Docker container action, `using: docker`.
    Docker(Docker),
}

/// A JavaScript action, run by Node.js.
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct JavaScript {
    /// The Node.js version that runs the action.
    pub using: Node,
    /// The file with the action code, relative to the action's directory.
    pub main: String,
    /// A file to run at the start of the job, before `main`.
    pub pre: Option<String>,
    /// The condition for running `pre`, such as `runner.os == 'linux'`.
    ///
    /// The runner runs `pre` when it is unset.
    pub pre_if: Option<String>,
    /// A file to run at the end of the job, after `main`.
    pub post: Option<String>,
    /// The condition for running `post`, such as `runner.os == 'linux'`.
    ///
    /// The runner runs `post` when it is unset.
    pub post_if: Option<String>,
}

/// The Node.js major version that runs a [`JavaScript`] action, `using: node24` for Node.js 24.
///
/// Any `nodeN` parses, so a manifest for a runtime newer than this crate is still read.
/// Current runners run actions declaring `node12` or `node16` on a newer Node.js.
#[derive(PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Debug)]
pub struct Node {
    /// The major version, such as `24`.
    pub major: u32,
}

/// A composite action, which runs a list of steps.
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct Composite {
    /// The steps to run, in order.
    ///
    /// Each step is the mapping it is written as, such as `run`, `shell` and `env`, or `uses`
    /// and `with`, with its keys in manifest order.
    /// The model leaves steps untyped, so it accepts every step the workflow syntax allows.
    pub steps: Vec<serde_yaml::Mapping>,
}

/// A Docker container action.
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct Docker {
    /// The image to run: a `Dockerfile` relative to the action's directory, or a registry image
    /// such as `docker://debian:stretch-slim`.
    pub image: String,
    /// Arguments passed to the container, appended to its entrypoint.
    pub args: Vec<String>,
    /// Environment variables set in the container, in manifest order.
    pub env: IndexMap<String, String>,
    /// The entrypoint replacing the image's `ENTRYPOINT`.
    pub entrypoint: Option<String>,
    /// An entrypoint to run at the start of the job, before `entrypoint`.
    pub pre_entrypoint: Option<String>,
    /// An entrypoint to run at the end of the job, after `entrypoint`.
    pub post_entrypoint: Option<String>,
    /// The condition for running `pre_entrypoint`, such as `runner.os == 'linux'`.
    ///
    /// The runner runs `pre_entrypoint` when it is unset.
    pub pre_if: Option<String>,
    /// The condition for running `post_entrypoint`, such as `always()`.
    ///
    /// The runner runs `post_entrypoint` when it is unset.
    pub post_if: Option<String>,
}

/// The keys of every form of `runs`, read in one pass and then checked by `using`.
///
/// A tagged enum would buffer the mapping before reading it, so `serde_yaml` would no longer turn a
/// scalar such as `1` into the string the model wants, nor report the line of an error.
#[derive(serde::Deserialize)]
struct RawRuns {
    using: Using,
    main: Option<String>,
    pre: Option<String>,
    #[serde(rename = "pre-if")]
    pre_if: Option<String>,
    post: Option<String>,
    #[serde(rename = "post-if")]
    post_if: Option<String>,
    steps: Option<Vec<serde_yaml::Mapping>>,
    image: Option<String>,
    args: Option<Vec<String>>,
    env: Option<IndexMap<String, String>>,
    entrypoint: Option<String>,
    #[serde(rename = "pre-entrypoint")]
    pre_entrypoint: Option<String>,
    #[serde(rename = "post-entrypoint")]
    post_entrypoint: Option<String>,
}

/// The value of `using`, compared without regard to case as the runner does.
enum Using {
    Node(Node),
    Composite,
    Docker,
}

impl<'de> serde::Deserialize<'de> for Using {
    // Parsed while deserializing, so an error carries the position of the value.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let using = String::deserialize(deserializer)?;
        match using.to_ascii_lowercase().as_str() {
            "composite" => Ok(Self::Composite),
            "docker" => Ok(Self::Docker),
            other => other
                .strip_prefix("node")
                .filter(|major| !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|major| major.parse().ok())
                .map(|major| Self::Node(Node { major }))
                .ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "unknown `using` value `{using}`, expected `composite`, `docker` or a \
                         Node.js version such as `node24`"
                    ))
                }),
        }
    }
}

impl TryFrom<RawRuns> for Runs {
    type Error = String;

    fn try_from(runs: RawRuns) -> Result<Self, Self::Error> {
        let RawRuns {
            using,
            main,
            pre,
            pre_if,
            post,
            post_if,
            steps,
            image,
            args,
            env,
            entrypoint,
            pre_entrypoint,
            post_entrypoint,
        } = runs;
        // Keys of every runtime, so each form can reject the keys of the others as the runner's
        // schema does.
        let present = [
            ("main", main.is_some()),
            ("pre", pre.is_some()),
            ("pre-if", pre_if.is_some()),
            ("post", post.is_some()),
            ("post-if", post_if.is_some()),
            ("steps", steps.is_some()),
            ("image", image.is_some()),
            ("args", args.is_some()),
            ("env", env.is_some()),
            ("entrypoint", entrypoint.is_some()),
            ("pre-entrypoint", pre_entrypoint.is_some()),
            ("post-entrypoint", post_entrypoint.is_some()),
        ];
        let (kind, allowed): (&str, &[&str]) = match using {
            Using::Node(_) => (
                "a JavaScript",
                &["main", "pre", "pre-if", "post", "post-if"],
            ),
            Using::Composite => ("a composite", &["steps"]),
            Using::Docker => (
                "a Docker",
                &[
                    "image",
                    "args",
                    "env",
                    "entrypoint",
                    "pre-entrypoint",
                    "post-entrypoint",
                    "pre-if",
                    "post-if",
                ],
            ),
        };
        if let Some((key, _)) = present
            .iter()
            .find(|(key, present)| *present && !allowed.contains(key))
        {
            return Err(format!("`{key}` is not allowed in `runs` of {kind} action"));
        }
        // A required value that is missing or empty.
        let required = |key: &str, value: Option<String>| {
            value
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("missing field `{key}` in `runs`"))
        };

        let node = match using {
            Using::Composite => {
                let steps = steps.ok_or_else(|| "missing field `steps` in `runs`".to_string())?;
                return Ok(Self::Composite(Composite { steps }));
            }
            Using::Docker => {
                return Ok(Self::Docker(Docker {
                    image: required("image", image)?,
                    args: args.unwrap_or_default(),
                    env: env.unwrap_or_default(),
                    entrypoint,
                    pre_entrypoint,
                    post_entrypoint,
                    pre_if,
                    post_if,
                }));
            }
            Using::Node(node) => node,
        };
        let main = required("main", main)?;
        Ok(Self::JavaScript(JavaScript {
            using: node,
            main,
            pre,
            pre_if,
            post,
            post_if,
        }))
    }
}

#[cfg(test)]
mod tests {
    use crate::Manifest;
    use similar_asserts::assert_eq as sim_assert_eq;

    /// Parses a manifest with the given flow-style `runs` mapping and returns its error.
    fn runs_error(runs: &str) -> String {
        format!("{{name: a, description: b, runs: {runs}}}")
            .parse::<Manifest>()
            .expect_err("invalid runs")
            .to_string()
    }

    #[test]
    fn rejects_an_unknown_using() {
        let error = runs_error("{using: python, main: main.py}");
        assert!(error.contains("unknown `using` value `python`"), "{error}");
    }

    #[test]
    fn rejects_a_malformed_node_version() {
        let error = runs_error("{using: node+24, main: index.js}");
        assert!(error.contains("unknown `using` value `node+24`"), "{error}");
    }

    #[test]
    fn rejects_keys_of_another_runtime() {
        let error = runs_error("{using: node24, main: index.js, image: Dockerfile}");
        assert!(
            error.contains("`image` is not allowed in `runs` of a JavaScript action"),
            "{error}"
        );
        let error = runs_error("{using: node24, main: index.js, args: []}");
        assert!(
            error.contains("`args` is not allowed in `runs` of a JavaScript action"),
            "{error}"
        );
        let error = runs_error("{using: docker, image: Dockerfile, main: index.js}");
        assert!(
            error.contains("`main` is not allowed in `runs` of a Docker action"),
            "{error}"
        );
    }

    #[test]
    fn rejects_an_empty_entry_point() {
        let error = runs_error("{using: node24, main: ''}");
        assert!(error.contains("missing field `main` in `runs`"), "{error}");
    }

    #[test]
    fn reads_any_node_version_and_any_case() {
        let manifest: Manifest = "{name: a, description: b, runs: {using: Node26, main: index.js}}"
            .parse()
            .expect("node26 manifest");
        assert!(matches!(
            manifest.runs,
            crate::Runs::JavaScript(ref js) if js.using == crate::Node { major: 26 }
        ));

        let manifest: Manifest =
            "{name: a, description: b, runs: {using: Docker, image: Dockerfile}}"
                .parse()
                .expect("docker manifest");
        assert!(matches!(manifest.runs, crate::Runs::Docker(_)));
    }

    #[test]
    fn rejects_runs_without_using() {
        assert!(
            runs_error("{main: index.js}").starts_with("runs: missing field `using`"),
            "missing `using`"
        );
    }

    #[test]
    fn rejects_runs_without_the_keys_of_their_form() {
        sim_assert_eq!(
            runs_error("{using: node20}"),
            "missing field `main` in `runs`"
        );
        sim_assert_eq!(
            runs_error("{using: composite}"),
            "missing field `steps` in `runs`"
        );
        sim_assert_eq!(
            runs_error("{using: docker}"),
            "missing field `image` in `runs`"
        );
    }
}
