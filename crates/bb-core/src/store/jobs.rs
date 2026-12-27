use super::{Store, records::result};
use crate::{domain::now, jobs::JobLease};
use anyhow::{Result, ensure};
use serde_json::Value;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Job {
    pub lease: JobLease,
    pub phase: String,
}

impl Store {
    pub fn reserve_reviews(
        &self,
        candidates: &[(String, String)],
        hash: &str,
        force: bool,
        batch: &str,
        lease_ttl_ms: u64,
    ) -> Result<Vec<(usize, JobLease, Value)>> {
        self.write(|s| {
            let mut out = Vec::new();
            for (idx, (name, config)) in candidates.iter().enumerate() {
                if s.jobs.contains_key(name)
                    || (!force
                        && s.reviews
                            .get(name)
                            .is_some_and(|r| r["hash"] == hash && r["config"] == *config))
                {
                    continue;
                }
                let lease = JobLease {
                    job_id: Default::default(),
                    lease_token: Default::default(),
                    lease_expires_at: now() + lease_ttl_ms,
                };
                s.jobs.insert(
                    name.clone(),
                    Job {
                        lease: lease.clone(),
                        phase: "Queued".into(),
                    },
                );
                s.failures.remove(name);
                out.push((idx, lease, result(s, name)));
            }
            if !out.is_empty() {
                s.latest_batch = batch.into();
            }
            Ok(out)
        })
    }
    pub fn check_review_lease(&self, lease: &JobLease) -> Result<bool> {
        self.any_review_active(&[lease])
    }
    pub fn any_review_active(&self, leases: &[&JobLease]) -> Result<bool> {
        self.read_state(super::Comparison::manifest, |s| {
            Ok(s.jobs.values().any(|j| leases.contains(&&j.lease)))
        })
    }
    pub fn review_phase(&self, leases: &[&JobLease], phase: &str) -> Result<bool> {
        self.write(|s| {
            let mut updated = false;
            for j in s.jobs.values_mut().filter(|j| leases.contains(&&j.lease)) {
                j.phase = phase.into();
                updated = true;
            }
            Ok(updated)
        })
    }
    pub fn fail_review(&self, lease: &JobLease, message: &str) -> Result<()> {
        self.write(|s| {
            if let Some((name, _)) = s.jobs.iter().find(|(_, j)| &j.lease == lease) {
                let name = name.clone();
                s.jobs.remove(&name);
                s.failures.insert(name, message.chars().take(500).collect());
            }
            Ok(())
        })
    }
    pub fn finalize_review_jobs(&self, leases: &[JobLease]) -> Result<()> {
        self.write(|s| {
            s.jobs.retain(|_, j| !leases.contains(&j.lease));
            Ok(())
        })
    }
    pub fn cancel_reviewers(&self, reviewers: &[String], all: bool) -> Result<Vec<String>> {
        self.write(|s| {
            let mut cancelled = Vec::new();
            s.jobs.retain(|name, _| {
                let cancel = all || reviewers.contains(name);
                if cancel {
                    cancelled.push(name.clone());
                }
                !cancel
            });
            Ok(cancelled)
        })
    }
    pub fn cancel_job(&self, job: &str) -> Result<()> {
        self.write(|s| {
            let count = s.jobs.len();
            s.jobs.retain(|_, j| j.lease.job_id.as_str() != job);
            ensure!(count > s.jobs.len(), "Job changed");
            Ok(())
        })
    }
}
