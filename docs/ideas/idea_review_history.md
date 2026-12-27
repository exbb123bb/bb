# Review history and reviewer effectiveness

[bb idea roadmap](idea_roadmap.md) · Review analytics

Keeping only the latest successful result makes it difficult to see whether a reviewer repeatedly finds useful issues or produces expensive noise.

## Proposal

Keep lightweight attempt summaries with reviewer, prompt version, model, duration, usage, comparison and outcome. Track new findings, recurring issues, fixes, dismissals and unresolved items. Show sample sizes and failed attempts.

```text
bb review history
bb review stats --since 30d
```

## Implementation notes

Preserve the current triage view. Count a recurring finding once across incremental runs and separately show its recurrence. Use dismissal rates to investigate prompts, never as an automatic quality score. Limit retention and avoid storing full prompts or patches.

## Acceptance scenario

Run a reviewer twice with the same finding, dismiss it and then simulate a provider failure. History should show three attempts, one distinct finding, one dismissal and one failed run.
