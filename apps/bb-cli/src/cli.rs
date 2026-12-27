use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    Branch,
    LastCommit,
    Uncommitted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Role {
    Review,
    Fix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Mark {
    Clear,
    Queued,
    Fixing,
    Fixed,
    Dismissed,
}

#[derive(Parser)]
#[command(
    name = "bb",
    version,
    about = "Manage Git worktrees, review changes, triage findings and run fixes"
)]
pub struct Cli {
    /// Print structured JSON for commands that support it
    #[arg(long, global = true)]
    pub json: bool,
    /// Choose the Git comparison where applicable
    #[arg(long, global = true)]
    pub mode: Option<Mode>,
    /// Guard review actions with the scope from bb status --json
    #[arg(long, global = true)]
    pub scope: Option<String>,
    #[arg(long, hide = true)]
    pub ui_launch: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Create the ignored .bb/ directory and worktree ID
    ///
    /// bb creates state as needed. Running init again preserves reviews
    /// and the existing ID. Use --json to print the directory path and ID.
    Init,
    /// Open the terminal UI for worktrees, files, changes, reviews and settings
    Ui {
        /// Follow the active worktree path written to this file
        #[arg(long, hide = true, value_name = "PATH")]
        follow_worktree: Option<std::path::PathBuf>,
    },
    /// Show review status for each comparison in this worktree
    Status {
        /// Include per-file statistics
        #[arg(long)]
        files: bool,
    },
    /// Run and manage reviews for this worktree
    #[command(subcommand)]
    Review(Review),
    /// Inspect and edit Markdown findings in this worktree
    ///
    /// Files live under .bb/reviews/<mode>/<branch>/runs/<run-id>/<reviewer>/<id>.md.
    /// Edit the text or mark in place. Use bb findings delete to remove a finding.
    #[command(subcommand)]
    Findings(Findings),
    /// Run fixes or claim findings for an existing session
    #[command(subcommand)]
    Fix(Fix),
    /// Show a numbered tracked patch
    Diff {
        /// Compare the working tree against this Git revision
        #[arg(long, conflicts_with = "since")]
        base: Option<String>,
        /// Compare the tracked snapshot against this earlier revision
        #[arg(long)]
        since: Option<String>,
        /// Use this Git tree as the end of the comparison
        #[arg(long)]
        tree: Option<String>,
        /// Exclude files matching this glob (repeatable)
        #[arg(long)]
        exclude: Vec<String>,
        /// Limit the patch to these paths
        #[arg(last = true)]
        paths: Vec<String>,
    },
    /// Manage review and fix profiles for this repository
    ///
    /// Worktrees share .bb/settings.json in the main checkout. Run bb config set
    /// inside the repository. Outside Git, bb config get shows defaults.
    #[command(subcommand)]
    Config(Config),
    /// Manage Git worktrees, includes and hooks
    #[command(subcommand, visible_alias = "wt")]
    Worktree(Worktree),
    /// Manage Architecture Decision Records (ADRs)
    Adr(Adr),
}

