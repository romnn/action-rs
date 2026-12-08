# Agent instructions

## User-facing surfaces

Every crate under `crates/` is published to crates.io.
A patch release must keep their public Rust APIs compiling for users, including the attributes and
`action.yml` manifest format the `action-derive` macro accepts.

## Changelog

A pull request with a user-facing change adds one bullet under `## Unreleased` in `CHANGELOG.md`.
Lead a breaking change with `**Breaking:**`.
CI, tooling, tests, refactors and dependency bumps get no entry.

## Design decisions

Record lasting design decisions as ADRs in `adr/`, starting the directory with the first one.
Read the relevant ones before changing an area they govern, and write a new or superseding ADR when
a change alters a recorded decision.
