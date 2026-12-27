# Review coverage warnings

[bb idea roadmap](idea_roadmap.md) · Trust and recovery · **Implemented** (see [bb README](../../README.md))

A new module can appear in Changes while a tracked review covers only its callers. A clean review can leave the author unaware of the gap.

## Proposal

Show untracked paths alongside the review summary for working tree comparisons. Distinguish files excluded by reviewer globs from files absent from the snapshot. Keep historical commit reviews scoped to the commit.

```text
Review complete · 14 tracked files reviewed
3 untracked files outside this review · Show paths
```

## Implementation notes

Expose counts in `bb status --json` and paths with `--files`. Never stage files or send untracked contents to providers automatically. Explain how to include a file in the next review.

## Acceptance scenario

Create one tracked edit, one untracked source file and one ignored secret. Only the source file should trigger the untracked warning. Stage it and refresh to clear the warning.
