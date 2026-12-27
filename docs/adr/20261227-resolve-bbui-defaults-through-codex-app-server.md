---
status: proposed
date: 2026-12-27
scope:
  - apps/bb-ui/**
tags: []
author: agent:codex
supersedes: []
---

# Resolve bbui defaults through Codex app-server

## Context

The raw model catalog reports each model’s built-in effort. A user or project setting can override it.

## Decision

Ask a short-lived local Codex app-server for config/read and model/list when loading the composer for a registered worktree. Only model metadata and resolved choices cross into the web view. Send those choices explicitly so resumed turns use the displayed values.

## Rejected Alternatives

Parsing config.toml locally would duplicate Codex’s configuration precedence. Inferring defaults from catalog order misses configured overrides.

## Consequences

The selectors depend on the local app-server protocol. Bound discovery time and keep ordinary Codex sends available if discovery fails.
