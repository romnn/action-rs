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

- **Guarantee:** a failed `cp` or `mv` never loses or changes a source that does not alias the destination.
  A destination being replaced may be partly written or removed, as with `cp`, `mv -f` and upstream.
  Three aliases are known limits, which upstream has too: a case-only alias on a case-insensitive volume, a hard link from the destination into the source, and a source link whose target lies in the directory being replaced.
- **`mv`** renames first.
  Only when the rename fails because the destination is a directory it cannot replace (`EEXIST`, `ENOTEMPTY` or `EISDIR` on Unix), `Replace` was chosen, the directory is no mount point and neither path contains the other, does it remove the destination and rename again.
  A directory also replaces a file this way, as upstream's `force` does; a link spelled as a directory, such as `link/`, is classified as the link and never takes this path.
  Parent directories of a destination are only created once that cannot create a directory inside the source.
  Every error from `mv` means a source that does not alias the destination is still at its path.
- **`cp`** checks `Skip` with `symlink_metadata`, refuses a file onto itself and a tree into itself before creating any directory, and then copies natively.
  A merge keeps the modes of existing directories.
- **Links:** a destination the caller names is followed, so `link` and `link/` behave alike, as GNU `cp`/`mv` do.
  For `cp` that matches upstream; for `mv` it is this port's decision, as upstream with `force` replaces a plain destination link.
  Links found inside a destination tree are never followed, neither for a directory nor for a file of the tree.
  A link replaces a file or link by removing it and creating the new link at its final name, and never replaces a real directory, itself, or an entry its chain of links leads through.
- **`rm_rf`** requires a path spelled with a trailing separator or `.` to resolve as written, so `file/` stays an error, and then removes it by its plain name, so `link/` removes the link and not its target.
- **Identity** is `(device, inode)` from `stat` on Unix, which never opens a file, and `same-file` on Windows, which compares file indices.
  A failed identity lookup is an error, never "a different file".
- **Windows:** junctions stay junctions and directory symlinks stay symlinks.
  A junction whose kind cannot be read is an error, never copied as another kind.
  Removal, including its first lookup, retries a sharing violation after 300, 600 and 900 ms, as Node does.
- **Concurrent callers are out of scope:** `Skip`, `Fail` and the identity check are check-then-act, as upstream.

## Consequences

The code is short and each failure state is the one the OS reports.

Known gaps, documented on the functions:
- a destination is lost if the final rename of a directory replacement or a link creation fails after removal;
- two callers racing on one path can overwrite each other;
- copying a directory symlink on Windows needs the symlink privilege;
- removing read-only files on FAT32 or exFAT is not ported;
- FIFOs and devices in a tree go to the native copy, which may block;
- the source-link check follows the chain of links and the directories on its paths, but not links met in the middle of a path, so a source reaching the destination through such a link is an aliasing case like those above;
- the mount-point check compares devices, so a bind mount on the same device is not recognized, and on Windows a rename the source's permissions forbid looks like a directory collision; either can let the fallback remove the destination before the final rename fails.

Closing the race needs platform-specific no-replace renames and a reimplemented copy; revisit only if a user needs it.

## References

- `crates/action-io/src/copy.rs`, `mv.rs`, `remove.rs`, `unix.rs`, `windows.rs`
- [`@actions/io`](https://github.com/actions/toolkit/tree/main/packages/io/src)
- Reviews of [#32](https://github.com/romnn/action-rs/pull/32)
