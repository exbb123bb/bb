use super::{Comparison, directory, publish, read_file, records};
use crate::domain::{Agent, Target, now};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct RunInfo {
    pub started_at: u64,
    pub agent: Agent,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    id: String,
    started_at: u64,
    finished_at: Option<u64>,
    base: String,
    tree: Option<String>,
    hash: String,
    reviewers: BTreeMap<String, Value>,
    documents: BTreeMap<String, Vec<records::Document>>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) fn run_dir(dir: &Path, id: &str, create: bool) -> Result<PathBuf> {
    ensure!(valid_id(id), "Invalid run ID");
    let runs = dir.join("runs");
    ensure!(
        directory(&runs, create)?.is_some(),
        "Missing runs directory"
    );
    let path = runs.join(id);
    ensure!(directory(&path, create)?.is_some(), "Missing run {id}");
    Ok(path)
}

impl Comparison {
    pub(super) fn begin_run(
        &mut self,
        id: &str,
        info: RunInfo,
        target: &Target,
        hash: &str,
    ) -> Result<()> {
        ensure!(
            valid_id(id) && !self.runs.contains_key(id),
            "Invalid or duplicate run ID"
        );
        let path = run_dir(&self.dir, id, true)?;
        ensure!(fs::read_dir(path)?.next().is_none(), "Run already exists");
        let mut reviewers = BTreeMap::new();
        for (name, job) in &self.jobs {
            if job.run == id {
                reviewers.insert(
                    name.clone(),
                    json!({
                        "status": "running",
                        "runner": info.agent.runner,
                        "model": info.agent.model,
                        "effort": info.agent.effort
                    }),
                );
            }
        }
        self.runs.insert(
            id.into(),
            Run {
                id: id.into(),
                started_at: info.started_at,
                reviewers,
                base: target.base.clone(),
                tree: target.tree.clone(),
                hash: hash.into(),
                ..Default::default()
            },
        );
        Ok(())
    }

    pub(super) fn finish_job(
        &mut self,
        name: &str,
        status: &str,
        error: Option<&str>,
    ) -> Result<&mut Value> {
        let job = self.jobs.remove(name).context("Missing review job")?;
        let run = self.runs.get_mut(&job.run).context("Missing review run")?;
        let reviewer = run.reviewers.get_mut(name).context("Missing reviewer")?;
        ensure!(reviewer["status"] == "running", "Invalid reviewer state");
        reviewer["status"] = json!(status);
        reviewer["finishedAt"] = json!(now());
        if let Some(message) = error {
            reviewer["error"] = json!(message.chars().take(500).collect::<String>());
        }
        if !self.jobs.values().any(|j| j.run == job.run) {
            run.finished_at = Some(now());
        }
        Ok(reviewer)
    }

    pub(super) fn manifest(dir: &Path) -> Result<Self> {
        recover(dir)?;
        let mut s = if let Some(bytes) = read_file(&dir.join("review.json"))? {
            let value: Value = serde_json::from_slice(&bytes)?;
            let legacy = value.get("latest").is_none();
            let mut s: Self = serde_json::from_value(value)?;
            ensure!(
                !s.worktree_id.is_empty() && !s.mode.is_empty(),
                "Missing comparison owner"
            );
            s.legacy = legacy;
            s
        } else {
            Self::default()
        };
        s.dir = dir.into();
        if !s.legacy {
            s.claim = read_file(&dir.join("claim.json"))?
                .map(|b| serde_json::from_slice(&b))
                .transpose()?;
        }
        if s.claim.as_ref().is_some_and(|c| c.until <= now()) {
            s.claim = None;
        }
        Ok(s)
    }

    pub(super) fn load(dir: &Path) -> Result<Self> {
        let mut s = Self::manifest(dir)?;
        if s.legacy {
            s.import_snapshot()?;
            return Ok(s);
        }
        let ids: BTreeSet<_> = s
            .latest
            .values()
            .chain(s.jobs.values().map(|j| &j.run))
            .cloned()
            .collect();
        for id in ids {
            let path = run_dir(dir, &id, false)?;
            let run: Run = serde_json::from_slice(
                &read_file(&path.join("run.json"))?.context("Missing run.json")?,
            )?;
            ensure!(run.id == id, "Run ID mismatch");
            s.runs.insert(id, run);
        }
        let expired: Vec<_> = s
            .jobs
            .iter()
            .filter(|(_, j)| j.lease.lease_expires_at < now())
            .map(|(name, _)| name.clone())
            .collect();
        for name in expired {
            s.finish_job(&name, "expired", None)?;
        }
        for (reviewer, id) in &s.latest {
            let run = s.runs.get_mut(id).context("Missing current run")?;
            let entry = run
                .reviewers
                .get(reviewer)
                .context("Missing current reviewer")?;
            ensure!(
                entry["status"] == "completed" && entry["result"].is_object(),
                "Invalid result for {reviewer}"
            );
            s.reviews.insert(reviewer.clone(), entry["result"].clone());
            let path = dir.join("runs").join(id);
            if let Some(docs) = run.documents.get_mut(reviewer) {
                for doc in docs {
                    ensure!(
                        records::components(&doc.path)?.0 == reviewer,
                        "Reviewer mismatch"
                    );
                    s.items.push(doc.read(&path)?);
                }
            }
        }
        if !s.latest_batch.is_empty() {
            s.usage = super::usage::read_batch(dir, &s.latest_batch)?;
        }
        Ok(s)
    }

