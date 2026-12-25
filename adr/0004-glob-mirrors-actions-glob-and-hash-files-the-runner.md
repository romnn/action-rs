# 4. `Globber` mirrors `@actions/glob` 0.7.0, and `hash_files` matches the runner

**Status:** accepted, except for the default workspace, which [ADR 5](0005-hash-files-takes-the-working-directory-as-the-workspace.md) replaces · **Date:** 2026-12-08

## Context

`action-glob` ports `@actions/glob`, whose `hashFiles` computes the same hash as the `hashFiles()` expression of a workflow.
Users put that hash in cache keys, and a cache key computed by an action must equal the one the workflow computes with `${{ hashFiles(...) }}`, or the cache misses.
The expression is evaluated by a script bundled with the runner, not by the published package.

The two references disagree.
Runner v2.338.2 bundles the pattern code of `@actions/glob` with minimatch 3, while the published `@actions/glob` 0.7.0 uses minimatch 10.
Minimatch 3 reads a bracket expression with a reversed range, such as `[z-a]`, as its literal text, and `[!]` and `[^]` as any one character.
Minimatch 10 matches nothing for a reversed range, and reads `[!]` and `[^]` as their literal text, such as a file named `[!]`.
The runner also does not follow symbolic links by default, and takes its working directory as the workspace.

Search roots decide the order of the walk, and with it the hash.
`@actions/glob` infers them with its own parser, which reads some bracket expressions differently from minimatch, so the port must infer them the same way to produce the same order.

## Decision

`Globber` mirrors `@actions/glob` 0.7.0: its pattern syntax, matching, search roots, walk order and options.
`hash_files` produces the hash of the `hashFiles()` expression of runner v2.338.2.

- **Search roots** are inferred with a port of the official search-path parser, while names are matched with minimatch 10 semantics, so the walk visits paths in the order of both references.
- **Hash differences from the runner** are documented in the crate docs and the changelog, each with the files it adds or drops:
  - a reversed range such as `[z-a]` matches nothing here and its literal text in the runner;
  - `[!]` and `[^]` match their literal text here, and nothing when they set the search path themselves, where the runner reads them as any one character;
  - `hash_files` follows symbolic links by default, as `@actions/glob` does, where the runner does not;
  - the workspace is `GITHUB_WORKSPACE`, then the working directory, where the runner uses its working directory;
  - a matched path whose `..` components leave the workspace is outside it, where the runner compares text and hashes it.
- **Globber differences from `@actions/glob`** are documented in the crate docs: POSIX classes are not supported, `?` counts Unicode scalar values instead of UTF-16 code units, `~` reads only the environment it is given, and Windows differs for a few case mappings and for UNC roots.
- **Reproducing the runner:** turn off `HashFilesOptions::follow_symbolic_links`, unless the expression passes `--follow-symbolic-links`, and call `hash_files` from a process whose working directory is the workspace.

## Consequences

A cache key from `hash_files` equals the workflow's for every pattern outside the documented differences, when called as the runner calls it.
The defaults stay those of `@actions/glob`, so the runner's hash needs one option and the right working directory.
Patterns with reversed ranges or `[!]` hash differently from the runner; supporting both minimatch versions was rejected as not worth a second matcher.
The native enumeration order on Windows is taken to be the order libuv returns there, which is unverified on a Windows runner.
A new runner release that changes its bundled matcher needs this decision revisited.

## References

- `crates/action-glob/src/lib.rs`, `pattern.rs`, `globber.rs`, `hash_files.rs`
- [`@actions/glob` 0.7.0](https://registry.npmjs.org/@actions/glob/-/glob-0.7.0.tgz)
- [Runner v2.338.2 `hashFiles` script](https://github.com/actions/runner/blob/v2.338.2/src/Misc/layoutbin/hashFiles/index.js)
- Reviews of [#35](https://github.com/romnn/action-rs/pull/35)
