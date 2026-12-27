# Typed Rust domain models

[bb idea roadmap](idea_roadmap.md) · Engineering improvements

Dynamic JSON lookups can turn missing fields into empty values and make contract changes difficult to trace through the application.

## Proposal

Start with fix reports, finding keys and revisions. Deserialize once at the boundary, validate the full set of expected outcomes and pass typed values through selection and storage. Extend to review results incrementally.

```text
Provider JSON → validated fix report → finding decisions → CLI JSON
```

## Implementation notes

Keep flexible provider payloads inside adapters. Preserve serialized field names, optional fields and error behavior for external clients. Avoid a rewrite of unrelated modules.

## Acceptance scenario

Feed duplicate IDs, missing outcomes and invalid marks through the public command. Expect actionable errors and no partial decisions. Compare successful JSON against existing client fixtures.
