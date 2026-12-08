//! The context of a workflow run: the event that triggered it, the commit and ref it runs on, and
//! the run itself.
//!
//! # Examples
//!
//! ```
//! use action_core::env::EnvMap;
//! use action_github::context::Context;
//!
//! // On a runner, read the process environment with `action_core::env::OsEnv` instead.
//! let env = EnvMap::from_iter([
//!     ("GITHUB_REPOSITORY", "octocat/hello-world"),
//!     ("GITHUB_RUN_ID", "42"),
//! ]);
//! let context = Context::from_env(&env)?;
//! assert_eq!(context.run_id, Some(42));
//! assert_eq!(context.repo()?.owner, "octocat");
//! # Ok::<_, Box<dyn std::error::Error>>(())
//! ```

use action_core::{env, utils::not_empty};
use serde_json::Value;
use std::ffi::OsString;
use std::path::PathBuf;

/// The kind of ref that triggered a workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefType {
    /// A branch, `branch` in `GITHUB_REF_TYPE`.
    Branch,
    /// A tag, `tag` in `GITHUB_REF_TYPE`.
    Tag,
}

/// The context of a workflow run, read from the environment the runner sets.
///
/// A field is `None` when its environment variable is unset or empty, as it is outside a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// The webhook payload of the event that triggered the run, read from the file
    /// `GITHUB_EVENT_PATH` names.
    ///
    /// An empty object when the variable is unset or names a file that does not exist.
    pub payload: Value,
    /// The name of the event that triggered the run, such as `push`, from `GITHUB_EVENT_NAME`.
    pub event_name: Option<String>,
    /// The commit SHA that triggered the run, from `GITHUB_SHA`.
    pub sha: Option<String>,
    /// The fully formed ref that triggered the run, such as `refs/heads/main`, from `GITHUB_REF`.
    pub r#ref: Option<String>,
    /// The short name of the ref, such as `main`, from `GITHUB_REF_NAME`.
    pub ref_name: Option<String>,
    /// The kind of ref that triggered the run, from `GITHUB_REF_TYPE`.
    pub ref_type: Option<RefType>,
    /// The name of the workflow, from `GITHUB_WORKFLOW`.
    pub workflow: Option<String>,
    /// The name of the running action, or the id of the step, from `GITHUB_ACTION`.
    pub action: Option<String>,
    /// The login of the user or app that started the run, from `GITHUB_ACTOR`.
    pub actor: Option<String>,
    /// The id of the current job, from `GITHUB_JOB`.
    pub job: Option<String>,
    /// The attempt of the run, starting at 1 and counting re-runs, from `GITHUB_RUN_ATTEMPT`.
    pub run_attempt: Option<u64>,
    /// The number of the run among the runs of its workflow, from `GITHUB_RUN_NUMBER`.
    pub run_number: Option<u64>,
    /// The id of the run, unique in the repository, from `GITHUB_RUN_ID`.
    pub run_id: Option<u64>,
    /// The URL of the REST API, from `GITHUB_API_URL`, or `https://api.github.com` without it.
    pub api_url: String,
    /// The URL of the GitHub server, from `GITHUB_SERVER_URL`, or `https://github.com` without
    /// it.
    pub server_url: String,
    /// The URL of the GraphQL API, from `GITHUB_GRAPHQL_URL`, or
    /// `https://api.github.com/graphql` without it.
    pub graphql_url: String,
    /// The repository as `owner/repo`, from `GITHUB_REPOSITORY`.
    ///
    /// Use [`Context::repo`] for its parts.
    pub repository: Option<String>,
}

/// The owner and name of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Repo {
    /// The user or organization that owns the repository.
    pub owner: String,
    /// The name of the repository.
    pub repo: String,
}

/// Failure to read the [`Context`] from the environment.
#[derive(thiserror::Error, Debug)]
pub enum ContextError {
    /// An environment variable is not valid Unicode.
    #[error("environment variable {name} is not valid unicode")]
    NotUnicode {
        /// The name of the variable.
        name: &'static str,
        /// The rejected value.
        value: OsString,
    },

