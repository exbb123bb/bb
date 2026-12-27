use super::{Store, records::result};
use crate::{domain::now, jobs::JobLease};
use anyhow::Result;
use serde_json::Value;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Job {
    #[serde(default)]
    pub run: String,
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
        info: super::RunInfo,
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
                        run: batch.into(),
                        lease: lease.clone(),
                        phase: "Queued".into(),
                    },
                );
                s.failures.remove(name);
                out.push((idx, lease, result(s, name)));
            }
            if !out.is_empty() {
                s.begin_run(batch, info, &self.target, hash)?;
                s.latest_batch = batch.into();
            }
            Ok(out)
        })
    }
    pub fn any_review_active(&self, leases: &[&JobLease]) -> Result<bool> {
        self.read_state(super::Comparison::manifest, |s| {
            Ok(s.jobs
                .values()
                .any(|j| j.lease.lease_expires_at >= now() && leases.contains(&&j.lease)))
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
                s.finish_job(&name, "failed", Some(message))?;
                s.failures.insert(name, message.chars().take(500).collect());
            }
            Ok(())
        })
    }
    pub fn finalize_review_jobs(&self, leases: &[JobLease]) -> Result<()> {
        self.write(|s| {
            let names: Vec<_> = s
                .jobs
                .iter()
                .filter(|(_, job)| leases.contains(&job.lease))
                .map(|(name, _)| name.clone())
                .collect();
            for name in names {
                s.finish_job(&name, "failed", Some("Review stopped before completion"))?;
            }
            Ok(())
        })
    }
    pub fn cancel_reviewers(&self, reviewers: &[String], all: bool) -> Result<Vec<String>> {
        self.write(|s| {
            let cancelled: Vec<_> = s
                .jobs
                .keys()
                .filter(|name| all || reviewers.contains(name))
                .cloned()
                .collect();
            for name in &cancelled {
                s.finish_job(name, "cancelled", None)?;
            }
            Ok(cancelled)
        })
    }
    pub fn cancel_job(&self, job: &str) -> Result<()> {
        self.write(|s| {
            let name = s
                .jobs
                .iter()
                .find(|(_, j)| j.lease.job_id.as_str() == job)
                .map(|(name, _)| name.clone())
                .ok_or_else(|| anyhow::anyhow!("Job changed"))?;
            s.finish_job(&name, "cancelled", None)?;
            Ok(())
        })
    }
}
