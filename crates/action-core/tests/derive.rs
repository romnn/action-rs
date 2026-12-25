//! Reads inputs through the code the `Action` derive generates.

use action_core::env::EnvMap;
use action_core::{Action, Parse as _};
use similar_asserts::assert_eq as sim_assert_eq;

#[derive(Action)]
#[action = "examples/myaction.yml"]
struct MyAction;

/// The runner has filled in the defaults the manifest declares, so an empty input is one the
/// workflow emptied, or whose default is an expression that gave nothing.
#[test]
fn reads_an_empty_input_as_unset_despite_its_default() {
    let env = EnvMap::from_iter([("INPUT_TOKEN", ""), ("INPUT_DRY-RUN", "true")]);
    let inputs = MyAction::parse_from(&env);

    sim_assert_eq!(inputs.get(&MyActionInput::Token), Some(&None));
    sim_assert_eq!(MyAction::token::<String>(&env), Ok(None));
    // An input without a variable is unset too.
    sim_assert_eq!(inputs.get(&MyActionInput::Path), Some(&None));

    sim_assert_eq!(
        inputs.get(&MyActionInput::DryRun),
        Some(&Some("true".to_string()))
    );
    sim_assert_eq!(MyAction::dry_run::<bool>(&env), Ok(Some(true)));
}
