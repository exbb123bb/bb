---
status: proposed
date: 2026-12-27
scope:
  - crates/bb-core/src/store/**
  - crates/bb-core/src/worktree/**
  - apps/bb-cli/src/ui/**
  - apps/bb-cli/src/cli.rs
  - apps/bb-cli/src/app.rs
  - Cargo.toml
tags: [storage, worktree, reviews]
author: agent:codex
supersedes: []
---

# Store disposable review snapshots in each worktree

## Context

The machine-wide database retained findings after checkout removal. The CLI and TUI still need to coordinate parallel reviewers, reject stale edits and confirm terminal launches. Git already records the linked checkouts.

## Decision

Discover worktrees through Git and expose their local UUIDs when present. Keep listing read-only. Support repeatable `bb init` for explicit setup and create state lazily during writes. Exclude the root `.bb/` from worktree copies.

Keep each mode and branch in a separate directory under `.bb/reviews/`. Bind the comparison manifest to the worktree UUID. Use the reviewer name and finding ID for stable paths. Keep prose in editable Markdown and structured fields in JSON frontmatter. Compare the document digest with the saved revision to detect external edits and invalidate stale selections.

Lock the worktree state during mutations. Use rustix directory exchange to publish a complete snapshot when findings change. Recheck document digests before exchange. For metadata-only changes replace `review.json` atomically. Only a matching live lease can replace results. Cancellation removes ownership immediately. Claims match both content and decision versions.

Keep profiles, temporary launch tickets and cached conflict simulations in the main checkout's ignored state directory. Preserve cache keys and eviction policy. This changes the location described in the earlier conflict cache proposal. The shared job history proposal is unnecessary for current review operations.

## Rejected Alternatives

- Content-addressed paths made documents hard to find and broke editor references on every update.
- A machine-wide registry duplicates Git discovery and requires cleanup after external worktree removal.
- In-place edits of multiple findings can expose partial reviews after an interrupted write.
- Per-checkout SQLite retains migrations and makes findings harder to inspect.

## Consequences

Removing a checkout discards its review state. A crash can leave hidden staging directories, which readers ignore. Directory exchange requires filesystem support. External editors do not participate in advisory locking. Settings remain shared within one repository. Existing SQLite databases are left untouched and their contents are not imported.
