use super::{Db, jobs::has_expired_open_jobs_on};
use crate::domain::{Mode, now};
use anyhow::Result;
use clap::ValueEnum;
use rusqlite::params;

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
        let branch = branch.filter(|name| !name.is_empty());
        let time = now();
        let (summary, has_expired) = {
            let conn = self.conn()?;
            let summary = Self::review_summary_on(&conn, path, branch, time)?;
            let has_expired = has_expired_open_jobs_on(&conn, time)?;
            (summary, has_expired)
        };
        if has_expired {
            let _ = self.expire_stale_jobs(None, None);
        }
        Ok(summary)
    }

    /// Fetch review summaries for multiple worktrees in a single DB lock & read transaction.
    pub fn review_summaries(
        &self,
        worktrees: &[(String, Option<String>)],
    ) -> Result<std::collections::HashMap<String, ReviewSummary>> {
        let time = now();
        let (out, has_expired) = {
            let mut conn = self.conn()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
            let mut out = std::collections::HashMap::with_capacity(worktrees.len());
            for (path, branch) in worktrees {
                let branch = branch.as_deref().filter(|name| !name.is_empty());
                out.insert(
                    path.clone(),
                    Self::review_summary_on(&tx, path, branch, time)?,
                );
            }
            let has_expired = has_expired_open_jobs_on(&tx, time)?;
            tx.commit()?;
            (out, has_expired)
        };
        if has_expired {
            let _ = self.expire_stale_jobs(None, None);
        }
        Ok(out)
    }

    fn review_summary_on(
        conn: &rusqlite::Connection,
        path: &str,
        branch: Option<&str>,
        time: u64,
    ) -> Result<ReviewSummary> {
        let mut stmt = conn.prepare_cached(
            "WITH selected AS MATERIALIZED (
                SELECT id FROM comparisons WHERE repo = ?1 AND (?2 IS NULL OR branch = ?2)
             )
             SELECT
                coalesce(f.open_count, 0),
                coalesce(f.queued_count, 0),
                coalesce(f.fixing_count, 0),
                coalesce(f.critical_count, 0),
                (SELECT COUNT(*) FROM background_jobs
                 WHERE comparison_id IN selected
                   AND kind = 'review'
                   AND owns_slot = 1
                   AND state IN ('queued', 'running')
                   AND cancel_requested_at IS NULL
                   AND lease_expires_at >= ?3),
                (SELECT COUNT(*) FROM review_failures WHERE comparison_id IN selected),
                (SELECT COUNT(*) FROM reviews WHERE comparison_id IN selected),
                (SELECT COUNT(*) FROM fix_claims WHERE comparison_id IN selected AND expires_at >= ?3),
                (SELECT MAX(reviewed_at) FROM reviews WHERE comparison_id IN selected),
                (SELECT MAX(started_at) FROM usage WHERE comparison_id IN selected),
                (SELECT runner FROM usage WHERE comparison_id IN selected ORDER BY started_at DESC, id DESC LIMIT 1),
                (SELECT phase FROM background_jobs
                 WHERE comparison_id IN selected
                   AND kind = 'review'
                   AND owns_slot = 1
                   AND state IN ('queued', 'running')
                   AND cancel_requested_at IS NULL
                   AND lease_expires_at >= ?3
                 ORDER BY lease_expires_at DESC, id DESC LIMIT 1)
             FROM (
                SELECT
                    SUM(mark IN ('clear', 'queued', 'fixing')) AS open_count,
                    SUM(mark = 'queued') AS queued_count,
                    SUM(mark = 'fixing') AS fixing_count,
                    SUM(mark IN ('clear', 'queued', 'fixing') AND severity = 'critical') AS critical_count
                FROM findings WHERE comparison_id IN selected
             ) f",
        )?;
        let mut summary = stmt.query_row(params![path, branch, i64::try_from(time)?], |row| {
            let latest_reviewed_at = row
                .get::<_, Option<i64>>(8)?
                .and_then(|v| u64::try_from(v).ok());
            let latest_usage_at = row
                .get::<_, Option<i64>>(9)?
                .and_then(|v| u64::try_from(v).ok());
            Ok(ReviewSummary {
                open_findings: super::get_unsigned(row, 0)?,
                queued_findings: super::get_unsigned(row, 1)?,
                fixing_findings: super::get_unsigned(row, 2)?,
                critical_findings: super::get_unsigned(row, 3)?,
                running_jobs: super::get_unsigned(row, 4)?,
                failed_jobs: super::get_unsigned(row, 5)?,
                completed_reviews: super::get_unsigned(row, 6)?,
                active_fixes: super::get_unsigned(row, 7)?,
                latest_activity_at: latest_reviewed_at.max(latest_usage_at),
                latest_runner: row.get(10)?,
                active_phase: row.get(11)?,
                reviewed_records: Vec::new(),
            })
        })?;
        if summary.completed_reviews > 0 {
            let mut rec_stmt = conn.prepare_cached(
                "SELECT c.mode, r.reviewer, r.base, r.tree, r.hash, r.config_hash
                 FROM reviews r
                 JOIN comparisons c ON c.id = r.comparison_id
                 WHERE c.repo = ?1 AND (?2 IS NULL OR c.branch = ?2)
                 ORDER BY c.mode, r.reviewer",
            )?;
            let rows = rec_stmt.query_map(params![path, branch], |row| {
                let mode_str: String = row.get(0)?;
                let reviewer: String = row.get(1)?;
                let base: String = row.get(2)?;
                let tree: Option<String> = row.get(3)?;
                let hash: String = row.get(4)?;
                let config_hash: String = row.get(5)?;
                Ok((mode_str, reviewer, base, tree, hash, config_hash))
            })?;
            for row in rows {
                let (mode_str, reviewer, base, tree, hash, config_hash) = row?;
                if let Ok(mode) = Mode::from_str(&mode_str, false) {
                    summary.reviewed_records.push(ReviewedRecord {
                        mode,
                        reviewer,
                        base,
                        tree,
                        hash,
                        config_hash,
                    });
                }
            }
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_work_is_scoped_by_checkout_and_branch_and_excludes_expired_jobs() -> Result<()> {
        let db = Db::in_memory()?;
        db.conn()?.execute_batch(
            "INSERT INTO comparisons(id,repo,branch,mode) VALUES
                (1,'/a','main','branch'),(2,'/a','topic','uncommitted'),(3,'/b','main','branch');
             INSERT INTO background_jobs(
                id,kind,scope_key,target_key,comparison_id,state,owns_slot,phase,
                lease_token,queued_at,started_at,updated_at,finished_at,lease_expires_at
             ) VALUES
                ('expired','review','s1','one',1,'running',1,'Reviewing','l1',1,1,1,NULL,1),
                ('active','review','s2','two',2,'running',1,'Reviewing','l2',1,1,1,NULL,9223372036854775807),
                ('elsewhere','review','s3','one',3,'running',1,'Reviewing','l3',1,1,1,NULL,9223372036854775807),
                ('check-only','check','/a','lint',NULL,'running',1,'Running','l4',1,1,1,NULL,9223372036854775807);
             INSERT INTO fix_claims VALUES ('fix',2,9223372036854775807);",
        )?;
        assert!(!db.review_summary("/a", Some("main"))?.has_active_work());
        let topic = db.review_summary("/a", Some("topic"))?;
        assert_eq!((topic.running_jobs, topic.active_fixes), (1, 1));
        assert_eq!(db.review_summary("/a", None)?, topic);
        Ok(())
    }

    #[test]
    fn summary_counts_all_fields_aggregates_modes_normalizes_empty_branch_and_orders_phases()
    -> Result<()> {
        let db = Db::in_memory()?;
        db.conn()?.execute_batch(
            "INSERT INTO comparisons(id,repo,branch,mode) VALUES
                (1,'/r','feat','branch'),
                (2,'/r','feat','uncommitted'),
                (3,'/r','main','branch'),
                (4,'/r','review-newer','branch'),
                (5,'/r','review-only','last-commit');
             INSERT INTO reviews VALUES
                (1,'a','b1',NULL,'h1','cfg1',NULL,1000),
                (2,'a','b2',NULL,'h2','cfg2',NULL,2500),
                (3,'a','b3',NULL,'h3','cfg3',NULL,5000),
                (4,'a','b4',NULL,'h4','cfg4',NULL,9000),
                (5,'a','b5','t5','h5','cfg5',NULL,7000);
             INSERT INTO findings VALUES
                (1,'a','f1',NULL,NULL,'critical','bug','t','[]',NULL,'clear','',1,1,0),
                (1,'a','f2',NULL,NULL,'major','bug','t','[]',NULL,'queued','',1,1,0),
                (2,'a','f3',NULL,NULL,'major','bug','t','[]',NULL,'fixing','',1,1,0),
                (2,'a','f4',NULL,NULL,'critical','bug','t','[]',NULL,'fixed','',1,1,0),
                (2,'a','f5',NULL,NULL,'critical','bug','t','[]',NULL,'dismissed','',1,1,0),
                (3,'a','f6',NULL,NULL,'major','bug','t','[]',NULL,'queued','',1,1,0);
             INSERT INTO background_jobs(
                id,kind,scope_key,target_key,comparison_id,state,owns_slot,phase,
                lease_token,queued_at,started_at,updated_at,finished_at,lease_expires_at
             ) VALUES
                ('j1','review','s1','a',1,'running',1,'EarlyPhase','l1',1,1,1,NULL,9223372036854775800),
                ('j3','review','s1','b',1,'running',1,'LaterPhase','l3',1,1,1,NULL,9223372036854775807),
                ('j2','review','s2','a',2,'running',1,'ExpiredPhase','l2',1,1,1,NULL,1),
                ('j4','review','s1','c',1,'cancelled',0,'CancelledPhase','l4',1,1,1,2,9223372036854775807);
             INSERT INTO review_failures VALUES
                (1,'b','j0','err');
             INSERT INTO fix_claims VALUES
                ('fc1',1,9223372036854775807),
                ('fc2',2,1);
             INSERT INTO usage(comparison_id,batch_id,started_at,name,runner,model,strategy,time) VALUES
                (1,'b1',2000,'a','claude',NULL,'full',10),
                (2,'b2',3000,'a','codex',NULL,'full',12),
                (4,'b4',4000,'a','codex',NULL,'full',10);",
        )?;

        let feat = db.review_summary("/r", Some("feat"))?;
        assert_eq!(
            feat,
            ReviewSummary {
                open_findings: 3,
                queued_findings: 1,
                fixing_findings: 1,
                critical_findings: 1,
                running_jobs: 2,
                failed_jobs: 1,
                completed_reviews: 2,
                active_fixes: 1,
                latest_activity_at: Some(3000),
                latest_runner: Some("codex".into()),
                active_phase: Some("LaterPhase".into()),
                reviewed_records: vec![
                    ReviewedRecord {
                        mode: Mode::Branch,
                        reviewer: "a".into(),
                        base: "b1".into(),
                        tree: None,
                        hash: "h1".into(),
                        config_hash: "cfg1".into(),
                    },
                    ReviewedRecord {
                        mode: Mode::Uncommitted,
                        reviewer: "a".into(),
                        base: "b2".into(),
                        tree: None,
                        hash: "h2".into(),
                        config_hash: "cfg2".into(),
                    },
                ],
            }
        );

        // Review newer than usage uses the review timestamp.
        let newer = db.review_summary("/r", Some("review-newer"))?;
        assert_eq!(newer.latest_activity_at, Some(9000));

        // Review with no usage rows still reports latest_activity_at from the review.
        let only = db.review_summary("/r", Some("review-only"))?;
        assert_eq!(only.latest_activity_at, Some(7000));
        assert_eq!(
            only.reviewed_records,
            vec![ReviewedRecord {
                mode: Mode::LastCommit,
                reviewer: "a".into(),
                base: "b5".into(),
                tree: Some("t5".into()),
                hash: "h5".into(),
                config_hash: "cfg5".into(),
            }]
        );

        // Detached HEAD ("HEAD") does not leak named-branch records for the same path.
        let detached = db.review_summary("/r", Some("HEAD"))?;
        assert_eq!(detached.completed_reviews, 0);
        assert_eq!(detached.open_findings, 0);
        assert!(detached.reviewed_records.is_empty());

        // Empty branch string normalizes to None (all branches in repo)
        let all = db.review_summary("/r", Some(""))?;
        assert_eq!(all, db.review_summary("/r", None)?);
        assert_eq!(all.open_findings, 4);
        assert_eq!(all.queued_findings, 2);
        assert_eq!(all.completed_reviews, 5);

        assert!(
            ReviewSummary {
                running_jobs: 1,
                ..Default::default()
            }
            .has_active_work()
        );
        assert!(
            ReviewSummary {
                active_fixes: 1,
                ..Default::default()
            }
            .has_active_work()
        );
        assert!(!ReviewSummary::default().has_active_work());
        Ok(())
    }
}
