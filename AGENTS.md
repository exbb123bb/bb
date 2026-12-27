# Working on bb

Read [README.md](README.md) before making changes and check matching ADRs under `docs/adr/` (`bb adr match --diff --json` or `bb adr list --json`).

## Architecture invariants

- **Share the Rust implementation.** Keep parsing in `cli`, dispatch in `app`, presentation in `output` and terminal interaction in `ui`. Call shared Rust functions directly from the TUI. External clients use the grouped CLI and `--json`. Update affected docs, ADRs and tests together when commands or JSON contracts change.
- **Protect the checkout.** Let Git resolve comparisons and worktrees. Preserve the real index, temporary index timestamps, rename pairs, shallow history detection and literal paths. Keep `worktree` and `adr` commands independent of review records. Never overwrite existing files or symlinks when copying includes.
- **Bind actions to what the user saw.** Pass the worktree explicitly. On a switch, protect unsaved notes and discard late refreshes and diffs from the previous checkout. Carry the original opaque scope, mode and finding revisions through confirmation and claim. Reject stale actions even when finding IDs match.
- **Protect concurrent reviews.** Keep reviews read-only and provider protocols in `providers`. Keep worktree state in ignored `.bb/` directories. Check lease ownership under a short lock before publishing the comparison manifest. Preserve legacy databases and backups.
- **Keep the TUI easy to scan.** Distinguish checked-out worktrees from available branches. Combine findings across comparisons and ask which comparison to run when the user invokes Run. Keep shortcuts, mouse actions and help in sync.
- **Verify terminal launches.** Require explicit confirmation for fixes. Keep host details in adapters and check the destination, including the checkout and its placement in Rex or Herdr. A terminal receipt alone cannot establish that an agent started. Surface uncertain outcomes before offering a retry.

## Verification

Before pushing any branch, run `cargo fmt --all -- --check` and
`cargo clippy --workspace --locked --all-targets -- -D warnings` locally in the task
worktree. Fix any failures and rerun both checks before pushing.

Run the Cargo checks listed in [README.md](README.md#development) before finishing. CI runs the same checks. Run `cargo fmt --all` for Rust formatting. Use the desktop app’s [verification commands](apps/bb-ui/README.md#verify-on-macos) for desktop changes.

Use isolated homes, repositories and state directories, fake providers and recording hosts in tests. Exercise TUI changes through the PTY tests in `test/ui.py` and keep `docs/adr/` passing `bb adr check`.
