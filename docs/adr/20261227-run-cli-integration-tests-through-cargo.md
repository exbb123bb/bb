---
status: proposed
date: 2026-12-27
scope:
  - apps/bb-cli/tests/**
  - test/**
  - .github/workflows/ci.yml
tags: []
author: agent:codex
supersedes: []
---

# Run CLI integration tests through Cargo

## Context

The command-line integration suite used Node to run the compiled Rust binary and
set up temporary Git repositories, providers and SQLite databases. Opening the
terminal UI in a real PTY also requires Python. The desktop frontend already has
its own JavaScript toolchain.

## Decision

Run the CLI integration suite under Cargo using the executable supplied through
`CARGO_BIN_EXE_bb`. Keep the existing Python PTY harness and call it from the Rust
suite. Use isolated temporary repositories, homes, state directories and provider
fixtures.
Run the desktop frontend build and tests from `apps/bb-ui/web`.

## Rejected Alternatives

- A Cargo wrapper around the JavaScript suite would still require Node for CLI
  development.
- Rewriting the PTY emulator at the same time would expand the migration and require
  revalidating its rendering and input assertions.

## Consequences

The root verification commands use Cargo. Git, Bash and Python 3 are required
for the CLI integration suite. The desktop frontend continues to use npm.
