# Performance benchmarks

[bb idea roadmap](idea_roadmap.md) · Engineering improvements

A faster diff routine can still leave navigation sluggish if every refresh repeats work across twenty checkouts. Measure the actions users wait for.

## Proposal

Generate reproducible repositories with fixed file counts, history and patch sizes. Use fake providers and isolated databases. Separate cold startup from warm refresh and record median and tail latency.

```text
Scenario                 Metric
TUI startup              Time to first usable frame
Checkout switch          Time to correct visible data
Large file tree          Navigation latency
Large patch              Diff generation time
20+ worktrees            Full refresh duration
Concurrent reviews       SQLite write wait and retries
```

## Implementation notes

Record platform, build profile and fixture size with every baseline. Start with informational reports. Introduce regression thresholds only after measuring normal variation on the same runner.

## Acceptance scenario

Repeat a release build benchmark on an unchanged fixture, then introduce a controlled delay in the harness. Confirm the affected metric moves and unrelated scenarios remain stable.
