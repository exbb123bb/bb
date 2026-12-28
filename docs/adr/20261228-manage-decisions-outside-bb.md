---
status: proposed
date: 2026-12-28
scope: []
tags: [adr, cli, review]
supersedes: [20261223-use-git-native-markdown-for-adrs]
---

# Manage architecture decisions outside bb

## Context

bb manages Git worktrees and code reviews. Its ADR feature also parses decision files, matches them by scope, checks rules, adds context to reviewer prompts, and displays matching records in the desktop inspector. The records are already readable and editable as Markdown.

## Decision

Remove ADR commands and integration from bb. Keep existing decision files in `docs/adr/` and use the ADR skill to read and update them directly.

## Rejected Alternatives

- Keep `bb adr check` as a standalone subcommand. It would retain the ADR parser and rule engine after removing the rest of the feature.
- Delete the decision files with the tooling. The files document choices that still apply to bb.

## Consequences

Review prompts no longer receive automatic decision summaries or rule violations. bb treats installed reviewer definitions uniformly. Previous results with signatures that included ADR fingerprints become stale and are refreshed by a new review. Contributors can consult existing decisions in the repository.
