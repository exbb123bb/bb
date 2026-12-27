use super::{
    Db, Finding, Store,
    jobs::{complete_succeeded_on, has_expired_open_jobs_on},
    replace_findings, result,
    usage::read_usage,
};
use crate::domain::{Target, now};
use crate::jobs::JobLease;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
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
        self.write(|conn, cid| {
            let time = now();
            let claimed = complete_succeeded_on(conn, lease, Some((cid, reviewer)), time)?;
            ensure!(claimed, "Cancelled or timed out");
            let previous = result(conn, cid, reviewer)?;
            let items = reconcile(&previous);
            conn.execute(
                "INSERT INTO reviews(comparison_id,reviewer,base,tree,hash,config_hash,session_id,reviewed_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(comparison_id,reviewer) DO UPDATE SET base=excluded.base,tree=excluded.tree,
                 hash=excluded.hash,config_hash=excluded.config_hash,session_id=excluded.session_id,
                 reviewed_at=excluded.reviewed_at",
                params![
                    cid,
                    reviewer,
                    review["base"].as_str(),
                    review["tree"].as_str(),
                    review["hash"].as_str(),
                    review["config"].as_str(),
                    review["sessionId"].as_str(),
                    i64::try_from(time)?
                ],
            )?;
            replace_findings(conn, cid, reviewer, &items)?;
            Ok(())
        })
    }

    pub fn comparison_records(&self, ui: bool) -> Result<ComparisonRecords> {
        let time = now();
        let (records, has_expired) = self.read(|db, cid| {
            let records = read_comparison_records(db, cid, &self.target.scope(), ui, time)?;
            let has_expired = has_expired_open_jobs_on(db, time)?;
            Ok((records, has_expired))
        })?;
        if has_expired {
            let _ = self.db.expire_stale_jobs(None, None);
        }
        Ok(records)
    }
}

impl Db {
    /// Fetch comparison records for multiple targets within a single SQLite read transaction.
    pub fn comparison_records_batch(
        &self,
        targets: &[&Target],
        ui: bool,
    ) -> Result<Vec<ComparisonRecords>> {
        let time = now();
        let (out, has_expired) = {
            let mut conn = self.conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let mut cid_stmt = tx.prepare_cached(
                "SELECT id FROM comparisons WHERE repo=? AND branch=? AND mode=?",
            )?;
            let mut out = Vec::with_capacity(targets.len());
            for t in targets {
                let cid: i64 = cid_stmt
                    .query_row([t.repo.as_str(), t.branch.as_str(), t.mode.as_str()], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .unwrap_or(0);
                out.push(read_comparison_records(&tx, cid, &t.scope(), ui, time)?);
            }
            drop(cid_stmt);
            let has_expired = has_expired_open_jobs_on(&tx, time)?;
            tx.commit()?;
            (out, has_expired)
        };
        if has_expired {
            let _ = self.expire_stale_jobs(None, None);
        }
        Ok(out)
    }
}

fn read_comparison_records(
    db: &Connection,
    cid: i64,
    scope: &str,
    ui: bool,
    time: u64,
) -> Result<ComparisonRecords> {
    if cid == 0 {
        let launches = if ui {
            super::launches::messages(db, scope, time)?
        } else {
            Default::default()
        };
        return Ok(ComparisonRecords {
            results: HashMap::new(),
            jobs: HashMap::new(),
            failures: HashMap::new(),
            launches,
            findings: Vec::new(),
            usage: Vec::new(),
        });
    }
    let mut query =
        db.prepare_cached("SELECT reviewer,hash,config_hash FROM reviews WHERE comparison_id=?")?;
    let results = query
        .query_map([cid], |r| {
            Ok((
                r.get(0)?,
                ReviewResult {
                    hash: r.get(1)?,
                    config: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let jobs = super::jobs::active_review_jobs_on(db, cid, time)?
        .into_iter()
        .map(|(reviewer, phase, id)| (reviewer, ReviewJob { phase, id }))
        .collect();

    let (failures, launches) = if ui {
        let mut query = db
            .prepare_cached("SELECT reviewer,message FROM review_failures WHERE comparison_id=?")?;
        let failures = query
            .query_map([cid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        (failures, super::launches::messages(db, scope, time)?)
    } else {
        Default::default()
    };
    Ok(ComparisonRecords {
        results,
        jobs,
        failures,
        launches,
        findings: super::records::load(db, cid, None, ui)?,
        usage: read_usage(db, cid, true)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Mode, Target};
    use crate::store::{Db, launches};
    use serde_json::json;

    fn target(branch: &str) -> Target {
        Target {
            repo: "/repo".into(),
            branch: branch.into(),
            mode: Mode::Branch,
            base: "base".into(),
            tree: None,
        }
    }

    #[test]
    fn save_review_rejects_invalid_without_calling_reconcile() -> Result<()> {
        let db = Db::in_memory()?;
        let s1 = db.scoped(&target("main"));
        let s2 = db.scoped(&target("other"));

        let jobs = s1.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        let lease = &jobs[0].1;
        let review =
            json!({"base": "base", "tree": null, "hash": "h1", "config": "c", "sessionId": null});

        let mut called = false;
        let err = s1
            .save_review(lease, "wrong", &review, |_| {
                called = true;
                vec![]
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        assert!(!called);

        let err = s2
            .save_review(lease, "a", &review, |_| {
                called = true;
                vec![]
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        assert!(!called);

        let wrong_token = JobLease {
            lease_token: crate::jobs::LeaseToken::new(),
            ..lease.clone()
        };
        let err = s1
            .save_review(&wrong_token, "a", &review, |_| {
                called = true;
                vec![]
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        assert!(!called);

        s1.write(|conn, cid| {
            conn.execute(
                "UPDATE background_jobs SET lease_expires_at=1 WHERE comparison_id=?",
                [cid],
            )?;
            Ok(())
        })?;
        let err = s1
            .save_review(lease, "a", &review, |_| {
                called = true;
                vec![]
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        assert!(!called);
        Ok(())
    }

    #[test]
    fn comparison_records_ui_false_omits_failures_and_launches() -> Result<()> {
        let db = Db::in_memory()?;
        let t = target("main");
        let store = db.scoped(&t);

        let jobs = store.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        store.fail_review(&jobs[0].1, "failed")?;
        store.write(|conn, _| {
            launches::ticket_on(conn, &t.scope(), "review", now())?;
            Ok(())
        })?;

        let non_ui = store.comparison_records(false)?;
        assert!(non_ui.failures.is_empty());
        assert!(non_ui.launches.is_empty());

        let ui = store.comparison_records(true)?;
        assert_eq!(ui.failures.get("a").map(String::as_str), Some("failed"));
        assert_eq!(
            ui.launches.get("review").map(String::as_str),
            Some("Starting")
        );
        Ok(())
    }
}