    /// A run number or id is not an unsigned integer.
    #[error("environment variable {name} is not an unsigned integer: {value:?}")]
    InvalidNumber {
        /// The name of the variable.
        name: &'static str,
        /// The rejected value.
        value: String,
        /// Why parsing failed.
        #[source]
        source: std::num::ParseIntError,
    },

    /// `GITHUB_REF_TYPE` is neither `branch` nor `tag`.
    #[error("environment variable GITHUB_REF_TYPE is neither branch nor tag: {value:?}")]
    InvalidRefType {
        /// The rejected value.
        value: String,
    },

    /// The event payload file exists but cannot be read.
    #[error("failed to read event payload {path}")]
    ReadPayload {
        /// The payload file.
        path: PathBuf,
        /// Why reading failed.
        #[source]
        source: std::io::Error,
    },

    /// The event payload file is not valid JSON.
    #[error("failed to parse event payload {path}")]
    ParsePayload {
        /// The payload file.
        path: PathBuf,
        /// Why parsing failed.
        #[source]
        source: serde_json::Error,
    },
}

/// Failure to find the repository of a [`Context`].
#[derive(thiserror::Error, Debug, PartialEq, Eq, Clone)]
pub enum RepoError {
    /// `GITHUB_REPOSITORY` is not of the form `owner/repo`.
    #[error("GITHUB_REPOSITORY is not of the form owner/repo: {value:?}")]
    InvalidRepository {
        /// The rejected value.
        value: String,
    },

    /// Neither `GITHUB_REPOSITORY` nor the payload names the repository.
    #[error(
        "context.repo requires a GITHUB_REPOSITORY environment variable like owner/repo, or a \
         payload with the repository owner and name"
    )]
    Missing,
}

impl Context {
    /// Reads the context from the variables the runner sets in `env`, and the event payload from
    /// the file `GITHUB_EVENT_PATH` names.
    ///
    /// # Errors
    /// Returns [`ContextError::ReadPayload`] or [`ContextError::ParsePayload`] when
    /// `GITHUB_EVENT_PATH` names a file that cannot be read or is not JSON, and another variant
    /// when a variable is set to a value of the wrong kind.
    pub fn from_env(env: &impl env::Read) -> Result<Self, ContextError> {
        // A native path, which need not be Unicode to be opened.
        let payload = match env.get("GITHUB_EVENT_PATH").and_then(not_empty) {
            Some(path) => read_payload(PathBuf::from(path))?,
            None => empty_payload(),
        };
        let ref_type = var(env, "GITHUB_REF_TYPE")?
            .map(|value| match value.as_str() {
                "branch" => Ok(RefType::Branch),
                "tag" => Ok(RefType::Tag),
                _ => Err(ContextError::InvalidRefType { value }),
            })
            .transpose()?;
        Ok(Self {
            payload,
            event_name: var(env, "GITHUB_EVENT_NAME")?,
            sha: var(env, "GITHUB_SHA")?,
            r#ref: var(env, "GITHUB_REF")?,
            ref_name: var(env, "GITHUB_REF_NAME")?,
            ref_type,
            workflow: var(env, "GITHUB_WORKFLOW")?,
            action: var(env, "GITHUB_ACTION")?,
            actor: var(env, "GITHUB_ACTOR")?,
            job: var(env, "GITHUB_JOB")?,
            run_attempt: number(env, "GITHUB_RUN_ATTEMPT")?,
            run_number: number(env, "GITHUB_RUN_NUMBER")?,
            run_id: number(env, "GITHUB_RUN_ID")?,
            api_url: var(env, "GITHUB_API_URL")?
                .unwrap_or_else(|| "https://api.github.com".to_string()),
            server_url: var(env, "GITHUB_SERVER_URL")?
                .unwrap_or_else(|| "https://github.com".to_string()),
            graphql_url: var(env, "GITHUB_GRAPHQL_URL")?
                .unwrap_or_else(|| "https://api.github.com/graphql".to_string()),
            repository: var(env, "GITHUB_REPOSITORY")?,
        })
    }

