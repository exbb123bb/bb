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

pub(super) struct Item {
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
    pub fn markdown(&self) -> Result<String> {
        let f = &self.finding;
        let meta =
            json!({"file":f.file,"line":f.line,"severity":f.severity,"kind":f.kind,"mark":f.mark});
        let mut text = format!(
            "---\n{}\n---\n# {}\n",
            serde_json::to_string_pretty(&meta)?,
            escape(&f.title)
        );
        for (label, value) in f
            .sections
            .as_object()
            .ok_or_else(|| anyhow!("Invalid finding sections"))?
        {
            text.push_str(&format!(
                "\n## {label}\n\n{}\n",
                escape(value.as_str().unwrap_or_default())
            ));
        }
        if let Some(value) = &f.suggestion {
            text.push_str(&format!("\n## Suggestion\n\n{}\n", escape(value)));
        }
        text.push_str("\n## Notes\n\n");
        if !f.note.is_empty() {
            text.push_str(&f.note);
            text.push('\n');
        }
        Ok(text)
    }
    pub fn document(&self) -> Result<Document> {
        let path = format!("{}.md", self.key());
        components(&path)?;
        Ok(Document {
            path,
            version: self.version,
            decision: self.decision,
            serial: self.serial,
            digest: digest(self.markdown()?.as_bytes()),
        })
    }
}

// Protect headings embedded in provider prose. The final Notes section is free-form.
fn escape(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.trim_start_matches('\\').starts_with("## ") {
                format!("\\{line}")
            } else {
                line.into()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn unescape(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.trim_start_matches('\\').starts_with("## ") {
                line.strip_prefix('\\').unwrap_or(line)
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Document {
    pub path: String,
    version: i64,
    decision: u64,
    serial: i64,
    digest: String,
}
fn digest(bytes: &[u8]) -> String {
    crate::hex::encode(&Sha256::digest(bytes))
}

fn components(path: &str) -> Result<(&str, &str)> {
    let (reviewer, id) = path
        .strip_suffix(".md")
        .and_then(|s| s.split_once('/'))
        .ok_or_else(|| anyhow!("Invalid finding path"))?;
    for part in [reviewer, id] {
        ensure!(
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "Invalid finding path"
        );
    }
    Ok((reviewer, id))
}
impl Document {
    pub fn read(&mut self, dir: &Path) -> Result<Item> {
        let (reviewer, id) = components(&self.path)?;
        ensure!(
            dir.join(reviewer).symlink_metadata()?.is_dir(),
            "Invalid reviewer directory"
        );
        let bytes = read_file(&dir.join(&self.path))?
            .ok_or_else(|| anyhow!("Missing finding {}", self.path))?;
        let text = std::str::from_utf8(&bytes)?.replace("\r\n", "\n");
        let (header, body) = text
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n# "))
            .ok_or_else(|| anyhow!("Invalid finding {}", self.path))?;
        let mut meta: Value = serde_json::from_str(header)?;
        let fields = meta
            .as_object()
            .ok_or_else(|| anyhow!("Invalid finding metadata"))?;
        ensure!(
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "mark" | "file" | "line" | "severity" | "kind")),
            "Unexpected finding metadata"
        );
        ensure!(
            meta["line"].is_null() || meta["line"].as_i64().is_some_and(|n| n > 0),
            "Invalid finding line"
        );
        let _: Mark = serde_json::from_value(meta["mark"].clone())?;
        ensure!(
            matches!(
                meta["severity"].as_str(),
                Some("info" | "minor" | "major" | "critical")
            ),
            "Invalid severity"
        );
        let (body, note) = body
            .split_once("\n\n## Notes\n")
            .ok_or_else(|| anyhow!("Missing Notes heading"))?;
        let note = note.strip_prefix('\n').unwrap_or(note);
        let mut parts = body.split("\n\n## ");
        let title = unescape(parts.next().unwrap_or_default());
        ensure!(!title.trim().is_empty(), "Missing finding title");
        let mut sections = json!({});
        let mut suggestion = None;
        for part in parts {
            let (label, value) = part
                .split_once('\n')
                .ok_or_else(|| anyhow!("Invalid finding section"))?;
            let value = unescape(value.strip_prefix('\n').unwrap_or(value));
            if label == "Suggestion" {
                ensure!(suggestion.is_none(), "Duplicate Suggestion heading");
                suggestion = Some(value);
            } else {
                ensure!(
                    !label.is_empty() && sections.get(label).is_none(),
                    "Invalid finding section"
                );
                sections[label] = json!(value);
            }
        }
        meta["reviewer"] = json!(reviewer);
        meta["id"] = json!(id);
        meta["key"] = json!(format!("{reviewer}/{id}"));
        meta["title"] = json!(title);
        meta["sections"] = sections;
        meta["suggestion"] = json!(suggestion);
        meta["note"] = json!(note.strip_suffix('\n').unwrap_or(note));
        let mut item = Item {
            finding: serde_json::from_value(meta)?,
            version: self.version,
            decision: self.decision,
            serial: self.serial,
        };
        let actual = digest(&bytes);
        if actual != self.digest {
            // A direct edit must invalidate outstanding previews and claims even before
            // another bb write. Repeated reads of the same edit return the same revision.
            let new = digest(format!("{}:{actual}", self.serial).as_bytes());
            item.version = i64::from_str_radix(&new[..12], 16)?;
            item.serial = item.version;
            self.digest = actual;
        }
        Ok(item)
    }
}

pub(super) fn verify_snapshot(dir: &Path, old: &[Document]) -> Result<()> {
    let expected: HashMap<_, _> = old.iter().map(|d| (d.path.as_str(), &d.digest)).collect();
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == "review.json" {
            continue;
        }
        ensure!(
            entry.file_type()?.is_dir(),
            "Unexpected review file {}",
            entry.path().display()
        );
        for file in std::fs::read_dir(entry.path())? {
            let path = file?.path();
            let relative = path.strip_prefix(dir)?.to_str().unwrap_or_default();
            let bytes = read_file(&path)?.ok_or_else(|| anyhow!("Finding removed"))?;
            ensure!(
                expected
                    .get(relative)
                    .is_some_and(|hash| **hash == digest(&bytes)),
                "Unexpected or modified finding {relative}"
            );
            count += 1;
        }
    }
    ensure!(count == old.len(), "Findings changed during save");
    Ok(())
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
