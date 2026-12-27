# Shared background job lifecycle

[bb idea roadmap](idea_roadmap.md) · Engineering improvements

Reviews, fixes, checks and agent sessions all need progress, cancellation and recovery. Separate implementations can disagree about whether a task is still running.

## Proposal

Extract shared job identifiers, ownership checks, timestamps, progress events and log references. Start with reviews and checks. Keep provider protocols and fix decisions in their existing modules.

```text
queued → running → succeeded | failed | cancelled | timed out
```

## Implementation notes

Use short transactions. Require the active lease before accepting results and distinguish cancellation requested from cancellation confirmed. Preserve current CLI and TUI behavior as jobs migrate.

## Acceptance scenario

Cancel a job, start a replacement and deliver the first result late. Verify the replacement keeps its ownership and the old worker cannot overwrite results.
