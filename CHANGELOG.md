# Changelog

## Unreleased

- **`action-glob` ports `@actions/glob` 0.7.0**: `action_glob::Globber` finds the paths that
  match multi-line patterns with `*`, `?`, `[...]` and `**`, `!` negation, `#` comments and `~`,
  either all at once with `glob` or one at a time with `walk`.
  It does not support POSIX classes such as `[[:alpha:]]`, matches `?` against a Unicode scalar
  value instead of a UTF-16 code unit, reads `~` only from the environment it is given, and
  differs on Windows for a few case mappings and for UNC roots.
- **`action_glob::hash_files` computes the hash of the `hashFiles()` expression of runner
  v2.338.2**, which cache keys depend on.
  To reproduce the runner, turn off following symbolic links and run with the workspace as the
  working directory.
  The hash differs from the runner's when a pattern has a reversed range such as `[z-a]`, which
  the runner reads as literal text, or `[!]` or `[^]`, which the runner reads as any character.
  It also differs when a matched path leaves the workspace through `..`, which the runner still
  hashes, and wherever the globber differs from `@actions/glob`.
  Like the runner, and unlike `@actions/glob`, it takes the working directory as the workspace
  instead of `GITHUB_WORKSPACE`, unless the `workspace` option sets another.
- **Breaking: the placeholder `add` function of `action-glob` is removed.**
- **`action_model::Manifest` models an action's metadata file**, `action.yml` or `action.yaml`,
  parsed from a string with `str::parse` or from a file with `Manifest::from_path`.
  It keeps inputs and outputs in manifest order, types `runs` as a JavaScript, composite or Docker
  action, and types the branding color and the Node.js version of `using`.
  `using` is compared without regard to case as the runner does, and any `nodeN` is read so a
  manifest for a runtime newer than the model still parses.
- **Breaking: the placeholder `add` function of `action-model` is removed.**
- **Breaking: the `Action` derive reads its manifest with `action-model`**, so a manifest without
  `runs`, with an unknown `using`, or with a branding color GitHub does not offer is a compile
  error.
- **`action_exec::Exec` runs a command line tool**, as `exec` and `getExecOutput` of
  `@actions/exec` do.
  It looks the tool up in `PATH`, and in `PATHEXT` on Windows, echoes the command line, forwards
  or captures the output, passes it to listeners in chunks or whole lines, writes input to stdin,
  and fails with an `ExecError` carrying the exit status on a non-zero exit code or, when asked,
  on output to stderr.
  Unlike `getExecOutput`, a failed `Exec::output` returns what the tool wrote in that error.
  Like the `delay` option, `Exec::stream_close_timeout` bounds how long output is still read after
  the tool exits, 10 seconds by default.
- **Breaking: the placeholder `add` function of `action-exec` is removed.**
- **`action-io` ports `@actions/io`**: `cp`, `mv`, `rm_rf` and `mkdir_p` copy, move and remove
  files and directory trees on tokio, while `which` and `find_in_path` find a tool in the `PATH`
  of a given environment, with `PATHEXT` on Windows.
  Unlike those of `@actions/io`, the paths they return are absolute, and outside Windows the
  system decides whether a file may be executed, so a tool the user may only run through a
  supplementary group is found too.
- **Breaking: the placeholder `add` function of `action-io` is removed.**
- **`set_secret` always writes its command at the start of a line**, ending an unfinished line of
  earlier output first.
  The runner otherwise prints the secret to the log and does not mask it.
- **`set_output` sets an output of the step**, through the file `GITHUB_OUTPUT` names or the
  legacy `set-output` command.
- **Breaking: inputs are trimmed of surrounding whitespace**, as `getInput` of `@actions/core`
  does by default, so an input of only whitespace reads as unset.
- **Breaking: `input::get_multiline` trims each line and leaves out blank lines**, where
  `getMultilineInput` of `@actions/core` keeps a line of only whitespace as an empty one.
- **`ParseInput::parse_required_input` parses an input that must be set**, returning
  `RequiredInputError::Missing` when it is not.
  Unlike `@actions/core`, an input of only whitespace counts as not set.
