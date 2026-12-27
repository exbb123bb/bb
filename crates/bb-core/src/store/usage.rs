use super::{Comparison, Store, publish, read_file, runs::run_dir};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn read_batch(dir: &Path, id: &str) -> Result<Vec<Value>> {
    let path = run_dir(dir, id, false)?.join("usage.json");
    Ok(serde_json::from_slice(
        &read_file(&path)?.context("Missing usage.json")?,
    )?)
}

impl Store {
    pub fn record_review_usage(&self, usage: &Value) -> Result<()> {
        self.with_state(true, Comparison::manifest, |s| {
            let id = usage["batch"].as_str().context("Missing usage batch")?;
            let mut rows = read_batch(&s.dir, id)?;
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
            rows.push(row);
            publish(
                &s.dir.join("runs").join(id).join("usage.json"),
                &serde_json::to_vec_pretty(&rows)?,
            )
        })
    }
    pub fn usage(&self, latest: bool) -> Result<Vec<Value>> {
        self.read_state(Comparison::manifest, |s| {
            if s.legacy {
                return Ok(s
                    .usage
                    .iter()
                    .filter(|row| !latest || row["batch"] == s.latest_batch)
                    .cloned()
                    .collect());
            }
            if s.dir.as_os_str().is_empty() {
                return Ok(Vec::new());
            }
            if latest {
                return if s.latest_batch.is_empty() {
                    Ok(Vec::new())
                } else {
                    read_batch(&s.dir, &s.latest_batch)
                };
            }
            let runs = s.dir.join("runs");
            if super::directory(&runs, false)?.is_none() {
                return Ok(Vec::new());
            }
            let mut rows = Vec::new();
            for entry in std::fs::read_dir(runs)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() || !entry.path().join("run.json").is_file() {
                    continue;
                }
                rows.extend(read_batch(&s.dir, &entry.file_name().to_string_lossy())?);
            }
            rows.sort_by_key(|r| r["time"].as_u64());
            Ok(rows)
        })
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
        for name in ["b1", "b2"] {
            store.reserve_reviews(
                &[(name.into(), "cfg".into())],
                "hash",
                true,
                name,
                60000,
                Default::default(),
            )?;
        }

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
