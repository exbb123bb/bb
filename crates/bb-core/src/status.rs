use crate::{
    adr,
    domain::Filter,
    domain::{Agent, Context, Mode, Target},
    git::{self, DiffSummary},
    review,
    reviewers::Reviewer,
    store::{ComparisonRecords, Db, Finding},
};
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub fn context(db: &Db, mut target: Target, agent: Agent, pin: bool) -> Result<Context> {
    if pin && target.tree.is_none() {
        target.tree = Some(git::tracked_tree(&target.repo)?);
    }
    let (diff, summary) =
        git::diff_with_summary(&target.repo, &target.base, target.tree.as_deref())?;
    Ok(context_from_summary(db, target, agent, diff, summary))
}

pub fn context_summary(db: &Db, target: Target, agent: Agent) -> Result<Context> {
    let summary = git::diff_summary(&target.repo, &target.base, target.tree.as_deref())?;
    Ok(context_from_summary(
        db,
        target,
        agent,
        String::new(),
        summary,
    ))
}

pub fn context_from_summary(
    db: &Db,
    target: Target,
    agent: Agent,
    diff: String,
    summary: DiffSummary,
) -> Context {
    Context {
        store: db.scoped(&target),
        target,
        agent,
        diff,
        hash: summary.hash,
        file_count: summary.file_count,
        diff_paths: summary.paths,
    }
}

#[cfg(test)]
fn context_with_diff(db: &Db, target: Target, agent: Agent, diff: String) -> Context {
    use sha1::{Digest, Sha1};
    let len = target.base.len() + diff.len();
    let hash = crate::hex::encode(
        &Sha1::new()
            .chain_update(format!("blob {len}\0"))
            .chain_update(&target.base)
            .chain_update(&diff)
            .finalize(),
    );
    let diff_paths = git::paths(&diff, &[]);
    let file_count = diff_paths.len();
    Context {
        store: db.scoped(&target),
        target,
        agent,
        diff,
        hash,
        file_count,
        diff_paths,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewerStatus<'a> {
    name: &'a str,
    display_name: &'a str,
    description: &'a str,
    running: bool,
    ran: bool,
    stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewerExclusion<'a> {
    reviewer: &'a str,
    count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Coverage<'a> {
    tracked_count: usize,
    reviewed_count: usize,
    untracked_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    untracked_files: Option<&'a [String]>,
    excluded_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    excluded_files: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reviewer_exclusions: Vec<ReviewerExclusion<'a>>,
    fingerprint: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot<'a> {
    scope: String,
    mode: Mode,
    base: &'a str,
    tree: &'a Option<String>,
    hash: &'a str,
    reviewers: Vec<ReviewerStatus<'a>>,
    usage: Vec<Value>,
    findings: Vec<Finding>,
    errors: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Vec<git::FileStats<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_count: Option<usize>,
    coverage: Coverage<'a>,
    #[serde(flatten)]
    launches: HashMap<String, String>,
}

pub struct SnapshotInputs<'a> {
    pub filter: &'a Filter,
    pub errors: &'a [String],
    pub files: bool,
    pub ui: bool,
    pub records: ComparisonRecords,
    pub unavailable: &'a HashSet<String>,
    pub untracked_files: &'a [String],
    pub adr_cache: &'a adr::AdrCache,
}