- **`summary::Summary` builds a job summary** from headings, lists, tables, code blocks, images
  and other elements, and writes it to the file `GITHUB_STEP_SUMMARY` names, while
  `summary::clear` empties that file.
  The width and height of `summary::ImageOptions` are public.
- **`action_github::context::Context` reads the context of a workflow run**: its event payload,
  ref, run numbers and API URLs, and the repository and issue number it is about.
- **Breaking: the placeholder `add` function of `action-github` is removed.**
- **File commands end each record with the platform line ending**, so a value ending in `\r`
  keeps it on Windows, and an empty `GITHUB_*` variable selects the legacy command as it does
  in `@actions/core`.
- **Breaking: `FileCommandError::Io` names the command file that cannot be written.**
- **Breaking: the `Action` derive names an input's function in `snake_case` and its variant in
  `UpperCamelCase`, keeping keywords as raw identifiers**, so `registryToken` becomes
  `registry_token()`, `HTTP-token` becomes `HttpToken`, and `type` becomes `r#type()` instead of
  `type_()`.
  Inputs named after keywords such as `gen` or `self`, or named `err`, now compile.
  Inputs named `parse`, `parse_from` or `default`, which would shadow the methods of `Parse` and
  `Default`, and inputs that get the same function or variant, such as `APIToken` and
  `api-token`, are a compile error naming both.
- **Breaking: the `Action` derive generates the `NAME`, `DESCRIPTION` and `AUTHOR` constants**
  instead of the `name()`, `description()` and `author()` functions, so inputs with those names
  compile.
  `AUTHOR` is an `Option`, so a manifest without `author`, which GitHub allows, compiles, while a
  manifest without `name` or `description`, which GitHub requires, is a compile error naming the
  missing key.
  Inputs whose generated accessor or variant clashes with another, such as `my-input` and
  `my_input`, or with `inputs()`, are a compile error naming both.
- **Breaking: `export_var` and `add_path` no longer change the environment they are given**,
  unlike `exportVariable` and `addPath` of `@actions/core`.
  Changing the process environment is undefined behavior outside Windows while another thread
  reads it.
  They only pass the change to later steps, so the current process, the children it spawns, and an
  `EnvMap` in tests do not see it.
  Pass a value on directly, for example with `std::process::Command::env`, and run a tool from an
  added directory by its full path.
  Both take only an `env::Read`, and `env::OsEnv` no longer implements `env::Write`.
- **Breaking: file commands write to the file the given environment names.**
  `issue_file_command` takes the environment as its first argument, and
  `FileCommandError::Missing` no longer carries a `source`.
- **Breaking: input names map to environment variables exactly as the runner sets them.**
  Spaces become `_` and all letters are uppercased, so `my input` is read from `INPUT_MY_INPUT`,
  and a name starting with `INPUT_` gets the prefix like any other.
- **Breaking: workflow commands escape their message**, so a message with a newline or `%`
  reaches the runner intact.
  Pass raw values, also to `set_secret`: a message escaped with `utils::escape_data` beforehand
  is now escaped twice.
- **Properties with empty values no longer leave stray commas** in workflow commands.
- **Breaking: `Parse::parse` and `Parse::parse_from` no longer fall back to the default an input
  has in the manifest**, so an input the workflow sets to an empty value is `None`, as the input's
  generated function already returned, and never the text of a default such as
  `${{ github.token }}`.
  The runner passes the defaults to JavaScript and Docker actions itself.
  A composite action passes each input, its default included, to the step that reads it, as in
  `INPUT_TOKEN: ${{ inputs.token }}`.
- **Breaking: the functions the `Action` derive generates for inputs, `get_state` and `is_debug`
  take the environment to read**, so `MyAction::dry_run::<bool>()` becomes
  `MyAction::dry_run::<bool>(&OsEnv)`, and a test can pass an `EnvMap`.
- **Changing the manifest of an `Action` derive rebuilds the crate.**
- **The `Action` derive reports a missing or malformed `#[action]` attribute, or an unreadable
  manifest, as a compile error** pointing at the attribute or the type, instead of panicking in
  the compiler.
- **Code generated by the `Action` derive is documented**, so crates that deny `missing_docs`
  accept it.

## v0.0.13

