# bb

[![CI](https://github.com/exbb123bb/bb/actions/workflows/ci.yml/badge.svg)](https://github.com/exbb123bb/bb/actions/workflows/ci.yml)

A fast, single-binary Rust CLI and terminal UI for Git worktrees, changes, Architecture Decision Records (ADRs), and AI-assisted code reviews.

- **Worktrees**: create, open, merge, and clean up linked Git worktrees with `.worktreeinclude` support and post-checkout hooks.
- **Files & Changes**: browse repository files with syntax preview, stage/unstage lines or hunks, resolve merge conflicts, and commit from the TUI.
- **Decision Records (ADRs)**: manage Git-native Markdown ADRs in `docs/adr/` with scope matching and deterministic regex/path rules.
- **AI Code Reviews & Fixes**: run custom Markdown-defined reviewers using Claude, Codex, or AGY, triage findings (queue, dismiss, annotate), and launch interactive or headless fix sessions.

Worktrees, Files, Changes, and ADRs require only Git except for merging with a GitHub origin, which also requires an authenticated GitHub CLI (`gh`). AI reviews and fixes require at least one authenticated provider CLI (`claude`, `codex`, or `agy`).

For the macOS desktop client, see [bbui](apps/bb-ui/README.md).

## Prerequisites

- **Git**
- **Rust toolchain** (edition 2024) to build from source
- **Optional**: at least one of `claude`, `codex`, or `agy` on `PATH` for AI reviews and fixes
- **Optional**: a Nerd Font in your terminal for Seti file icons in the Files tab

## Install

Install the CLI from your local checkout using Cargo:

```sh
./install.sh
bb --version
```

The script uses Cargo to build this checkout and replace `~/.local/bin/bb`.
Set `CARGO_INSTALL_ROOT` to choose another prefix. For example,
`CARGO_INSTALL_ROOT="$HOME/.cargo" ./install.sh` installs to `~/.cargo/bin/bb`.
Use `command -v bb` to check which copy your shell runs. Launch the terminal UI
with `bb ui`.

To install directly from GitHub with Cargo:

```sh
cargo install --git https://github.com/exbb123bb/bb.git --locked bb-cli
```

Or build a release binary directly:

```sh
cargo build --release --locked
# binary is at target/release/bb
```

Every push to `main` builds archives for Apple Silicon Macs, ARM64 Linux, and x86-64 Linux. The workflow publishes them with checksums on a tagged [GitHub Release](https://github.com/exbb123bb/bb/releases). You can also download the archives from the Release workflow run’s **Artifacts** section.

For these releases, the workflow adds its run number to the patch version in `Cargo.toml`. The resulting version appears in `bb --version`, the release tag, and the archive names. Reruns reuse the same version. Failed runs, tag pushes, and manual runs can leave gaps in the sequence. The workflow applies the version in the build checkout and tags the original commit on `main`.

bb keeps its state in the repository. Each worktree has a self-ignoring `.bb/` directory. **Removing the worktree removes its findings, notes and usage.** See [Storage](#storage) for the file layout and upgrade behavior.

## Quick start

1. Open the terminal UI inside any Git repository:

   ```sh
   bb ui
   ```

2. Create a linked worktree from the CLI (or press **W**, then **n** in the TUI):

   ```sh
   bb wt add feat/my-change
   ```

3. Add a reviewer (optional, for AI code reviews). Create `.claude/agents/reviewer-bugs.md` in your repo (or `~/.claude/agents/reviewer-bugs.md` globally):

   ```markdown
   ---
   ai-review: reviewer
   name: reviewer-bugs
   description: Find logic bugs and edge cases
   ---

   Review the diff for logic bugs, edge cases, and error-handling gaps.
   ```

4. Run a review from the CLI or press **r** in the TUI's **Review** tab:

   ```sh
   bb review run
   bb findings list --open
   ```

## Terminal UI

Run `bb ui` anywhere in a Git worktree with an interactive terminal. It reads local results and jobs, including reviews started by other clients. Opening the UI starts no agents. Over SSH, run it on the machine that owns the worktree.

The UI uses your terminal's default foreground and background, with accents from its ANSI palette. Active tabs and selected rows use reverse video.

Changes opens by default. Click a tab or press **W** for Worktrees, **F** for Files, **C** for Changes, **R** for Review, or **S** for Settings.

### Worktrees

Worktrees provides a single-repository dashboard using the Git and review state `bb` tracks (external automated check suites and external agent sessions are not yet tracked). Git rows load immediately (keeping unchecked local and remote branches separate from active checkouts) while per-worktree summaries stream in the background: ahead/behind sync counts, working-tree line stats or clean status, last activity, and review/finding state. Unavailable status or review data is surfaced explicitly rather than shown as clean or current, and late responses after a refresh or switch are discarded.

Terminal width and height control which columns and detail fields are visible. When tall enough, a detail pane for the selected worktree shows its path, `HEAD`, includes/hook state, and predicted merge conflicts and blockers against the main branch (computed in an isolated temporary Git object directory without executing custom merge drivers or modifying the checkout, index, or repository objects); taller terminals add the latest commit, sync, changes, review breakdown, and activity. Click a checkout or highlight it and press **Enter** to open it in a terminal while keeping the Worktrees tab selected. Press **M** to preview a merge into the main branch (including the GitHub PR number when applicable) and confirm worktree removal, or **D** to remove it. In the removal confirmation, **X** forces removal of a verified dirty worktree (unavailable status blocks removal).

### Files

Moving through the tree previews each highlighted file immediately. Press **Enter** to navigate its lines and **Esc** to return to the tree. The tree refreshes every three seconds while visible. Git status letters mark changed files and a coloured dot marks their folders. Deleted paths stay visible with a strikethrough. Ignored entries are dimmed and ignored directories load one level at a time when opened.

| Key | Action |
| --- | --- |
| `j`/`k`, `↑`/`↓`, `PgUp`/`PgDn`, `Home`/`End` | Move through the tree or numbered lines |
| `Enter`, click | Toggle a directory or focus the preview |
| `h`/`l`, `←`/`→` | Collapse or expand a directory, or scroll code horizontally |
| `/` | Filter paths (case-insensitive). `Enter` applies; `Esc` returns or clears |
| `Tab` | Switch between the tree and viewer |
| `[` and `]` | Resize the tree, or drag the divider |
| `i` | Toggle between Seti icons and plain symbols |
| `v`, `Shift+↑`/`↓` | Select a range of lines (or drag across lines) |
| `y`, right-click | Copy the current line or selection via OSC 52 |
| `u`, `q` | Refresh, quit |

Icon preference, tree width, and expanded folders per worktree are saved in `.bb/files.json`. The viewer skips symlinks, binary files, and files over 1,000,000 bytes or 20,000 lines. Paths must be valid UTF-8.

### Changes

**Local** separates merge conflicts, staged changes, and unstaged changes. A partially staged file appears twice so you can inspect each side independently. **Branch** compares the working tree with its merge base on the main branch. **Last commit** compares `HEAD` with its first parent. Both comparisons are read-only.

| Key | Action |
| --- | --- |
| `1`, `2`, `3` | Show Local, Branch, or Last commit |
| `Tab`, `j`/`k`, arrows | Switch panes, move through files, or scroll the diff |
| `Space`, `e` | Select/deselect a changed line, toggle expanded context |
| `s` | Stage selected lines, the line under the cursor, or the highlighted file |
| `u`, `d` | Unstage or discard the selected lines or file |
| `g`, `U`, `D` | Stage, unstage, or discard the group (group discard skips untracked files) |
| `o`, `t`, `b` | Keep current, incoming, or both conflict versions (`O`/`T`/`B` for all blocks) |
| `c`, `Ctrl-S` | Write a commit message and commit staged changes with Git hooks |
| `?`, `r`, `q` | Show shortcuts, refresh, quit |

Discard requires **Y** to confirm. Discarding an individual untracked file deletes it. Press **Esc** to cancel.

### Review

| Key | Action |
| --- | --- |
| `?`, `Enter`, `Esc` | Open Actions, activate a choice, go back |
| `j`/`k`, arrows, `Tab` | Move or scroll within a pane. Tab cycles through Reviewers, Findings and Detail |
| `b`, `B` | Focus Reviewers or expand/collapse the pane |
| `m` | Cycle the comparison shown in Reviewers |
| `Space`, `A` | Toggle one reviewer or all in the pane. Click a checkbox to toggle it |
| `Enter` in Reviewers | Run the highlighted reviewer (even if current), or cancel its active run |
| `r` | Choose a comparison and run checked reviewers, skipping current or running ones |
| `w` | Open the Review coverage panel (untracked files outside working-tree reviews and files excluded by reviewer `ignore-paths` globs) |
| `f`, `d`, `c` | Toggle queued, toggle dismissed, clear the decision |
| `D` | Delete the selected finding |
| `a` | Queue undecided, available findings across all comparisons |
| `n` | Edit a note (`Enter` adds a line, `Esc` saves, `Ctrl-G` discards) |
| `e`, `Enter` | Toggle a file diff excerpt around the selected finding |
| `v`, `h`, `Y` | Preview a fix queue, select the terminal host, launch the fix |
| `p` | Switch to the previous worktree |
| `u`, `q` | Refresh, quit (running reviews continue in the background) |

If no reviewers are installed yet, the Review tab shows the discovery paths and a minimal reviewer example.

Reviewer selections are remembered per worktree during the session. They leave findings and fix queues unchanged. Fix previews exclude unavailable paths. Review the destination before pressing **Y**. Optional terminal host integrations (Rex and Herdr) can launch fixes in a split or background terminal; when unavailable, the preview shows a manual command for the same worktree.

### Settings

Press **S** or click Settings to edit the saved review and fix profiles (runner, model, and effort). These apply across worktrees of this repository and can also be edited with `bb config`.

The **Provider quotas** panel displays current Codex, Claude, and AGY quota windows (percent used and reset countdowns) using each provider CLI's existing login. Providers without usable quotas are hidden.

## CLI reference

### Manage worktrees

Use `bb wt` as shorthand for `bb worktree` and `rm` for `remove` (e.g., `bb wt rm feat/auth`).

```sh
bb worktree list
bb worktree list --branches
bb worktree add feat/auth
bb worktree add feat/auth --no-open
bb worktree add feat/auth --base origin/main --path ~/tmp/auth
cd "$(bb worktree add feat/auth --print-path)"
bb worktree open [path|branch] [--app rex|herdr]
bb worktree merge [path|branch] [--keep-branch]
bb worktree remove feat/auth --delete-branch
bb worktree prune
bb worktree status
bb worktree conflicts [path|branch]
bb worktree include [--dry-run] [--allow-large] [path]
bb worktree hook install | enable | disable
```

Every `bb worktree` subcommand supports `--json` and returns machine-readable error codes (`dirty_worktree`, `locked_worktree`, `destination_exists`, `ambiguous_remote`, etc.) on actionable failures. New worktrees default to `~/.worktrees/<repo>/<branch>` (replacing `/` with `-`), start from the main checkout's `HEAD`, and copy missing gitignored files matching `.worktreeinclude` without overwriting existing files or symlinks.

`bb worktree conflicts` checks worktree pairs for overlapping tracked changes and structural rename/path conflicts, simulating merges with `git merge-tree --write-tree`. Each checkout is compared as one isolated snapshot using the working-tree contents of tracked paths (including staged additions) via temporary indexes and temporary Git objects, leaving every checkout, real index, and real object database untouched. Definitive results are cached per repository by both snapshots, merge base(s), and effective merge configuration in the main checkout's `.bb/cache/conflicts.json` (bypassed when external `merge.*.driver` drivers are configured); pairs involving the selected worktree are compared first, untracked files are excluded from simulation with non-ignored untracked paths listed separately, and missing history or unsupported merge simulations are reported as `unknown`.

`bb worktree merge` targets the main branch (`origin/HEAD`, `main`, or `master`). Start with a clean linked worktree and a clean main checkout.

- For a github.com `origin`, bb uses `gh` to find an open PR from the same repository and branch. A single PR must target the main branch and match the local commit. bb requests a merge commit on GitHub, then fetches and fast-forwards the local main checkout. JSON includes `pr_number`.
- If lookup fails, matches are ambiguous, or GitHub refuses the merge, bb stops. If local sync fails after GitHub merges, bb reports that the PR merged and keeps the worktree.
- With no matching open PR or no GitHub origin, bb merges locally and aborts conflicts automatically.

After success bb removes the worktree and deletes the local branch unless you pass `--keep-branch`.

### Manage decision records (ADRs)

ADRs live as Git-native Markdown files in `docs/adr/` (overrideable with `--dir` or `BB_ADR_DIR`), named `YYYYMMDD-<slug>.md` so parallel worktrees do not collide on sequence numbers.

```sh
bb adr init
bb adr new "Use repository classes for DB access" --scope "src/api/**" --tag database --author "agent:claude-code"
bb adr list
bb adr list --all --tag database --query repository
bb adr show 20261222-use-repository-classes-for-db-access
bb adr match src/api/users.ts --full
bb adr match --diff --mode branch --json
bb adr status 20261222-use-repository-classes-for-db-access accepted
bb adr check
bb adr check --diff --json
```

Each ADR uses YAML frontmatter (`status`, `date`, `scope`, `tags`, `author`, `supersedes`, optional `rules`) and required Markdown sections (`Context`, `Decision`, `Rejected Alternatives`). An empty `scope` makes the ADR repo-wide. Transitioning an ADR to `accepted` automatically marks any ADRs in `supersedes` as `superseded` (pass `--no-cascade` to skip).

Optional in-process `rules` on `accepted` ADRs are enforced by `bb adr check` without executing shell commands:

- `forbid: <regex>` — fails when any line in matching files matches the regex
- `require: <regex>` — fails when a matching file does not match the regex
- `forbid-path: <glob>` — fails when any matching file path matches the glob
- Optional `paths: [...]` (defaults to ADR `scope` or `**`), `exclude: [...]`, and `message: "..."`

When a repository has an ADR directory, `bb review` injects matching `accepted` ADR summaries (and any deterministic rule violations on changed files) into reviewer prompts and enables `reviewer-adr`. Repositories without an ADR directory skip `reviewer-adr` automatically.

### Custom reviewers

`bb` discovers reviewer Markdown files with `ai-review: reviewer` in their YAML frontmatter from:

- **Repository**: `.claude/agents/`, `.codex/agents/`, `.agents/agents/`
- **Global**: `~/.claude/agents/`, `~/.codex/agents/`, `~/.gemini/config/agents/`

Repository reviewers override global ones, and the active runner's directory takes precedence over other harnesses. Only run reviews in repositories whose reviewer instructions you trust.

Supported frontmatter fields:

- `ai-review: reviewer` (required)
- `name`: unique identifier (defaults to the filename without `.md`)
- `display-name`: optional label for the UI
- `description`: short summary shown in `bb review reviewers`
- `finding-sections`: optional list of section headings (defaults to `[Problem, When, Impact]`)
- `ignore-paths`: optional comma-separated globs to exclude from this reviewer's diff

### Review a change

```sh
bb status
bb review reviewers
bb review run
bb review run reviewer-bugs --force
bb review cancel reviewer-bugs
bb review cancel --all
bb review usage
bb findings list --open --json
bb findings list --reviewer reviewer-bugs
bb diff --mode branch -- path/to/file
```

`status` covers the worktree. Other review commands operate on a single comparison: `--mode branch`, `--mode last-commit`, or `--mode uncommitted` (omitting it selects `branch` when available and falls back to `uncommitted`).

A run skips current or running reviewers; use `--force` for an explicit rerun. Failed and cancelled reviewers keep their previous results. Partial failures exit nonzero and report errors alongside successful results.

Reviewers read numbered patches pinned to tracked snapshots. `bb diff` accepts `--base REF` or `--since TREE`, an optional `--tree TREE`, repeatable `--exclude GLOB`, and literal paths after `--`. An incremental review can resume a compatible session within 50 minutes, and compatible fresh reviewers share one neutral warm-up when their provider supports forks.

### Decide and fix

```sh
bb findings update reviewer-bugs/a1b2c3d4 --note "Verify the empty case"
bb findings update reviewer-bugs/a1b2c3d4 reviewer-tests/1234abcd --mark queued --if-clear
bb findings update reviewer-bugs/a1b2c3d4 --mark dismissed --note "Intentional"
bb findings delete reviewer-bugs/a1b2c3d4
bb fix run --queued
bb fix run reviewer-bugs/a1b2c3d4
bb fix run --all --reviewer reviewer-bugs --headless --json
```

Update one or more findings atomically. Marks are `clear`, `queued`, `fixing`, `fixed`, and `dismissed`. Use `--if-clear` to change only undecided marks. An empty note clears it.

Select exactly one of `--queued`, `--all` (queued and undecided), or explicit keys. The first two support `--reviewer`. Explicit keys optionally accept `@REVISION` to reject changed findings.

- **Interactive runs** inherit the terminal. On clean exit, explicit decisions survive and unchanged items return to the queue.
- **Headless runs** require a complete report and mark verified fixes automatically. Unresolved findings return to the queue. The default 30-minute deadline can be changed with `--timeout SECONDS`.

### Configuration

```sh
bb config get
bb config get review --resolved --json
bb config get --options --json       # Include provider effort choices
bb config set review --runner codex --model default --effort low
bb config set fix --runner claude --model opus --effort high
```

Run `bb config set` inside the repository. Outside Git, `bb config get` shows defaults. Changing provider resets omitted model and effort; changing model resets omitted effort. Pass `default` to clear either override. Resolution order: command flags → `BB_RUNNER` / `BB_FIX_RUNNER` → saved settings → first available of `claude`, `codex`, and `agy`.

## Machine clients

Use `--json` for structured output. `bb status --json` returns `repo`, `branch`, `defaultMode`, and `comparisons` keyed by mode. Each comparison contains either an availability error or `scope`, `mode`, `base`, `tree`, `hash`, `fileCount`, `coverage`, `reviewers`, latest batch `usage`, `findings`, and `errors`. Inside `coverage`, `trackedCount` is the number of tracked changed paths in the comparison, `reviewedCount` is the number of those paths accepted by at least one current (non-stale) active reviewer result, `untrackedCount` is the number of non-ignored untracked working-tree paths (`0` for `last-commit`), `excludedCount` is the number of tracked changed paths skipped by every active reviewer's `ignore-paths` globs, `reviewerExclusions` lists per-reviewer glob exclusion counts, and `fingerprint` hashes those coverage path sets. Pass `--files` to replace `fileCount` with per-file `files` statistics and include `coverage.untrackedFiles`, `coverage.excludedFiles`, and per-reviewer excluded paths. Pass the original opaque `--scope` and `--mode` on mutations to reject a branch switch.

For an existing session, call `bb fix claim REVIEWER/ID@REVISION --json`, deliver the returned prompt, and call `bb fix finish CLAIM_ID --sent` within four minutes (or `--cancel` on failure).

## Storage

Run `bb init` anywhere inside a checkout to create its ignored `.bb/` directory, worktree ID, cache directory and three review mode directories. Setup is optional. Repeating the command preserves existing files and returns the same ID. `bb init --json` returns the absolute `path` of the directory and its `id`.

Git discovers worktrees, including checkouts created outside bb. `bb wt list --json` includes an optional `id` on each initialized worktree. Listing never initializes a checkout. `bb wt add` initializes new checkouts when possible. Other checkouts get an ID on their first local state write. Removing and recreating the same checkout gives it a new ID.

A populated checkout might contain the following files. Settings and cached conflict results live in the main checkout and apply to the repository. File preferences and reviews belong to each checkout.

```text
.bb/
├── .gitignore
├── worktree-id
├── settings.json
├── files.json
├── cache/
│   ├── conflicts.json
│   └── conflicts.json.lock
└── reviews/
    ├── branch/
    │   └── main/
    │       ├── review.json
    │       ├── claim.json          # only during a fix
    │       └── runs/
    │           └── <run-id>/
    │               ├── run.json
    │               ├── usage.json
    │               └── bugs/
    │                   └── a1b2c3d4.md
    ├── uncommitted/
    └── last-commit/
```

Each mode keeps separate branch directories. Branch names encode slashes as `%2F`, uppercase letters and other special bytes as percent escapes. Long names get a digest suffix. Switching back restores that branch’s findings. Each `review.json` stores checkout identity, active jobs, current failures, the most recent run ID (`latest_batch`) and the last successful run ID per reviewer (`latest`). The dashboard reads each checkout directly. bb excludes `.bb/` from worktree includes.

Edit a finding directly in Markdown or use `bb findings update`. The JSON frontmatter holds the file, line, severity, kind and mark. The body holds the title, reviewer sections, optional suggestion and notes. Keep the final `## Notes` heading, and leave the filename and reviewer directory intact. Use `bb findings delete` to remove documents. Direct edits change the finding revision and invalidate older fix selections. Avoid saving an editor buffer while bb is updating the same review.

Each invocation that starts work creates one run folder named with a UTC timestamp and a UUID. Reviewers share the folder. `run.json` records the comparison, reviewer outcomes and document revisions. `usage.json` includes attempts and shared warm-ups. Status shows usage for the latest run. `bb review usage` reads across runs.

A successful rerun advances only the reviewers that completed. Failed or cancelled reviewers keep their previous findings. Edits and marks update the current Markdown file. Once a newer result replaces it, the old file stays in its run folder with its last mark and notes. Explicit deletion removes the selected current file. History lasts until you remove the worktree.

Writers lock the checkout and publish changed files atomically, updating the comparison pointer last. bb replays interrupted multi-file writes from a temporary `.pending.json`. On the first write to an older flat comparison, bb moves its remaining findings to `runs/imported/` and groups usage by original batch ID. Earlier overwritten findings cannot be recovered.

**Upgrading from SQLite** — Finish active work with the old binary first. bb starts fresh and leaves the old database and backups untouched. It ignores `BB_DB`. Reapply saved profiles with `bb config set` in each repository. Provider credentials and reviewer definitions continue to use their existing locations.


## Development

From the repository root, run the same checks as CI:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked --all-targets
cargo build --locked
./target/debug/bb adr check
```

The workspace tests require Git, Bash, and Python 3 for the PTY harness and a fake provider.
Cargo runs the CLI integration tests in `apps/bb-cli/tests/` against the `bb` binary it
builds for the suite. Run that suite alone with `cargo test -p bb-cli --test integration`.
Run `cargo fmt --all` to apply Rust formatting. The desktop frontend's npm commands
are in the [bbui guide](apps/bb-ui/README.md).

### Architecture

- [bb-cli](apps/bb-cli) builds the `bb` executable and owns argument parsing, command dispatch, text and JSON output, and exit codes.
  Its [`ui` module](apps/bb-cli/src/ui) owns terminal rendering, input, and session state.
- [bb-core](crates/bb-core) provides shared operations for Git, worktrees, ADRs, changes, reviews, and jobs. It also owns storage, provider protocols, and terminal host adapters.
- [bb-ui](apps/bb-ui) is the macOS desktop client. It invokes `bb` with `--json` for shared operations and has a separate Tauri build and lockfile.
