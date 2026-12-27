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
    about = "Manage Git worktrees, review comparisons, triage findings and launch fixes"
)]
pub struct Cli {
    #[arg(long, global = true)]
    pub json: bool,
    #[arg(long, global = true)]
    pub mode: Option<Mode>,
    /// Reject actions if the worktree or branch changed
    #[arg(long, global = true)]
    pub scope: Option<String>,
    #[arg(long, hide = true)]
    pub ui_launch: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Initialize local bb state in this worktree
    Init,
    /// Browse and triage Oracle reviews interactively
    Ui {
        /// Follow the active worktree path written to this file
        #[arg(long, hide = true, value_name = "PATH")]
        follow_worktree: Option<std::path::PathBuf>,
    },
    /// Show all comparisons in this worktree
    Status {
        /// Include per-file statistics
        #[arg(long)]
        files: bool,
    },
    /// Run and manage code reviews
    #[command(subcommand)]
    Review(Review),
    /// Inspect findings and record decisions
    #[command(subcommand)]
    Findings(Findings),
    /// Launch fixes or lease findings for external delivery
    #[command(subcommand)]
    Fix(Fix),
    /// Show a numbered tracked patch
    Diff {
        #[arg(long, conflicts_with = "since")]
        base: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        tree: Option<String>,
        #[arg(long)]
        exclude: Vec<String>,
        #[arg(last = true)]
        paths: Vec<String>,
    },
    /// Manage machine-wide profiles
    #[command(subcommand)]
    Config(Config),
    /// Manage Git worktrees, includes and hooks
    #[command(subcommand, visible_alias = "wt")]
    Worktree(Worktree),
    /// Manage Agent/Architecture Decision Records (ADRs)
    Adr(Adr),
}

#[derive(Args, Default)]
pub struct Overrides {
    #[arg(long, value_parser = ["claude", "codex", "agy"])]
    pub runner: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub effort: Option<String>,
}
#[derive(Args, Default)]
pub struct Filter {
    #[arg(long)]
    pub open: bool,
    #[arg(long)]
    pub reviewer: Option<String>,
}
#[derive(Subcommand)]
pub enum Review {
    /// Run applicable reviewers, optionally limited to named reviewers
    Run {
        reviewers: Vec<String>,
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
        #[arg(long, conflicts_with = "reviewers")]
        all: bool,
    },
    /// List installed reviewers and their current status
    Reviewers,
    /// Show all review attempts for this comparison
    Usage,
}
#[derive(Subcommand)]
pub enum Findings {
    /// List findings and their current decisions
    List(Filter),
    /// Update one or more REVIEWER/ID keys atomically
    Update {
        #[arg(required = true)]
        ids: Vec<String>,
        #[arg(long, required_unless_present = "note")]
        mark: Option<Mark>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long, requires = "mark")]
        if_clear: bool,
    },
    /// Delete one or more REVIEWER/ID keys atomically
    Delete {
        #[arg(required = true)]
        ids: Vec<String>,
    },
}
#[derive(Args)]
#[group(required = true, multiple = false, id = "selection")]
pub struct Selection {
    #[arg(long)]
    pub queued: bool,
    #[arg(long)]
    pub all: bool,
    #[arg(value_name = "REVIEWER/ID[@REV]")]
    pub ids: Vec<String>,
}
#[derive(Args)]
pub struct Choose {
    #[command(flatten)]
    pub selection: Selection,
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
        #[arg(long)]
        headless: bool,
        /// Headless deadline in seconds (default 1800)
        #[arg(long, requires="headless",value_parser=clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
    },
    /// Lease findings for delivery to an existing session
    Claim(Choose),
    /// Confirm delivery or release an external claim
    Finish {
        id: String,
        #[arg(long, required_unless_present = "cancel", conflicts_with = "cancel")]
        sent: bool,
        #[arg(long)]
        cancel: bool,
    },
}
#[derive(Subcommand)]
pub enum Config {
    /// Show saved or resolved provider profiles
    Get {
        role: Option<Role>,
        #[arg(long)]
        resolved: bool,
        /// Include supported provider effort levels
        #[arg(long, conflicts_with = "role")]
        options: bool,
    },
    /// Change the provider, model or reasoning effort for a role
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
    /// List the repository's worktrees
    List {
        /// Also list branches available for checkout
        #[arg(long)]
        branches: bool,
    },
    /// Find a worktree or create and open one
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
    /// Merge a linked worktree into main via its open GitHub PR or locally, then remove it
    Merge {
        /// Worktree path or branch name (defaults to current worktree)
        path: Option<String>,
        /// Keep the branch after merging and removing the worktree
        #[arg(long)]
        keep_branch: bool,
    },
    /// Safely remove a linked worktree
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
    /// Detect predicted merge conflicts across worktrees
    Conflicts {
        /// Prioritize comparisons involving this worktree path or branch (defaults to current worktree)
        target: Option<String>,
    },
    /// Copy missing .worktreeinclude files into a worktree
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
