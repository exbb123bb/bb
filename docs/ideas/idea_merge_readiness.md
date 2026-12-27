# Pre-merge readiness

[bb idea roadmap](idea_roadmap.md) · Delivery

A branch can merge cleanly while its tests are stale or review findings remain open. The author needs a concise explanation of what still blocks delivery.

## Proposal

Report source and destination cleanliness, predicted Git conflicts, current [checks](idea_automated_verification.md), ADR violations, reviewer freshness, open findings and distance behind main. Separate blocking failures, warnings and unknowns using [repository settings](idea_repository_config.md).

```text
bb ready feat/auth
bb wt merge feat/auth --require-ready
```

## Implementation notes

Return structured reasons and a nonzero exit for unmet requirements. Revalidate both branch tips and required evidence before a guarded merge. Keep ordinary worktree commands independent of review storage.

## Acceptance scenario

Pass all checks, then advance main or edit the branch before confirmation. Recompute readiness and stop if the new state fails. A missing required review must never appear green.
