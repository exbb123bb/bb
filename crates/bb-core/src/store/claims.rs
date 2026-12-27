use super::Store;
use crate::domain::now;
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::HashSet;

pub(crate) fn require_available(conn: &Connection, comparison: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM fix_claims WHERE comparison_id = ?1 AND expires_at <= ?2",
        params![comparison, i64::try_from(now())?],
    )?;
    let active = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fix_claims WHERE comparison_id = ?)",
        [comparison],
        |row| row.get::<_, bool>(0),
    )?;
    ensure!(!active, "Feedback is already being sent or fixed");
    Ok(())
}

pub(crate) fn insert(
    conn: &Connection,
    comparison: i64,
    id: &str,
    until: u64,
    items: &[Value],
) -> Result<()> {
    conn.execute(
        "INSERT INTO fix_claims (id, comparison_id, expires_at) VALUES (?1, ?2, ?3)",
        params![id, comparison, i64::try_from(until)?],
    )?;
    let mut add = conn.prepare(
        "INSERT INTO fix_items (claim_id, reviewer, finding_id, content_version, decision_version)
         SELECT ?1, reviewer, id, content_version, decision_version
         FROM findings WHERE comparison_id = ?2 AND reviewer = ?3 AND id = ?4",
    )?;
    for item in items {
        let reviewer = item["reviewer"].as_str().unwrap_or_default();
        let finding = item["id"].as_str().unwrap_or_default();
        ensure!(
            add.execute(params![id, comparison, reviewer, finding])? == 1,
            "Feedback changed. Refresh and retry."
        );
    }
    Ok(())
}

pub(crate) fn renew(store: &Store, id: &str, lease: u64) -> Result<()> {
    store.write(|conn, comparison| {
        let time = now();
        let updated = conn.execute(
            "UPDATE fix_claims SET expires_at = ?1
             WHERE id = ?2 AND comparison_id = ?3 AND expires_at > ?4",
            params![
                i64::try_from(time + lease)?,
                id,
                comparison,
                i64::try_from(time)?
            ],
        )?;
        ensure!(updated == 1, "Fix claim expired");
        Ok(())
    })
}

