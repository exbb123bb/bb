use super::{Comparison, Db, directory};
use crate::domain::Mode;
use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedRecord {
    pub mode: Mode,
    pub reviewer: String,
    pub base: String,
    pub tree: Option<String>,
    pub hash: String,
    pub config_hash: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewSummary {
    pub open_findings: usize,
    pub queued_findings: usize,
    pub fixing_findings: usize,
    pub critical_findings: usize,
    pub running_jobs: usize,
    pub failed_jobs: usize,
    pub completed_reviews: usize,
    pub active_fixes: usize,
    pub latest_activity_at: Option<u64>,
    pub latest_runner: Option<String>,
    pub active_phase: Option<String>,
    pub reviewed_records: Vec<ReviewedRecord>,
}

impl ReviewSummary {
    pub fn has_active_work(&self) -> bool {
        self.running_jobs > 0 || self.active_fixes > 0
    }
}

impl Db {
    pub fn review_summary(&self, path: &str, branch: Option<&str>) -> Result<ReviewSummary> {
        let mut out = ReviewSummary::default();
        let root = self.root(path);
        let Some(_lock) = directory(&root, false)? else {
            return Ok(out);
        };
        let mut latest_usage = None;
        let mut phase = None;
        let reviews = root.join("reviews");
        let Some(_reviews) = directory(&reviews, false)? else {
            return Ok(out);
        };
        let id = super::read_file(&root.join("worktree-id"))?
            .ok_or_else(|| anyhow::anyhow!("Missing worktree ID"))?;
        let branch_folder = branch.filter(|b| !b.is_empty()).map(super::branch_folder);
        for mode in super::MODES {
            let parent = reviews.join(mode);
            let Some(_mode) = directory(&parent, false)? else {
                continue;
            };
            for entry in std::fs::read_dir(parent)? {
                let entry = entry?;
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                if branch_folder
                    .as_ref()
                    .is_some_and(|name| entry.file_name() != name.as_str())
                {
                    continue;
                }
                let dir = entry.path();
                let Some(_scope) = directory(&dir, false)? else {
                    continue;
                };
                let s = Comparison::load(&dir)?;
                if s.mode.is_empty() {
                    continue;
                }
                anyhow::ensure!(
                    s.worktree_id.as_bytes() == id
                        && s.mode == mode
                        && entry.file_name() == super::branch_folder(&s.branch).as_str(),
                    "Review belongs to another checkout or branch"
                );
                let mode = s.mode.parse()?;
                out.running_jobs += s.jobs.len();
                out.failed_jobs += s.failures.len();
                out.completed_reviews += s.reviews.len();
                out.active_fixes += usize::from(s.claim.is_some());
                for job in s.jobs.values() {
                    phase = phase.max(Some((
                        job.lease.lease_expires_at,
                        job.lease.job_id.to_string(),
                        job.phase.clone(),
                    )));
                }
                for row in s.usage.into_iter().filter(|r| r["batch"] == s.latest_batch) {
                    let time = row["batchStartedAt"].as_u64();
                    if time >= latest_usage {
                        latest_usage = time;
                        out.latest_runner = row["runner"].as_str().map(String::from);
                    }
                }
                for item in s.items {
                    let fixing = s.claim.as_ref().is_some_and(|c| c.matches(&item));
                    let f = item.finding;
                    if matches!(f.mark.as_str(), "clear" | "queued" | "fixing") {
                        out.open_findings += 1;
                        out.critical_findings += usize::from(f.severity == "critical");
                        out.queued_findings += usize::from(!fixing && f.mark == "queued");
                        out.fixing_findings += usize::from(fixing || f.mark == "fixing");
                    }
                }
                for (reviewer, r) in s.reviews {
                    out.latest_activity_at = out.latest_activity_at.max(r["reviewedAt"].as_u64());
                    out.reviewed_records.push(ReviewedRecord {
                        mode,
                        reviewer,
                        base: r["base"].as_str().unwrap_or_default().into(),
                        tree: r["tree"].as_str().map(String::from),
                        hash: r["hash"].as_str().unwrap_or_default().into(),
                        config_hash: r["config"].as_str().unwrap_or_default().into(),
                    });
                }
            }
        }
        out.latest_activity_at = out.latest_activity_at.max(latest_usage);
        out.active_phase = phase.map(|(_, _, p)| p);
        out.reviewed_records
            .sort_by(|a, b| (a.mode.as_str(), &a.reviewer).cmp(&(b.mode.as_str(), &b.reviewer)));
        Ok(out)
    }
    pub fn review_summaries(
        &self,
        worktrees: &[(String, Option<String>)],
    ) -> Result<std::collections::HashMap<String, ReviewSummary>> {
        worktrees
            .iter()
            .map(|(path, b)| Ok((path.clone(), self.review_summary(path, b.as_deref())?)))
            .collect()
    }
}