    /// Returns the owner and name of the repository the run belongs to.
    ///
    /// They come from [`Self::repository`], or from `repository.owner.login` and
    /// `repository.name` of the payload when that is unset.
    ///
    /// # Errors
    /// Returns [`RepoError::InvalidRepository`] when [`Self::repository`] is not of the form
    /// `owner/repo`, and [`RepoError::Missing`] when neither source names the repository.
    pub fn repo(&self) -> Result<Repo, RepoError> {
        if let Some(repository) = &self.repository {
            let mut parts = repository.split('/');
            return match (parts.next(), parts.next(), parts.next()) {
                (Some(owner), Some(repo), None) if !owner.is_empty() && !repo.is_empty() => {
                    Ok(Repo {
                        owner: owner.to_string(),
                        repo: repo.to_string(),
                    })
                }
                _ => Err(RepoError::InvalidRepository {
                    value: repository.clone(),
                }),
            };
        }

        let owner = self.payload.pointer("/repository/owner/login");
        let repo = self.payload.pointer("/repository/name");
        match (owner.and_then(Value::as_str), repo.and_then(Value::as_str)) {
            (Some(owner), Some(repo)) => Ok(Repo {
                owner: owner.to_string(),
                repo: repo.to_string(),
            }),
            _ => Err(RepoError::Missing),
        }
    }

    /// Returns the number of the issue or pull request the run is about.
    ///
    /// The number is read from the first of the payload's `issue`, its `pull_request` and the
    /// payload itself that is present, so it is `None` for events about neither, such as `push`.
    #[must_use]
    pub fn issue_number(&self) -> Option<u64> {
        let payload = &self.payload;
        let subject = ["issue", "pull_request"]
            .into_iter()
            .filter_map(|key| payload.get(key))
            .find(|value| !value.is_null())
            .unwrap_or(payload);
        subject.get("number").and_then(Value::as_u64)
    }
}

/// Reads the variable `name`, treating an empty value as unset.
fn var(env: &impl env::Read, name: &'static str) -> Result<Option<String>, ContextError> {
    let Some(value) = env.get(name).and_then(not_empty) else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|value| ContextError::NotUnicode { name, value })?;
    Ok(Some(value))
}

fn number(env: &impl env::Read, name: &'static str) -> Result<Option<u64>, ContextError> {
    var(env, name)?
        .map(|value| {
            value.parse().map_err(|source| ContextError::InvalidNumber {
                name,
                value,
                source,
            })
        })
        .transpose()
}

/// Reads the payload file, or returns an empty payload when it does not exist.
///
/// Some self-hosted runners set `GITHUB_EVENT_PATH` without providing the file, and the rest of
/// the context is still useful there, so a missing file is reported on stdout as `@actions/github`
/// does, rather than failing.
fn read_payload(path: PathBuf) -> Result<Value, ContextError> {
    let contents = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            action_core::info!("GITHUB_EVENT_PATH {} does not exist", path.display());
            return Ok(empty_payload());
        }
        Err(source) => return Err(ContextError::ReadPayload { path, source }),
    };
    serde_json::from_str(&contents).map_err(|source| ContextError::ParsePayload { path, source })
}

fn empty_payload() -> Value {
    Value::Object(serde_json::Map::new())
}

#[cfg(test)]
mod tests {
    use super::{Context, ContextError, RefType, Repo, RepoError};
    use action_core::env::EnvMap;
    use serde_json::json;
    use similar_asserts::assert_eq as sim_assert_eq;
    use std::path::{Path, PathBuf};

    /// An event payload file, as the runner writes for each job, removed when dropped.
    struct EventFile(PathBuf);

