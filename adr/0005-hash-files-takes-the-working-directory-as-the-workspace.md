# 5. `hash_files` takes the working directory as the workspace

**Status:** accepted · **Date:** 2026-12-25

## Context

[ADR 4](0004-glob-mirrors-actions-glob-and-hash-files-the-runner.md) made the workspace of `hash_files` default to `GITHUB_WORKSPACE`, as `@actions/glob` does, and to the working directory only without it.
Relative patterns are rooted at the working directory, which the operating system reports with symbolic links resolved, while `GITHUB_WORKSPACE` keeps them.
On a self-hosted runner whose work directory is a link, no match was below the workspace, and `hash_files` returned `None` where the runner returns a hash.

## Decision

The workspace is the working directory unless `HashFilesOptions::workspace` sets it, as in the runner, whose script takes its working directory for both.

## Consequences

`hash_files` gives the runner's hash however links lead to the workspace.
An action whose working directory is not the workspace sets the `workspace` option.
So does one whose absolute patterns spell the workspace with a link, for which the runner finds nothing either.

## References

- `crates/action-glob/src/hash_files.rs`
- [#45](https://github.com/romnn/action-rs/issues/45)
