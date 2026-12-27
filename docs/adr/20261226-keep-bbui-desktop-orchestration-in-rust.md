---
status: proposed
date: 2026-12-26
scope:
  - apps/bb-ui/**
tags: []
author: agent:codex
supersedes: []
---

# Keep bbui desktop orchestration in Rust

## Context

bb owns worktree creation, review scopes, findings and decision records. A macOS client needs those operations alongside local conversations, a repository list and an inbox. Finder launches have a limited PATH.

## Decision

Use Tauri 2 with a bundled web view and typed Rust commands. Rust manages repository access, inbox state, local Codex processes and transcripts. Use a native folder picker (rfd) to register repositories. Invoke the installed bb executable through its JSON CLI contract for domain operations and use Git for read-only file previews. Render text and collect gestures in the web view. Do not embed a terminal. Keep the desktop build separate so installing bb does not require a macOS SDK or web view.

## Rejected Alternatives

- Linking the binary's private modules would couple desktop releases to the TUI and its database.
- Giving JavaScript shell access would bypass Rust's worktree checks.

## Consequences

The CLI remains independently usable. Desktop users need compatible bb and Codex executables. Subprocess refresh has a cost, so refresh transcripts separately from repository data and bound the work done on the UI thread.
