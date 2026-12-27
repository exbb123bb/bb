use super::Store;
use crate::domain::{Mark, now};
use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub fn replace_findings(db: &Connection, cid: i64, name: &str, items: &[Value]) -> Result<()> {
    db.execute(
        "DELETE FROM findings WHERE comparison_id=? AND reviewer=?",
        params![cid, name],
    )?;
    let mut add=db.prepare_cached(
        "INSERT INTO findings(comparison_id,reviewer,id,file,line,severity,kind,title,sections,suggestion,mark,note,revision,content_version)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?13,?13)")?;
    for item in items {
        // Reusing an ID on rerun must invalidate any outstanding display token and claim.
        let version = (uuid::Uuid::new_v4().as_u128() >> 80) as i64;
        add.execute(params![
            cid,
            name,
            item["id"].as_str(),
            item["file"].as_str(),
            item["line"].as_i64(),
            item["severity"].as_str(),
            item["kind"].as_str(),
            item["title"].as_str(),
            item["sections"],
            item["suggestion"].as_str(),
            item["mark"].as_str(),
            item["note"].as_str(),
            version.max(1)
        ])?;
    }
    Ok(())
}

pub fn result(db: &Connection, cid: i64, name: &str) -> Result<Value> {
    let mut stmt=db.prepare_cached("SELECT base,tree,hash,config_hash,session_id,reviewed_at FROM reviews WHERE comparison_id=? AND reviewer=?")?;
    let Some(mut review) = stmt
        .query_row(params![cid, name], |row| {
            Ok(json!({
                "base":row.get::<_,String>(0)?, "tree":row.get::<_,Option<String>>(1)?,
                "hash":row.get::<_,String>(2)?, "config":row.get::<_,String>(3)?,
                "sessionId":row.get::<_,Option<String>>(4)?, "reviewedAt":row.get::<_,i64>(5)?
            }))
        })
        .optional()?
    else {
        return Ok(Value::Null);
    };
    review["items"] = serde_json::to_value(load(db, cid, Some(name), false)?)?;
    Ok(review)
}

pub fn ui_findings(db: &Connection, cid: i64) -> Result<Vec<Value>> {
    load(db, cid, None, true)?
        .into_iter()
        .map(|item| Ok(serde_json::to_value(item)?))
        .collect()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub reviewer: String,
    id: String,
    key: String,
    pub file: Option<String>,
    line: Option<i64>,
    severity: String,
    kind: String,
    title: String,
    sections: Value,
    suggestion: Option<String>,
    pub mark: String,
    note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable: Option<bool>,
}

impl Finding {
    pub fn annotate(&mut self, hash: &str, unavailable: &HashSet<String>) {
        self.stale = Some(self.result_hash.take().as_deref() != Some(hash));
        self.unavailable = self
            .file
            .as_ref()
            .is_some_and(|p| unavailable.contains(p))
            .then_some(true);
    }
}

