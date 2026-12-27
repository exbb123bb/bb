# bbui

A worktree-focused macOS desktop client for [bb](../bb/README.md). Pick a branch, work with Codex, inspect a patch, then jump back to Rex when you want a shell.

## Build and open

Use a current Mac with Command Line Tools, Rust, Git, jq and the bb CLI from this checkout installed. Sign in to the Codex CLI for conversations. Rex is optional. From the repository root run

```sh
apps/bbui/bundle.sh
open apps/bbui/target/debug/bbui.app
```

For an optimized local build use `apps/bbui/bundle.sh --release` and open `apps/bbui/target/release/bbui.app`. Both bundles use ad hoc signing. Setup installs the CLI separately and leaves the desktop build opt-in. The app searches ~/.local/bin, Homebrew and the inherited PATH.

## Use

- Add a trusted Git repository. The minus button forgets it without removing files or history. Worktree creation can run configured hooks.
- Select a worktree or use ⌘N to create one. A dot indicates local changes and a pulsing dot shows a running agent. ⌘R refreshes the list and selected comparison.
- Choose a model and reasoning effort below the message. bbui remembers each worktree’s choices locally and applies them on the next send, including resumed conversations. The options marked “default” show the worktree’s Codex settings. Without configured overrides, bbui uses the catalog’s default model and the selected model’s recommended effort. It sends resolved values explicitly, so returning to default also resets a previous override on resume. The menus require a Codex CLI with `app-server` and `--effort`. If loading fails, you can still send with defaults.
- Send with ⌘Return. Each worktree path has one resumable Codex thread. The CLI runs with workspace-write and approvals set to never. Codex can change files and run commands. Stop interrupts the process group. Completed messages appear as the CLI emits them.
- Use ⌘I for the inspector. Click a file for a unified patch and Escape to return. Review displays existing findings for bb's default comparison. Queue, dismiss or clear a finding against its recorded scope. ADRs lists matching decisions. Run reviewers and fixes explicitly in bb.
- Inbox loads open and queued findings on entry alongside the latest assistant reply or current error per worktree. The count includes seen items. Open in Rex delegates to bb.

Repository paths and plain-text conversations live under `~/Library/Application Support/dev.bb.bbui/`. History is keyed by canonical checkout path. Reusing the same directory can resume its prior conversation. The web view remembers selection and inspector visibility locally. Drafts last until the app exits.

## Responsibilities and plan

1. **Local desktop client (implemented).** Rust in `src/main.rs` validates registered worktrees and coordinates desktop state and inbox entries. `src/workspace.rs` invokes bb for worktrees, review scopes, decisions, findings and Rex. It reads Git status and patches directly. `src/agent.rs` manages Codex subprocesses, cancellation and history. The bundled web view renders data and handles interaction. See the [architecture decision](../../docs/adr/20261226-keep-bbui-desktop-orchestration-in-rust.md).
2. **Review workflow (planned).** Add explicit reviewer selection, inline comments and queued fix runs using bb's scoped commands. Surface CI and PR state in the inbox.
3. **Desktop polish (planned).** Add a command palette, native notifications, a menu bar summary and additional provider adapters. Keep terminal management in Rex.

## Verify on macOS

```sh
cd apps/bbui
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --include-ignored
```

The opt-in integration test exercises installed bb against a temporary Git checkout. Agent tests use simulated output and local subprocesses. For a manual smoke test add a repository with two worktrees, switch between drafts, open a changed file, press Escape, and open Inbox. Check both system appearances.
