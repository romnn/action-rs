//! Parses realistic manifests of every `runs` form from files.

use action_model::{
    Branding, Color, Composite, Docker, Input, JavaScript, Manifest, Node, Output, Runs,
};
use indexmap::IndexMap;
use serde_yaml::Value;
use similar_asserts::assert_eq as sim_assert_eq;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

fn input(description: &str) -> Input {
    Input {
        description: Some(description.to_string()),
        required: None,
        default: None,
        deprecation_message: None,
    }
}

fn output(description: &str) -> Output {
    Output {
        description: Some(description.to_string()),
        value: None,
    }
}

#[test]
fn parses_a_javascript_action() {
    let manifest = Manifest::from_path(fixture("javascript.yml")).expect("parse manifest");
    let expected = Manifest {
        name: "Setup tool".to_string(),
        description: "Downloads a tool and adds it to the PATH".to_string(),
        author: Some("Octo Org".to_string()),
        inputs: IndexMap::from([
            (
                "version".to_string(),
                Input {
                    required: Some(true),
                    ..input("Version of the tool to install")
                },
            ),
            (
                "token".to_string(),
                Input {
                    required: Some(false),
                    default: Some("${{ github.token }}".to_string()),
                    ..input("GitHub token for downloading releases")
                },
            ),
            (
                // The unquoted `true` default reads as the string the runner passes on.
                "cache".to_string(),
                Input {
                    default: Some("true".to_string()),
                    ..input("Cache the download")
                },
            ),
            (
                "architecture".to_string(),
                Input {
                    deprecation_message: Some(
                        "The architecture is detected from the runner".to_string(),
                    ),
                    ..input("Architecture of the tool")
                },
            ),
        ]),
        outputs: IndexMap::from([
            ("path".to_string(), output("Path of the installed tool")),
            (
                "cache-hit".to_string(),
                output("Whether the tool came from the cache"),
            ),
        ]),
        runs: Runs::JavaScript(JavaScript {
            using: Node { major: 24 },
            main: "dist/main/index.js".to_string(),
            pre: Some("dist/pre/index.js".to_string()),
            pre_if: Some("runner.os == 'Linux'".to_string()),
            post: Some("dist/post/index.js".to_string()),
            post_if: Some("success()".to_string()),
        }),
        branding: Some(Branding {
            icon: Some("download-cloud".to_string()),
            color: Some(Color::Blue),
        }),
    };
    sim_assert_eq!(manifest, expected);

    // Inputs and outputs keep manifest order, which `IndexMap` equality ignores.
    let inputs: Vec<&str> = manifest.inputs.keys().map(String::as_str).collect();
    sim_assert_eq!(inputs, ["version", "token", "cache", "architecture"]);
    let outputs: Vec<&str> = manifest.outputs.keys().map(String::as_str).collect();
    sim_assert_eq!(outputs, ["path", "cache-hit"]);
}

#[test]
fn parses_a_composite_action() {
    let manifest = Manifest::from_path(fixture("composite.yml")).expect("parse manifest");
    sim_assert_eq!(
        manifest.outputs.get("report"),
        Some(&Output {
            description: Some("Path of the test report".to_string()),
            value: Some("${{ steps.test.outputs.report }}".to_string()),
        })
    );
    sim_assert_eq!(
        manifest.branding,
        Some(Branding {
            icon: Some("check-circle".to_string()),
            color: Some(Color::Green),
        })
    );

    // Steps keep every key as written, whichever kind of step they are.
    let Runs::Composite(Composite { steps }) = manifest.runs else {
        panic!("expected a composite action, got {:?}", manifest.runs);
    };
    let [cache, test] = steps.as_slice() else {
        panic!("expected two steps, got {steps:?}");
    };
    sim_assert_eq!(cache.get("uses"), Some(&Value::from("actions/cache@v4")));
    let keys: Vec<&str> = test.keys().filter_map(Value::as_str).collect();
    sim_assert_eq!(
        keys,
        [
            "name",
            "id",
            "if",
            "shell",
            "working-directory",
            "continue-on-error",
            "env",
            "run"
        ]
    );
    sim_assert_eq!(test.get("continue-on-error"), Some(&Value::Bool(true)));
}

#[test]
fn parses_a_docker_action() {
    let manifest = Manifest::from_path(fixture("docker.yml")).expect("parse manifest");
    // Unquoted scalars in `args` and `env` read as their text, such as `2` and `false`.
    let expected = Runs::Docker(Docker {
        image: "Dockerfile".to_string(),
        args: vec![
            "--severity".to_string(),
            "${{ inputs.severity }}".to_string(),
            "2".to_string(),
        ],
        env: IndexMap::from([
            ("SHELLCHECK_OPTS".to_string(), "-e SC1091".to_string()),
            ("COLOR".to_string(), "false".to_string()),
        ]),
        entrypoint: Some("/entrypoint.sh".to_string()),
        pre_entrypoint: Some("/setup.sh".to_string()),
        post_entrypoint: Some("/cleanup.sh".to_string()),
        pre_if: Some("runner.os == 'linux'".to_string()),
        post_if: Some("always()".to_string()),
    });
    sim_assert_eq!(manifest.runs, expected);
    sim_assert_eq!(
        manifest.branding.and_then(|branding| branding.color),
        Some(Color::GrayDark)
    );
}

#[test]
fn parses_the_derive_example_manifest() {
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "..",
        "action-core",
        "examples",
        "myaction.yml",
    ]
    .iter()
    .collect();
    let manifest = Manifest::from_path(path).expect("parse manifest");

    sim_assert_eq!(manifest.name, "publish crates");
    sim_assert_eq!(manifest.description, "Publish crates on crates.io");
    sim_assert_eq!(
        manifest.author.as_deref(),
        Some("romnn <contact@romnn.com>")
    );
    sim_assert_eq!(
        manifest.branding,
        Some(Branding {
            icon: Some("box".to_string()),
            color: Some(Color::Orange),
        })
    );
    let inputs: Vec<&str> = manifest.inputs.keys().map(String::as_str).collect();
    sim_assert_eq!(
        inputs,
        [
            "version",
            "token",
            "path",
            "include",
            "exclude",
            "extra-args",
            "registry-token",
            "dry-run",
            "publish-delay",
            "no-verify",
            "resolve-versions",
        ]
    );
    sim_assert_eq!(
        manifest.inputs.get("dry-run"),
        Some(&Input {
            default: Some("false".to_string()),
            ..input("This will perform all checks without publishing the package")
        })
    );
    sim_assert_eq!(
        manifest.runs,
        Runs::JavaScript(JavaScript {
            using: Node { major: 16 },
            main: "dist/index.js".to_string(),
            pre: None,
            pre_if: None,
            post: None,
            post_if: None,
        })
    );
}
