use super::Store;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

impl Store {
    pub fn record_review_usage(&self, usage: &Value) -> Result<()> {
        self.write(|conn, cid| {
            conn.execute(
                "INSERT INTO usage(comparison_id,batch_id,started_at,name,runner,model,strategy,time,
                 session_id,input_tokens,cached_tokens,output_tokens,cost)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                params![
                    cid,
                    usage["batch"].as_str(),
                    usage["batchStartedAt"].as_u64().map(i64::try_from).transpose()?,
                    usage["name"].as_str(),
                    usage["runner"].as_str(),
                    usage["model"].as_str(),
                    usage["attempt"].as_str(),
                    usage["time"].as_u64().map(i64::try_from).transpose()?,
                    usage["sessionId"].as_str(),
                    usage["input"].as_i64(),
                    usage["cached"].as_i64(),
                    usage["output"].as_i64(),
                    usage["cost"].as_f64()
                ],
            )?;
            Ok(())
        })
    }

    pub fn usage(&self, latest: bool) -> Result<Vec<Value>> {
        self.read(|conn, cid| read_usage(conn, cid, latest))
    }
}

pub(super) fn read_usage(conn: &Connection, cid: i64, latest: bool) -> Result<Vec<Value>> {
    let select =
        "SELECT batch_id,started_at,name,runner,model,strategy,time,session_id,input_tokens,
         cached_tokens,output_tokens,cost FROM usage WHERE comparison_id=?1";
    let filter = if latest {
        "AND batch_id=(SELECT latest_batch FROM comparisons WHERE id=?1)"
    } else {
        ""
    };
    let mut query = conn.prepare_cached(&format!("{select} {filter} ORDER BY id"))?;
    let rows = query.query_map([cid], |r| {
        let mut usage = json!({
            "batch": r.get::<_, String>(0)?,
            "batchStartedAt": r.get::<_, i64>(1)?,
            "name": r.get::<_, String>(2)?,
            "runner": r.get::<_, String>(3)?,
            "model": r.get::<_, String>(4)?,
            "attempt": r.get::<_, String>(5)?,
            "time": r.get::<_, i64>(6)?
        });
        if let Some(session) = r.get::<_, Option<String>>(7)? {
            usage["sessionId"] = json!(session);
        }
        let input: Option<i64> = r.get(8)?;
        let cached: Option<i64> = r.get(9)?;
        let output: Option<i64> = r.get(10)?;
        for (key, value) in [("input", input), ("cached", cached), ("output", output)] {
            if let Some(value) = value {
                usage[key] = json!(value);
            }
        }
        if let Some(uncached) = input.zip(cached).and_then(|(i, c)| i.checked_sub(c)) {
            usage["uncached"] = json!(uncached);
        }
        if let Some(cost) = r.get::<_, Option<f64>>(11)? {
            usage["cost"] = json!(cost);
        }
        Ok(usage)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Mode, Target};
    use crate::store::Db;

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
    fn usage_latest_vs_all_and_optional_fields() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target("main"));
        store.write(|conn, cid| {
            conn.execute("UPDATE comparisons SET latest_batch='b2' WHERE id=?", [cid])?;
            Ok(())
        })?;

        store.record_review_usage(&json!({
            "batch": "b1", "batchStartedAt": 10, "name": "a", "runner": "claude",
            "model": "sonnet", "attempt": "full", "time": 5,
            "sessionId": "s1", "input": 100, "cached": 25, "output": 10, "cost": 0.12
        }))?;
        store.record_review_usage(&json!({
            "batch": "b2", "batchStartedAt": 20, "name": "b", "runner": "codex",
            "model": "", "attempt": "full", "time": 7
        }))?;

        let all = store.usage(false)?;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["sessionId"], "s1");
        assert_eq!(all[0]["uncached"], 75);
        assert_eq!(all[0]["cost"], 0.12);

        let latest = store.usage(true)?;
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0]["name"], "b");
        assert!(latest[0].get("sessionId").is_none());
        assert!(latest[0].get("input").is_none());
        assert!(latest[0].get("uncached").is_none());
        assert!(latest[0].get("cost").is_none());
        Ok(())
    }
}
