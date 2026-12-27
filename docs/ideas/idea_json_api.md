# Versioned JSON contracts

[bb idea roadmap](idea_roadmap.md) · Engineering improvements

Oracle, skills and scripts consume bb JSON. A renamed field or a changed error shape can silently break a client even when the CLI still looks correct.

## Proposal

Inventory response shapes and document required fields, optional fields, nullability and machine error codes. Introduce a schema version with a compatible migration path for existing consumers, including any array responses.

```text
bb status --json
bb findings list --json
bb wt list --json
```

## Implementation notes

Allow additive fields within a version. Keep scope and revision tokens opaque. Update Oracle, the bb skill, examples and contract fixtures together before incompatible changes ship.

## Acceptance scenario

Run fixtures for success, unavailable comparisons, partial reviewer failure and stale actions through both bb and Oracle tests. Ensure older clients tolerate extra fields and reject unsupported versions clearly.
