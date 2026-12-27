# Agent activity and notifications

[bb idea roadmap](idea_roadmap.md) · Visibility

A terminal tab can exist even if its agent failed to start. A developer needs to know which sessions are running, waiting for input or finished.

## Proposal

Start with sessions bb launches. Show provider, checkout, elapsed time, last confirmed activity and completion status. Link to the corresponding Rex or Herdr terminal when available.

```text
bb agents list --json
bb agents logs feat/auth
```

## Implementation notes

Require a provider or process signal before showing a running state. Label inactivity as possible delay. Offer opt-in notifications for input requests, completion, failed checks, prolonged inactivity and low remaining quota. Deduplicate alerts and keep logs local.

## Acceptance scenario

Simulate a successful terminal launch with no agent process, then a confirmed session that requests input twice. Show the first as unconfirmed and send one alert for the outstanding request.
