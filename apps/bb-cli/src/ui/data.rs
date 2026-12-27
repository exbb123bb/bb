use super::*;
use crate::{
    adr, config,
    domain::{Agent, Context, Target},
    domain::{Filter, Overrides, Role},
    git::DiffSummary,
    reviewers, status,
    store::ComparisonRecords,
};
use anyhow::Context as _;
use std::collections::HashMap;

pub const MODES: [Mode; 3] = [Mode::Branch, Mode::LastCommit, Mode::Uncommitted];

#[derive(Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) repo: String,
    pub(super) branch: String,
    pub(super) profiles: Profiles,
    comparisons: HashMap<Mode, Value>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Profiles {
    pub(super) review: Agent,
    pub(super) fix: Agent,
}

impl Profiles {
    pub(super) fn set_profile(&mut self, role: Role, profile: Agent) {
        match role {
            Role::Review => self.review = profile,
            Role::Fix => self.fix = profile,
        }
    }

    pub(super) fn profile(&self, role: Role) -> &Agent {
        match role {
            Role::Review => &self.review,
            Role::Fix => &self.fix,
        }
    }
}

impl Snapshot {
    pub(super) fn is_loading(&self) -> bool {
        self.comparisons.is_empty()
    }

    pub(super) fn comparison(&self, mode: Mode) -> &Value {
        self.comparisons.get(&mode).unwrap_or(&Value::Null)
    }

    pub(super) fn replace_findings(&mut self, mode: Mode, rows: Vec<Value>) {
        self.comparisons.entry(mode).or_default()["findings"] = Value::Array(rows);
    }

