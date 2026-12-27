---
status: proposed
date: 2026-12-26
scope:
  - crates/bb-core/src/jobs.rs
  - crates/bb-core/src/store/jobs.rs
  - crates/bb-core/src/store/migrations.rs
  - crates/bb-core/src/store/v4.sql
tags: [bb, jobs, storage]
author: agent:antigravity
supersedes: []
---

# Shared background job lifecycle

## Context

Background work in `bb` (reviews, checks, fixes and agent sessions) needs consistent progress tracking, lease ownership, cancellation and recovery. Previously, `review_jobs` stored only active review leases and deleted rows on cancellation or completion, so there was no shared state machine, no timestamp or progress event history, no log reference, and no distinction between cancellation requested and cancellation confirmed.

## Decision

Introduce a shared background job model in `crates/bb-core/src/jobs.rs` and SQLite schema v4 (`background_jobs` and `background_job_events`, migrating and dropping `review_jobs`). Track `queued -> running -> succeeded | failed | cancelled | timed-out` states (allowing `queued` jobs to transition directly to a terminal state when skipped, cancelled, failed or expired before starting), opaque `JobId` and `LeaseToken` identifiers, lifecycle timestamps, ordered progress events, and optional `LogRef` paths.

Enforce single active slot ownership per `(kind, scope_key, target_key)` with a partial unique index (`WHERE owns_slot = 1`) and a table `CHECK` constraint requiring that only open, uncancelled jobs may own a slot (`owns_slot = 0 OR (state IN ('queued', 'running') AND cancel_requested_at IS NULL)`). Requesting cancellation sets `cancel_requested_at` and releases `owns_slot` immediately so replacements can start without waiting for the old worker to exit, while keeping `state` open until the worker confirms cancellation (`cancel_confirmed_at` and `state = 'cancelled'`) or stale recovery settles an abandoned expired request.

Use short transactions with distinct lease checks by operation:
- **Ordinary worker updates and result saves** (`start_job`, progress/phase updates, log attachment, lease renewal, `succeeded` and `failed` completion) require an active, uncancelled, unexpired `(job_id, lease_token)` lease owning the slot.
- **Cancellation confirmation** requires a matching `(job_id, lease_token)` on an open job with `cancel_requested_at IS NOT NULL`, succeeding even after slot release or lease expiry.
- **Worker timeout finalization** requires a matching `(job_id, lease_token)` on an open, uncancelled job whose `lease_expires_at < now`.
- **Stale recovery sweep** (indexed by `background_jobs_open_expiry` on open rows and triggered on reservation as well as lazily on status/summary reads when expired open rows exist) settles any open job whose `lease_expires_at < now`—including abandoned cancellation requests whose worker died before confirming—to `timed-out`, preserving `cancel_requested_at` and leaving `cancel_confirmed_at` unset.

During the v3-to-v4 migration, drop `review_jobs` and retire any in-flight legacy rows without slot ownership (`failed` for unexpired rows, `timed-out` for expired rows) so a running v3 worker cannot strand a slot after upgrade. Reviews are migrated in this change; check runners (`docs/ideas/idea_automated_verification.md`) will adopt these same shared primitives in a follow-up change.

## Rejected Alternatives

- **Keeping `review_jobs` alongside `background_jobs`:** Rejected because dual-writing two tables reintroduces drift over whether a task is still running.
- **Deleting job rows on cancellation:** Rejected because it erases cancellation-requested vs cancellation-confirmed timestamps, progress events, and log references, and makes late-worker diagnostics opaque.
- **Blocking replacement jobs until cancellation is confirmed:** Rejected because a wedged subprocess could indefinitely block a user from starting a replacement review or check.
- **Migrating live v3 `review_jobs` rows as active slot owners:** Rejected because dropping `review_jobs` prevents a running v3 worker from checking or completing its lease, which would strand the slot until expiry.

## Consequences

- **Positive:** Reviews and upcoming checks share one canonical active-job predicate, atomic lease checks, progress events, abandoned-cancel recovery, and log references; late workers cannot overwrite replacement ownership or results.
- **Negative:** Historical job rows accumulate in SQLite until an explicit retention or pruning policy is added; schema advances to `user_version = 4`, so older `bb` binaries cannot open an upgraded database.
