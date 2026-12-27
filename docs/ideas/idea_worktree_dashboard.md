# Worktree dashboard

[bb idea roadmap](idea_roadmap.md) · Visibility

When several agents are working, the first question on returning to the terminal is which checkout needs attention.

## Proposal

Extend Worktrees with ahead and behind counts, last activity, agent state, checks and open findings. Show the selected branch’s predicted conflicts and [merge blockers](idea_merge_readiness.md) in a detail pane. Start with one repository and later allow a list of pinned repositories.

```text
Branch          Changes   Agent       Checks    Review
main            clean     —           pass      —
feat/auth       +324 -82  Codex       pass      2 open
fix/cache       +42 -12   Needs input fail      current
```

## Implementation notes

Load Git rows first. Refresh expensive summaries in the background, discard late responses after a switch and distinguish unavailable data from a pass. Keep unchecked branches separate from active checkouts.

## Acceptance scenario

Open a repository with twenty worktrees, one slow status request and no provider login. Navigation should stay responsive and late results should land only on their original rows.
