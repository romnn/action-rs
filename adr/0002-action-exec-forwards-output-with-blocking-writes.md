# 2. `action-exec` forwards output with blocking writes and resolves tools to absolute paths

**Status:** accepted · **Date:** 2026-12-08

## Context

`@actions/exec` echoes a tool's output to the action's own stdout and stderr, which the runner reads into the job log, and resolves the tool through `PATH` before starting it.
Node buffers writes to its own stdout without limit, so a slow log reader never stalls the child.

The Rust port first wrote to its own stdout with tokio's asynchronous writers so that a stalled log reader could not stall draining the child.
That made forwarding a separate lifetime from the call: a slow reader could truncate a capture that otherwise succeeded, and a cancelled write kept a blocking worker alive that delayed runtime shutdown.

Lookup first returned the joined `PATH` candidate, which is relative when the `PATH` entry is relative, and then launched it from the tool's own working directory, where it could name a different file.

## Decision

- **Forwarding is a plain blocking write** of each chunk to our own stdout or stderr, inline in the task that drives the process.
  While our own stdout is blocked, the tool stalls too.
  The runner always drains the log, so this matters only for unusual redirection, and the `Exec` docs say so.
- **Capture completeness depends only on the child's pipes:** output ends at end-of-file or at the post-exit deadline, 10 seconds by default as in the reference, configurable with `Exec::stream_close_timeout`.
- **Lookup, which is `action_io::which`, returns absolute paths**, resolving relative `PATH` entries against the process's current directory, where they were checked.
  On Unix a candidate must be executable by the effective user, checked with `faccessat` and `AT_EACCESS`, or by the real user where that check cannot run, such as without `faccessat2`.
- **Cancellation kills the direct child only.**

## Consequences

Forwarding has one owner and no task that can outlive the call.
Known gaps:
- on Windows a descendant that keeps the pipes open past the deadline keeps a blocking read alive until it exits (#34).

Revisit forwarding only if actions need to run with a log reader that can stall.

## References

- `crates/action-exec/src/lib.rs`, `pipes.rs`, `console.rs`
- `crates/action-io/src/which.rs`, `unix.rs`
- [`@actions/exec`](https://github.com/actions/toolkit/tree/main/packages/exec/src)
- Reviews of [#33](https://github.com/romnn/action-rs/pull/33)
