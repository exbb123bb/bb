---
status: proposed
date: 2026-12-27
scope:
  - apps/bb-cli/src/ui/worktrees/summary.rs
tags: [bb, worktree, security]
author: agent:antigravity
supersedes: []
---

# Isolate worktree merge-conflict previews

## Context

The `bb ui` worktree dashboard previews merge conflicts between a selected linked worktree and the repository's main branch automatically as the user navigates rows. Running `git merge-tree --write-tree` directly against the source repository has two problems:

1. It reads the repository's `.git/config`, allowing a checkout that defines a custom `merge.<name>.driver` paired with `.gitattributes` to execute arbitrary commands without user confirmation.
2. `--write-tree` materializes simulated merge tree and blob objects inside the source repository's `.git/objects` directory even when the user never merges.

## Decision

Run `git merge-tree --write-tree --name-only --no-messages -z` inside a disposable, owner-only (`0700`) bare temporary directory (`GIT_DIR` and `GIT_OBJECT_DIRECTORY`) with a minimal generated `config`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, and the source repository's object store mounted read-only via a single Git-quoted `GIT_ALTERNATE_OBJECT_DIRECTORIES` entry. Pass resolved commit OIDs rather than short branch names.

## Rejected Alternatives

- **Run `git merge-tree --write-tree` directly in the source repository:** Rejected because it can execute untrusted merge drivers on navigation and leaves unreachable simulated merge objects in `.git/objects`.
- **Use legacy two-argument `git merge-tree <base> <branch1> <branch2>`:** Rejected because it is deprecated, lacks modern rename/directory-rename detection, and is harder to parse reliably across edge cases.

## Consequences

- **Positive:** Previewing merge conflicts never executes repository-configured merge drivers, never writes objects to the source repository, never touches any index or working tree, and protects generated blobs from other local users via `0700` directory permissions.
- **Negative:** Repositories relying on custom merge drivers can see a conservative conflict prediction compared to running `git merge` locally; policy checks such as `merge.ff=only` and target untracked-file collisions are evaluated separately as read-only checks.