fn compute_coverage<'a>(
    mode: Mode,
    diff_paths: &'a [String],
    untracked_files: &'a [String],
    agents: &'a [Reviewer],
    current_reviewers: &HashSet<&str>,
    adr_cache: &adr::AdrCache,
    include_paths: bool,
) -> Coverage<'a> {
    use sha2::{Digest, Sha256};

    let untracked: &'a [String] = if mode.includes_working_tree() {
        untracked_files
    } else {
        &[]
    };

    let mut sorted_diff: Vec<&'a str> = diff_paths.iter().map(String::as_str).collect();
    sorted_diff.sort_unstable();
    sorted_diff.dedup();

    let active_agents: Vec<&'a Reviewer> = agents
        .iter()
        .filter(|agent| review::is_reviewer_eligible(&agent.name, adr_cache.has_dir()))
        .collect();

    let mut eligible_covered = vec![false; sorted_diff.len()];
    let mut reviewed_covered = vec![false; sorted_diff.len()];
    let mut reviewer_exclusions_raw: Vec<(&'a str, Vec<&'a str>)> = Vec::new();

    for agent in &active_agents {
        let is_current = current_reviewers.contains(agent.name.as_str());
        if agent.ignore_paths.is_empty() {
            eligible_covered.fill(true);
            if is_current {
                reviewed_covered.fill(true);
            }
            continue;
        }
        let exclude = crate::glob::GlobSet::compile(&agent.ignore_paths);
        let mut excluded = Vec::new();
        for (idx, path) in sorted_diff.iter().enumerate() {
            if exclude.is_match(path) {
                excluded.push(*path);
            } else {
                eligible_covered[idx] = true;
                if is_current {
                    reviewed_covered[idx] = true;
                }
            }
        }
        if !excluded.is_empty() {
            reviewer_exclusions_raw.push((&agent.name, excluded));
        }
    }

    let excluded_all: Vec<&'a str> = if active_agents.is_empty() {
        Vec::new()
    } else {
        sorted_diff
            .iter()
            .enumerate()
            .filter_map(|(idx, path)| (!eligible_covered[idx]).then_some(*path))
            .collect()
    };

    let mut hasher = Sha256::new();
    hasher.update(b"u\0");
    for path in untracked {
        hasher.update(path.len().to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(b"e\0");
    for path in &excluded_all {
        hasher.update(path.len().to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(b"r\0");
    for (name, paths) in &reviewer_exclusions_raw {
        hasher.update(name.len().to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        for path in paths {
            hasher.update(path.len().to_le_bytes());
            hasher.update(path.as_bytes());
            hasher.update(b"\0");
        }
        hasher.update(b"\x1f");
    }
    let digest = crate::hex::encode(&hasher.finalize());
    let fingerprint = digest[..16].to_owned();

    let reviewer_exclusions = reviewer_exclusions_raw
        .into_iter()
        .map(|(reviewer, excluded)| {
            let count = excluded.len();
            ReviewerExclusion {
                reviewer,
                count,
                files: include_paths.then_some(excluded),
            }
        })
        .collect();

    let tracked_count = sorted_diff.len();
    let excluded_count = excluded_all.len();
    let reviewed_count = reviewed_covered.iter().filter(|&&c| c).count();

    Coverage {
        tracked_count,
        reviewed_count,
        untracked_count: untracked.len(),
        untracked_files: include_paths.then_some(untracked),
        excluded_count,
        excluded_files: include_paths.then_some(excluded_all),
        reviewer_exclusions,
        fingerprint,
    }
}

pub fn snapshot_with_cache(
    ctx: &Context,
    agents: &[Reviewer],
    mut inputs: SnapshotInputs<'_>,
) -> Result<Value> {
    let t = &ctx.target;
    let scope = t.scope();
    let diff_paths = &ctx.diff_paths;
    let reviewers: Vec<ReviewerStatus<'_>> = agents
        .iter()
        .map(|agent| {
            let job = inputs.records.jobs.get(&agent.name);
            let result = inputs.records.results.get(&agent.name);
            ReviewerStatus {
                name: &agent.name,
                display_name: &agent.display_name,
                description: &agent.description,
                running: job.is_some(),
                ran: result.is_some(),
                stale: result.is_some_and(|r| {
                    !review::current_with_cache(
                        ctx,
                        agent,
                        &r.hash,
                        &r.config,
                        diff_paths,
                        inputs.adr_cache,
                    )
                }),
                phase: job.map(|j| j.phase.as_str()),
                job: job.filter(|_| inputs.ui).map(|j| j.id.as_str()),
                failure: inputs
                    .records
                    .failures
                    .get(&agent.name)
                    .filter(|_| job.is_none())
                    .map(String::as_str),
            }
        })
        .collect();
    for item in &mut inputs.records.findings {
        item.annotate(&ctx.hash, inputs.unavailable);
    }
    inputs.records.findings.retain(|i| {
        inputs
            .filter
            .reviewer
            .as_ref()
            .is_none_or(|r| i.reviewer == *r)
            && (!inputs.filter.open || !matches!(i.mark.as_str(), "fixed" | "dismissed"))
    });
    let current_reviewers: HashSet<&str> = reviewers
        .iter()
        .filter(|r| r.ran && !r.stale)
        .map(|r| r.name)
        .collect();
    let coverage = compute_coverage(
        t.mode,
        diff_paths,
        inputs.untracked_files,
        agents,
        &current_reviewers,
        inputs.adr_cache,
        inputs.files || inputs.ui,
    );
    Ok(serde_json::to_value(Snapshot {
        scope,
        mode: t.mode,
        base: &t.base,
        tree: &t.tree,
        hash: &ctx.hash,
        reviewers,
        usage: inputs.records.usage,
        findings: inputs.records.findings,
        errors: inputs.errors,
        files: inputs.files.then(|| git::files(&ctx.diff)),
        file_count: (!inputs.files).then_some(ctx.file_count),
        coverage,
        launches: inputs.records.launches,
    })?)
}

pub fn snapshot(
    ctx: &Context,
    agents: &[Reviewer],
    filter: &Filter,
    errors: &[String],
    files: bool,
    ui: bool,
) -> Result<Value> {
    let records = ctx.store.comparison_records(ui)?;
    let paths: Vec<String> = records
        .findings
        .iter()
        .filter_map(|item| item.file.clone())
        .collect();
    let (unavailable, untracked_files, adr_cache) = std::thread::scope(|s| {
        let untracked_h = s.spawn(|| git::untracked(&ctx.target.repo, &paths));
        let untracked_all_h = ctx
            .target
            .mode
            .includes_working_tree()
            .then(|| s.spawn(|| git::untracked_files(&ctx.target.repo)));
        let adr_cache = adr::AdrCache::load(&ctx.target.repo);
        (
            untracked_h.join().unwrap(),
            untracked_all_h.map_or_else(|| Ok(Vec::new()), |h| h.join().unwrap()),
            adr_cache,
        )
    });
    let unavailable = unavailable?;
    let untracked_files = untracked_files?;
    snapshot_with_cache(
        ctx,
        agents,
        SnapshotInputs {
            filter,
            errors,
            files,
            ui,
            records,
            unavailable: &unavailable,
            untracked_files: &untracked_files,
            adr_cache: &adr_cache,
        },
    )
}

pub struct WorktreeRef<'a> {
    pub repo: &'a str,
    pub branch: &'a str,
    pub head: Option<String>,
}

pub fn worktree_at(
    db: &Db,
    wt: WorktreeRef<'_>,
    mode: Option<Mode>,
    agent: Agent,
    reviewers: &[Reviewer],
    files: bool,
) -> Result<Value> {
    let WorktreeRef { repo, branch, head } = wt;
    let head_ref = head.as_deref();
    // Resolve Branch and LastCommit targets in parallel (Uncommitted is in-memory).
    let (branch_target, last_target, uncommitted_target) = std::thread::scope(|s| {
        let need_last = mode.is_none_or(|m| m == Mode::LastCommit);
        let h_branch = s.spawn(|| git::target_at_head(repo, branch, Mode::Branch, head_ref));
        let h_last = need_last
            .then(|| s.spawn(|| git::target_at_head(repo, branch, Mode::LastCommit, head_ref)));
        let uncommitted = if mode.is_none_or(|m| m == Mode::Uncommitted) {
            Some(git::target_at_head(
                repo,
                branch,
                Mode::Uncommitted,
                head_ref,
            ))
        } else {
            None
        };
        let branch_res = h_branch.join().unwrap();
        let last_res = h_last.map(|h| h.join().unwrap());
        (branch_res, last_res, uncommitted)
    });

    let default = if branch_target.is_ok() {
        Mode::Branch
    } else {
        Mode::Uncommitted
    };

    let mut targets: Vec<(Mode, Result<Target>)> = Vec::with_capacity(3);
    if mode.is_none_or(|m| m == Mode::Branch) {
        targets.push((Mode::Branch, branch_target));
    }
    if let Some(res) = last_target {
        targets.push((Mode::LastCommit, res));
    }
    if let Some(res) = uncommitted_target {
        targets.push((Mode::Uncommitted, res));
    }

    // Collect distinct (base, tree) diff keys to execute all diffs in parallel.
    let mut diff_keys: Vec<(String, Option<String>)> = Vec::new();
    for (_, res) in &targets {
        if let Ok(target) = res {
            let key = (target.base.clone(), target.tree.clone());
            if !diff_keys.contains(&key) {
                diff_keys.push(key);
            }
        }
    }

    let need_untracked = targets
        .iter()
        .any(|(m, res)| res.is_ok() && m.includes_working_tree());

    // Run distinct git diffs (raw summary when `--files` is false, full diff+raw when true),
    // ADR loading, review record fetches, and untracked checks concurrently.
    let (diff_results, records_by_mode, unavailable_res, untracked_files_res, adr_cache) =
        std::thread::scope(|s| {
            let diff_handles: Vec<_> = diff_keys
                .iter()
                .map(|(base, tree)| {
                    let base = base.as_str();
                    let tree = tree.as_deref();
                    s.spawn(move || {
                        if files {
                            git::diff_with_summary(repo, base, tree)
                        } else {
                            git::diff_summary(repo, base, tree).map(|sum| (String::new(), sum))
                        }
                    })
                })
                .collect();
            let untracked_all_handle =
                need_untracked.then(|| s.spawn(|| git::untracked_files(repo)));
            let adr_handle = s.spawn(|| adr::AdrCache::load(repo));

            let mut records_by_mode: HashMap<Mode, Result<ComparisonRecords>> = HashMap::new();
            let mut all_paths = Vec::new();
            let mut ok_modes = Vec::with_capacity(targets.len());
            let mut ok_targets = Vec::with_capacity(targets.len());
            for (m, res) in &targets {
                if let Ok(target) = res {
                    ok_modes.push(*m);
                    ok_targets.push(target);
                }
            }
            match db.comparison_records_batch(&ok_targets, false) {
                Ok(batch) => {
                    for (m, recs) in ok_modes.into_iter().zip(batch) {
                        for item in &recs.findings {
                            if let Some(file) = &item.file {
                                all_paths.push(file.clone());
                            }
                        }
                        records_by_mode.insert(m, Ok(recs));
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    for m in ok_modes {
                        records_by_mode.insert(m, Err(anyhow::anyhow!("{msg}")));
                    }
                }
            }
            let untracked_res = git::untracked(repo, &all_paths);

            let diffs: Vec<Result<(String, DiffSummary)>> = diff_handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect();
            let untracked_files_res =
                untracked_all_handle.map_or_else(|| Ok(Vec::new()), |h| h.join().unwrap());
            let adr_cache = adr_handle.join().unwrap();
            (
                diffs,
                records_by_mode,
                untracked_res,
                untracked_files_res,
                adr_cache,
            )
        });

    type DiffKey = (String, Option<String>);
    type DiffOutput = Result<(String, DiffSummary)>;

    let mut diffs: HashMap<DiffKey, DiffOutput> = HashMap::new();
    for (key, res) in diff_keys.into_iter().zip(diff_results) {
        diffs.insert(key, res);
    }

    let unavailable = unavailable_res?;
    let untracked_files = untracked_files_res?;

    let mut records_by_mode = records_by_mode;
    let mut comparisons = json!({});
    let empty_filter = Filter::default();

    for (m, target_res) in targets {
        let result = target_res.and_then(|target| {
            let key = (target.base.clone(), target.tree.clone());
            let (diff, summary) = match diffs.get(&key) {
                Some(Ok((d, sum))) => (d.clone(), sum.clone()),
                Some(Err(e)) => return Err(anyhow::anyhow!("{e}")),
                None if files => {
                    git::diff_with_summary(repo, &target.base, target.tree.as_deref())?
                }
                None => (
                    String::new(),
                    git::diff_summary(repo, &target.base, target.tree.as_deref())?,
                ),
            };
            let ctx = context_from_summary(db, target, agent.clone(), diff, summary);
            let records = records_by_mode
                .remove(&m)
                .transpose()?
                .unwrap_or_else(|| ctx.store.comparison_records(false).unwrap());
            snapshot_with_cache(
                &ctx,
                reviewers,
                SnapshotInputs {
                    filter: &empty_filter,
                    errors: &[],
                    files,
                    ui: false,
                    records,
                    unavailable: &unavailable,
                    untracked_files: &untracked_files,
                    adr_cache: &adr_cache,
                },
            )
        });
        comparisons[m.as_str()] = result.unwrap_or_else(|e| json!({"error": e.to_string()}));
    }

    let (end_branch, end_head) = git::branch_and_head(repo)?;
    ensure!(end_branch == branch, "Branch changed");
    ensure!(end_head == head, "HEAD changed");
    Ok(json!({"repo": repo, "branch": branch, "defaultMode": default, "comparisons": comparisons}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::launches;
    use std::process::Command as ProcessCommand;

    fn init_git_repo() -> Result<tempfile::TempDir> {
        let dir = tempfile::TempDir::new()?;
        let run = |args: &[&str]| -> Result<()> {
            let status = ProcessCommand::new("git")
                .args(args)
                .current_dir(dir.path())
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .status()?;
            ensure!(status.success(), "git {args:?} failed");
            Ok(())
        };
        run(&["init", "-q", "-b", "main"])?;
        std::fs::write(dir.path().join("tracked.rs"), "fn main() {}\n")?;
        run(&["add", "tracked.rs"])?;
        run(&["commit", "-q", "-m", "init"])?;
        Ok(dir)
    }

    fn reviewer(name: &str) -> Reviewer {
        Reviewer {
            name: name.into(),
            display_name: name.into(),
            description: format!("desc {name}"),
            ignore_paths: vec![],
            prompt: "prompt".into(),
            sections: None,
            sections_error: None,
        }
    }

    #[test]
    fn context_with_diff_hash_is_sensitive_to_base_and_diff() -> Result<()> {
        let db = Db::temporary()?;
        let t1 = Target {
            repo: "/r".into(),
            branch: "main".into(),
            mode: Mode::Branch,
            base: "base1".into(),
            tree: None,
        };
        let t2 = Target {
            base: "base2".into(),
            ..t1.clone()
        };
        let c1 = context_with_diff(&db, t1.clone(), Agent::default(), "diff1".into());
        let c2 = context_with_diff(&db, t2, Agent::default(), "diff1".into());
        let c3 = context_with_diff(&db, t1, Agent::default(), "diff2".into());
        assert_ne!(c1.hash, c2.hash);
        assert_ne!(c1.hash, c3.hash);
        Ok(())
    }

    #[test]
    fn snapshot_ui_vs_non_ui_stale_filters_unavailable_and_empty_diff() -> Result<()> {
        let repo = init_git_repo()?;
        let db = Db::temporary()?;
        let target = Target {
            repo: repo.path().to_string_lossy().into_owned(),
            branch: "main".into(),
            mode: Mode::Branch,
            base: "HEAD".into(),
            tree: None,
        };
        let agent = Agent {
            runner: "claude".into(),
            model: "sonnet".into(),
            effort: "high".into(),
        };
        let ctx = context_with_diff(&db, target.clone(), agent, String::new());
        let r_a = reviewer("a");
        let r_b = reviewer("b");
        let agents = vec![r_a.clone(), r_b.clone()];

        // Seed review for 'a' with matching hash but mismatched config -> stale = true
        // Seed findings for 'a' (clear, fixed, dismissed) and 'b' (queued on untracked file -> unavailable)
        for (name, rows) in [
            (
                "a",
                vec![("f1", "clear"), ("f2", "fixed"), ("f3", "dismissed")],
            ),
            ("b", vec![("f4", "queued")]),
        ] {
            let lease = ctx
                .store
                .reserve_reviews(
                    &[(name.into(), "cfg".into())],
                    &ctx.hash,
                    true,
                    name,
                    60000,
                    Default::default(),
                )?
                .remove(0)
                .1;
            ctx.store.save_review(&lease,name,&serde_json::json!({"hash":ctx.hash,"config":"wrong-cfg","base":"HEAD"}),|_|rows.into_iter().map(|(id,mark)|serde_json::json!({"id":id,"reviewer":name,"key":format!("{name}/{id}"),"file":if name=="a"{"tracked.rs"}else{"untracked.rs"},"mark":mark,"title":"Title","kind":"bug","severity":"major","sections":{},"note":""})).collect())?;
        }
        let jobs = ctx.store.reserve_reviews(
            &[("b".into(), "c".into())],
            &ctx.hash,
            true,
            "b1",
            60_000,
            Default::default(),
        )?;
        let job_b = jobs[0].1.job_id.to_string();
        ctx.store.write(|s| {
            s.failures.insert("b".into(), "transient error".into());
            Ok(())
        })?;
        assert_eq!(
            ctx.store.comparison_records(true)?.failures["b"],
            "transient error"
        );
        launches::ticket_on(&db, &target.scope(), "review", crate::domain::now())?;
        // Create untracked.rs so git::untracked marks it unavailable
        std::fs::write(repo.path().join("untracked.rs"), "hi\n")?;

        // UI = true: includes job id, suppresses failure while running, flattens launches, empty diff -> fileCount 0
        let ui_snap = snapshot(&ctx, &agents, &Filter::default(), &[], false, true)?;
        assert_eq!(ui_snap["fileCount"], 0);
        assert_eq!(ui_snap["review"], "Starting");
        assert_eq!(ui_snap["reviewers"][0]["stale"], true);
        assert_eq!(ui_snap["reviewers"][1]["running"], true);
        assert_eq!(ui_snap["reviewers"][1]["job"], job_b);
        assert!(ui_snap["reviewers"][1].get("failure").is_none());

        // UI = false: omits job id and launches
        let cli_snap = snapshot(&ctx, &agents, &Filter::default(), &[], false, false)?;
        assert!(cli_snap["reviewers"][1].get("job").is_none());
        assert!(cli_snap.get("review").is_none());

        // Combined filter: reviewer = "a" + open = true excludes fixed & dismissed
        let filtered = snapshot(
            &ctx,
            &agents,
            &Filter {
                open: true,
                reviewer: Some("a".into()),
            },
            &[],
            false,
            false,
        )?;
        let items = filtered["findings"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["key"], "a/f1");

        // Untracked file gets unavailable: true
        let b_only = snapshot(
            &ctx,
            &agents,
            &Filter {
                open: false,
                reviewer: Some("b".into()),
            },
            &[],
            false,
            false,
        )?;
        assert_eq!(b_only["findings"][0]["unavailable"], true);
        Ok(())
    }

    #[test]
    fn coverage_distinguishes_untracked_and_glob_exclusions_and_scopes_last_commit() -> Result<()> {
        let repo = init_git_repo()?;
        let repo_str = repo.path().to_string_lossy().into_owned();
        let adr_cache = adr::AdrCache::load(&repo_str);

        let diff_paths = vec![
            "src/app.rs".to_owned(),
            "README.md".to_owned(),
            "docs/guide.md".to_owned(),
        ];
        let untracked = vec!["src/new_module.rs".to_owned()];
        let mut r_bugs = reviewer("reviewer-bugs");
        r_bugs.ignore_paths = vec!["*.md".into(), "docs/**".into()];
        let mut r_docs = reviewer("reviewer-docs");
        r_docs.ignore_paths = vec!["src/**".into(), "docs/**".into()];
        let r_adr = reviewer("reviewer-adr");
        let all_current = HashSet::from(["reviewer-bugs", "reviewer-docs", "reviewer-adr"]);
        let only_bugs = HashSet::from(["reviewer-bugs"]);
        let none_current: HashSet<&str> = HashSet::new();

        // Working tree comparison, counts only (include_paths = false), no reviewers current yet
        let unrun = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &diff_paths,
            &untracked,
            &[r_bugs.clone(), r_docs.clone(), r_adr.clone()],
            &none_current,
            &adr_cache,
            false,
        ))?;
        assert_eq!(unrun["trackedCount"], 3);
        assert_eq!(unrun["reviewedCount"], 0);
        assert_eq!(unrun["excludedCount"], 1);

        // Only reviewer-bugs is current -> reviewedCount reflects only src/app.rs (not README.md).
        let partial_current = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &diff_paths,
            &untracked,
            &[r_bugs.clone(), r_docs.clone(), r_adr.clone()],
            &only_bugs,
            &adr_cache,
            false,
        ))?;
        assert_eq!(partial_current["reviewedCount"], 1);

        // Both active reviewers current -> reviewer-adr is inactive without docs/adr/, so docs/guide.md stays excluded.
        let compact = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &diff_paths,
            &untracked,
            &[r_bugs.clone(), r_docs.clone(), r_adr.clone()],
            &all_current,
            &adr_cache,
            false,
        ))?;
        assert_eq!(compact["trackedCount"], 3);
        assert_eq!(compact["reviewedCount"], 2);
        assert_eq!(compact["untrackedCount"], 1);
        assert_eq!(compact["excludedCount"], 1);
        assert!(compact.get("untrackedFiles").is_none());
        assert!(compact.get("excludedFiles").is_none());
        assert_eq!(
            compact["reviewerExclusions"],
            json!([
                {"reviewer": "reviewer-bugs", "count": 2},
                {"reviewer": "reviewer-docs", "count": 2},
            ])
        );
        let fp_before = compact["fingerprint"].as_str().unwrap().to_owned();
        assert_eq!(fp_before.len(), 16);

        // Same-count untracked rename changes the fingerprint so caches invalidate.
        let renamed_untracked = vec!["src/renamed_module.rs".to_owned()];
        let renamed = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &diff_paths,
            &renamed_untracked,
            &[r_bugs.clone(), r_docs.clone(), r_adr.clone()],
            &all_current,
            &adr_cache,
            false,
        ))?;
        assert_ne!(renamed["fingerprint"].as_str().unwrap(), fp_before);

        // Swapping one reviewer's exclusion from a.rs to b.rs while another reviewer covers both
        // keeps every count unchanged while changing the fingerprint.
        let pair_diff = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        let mut r_swap_a = reviewer("r1");
        r_swap_a.ignore_paths = vec!["a.rs".into()];
        let mut r_swap_b = reviewer("r1");
        r_swap_b.ignore_paths = vec!["b.rs".into()];
        let r_all = reviewer("r2");
        let fp_a = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &pair_diff,
            &[],
            &[r_swap_a, r_all.clone()],
            &none_current,
            &adr_cache,
            false,
        ))?;
        let fp_b = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &pair_diff,
            &[],
            &[r_swap_b, r_all],
            &none_current,
            &adr_cache,
            false,
        ))?;
        assert_eq!(fp_a["excludedCount"], fp_b["excludedCount"]);
        assert_eq!(fp_a["reviewerExclusions"], fp_b["reviewerExclusions"]);
        assert_ne!(fp_a["fingerprint"], fp_b["fingerprint"]);

        // Working tree comparison with --files (include_paths = true)
        let detailed = serde_json::to_value(compute_coverage(
            Mode::Branch,
            &diff_paths,
            &untracked,
            &[r_bugs.clone(), r_docs.clone(), r_adr.clone()],
            &all_current,
            &adr_cache,
            true,
        ))?;
        assert_eq!(detailed["untrackedFiles"], json!(["src/new_module.rs"]));
        assert_eq!(detailed["excludedFiles"], json!(["docs/guide.md"]));
        assert_eq!(
            detailed["reviewerExclusions"],
            json!([
                {"reviewer": "reviewer-bugs", "count": 2, "files": ["README.md", "docs/guide.md"]},
                {"reviewer": "reviewer-docs", "count": 2, "files": ["docs/guide.md", "src/app.rs"]},
            ])
        );

        // Creating docs/adr activates unrestricted reviewer-adr, covering docs/guide.md.
        std::fs::create_dir_all(repo.path().join("docs/adr"))?;
        let adr_cache_with_dir = adr::AdrCache::load(&repo_str);
        assert!(adr_cache_with_dir.has_dir());
        let with_adr = serde_json::to_value(compute_coverage(
            Mode::Branch,
            &diff_paths,
            &untracked,
            &[r_bugs.clone(), r_docs.clone(), r_adr],
            &all_current,
            &adr_cache_with_dir,
            true,
        ))?;
        assert_eq!(with_adr["reviewedCount"], 3);
        assert_eq!(with_adr["excludedCount"], 0);
        assert_eq!(with_adr["excludedFiles"], json!([]));

        // Historical commit review (LastCommit) stays scoped to the commit: 0 untracked files,
        // while still reporting glob exclusions for the commit's tracked files.
        let commit_cov = serde_json::to_value(compute_coverage(
            Mode::LastCommit,
            &diff_paths,
            &untracked,
            &[r_bugs.clone()],
            &only_bugs,
            &adr_cache,
            true,
        ))?;
        assert_eq!(commit_cov["trackedCount"], 3);
        assert_eq!(commit_cov["reviewedCount"], 1);
        assert_eq!(commit_cov["untrackedCount"], 0);
        assert_eq!(commit_cov["untrackedFiles"], json!([]));
        assert_eq!(commit_cov["excludedCount"], 2);
        assert_eq!(
            commit_cov["excludedFiles"],
            json!(["README.md", "docs/guide.md"])
        );

        // No reviewers installed: reviewedCount = 0, excludedCount = 0, untracked still reported.
        let no_reviewers = serde_json::to_value(compute_coverage(
            Mode::Uncommitted,
            &diff_paths,
            &untracked,
            &[],
            &none_current,
            &adr_cache,
            false,
        ))?;
        assert_eq!(no_reviewers["trackedCount"], 3);
        assert_eq!(no_reviewers["reviewedCount"], 0);
        assert_eq!(no_reviewers["untrackedCount"], 1);
        assert_eq!(no_reviewers["excludedCount"], 0);
        Ok(())
    }
}
