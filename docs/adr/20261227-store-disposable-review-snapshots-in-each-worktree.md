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

Keep each mode and branch in a separate directory under `.bb/reviews/`. Bind the comparison manifest to the worktree UUID. Create one `runs/<run-id>/` directory per invocation that reserves work. Store outcomes and revisions in `run.json`, attempts in `usage.json` and findings in `<reviewer>/<id>.md`. Keep the latest attempt ID and one successful pointer per reviewer in `review.json`. This lets partial reruns preserve other reviewers and previous decisions without scanning history. Keep active claims in `claim.json`. Keep prose in editable Markdown and structured fields in JSON frontmatter. Compare the document digest with the saved revision to detect external edits and invalidate stale selections.

Lock the worktree state during mutations. Recheck document digests and atomically replace changed files. Journal multi-file writes in `.pending.json` for replay on the next access. Publish the comparison manifest last. Only a matching live lease can replace results. Cancellation removes ownership immediately. Claims match both content and decision versions.

Keep profiles, temporary launch tickets and cached conflict simulations in the main checkout's ignored state directory. Preserve cache keys and eviction policy. This changes the location described in the earlier conflict cache proposal. The shared job history proposal is unnecessary for current review operations.

## Rejected Alternatives

- Content-addressed paths made documents hard to find and broke editor references on every update.
- A machine-wide registry duplicates Git discovery and requires cleanup after external worktree removal.
- In-place edits of multiple findings can expose partial reviews after an interrupted write.
- Per-checkout SQLite retains migrations and makes findings harder to inspect.

## Consequences

Removing a checkout discards its review state. History grows with runs in the checkout. The first write imports the remaining flat snapshot and groups previous usage by batch. External editors do not participate in advisory locking. Settings remain shared within one repository. Existing SQLite databases are left untouched and their contents are not imported.
