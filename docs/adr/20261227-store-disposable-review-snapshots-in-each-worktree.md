---
status: proposed
date: 2026-12-27
scope:
  - crates/bb-core/src/store/**
  - crates/bb-core/src/worktree/**
  - apps/bb-cli/src/ui/**
tags: [storage, worktree, reviews]
author: agent:codex
supersedes: []
---

# Store disposable review snapshots in each worktree

## Context

The machine-wide database retained findings after checkout removal. The CLI and TUI still need to coordinate parallel reviewers, reject stale edits and confirm terminal launches. Git already records the linked checkouts.

## Decision

Use Git to discover worktrees. Expose a local UUID when available and keep listing read-only. Exclude the root `.bb/` from worktree copies. Store findings as immutable Markdown documents under the comparison scope, with structured frontmatter for lossless round trips. Validate digests on read. Hold a directory lock during mutations and publish a new JSON manifest after its documents. Only a matching live lease can replace results. Cancellation removes ownership immediately. Claims match both content and decision versions.

Keep profiles and temporary launch tickets in the main checkout's ignored state directory. Cache conflict simulations in the common Git directory using the existing cache keys and eviction policy. This changes the location described in the earlier conflict cache proposal. The shared job history proposal is unnecessary for current review operations.

## Rejected Alternatives

- A machine-wide registry duplicates Git discovery and requires cleanup after external worktree removal.
- In-place edits of multiple findings can expose partial reviews after an interrupted write.
- Per-checkout SQLite retains migrations and makes findings harder to inspect.

## Consequences

Removing a checkout discards its review state. A crash can leave unreferenced documents, which readers ignore. Editing through bb preserves revisions and ownership checks. Settings remain shared within one repository. Existing SQLite databases are left untouched and their contents are not imported.
