use super::save_profile;
use crate::domain::{Mode, Target, now};
use anyhow::{Result, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use std::path::Path;

const CURRENT_VERSION: i64 = 4;

pub(super) fn version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

fn migrate_to_v4(tx: &Connection) -> Result<()> {
    tx.execute_batch(include_str!("v4.sql"))?;
    let has_review_jobs: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='review_jobs' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    if has_review_jobs {
        struct LegacyReviewJob {
            id: String,
            cid: i64,
            reviewer: String,
            phase: String,
            expires_at: u64,
            repo: String,
            branch: String,
            mode: String,
        }
        let time = now();
        let rows: Vec<LegacyReviewJob> = {
            let mut stmt = tx.prepare(
                "SELECT j.id, j.comparison_id, j.reviewer, j.phase, j.expires_at,
                        c.repo, c.branch, c.mode
                 FROM review_jobs j
                 JOIN comparisons c ON c.id = j.comparison_id",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok(LegacyReviewJob {
                    id: row.get(0)?,
                    cid: row.get(1)?,
                    reviewer: row.get(2)?,
                    phase: row.get(3)?,
                    expires_at: super::get_unsigned(row, 4)?,
                    repo: row.get(5)?,
                    branch: row.get(6)?,
                    mode: row.get(7)?,
                })
            })?;
            mapped.collect::<rusqlite::Result<_>>()?
        };
        let mut insert_job = tx.prepare(
            "INSERT OR IGNORE INTO background_jobs(
                id, kind, scope_key, target_key, comparison_id, state, owns_slot, phase,
                lease_token, queued_at, started_at, updated_at, finished_at, lease_expires_at,
                cancel_requested_at, cancel_confirmed_at, error, log_path, log_label
             ) VALUES(?1, 'review', ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL, ?13, NULL, NULL)",
        )?;
        let mut insert_event = tx.prepare(
            "INSERT INTO background_job_events(job_id, kind, timestamp, phase, message)
             VALUES(?1, ?2, ?3, ?4, ?5)",
        )?;
        const UPGRADE_INTERRUPTED: &str = "Interrupted by schema upgrade to v4; rerun review";
        for row in rows {
            let mode = match row.mode.as_str() {
                "branch" => Mode::Branch,
                "last-commit" => Mode::LastCommit,
                _ => Mode::Uncommitted,
            };
            let scope = Target {
                repo: row.repo,
                branch: row.branch,
                mode,
                base: String::new(),
                tree: None,
            }
            .scope();
            let expired = row.expires_at < time;
            // Dropping review_jobs stops any running v3 worker from checking or saving its lease;
            // retire live v3 rows without slot ownership so a v4 rerun is never stranded.
            let (state, error) = if expired {
                ("timed-out", None)
            } else {
                ("failed", Some(UPGRADE_INTERRUPTED))
            };
            let sql_time = i64::try_from(time)?;
            let inserted = insert_job.execute(params![
                row.id,
                scope,
                row.reviewer,
                row.cid,
                state,
                row.phase,
                row.id,
                sql_time,
                sql_time,
                sql_time,
                sql_time,
                i64::try_from(row.expires_at)?,
                error,
            ])?;
            if inserted == 1 {
                insert_event.execute(params![row.id, state, sql_time, row.phase, error])?;
            }
        }
        tx.execute_batch("DROP TABLE review_jobs;")?;
    }
    Ok(())
}

