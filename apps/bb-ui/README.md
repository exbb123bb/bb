# bbui

A worktree-focused macOS desktop client for [bb](../../README.md). Pick a branch, work with Codex, inspect a patch, then jump back to Rex when you want a shell.

## Build and open

Use a current Mac with Command Line Tools, Rust, Node 24, npm, Git, jq and the bb CLI from this checkout installed. Sign in to the Codex CLI for conversations. Rex is optional. From the repository root run

```sh
apps/bb-ui/bundle.sh
open apps/bb-ui/target/debug/bbui.app
```

For an optimized local build use `apps/bb-ui/bundle.sh --release` and open `apps/bb-ui/target/release/bbui.app`. The script runs npm ci and builds the React frontend before compiling Rust. Both bundles use ad hoc signing. Node is only required at build time. Install the bb CLI separately using the repository’s installation instructions. The app searches ~/.local/bin, Homebrew and the inherited PATH.

## Use

- Add a trusted Git repository. The minus button forgets it without removing files or history. Worktree creation can run configured hooks.
- Select a worktree or use ⌘N to create one. A dot indicates local changes and a pulsing dot shows a running agent. ⌘R refreshes the list and selected comparison.
- Choose a model and reasoning effort below the message. bbui remembers each worktree’s choices locally and applies them on the next send, including resumed conversations. The options marked “default” show the worktree’s Codex settings. Without configured overrides, bbui uses the catalog’s default model and the selected model’s recommended effort. It sends resolved values explicitly, so returning to default also resets a previous override on resume. Use a recent Codex CLI with `app-server` support (tested with 0.180.0). If loading fails, you can still send with defaults.
- Use ⌘Return in the composer to send. Return inserts a newline. Replies stream as Markdown. Hover over a message to copy it, use the code block toolbar to copy a snippet, or jump to the latest message with the down arrow. Expand tool and subagent rows for details. Completed reasoning summaries appear only when Codex supplies them. The shield in the composer indicates workspace write access. Codex can edit files and run commands with workspace-write and approvals set to never.
- While Codex is running, choose **Queue next** to wait for the turn to finish or **Steer now** to add input to the live turn. ⇧⌘Return steers directly while a turn is running. Remove a queued message with ×. Stop interrupts the active turn. After an interruption or failure, remove unwanted pending prompts before sending again, since the next send resumes the queue.
- Use **New chat** beside the conversation menu to start fresh. Fork an idle conversation after its first exchange to ask a side question with the same history. Switch between conversations while tasks run. Parallel conversations in one checkout share files. Use separate worktrees to isolate edits.
- Use ⌘I for the inspector. Click a file for a unified patch and Escape to return. Review displays existing findings for bb's default comparison. Queue, dismiss or clear a finding against its recorded scope. ADRs lists matching decisions. Run reviewers and fixes explicitly in bb.
- Inbox loads open and queued findings on entry alongside the latest assistant reply or current error per conversation. Select an agent entry to return to its thread. The count includes seen items. Open in Rex delegates to bb.

Repository paths and plain-text conversations live under `~/Library/Application Support/dev.bb.bbui/`. History is keyed by canonical checkout path. Reusing the same directory can resume its prior conversation. The web view remembers selection and inspector visibility locally. Existing agent-history.json transcripts are imported as default conversations when no conversations.json exists. Drafts and pending prompts last until the app exits.

## Responsibilities and plan

1. **Local desktop client (implemented).** Rust in `src/main.rs` validates registered worktrees and coordinates desktop state and inbox entries. `src/workspace.rs` invokes bb for worktrees, review scopes, decisions, findings and Rex. It reads Git status and patches directly. `src/agent.rs` manages Codex app-server processes, cancellation and history. The bundled React web view uses assistant-ui for the transcript, actions, composer and queue controls. [Streamdown](../../docs/adr/20261227-render-streamed-codex-messages-with-assistant-ui-streamdown.md) renders Markdown and code blocks. See the [chat decision](../../docs/adr/20261227-use-assistant-ui-and-codex-app-server-for-bbui-conversations.md). See the [architecture decision](../../docs/adr/20261226-keep-bbui-desktop-orchestration-in-rust.md).
2. **Review workflow (planned).** Add explicit reviewer selection, inline comments and queued fix runs using bb's scoped commands. Surface CI and PR state in the inbox.
3. **Desktop polish (planned).** Add a command palette, native notifications, a menu bar summary and additional provider adapters. Keep terminal management in Rex.

## Verify on macOS

```sh
cd apps/bb-ui
npm --prefix web ci
npm --prefix web test
npm --prefix web run build
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --include-ignored
```

The opt-in integration test exercises installed bb against a temporary Git checkout. Agent tests use simulated output and local subprocesses. Web tests use simulated Tauri commands. Build web/dist before running Cargo directly. For hot reload with the Tauri CLI installed, run cargo tauri dev after npm ci in web/. For a manual smoke test add a repository with two worktrees, switch between drafts, open a changed file, press Escape, and open Inbox. Check both system appearances.
