# 3. `action-io` mutates forward only, on native primitives

**Status:** accepted · **Date:** 2026-12-08

## Context

`@actions/io` copies, moves and removes with plain file-system calls: `mv` with `force` removes the destination and then renames, `cp` overwrites with `copyFile`, and links are recreated, as junctions for directories on Windows.
It promises nothing when a call fails halfway or races another writer.

A first port promised more: that a failed or contended call leaves the destination as it was.
It built that promise in user space from a pathname check, a move aside, a staged link at a temporary name and a compensating rename.
Each of those steps is itself non-atomic and depends on how a path is spelled, so every fix brought new defects: a rollback that overwrote another writer's file, a junction that a rename could not replace, a normalization that let `rm_rf("file/")` delete a file, and a FIFO open that hung a move.

## Decision

Every operation goes forward only, using the primitive whose atomicity the OS already provides.
There are no temporary names, no staging and no rollback.

- **Guarantee:** a failed `cp` or `mv` never loses or changes the source.
  A destination being replaced may be partly written or removed, as with `cp`, `mv -f` and upstream.
- **`mv`** renames first.
  Only when a directory is on either side of the collision, `Replace` was chosen, the move stays on one device and neither path contains the other, does it remove the destination and rename again.
  Every error from `mv` means the source is still at its path.
- **`cp`** checks `Skip` with `symlink_metadata`, refuses a file onto itself and a tree into itself, and then copies natively.
  A merge keeps the modes of existing directories.
- **Links:** a destination the caller names is followed, so `link` and `link/` behave alike, as upstream and GNU `cp`/`mv` do.
  Links found inside a destination tree are never followed.
  A link replaces a file or link by removing it and creating the new link at its final name, and never replaces a real directory.
- **`rm_rf`** first requires the path to resolve as written, so `file/` stays an error, and then removes it by its plain name, so `link/` removes the link and not its target.
- **Identity** is `(device, inode)` from `stat` on Unix, which never opens a file, and `same-file` on Windows, which compares file indices.
- **Windows:** junctions stay junctions and directory symlinks stay symlinks.
  Removal retries a sharing violation after 300, 600 and 900 ms, as Node does.
- **Concurrent callers are out of scope:** `Skip`, `Fail` and the identity check are check-then-act, as upstream.

## Consequences

The code is short and each failure state is the one the OS reports.

Known gaps, documented on the functions:
- a destination is lost if the final rename of a directory replacement or a link creation fails after removal;
- two callers racing on one path can overwrite each other;
- copying a directory symlink on Windows needs the symlink privilege;
- removing read-only files on FAT32 or exFAT is not ported;
- FIFOs and devices in a tree go to the native copy, which may block.

Closing the race needs platform-specific no-replace renames and a reimplemented copy; revisit only if a user needs it.

## References

- `crates/action-io/src/copy.rs`, `mv.rs`, `remove.rs`, `unix.rs`, `windows.rs`
- [`@actions/io`](https://github.com/actions/toolkit/tree/main/packages/io/src)
- Reviews of [#32](https://github.com/romnn/action-rs/pull/32)
