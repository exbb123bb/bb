---
status: proposed
date: 2026-12-26
scope:
  - crates/bb-core/src/worktree/merge.rs
  - crates/bb-core/src/worktree/merge/**
tags: []
author: agent:codex
supersedes: []
---

# Use gh for GitHub worktree merges

## Context

A local merge can bypass the checks on an open GitHub pull request. The CLI and terminal UI need the same way to identify that PR and decide when cleanup is safe.

## Decision

Use the authenticated GitHub CLI to call the pull request API for a github.com origin. Match the repository, branch, base and commit. Supply the expected head SHA when requesting a merge commit. Only clean up after the fetched base contains the worktree commit and the local checkout can fast-forward.

## Rejected Alternatives

Treating a failed lookup as an empty result could bypass branch protection. Squash and rebase merges lose the ancestry evidence used by Git for safe branch deletion.

## Consequences

GitHub origins require gh and network access. Repositories that disable merge commits can reject the request. A successful remote merge can outlive a failed local sync, so bb reports that outcome and retains the worktree.