    impl EventFile {
        fn new(contents: &str) -> Self {
            let path = std::env::temp_dir().join(format!("action-github-{}", uuid::Uuid::new_v4()));
            std::fs::write(&path, contents).expect("create event file");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for EventFile {
        fn drop(&mut self) {
            let removed = std::fs::remove_file(&self.0);
            // A second panic while a failed test unwinds would abort and hide its message.
            if !std::thread::panicking() {
                removed.expect("remove event file");
            }
        }
    }

    /// Returns a context for `payload` without any other variables.
    fn with_payload(payload: serde_json::Value) -> Context {
        Context {
            payload,
            ..Context::from_env(&EnvMap::default()).expect("empty context")
        }
    }

    #[test]
    fn from_env_reads_every_variable() {
        let event = EventFile::new(r#"{"action": "opened", "number": 7}"#);
        let env = EnvMap::from_iter([
            ("GITHUB_EVENT_PATH", event.path().as_os_str()),
            ("GITHUB_EVENT_NAME", "pull_request".as_ref()),
            (
                "GITHUB_SHA",
                "ffac537e6cbbf934b08745a378932722df287a53".as_ref(),
            ),
            ("GITHUB_REF", "refs/pull/7/merge".as_ref()),
            ("GITHUB_REF_NAME", "7/merge".as_ref()),
            ("GITHUB_REF_TYPE", "branch".as_ref()),
            ("GITHUB_WORKFLOW", "CI".as_ref()),
            ("GITHUB_ACTION", "__run".as_ref()),
            ("GITHUB_ACTOR", "octocat".as_ref()),
            ("GITHUB_JOB", "test".as_ref()),
            ("GITHUB_RUN_ATTEMPT", "2".as_ref()),
            ("GITHUB_RUN_NUMBER", "31".as_ref()),
            ("GITHUB_RUN_ID", "12345678901".as_ref()),
            ("GITHUB_API_URL", "https://ghe.example.com/api/v3".as_ref()),
            ("GITHUB_SERVER_URL", "https://ghe.example.com".as_ref()),
            (
                "GITHUB_GRAPHQL_URL",
                "https://ghe.example.com/api/graphql".as_ref(),
            ),
            ("GITHUB_REPOSITORY", "octocat/hello-world".as_ref()),
        ]);
        let context = Context::from_env(&env).expect("read context");
        sim_assert_eq!(
            context,
            Context {
                payload: json!({"action": "opened", "number": 7}),
                event_name: Some("pull_request".to_string()),
                sha: Some("ffac537e6cbbf934b08745a378932722df287a53".to_string()),
                r#ref: Some("refs/pull/7/merge".to_string()),
                ref_name: Some("7/merge".to_string()),
                ref_type: Some(RefType::Branch),
                workflow: Some("CI".to_string()),
                action: Some("__run".to_string()),
                actor: Some("octocat".to_string()),
                job: Some("test".to_string()),
                run_attempt: Some(2),
                run_number: Some(31),
                run_id: Some(12_345_678_901),
                api_url: "https://ghe.example.com/api/v3".to_string(),
                server_url: "https://ghe.example.com".to_string(),
                graphql_url: "https://ghe.example.com/api/graphql".to_string(),
                repository: Some("octocat/hello-world".to_string()),
            }
        );
    }

    #[test]
    fn from_env_without_variables() {
        // Outside a runner every value is absent, and the URLs point at github.com.
        let context = Context::from_env(&EnvMap::default()).expect("read context");
        sim_assert_eq!(
            context,
            Context {
                payload: json!({}),
                event_name: None,
                sha: None,
                r#ref: None,
                ref_name: None,
                ref_type: None,
                workflow: None,
                action: None,
                actor: None,
                job: None,
                run_attempt: None,
                run_number: None,
                run_id: None,
                api_url: "https://api.github.com".to_string(),
                server_url: "https://github.com".to_string(),
                graphql_url: "https://api.github.com/graphql".to_string(),
                repository: None,
            }
        );
    }

    #[test]
    fn from_env_treats_empty_values_as_unset() {
        let env = EnvMap::from_iter([
            ("GITHUB_EVENT_PATH", ""),
            ("GITHUB_SHA", ""),
            ("GITHUB_RUN_ID", ""),
            ("GITHUB_API_URL", ""),
        ]);
        let context = Context::from_env(&env).expect("read context");
        sim_assert_eq!(context.payload, json!({}));
        sim_assert_eq!(context.sha, None);
        sim_assert_eq!(context.run_id, None);
        sim_assert_eq!(context.api_url, "https://api.github.com");
    }

    #[test]
    fn from_env_rejects_invalid_values() {
        let env = EnvMap::from_iter([("GITHUB_RUN_NUMBER", "NaN")]);
        let result = Context::from_env(&env);
        assert!(
            matches!(
                &result,
                Err(ContextError::InvalidNumber { name: "GITHUB_RUN_NUMBER", value, .. })
                    if value == "NaN"
            ),
            "{result:?}"
        );

        let env = EnvMap::from_iter([("GITHUB_REF_TYPE", "commit")]);
        let result = Context::from_env(&env);
        assert!(
            matches!(&result, Err(ContextError::InvalidRefType { value }) if value == "commit"),
            "{result:?}"
        );

        let env = EnvMap::from_iter([("GITHUB_REF_TYPE", "tag")]);
        let context = Context::from_env(&env).expect("read context");
        sim_assert_eq!(context.ref_type, Some(RefType::Tag));
    }

    #[test]
    fn from_env_without_the_payload_file() {
        // A runner that names a payload file without providing it still yields the context.
        let path = std::env::temp_dir().join(format!("action-github-{}", uuid::Uuid::new_v4()));
        let env = EnvMap::from_iter([
            ("GITHUB_EVENT_PATH", path.as_os_str()),
            ("GITHUB_RUN_ID", "42".as_ref()),
        ]);
        let context = Context::from_env(&env).expect("read context");
        sim_assert_eq!(context.payload, serde_json::json!({}));
        sim_assert_eq!(context.run_id, Some(42));
    }

    // Windows reports reading a directory as not found, which counts as a missing payload file.
    #[cfg(unix)]
    #[test]
    fn from_env_rejects_an_unreadable_payload_file() {
        // A directory exists but cannot be read as a file.
        let path = std::env::temp_dir();
        let env = EnvMap::from_iter([("GITHUB_EVENT_PATH", &path)]);
        let result = Context::from_env(&env);
        assert!(
            matches!(
                &result,
                Err(ContextError::ReadPayload { path: err_path, .. }) if *err_path == path
            ),
            "{result:?}"
        );
    }

    #[test]
    fn from_env_rejects_an_invalid_payload_file() {
        let event = EventFile::new("{not json");
        let env = EnvMap::from_iter([("GITHUB_EVENT_PATH", event.path())]);
        let result = Context::from_env(&env);
        assert!(
            matches!(
                &result,
                Err(ContextError::ParsePayload { path, .. }) if path == event.path()
            ),
            "{result:?}"
        );
    }

    #[test]
    fn repo_from_the_repository_variable() {
        let context = Context {
            repository: Some("octocat/hello-world".to_string()),
            // The variable wins over the payload.
            ..with_payload(json!({"repository": {"owner": {"login": "other"}, "name": "other"}}))
        };
        sim_assert_eq!(
            context.repo(),
            Ok(Repo {
                owner: "octocat".to_string(),
                repo: "hello-world".to_string(),
            })
        );

        for invalid in [
            "octocat",
            "octocat/",
            "/hello-world",
            "octocat/hello-world/extra",
        ] {
            let context = Context {
                repository: Some(invalid.to_string()),
                ..with_payload(json!({}))
            };
            sim_assert_eq!(
                context.repo(),
                Err(RepoError::InvalidRepository {
                    value: invalid.to_string()
                })
            );
        }
    }

    #[test]
    fn repo_from_the_payload() {
        let context = with_payload(json!({
            "repository": {"owner": {"login": "octocat"}, "name": "hello-world"}
        }));
        sim_assert_eq!(
            context.repo(),
            Ok(Repo {
                owner: "octocat".to_string(),
                repo: "hello-world".to_string(),
            })
        );

        // A repository without an owner login does not name the repository.
        let context = with_payload(json!({"repository": {"name": "hello-world"}}));
        sim_assert_eq!(context.repo(), Err(RepoError::Missing));
        sim_assert_eq!(with_payload(json!({})).repo(), Err(RepoError::Missing));
    }

    #[test]
    fn issue_number() {
        // The issue wins over the pull request, which wins over the payload itself.
        let issue = with_payload(json!({"issue": {"number": 1}, "pull_request": {"number": 2}}));
        sim_assert_eq!(issue.issue_number(), Some(1));
        let pull_request = with_payload(json!({"pull_request": {"number": 2}, "number": 3}));
        sim_assert_eq!(pull_request.issue_number(), Some(2));
        let payload = with_payload(json!({"issue": null, "number": 3}));
        sim_assert_eq!(payload.issue_number(), Some(3));

        // A push is about no issue.
        sim_assert_eq!(
            with_payload(json!({"ref": "refs/heads/main"})).issue_number(),
            None
        );
    }
}
