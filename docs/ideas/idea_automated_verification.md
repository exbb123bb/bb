# Automated verification

[bb idea roadmap](idea_roadmap.md) · Verification

Headless fixes rely on the agent’s report. A useful next step is to run the project’s own checks independently and keep the result alongside that report.

## Proposal

Run trusted [repository checks](idea_repository_config.md) in the selected checkout. Show progress, duration, exit status and local logs. Debounce watch events and limit parallel runs across worktrees.

```text
bb check
bb check --watch
bb check --all-worktrees
bb check --failed
```

## Implementation notes

Associate results with the input snapshot, including relevant untracked inputs and check definitions. Mark results stale if inputs change mid-run. Keep the agent’s fixed mark separate from verification evidence. Show “verified” only when required checks pass for the current inputs.

## Acceptance scenario

Have a fake agent report success while a test fails. The failure should remain visible and block readiness. Retry failed checks, edit a source file during the run and confirm the old result cannot certify the edit.
