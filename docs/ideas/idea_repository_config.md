# Repository-specific configuration

[bb idea roadmap](idea_roadmap.md) · Verification

Projects use different test commands and merge criteria. Contributors need a shared place to discover the expected checks.

## Proposal

Read an optional `.bb.toml` from the selected checkout. Show the effective settings and their source. Keep credentials, provider logins and machine preferences local.

```toml
# .bb.toml
[checks]
lint = "npm run lint"
types = "npm run typecheck"
test = "npm test"
build = "npm run build"

[ready]
checks = ["lint", "test"]
reviewers = ["reviewer-bugs"]
```

## Implementation notes

Validate unknown keys and missing check names before execution. Opening the TUI or reading status must never execute repository commands. Require explicit trust before automatic execution and renew it when commands change.

## Acceptance scenario

Switch between two worktrees with different check definitions. Each preview should show its own commands. A repository without configuration should retain existing behavior.