pub(crate) fn complete(
    store: &Store,
    id: &str,
    mark: Option<&str>,
    done: &HashSet<String>,
) -> Result<()> {
    store.write(|conn, comparison| {
        let active = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM fix_claims
             WHERE id = ?1 AND comparison_id = ?2 AND expires_at > ?3)",
            params![id, comparison, i64::try_from(now())?],
            |row| row.get::<_, bool>(0),
        )?;
        ensure!(active, "Fix claim expired");

        if mark.is_some() || !done.is_empty() {
            let mut select =
                conn.prepare("SELECT reviewer, finding_id FROM fix_items WHERE claim_id = ?")?;
            let items = select.query_map([id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut update = conn.prepare(
                "UPDATE findings
                 SET mark = ?1, revision = revision + 1, decision_version = decision_version + 1
                 WHERE comparison_id = ?2 AND reviewer = ?3 AND id = ?4 AND mark <> ?1
                   AND EXISTS (SELECT 1 FROM fix_items
                     WHERE claim_id = ?5 AND reviewer = ?3 AND finding_id = ?4
                       AND content_version = findings.content_version
                       AND decision_version = findings.decision_version)",
            )?;
            for item in items {
                let (reviewer, finding) = item?;
                let outcome = if done.contains(&format!("{reviewer}/{finding}")) {
                    Some("fixed")
                } else {
                    mark
                };
                if let Some(outcome) = outcome {
                    update.execute(params![outcome, comparison, reviewer, finding, id])?;
                }
            }
        }
        conn.execute("DELETE FROM fix_claims WHERE id = ?", [id])?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Mode, Target};
    use crate::store::Db;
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

    fn seed_finding(store: &Store, reviewer: &str, id: &str, mark: &str) -> Result<()> {
        store.write(|conn, cid| {
            conn.execute(
                "INSERT OR IGNORE INTO reviews VALUES(?1,?2,'base',NULL,'h1','c1',NULL,100)",
                params![cid, reviewer],
            )?;
            conn.execute(
                "INSERT INTO findings VALUES(?1,?2,?3,'a.rs',1,'major','bug','T','[]',NULL,?4,'',10,10,0)",
                params![cid, reviewer, id, mark],
            )?;
            Ok(())
        })
    }

    #[test]
    fn renew_extends_active_claim_and_rejects_expired_unknown_or_other_comparison() -> Result<()> {
        let db = Db::in_memory()?;
        let s1 = db.scoped(&target("main"));
        let s2 = db.scoped(&target("other"));
        seed_finding(&s1, "sec", "f1", "queued")?;

        let future = now() + 60_000;
        s1.write(|conn, cid| {
            insert(
                conn,
                cid,
                "claim-1",
                future,
                &[json!({"reviewer": "sec", "id": "f1"})],
            )
        })?;

        renew(&s1, "claim-1", 120_000)?;
        let expires: u64 = s1.read(|conn, _| {
            Ok(conn.query_row(
                "SELECT expires_at FROM fix_claims WHERE id='claim-1'",
                [],
                |r| super::super::get_unsigned(r, 0),
            )?)
        })?;
        assert!(expires > future);

        for (store, id) in [(&s1, "unknown"), (&s2, "claim-1")] {
            let err = renew(store, id, 60_000).expect_err("should reject");
            assert_eq!(err.to_string(), "Fix claim expired");
        }

        s1.write(|conn, _| {
            conn.execute(
                "UPDATE fix_claims SET expires_at = 1 WHERE id='claim-1'",
                [],
            )?;
            Ok(())
        })?;
        let err = renew(&s1, "claim-1", 60_000).expect_err("expired claim should fail");
        assert_eq!(err.to_string(), "Fix claim expired");
        Ok(())
    }

    #[test]
    fn complete_rejects_expired_unknown_and_other_comparison_claims() -> Result<()> {
        let db = Db::in_memory()?;
        let s1 = db.scoped(&target("main"));
        let s2 = db.scoped(&target("other"));
        seed_finding(&s1, "sec", "f1", "queued")?;
        s1.write(|conn, cid| {
            insert(
                conn,
                cid,
                "c1",
                now() + 60_000,
                &[json!({"reviewer": "sec", "id": "f1"})],
            )
        })?;

        let empty = HashSet::new();
        assert_eq!(
            complete(&s1, "unknown", Some("fixed"), &empty)
                .unwrap_err()
                .to_string(),
            "Fix claim expired"
        );
        assert_eq!(
            complete(&s2, "c1", Some("fixed"), &empty)
                .unwrap_err()
                .to_string(),
            "Fix claim expired"
        );

        s1.write(|conn, _| {
            conn.execute("UPDATE fix_claims SET expires_at = 1 WHERE id='c1'", [])?;
            Ok(())
        })?;
        assert_eq!(
            complete(&s1, "c1", Some("fixed"), &empty)
                .unwrap_err()
                .to_string(),
            "Fix claim expired"
        );
        Ok(())
    }

    #[test]
    fn complete_respects_content_and_decision_versions_note_edits_and_idempotent_mark() -> Result<()>
    {
        let db = Db::in_memory()?;
        let store = db.scoped(&target("main"));
        seed_finding(&store, "sec", "f_content", "queued")?;
        seed_finding(&store, "sec", "f_decision", "queued")?;
        seed_finding(&store, "sec", "f_note", "queued")?;
        seed_finding(&store, "sec", "f_same", "fixed")?;

        store.write(|conn, cid| {
            insert(
                conn,
                cid,
                "claim",
                now() + 60_000,
                &[
                    json!({"reviewer": "sec", "id": "f_content"}),
                    json!({"reviewer": "sec", "id": "f_decision"}),
                    json!({"reviewer": "sec", "id": "f_note"}),
                    json!({"reviewer": "sec", "id": "f_same"}),
                ],
            )?;
            // Mid-fix re-review bumps content_version on f_content
            conn.execute(
                "UPDATE findings SET content_version = content_version + 1 WHERE id='f_content'",
                [],
            )?;
            // Concurrent mark change bumps decision_version on f_decision
            conn.execute(
                "UPDATE findings SET decision_version = decision_version + 1 WHERE id='f_decision'",
                [],
            )?;
            // Note-only edit bumps revision but not content_version or decision_version
            conn.execute(
                "UPDATE findings SET note = 'edited', revision = revision + 1 WHERE id='f_note'",
                [],
            )?;
            Ok(())
        })?;

        let done: HashSet<String> = [
            "sec/f_content".into(),
            "sec/f_decision".into(),
            "sec/f_note".into(),
            "sec/f_same".into(),
        ]
        .into_iter()
        .collect();
        complete(&store, "claim", None, &done)?;

        store.read(|conn, cid| {
            let get = |id: &str| -> Result<(String, i64, i64)> {
                Ok(conn.query_row(
                    "SELECT mark, revision, decision_version FROM findings WHERE comparison_id=? AND id=?",
                    params![cid, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            };
            assert_eq!(get("f_content")?.0, "queued");
            assert_eq!(get("f_decision")?.0, "queued");
            assert_eq!(get("f_note")?, ("fixed".into(), 12, 1));
            // outcome == existing mark ('fixed'): no revision or decision_version bump
            assert_eq!(get("f_same")?, ("fixed".into(), 10, 0));
            let remaining: i64 =
                conn.query_row("SELECT COUNT(*) FROM fix_claims", [], |r| r.get(0))?;
            assert_eq!(remaining, 0);
            Ok(())
        })
    }

    #[test]
    fn require_available_and_insert_purge_expired_block_active_isolate_and_reject_missing()
    -> Result<()> {
        let db = Db::in_memory()?;
        let s1 = db.scoped(&target("main"));
        let s2 = db.scoped(&target("other"));
        seed_finding(&s1, "sec", "f1", "queued")?;

        // Missing finding rejected
        let err = s1
            .write(|conn, cid| {
                insert(
                    conn,
                    cid,
                    "c-miss",
                    now() + 60_000,
                    &[json!({"reviewer": "sec", "id": "missing"})],
                )
            })
            .expect_err("missing finding should fail");
        assert_eq!(err.to_string(), "Feedback changed. Refresh and retry.");

        // Expired claim is purged by require_available
        s1.write(|conn, cid| {
            insert(
                conn,
                cid,
                "c-exp",
                1,
                &[json!({"reviewer": "sec", "id": "f1"})],
            )?;
            require_available(conn, cid)?;
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM fix_claims WHERE id='c-exp'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 0);
            Ok(())
        })?;

        // Active claim blocks s1, does not block s2
        s1.write(|conn, cid| {
            insert(
                conn,
                cid,
                "c-act",
                now() + 60_000,
                &[json!({"reviewer": "sec", "id": "f1"})],
            )
        })?;
        let err = s1
            .write(require_available)
            .expect_err("active claim should block");
        assert_eq!(err.to_string(), "Feedback is already being sent or fixed");
        s2.write(require_available)?;
        Ok(())
    }
}