- **Input names are ASCII-uppercased again**, so `my-input` is read from `INPUT_MY-INPUT`.
  Spaces in a name are still not replaced with `_`.
- **A name that already starts with `INPUT_` keeps the rest of its name** on Unix, instead of
  turning into `INPUT_INPUT_`.

## v0.0.12

- **`action-core` compiles on non-Unix targets such as Windows again.**

## v0.0.11

- **Breaking: the `serde` feature of `action-core` is removed**, together with
  `EnvMap::from_reader` and its `FromStr` implementation.
- **Breaking: `EnvMap` collects from any pair of `Into<OsString>` keys and values**, so a call
  that relied on inferring `OsString` from `.into()`, such as
  `EnvMap::from_iter([("A".into(), "a".into())])`, needs its types spelled out.

## v0.0.10

- **Code generated by the `Action` derive compiles without importing `ParseInput`.**

## v0.0.9

The first release that publishes every crate, and the first `action-core` release with the
changes of v0.0.8.

- **Inputs parse as `usize`.**
- **Breaking: `input::ParseError` gains the `Int` variant and no longer implements `Hash`.**

## v0.0.8

Published only `action-io`, `action-model` and `action-tool-cache`.

- **Breaking: `action-core` is split into the `env`, `input`, `summary` and `utils` modules.**
  Environment access goes through the `env::Read` and `env::Write` traits, implemented by
  `env::OsEnv` for the process and `env::EnvMap` for tests, and `Read::get` returns an
  `Option<OsString>`.
  `env::Env` and `env::ENV` are removed.
- **Breaking: inputs are read through the `GetInput`, `ParseInput` and `SetInput` traits** on any
  environment, replacing `get_input`, `get_input_from`, `get_raw_input` and
  `get_multiline_input`.
  Custom input types implement `input::Parse`, which takes an `OsString`.
- **Breaking: `input_env_var` is now `input::env_var_name`, which no longer uppercases the name**
  or replaces its spaces, so `my-input` is looked up as `INPUT_my-input`.
- **Breaking: `export_var`, `add_path` and `save_state` take the environment to use.**
- **`action-core` no longer compiles on Windows.**
- **The crates use the 2024 edition**, and `action-model` is added as a placeholder.

## v0.0.7

Published only `action-core` and `action-derive`.

- **The `Action` derive generates working code for `action-core`.**
- **Breaking: `Parse::parse()` reads the process environment, and `Parse::parse_from(&env)` reads
  any environment.**
  Calls of `Parse::parse(&env)` become `Parse::parse_from(&env)`, and implementations provide
  `parse_from`.
- **An example shows the derive on an `action.yml` manifest.**

## v0.0.6

The first release of `action-core`, published together with `action-derive`, which it re-exports
behind its `derive` feature.

## v0.0.5

Not published.

## v0.0.4

Not published.
The placeholder crates stay unpublished until v0.0.8.

## v0.0.3

Published only `action-artifact`, `action-github`, `action-glob`, `action-http-client` and
`action-io`, with no user-facing changes.

## v0.0.2

Published only `action-artifact`, `action-exec`, `action-github`, `action-glob` and `action-io`,
the placeholders for the rest of the GitHub Actions toolkit.
`action-core` received these changes, but they first reached crates.io in v0.0.6:

- **Breaking: the environment and summary items lose their prefixes**: `ReadEnv`, `WriteEnv` and
  `ParseEnv` are `env::Read`, `env::Write` and `env::Parse`, `StdEnv` is `env::Std`, the summary
  constants drop `SUMMARY_`, and `SummaryTableCell` and `SummaryImageOptions` are
  `summary::TableCell` and `summary::ImageOptions`.
  `Env` is no longer re-exported at the crate root, and `Env::from_str` is its `FromStr`
  implementation.
- **Breaking: `issue` takes `&Command`, `export_var` and `save_state` return `CommandError`**, and
  `CommandBuilder`, `issue_level`, the group helpers, `set_secret` and `export_var` take
  `Into<String>` values.
- **Breaking: `add_path` returns `AddPathError` when the file command fails** instead of
  panicking, and `append_to_path` is no longer public.
- **An explicitly empty input counts as unset.**

## v0.0.1

Published only `action-derive`, the `Action` derive for the not yet published `action-core`.