    // Before run folders, a comparison retained only its last result per reviewer.
    // Keep these results together without attributing them to an invented invocation.
    fn import_snapshot(&mut self) -> Result<()> {
        self.legacy_batch = self.latest_batch.clone();
        self.jobs
            .retain(|_, job| job.lease.lease_expires_at >= now());
        ensure!(
            self.jobs.is_empty(),
            "Finish older bb reviews before upgrading"
        );
        let mut run = Run {
            id: "imported".into(),
            finished_at: self
                .reviews
                .values()
                .filter_map(|r| r["reviewedAt"].as_u64())
                .max(),
            ..Default::default()
        };
        for (name, result) in &self.reviews {
            self.latest.insert(name.clone(), run.id.clone());
            run.reviewers
                .insert(name.clone(), json!({"status":"completed","result":result}));
        }
        for doc in &mut self.documents {
            self.items.push(doc.read(&self.dir)?);
        }
        self.runs.insert(run.id.clone(), run);
        Ok(())
    }

    pub(super) fn save(&mut self, dir: &Path) -> Result<()> {
        let mut changes = Changes::default();
        if self.legacy {
            let mut batches: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
            for row in &self.usage {
                batches
                    .entry(row["batch"].as_str().context("Missing usage batch")?.into())
                    .or_default()
                    .push(row);
            }
            if !self.legacy_batch.is_empty() {
                batches.entry(self.legacy_batch.clone()).or_default();
            }
            for (id, rows) in batches {
                let started = rows
                    .first()
                    .and_then(|row| row["batchStartedAt"].as_u64())
                    .unwrap_or_default();
                let run = Run {
                    id: id.clone(),
                    started_at: started,
                    ..Default::default()
                };
                changes.json(dir, &format!("runs/{id}/usage.json"), &rows)?;
                self.runs.insert(id, run);
            }
            for doc in &self.documents {
                changes.markdown(dir, &doc.path, Some(doc.observed_digest()), None)?;
            }
        }
        for (name, id) in &self.latest {
            let run = self.runs.get_mut(id).context("Missing current run")?;
            let docs = run.documents.entry(name.clone()).or_default();
            let mut old: BTreeMap<_, _> = std::mem::take(docs)
                .into_iter()
                .map(|d| (d.path.clone(), d))
                .collect();
            for item in self.items.iter().filter(|i| i.finding.reviewer == *name) {
                let doc = item.document()?;
                let prior = old.remove(&doc.path);
                if prior.as_ref() != Some(&doc) {
                    changes.markdown(
                        dir,
                        &format!("runs/{id}/{}", doc.path),
                        prior.as_ref().map(records::Document::observed_digest),
                        Some(item.markdown()?),
                    )?;
                }
                docs.push(doc);
            }
            for doc in old.values() {
                changes.markdown(
                    dir,
                    &format!("runs/{id}/{}", doc.path),
                    Some(doc.observed_digest()),
                    None,
                )?;
            }
        }
        for (id, run) in &self.runs {
            let path = run_dir(dir, id, true)?;
            if !path.join("usage.json").try_exists()?
                && !changes.files.contains_key(&format!("runs/{id}/usage.json"))
            {
                changes.json(dir, &format!("runs/{id}/usage.json"), &json!([]))?;
            }
            changes.json(dir, &format!("runs/{id}/run.json"), run)?;
        }
        if let Some(claim) = &self.claim {
            changes.json(dir, "claim.json", claim)?;
        } else if read_file(&dir.join("claim.json"))?.is_some() {
            changes.files.insert("claim.json".into(), None);
        }
        changes.json(dir, "review.json", self)?;
        changes.commit(dir)
    }
}

// A single action may edit findings from several different runs. Prepare only
// changed files, then leave a replayable commit until the pointer is published.
#[derive(Default, Serialize, Deserialize)]
struct Changes {
    files: BTreeMap<String, Option<String>>,
    expected: BTreeMap<String, Option<String>>,
}

