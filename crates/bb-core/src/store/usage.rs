use super::{Comparison, Store};
use anyhow::Result;
use serde_json::{Value, json};
impl Comparison {
    pub(super) fn usage(&self, latest: bool) -> Vec<Value> {
        self.usage
            .iter()
            .filter(|u| !latest || u["batch"] == self.latest_batch)
            .cloned()
            .collect()
    }
}
impl Store {
    pub fn record_review_usage(&self, usage: &Value) -> Result<()> {
        self.write(|s| {
            let mut row = usage.clone();
            if let Some(fields) = row.as_object_mut() {
                fields.retain(|_, v| !v.is_null());
            }
            if let Some(n) = row["input"]
                .as_i64()
                .zip(row["cached"].as_i64())
                .and_then(|(i, c)| i.checked_sub(c))
            {
                row["uncached"] = json!(n);
            }
            s.usage.push(row);
            Ok(())
        })
    }
    pub fn usage(&self, latest: bool) -> Result<Vec<Value>> {
        self.read(|s| Ok(s.usage(latest)))
    }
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
        let db = Db::temporary()?;
        let store = db.scoped(&target("main"));
        store.write(|conn| {
            conn.latest_batch = "b2".into();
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