pub(super) fn load(
    db: &Connection,
    cid: i64,
    reviewer: Option<&str>,
    ui: bool,
) -> Result<Vec<Finding>> {
    let filter = if reviewer.is_some() {
        "AND f.reviewer=?3"
    } else {
        ""
    };
    let mut stmt=db.prepare_cached(&format!(
        "SELECT f.reviewer,f.id,f.file,f.line,f.severity,f.kind,f.title,f.sections,f.suggestion,f.mark,f.note,
                f.revision,r.hash,i.finding_id IS NOT NULL,f.content_version
         FROM findings f JOIN reviews r USING(comparison_id,reviewer)
         LEFT JOIN fix_claims c ON c.comparison_id=f.comparison_id AND c.expires_at>?2
         LEFT JOIN fix_items i ON i.claim_id=c.id AND i.reviewer=f.reviewer AND i.finding_id=f.id
           AND i.content_version=f.content_version AND i.decision_version=f.decision_version
         WHERE f.comparison_id=?1 {filter} ORDER BY f.rowid"))?;
    let time = now();
    let mut rows = if let Some(name) = reviewer {
        stmt.query(params![cid, i64::try_from(time)?, name])?
    } else {
        stmt.query(params![cid, i64::try_from(time)?])?
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let id: String = row.get(1)?;
        let comparison = reviewer.is_none();
        out.push(Finding {
            key: format!("{name}/{id}"),
            reviewer: name,
            id,
            file: row.get(2)?,
            line: row.get(3)?,
            severity: row.get(4)?,
            kind: row.get(5)?,
            title: row.get(6)?,
            sections: row.get(7)?,
            suggestion: row.get(8)?,
            mark: if comparison && row.get::<_, bool>(13)? {
                "fixing".into()
            } else {
                row.get(9)?
            },
            note: row.get(10)?,
            revision: if comparison {
                Some(format!("{:012x}", row.get::<_, i64>(11)?))
            } else {
                None
            },
            result_hash: if comparison { Some(row.get(12)?) } else { None },
            content: if comparison && ui {
                Some(row.get(14)?)
            } else {
                None
            },
            stale: None,
            unavailable: None,
        });
    }
    Ok(out)
}

impl Store {
    pub fn finding_paths(&self) -> Result<Vec<String>> {
        self.read(|db, cid| {
            let mut query = db.prepare(
                "SELECT DISTINCT file FROM findings WHERE comparison_id=? AND file IS NOT NULL",
            )?;
            Ok(query
                .query_map([cid], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
    }

    pub fn update_findings(
        &self,
        ids: &[String],
        mark: Option<Mark>,
        note: Option<&str>,
        if_clear: bool,
        expected: &[Value],
    ) -> Result<Value> {
        let mark = json!(mark);
        self.write(|db, cid| {
            verify_expected(db, cid, expected, note.is_some())?;
            let mut stmt = db.prepare(
                "UPDATE findings SET
                    mark=CASE WHEN ?1 IS NOT NULL AND (NOT ?2 OR mark='clear') THEN ?1 ELSE mark END,
                    decision_version=decision_version + (?1 IS NOT NULL AND (NOT ?2 OR mark='clear')),
                    note=coalesce(?3,note),
                    revision=revision + ((?1 IS NOT NULL AND (NOT ?2 OR mark='clear')) OR (?3 IS NOT NULL AND ?3<>note))
                 WHERE comparison_id=?4 AND reviewer=?5 AND id=?6 RETURNING mark,note",
            )?;
            let mut updated = Vec::with_capacity(ids.len());
            for key in ids {
                let (reviewer, id) = key
                    .split_once('/')
                    .ok_or_else(|| anyhow!("Unknown finding"))?;
                let row = stmt.query_row(params![mark.as_str(), if_clear, note, cid, reviewer, id], |row| {
                    let mark: String = row.get(0)?;
                    let note: String = row.get(1)?;
                    Ok(json!({"key":key,"mark":mark,"note":note}))
                }).optional()?.ok_or_else(|| anyhow!("Unknown finding"))?;
                updated.push(row);
            }
            if !expected.is_empty() {
                return Ok(Value::Array(ui_findings(db, cid)?));
            }
            Ok(if updated.len() == 1 { updated.remove(0) } else { Value::Array(updated) })
        })
    }

    pub fn delete_findings(&self, ids: &[String], expected: &[Value]) -> Result<Value> {
        self.write(|db, cid| {
            verify_expected(db, cid, expected, false)?;
            let mut stmt = db
                .prepare("DELETE FROM findings WHERE comparison_id=?1 AND reviewer=?2 AND id=?3")?;
            let mut deleted = Vec::with_capacity(ids.len());
            for key in ids {
                let (reviewer, id) = key
                    .split_once('/')
                    .ok_or_else(|| anyhow!("Unknown finding"))?;
                let changed = stmt.execute(params![cid, reviewer, id])?;
                anyhow::ensure!(changed == 1, "Unknown finding");
                deleted.push(key.clone());
            }
            if !expected.is_empty() {
                return Ok(Value::Array(ui_findings(db, cid)?));
            }
            Ok(json!({ "deleted": deleted }))
        })
    }
}

fn verify_expected(
    db: &Connection,
    cid: i64,
    expected: &[Value],
    editing_note: bool,
) -> Result<()> {
    if expected.is_empty() {
        return Ok(());
    }
    let current = load(db, cid, None, true)?;
    let by_key: HashMap<_, _> = current.iter().map(|row| (row.key.as_str(), row)).collect();
    for item in expected {
        let row = item["key"]
            .as_str()
            .and_then(|key| by_key.get(key))
            .ok_or_else(|| anyhow!("Finding removed. Refresh and retry."))?;
        // Concurrent marks may change the display revision during a note edit.
        let matches = if editing_note {
            json!(row.content) == item["content"] && row.note == item["note"]
        } else {
            json!(row.revision) == item["revision"] && row.mark == item["mark"]
        };
        anyhow::ensure!(matches, "Finding changed. Refresh and retry.");
    }
    Ok(())
}

pub fn findings(db: &Connection, cid: i64) -> Result<Vec<Finding>> {
    load(db, cid, None, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Mode, Target};
    use crate::store::{Db, claims};

    fn target() -> Target {
        Target {
            repo: "/repo".into(),
            branch: "main".into(),
            mode: Mode::Branch,
            base: "base".into(),
            tree: None,
        }
    }

    fn seed(store: &Store) -> Result<()> {
        store.write(|conn, cid| {
            conn.execute(
                "INSERT OR IGNORE INTO reviews VALUES(?1,'sec','base',NULL,'h1','c1',NULL,100)",
                [cid],
            )?;
            conn.execute(
                "INSERT INTO findings VALUES
                    (?1,'sec','f1','src/a.rs',10,'major','bug','Title 1','[]',NULL,'clear','n1',16,100,0),
                    (?1,'sec','f2','src/a.rs',20,'minor','style','Title 2','[]',NULL,'queued','',32,200,0),
                    (?1,'sec','f3',NULL,NULL,'info','note','Title 3','[]',NULL,'clear','',48,300,0)",
                [cid],
            )?;
            Ok(())
        })
    }

    #[test]
    fn load_and_result_shape_and_fixing_overlay_rules() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target());
        seed(&store)?;

        // Claim f1
        store.write(|conn, cid| {
            claims::insert(
                conn,
                cid,
                "c1",
                now() + 60_000,
                &[json!({"reviewer": "sec", "id": "f1"})],
            )
        })?;

        // reviewer: Some omits revision/resultHash/content and does NOT overlay "fixing"
        let res = store.read(|conn, cid| result(conn, cid, "sec"))?;
        let item0 = &res["items"][0];
        assert_eq!(item0["mark"], "clear");
        assert!(item0.get("revision").is_none());
        assert!(item0.get("resultHash").is_none());
        assert!(item0.get("content").is_none());

        // reviewer: None overlays "fixing" when content_version and decision_version match
        let ui = store.read(ui_findings)?;
        assert_eq!(ui[0]["mark"], "fixing");
        assert_eq!(ui[0]["content"], 100);
        assert_eq!(ui[0]["revision"], "000000000010");

        // Bump content_version -> overlay stops applying
        store.write(|conn, cid| {
            conn.execute(
                "UPDATE findings SET content_version = content_version + 1 WHERE comparison_id=? AND id='f1'",
                [cid],
            )?;
            Ok(())
        })?;
        let ui_after = store.read(ui_findings)?;
        assert_eq!(ui_after[0]["mark"], "clear");
        Ok(())
    }

    #[test]
    fn finding_annotate_sets_stale_clears_result_hash_and_marks_unavailable() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target());
        seed(&store)?;
        let mut items = store.read(findings)?;
        let unavailable: HashSet<String> = ["src/a.rs".into()].into_iter().collect();

        items[0].annotate("h1", &unavailable);
        let v0 = serde_json::to_value(&items[0])?;
        assert_eq!(v0["stale"], false);
        assert!(v0.get("resultHash").is_none());
        assert_eq!(v0["unavailable"], true);

        items[1].annotate("different-hash", &HashSet::new());
        let v1 = serde_json::to_value(&items[1])?;
        assert_eq!(v1["stale"], true);
        assert!(v1.get("unavailable").is_none());
        Ok(())
    }

    #[test]
    fn verify_expected_rules_for_note_edits_mark_updates_virtual_fixing_and_missing() -> Result<()>
    {
        let db = Db::in_memory()?;
        let store = db.scoped(&target());
        seed(&store)?;

        let ui = store.read(ui_findings)?;
        let exp_f1 = ui[0].clone();

        // Missing finding
        let err = store
            .update_findings(
                &["sec/f1".into()],
                Some(Mark::Queued),
                None,
                false,
                &[json!({"key": "sec/missing"})],
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "Finding removed. Refresh and retry.");

        // Mark change bumps revision, but note edit with original content+note still succeeds
        store.update_findings(&["sec/f1".into()], Some(Mark::Queued), None, false, &[])?;
        let res = store.update_findings(
            &["sec/f1".into()],
            None,
            Some("new note"),
            false,
            std::slice::from_ref(&exp_f1),
        )?;
        assert!(res.is_array());
        assert_eq!(res.as_array().unwrap().len(), 3);

        // Concurrent note change rejects stale note expected
        let err = store
            .update_findings(
                &["sec/f1".into()],
                None,
                Some("another"),
                false,
                std::slice::from_ref(&exp_f1),
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "Finding changed. Refresh and retry.");

        // Content change rejects note edit
        let current = store.read(ui_findings)?;
        let exp_note = current[0].clone();
        store.write(|conn, cid| {
            conn.execute(
                "UPDATE findings SET content_version = content_version + 1 WHERE comparison_id=? AND id='f1'",
                [cid],
            )?;
            Ok(())
        })?;
        let err = store
            .update_findings(&["sec/f1".into()], None, Some("x"), false, &[exp_note])
            .unwrap_err();
        assert_eq!(err.to_string(), "Finding changed. Refresh and retry.");

        // Non-note update rejected on revision change
        let err = store
            .update_findings(
                &["sec/f1".into()],
                Some(Mark::Fixed),
                None,
                false,
                &[exp_f1],
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "Finding changed. Refresh and retry.");

        // Virtual "fixing" mark overlay rejects non-note delete expecting "queued"
        let before_claim = store.read(ui_findings)?;
        let exp_f2 = before_claim[1].clone();
        store.write(|conn, cid| {
            claims::insert(
                conn,
                cid,
                "c2",
                now() + 60_000,
                &[json!({"reviewer": "sec", "id": "f2"})],
            )
        })?;
        let err = store
            .delete_findings(&["sec/f2".into()], &[exp_f2])
            .unwrap_err();
        assert_eq!(err.to_string(), "Finding changed. Refresh and retry.");
        Ok(())
    }

    #[test]
    fn update_and_delete_atomicity_versioning_and_finding_paths() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target());
        seed(&store)?;

        // finding_paths returns distinct non-null paths
        assert_eq!(store.finding_paths()?, vec!["src/a.rs".to_string()]);

        // Malformed key without '/' rolls back earlier update
        let err = store
            .update_findings(
                &["sec/f1".into(), "badkey".into()],
                Some(Mark::Queued),
                None,
                false,
                &[],
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "Unknown finding");
        assert_eq!(store.read(findings)?[0].mark, "clear");

        // Duplicate key in delete_findings rolls back 1st delete
        let err = store
            .delete_findings(&["sec/f3".into(), "sec/f3".into()], &[])
            .unwrap_err();
        assert_eq!(err.to_string(), "Unknown finding");
        assert_eq!(store.read(findings)?.len(), 3);

        // Unchanged note with mark: None does not bump revision
        let rev_before: i64 = store.read(|conn, cid| {
            Ok(conn.query_row(
                "SELECT revision FROM findings WHERE comparison_id=? AND id='f1'",
                [cid],
                |r| r.get(0),
            )?)
        })?;
        store.update_findings(&["sec/f1".into()], None, Some("n1"), false, &[])?;
        let rev_after: i64 = store.read(|conn, cid| {
            Ok(conn.query_row(
                "SELECT revision FROM findings WHERE comparison_id=? AND id='f1'",
                [cid],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(rev_before, rev_after);

        // if_clear + note on non-clear finding updates note without changing mark
        store.update_findings(
            &["sec/f2".into()],
            Some(Mark::Dismissed),
            Some("kept"),
            true,
            &[],
        )?;
        let (m2, n2): (String, String) = store.read(|conn, cid| {
            Ok(conn.query_row(
                "SELECT mark, note FROM findings WHERE comparison_id=? AND id='f2'",
                [cid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })?;
        assert_eq!((m2.as_str(), n2.as_str()), ("queued", "kept"));

        // clear -> clear (if_clear = false) bumps decision_version
        let dv_before: i64 = store.read(|conn, cid| {
            Ok(conn.query_row(
                "SELECT decision_version FROM findings WHERE comparison_id=? AND id='f1'",
                [cid],
                |r| r.get(0),
            )?)
        })?;
        store.update_findings(&["sec/f1".into()], Some(Mark::Clear), None, false, &[])?;
        let dv_after: i64 = store.read(|conn, cid| {
            Ok(conn.query_row(
                "SELECT decision_version FROM findings WHERE comparison_id=? AND id='f1'",
                [cid],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(dv_after, dv_before + 1);
        Ok(())
    }
}
