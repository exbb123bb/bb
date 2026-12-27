---
status: proposed
date: 2026-12-26
scope:
  - crates/bb-core/src/worktree/conflicts.rs
tags: [bb, worktree]
author: agent:antigravity
supersedes: []
---

# Isolate worktree conflict simulations and cache results in versioned JSON

## Context

`bb wt conflicts` must detect predicted merge conflicts across parallel Git worktrees—including uncommitted tracked edits and staged additions—without mutating any checkout, real index, or repository object database, and while keeping `bb worktree` independent of `reviews.sqlite`.

## Decision

1. **Isolated snapshots and object sandbox:** Build each dirty worktree's tracked snapshot from a temporary copy of its active index (preserving index timestamps and flattening split indexes with `core.splitIndex=false`) using `git add -u`, `git write-tree`, and a synthetic `git commit-tree` parented on `HEAD`. Redirect all temporary object writes to a per-run temporary `GIT_OBJECT_DIRECTORY` that references the repository's real object store through `info/alternates` (avoiding `GIT_ALTERNATE_OBJECT_DIRECTORIES` colon-separator issues), and pass `--no-optional-locks` and `-c gc.auto=0` on Git plumbing invocations.
2. **Merge simulation:** Filter worktree pairs by overlapping changed paths, file/directory prefix collisions, and directory-rename candidates, then run `git merge-tree --write-tree -z --name-only --messages` against the snapshot commits. Parse both unmerged entries and structured `CONFLICT` message records so relocated structural conflicts map back to their original paths. Report missing history, unresolved index conflicts, and unsupported Git versions as `unknown`.
3. **Versioned JSON cache:** Persist definitive (`clean` / `conflict`) simulation outcomes per repository under `~/.local/state/bb/worktree-conflicts/<repo-hash>.json`, keyed symmetrically by merge base(s), both snapshot trees (and heads for multi-base merges), and a fingerprint of effective merge/diff/attributes configuration. Use file-locked read-merge-write with LRU eviction (512 entries), never cache `unknown` outcomes, and bypass caching when external `merge.*.driver` commands are configured.

## Rejected Alternatives

- **Writing snapshot trees and merge trees into the real `.git/objects`:** Rejected because repeated read-only conflict checks would accumulate loose dangling objects in the repository's object database.
- **Storing the conflict cache in `reviews.sqlite`:** Rejected to preserve the architectural invariant that `bb worktree` operates solely on Git and the filesystem without touching SQLite.
- **Running `git merge` in a temporary worktree checkout:** Rejected because checking out working trees is slow and unnecessary when `git merge-tree --write-tree` performs ORT merges in-memory/object-only.

## Consequences

- **Positive:** Zero mutation to any checkout, real index, split-index backing store, or repository object database; fast repeat runs; stays independent of SQLite; handles paths with colons and non-UTF-8 bytes.
- **Negative:** Requires Git 2.38+ for `git merge-tree --write-tree` (older versions degrade gracefully to `unknown`), and repositories with external `merge.*.driver` commands skip persistent caching.
