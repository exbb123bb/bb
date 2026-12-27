---
status: proposed
date: 2026-12-27
scope:
  - apps/bb-ui/web/**
tags: []
author: agent:codex
supersedes: []
---

# Render streamed Codex messages with assistant-ui Streamdown

## Context
bbui needs Markdown that remains readable while Codex streams incomplete code fences,
with controls for copying a response or a single snippet. The desktop client also
needs its composer to accept follow-ups during a turn.

## Decision
Use assistant-ui's Streamdown integration for replies and its action bar for message
copying. Use the external queue adapter to expose Rust's pending prompts to the
composer. Both delivery modes go through the existing Tauri command. Rust retains
the active turn ID and dispatches queued work independently of the visible thread.

## Rejected Alternatives
- Custom Markdown overrides would require maintaining code block controls and clipboard state.
- A second in-browser queue could diverge from Rust when switching conversations or stopping a turn.

## Consequences
The embedded JavaScript grows by about 0.5 MB before compression. The app gains
streaming Markdown and code controls without a separate highlighter plugin. Codex
model selection, conversation forks and tool details still use bbui-specific views.