pub(super) fn initialize(db: &mut Connection, path: &Path) -> Result<()> {
    if version(db)? == CURRENT_VERSION {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let v = version(&tx)?;
    if v == CURRENT_VERSION {
        return Ok(());
    }
    if v == 3 {
        migrate_to_v4(&tx)?;
        tx.commit()?;
        return Ok(());
    }
    if v == 2 {
        tx.execute_batch(include_str!("v3.sql"))?;
        migrate_to_v4(&tx)?;
        tx.commit()?;
        return Ok(());
    }
    if v == 1 {
        tx.execute_batch(include_str!("v2.sql"))?;
        tx.execute_batch(include_str!("v3.sql"))?;
        migrate_to_v4(&tx)?;
        tx.commit()?;
        return Ok(());
    }
    ensure!(v == 0, "Unsupported bb schema version {v}");
    let legacy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='reviews' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    let mut profiles = json!({});
    if legacy {
        // A separate reader sees the last committed state while this transaction excludes writers.
        let saved: Option<String> = tx
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        if let Some(data) = saved {
            profiles = serde_json::from_str(&data)?;
        }
        tx.prepare("SELECT scope,data FROM reviews LIMIT 0")?;
        let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        let source = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        source.backup("main", temp.path(), rusqlite::backup::NO_PROGRESS)?;
        let mut backup = path.as_os_str().to_owned();
        backup.push(".bak");
        temp.persist_noclobber(&backup)
            .map_err(|e| anyhow!("Cannot save backup {}: {e}", Path::new(&backup).display()))?;
        tx.execute_batch("DROP TABLE reviews; DROP TABLE settings;")?;
    }
    tx.execute_batch(include_str!("schema.sql"))?;
    tx.execute_batch(include_str!("v2.sql"))?;
    tx.execute_batch(include_str!("v3.sql"))?;
    migrate_to_v4(&tx)?;
    for role in ["review", "fix"] {
        if profiles[role].is_object() {
            save_profile(&tx, role, &profiles[role])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{JobId, JobKind, JobState, ProgressEventKind};
    use crate::store::Db;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn initialize_fresh_db_sets_user_version_4() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        assert_eq!(version(&conn)?, 4);
        let has_bg: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='background_jobs' AND type='table')",
            [],
            |r| r.get(0),
        )?;
        let has_events: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='background_job_events' AND type='table')",
            [],
            |r| r.get(0),
        )?;
        let has_old: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='review_jobs' AND type='table')",
            [],
            |r| r.get(0),
        )?;
        assert!(has_bg);
        assert!(has_events);
        assert!(!has_old);
        Ok(())
    }

    #[test]
    fn initialize_v1_to_v4_preserves_reviews_findings_and_migrates_review_jobs() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("v1.sqlite");
        let future = now() + 60_000;
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(include_str!("schema.sql"))?;
            conn.execute_batch(&format!(
                "INSERT INTO comparisons(id,repo,branch,mode) VALUES(1,'/r','main','branch');
                 INSERT INTO reviews VALUES(1,'sec','base1',NULL,'hash1','cfg1',NULL,100);
                 INSERT INTO findings VALUES(1,'sec','f1','a.rs',10,'major','bug','Title','[]',NULL,'clear','',1,1,0);
                 INSERT INTO review_jobs VALUES('active-job',1,'sec','Reviewing',{future});
                 INSERT INTO review_jobs VALUES('expired-job',1,'perf','Reviewing',1);"
            ))?;
        }
        let db = Db::open_at(&path)?;
        {
            let conn = db.conn()?;
            assert_eq!(version(&conn)?, 4);
            let title: String = conn.query_row(
                "SELECT title FROM findings WHERE comparison_id=1 AND reviewer='sec' AND id='f1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(title, "Title");
            let has_v2: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='ui_launches' AND type='table')",
                [],
                |r| r.get(0),
            )?;
            assert!(has_v2);
            let has_v3_idx: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='findings_by_comparison' AND type='index')",
                [],
                |r| r.get(0),
            )?;
            assert!(has_v3_idx);
            let has_old: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='review_jobs' AND type='table')",
                [],
                |r| r.get(0),
            )?;
            assert!(!has_old);
        }

        let expected_target = Target {
            repo: "/r".into(),
            branch: "main".into(),
            mode: Mode::Branch,
            base: "base1".into(),
            tree: None,
        };
        let expected_scope = expected_target.scope();
        let active = db
            .get_job(&JobId::from_raw("active-job")?)?
            .expect("in-flight review_job should migrate");
        assert_eq!(active.kind, JobKind::Review);
        assert_eq!(active.scope_key, expected_scope);
        assert_eq!(active.target_key, "sec");
        assert_eq!(active.state, JobState::Failed);
        assert!(!active.owns_slot);
        assert_eq!(active.phase, "Reviewing");
        assert_eq!(active.timestamps.lease_expires_at, future);
        assert!(active.timestamps.finished_at.is_some());
        assert_eq!(
            active.error.as_deref(),
            Some("Interrupted by schema upgrade to v4; rerun review")
        );
        let events = db.job_events(&active.id)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, ProgressEventKind::Failed);

        let expired = db
            .get_job(&JobId::from_raw("expired-job")?)?
            .expect("expired review_job should migrate as timed-out");
        assert_eq!(expired.state, JobState::TimedOut);
        assert!(!expired.owns_slot);
        assert_eq!(expired.timestamps.lease_expires_at, 1);
        assert!(expired.timestamps.finished_at.is_some());
        let exp_events = db.job_events(&expired.id)?;
        assert_eq!(exp_events.len(), 1);
        assert_eq!(exp_events[0].kind, ProgressEventKind::TimedOut);

        // Retired legacy slot never blocks a v4 replacement review.
        let replacement = db.scoped(&expected_target).reserve_reviews(
            &[("sec".into(), "cfg1".into())],
            "hash1",
            true,
            "b-new",
            60_000,
        )?;
        assert_eq!(replacement.len(), 1);
        Ok(())
    }

    #[test]
    fn initialize_v3_to_v4_preserves_findings_and_retires_legacy_review_jobs() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("v3.sqlite");
        let future = now() + 90_000;
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(include_str!("schema.sql"))?;
            conn.execute_batch(include_str!("v2.sql"))?;
            conn.execute_batch(include_str!("v3.sql"))?;
            conn.execute_batch(&format!(
                "INSERT INTO comparisons(id,repo,branch,mode) VALUES(1,'/r','feat','branch');
                 INSERT INTO reviews VALUES(1,'bugs','base1',NULL,'hash1','cfg1',NULL,100);
                 INSERT INTO findings VALUES(1,'bugs','f1','src/a.rs',5,'major','bug','Saved','[]',NULL,'queued','',1,1,0);
                 INSERT INTO review_jobs VALUES('live-v3',1,'bugs','Reviewing',{future});
                 INSERT INTO review_jobs VALUES('old-v3',1,'sec','Warming up',1);"
            ))?;
            assert_eq!(version(&conn)?, 3);
        }

        let db = Db::open_at(&path)?;
        {
            let conn = db.conn()?;
            assert_eq!(version(&conn)?, 4);
            let title: String = conn.query_row(
                "SELECT title FROM findings WHERE comparison_id=1 AND reviewer='bugs' AND id='f1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(title, "Saved");
            let has_old: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='review_jobs' AND type='table')",
                [],
                |r| r.get(0),
            )?;
            assert!(!has_old);
        }

        let live = db.get_job(&JobId::from_raw("live-v3")?)?.unwrap();
        assert_eq!(live.state, JobState::Failed);
        assert!(!live.owns_slot);
        assert_eq!(live.timestamps.lease_expires_at, future);
        let live_events = db.job_events(&live.id)?;
        assert_eq!(live_events.len(), 1);
        assert_eq!(live_events[0].kind, ProgressEventKind::Failed);
        assert_eq!(
            live_events[0].message.as_deref(),
            Some("Interrupted by schema upgrade to v4; rerun review")
        );

        let old = db.get_job(&JobId::from_raw("old-v3")?)?.unwrap();
        assert_eq!(old.state, JobState::TimedOut);
        assert!(!old.owns_slot);
        assert_eq!(old.timestamps.lease_expires_at, 1);
        let old_events = db.job_events(&old.id)?;
        assert_eq!(old_events.len(), 1);
        assert_eq!(old_events[0].kind, ProgressEventKind::TimedOut);
        assert_eq!(old_events[0].message, None);

        let target = Target {
            repo: "/r".into(),
            branch: "feat".into(),
            mode: Mode::Branch,
            base: "base1".into(),
            tree: None,
        };
        let replacement = db.scoped(&target).reserve_reviews(
            &[("bugs".into(), "cfg1".into())],
            "hash1",
            true,
            "b2",
            60_000,
        )?;
        assert_eq!(replacement.len(), 1);
        Ok(())
    }

    #[test]
    fn initialize_legacy_migration_preserves_partial_profile_and_creates_bak() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("legacy.sqlite");
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(
                "CREATE TABLE reviews(scope TEXT PRIMARY KEY, data TEXT);
                 CREATE TABLE settings(id INTEGER PRIMARY KEY, data TEXT);
                 INSERT INTO reviews VALUES('s1', '{}');
                 INSERT INTO settings VALUES(1, '{\"review\":{\"runner\":\"codex\",\"model\":\"o3\"}}');",
            )?;
        }
        let db = Db::open_at(&path)?;
        assert_eq!(version(&*db.conn()?)?, 4);
        let profiles = db.profiles()?;
        assert_eq!(
            profiles["review"],
            json!({"runner": "codex", "model": "o3", "effort": ""})
        );
        assert!(profiles["fix"].is_null());
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        assert!(Path::new(&bak).is_file());
        Ok(())
    }

    #[test]
    fn initialize_legacy_migration_without_settings_row_succeeds() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("legacy-empty-settings.sqlite");
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(
                "CREATE TABLE reviews(scope TEXT PRIMARY KEY, data TEXT);
                 CREATE TABLE settings(id INTEGER PRIMARY KEY, data TEXT);",
            )?;
        }
        let db = Db::open_at(&path)?;
        assert_eq!(version(&*db.conn()?)?, 4);
        assert_eq!(db.profiles()?, json!({}));
        Ok(())
    }

    #[test]
    fn initialize_legacy_conflicting_bak_leaves_db_and_bak_intact() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("conflict.sqlite");
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(
                "CREATE TABLE reviews(scope TEXT PRIMARY KEY, data TEXT);
                 CREATE TABLE settings(id INTEGER PRIMARY KEY, data TEXT);
                 INSERT INTO reviews VALUES('s1', 'orig');",
            )?;
        }
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        let bak_path = PathBuf::from(bak);
        fs::write(&bak_path, b"existing backup")?;

        let err = Db::open_at(&path)
            .err()
            .expect("should fail on existing .bak");
        assert!(err.to_string().contains("Cannot save backup"), "got: {err}");
        assert_eq!(fs::read(&bak_path)?, b"existing backup");
        let conn = Connection::open(&path)?;
        assert_eq!(version(&conn)?, 0);
        let data: String =
            conn.query_row("SELECT data FROM reviews WHERE scope='s1'", [], |r| {
                r.get(0)
            })?;
        assert_eq!(data, "orig");
        Ok(())
    }

    #[test]
    fn initialize_unsupported_user_version_5_errors() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("v5.sqlite");
        {
            let conn = Connection::open(&path)?;
            conn.pragma_update(None, "user_version", 5)?;
        }
        let err = Db::open_at(&path).err().expect("should reject v5");
        assert_eq!(err.to_string(), "Unsupported bb schema version 5");
        Ok(())
    }

    #[test]
    fn initialize_unrecognized_legacy_reviews_schema_fails_before_creating_bak() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("bad-legacy.sqlite");
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(
                "CREATE TABLE reviews(id INTEGER PRIMARY KEY);
                 CREATE TABLE settings(id INTEGER PRIMARY KEY, data TEXT);",
            )?;
        }
        let err = Db::open_at(&path)
            .err()
            .expect("should reject unrecognized schema");
        assert!(err.to_string().contains("no such column"), "got: {err}");
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        assert!(!Path::new(&bak).exists());
        Ok(())
    }
}