#[derive(Args, Default)]
pub struct Overrides {
    /// Choose the provider CLI
    #[arg(long, value_parser = ["claude", "codex", "agy"])]
    pub runner: Option<String>,
    /// Model name or default to clear the override
    #[arg(long)]
    pub model: Option<String>,
    /// Reasoning effort or default to clear the override
    #[arg(long)]
    pub effort: Option<String>,
}
#[derive(Args, Default)]
pub struct Filter {
    /// Hide fixed and dismissed findings
    #[arg(long)]
    pub open: bool,
    /// Filter the displayed findings by reviewer
    #[arg(long)]
    pub reviewer: Option<String>,
}
#[derive(Subcommand)]
pub enum Review {
    /// Run applicable reviewers, optionally limited to named reviewers
    Run {
        reviewers: Vec<String>,
        /// Rerun reviewers with current results, skipping active jobs
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        profile: Overrides,
        #[command(flatten)]
        filter: Filter,
    },
    /// Cancel running reviews without removing previous results
    Cancel {
        #[arg(required_unless_present = "all")]
        reviewers: Vec<String>,
        /// Cancel all active reviewers for this comparison
        #[arg(long, conflicts_with = "reviewers")]
        all: bool,
    },
    /// List installed reviewers and their current status
    Reviewers,
    /// Show recorded token usage for this comparison in the current worktree
    Usage,
}
#[derive(Subcommand)]
pub enum Findings {
    /// List findings and decisions for the selected comparison
    List(Filter),
    /// Update marks or notes for one or more findings together
    Update {
        #[arg(required = true, value_name = "REVIEWER/ID")]
        ids: Vec<String>,
        /// Set the decision on each selected finding
        #[arg(long, required_unless_present = "note")]
        mark: Option<Mark>,
        /// Replace the note on each selected finding
        #[arg(long)]
        note: Option<String>,
        /// Apply the mark only to findings currently marked clear
        #[arg(long, requires = "mark")]
        if_clear: bool,
    },
    /// Delete findings and their Markdown files from this comparison
    Delete {
        #[arg(required = true, value_name = "REVIEWER/ID")]
        ids: Vec<String>,
    },
}
#[derive(Args)]
#[group(required = true, multiple = false, id = "selection")]
pub struct Selection {
    /// Select queued findings only
    #[arg(long)]
    pub queued: bool,
    /// Select all available clear and queued findings
    #[arg(long)]
    pub all: bool,
    #[arg(value_name = "REVIEWER/ID[@REV]")]
    pub ids: Vec<String>,
}
#[derive(Args)]
pub struct Choose {
    #[command(flatten)]
    pub selection: Selection,
    /// Limit --queued or --all to one reviewer
    #[arg(long, conflicts_with = "ids")]
    pub reviewer: Option<String>,
}
#[derive(Subcommand)]
pub enum Fix {
    /// Launch one interactive session or request a verified headless report
    Run {
        #[command(flatten)]
        choose: Choose,
        #[command(flatten)]
        profile: Overrides,
        /// Run without a terminal and require a report for every selected finding
        #[arg(long)]
        headless: bool,
        /// Headless deadline in seconds (default 1800)
        #[arg(long, requires="headless",value_parser=clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
    },
    /// Reserve findings for an existing session with a four-minute claim
    Claim(Choose),
    /// Mark claimed findings as fixing with --sent or release them with --cancel
    Finish {
        id: String,
        /// Confirm delivery to the session
        #[arg(long, required_unless_present = "cancel", conflicts_with = "cancel")]
        sent: bool,
        /// Release the claim without changing decisions
        #[arg(long)]
        cancel: bool,
    },
}
#[derive(Subcommand)]
pub enum Config {
    /// Show repository profiles with defaults for unset values
    ///
    /// Reads .bb/settings.json from the main checkout. If the file is absent or
    /// you are outside Git, bb shows defaults without creating a file.
    Get {
        role: Option<Role>,
        /// Apply BB_RUNNER and BB_FIX_RUNNER overrides
        #[arg(long)]
        resolved: bool,
        /// Include supported provider effort levels
        #[arg(long, conflicts_with = "role")]
        options: bool,
    },
    /// Save a profile in .bb/settings.json in the main checkout
    Set {
        role: Role,
        #[command(flatten)]
        profile: Overrides,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum OpenApp {
    Rex,
    Herdr,
}

#[derive(Subcommand)]
pub enum Worktree {
    /// List worktrees registered with Git
    ///
    /// JSON includes the local ID when available. Listing leaves uninitialized worktrees unchanged.
    List {
        /// Also list branches available for checkout
        #[arg(long)]
        branches: bool,
    },
    /// Find a worktree or create and open one
    ///
    /// New checkouts get their own .bb/ directory and ID when possible.
    Add {
        branch: String,
        /// Starting point for a new branch
        #[arg(long)]
        base: Option<String>,
        /// Override the generated destination path
        #[arg(long)]
        path: Option<String>,
        /// Resolve ambiguous remote branches
        #[arg(long)]
        remote: Option<String>,
        /// Skip automatic .worktreeinclude copying
        #[arg(long)]
        no_include: bool,
        /// Skip opening a newly created worktree
        #[arg(long)]
        no_open: bool,
        /// Print only the resulting absolute path, without opening
        #[arg(long, conflicts_with = "json")]
        print_path: bool,
    },
    /// Open a worktree in Rex, Herdr or the current terminal app
    Open {
        /// Worktree path or branch name (defaults to current worktree)
        target: Option<String>,
        /// Target application (defaults to the current app)
        #[arg(long)]
        app: Option<OpenApp>,
    },
    /// Merge a linked worktree into the main checkout via GitHub or locally, then remove it
    ///
    /// Removing the worktree deletes its local reviews, findings and notes, even with --keep-branch.
    Merge {
        /// Worktree path or branch name (defaults to current worktree)
        path: Option<String>,
        /// Keep the branch after merging and removing the worktree
        #[arg(long)]
        keep_branch: bool,
    },
    /// Remove a linked worktree and its local .bb/ state
    ///
    /// Removing the checkout deletes its reviews, findings and notes even if you keep the branch.
    #[command(visible_alias = "rm")]
    Remove {
        /// Worktree path or branch name
        path: String,
        /// Discard uncommitted changes
        #[arg(short, long)]
        force: bool,
        /// Delete the branch after removing the worktree (if merged)
        #[arg(long)]
        delete_branch: bool,
    },
    /// Clean up stale worktree registrations
    Prune,
    /// Inspect the current worktree, includes and hook
    Status,
    /// Predict merge conflicts between worktrees
    Conflicts {
        /// Prioritize comparisons involving this worktree path or branch (defaults to current worktree)
        target: Option<String>,
    },
    /// Copy missing ignored files matched by .worktreeinclude
    ///
    /// bb always excludes the worktree’s .bb/ directory.
    Include {
        path: Option<String>,
        /// Count matching files without copying
        #[arg(long)]
        dry_run: bool,
        /// Copy even when more than 2000 files match
        #[arg(long)]
        allow_large: bool,
    },
    /// Manage the repository's post-checkout hook
    #[command(subcommand)]
    Hook(WorktreeHook),
}

#[derive(Subcommand)]
pub enum WorktreeHook {
    /// Install or update the managed post-checkout hook
    Install,
    /// Explicitly re-enable and install the hook
    Enable,
    /// Remove the managed hook and remember the preference
    Disable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AdrStatusArg {
    Proposed,
    Accepted,
    Deprecated,
    Superseded,
}

#[derive(Args)]
pub struct Adr {
    /// Override the ADR directory (defaults to BB_ADR_DIR or docs/adr)
    #[arg(long, global = true)]
    pub dir: Option<String>,
    #[command(subcommand)]
    pub command: AdrCommand,
}

#[derive(Subcommand)]
pub enum AdrCommand {
    /// Initialize the ADR directory and print an AGENTS.md snippet
    Init,
    /// Create a new ADR Markdown file
    New {
        /// Short title for the decision
        title: String,
        /// Initial status (defaults to proposed)
        #[arg(long, value_enum, default_value_t = AdrStatusArg::Proposed)]
        status: AdrStatusArg,
        /// Decision date in YYYY-MM-DD format (defaults to today UTC)
        #[arg(long)]
        date: Option<String>,
        /// Repeatable path globs this ADR governs (empty = repo-wide)
        #[arg(long = "scope")]
        scope: Vec<String>,
        /// Repeatable tags
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Author identifier (e.g. human:name or agent:claude-code)
        #[arg(long)]
        author: Option<String>,
        /// Repeatable ADR IDs this decision supersedes
        #[arg(long = "supersedes")]
        supersedes: Vec<String>,
        /// Read Markdown body from a file (or '-' for stdin)
        #[arg(long)]
        body_file: Option<String>,
    },
    /// List ADRs (defaults to accepted)
    List {
        /// Include ADRs of all statuses
        #[arg(long, conflicts_with = "status")]
        all: bool,
        /// Filter by one or more statuses
        #[arg(long, value_enum)]
        status: Vec<AdrStatusArg>,
        /// Filter by tag
        #[arg(long)]
        tag: Option<String>,
        /// Filter by case-insensitive substring in ID, title, or body
        #[arg(long)]
        query: Option<String>,
    },
    /// Show full details and body of one ADR
    Show {
        /// Exact ID or unique prefix/substring
        id: String,
    },
    /// Find accepted ADRs governing the given paths or current diff
    Match {
        /// Repo-relative file paths to match
        #[arg(conflicts_with = "diff")]
        paths: Vec<String>,
        /// Match against changed paths in the current Git comparison
        #[arg(long)]
        diff: bool,
        /// Include full Markdown bodies and rules
        #[arg(long)]
        full: bool,
    },
    /// Transition an ADR's status
    Status {
        /// Exact ID or unique prefix/substring
        id: String,
        /// New status
        #[arg(value_enum)]
        status: AdrStatusArg,
        /// Do not mark superseded ADRs as superseded when accepting
        #[arg(long)]
        no_cascade: bool,
    },
    /// Validate ADR frontmatter, graph integrity, and executable rules
    Check {
        /// Restrict rule checks to explicit repo-relative paths
        #[arg(conflicts_with_all = ["diff", "schema_only"])]
        paths: Vec<String>,
        /// Restrict rule checks to changed files in the current Git comparison
        #[arg(long, conflicts_with = "schema_only")]
        diff: bool,
        /// Validate ADR metadata and links only; skip code rule scanning
        #[arg(long)]
        schema_only: bool,
    },
}

impl From<&Overrides> for bb_core::domain::Overrides {
    fn from(value: &Overrides) -> Self {
        Self {
            runner: value.runner.clone(),
            model: value.model.clone(),
            effort: value.effort.clone(),
        }
    }
}

impl From<&Filter> for bb_core::domain::Filter {
    fn from(value: &Filter) -> Self {
        Self {
            open: value.open,
            reviewer: value.reviewer.clone(),
        }
    }
}

impl From<&Selection> for bb_core::domain::Selection {
    fn from(value: &Selection) -> Self {
        Self {
            queued: value.queued,
            all: value.all,
            ids: value.ids.clone(),
        }
    }
}

impl From<&Choose> for bb_core::domain::Choose {
    fn from(value: &Choose) -> Self {
        Self {
            selection: (&value.selection).into(),
            reviewer: value.reviewer.clone(),
        }
    }
}

impl From<Mode> for bb_core::domain::Mode {
    fn from(value: Mode) -> Self {
        match value {
            Mode::Branch => Self::Branch,
            Mode::LastCommit => Self::LastCommit,
            Mode::Uncommitted => Self::Uncommitted,
        }
    }
}

impl From<Role> for bb_core::domain::Role {
    fn from(value: Role) -> Self {
        match value {
            Role::Review => Self::Review,
            Role::Fix => Self::Fix,
        }
    }
}

impl From<Mark> for bb_core::domain::Mark {
    fn from(value: Mark) -> Self {
        match value {
            Mark::Clear => Self::Clear,
            Mark::Queued => Self::Queued,
            Mark::Fixing => Self::Fixing,
            Mark::Fixed => Self::Fixed,
            Mark::Dismissed => Self::Dismissed,
        }
    }
}

impl From<OpenApp> for bb_core::domain::OpenApp {
    fn from(value: OpenApp) -> Self {
        match value {
            OpenApp::Rex => Self::Rex,
            OpenApp::Herdr => Self::Herdr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn clap_command_debug_assert_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_explains_where_state_lives_and_when_it_is_removed() {
        for (args, expected) in [
            ("init", "preserves reviews"),
            ("config get", ".bb/settings.json"),
            ("config set", "main checkout"),
            (
                "findings",
                ".bb/reviews/<mode>/<branch>/runs/<run-id>/<reviewer>/<id>.md",
            ),
            ("wt merge", "findings and notes"),
            ("wt rm", "findings and notes"),
        ] {
            let error = Cli::try_parse_from(
                ["bb"]
                    .into_iter()
                    .chain(args.split_whitespace())
                    .chain(["--help"]),
            )
            .err()
            .unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(error.to_string().contains(expected), "{args}: {error}");
        }
    }

    #[test]
    fn cli_rejects_conflicting_missing_and_out_of_range_arguments() {
        let invalid: &[&[&str]] = &[
            &["bb", "diff", "--base", "main", "--since", "HEAD~1"],
            &["bb", "review", "cancel"],
            &["bb", "review", "cancel", "--all", "sec"],
            &["bb", "findings", "update", "sec/1"],
            &[
                "bb",
                "findings",
                "update",
                "sec/1",
                "--note",
                "hi",
                "--if-clear",
            ],
            &["bb", "findings", "delete"],
            &["bb", "fix", "claim", "--reviewer", "sec", "sec/1"],
            &["bb", "fix", "run", "--all", "--headless", "--timeout", "0"],
            &["bb", "fix", "run", "--all", "--timeout", "60"],
            &["bb", "config", "get", "review", "--options"],
            &["bb", "worktree", "add", "feat", "--print-path", "--json"],
            &["bb", "config", "set", "review", "--runner", "bogus"],
            &["bb", "adr", "list", "--all", "--status", "accepted"],
            &["bb", "adr", "match", "--diff", "src/a.rs"],
            &["bb", "adr", "check", "--diff", "--schema-only"],
            &["bb", "adr", "status", "20261222-test", "bogus"],
        ];
        for args in invalid {
            assert!(
                Cli::try_parse_from(*args).is_err(),
                "expected parse failure for {args:?}"
            );
        }
    }

    #[test]
    fn cli_accepts_aliases_and_global_flags_before_or_after_subcommand() {
        let parsed = Cli::try_parse_from(["bb", "wt", "rm", "feat", "--json", "--mode", "branch"])
            .expect("wt rm with trailing global flags should parse");
        assert!(parsed.json);
        assert_eq!(parsed.mode, Some(Mode::Branch));
        assert!(matches!(
            parsed.command,
            Command::Worktree(Worktree::Remove { ref path, .. }) if path == "feat"
        ));

        let leading = Cli::try_parse_from(["bb", "--json", "--scope", "abc", "status", "--files"])
            .expect("leading global flags should parse");
        assert!(leading.json);
        assert_eq!(leading.scope.as_deref(), Some("abc"));
        assert!(matches!(leading.command, Command::Status { files: true }));

        let merge = Cli::try_parse_from(["bb", "wt", "merge", "feat/x", "--keep-branch"])
            .expect("wt merge should parse");
        assert!(matches!(
            merge.command,
            Command::Worktree(Worktree::Merge {
                path: Some(ref p),
                keep_branch: true,
            }) if p == "feat/x"
        ));

        let merge_cur =
            Cli::try_parse_from(["bb", "worktree", "merge"]).expect("worktree merge should parse");
        assert!(matches!(
            merge_cur.command,
            Command::Worktree(Worktree::Merge {
                path: None,
                keep_branch: false,
            })
        ));

        let conflicts_cur =
            Cli::try_parse_from(["bb", "wt", "conflicts", "--json"]).expect("wt conflicts parses");
        assert!(conflicts_cur.json);
        assert!(matches!(
            conflicts_cur.command,
            Command::Worktree(Worktree::Conflicts { target: None })
        ));

        let conflicts_target = Cli::try_parse_from(["bb", "worktree", "conflicts", "feat/auth"])
            .expect("worktree conflicts with target parses");
        assert!(matches!(
            conflicts_target.command,
            Command::Worktree(Worktree::Conflicts { target: Some(ref t) }) if t == "feat/auth"
        ));
    }
}