    pub(super) fn has_active_work(&self) -> bool {
        MODES.iter().any(|m| {
            let cmp = self.comparison(*m);
            items(&cmp["reviewers"])
                .iter()
                .any(|r| r["running"] == true)
                || cmp.get("review").is_some()
                || cmp.get("fix").is_some()
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(mut data: Value) -> Self {
        Self {
            branch: s(&data["branchName"]).into(),
            repo: s(&data["repo"]).into(),
            comparisons: MODES
                .into_iter()
                .map(|mode| (mode, data[mode.as_str()].take()))
                .collect(),
            ..Self::default()
        }
    }
}

pub struct Source {
    pub repo: String,
    db: Db,
    branch: String,
    head: Option<String>,
    agents: Vec<reviewers::Reviewer>,
    contexts: Vec<(Mode, Result<Context>)>,
    untracked_files: Vec<String>,
    adr_cache: adr::AdrCache,
    review: Agent,
    fix: Agent,
}

impl Source {
    pub fn load(repo: String, db: &Db) -> Result<Self> {
        let (branch, head) = git::branch_and_head(&repo)?;
        let review = config::resolve(db, Role::Review, &Overrides::default())?;
        let fix = config::resolve(db, Role::Fix, &Overrides::default())?;
        let head_ref = head.as_deref();

        // Resolve targets, reviewers, untracked working-tree files, and ADR index in parallel.
        let (branch_target, last_target, agents, untracked_files, adr_cache) =
            std::thread::scope(|s| {
                let h_branch =
                    s.spawn(|| git::target_at_head(&repo, &branch, Mode::Branch, head_ref));
                let h_last =
                    s.spawn(|| git::target_at_head(&repo, &branch, Mode::LastCommit, head_ref));
                let h_agents = s.spawn(|| reviewers::list(&repo, &review.runner));
                let h_untracked = s.spawn(|| git::untracked_files(&repo));
                let adr_cache = adr::AdrCache::load(&repo);
                (
                    h_branch.join().unwrap(),
                    h_last.join().unwrap(),
                    h_agents.join().unwrap(),
                    h_untracked.join().unwrap(),
                    adr_cache,
                )
            });
        let agents = agents?;
        let untracked_files = untracked_files?;
        let uncommitted_target = git::target_at_head(&repo, &branch, Mode::Uncommitted, head_ref);

        let targets = [
            (Mode::Branch, branch_target),
            (Mode::LastCommit, last_target),
            (Mode::Uncommitted, uncommitted_target),
        ];

        // Deduplicate (base, tree) and execute all distinct raw diff summaries in parallel.
        let mut diff_keys: Vec<(String, Option<String>)> = Vec::new();
        for (_, res) in &targets {
            if let Ok(target) = res {
                let key = (target.base.clone(), target.tree.clone());
                if !diff_keys.contains(&key) {
                    diff_keys.push(key);
                }
            }
        }
        let diff_results: Vec<Result<DiffSummary>> = std::thread::scope(|s| {
            let handles: Vec<_> = diff_keys
                .iter()
                .map(|(base, tree)| {
                    let repo = repo.as_str();
                    let base = base.as_str();
                    let tree = tree.as_deref();
                    s.spawn(move || git::diff_summary(repo, base, tree))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut summaries: HashMap<(String, Option<String>), Result<DiffSummary>> = HashMap::new();
        for (key, res) in diff_keys.into_iter().zip(diff_results) {
            summaries.insert(key, res);
        }

        let mut contexts = Vec::with_capacity(MODES.len());
        for (m, target_res) in targets {
            let ctx_res = target_res.and_then(|t| {
                let key = (t.base.clone(), t.tree.clone());
                let summary = match summaries.get(&key) {
                    Some(Ok(sum)) => sum.clone(),
                    Some(Err(e)) => return Err(anyhow::anyhow!("{e}")),
                    None => git::diff_summary(&repo, &t.base, t.tree.as_deref())?,
                };
                Ok(status::context_from_summary(
                    db,
                    t,
                    review.clone(),
                    String::new(),
                    summary,
                ))
            });
            contexts.push((m, ctx_res));
        }

        Ok(Self {
            repo,
            db: db.clone(),
            branch,
            head,
            agents,
            contexts,
            untracked_files,
            adr_cache,
            review,
            fix,
        })
    }

    pub fn changed(&self) -> Result<bool> {
        let (branch, head) = git::branch_and_head(&self.repo)?;
        Ok(branch != self.branch || head != self.head)
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let mut ok_modes = Vec::with_capacity(MODES.len());
        let mut ok_targets = Vec::with_capacity(MODES.len());
        for (mode, ctx) in &self.contexts {
            if let Ok(ctx) = ctx {
                ok_modes.push(*mode);
                ok_targets.push(&ctx.target);
            }
        }
        let batch = self.db.comparison_records_batch(&ok_targets, true)?;
        let mut records_by_mode: HashMap<Mode, ComparisonRecords> =
            HashMap::with_capacity(ok_modes.len());
        let mut all_paths = Vec::new();
        for (mode, recs) in ok_modes.into_iter().zip(batch) {
            for item in &recs.findings {
                if let Some(file) = &item.file {
                    all_paths.push(file.clone());
                }
            }
            records_by_mode.insert(mode, recs);
        }
        let unavailable = git::untracked(&self.repo, &all_paths)?;
        let empty_filter = Filter::default();

        let mut comparisons = HashMap::with_capacity(MODES.len());
        for (mode, ctx) in &self.contexts {
            let comparison = match ctx {
                Ok(ctx) => {
                    let records = records_by_mode.remove(mode).unwrap();
                    status::snapshot_with_cache(
                        ctx,
                        &self.agents,
                        status::SnapshotInputs {
                            filter: &empty_filter,
                            errors: &[],
                            files: false,
                            ui: true,
                            records,
                            unavailable: &unavailable,
                            untracked_files: &self.untracked_files,
                            adr_cache: &self.adr_cache,
                        },
                    )?
                }
                Err(e) => json!({"error": e.to_string()}),
            };
            comparisons.insert(*mode, comparison);
        }
        ensure!(!self.changed()?, "Branch or HEAD changed");
        Ok(Snapshot {
            branch: self.branch.clone(),
            repo: self.repo.clone(),
            profiles: Profiles {
                review: self.review.clone(),
                fix: self.fix.clone(),
            },
            comparisons,
        })
    }
}

pub fn target(repo: &str, snap: &Value) -> Result<Target> {
    let mode = MODES
        .into_iter()
        .find(|m| snap["mode"] == m.as_str())
        .context("Unavailable comparison")?;
    let t = git::target(repo, &git::branch(repo)?, mode)?;
    ensure!(t.scope() == snap["scope"], "Branch changed");
    Ok(t)
}

pub fn update(
    repo: &str,
    snap: &Value,
    rows: &[Value],
    mark: Option<Mark>,
    note: Option<&str>,
    bulk: bool,
) -> Result<Value> {
    let t = target(repo, snap)?;
    let store = Db::open()?.scoped(&t);
    let ids = rows
        .iter()
        .map(|r| s(&r["key"]).to_owned())
        .collect::<Vec<_>>();
    if matches!(mark, Some(Mark::Queued)) {
        let missing = findings::untracked(&store, repo)?;
        ensure!(
            !rows.iter().any(|r| missing.contains(s(&r["file"]))),
            "Unavailable path"
        );
    }
    findings::guarded_update(&store, &ids, mark, note, bulk, rows)
}

pub fn delete(repo: &str, snap: &Value, rows: &[Value]) -> Result<Value> {
    let t = target(repo, snap)?;
    let store = Db::open()?.scoped(&t);
    let ids = rows
        .iter()
        .map(|r| s(&r["key"]).to_owned())
        .collect::<Vec<_>>();
    findings::guarded_delete(&store, &ids, rows)
}

pub fn cancel(repo: &str, snap: &Value, job: &str) -> Result<()> {
    Db::open()?.scoped(&target(repo, snap)?).cancel_job(job)
}

pub fn excerpt(repo: &str, snap: &Value, row: &Value) -> Result<String> {
    let t = target(repo, snap)?;
    let file = row["file"].as_str().context("No path")?;
    ensure!(row["unavailable"] != true, "Unavailable file");
    let line = row["line"].as_u64().unwrap_or(1);
    let diff = git::selected_diff(repo, t.base, t.tree, &[], &[file.into()])?;
    filter_excerpt(&diff, line)
}

fn filter_excerpt(diff: &str, line: u64) -> Result<String> {
    let lines = diff
        .lines()
        .filter(|l| {
            l.get(1..)
                .and_then(|v| v.split_once(" | "))
                .and_then(|(n, _)| n.parse::<u64>().ok())
                .is_some_and(|n| n.abs_diff(line) <= 5)
        })
        .take(22)
        .map(|l| l.chars().take(240).collect::<String>())
        .collect::<Vec<_>>();
    ensure!(!lines.is_empty(), "No nearby changes");
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::filter_excerpt;

    #[test]
    fn filter_excerpt_keeps_lines_within_five_and_truncates_to_240_chars() {
        let long_body = "x".repeat(260);
        let diff = [
            " 4 | too_early",
            "+5 | edge_low",
            " 10 | target",
            &format!("-15 | {long_body}"),
            " 16 | too_late",
            "not a numbered line",
        ]
        .join("\n");

        let out = filter_excerpt(&diff, 10).unwrap();
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "+5 | edge_low");
        assert_eq!(lines[1], " 10 | target");
        assert_eq!(lines[2].chars().count(), 240);
        assert!(lines[2].starts_with("-15 | xxxxx"));
    }

    #[test]
    fn filter_excerpt_caps_at_22_lines() {
        let diff = (1..=30)
            .map(|_| "+10 | line")
            .collect::<Vec<_>>()
            .join("\n");
        let out = filter_excerpt(&diff, 10).unwrap();
        assert_eq!(out.lines().count(), 22);
    }

    #[test]
    fn filter_excerpt_errors_when_no_nearby_changes() {
        let err = filter_excerpt(" 1 | far\n 100 | also far", 50).unwrap_err();
        assert_eq!(err.to_string(), "No nearby changes");
    }
}
