---
status: accepted
date: 2026-12-23
scope:
  - crates/bb-core/src/adr/**
tags: [bb, adr]
author: agent:antigravity
supersedes: []
rules:
  - forbid: "Db::open|rusqlite"
    message: "bb adr must stay SQLite-free (Git + Markdown only)"
---

# Use Git-native Markdown for ADRs

## Context
Coding agents work across short sessions and parallel Git worktrees (`bb wt`). Architectural decisions need to travel with feature branches, pass normal pull request review, avoid merge conflicts across parallel worktrees, and stay readable without external services or database migrations.

## Decision
Store ADRs as plain Markdown files with YAML frontmatter under `docs/adr/` named `YYYYMMDD-<slug>.md`. Keep `bb adr` completely independent of `reviews.sqlite`, compute indexes and `supersededBy` links dynamically on read (no committed `INDEX.md`), and evaluate optional `rules:` strictly in-process with Rust regex/glob matching.

## Rejected Alternatives
- **Sequential numbering (`0001-`, `0002-`):** Rejected because parallel worktrees independently pick the next integer and merge with silent duplicate ID collisions.
- **SQLite table in `reviews.sqlite`:** Rejected because decisions would not travel with Git branches, would bypass PR review, and could silently poison agent memory.
- **Committed `INDEX.md`:** Rejected because every parallel branch adding an ADR would trigger merge conflicts on the shared index file.
- **Shell-command rules in frontmatter:** Rejected because repository contents are untrusted data; in-process regex/glob rules are safe and run in milliseconds.

## Consequences
- **Positive:** Diffable in PRs, zero merge conflicts across worktrees, zero extra Cargo dependencies, works offline and in CI.
- **Negative:** No built-in semantic vector search beyond path-scope matching, tags, and substring queries.
