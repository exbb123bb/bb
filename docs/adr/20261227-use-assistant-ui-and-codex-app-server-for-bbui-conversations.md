---
status: proposed
date: 2026-12-27
scope:
  - apps/bb-ui/**
tags: []
author: agent:codex
supersedes: []
---

# Use assistant-ui and Codex app-server for bbui conversations

## Context
A checkout can have independent tasks and exploratory side conversations. The previous
single transcript and completed-message CLI output could not represent a live turn,
its tool calls or a follow-up directed at a specific conversation.

## Decision
Bundle a React and TypeScript frontend with Vite. Use assistant-ui's external store
for chat rendering, with Tailwind utilities and local shadcn/ui components alongside
the existing desktop styles. Keep the web dependency lockfile local to bbui.

Rust owns Codex app-server sessions and checks worktree membership. Each conversation
has its own worker, active turn and pending messages. Use native steering to add input
to a live turn and native forks for side conversations. A queued prompt starts a new
turn after the previous one finishes. Tauri change events trigger coalesced snapshots of the selected conversation.

## Rejected Alternatives
- Maintaining a custom transcript and composer would duplicate assistant-ui's message
  rendering and runtime integration.
- Running Codex from the web view would bypass the desktop application's worktree checks.
- Embedding another coding client would duplicate repository management and conflict
  with bb's review and inbox workflow.

## Consequences
The desktop build needs Node and npm. The installed app still uses local assets.
Independent workers cost additional processes, and concurrent tasks in a single
worktree can edit the same files. Queued prompts are transient. Snapshot polling
can become expensive as transcripts grow.
