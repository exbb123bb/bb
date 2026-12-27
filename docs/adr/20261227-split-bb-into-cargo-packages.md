---
status: proposed
date: 2026-12-27
scope:
  - Cargo.toml
  - apps/**
  - crates/**
tags: []
author: agent:codex
supersedes: []
---

# Split bb into Cargo packages

## Context

The terminal and command-line clients share Git, review, and storage operations. The
desktop client uses the grouped CLI and JSON contract and has a separate macOS build.

## Decision

Use a Cargo workspace with `bb-cli` and `bb-core`. Keep command parsing, dispatch,
output, and the terminal interface in `bb-cli`, with shared operations in
`bb-core`. Build a single `bb` executable that runs the terminal interface
through `bb ui`.

Compute worktree summaries and merge readiness in `bb-core`. Keep host-specific
launch flags in its host adapters. The CLI owns the child arguments, terminal
path escaping and relative-time formatting.

Keep the Tauri desktop package under `apps/bb-ui` with its own lockfile and
continue to invoke `bb --json` for domain operations.

## Rejected Alternatives

- A separate TUI executable would add an installation step and change how terminal actions launch child commands.
- Making Tauri a workspace member would include its dependency graph in the workspace lockfile and include it in workspace-wide checks.

## Consequences

The default build still produces `target/release/bb`. Install locally from
`apps/bb-cli` and run Rust unit tests with `cargo test --workspace`. The desktop
app keeps its existing bundle name and installation requirements.
