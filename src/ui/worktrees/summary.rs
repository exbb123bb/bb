use crate::{
    adr::AdrCache,
    changes::status::parse_numstat,
    domain::{Agent, Mode},
    git::{self, GitCmd},
    review, reviewers,
    store::{Db, ReviewSummary, ReviewedRecord},
    worktree::{self, RepoContext, hook::HookStatus, list::WorktreeInfo},
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    time::UNIX_EPOCH,
};

const MAX_MTIME_SAMPLE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Metric<T> {
    Available(T),
    Unavailable(String),
}

impl<T> Metric<T> {
    pub fn available(&self) -> Option<&T> {
        match self {
            Self::Available(val) => Some(val),
            Self::Unavailable(_) => None,
        }
    }

    pub fn unavailable_reason(&self) -> Option<&str> {
        match self {
            Self::Available(_) => None,
            Self::Unavailable(reason) => Some(reason.as_str()),
        }
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitChanges {
    pub modified: usize,
    pub untracked: usize,
    pub conflicts: usize,
    pub additions: usize,
    pub removals: usize,
}

impl GitChanges {
    pub fn total(&self) -> usize {
        self.modified + self.untracked + self.conflicts
    }

    pub fn is_dirty(&self) -> bool {
        self.total() > 0
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct BaseRef {
    pub label: String,
    pub oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchDivergence {
    pub base: String,
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitInfo {
    pub timestamp: u64,
    pub subject: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivitySource {
    WorkingTree,
    Review,
    Commit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityInfo {
    pub timestamp: u64,
    pub source: ActivitySource,
    pub commit_at: Option<u64>,
    pub commit_subject: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewMatch {
    /// Current branch review matches the live diff and merge target base.
    BranchCurrent,
    /// Current review covers a narrower comparison scope (e.g. last commit or local edits).
    ScopeCurrent(Mode),
    /// Stored review is stale for the current diff or reviewer configuration.
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewFreshness {
    NoReviews,
    Active,
    Failed,
    OpenFindings,
    Stale,
    Current,
    CurrentScope(Mode),
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeSummary {
    pub changes: Metric<GitChanges>,
    pub divergence: Metric<Option<BranchDivergence>>,
    pub activity: Metric<ActivityInfo>,
    pub review: Metric<ReviewSummary>,
    pub review_match: Option<Metric<ReviewMatch>>,
}

#[cfg(test)]
impl Default for WorktreeSummary {
    fn default() -> Self {
        Self {
            changes: Metric::Available(GitChanges::default()),
            divergence: Metric::Available(None),
            activity: Metric::Unavailable("No activity data".into()),
            review: Metric::Available(ReviewSummary::default()),
            review_match: None,
        }
    }
}

impl WorktreeSummary {
    pub fn is_dirty(&self) -> bool {
        self.changes.available().is_some_and(GitChanges::is_dirty)
    }

    pub fn has_active_work(&self) -> bool {
        self.review
            .available()
            .is_some_and(ReviewSummary::has_active_work)
    }

    pub fn review_freshness(&self) -> ReviewFreshness {
        let Some(review) = self.review.available() else {
            return ReviewFreshness::Unavailable;
        };
        if review.has_active_work() {
            return ReviewFreshness::Active;
        }
        if review.failed_jobs > 0 {
            return ReviewFreshness::Failed;
        }
        if review.open_findings > 0 {
            return ReviewFreshness::OpenFindings;
        }
        if review.completed_reviews == 0 {
            return ReviewFreshness::NoReviews;
        }
        match &self.review_match {
            Some(Metric::Available(ReviewMatch::BranchCurrent)) => ReviewFreshness::Current,
            Some(Metric::Available(ReviewMatch::ScopeCurrent(mode))) => {
                ReviewFreshness::CurrentScope(*mode)
            }
            Some(Metric::Available(ReviewMatch::Stale)) => ReviewFreshness::Stale,
            Some(Metric::Unavailable(_)) | None => ReviewFreshness::Unavailable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncludeDetails {
    pub path: String,
    pub main: String,
    pub exists: bool,
    pub matched: usize,
    pub copied: Vec<String>,
    pub hook: HookStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MainCheckoutStatus {
    Clean,
    Blocked(String),
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergePrediction {
    NotApplicable,
    Clean,
    Conflicts(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeDetail {
    pub target_branch: Option<String>,
    pub merge_prediction: Metric<MergePrediction>,
    pub target_untracked_collisions: Metric<Vec<String>>,
    pub policy_issue: Metric<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeReadiness {
    MainTarget,
    Loading,
    Blocked {
        blockers: Vec<String>,
        warnings: Vec<String>,
    },
    Unavailable {
        reasons: Vec<String>,
        warnings: Vec<String>,
    },
    NeedsAttention {
        target: String,
        warnings: Vec<String>,
    },
    Ready {
        target: String,
    },
}

fn is_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn short_error(stderr: &[u8], fallback: &str) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(80).collect())
        .unwrap_or_else(|| fallback.to_owned())
}

pub(crate) fn quote_git_alternate_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

pub(crate) fn parse_status_porcelain_z(raw: &str) -> (GitChanges, Vec<String>) {
    let mut changes = GitChanges::default();
    let mut paths = Vec::new();
    let mut records = raw.split_terminator('\0');
    while let Some(record) = records.next() {
        if record.len() < 4 {
            continue;
        }
        let xy = &record[..2];
        let path = &record[3..];
        let bytes = xy.as_bytes();
        let (x, y) = (bytes[0], bytes[1]);
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = records.next();
        }
        match xy {
            "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU" => {
                changes.conflicts += 1;
            }
            "??" => {
                changes.untracked += 1;
            }
            _ => {
                changes.modified += 1;
            }
        }
        if paths.len() < MAX_MTIME_SAMPLE && !path.is_empty() {
            paths.push(path.to_owned());
        }
    }
    (changes, paths)
}

pub(crate) fn parse_ahead_behind(stdout: &str) -> Option<(usize, usize)> {
    let mut parts = stdout.split_whitespace();
    let behind = parts.next()?.parse::<usize>().ok()?;
    let ahead = parts.next()?.parse::<usize>().ok()?;
    Some((ahead, behind))
}

pub(crate) fn parse_commit_records(stdout: &str) -> HashMap<String, CommitInfo> {
    let mut out = HashMap::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\0');
        let (Some(oid), Some(ts), Some(subject)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(timestamp) = ts.trim().parse::<u64>() else {
            continue;
        };
        if !oid.is_empty() {
            out.insert(
                oid.to_owned(),
                CommitInfo {
                    timestamp,
                    subject: subject.trim().to_owned(),
                },
            );
        }
    }
    out
}

pub(crate) fn parse_merge_tree_z(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Metric<MergePrediction> {
    let mut tokens = stdout.split(|&b| b == 0);
    let first = tokens
        .next()
        .and_then(|t| std::str::from_utf8(t).ok())
        .map(str::trim)
        .unwrap_or("");
    if !is_hex_oid(first) {
        return Metric::Unavailable(short_error(stderr, "merge-tree unavailable"));
    }
    match exit_code {
        Some(0) => Metric::Available(MergePrediction::Clean),
        Some(1) => {
            let mut conflicts: Vec<String> = tokens
                .filter(|t| !t.is_empty())
                .map(|t| String::from_utf8_lossy(t).into_owned())
                .collect();
            conflicts.sort_unstable();
            conflicts.dedup();
            Metric::Available(MergePrediction::Conflicts(conflicts))
        }
        _ => Metric::Unavailable(short_error(stderr, "merge-tree failed")),
    }
}

pub fn format_relative_time(ts_secs: u64, now_secs: u64) -> String {
    let diff = now_secs.saturating_sub(ts_secs);
    if diff < 60 {
        "just now".to_owned()
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else if diff < 86_400 * 30 {
        format!("{}d ago", diff / 86_400)
    } else if diff < 86_400 * 365 {
        format!("{}mo ago", diff / (86_400 * 30))
    } else {
        format!("{}y ago", diff / (86_400 * 365))
    }
}

pub fn build_activity(
    commit: Option<&CommitInfo>,
    dirty_mtime: Option<u64>,
    review: &Metric<ReviewSummary>,
) -> Metric<ActivityInfo> {
    let commit_at = commit.map(|c| c.timestamp);
    let commit_subject = commit.map(|c| c.subject.clone()).filter(|s| !s.is_empty());
    let review_secs = review
        .available()
        .and_then(|r| r.latest_activity_at)
        .map(|ms| ms / 1_000);

    let mut best: Option<(u64, ActivitySource)> = None;
    let consider =
        |best: &mut Option<(u64, ActivitySource)>, ts: Option<u64>, src: ActivitySource| {
            if let Some(t) = ts
                && best.is_none_or(|(cur, _)| t > cur)
            {
                *best = Some((t, src));
            }
        };
    // Tie-breaking preference: WorkingTree > Review > Commit.
    consider(&mut best, dirty_mtime, ActivitySource::WorkingTree);
    consider(&mut best, review_secs, ActivitySource::Review);
    consider(&mut best, commit_at, ActivitySource::Commit);

    match best {
        Some((timestamp, source)) => Metric::Available(ActivityInfo {
            timestamp,
            source,
            commit_at,
            commit_subject,
        }),
        None => Metric::Unavailable("No activity data".into()),
    }
}

fn resolve_commit_oid(main_path: &Path, full_ref: &str) -> Option<String> {
    let spec = format!("{full_ref}^{{commit}}");
    let out = GitCmd::new(main_path)
        .no_optional_locks()
        .args(["rev-parse", "--verify", "--quiet", &spec])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    is_hex_oid(&oid).then_some(oid)
}

pub fn resolve_base_ref(main_path: &Path) -> Option<BaseRef> {
    if let Some(local) = git::local_main_branch(main_path) {
        let full_ref = format!("refs/heads/{local}");
        if let Some(oid) = resolve_commit_oid(main_path, &full_ref) {
            return Some(BaseRef { label: local, oid });
        }
    }
    let fallback = main_path.to_str().and_then(git::rev::main_branch)?;
    let full_ref = if fallback.starts_with("origin/") {
        format!("refs/remotes/{fallback}")
    } else {
        format!("refs/heads/{fallback}")
    };
    let oid = resolve_commit_oid(main_path, &full_ref)?;
    Some(BaseRef {
        label: fallback,
        oid,
    })
}

pub fn resolve_merge_target_ref(main_path: &Path) -> Option<BaseRef> {
    let local = worktree::merge::resolve_main_branch(main_path).ok()?;
    let full_ref = format!("refs/heads/{local}");
    let oid = resolve_commit_oid(main_path, &full_ref)?;
    Some(BaseRef { label: local, oid })
}

fn git_ref_active(cwd: &Path, name: &str) -> bool {
    if let Some((git_dir, _)) = git::direct_git_dirs(&cwd.to_string_lossy()) {
        return git_dir.join(name).is_file();
    }
    GitCmd::new(cwd)
        .no_optional_locks()
        .args(["rev-parse", "--verify", "--quiet", name])
        .output()
        .is_ok_and(|out| out.status.success())
}

pub fn check_main_checkout_status(
    repo: &RepoContext,
    worktrees: &[WorktreeInfo],
) -> MainCheckoutStatus {
    let main_path = Path::new(&repo.main);
    let main_branch = match worktree::merge::resolve_main_branch(main_path) {
        Ok(b) => b,
        Err(err) => return MainCheckoutStatus::Blocked(err.to_string()),
    };
    let main_wt = worktrees.iter().find(|wt| wt.main);
    let current_branch = main_wt.and_then(|wt| wt.branch.as_deref());
    if current_branch != Some(main_branch.as_str()) {
        let actual = current_branch
            .map(|b| format!("'{b}'"))
            .unwrap_or_else(|| "a detached HEAD".to_owned());
        return MainCheckoutStatus::Blocked(format!(
            "Main checkout is on {actual}, expected '{main_branch}' ({})",
            repo.main
        ));
    }
    for op_ref in [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ] {
        if git_ref_active(main_path, op_ref) {
            return MainCheckoutStatus::Blocked(format!(
                "A Git operation is already in progress in the main checkout ({})",
                repo.main
            ));
        }
    }
    match GitCmd::new(main_path)
        .no_optional_locks()
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
    {
        Ok(out) if out.status.success() => {
            if String::from_utf8_lossy(&out.stdout).trim().is_empty() {
                MainCheckoutStatus::Clean
            } else {
                MainCheckoutStatus::Blocked(format!(
                    "Main checkout has uncommitted changes ({})",
                    repo.main
                ))
            }
        }
        Ok(out) => MainCheckoutStatus::Unavailable(short_error(
            &out.stderr,
            "git status failed on main checkout",
        )),
        Err(err) => MainCheckoutStatus::Unavailable(err.to_string()),
    }
}

fn latest_path_mtime(dir: &Path, paths: &[String]) -> Option<u64> {
    paths
        .iter()
        .filter_map(|rel| {
            fs::metadata(dir.join(rel))
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs())
        })
        .max()
}

fn read_worktree_numstat(dir: &Path) -> Option<(usize, usize)> {
    let head_diff = GitCmd::new(dir)
        .no_optional_locks()
        .args([
            "diff",
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--ignore-submodules=none",
            "HEAD",
            "--",
        ])
        .output()
        .ok()?;
    if head_diff.status.success() {
        let stats = parse_numstat(&String::from_utf8_lossy(&head_diff.stdout));
        return Some((stats.additions, stats.removals));
    }
    // Fall back to staged and unstaged numstats when the HEAD diff fails.
    let mut add = 0usize;
    let mut del = 0usize;
    let mut any_ok = false;
    for cached in [true, false] {
        let mut args = vec!["diff"];
        if cached {
            args.push("--cached");
        }
        args.extend([
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--ignore-submodules=none",
            "--",
        ]);
        if let Ok(out) = GitCmd::new(dir).no_optional_locks().args(args).output()
            && out.status.success()
        {
            let stats = parse_numstat(&String::from_utf8_lossy(&out.stdout));
            add += stats.additions;
            del += stats.removals;
            any_ok = true;
        }
    }
    any_ok.then_some((add, del))
}

pub fn inspect_git_changes(path: &str) -> (Metric<GitChanges>, Option<u64>) {
    let dir = Path::new(path);
    if !dir.is_dir() {
        return (Metric::Unavailable("Directory missing".into()), None);
    }
    let out = match GitCmd::new(dir)
        .no_optional_locks()
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
    {
        Ok(out) => out,
        Err(err) => return (Metric::Unavailable(err.to_string()), None),
    };
    if !out.status.success() {
        return (
            Metric::Unavailable(short_error(&out.stderr, "git status failed")),
            None,
        );
    }
    let (mut changes, paths) = parse_status_porcelain_z(&String::from_utf8_lossy(&out.stdout));
    let dirty_mtime = latest_path_mtime(dir, &paths);
    if (changes.modified > 0 || changes.conflicts > 0)
        && let Some((add, del)) = read_worktree_numstat(dir)
    {
        changes.additions = add;
        changes.removals = del;
    }
    (Metric::Available(changes), dirty_mtime)
}

pub fn load_commit_info(
    main_path: &Path,
    worktrees: &[WorktreeInfo],
) -> HashMap<String, CommitInfo> {
    let mut map = GitCmd::new(main_path)
        .no_optional_locks()
        .args([
            "for-each-ref",
            "--format=%(objectname)%00%(committerdate:unix)%00%(subject)",
            "refs/heads",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| parse_commit_records(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default();

    let mut missing_oids: Vec<&str> = worktrees
        .iter()
        .filter(|wt| !wt.prunable)
        .filter_map(|wt| wt.head.as_deref())
        .filter(|oid| !git::is_zero_oid(oid) && !map.contains_key(*oid))
        .collect();
    missing_oids.sort_unstable();
    missing_oids.dedup();
    if !missing_oids.is_empty() {
        let mut args = vec!["show", "-s", "--format=%H%x00%ct%x00%s"];
        args.extend(missing_oids.iter().copied());
        if let Ok(out) = GitCmd::new(main_path)
            .no_optional_locks()
            .args(args)
            .output()
            && out.status.success()
        {
            map.extend(parse_commit_records(&String::from_utf8_lossy(&out.stdout)));
        }
    }
    map
}

pub fn branch_divergence(
    main_path: &Path,
    wt: &WorktreeInfo,
    base_ref: Option<&BaseRef>,
) -> Metric<Option<BranchDivergence>> {
    if wt.prunable {
        return Metric::Unavailable("Stale worktree".into());
    }
    let Some(wt_head) = wt.head.as_deref().filter(|h| !git::is_zero_oid(h)) else {
        return Metric::Unavailable("No commits yet".into());
    };
    let is_base_branch = match base_ref {
        Some(b) => {
            let local = b.label.strip_prefix("origin/").unwrap_or(&b.label);
            wt.branch.as_deref() == Some(local)
        }
        None => wt.main,
    };

    let (label, target_rev) = if is_base_branch {
        let dir = Path::new(&wt.path);
        if !dir.is_dir() {
            return Metric::Unavailable("Directory missing".into());
        }
        let upstream_out = match GitCmd::new(dir)
            .no_optional_locks()
            .args(["rev-parse", "--symbolic-full-name", "@{upstream}"])
            .output()
        {
            Ok(out) => out,
            Err(err) => return Metric::Unavailable(err.to_string()),
        };
        if !upstream_out.status.success() {
            return Metric::Available(None);
        }
        let full = String::from_utf8_lossy(&upstream_out.stdout)
            .trim()
            .to_owned();
        if full.is_empty() {
            return Metric::Available(None);
        }
        let label = full
            .strip_prefix("refs/remotes/")
            .or_else(|| full.strip_prefix("refs/heads/"))
            .unwrap_or(&full)
            .to_owned();
        (label, full)
    } else {
        let Some(base) = base_ref else {
            return Metric::Unavailable("No base branch".into());
        };
        if base.oid == wt_head {
            return Metric::Available(Some(BranchDivergence {
                base: base.label.clone(),
                ahead: 0,
                behind: 0,
            }));
        }
        (base.label.clone(), base.oid.clone())
    };

    let range = format!("{target_rev}...{wt_head}");
    match GitCmd::new(main_path)
        .no_optional_locks()
        .args(["rev-list", "--left-right", "--count", &range])
        .output()
    {
        Ok(out) if out.status.success() => {
            match parse_ahead_behind(&String::from_utf8_lossy(&out.stdout)) {
                Some((ahead, behind)) => Metric::Available(Some(BranchDivergence {
                    base: label,
                    ahead,
                    behind,
                })),
                None => Metric::Unavailable("Invalid rev-list output".into()),
            }
        }
        Ok(out) => Metric::Unavailable(short_error(&out.stderr, "rev-list failed")),
        Err(err) => Metric::Unavailable(err.to_string()),
    }
}

/// Verify stored review records against the live comparison diff hash and active reviewer
/// configuration, matching the Review tab's freshness rules.
pub fn verify_review_records(
    wt: &WorktreeInfo,
    agent: Option<&Agent>,
    target_ref: Option<&BaseRef>,
    records: &[ReviewedRecord],
) -> Metric<ReviewMatch> {
    if wt.prunable {
        return Metric::Unavailable("Stale worktree".into());
    }
    if records.is_empty() {
        return Metric::Unavailable("Missing review identity".into());
    }
    let Some(agent) = agent else {
        return Metric::Unavailable("Review profile unavailable".into());
    };
    let installed = match reviewers::list(&wt.path, &agent.runner) {
        Ok(list) => list,
        Err(err) => return Metric::Unavailable(err.to_string()),
    };
    let by_name: HashMap<&str, &reviewers::Reviewer> =
        installed.iter().map(|r| (r.name.as_str(), r)).collect();
    let adr_cache = AdrCache::load(&wt.path);

    let branch_name = wt.branch.as_deref().unwrap_or("HEAD");
    let head = wt.head.as_deref().filter(|h| !git::is_zero_oid(h));

    let mut live_by_mode: HashMap<Mode, (String, Option<String>, git::DiffSummary)> =
        HashMap::new();
    let mut branch_base_matched: Option<String> = None;
    let mut narrow_mode: Option<Mode> = None;

    for rec in records {
        let Some(reviewer_def) = by_name.get(rec.reviewer.as_str()) else {
            return Metric::Available(ReviewMatch::Stale);
        };
        let (live_base, live_tree, live_diff) = match live_by_mode.get(&rec.mode) {
            Some(v) => v,
            None => {
                let target = match git::target_at_head(&wt.path, branch_name, rec.mode, head) {
                    Ok(t) => t,
                    Err(err) => return Metric::Unavailable(err.to_string()),
                };
                let diff = match git::diff_summary(&wt.path, &target.base, target.tree.as_deref()) {
                    Ok(d) => d,
                    Err(err) => return Metric::Unavailable(err.to_string()),
                };
                live_by_mode.insert(rec.mode, (target.base, target.tree, diff));
                live_by_mode.get(&rec.mode).unwrap()
            }
        };
        // Branch and uncommitted reviews store a pinned tracked_tree while live target_at_head
        // leaves tree as None; compare tree only for LastCommit, and compare base + hash + config
        // for every mode.
        let tree_matches = rec.mode != Mode::LastCommit || rec.tree == *live_tree;
        if rec.base != *live_base || !tree_matches || rec.hash != live_diff.hash {
            return Metric::Available(ReviewMatch::Stale);
        }
        let expected_cfg =
            review::signature_for_diff(agent, reviewer_def, &live_diff.paths, &adr_cache);
        if rec.config_hash != expected_cfg {
            return Metric::Available(ReviewMatch::Stale);
        }
        match rec.mode {
            Mode::Branch => branch_base_matched = Some(rec.base.clone()),
            other => narrow_mode = Some(other),
        }
    }

    if let Some(reviewed_base) = branch_base_matched {
        if let (Some(target), Some(head_oid)) = (target_ref, head) {
            let merge_base = GitCmd::new(&wt.path)
                .no_optional_locks()
                .args(["merge-base", head_oid, &target.oid])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
            if merge_base.as_deref() == Some(reviewed_base.as_str()) {
                return Metric::Available(ReviewMatch::BranchCurrent);
            }
            return Metric::Available(ReviewMatch::ScopeCurrent(Mode::Branch));
        }
        return Metric::Available(ReviewMatch::BranchCurrent);
    }

    match narrow_mode {
        Some(mode) => Metric::Available(ReviewMatch::ScopeCurrent(mode)),
        None => Metric::Unavailable("Missing review mode".into()),
    }
}

pub fn summarize_worktree_dashboard(
    main_path: &Path,
    wt: &WorktreeInfo,
    base_ref: Option<&BaseRef>,
    target_ref: Option<&BaseRef>,
    commit: Option<&CommitInfo>,
    review: Metric<ReviewSummary>,
    review_agent: Option<&Agent>,
) -> WorktreeSummary {
    let (changes, dirty_mtime) = if wt.prunable {
        (Metric::Unavailable("Stale worktree".into()), None)
    } else {
        inspect_git_changes(&wt.path)
    };
    let divergence = branch_divergence(main_path, wt, base_ref);
    let activity = build_activity(commit, dirty_mtime, &review);
    let review_match = match &review {
        Metric::Available(r)
            if r.completed_reviews > 0
                && r.open_findings == 0
                && r.failed_jobs == 0
                && !r.has_active_work() =>
        {
            Some(verify_review_records(
                wt,
                review_agent,
                target_ref,
                &r.reviewed_records,
            ))
        }
        _ => None,
    };
    WorktreeSummary {
        changes,
        divergence,
        activity,
        review,
        review_match,
    }
}

pub fn summarize_worktree(db: &Db, wt: &WorktreeInfo) -> anyhow::Result<WorktreeSummary> {
    let (changes, dirty_mtime) = if wt.prunable {
        (Metric::Unavailable("Stale worktree".into()), None)
    } else {
        inspect_git_changes(&wt.path)
    };
    let branch_key = wt.branch.as_deref().unwrap_or("HEAD");
    let review = Metric::Available(db.review_summary(&wt.path, Some(branch_key))?);
    let activity = build_activity(None, dirty_mtime, &review);
    Ok(WorktreeSummary {
        changes,
        divergence: Metric::Available(None),
        activity,
        review,
        review_match: None,
    })
}

fn repo_objects_dir(main_path: &Path) -> Option<std::path::PathBuf> {
    if let Some(s) = main_path.to_str()
        && let Some((_, common)) = git::direct_git_dirs(s)
    {
        return Some(common.join("objects"));
    }
    git::git_path(main_path, "objects").ok()
}

/// Predict merge conflicts inside an owner-only (`0700`) disposable bare Git directory so
/// repository merge drivers never execute and no objects are written to the source repository.
pub fn predict_merge_conflicts(
    main_path: &Path,
    target_ref: Option<&BaseRef>,
    wt: &WorktreeInfo,
) -> Metric<MergePrediction> {
    if wt.main {
        return Metric::Available(MergePrediction::NotApplicable);
    }
    if wt.prunable {
        return Metric::Unavailable("Stale worktree".into());
    }
    let Some(base) = target_ref else {
        return Metric::Unavailable("No base branch".into());
    };
    if wt.branch.as_deref() == Some(base.label.as_str()) {
        return Metric::Available(MergePrediction::NotApplicable);
    }
    let Some(head) = wt.head.as_deref().filter(|h| !git::is_zero_oid(h)) else {
        return Metric::Unavailable("No commits yet".into());
    };
    if base.oid == head {
        return Metric::Available(MergePrediction::Clean);
    }
    let Some(real_objects) = repo_objects_dir(main_path) else {
        return Metric::Unavailable("Cannot locate Git objects".into());
    };
    let Ok(iso_dir) = tempfile::Builder::new().prefix("bb-merge-pred-").tempdir() else {
        return Metric::Unavailable("Cannot create isolated preview dir".into());
    };
    if fs::set_permissions(iso_dir.path(), fs::Permissions::from_mode(0o700)).is_err() {
        return Metric::Unavailable("Cannot secure isolated preview dir".into());
    }
    let iso_objects = iso_dir.path().join("objects");
    let iso_refs = iso_dir.path().join("refs");
    let mut dir_builder = fs::DirBuilder::new();
    dir_builder.mode(0o700);
    if dir_builder.create(&iso_objects).is_err()
        || dir_builder.create(&iso_refs).is_err()
        || fs::write(iso_dir.path().join("HEAD"), "ref: refs/heads/main\n").is_err()
    {
        return Metric::Unavailable("Cannot initialize isolated preview".into());
    }
    let iso_config = if base.oid.len() == 64 || head.len() == 64 {
        "[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tobjectformat = sha256\n"
    } else {
        "[core]\n\trepositoryformatversion = 0\n\tbare = true\n"
    };
    if fs::write(iso_dir.path().join("config"), iso_config).is_err() {
        return Metric::Unavailable("Cannot write isolated preview config".into());
    }

    let quoted_alternate = quote_git_alternate_path(&real_objects);
    let mut cmd = std::process::Command::new("git");
    cmd.arg("--no-optional-locks")
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            &base.oid,
            head,
        ])
        .env("GIT_DIR", iso_dir.path())
        .env("GIT_OBJECT_DIRECTORY", &iso_objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &quoted_alternate)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_INDEX_FILE");

    match cmd.output() {
        Ok(out) => parse_merge_tree_z(out.status.code(), &out.stdout, &out.stderr),
        Err(err) => Metric::Unavailable(err.to_string()),
    }
}

fn check_target_untracked_collisions(
    main_path: &Path,
    target_ref: Option<&BaseRef>,
    wt: &WorktreeInfo,
) -> Metric<Vec<String>> {
    if wt.main || wt.prunable {
        return Metric::Available(Vec::new());
    }
    let (Some(base), Some(head)) = (
        target_ref,
        wt.head.as_deref().filter(|h| !git::is_zero_oid(h)),
    ) else {
        return Metric::Available(Vec::new());
    };
    if base.oid == head {
        return Metric::Available(Vec::new());
    }
    let untracked_out = match GitCmd::new(main_path)
        .no_optional_locks()
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .output()
    {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            return Metric::Unavailable(short_error(
                &out.stderr,
                "cannot check untracked files in main",
            ));
        }
        Err(err) => return Metric::Unavailable(err.to_string()),
    };
    let untracked: HashSet<String> = untracked_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    if untracked.is_empty() {
        return Metric::Available(Vec::new());
    }
    let diff_out = match GitCmd::new(main_path)
        .no_optional_locks()
        .args([
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-only",
            "-z",
            &base.oid,
            head,
        ])
        .output()
    {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            return Metric::Unavailable(short_error(&out.stderr, "cannot inspect incoming paths"));
        }
        Err(err) => return Metric::Unavailable(err.to_string()),
    };
    let mut collisions: Vec<String> = diff_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .filter(|p| untracked.contains(p))
        .collect();
    collisions.sort_unstable();
    collisions.dedup();
    Metric::Available(collisions)
}

fn check_merge_policy_issue(
    main_path: &Path,
    target_ref: Option<&BaseRef>,
    wt: &WorktreeInfo,
) -> Metric<Option<String>> {
    if wt.main || wt.prunable {
        return Metric::Available(None);
    }
    let (Some(base), Some(head)) = (
        target_ref,
        wt.head.as_deref().filter(|h| !git::is_zero_oid(h)),
    ) else {
        return Metric::Available(None);
    };
    if base.oid == head {
        return Metric::Available(None);
    }
    let cfg_out = match GitCmd::new(main_path)
        .no_optional_locks()
        .args(["config", "--get", "merge.ff"])
        .output()
    {
        Ok(out) => out,
        Err(err) => return Metric::Unavailable(err.to_string()),
    };
    // Exit 1 means merge.ff is unset (default merge allowed).
    if cfg_out.status.code() == Some(1) {
        return Metric::Available(None);
    }
    if !cfg_out.status.success() {
        return Metric::Unavailable(short_error(&cfg_out.stderr, "cannot read merge.ff"));
    }
    let ff_mode = String::from_utf8_lossy(&cfg_out.stdout)
        .trim()
        .to_ascii_lowercase();
    if ff_mode != "only" {
        return Metric::Available(None);
    }
    match GitCmd::new(main_path)
        .no_optional_locks()
        .args(["merge-base", "--is-ancestor", &base.oid, head])
        .output()
    {
        Ok(out) if out.status.code() == Some(0) => Metric::Available(None),
        Ok(out) if out.status.code() == Some(1) => {
            Metric::Available(Some("Non-fast-forward blocked by merge.ff=only".into()))
        }
        Ok(out) => Metric::Unavailable(short_error(&out.stderr, "cannot check fast-forward")),
        Err(err) => Metric::Unavailable(err.to_string()),
    }
}

pub fn inspect_worktree_detail(
    repo: &RepoContext,
    wt: &WorktreeInfo,
    target_ref: Option<&BaseRef>,
) -> (WorktreeDetail, Option<IncludeDetails>) {
    let main_path = Path::new(&repo.main);
    let owned_target;
    let resolved_target = match target_ref {
        Some(t) => Some(t),
        None => {
            owned_target = resolve_merge_target_ref(main_path);
            owned_target.as_ref()
        }
    };

    let (includes, merge_prediction, target_untracked_collisions, policy_issue) =
        std::thread::scope(|s| {
            let h_inc = s.spawn(|| {
                if wt.prunable {
                    None
                } else {
                    inspect_includes(&wt.path)
                }
            });
            let h_pred = s.spawn(|| predict_merge_conflicts(main_path, resolved_target, wt));
            let h_untr =
                s.spawn(|| check_target_untracked_collisions(main_path, resolved_target, wt));
            let h_pol = s.spawn(|| check_merge_policy_issue(main_path, resolved_target, wt));
            (
                h_inc.join().unwrap(),
                h_pred.join().unwrap(),
                h_untr.join().unwrap(),
                h_pol.join().unwrap(),
            )
        });

    (
        WorktreeDetail {
            target_branch: resolved_target.map(|b| b.label.clone()),
            merge_prediction,
            target_untracked_collisions,
            policy_issue,
        },
        includes,
    )
}

fn format_path_preview(prefix: &str, files: &[String]) -> String {
    let preview: Vec<&str> = files.iter().take(2).map(String::as_str).collect();
    let extra = files.len().saturating_sub(preview.len());
    if extra > 0 {
        format!("{prefix}: {} (+{extra} more)", preview.join(", "))
    } else {
        format!("{prefix}: {}", preview.join(", "))
    }
}

pub fn assess_merge_readiness(
    wt: &WorktreeInfo,
    active_repo: &str,
    initial_repo: &str,
    summary: Option<&WorktreeSummary>,
    detail: Option<&WorktreeDetail>,
    main_checkout_status: Option<&MainCheckoutStatus>,
) -> MergeReadiness {
    if wt.main {
        return match main_checkout_status {
            Some(MainCheckoutStatus::Clean) => MergeReadiness::MainTarget,
            Some(MainCheckoutStatus::Blocked(issue)) => MergeReadiness::Blocked {
                blockers: vec![issue.clone()],
                warnings: Vec::new(),
            },
            Some(MainCheckoutStatus::Unavailable(reason)) => MergeReadiness::Unavailable {
                reasons: vec![format!("Main status unavailable ({reason})")],
                warnings: Vec::new(),
            },
            None => MergeReadiness::Loading,
        };
    }
    if wt.prunable {
        return MergeReadiness::Blocked {
            blockers: vec!["Stale worktree · press P to prune".into()],
            warnings: Vec::new(),
        };
    }

    let mut blockers = Vec::new();
    let mut unavailables = Vec::new();
    let mut warnings = Vec::new();

    if wt.locked {
        blockers.push("Worktree is locked".into());
    }
    if wt.branch.is_none() {
        blockers.push("Detached HEAD".into());
    }
    if !active_repo.is_empty() && wt.path == active_repo {
        blockers.push("Active checkout".into());
    } else if !initial_repo.is_empty() && wt.path == initial_repo {
        blockers.push("Checkout running bb ui".into());
    }

    if let Some(sum) = summary {
        match &sum.changes {
            Metric::Available(c) if c.conflicts > 0 => {
                blockers.push(format!("{} working tree conflict(s)", c.conflicts));
            }
            Metric::Available(c) if c.is_dirty() => {
                blockers.push("Uncommitted changes".into());
            }
            Metric::Available(_) => {}
            Metric::Unavailable(reason) => {
                blockers.push(format!("Status unavailable ({reason})"));
            }
        }
        match &sum.review {
            Metric::Available(r) => {
                if r.has_active_work() {
                    blockers.push("Active review or fix running".into());
                }
                if r.failed_jobs > 0 {
                    warnings.push(format!("{} failed review(s)", r.failed_jobs));
                }
                if r.open_findings > 0 {
                    warnings.push(format!("{} open finding(s)", r.open_findings));
                } else {
                    match sum.review_freshness() {
                        ReviewFreshness::Stale => warnings.push("Review stale".into()),
                        ReviewFreshness::NoReviews => warnings.push("No reviews yet".into()),
                        ReviewFreshness::CurrentScope(Mode::LastCommit) => {
                            warnings.push("Only last-commit reviewed".into());
                        }
                        ReviewFreshness::CurrentScope(Mode::Uncommitted) => {
                            warnings.push("Only local edits reviewed".into());
                        }
                        ReviewFreshness::CurrentScope(Mode::Branch) => {
                            warnings.push("Branch review base differs from target".into());
                        }
                        ReviewFreshness::Unavailable => {
                            unavailables.push("Review freshness unavailable".into());
                        }
                        _ => {}
                    }
                }
            }
            Metric::Unavailable(reason) => {
                unavailables.push(format!("Review DB unavailable ({reason})"));
            }
        }
        match &sum.divergence {
            Metric::Available(Some(d)) if d.behind > 0 => {
                warnings.push(format!("{} behind {}", d.behind, d.base));
            }
            Metric::Available(_) => {}
            Metric::Unavailable(reason) => {
                unavailables.push(format!("Sync unavailable ({reason})"));
            }
        }
    }

    if let Some(main_status) = main_checkout_status {
        match main_status {
            MainCheckoutStatus::Clean => {}
            MainCheckoutStatus::Blocked(issue) => blockers.push(issue.clone()),
            MainCheckoutStatus::Unavailable(reason) => {
                unavailables.push(format!("Main checkout status unavailable ({reason})"));
            }
        }
    }

    if let Some(det) = detail {
        match &det.merge_prediction {
            Metric::Available(MergePrediction::Conflicts(files)) => {
                if files.is_empty() {
                    blockers.push("Predicted merge conflict".into());
                } else {
                    blockers.push(format_path_preview("Predicted conflict", files));
                }
            }
            Metric::Available(MergePrediction::Clean | MergePrediction::NotApplicable) => {}
            Metric::Unavailable(reason) => {
                unavailables.push(format!("Conflict check unavailable ({reason})"));
            }
        }
        match &det.target_untracked_collisions {
            Metric::Available(files) if !files.is_empty() => {
                blockers.push(format_path_preview("Untracked in main", files));
            }
            Metric::Available(_) => {}
            Metric::Unavailable(reason) => {
                unavailables.push(format!("Target file check unavailable ({reason})"));
            }
        }
        match &det.policy_issue {
            Metric::Available(Some(issue)) => blockers.push(issue.clone()),
            Metric::Available(None) => {}
            Metric::Unavailable(reason) => {
                unavailables.push(format!("Merge policy check unavailable ({reason})"));
            }
        }
    }

    if !blockers.is_empty() {
        return MergeReadiness::Blocked { blockers, warnings };
    }
    if summary.is_none() || detail.is_none() || main_checkout_status.is_none() {
        return MergeReadiness::Loading;
    }
    if !unavailables.is_empty() {
        return MergeReadiness::Unavailable {
            reasons: unavailables,
            warnings,
        };
    }
    let Some(target) = detail.and_then(|d| d.target_branch.clone()) else {
        return MergeReadiness::Unavailable {
            reasons: vec!["No base branch".into()],
            warnings,
        };
    };
    if !warnings.is_empty() {
        return MergeReadiness::NeedsAttention { target, warnings };
    }
    MergeReadiness::Ready { target }
}

pub fn inspect_includes(path: &str) -> Option<IncludeDetails> {
    let repo = worktree::resolve_repo(Path::new(path)).ok()?;
    let main_path = Path::new(&repo.main);
    let (hook_insp, listed) = std::thread::scope(|s| {
        let h_hook = s.spawn(|| worktree::hook::inspect(main_path));
        let h_inc = s.spawn(|| worktree::include::list_includes(main_path));
        (h_hook.join().unwrap(), h_inc.join().unwrap())
    });
    let hook_insp = hook_insp.ok()?;
    let listed = listed.ok()?;
    let (exists, matched) = match listed {
        Some(files) => (true, files.len()),
        None => (false, 0),
    };
    let copied = worktree::include::read_copied_log(Path::new(&repo.git_dir));
    Some(IncludeDetails {
        path: repo.current,
        main: repo.main,
        exists,
        matched,
        copied,
        hook: hook_insp.status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::test_helpers::{init_empty_git_repo, init_git_repo};
    use tempfile::tempdir;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = GitCmd::new(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn clean_detail() -> WorktreeDetail {
        WorktreeDetail {
            target_branch: Some("main".into()),
            merge_prediction: Metric::Available(MergePrediction::Clean),
            target_untracked_collisions: Metric::Available(Vec::new()),
            policy_issue: Metric::Available(None),
        }
    }

    #[test]
    fn parse_status_porcelain_z_counts_modified_untracked_conflicts_and_renames() {
        let (empty, paths) = parse_status_porcelain_z("");
        assert_eq!(empty, GitChanges::default());
        assert!(!empty.is_dirty());
        assert!(paths.is_empty());

        let raw = concat!(
            " M src/lib.rs\0",
            "A  src/new.rs\0",
            "R  new_name.rs\0old_name.rs\0",
            "UU conflict.rs\0",
            "?? temp.txt\0",
            "?? dir/nested.txt\0",
        );
        let (changes, paths) = parse_status_porcelain_z(raw);
        assert_eq!(
            changes,
            GitChanges {
                modified: 3,
                untracked: 2,
                conflicts: 1,
                additions: 0,
                removals: 0,
            }
        );
        assert!(changes.is_dirty());
        assert_eq!(changes.total(), 6);
        assert_eq!(
            paths,
            vec![
                "src/lib.rs",
                "src/new.rs",
                "new_name.rs",
                "conflict.rs",
                "temp.txt",
                "dir/nested.txt",
            ]
        );
    }

    #[test]
    fn parse_ahead_behind_maps_left_to_behind_and_right_to_ahead() {
        assert_eq!(parse_ahead_behind("2\t5\n"), Some((5, 2)));
        assert_eq!(parse_ahead_behind("0\t0\n"), Some((0, 0)));
        assert_eq!(parse_ahead_behind("invalid"), None);
    }

    #[test]
    fn parse_merge_tree_z_distinguishes_clean_conflict_and_unavailable_error() {
        let oid = "a".repeat(40);
        let clean = format!("{oid}\0");
        assert_eq!(
            parse_merge_tree_z(Some(0), clean.as_bytes(), b""),
            Metric::Available(MergePrediction::Clean)
        );

        let conflict = format!("{oid}\0README.md\0src/a b.rs\0README.md\0");
        assert_eq!(
            parse_merge_tree_z(Some(1), conflict.as_bytes(), b""),
            Metric::Available(MergePrediction::Conflicts(vec![
                "README.md".into(),
                "src/a b.rs".into(),
            ]))
        );

        assert_eq!(
            parse_merge_tree_z(
                Some(1),
                b"",
                b"merge-tree: badref - not something we can merge\n"
            ),
            Metric::Unavailable("merge-tree: badref - not something we can merge".into())
        );

        assert_eq!(
            parse_merge_tree_z(Some(129), b"", b"error: unknown option `write-tree'\n"),
            Metric::Unavailable("error: unknown option `write-tree'".into())
        );
    }

    #[test]
    fn format_relative_time_covers_all_buckets_and_future_skew() {
        let now = 1_700_000_000;
        assert_eq!(format_relative_time(now + 10, now), "just now");
        assert_eq!(format_relative_time(now - 59, now), "just now");
        assert_eq!(format_relative_time(now - 60, now), "1m ago");
        assert_eq!(format_relative_time(now - 3_599, now), "59m ago");
        assert_eq!(format_relative_time(now - 3_600, now), "1h ago");
        assert_eq!(format_relative_time(now - 86_400, now), "1d ago");
        assert_eq!(format_relative_time(now - 86_400 * 30, now), "1mo ago");
        assert_eq!(format_relative_time(now - 86_400 * 365, now), "1y ago");
    }

    #[test]
    fn build_activity_picks_latest_source_and_breaks_ties_in_priority_order() {
        let commit = CommitInfo {
            timestamp: 1_000,
            subject: "init".into(),
        };
        let rev = |ms: u64| {
            Metric::Available(ReviewSummary {
                latest_activity_at: Some(ms),
                ..ReviewSummary::default()
            })
        };

        let c = build_activity(Some(&commit), Some(900), &rev(800_000))
            .available()
            .cloned()
            .unwrap();
        assert_eq!((c.timestamp, c.source), (1_000, ActivitySource::Commit));

        let r = build_activity(Some(&commit), Some(900), &rev(1_500_000))
            .available()
            .cloned()
            .unwrap();
        assert_eq!((r.timestamp, r.source), (1_500, ActivitySource::Review));

        let w = build_activity(Some(&commit), Some(2_000), &rev(1_500_000))
            .available()
            .cloned()
            .unwrap();
        assert_eq!(
            (w.timestamp, w.source),
            (2_000, ActivitySource::WorkingTree)
        );

        let tie_all = build_activity(Some(&commit), Some(1_000), &rev(1_000_000))
            .available()
            .cloned()
            .unwrap();
        assert_eq!(tie_all.source, ActivitySource::WorkingTree);

        let tie_rev_commit = build_activity(Some(&commit), None, &rev(1_000_000))
            .available()
            .cloned()
            .unwrap();
        assert_eq!(tie_rev_commit.source, ActivitySource::Review);

        assert!(
            build_activity(None, None, &Metric::Available(ReviewSummary::default()))
                .is_unavailable()
        );
    }

    #[test]
    fn review_freshness_covers_active_failed_open_stale_current_narrow_missing_and_unavailable() {
        let base_review = ReviewSummary {
            completed_reviews: 1,
            ..ReviewSummary::default()
        };

        let current = WorktreeSummary {
            review: Metric::Available(base_review.clone()),
            review_match: Some(Metric::Available(ReviewMatch::BranchCurrent)),
            ..WorktreeSummary::default()
        };
        assert_eq!(current.review_freshness(), ReviewFreshness::Current);

        let narrow = WorktreeSummary {
            review_match: Some(Metric::Available(ReviewMatch::ScopeCurrent(
                Mode::LastCommit,
            ))),
            ..current.clone()
        };
        assert_eq!(
            narrow.review_freshness(),
            ReviewFreshness::CurrentScope(Mode::LastCommit)
        );

        let stale = WorktreeSummary {
            review_match: Some(Metric::Available(ReviewMatch::Stale)),
            ..current.clone()
        };
        assert_eq!(stale.review_freshness(), ReviewFreshness::Stale);

        let unverified = WorktreeSummary {
            review_match: Some(Metric::Unavailable("git err".into())),
            ..current.clone()
        };
        assert_eq!(unverified.review_freshness(), ReviewFreshness::Unavailable);

        let missing_match = WorktreeSummary {
            review_match: None,
            ..current.clone()
        };
        assert_eq!(
            missing_match.review_freshness(),
            ReviewFreshness::Unavailable
        );

        let no_reviews = WorktreeSummary {
            review: Metric::Available(ReviewSummary::default()),
            review_match: None,
            ..current.clone()
        };
        assert_eq!(no_reviews.review_freshness(), ReviewFreshness::NoReviews);

        let unavail_db = WorktreeSummary {
            review: Metric::Unavailable("locked".into()),
            ..current.clone()
        };
        assert_eq!(unavail_db.review_freshness(), ReviewFreshness::Unavailable);

        let active_job = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                running_jobs: 1,
                ..base_review.clone()
            }),
            ..current.clone()
        };
        assert_eq!(active_job.review_freshness(), ReviewFreshness::Active);

        let active_fix = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                active_fixes: 1,
                ..base_review.clone()
            }),
            ..current.clone()
        };
        assert_eq!(active_fix.review_freshness(), ReviewFreshness::Active);

        let failed = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                failed_jobs: 1,
                ..base_review.clone()
            }),
            ..current.clone()
        };
        assert_eq!(failed.review_freshness(), ReviewFreshness::Failed);

        let open = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                open_findings: 2,
                ..base_review
            }),
            ..current
        };
        assert_eq!(open.review_freshness(), ReviewFreshness::OpenFindings);
    }

    #[test]
    fn assess_merge_readiness_isolates_every_blocker_unavailable_warning_and_loading_state() {
        let wt = WorktreeInfo {
            path: "/wt/feat".into(),
            branch: Some("feat".into()),
            head: Some("1111111".into()),
            main: false,
            current: false,
            locked: false,
            prunable: false,
        };
        let detail = clean_detail();
        let clean_main = MainCheckoutStatus::Clean;
        let ready_sum = WorktreeSummary {
            changes: Metric::Available(GitChanges::default()),
            divergence: Metric::Available(Some(BranchDivergence {
                base: "main".into(),
                ahead: 2,
                behind: 0,
            })),
            activity: Metric::Available(ActivityInfo {
                timestamp: 1_000,
                source: ActivitySource::Commit,
                commit_at: Some(1_000),
                commit_subject: Some("feat".into()),
            }),
            review: Metric::Available(ReviewSummary {
                completed_reviews: 1,
                ..ReviewSummary::default()
            }),
            review_match: Some(Metric::Available(ReviewMatch::BranchCurrent)),
        };

        // Main target: clean vs wrong branch/dirty blocker
        let mut main_wt = wt.clone();
        main_wt.main = true;
        assert_eq!(
            assess_merge_readiness(
                &main_wt,
                "/repo",
                "/repo",
                Some(&ready_sum),
                Some(&detail),
                Some(&clean_main),
            ),
            MergeReadiness::MainTarget
        );
        let wrong_branch = MainCheckoutStatus::Blocked("Main checkout is on 'other'".into());
        assert!(matches!(
            assess_merge_readiness(&main_wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), Some(&wrong_branch)),
            MergeReadiness::Blocked { blockers, .. } if blockers == ["Main checkout is on 'other'"]
        ));

        // Loading when summary, detail, or main status is missing
        assert_eq!(
            assess_merge_readiness(
                &wt,
                "/repo",
                "/repo",
                None,
                Some(&detail),
                Some(&clean_main)
            ),
            MergeReadiness::Loading
        );
        assert_eq!(
            assess_merge_readiness(
                &wt,
                "/repo",
                "/repo",
                Some(&ready_sum),
                None,
                Some(&clean_main)
            ),
            MergeReadiness::Loading
        );
        assert_eq!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), None),
            MergeReadiness::Loading
        );

        // Ready when every single check is verified green
        assert_eq!(
            assess_merge_readiness(
                &wt,
                "/repo",
                "/repo",
                Some(&ready_sum),
                Some(&detail),
                Some(&clean_main),
            ),
            MergeReadiness::Ready {
                target: "main".into(),
            }
        );

        // Narrower last-commit review MUST NOT mark the whole branch Ready
        let last_commit_only = WorktreeSummary {
            review_match: Some(Metric::Available(ReviewMatch::ScopeCurrent(
                Mode::LastCommit,
            ))),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&last_commit_only), Some(&detail), Some(&clean_main)),
            MergeReadiness::NeedsAttention { warnings, .. } if warnings.iter().any(|w| w.contains("Only last-commit reviewed"))
        ));

        // Individual hard blockers
        let mut stale_wt = wt.clone();
        stale_wt.prunable = true;
        assert!(matches!(
            assess_merge_readiness(&stale_wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Stale"))
        ));

        let mut locked_wt = wt.clone();
        locked_wt.locked = true;
        assert!(matches!(
            assess_merge_readiness(&locked_wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("locked"))
        ));

        let mut detached_wt = wt.clone();
        detached_wt.branch = None;
        assert!(matches!(
            assess_merge_readiness(&detached_wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Detached"))
        ));

        assert!(matches!(
            assess_merge_readiness(&wt, "/wt/feat", "/repo", Some(&ready_sum), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Active checkout"))
        ));
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/wt/feat", Some(&ready_sum), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("bb ui"))
        ));

        let wt_conflicts = WorktreeSummary {
            changes: Metric::Available(GitChanges {
                conflicts: 2,
                ..GitChanges::default()
            }),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&wt_conflicts), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("2 working tree conflict"))
        ));

        let unavail_status = WorktreeSummary {
            changes: Metric::Unavailable("corrupt index".into()),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&unavail_status), Some(&detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Status unavailable"))
        ));

        for active_review in [
            ReviewSummary {
                running_jobs: 1,
                ..ReviewSummary::default()
            },
            ReviewSummary {
                active_fixes: 1,
                ..ReviewSummary::default()
            },
        ] {
            let sum = WorktreeSummary {
                review: Metric::Available(active_review),
                ..ready_sum.clone()
            };
            assert!(matches!(
                assess_merge_readiness(&wt, "/repo", "/repo", Some(&sum), Some(&detail), Some(&clean_main)),
                MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Active review or fix"))
            ));
        }

        let dirty_main =
            MainCheckoutStatus::Blocked("Main checkout has uncommitted changes".into());
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), Some(&dirty_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Main checkout has uncommitted changes"))
        ));

        let unavail_main = MainCheckoutStatus::Unavailable("index corrupt".into());
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&detail), Some(&unavail_main)),
            MergeReadiness::Unavailable { reasons, .. } if reasons.iter().any(|r| r.contains("Main checkout status unavailable"))
        ));

        let conflict_detail = WorktreeDetail {
            merge_prediction: Metric::Available(MergePrediction::Conflicts(vec![
                "README.md".into(),
                "src/lib.rs".into(),
            ])),
            ..detail.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&conflict_detail), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("README.md, src/lib.rs"))
        ));

        let untracked_collision = WorktreeDetail {
            target_untracked_collisions: Metric::Available(vec!["new.txt".into()]),
            ..detail.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&untracked_collision), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("Untracked in main: new.txt"))
        ));

        let ff_only_block = WorktreeDetail {
            policy_issue: Metric::Available(Some(
                "Non-fast-forward blocked by merge.ff=only".into(),
            )),
            ..detail.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&ff_only_block), Some(&clean_main)),
            MergeReadiness::Blocked { blockers, .. } if blockers.iter().any(|b| b.contains("merge.ff=only"))
        ));

        // Individual unavailable states
        let unavail_db = WorktreeSummary {
            review: Metric::Unavailable("db locked".into()),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&unavail_db), Some(&detail), Some(&clean_main)),
            MergeReadiness::Unavailable { reasons, .. } if reasons.iter().any(|r| r.contains("Review DB unavailable"))
        ));

        let unavail_sync = WorktreeSummary {
            divergence: Metric::Unavailable("rev-list failed".into()),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&unavail_sync), Some(&detail), Some(&clean_main)),
            MergeReadiness::Unavailable { reasons, .. } if reasons.iter().any(|r| r.contains("Sync unavailable"))
        ));

        let unavail_pred = WorktreeDetail {
            merge_prediction: Metric::Unavailable("git too old".into()),
            ..detail.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&ready_sum), Some(&unavail_pred), Some(&clean_main)),
            MergeReadiness::Unavailable { reasons, .. } if reasons.iter().any(|r| r.contains("Conflict check unavailable"))
        ));

        // Warning-only states -> NeedsAttention (never Ready)
        let unreviewed = WorktreeSummary {
            review: Metric::Available(ReviewSummary::default()),
            review_match: None,
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&unreviewed), Some(&detail), Some(&clean_main)),
            MergeReadiness::NeedsAttention { warnings, .. } if warnings.iter().any(|w| w.contains("No reviews"))
        ));

        let failed_rev = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                failed_jobs: 1,
                ..ReviewSummary::default()
            }),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&failed_rev), Some(&detail), Some(&clean_main)),
            MergeReadiness::NeedsAttention { warnings, .. } if warnings.iter().any(|w| w.contains("1 failed"))
        ));

        let open_rev = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                open_findings: 3,
                ..ReviewSummary::default()
            }),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&open_rev), Some(&detail), Some(&clean_main)),
            MergeReadiness::NeedsAttention { warnings, .. } if warnings.iter().any(|w| w.contains("3 open"))
        ));

        let stale_rev = WorktreeSummary {
            review_match: Some(Metric::Available(ReviewMatch::Stale)),
            ..ready_sum.clone()
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&stale_rev), Some(&detail), Some(&clean_main)),
            MergeReadiness::NeedsAttention { warnings, .. } if warnings.iter().any(|w| w.contains("Review stale"))
        ));

        let behind = WorktreeSummary {
            divergence: Metric::Available(Some(BranchDivergence {
                base: "main".into(),
                ahead: 1,
                behind: 4,
            })),
            ..ready_sum
        };
        assert!(matches!(
            assess_merge_readiness(&wt, "/repo", "/repo", Some(&behind), Some(&detail), Some(&clean_main)),
            MergeReadiness::NeedsAttention { target, warnings } if target == "main" && warnings.iter().any(|w| w.contains("4 behind main"))
        ));
    }

    #[test]
    fn inspect_git_changes_handles_unborn_staged_unstaged_untracked_dirs_and_non_git_dir() {
        let non_git = tempdir().unwrap();
        let (res, mtime) = inspect_git_changes(non_git.path().to_str().unwrap());
        assert!(res.is_unavailable());
        assert_eq!(mtime, None);

        let (missing, _) = inspect_git_changes("/nonexistent/worktree/path");
        assert!(missing.is_unavailable());

        let unborn_tmp = tempdir().unwrap();
        let unborn = unborn_tmp.path().join("unborn");
        fs::create_dir(&unborn).unwrap();
        init_empty_git_repo(&unborn);
        fs::write(unborn.join("a.txt"), "one\ntwo\n").unwrap();
        run_git(&unborn, &["add", "a.txt"]);
        fs::write(unborn.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::create_dir_all(unborn.join("newdir")).unwrap();
        fs::write(unborn.join("newdir/child.txt"), "nested\n").unwrap();

        let (changes, mtime) = inspect_git_changes(unborn.to_str().unwrap());
        assert_eq!(
            changes,
            Metric::Available(GitChanges {
                modified: 1,
                untracked: 1,
                conflicts: 0,
                additions: 3,
                removals: 0,
            })
        );
        assert!(mtime.is_some());
    }

    #[test]
    fn real_git_metrics_isolate_merge_drivers_handle_colons_untracked_target_and_ff_policy() {
        let tmp = tempdir().unwrap();
        // Colon in repo directory name exercises Git-quoted GIT_ALTERNATE_OBJECT_DIRECTORIES!
        let repo_dir = tmp.path().join("repo:colon");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        // Configure a hostile merge driver in repo config + .gitattributes.
        let pwn_marker = tmp.path().join("pwned");
        run_git(
            &repo_dir,
            &[
                "config",
                "merge.evil.driver",
                &format!("touch {}", pwn_marker.display()),
            ],
        );
        fs::write(repo_dir.join(".gitattributes"), "*.md merge=evil\n").unwrap();
        run_git(&repo_dir, &["add", ".gitattributes"]);
        run_git(&repo_dir, &["commit", "-m", "add gitattributes"]);

        // Same-named tag `main` pointing to older commit.
        run_git(&repo_dir, &["tag", "main"]);

        // Conflicting worktree
        let wt_conflict = tmp.path().join("wt-conflict");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/conflict",
                wt_conflict.to_str().unwrap(),
            ],
        );
        fs::write(
            wt_conflict.join("README.md"),
            "feature line 1\nfeature line 2\n",
        )
        .unwrap();
        run_git(&wt_conflict, &["add", "README.md"]);
        run_git(&wt_conflict, &["commit", "-m", "feat edit readme"]);
        fs::write(wt_conflict.join("extra.txt"), "extra\n").unwrap();
        run_git(&wt_conflict, &["add", "extra.txt"]);
        run_git(&wt_conflict, &["commit", "-m", "feat extra"]);

        // Clean diverged worktree (no content conflict, adds incoming.txt)
        let wt_div = tmp.path().join("wt-div");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/div",
                wt_div.to_str().unwrap(),
            ],
        );
        fs::write(wt_div.join("incoming.txt"), "from branch\n").unwrap();
        run_git(&wt_div, &["add", "incoming.txt"]);
        run_git(&wt_div, &["commit", "-m", "add incoming"]);

        // Advance branch `main` (diverges from both worktrees and conflicts on README.md).
        fs::write(repo_dir.join("README.md"), "main line 1\n").unwrap();
        run_git(&repo_dir, &["add", "README.md"]);
        run_git(&repo_dir, &["commit", "-m", "main edit readme"]);

        // Untracked file in main colliding with wt_div's incoming.txt + merge.ff=only policy!
        fs::write(repo_dir.join("incoming.txt"), "untracked in main\n").unwrap();
        run_git(&repo_dir, &["config", "merge.ff", "only"]);

        let ctx = worktree::resolve_repo(&repo_dir).unwrap();
        let worktrees = worktree::list::list_worktrees(&ctx).unwrap();
        let base_ref = resolve_base_ref(Path::new(&ctx.main)).unwrap();
        assert_eq!(base_ref.label, "main");
        let feat_wt = worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some("feat/conflict"))
            .unwrap();
        let div_wt = worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some("feat/div"))
            .unwrap();

        let objects_dir = repo_dir.join(".git/objects");
        let list_objects = |root: &Path| -> Vec<std::path::PathBuf> {
            let mut out = Vec::new();
            let mut stack = vec![root.to_path_buf()];
            while let Some(d) = stack.pop() {
                if let Ok(entries) = fs::read_dir(d) {
                    for e in entries.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            stack.push(p);
                        } else {
                            out.push(p);
                        }
                    }
                }
            }
            out.sort();
            out
        };
        let before_objs = list_objects(&objects_dir);

        let pred = predict_merge_conflicts(Path::new(&ctx.main), Some(&base_ref), feat_wt);
        assert_eq!(
            pred,
            Metric::Available(MergePrediction::Conflicts(vec!["README.md".into()]))
        );
        assert!(
            !pwn_marker.exists(),
            "custom merge driver executed during preview"
        );
        assert_eq!(list_objects(&objects_dir), before_objs);

        let (div_detail, _) = inspect_worktree_detail(&ctx, div_wt, Some(&base_ref));
        assert_eq!(
            div_detail.merge_prediction,
            Metric::Available(MergePrediction::Clean)
        );
        assert_eq!(
            div_detail.target_untracked_collisions,
            Metric::Available(vec!["incoming.txt".into()])
        );
        assert_eq!(
            div_detail.policy_issue,
            Metric::Available(Some("Non-fast-forward blocked by merge.ff=only".into()))
        );
    }

    #[test]
    fn verify_review_records_matches_pinned_branch_tree_checks_config_and_handles_last_commit() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        // Install a repo-local reviewer definition so config signatures can be verified.
        fs::create_dir_all(repo_dir.join(".claude/agents")).unwrap();
        let rev_path = repo_dir.join(".claude/agents/reviewer-demo.md");
        fs::write(
            &rev_path,
            "---\nai-review: reviewer\nname: reviewer-demo\ndescription: demo\n---\nCheck bugs.\n",
        )
        .unwrap();
        run_git(&repo_dir, &["add", ".claude/agents/reviewer-demo.md"]);
        run_git(&repo_dir, &["commit", "-m", "add reviewer"]);

        let wt_dir = tmp.path().join("wt-feat");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/rev",
                wt_dir.to_str().unwrap(),
            ],
        );
        fs::write(wt_dir.join("code.rs"), "fn a() {}\n").unwrap();
        run_git(&wt_dir, &["add", "code.rs"]);
        run_git(&wt_dir, &["commit", "-m", "reviewed commit"]);

        let wt_str = wt_dir
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let head = git::head(&wt_str).unwrap();
        let agent = Agent {
            runner: "codex".into(),
            model: String::new(),
            effort: String::new(),
        };
        let target_ref = resolve_merge_target_ref(&repo_dir).unwrap();
        let target = git::target_at_head(&wt_str, "feat/rev", Mode::Branch, Some(&head)).unwrap();
        let diff = git::diff_summary(&wt_str, &target.base, target.tree.as_deref()).unwrap();
        let pinned_tree = git::tracked_tree(&wt_str).unwrap();
        let installed = reviewers::list(&wt_str, &agent.runner).unwrap();
        let demo_rev = installed
            .iter()
            .find(|r| r.name == "reviewer-demo")
            .unwrap();
        let adr_cache = AdrCache::load(&wt_str);
        let cfg_sig = review::signature_for_diff(&agent, demo_rev, &diff.paths, &adr_cache);

        // Branch review saved with a pinned tracked_tree MUST match live Mode::Branch (tree=None)!
        let branch_rec = vec![ReviewedRecord {
            mode: Mode::Branch,
            reviewer: "reviewer-demo".into(),
            base: target.base,
            tree: Some(pinned_tree),
            hash: diff.hash,
            config_hash: cfg_sig,
        }];
        let wt = WorktreeInfo {
            path: wt_str.clone(),
            branch: Some("feat/rev".into()),
            head: Some(head.clone()),
            main: false,
            current: false,
            locked: false,
            prunable: false,
        };
        assert_eq!(
            verify_review_records(&wt, Some(&agent), Some(&target_ref), &branch_rec),
            Metric::Available(ReviewMatch::BranchCurrent)
        );

        // Changing reviewer prompt invalidates config_hash -> Stale!
        fs::write(
            wt_dir.join(".claude/agents/reviewer-demo.md"),
            "---\nai-review: reviewer\nname: reviewer-demo\ndescription: demo\n---\nChanged prompt.\n",
        )
        .unwrap();
        assert_eq!(
            verify_review_records(&wt, Some(&agent), Some(&target_ref), &branch_rec),
            Metric::Available(ReviewMatch::Stale)
        );
        run_git(
            &wt_dir,
            &["checkout", "--", ".claude/agents/reviewer-demo.md"],
        );

        // LastCommit review stays ScopeCurrent(LastCommit) even if an unrelated file is edited on disk,
        // and never escalates to BranchCurrent.
        let lc_target =
            git::target_at_head(&wt_str, "feat/rev", Mode::LastCommit, Some(&head)).unwrap();
        let lc_diff =
            git::diff_summary(&wt_str, &lc_target.base, lc_target.tree.as_deref()).unwrap();
        let lc_sig = review::signature_for_diff(&agent, demo_rev, &lc_diff.paths, &adr_cache);
        let lc_rec = vec![ReviewedRecord {
            mode: Mode::LastCommit,
            reviewer: "reviewer-demo".into(),
            base: lc_target.base,
            tree: lc_target.tree,
            hash: lc_diff.hash,
            config_hash: lc_sig,
        }];
        fs::write(wt_dir.join("code.rs"), "fn a() { dirty(); }\n").unwrap();
        assert_eq!(
            verify_review_records(&wt, Some(&agent), Some(&target_ref), &lc_rec),
            Metric::Available(ReviewMatch::ScopeCurrent(Mode::LastCommit))
        );

        // Backdated commit changes diff hash -> Branch review is Stale!
        run_git(&wt_dir, &["add", "code.rs"]);
        let out = GitCmd::new(&wt_dir)
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
            .args(["commit", "-m", "backdated commit"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let new_wt = WorktreeInfo {
            head: git::head(&wt_str),
            ..wt
        };
        assert_eq!(
            verify_review_records(&new_wt, Some(&agent), Some(&target_ref), &branch_rec),
            Metric::Available(ReviewMatch::Stale)
        );
    }

    #[test]
    fn load_commit_info_resolves_detached_worktree_commit_absent_from_local_refs() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let wt_det = tmp.path().join("wt-det");
        run_git(
            &repo_dir,
            &["worktree", "add", "--detach", wt_det.to_str().unwrap()],
        );
        fs::write(wt_det.join("det.txt"), "detached\n").unwrap();
        run_git(&wt_det, &["add", "det.txt"]);
        run_git(&wt_det, &["commit", "-m", "orphan detached subject"]);

        let ctx = worktree::resolve_repo(&repo_dir).unwrap();
        let wts = worktree::list::list_worktrees(&ctx).unwrap();
        let det_wt = wts.iter().find(|w| w.branch.is_none()).unwrap();
        let det_oid = det_wt.head.as_deref().unwrap();

        let commits = load_commit_info(Path::new(&ctx.main), &wts);
        let info = commits.get(det_oid).expect("detached commit metadata");
        assert_eq!(info.subject, "orphan detached subject");
        assert!(info.timestamp > 0);
    }

    #[test]
    fn branch_divergence_handles_main_on_different_branch_and_upstream_tracking() {
        let tmp = tempdir().unwrap();
        let origin_dir = tmp.path().join("origin.git");
        fs::create_dir(&origin_dir).unwrap();
        run_git(&origin_dir, &["init", "--bare"]);

        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        run_git(
            &repo_dir,
            &["remote", "add", "origin", origin_dir.to_str().unwrap()],
        );
        run_git(&repo_dir, &["push", "-u", "origin", "main"]);

        fs::write(repo_dir.join("ahead.txt"), "local\n").unwrap();
        run_git(&repo_dir, &["add", "ahead.txt"]);
        run_git(&repo_dir, &["commit", "-m", "local main commit"]);

        let ctx = worktree::resolve_repo(&repo_dir).unwrap();
        let worktrees = worktree::list::list_worktrees(&ctx).unwrap();
        let main_wt = &worktrees[0];
        let base_ref = resolve_base_ref(Path::new(&ctx.main)).unwrap();
        assert_eq!(base_ref.label, "main");

        assert_eq!(
            branch_divergence(Path::new(&ctx.main), main_wt, Some(&base_ref)),
            Metric::Available(Some(BranchDivergence {
                base: "origin/main".into(),
                ahead: 1,
                behind: 0,
            }))
        );

        run_git(&repo_dir, &["checkout", "-b", "other"]);
        fs::write(repo_dir.join("other.txt"), "other\n").unwrap();
        run_git(&repo_dir, &["add", "other.txt"]);
        run_git(&repo_dir, &["commit", "-m", "other commit"]);

        let worktrees_other = worktree::list::list_worktrees(&ctx).unwrap();
        assert_eq!(
            branch_divergence(Path::new(&ctx.main), &worktrees_other[0], Some(&base_ref)),
            Metric::Available(Some(BranchDivergence {
                base: "main".into(),
                ahead: 1,
                behind: 0,
            }))
        );
    }
}
