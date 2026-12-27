# Optional GitHub pull request integration

[bb idea roadmap](idea_roadmap.md) · Delivery

Local checks and reviews answer only part of the delivery question when a branch also has a GitHub pull request.

## Proposal

Start with read-only lookup of the PR for the selected remote and branch. Show a link, draft state, review requests, unresolved threads and remote checks beside local readiness. Offer a browser shortcut.

```text
bb pr status feat/auth

#42 · Draft · CI pending · 2 unresolved threads
```

## Implementation notes

Keep GitHub optional. Match remote results to the exact head commit and mark outdated results. Show ambiguous forks, missing authentication and offline data explicitly. Require a separate confirmed action for any future publishing or merge operation.

## Acceptance scenario

Use recorded responses for two forks with the same branch name. Verify the correct PR is selected and a green check on an older commit cannot satisfy readiness.
