# Cross-worktree conflict detection

[bb idea roadmap](idea_roadmap.md) · Visibility

Two agents can edit the same API independently for hours before either branch reaches main. An early warning gives the developer time to divide the work.

## Proposal

Use overlapping paths to identify likely pairs, then ask Git to simulate a merge. Show the branches and affected paths. Include tracked local edits using isolated snapshots and identify excluded untracked files.

```text
bb wt conflicts

feat/auth ↔ refactor/api
  src/api/client.ts    predicted conflict
  src/types/user.ts    shared file, clean merge
```

## Implementation notes

Avoid modifying either checkout or its index. Cache by both snapshots and merge base. Report missing history and unsupported simulations as unknown. Compare the selected checkout first to keep large lists responsive.

## Acceptance scenario

Edit different lines of one file in two worktrees, then edit the same line differently. Only the second case should predict a conflict. Confirm both real indexes remain unchanged.
