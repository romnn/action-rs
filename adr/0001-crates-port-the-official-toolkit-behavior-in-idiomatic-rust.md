# 1. The crates port the official toolkit's behavior in idiomatic Rust

**Status:** accepted · **Date:** 2026-12-08

## Context

The workspace is a Rust version of GitHub's `@actions/*` TypeScript packages.
Users choose it to write actions in Rust, and they compare its behavior with the packages they know: log commands, file commands, inputs, job summaries, process execution, globbing and `hashFiles`.
A line-by-line port would carry Node idioms that do not fit Rust: option bags of booleans, a mutable process environment, exceptions, Node streams and event-loop workarounds.
A free reinterpretation would break the behavior users rely on, such as the format of a file command or the digest `hashFiles` produces.

## Decision

Each crate mirrors the observable behavior of one official package and shapes its API in idiomatic Rust.

- **Behavior follows the reference:** formats, protocols, defaults, edge cases and error conditions.
  Where the reference is ambiguous or two references disagree, the crate names the one it follows, with its version, in its crate docs.
- **The API is Rust's own:**
  - typed values instead of strings, numbers or `bool` flags wherever the reference uses a closed set;
  - by-value builders where options abound;
  - typed `thiserror` errors, and no panics in library code;
  - async on tokio where the reference is asynchronous for I/O.
- **The environment is passed in** as `&impl action_core::env::Read`.
  No crate reads or mutates the process environment behind the caller's back.
- **Deviations are deliberate and documented:** where following the reference would lose data, be unsound or depend on a Node detail, the crate does better and lists the difference in its docs and the changelog.
- **Node-only and deprecated features are left out**, such as `windowsVerbatimArguments`, Node streams or the command-line string parser of `@actions/exec`.
- **A crate ships only when it ports its package.**
  An empty placeholder crate is not published.

Reviews check a crate against its reference package and against these rules.

## Consequences

Users can move an action from TypeScript to Rust without relearning behavior, and tests can compare against the reference directly, as `action-glob` does with the runner's `hashFiles` script.
Each crate carries a list of deviations that has to stay true as the reference evolves.
Revisit a crate's reference version when GitHub changes the package or the runner in a way users notice.

## References

- [`actions/toolkit` packages](https://github.com/actions/toolkit/tree/main/packages)
- `crates/action-core/src/env.rs`
- The crate docs of every crate under `crates/`
