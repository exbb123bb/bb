use super::{Comparison, Store, read_file};
use crate::domain::Mark;
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub reviewer: String,
    id: String,
    key: String,
    pub file: Option<String>,
    line: Option<i64>,
    pub(super) severity: String,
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

#[derive(Serialize, Deserialize)]
pub(super) struct Item {
    #[serde(flatten)]
    pub finding: Finding,
    pub version: i64,
    pub decision: u64,
    pub serial: i64,
}
impl Item {
    pub fn new(finding: Finding) -> Self {
        let version = ((uuid::Uuid::new_v4().as_u128() >> 80) as i64).max(1);
        Self {
            finding,
            version,
            decision: 0,
            serial: version,
        }
    }
    pub fn key(&self) -> &str {
        &self.finding.key
    }
    pub fn decide(&mut self, mark: &str) {
        self.finding.mark = mark.into();
        self.serial += 1;
        self.decision += 1;
    }
    pub fn document(&self) -> Result<(String, String)> {
        let f = &self.finding;
        let mut body = format!(
            "---\n{}\n---\n# {}\n",
            serde_json::to_string_pretty(self)?,
            f.title
        );
        if let Some(sections) = f.sections.as_object() {
            for (label, text) in sections {
                body.push_str(&format!(
                    "\n## {label}\n\n{}\n",
                    text.as_str().unwrap_or_default()
                ));
            }
        }
        for (label, text) in [
            ("Suggestion", f.suggestion.as_deref()),
            ("Notes", Some(f.note.as_str())),
        ] {
            if let Some(text) = text.filter(|s| !s.is_empty()) {
                body.push_str(&format!("\n## {label}\n\n{text}\n"));
            }
        }
        Ok((
            format!("{}.md", crate::hex::encode(&Sha256::digest(&body))),
            body,
        ))
    }
    pub fn read(dir: &Path, name: &str) -> Result<Self> {
        ensure!(
            name.strip_suffix(".md")
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit())),
            "Invalid finding filename"
        );
        let bytes = read_file(&dir.join(name))?.ok_or_else(|| anyhow!("Missing finding {name}"))?;
        ensure!(
            format!("{}.md", crate::hex::encode(&Sha256::digest(&bytes))) == name,
            "Finding {name} modified outside bb"
        );
        let (header, _) = std::str::from_utf8(&bytes)?
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n"))
            .ok_or_else(|| anyhow!("Invalid finding"))?;
        Ok(serde_json::from_str(header)?)
    }
}
pub(super) fn result(s: &Comparison, name: &str) -> Value {
    let Some(mut review) = s.reviews.get(name).cloned() else {
        return Value::Null;
    };
    review["items"] = json!(
        s.items
            .iter()
            .filter(|i| i.finding.reviewer == name)
            .map(|i| &i.finding)
            .collect::<Vec<_>>()
    );
    review
}
pub(super) fn load(s: &Comparison, ui: bool) -> Vec<Finding> {
    s.items
        .iter()
        .map(|item| {
            let mut f = item.finding.clone();
            if s.claim.as_ref().is_some_and(|c| c.matches(item)) {
                f.mark = "fixing".into();
            }
            f.revision = Some(format!("{:012x}", item.serial));
            f.content = ui.then_some(item.version);
            f.result_hash = s
                .reviews
                .get(&f.reviewer)
                .and_then(|r| r["hash"].as_str())
                .map(String::from);
            f
        })
        .collect()
}
pub(crate) fn findings(s: &Comparison) -> Vec<Finding> {
    load(s, false)
}
impl Store {
    pub fn finding_paths(&self) -> Result<Vec<String>> {
        self.read(|s| {
            Ok(s.items
                .iter()
                .filter_map(|i| i.finding.file.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect())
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

        self.write(|s| {
            verify_expected(s, expected, note.is_some())?;
            let mut updated = Vec::new();
            for key in ids {
                let item = s
                    .items
                    .iter_mut()
                    .find(|i| i.key() == key)
                    .ok_or_else(|| anyhow!("Unknown finding"))?;
                let before = item.serial;
                if let Some(mark) = mark
                    .as_str()
                    .filter(|_| !if_clear || item.finding.mark == "clear")
                {
                    item.decide(mark);
                }
                if let Some(note) = note.filter(|n| *n != item.finding.note) {
                    item.finding.note = note.into();
                    item.serial = before + 1;
                }
                updated.push(json!({"key":key,"mark":item.finding.mark,"note":item.finding.note}));
            }
            if !expected.is_empty() {
                return Ok(json!(load(s, true)));
            }
            Ok(if updated.len() == 1 {
                updated.remove(0)
            } else {
                Value::Array(updated)
            })
        })
    }
    pub fn delete_findings(&self, ids: &[String], expected: &[Value]) -> Result<Value> {
        self.write(|s| {
            verify_expected(s, expected, false)?;
            for key in ids {
                let pos = s
                    .items
                    .iter()
                    .position(|i| i.key() == key)
                    .ok_or_else(|| anyhow!("Unknown finding"))?;
                s.items.remove(pos);
            }
            if !expected.is_empty() {
                return Ok(json!(load(s, true)));
            }
            Ok(json!({"deleted":ids}))
        })
    }
}
fn verify_expected(db: &Comparison, expected: &[Value], editing_note: bool) -> Result<()> {
    if expected.is_empty() {
        return Ok(());
    }
    let current = load(db, true);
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
