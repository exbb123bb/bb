# bb idea roadmap

These proposals explore how bb could help a developer supervise parallel work, verify fixes and decide when to merge. Commands and output in the linked notes are proposed examples. The estimates are relative and the sequence is a suggestion.

Start with automated checks, surface results on the worktree dashboard and use that evidence for merge readiness.

## 1. Trust and recovery

- [Review coverage warnings](idea_review_coverage.md) — implemented (see [bb README](../../README.md))

## 2. Verification

- [Repository-specific configuration](idea_repository_config.md) — high value, low effort
- [Automated verification](idea_automated_verification.md) — very high value, medium effort

## 3. Visibility

- [Worktree dashboard](idea_worktree_dashboard.md) — very high value, medium effort
- [Agent activity and notifications](idea_agent_activity.md) — high value, high effort
- [Cross-worktree conflict detection](idea_worktree_conflicts.md) — high value, medium effort

## 4. Delivery

- [Pre-merge readiness](idea_merge_readiness.md) — very high value, medium effort
- [Optional GitHub pull request integration](idea_github_prs.md) — medium value, high effort

## 5. Review analytics

- [Review history and reviewer effectiveness](idea_review_history.md) — high value, medium effort

## Engineering improvements

- [Shared background job lifecycle](idea_background_jobs.md) — high value, medium effort
- [Typed Rust domain models](idea_typed_boundaries.md) — medium value, medium effort
- [Performance benchmarks](idea_performance_benchmarks.md) — medium value, medium effort
- [Versioned JSON contracts](idea_json_api.md) — high value, low effort

The engineering improvements can accompany the feature work. Capture performance baselines before expanding the dashboard and pin JSON contracts before changing client responses.
