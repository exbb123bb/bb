use super::{Db, Finding, Store, launches, records};
use crate::domain::{Target, now};
use crate::jobs::JobLease;
use anyhow::{Result, ensure};

use serde_json::Value;
use std::collections::HashMap;

pub struct ReviewResult {
    pub hash: String,
    pub config: String,
}

pub struct ReviewJob {
    pub phase: String,
    pub id: String,
}

pub struct ComparisonRecords {
    pub results: HashMap<String, ReviewResult>,
    pub jobs: HashMap<String, ReviewJob>,
    pub failures: HashMap<String, String>,
    pub launches: HashMap<String, String>,
    pub findings: Vec<Finding>,
    pub usage: Vec<Value>,
}

impl Store {
    pub fn save_review(
        &self,
        lease: &JobLease,
        reviewer: &str,
        review: &Value,
        reconcile: impl FnOnce(&Value) -> Vec<Value>,
    ) -> Result<()> {
        self.write(|s| {
            ensure!(
                s.jobs.get(reviewer).is_some_and(|j| &j.lease == lease),
                "Cancelled or timed out"
            );
            let items = reconcile(&records::result(s, reviewer));
            s.items.retain(|i| i.finding.reviewer != reviewer);
            for item in items {
                s.items
                    .push(records::Item::new(serde_json::from_value(item)?));
            }
            let mut metadata = review.clone();
            metadata["reviewedAt"] = now().into();
            let batch = s.jobs[reviewer].run.clone();
            s.finish_job(reviewer, "completed", None)?["result"] = metadata;
            s.latest.insert(reviewer.into(), batch);
            Ok(())
        })
    }
    pub fn comparison_records(&self, ui: bool) -> Result<ComparisonRecords> {
        self.read(|s| {
            Ok(ComparisonRecords {
                results: s
                    .reviews
                    .iter()
                    .map(|(name, r)| {
                        (
                            name.clone(),
                            ReviewResult {
                                hash: r["hash"].as_str().unwrap_or_default().into(),
                                config: r["config"].as_str().unwrap_or_default().into(),
                            },
                        )
                    })
                    .collect(),
                jobs: s
                    .jobs
                    .iter()
                    .map(|(name, j)| {
                        (
                            name.clone(),
                            ReviewJob {
                                phase: j.phase.clone(),
                                id: j.lease.job_id.to_string(),
                            },
                        )
                    })
                    .collect(),
                failures: if ui {
                    s.failures.clone().into_iter().collect()
                } else {
                    HashMap::new()
                },
                launches: if ui {
                    launches::messages(&self.db, &self.target.scope(), now())?
                } else {
                    HashMap::new()
                },
                findings: records::load(s, ui),
                usage: s
                    .usage
                    .iter()
                    .filter(|r| r["batch"] == s.latest_batch)
                    .cloned()
                    .collect(),
            })
        })
    }
}
impl Db {
    pub fn comparison_records_batch(
        &self,
        targets: &[&Target],
        ui: bool,
    ) -> Result<Vec<ComparisonRecords>> {
        targets
            .iter()
            .map(|t| self.scoped(t).comparison_records(ui))
            .collect()
    }
}