fn destination(dir: &Path, rel: &str) -> Result<PathBuf> {
    let parts: Vec<_> = rel.split('/').collect();
    match parts.as_slice() {
        ["review.json" | "claim.json"] => (),
        ["runs", id, "run.json" | "usage.json"] => {
            run_dir(dir, id, true)?;
        }
        ["runs", id, name, file] => {
            let run = run_dir(dir, id, true)?;
            records::components(&format!("{name}/{file}"))?;
            directory(&run.join(name), true)?;
        }
        [name, _] => {
            records::components(rel)?;
            ensure!(
                dir.join(name).symlink_metadata()?.is_dir(),
                "Invalid legacy reviewer directory"
            );
        }
        _ => anyhow::bail!("Invalid review transaction path"),
    }
    Ok(dir.join(rel))
}

impl Changes {
    fn json(&mut self, dir: &Path, rel: &str, value: &impl Serialize) -> Result<()> {
        let text = serde_json::to_string_pretty(value)?;
        if read_file(&destination(dir, rel)?)?.as_deref() != Some(text.as_bytes()) {
            self.files.insert(rel.to_owned(), Some(text));
        }
        Ok(())
    }
    fn markdown(
        &mut self,
        dir: &Path,
        rel: &str,
        prior: Option<&str>,
        body: Option<String>,
    ) -> Result<()> {
        let bytes = read_file(&destination(dir, rel)?)?;
        ensure!(
            bytes.as_deref().map(records::digest).as_deref() == prior,
            "Unexpected or modified finding {rel}"
        );
        self.expected.insert(rel.into(), prior.map(String::from));
        self.files.insert(rel.to_owned(), body);
        Ok(())
    }
    fn commit(self, dir: &Path) -> Result<()> {
        if self.files.is_empty() {
            return Ok(());
        }
        if self.files.len() == 1 {
            return self.apply(dir);
        }
        publish(&dir.join(".pending.json"), &serde_json::to_vec(&self)?)?;
        self.apply(dir)?;
        fs::remove_file(dir.join(".pending.json"))?;
        Ok(())
    }
    fn apply(&self, dir: &Path) -> Result<()> {
        for (rel, body) in &self.files {
            if rel == "review.json" {
                continue;
            }
            let path = destination(dir, rel)?;
            if rel.ends_with(".md") {
                let current = read_file(&path)?;
                if current.as_deref() == body.as_deref().map(str::as_bytes) {
                    continue;
                }
                let expected = self
                    .expected
                    .get(rel)
                    .context("Missing previous finding digest")?;
                ensure!(
                    current.as_deref().map(records::digest) == *expected,
                    "Finding changed during commit: {rel}"
                );
            }
            if let Some(text) = body {
                publish(&path, text.as_bytes())?;
            } else if read_file(&path)?.is_some() {
                fs::remove_file(path)?;
            }
        }
        if let Some(Some(text)) = self.files.get("review.json") {
            publish(&dir.join("review.json"), text.as_bytes())?;
        }
        Ok(())
    }
}

fn recover(dir: &Path) -> Result<()> {
    let path = dir.join(".pending.json");
    if !path.try_exists()? {
        return Ok(());
    }
    // Concurrent readers share the checkout lock. Serialize recovery separately.
    use std::os::unix::fs::OpenOptionsExt;
    let guard = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    ensure!(guard.metadata()?.is_file(), "Invalid pending transaction");
    guard.lock()?;
    if let Some(bytes) = read_file(&path)? {
        let changes: Changes = serde_json::from_slice(&bytes)?;
        changes.apply(dir)?;
        fs::remove_file(path)?;
    }
    Ok(())
}

#[test]
fn recovery_resumes_interrupted_publish_and_rejects_traversal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let pending = dir.join(".pending.json");
    let mut changes = Changes::default();
    let rel = "runs/one/bugs/a.md";
    changes.markdown(dir, rel, None, Some("saved".into()))?;
    changes.json(dir, "review.json", &json!({"latest":{"bugs":"one"}}))?;
    fs::write(&pending, serde_json::to_vec(&changes)?)?;
    fs::write(dir.join(rel), "external edit")?;
    assert!(recover(dir).is_err());
    assert_eq!(fs::read_to_string(dir.join(rel))?, "external edit");
    assert!(!dir.join("review.json").exists());
    fs::write(dir.join(rel), "saved")?;
    recover(dir)?;
    assert!(!pending.exists());
    assert!(dir.join("review.json").is_file());
    assert!(destination(dir, "runs/../review.json").is_err());
    assert!(destination(dir, "runs/one/../a.md").is_err());
    Ok(())
}
