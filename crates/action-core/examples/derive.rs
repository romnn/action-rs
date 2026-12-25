//! Derives typed accessors for the inputs declared in `myaction.yml` and reads them.

use action_core::{Action, Parse, env, input::ParseInput};
use std::collections::HashMap;

#[derive(Action)]
#[action = "./examples/myaction.yml"]
struct MyAction {}

fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;

    // Metadata from the manifest
    println!(
        "{} by {:?}: {}",
        MyAction::NAME,
        MyAction::AUTHOR,
        MyAction::DESCRIPTION
    );

    // Parse all values into a map
    let inputs: HashMap<MyActionInput, Option<String>> = MyAction::parse();
    println!("{inputs:?}");

    // Parse a single value as type T
    let resolve_versions: Option<bool> = MyAction::resolve_versions::<bool>(&env::OsEnv)?;
    println!("{resolve_versions:?}");

    // Parse a single value by its name.
    // This is not recommended, because changes to the action.yml file go unnoticed.
    let value: Option<String> = env::OsEnv.parse_input::<String>("input name")?;
    println!("{value:?}");

    Ok(())
}
