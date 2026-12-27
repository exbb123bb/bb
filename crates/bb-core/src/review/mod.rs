mod plan;
mod prompt;
mod reconcile;
mod schema;

use crate::domain::{Context, now};
use crate::providers::{Provider, Request, SessionStrategy};
use crate::reviewers::Reviewer;
use anyhow::{Result, bail};
pub(crate) use plan::is_reviewer_eligible;
use plan::{Job, prepare, reserve, should_skip_reviewer, signature_with_cache};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const WARMUP_TIMEOUT: u64 = 120_000;

pub fn current_with_cache(
    ctx: &Context,
    reviewer: &Reviewer,
    hash: &str,
    config: &str,
    diff_paths: &[String],
    adr_cache: &crate::adr::AdrCache,
) -> bool {
    hash == ctx.hash && config == signature_with_cache(ctx, reviewer, diff_paths, adr_cache)
}

pub fn signature_for_diff(
    agent: &crate::domain::Agent,
    reviewer: &Reviewer,
    diff_paths: &[String],
    adr_cache: &crate::adr::AdrCache,
) -> String {
    let adr_fp = adr_cache.fingerprint(diff_paths);
    plan::signature_for_adr(agent, reviewer, &adr_fp)
}

struct Batch {
    ctx: Context,
    id: String,
    started_at: u64,
    provider: Provider,
}

struct Attempt<'a> {
    name: &'a str,
    prompt: String,
    schema: Value,
    strategy: SessionStrategy,
    patch_dir: Option<&'a TempDir>,
    force_cli: bool,
}

impl Batch {
    async fn attempt(
        &self,
        attempt: Attempt<'_>,
        check: impl Fn() -> Result<()>,
    ) -> Result<(Value, Option<String>)> {
        check()?;
        let kind = attempt.strategy.kind();
        let metadata = json!({
            "batch": self.id,
            "batchStartedAt": self.started_at,
            "name": attempt.name,
            "runner": self.ctx.agent.runner,
            "model": self.ctx.agent.model,
            "attempt": kind
        });
        let cancel = CancellationToken::new();
        let request = Request {
            prompt: attempt.prompt,
            schema: attempt.schema,
            editing: false,
            strategy: attempt.strategy,
            patch_dir: attempt
                .patch_dir
                .map(|dir| dir.path().to_string_lossy().into_owned()),
            force_cli: attempt.force_cli,
            cancel: cancel.clone(),
        };
        let mut usage = Value::Null;
        let (output, cancelled) = {
            let future = self.provider.generate(request, &mut usage);
            tokio::pin!(future);
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            loop {
                tokio::select! {
                    result = &mut future => break (result, false),
                    _ = interval.tick() => {
                        if let Err(error) = check() {
                            cancel.cancel();
                            let _ = tokio::time::timeout(Duration::from_secs(2), &mut future).await;
                            break (Err(error), true);
                        }
                    }
                }
            }
        };
        let id = usage["sessionId"].as_str().map(str::to_owned);
        let recording = self.record_usage(metadata, usage);
        if !cancelled {
            recording?;
        }
        Ok((output?, id))
    }

    fn record_usage(&self, mut row: Value, usage: Value) -> Result<()> {
        let Some(fields) = usage.as_object() else {
            return Ok(());
        };
        row["time"] = json!(now());
        row.as_object_mut().unwrap().extend(fields.clone());
        self.ctx.store.record_review_usage(&row)
    }

    fn patches(&self, prefix: &str) -> Result<Option<TempDir>> {
        self.provider
            .needs_patch_dir()
            .then(|| tempfile::Builder::new().prefix(prefix).tempdir())
            .transpose()
            .map_err(Into::into)
    }

    async fn warmup(&self, jobs: &[Job]) -> Result<Option<String>> {
        let leases: Vec<_> = jobs.iter().map(|job| &job.lease).collect();
        self.ctx.store.review_phase(&leases, "Warming up")?;
        let dir = self.patches("bb-warmup-")?;
        let read = prompt::source(&self.ctx, &jobs[0], false, dir.as_ref())?;
        let deadline = now() + WARMUP_TIMEOUT;
        let check = || {
            if now() >= deadline {
                bail!("Warm-up timed out");
            }
            if !self.ctx.store.any_review_active(&leases)? {
                bail!("Cancelled");
            }
            Ok(())
        };
        let (_, session) = self
            .attempt(
                Attempt {
                    name: "warm-up",
                    prompt: prompt::warmup_prompt(&read),
                    schema: json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["summary"],
                        "properties": {"summary": {"type": "string"}}
                    }),
                    strategy: SessionStrategy::Fresh,
                    patch_dir: dir.as_ref(),
                    force_cli: false,
                },
                check,
            )
            .await?;
        Ok(session)
    }

    async fn review_attempt(
        &self,
        job: &Job,
        strategy: SessionStrategy,
        incremental: bool,
        force_cli: bool,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let dir = self.patches("bb-patches-")?;
        let ctx = &self.ctx;
        let read = prompt::source(ctx, job, incremental, dir.as_ref())?;
        let (output, session) = self
            .attempt(
                Attempt {
                    name: job.name(),
                    prompt: prompt::review_prompt(ctx, job, incremental, &read),
                    schema: schema::review(job.reviewer.sections.as_deref()),
                    strategy,
                    patch_dir: dir.as_ref(),
                    force_cli,
                },
                || job.check(ctx),
            )
            .await?;
        Ok((
            schema::validate(output, job.reviewer.sections.as_deref())?,
            session,
        ))
    }

    async fn review(&self, job: &Job, fork: Option<String>) -> Result<()> {
        let ctx = &self.ctx;
        if let Some(error) = job
            .reviewer
            .sections_error
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            bail!("{error}");
        }
        if should_skip_reviewer(ctx, job.name(), &job.exclude) {
            return reconcile::save(ctx, job, Vec::new(), None);
        }
        if !ctx.store.review_phase(&[&job.lease], "Reviewing")? {
            bail!("Cancelled or timed out");
        }
        let incremental = job.since.is_some();
        let strategy = fork
            .map(SessionStrategy::Fork)
            .or_else(|| job.resume.clone().map(SessionStrategy::Resume))
            .unwrap_or(SessionStrategy::Fresh);
        let fresh = matches!(strategy, SessionStrategy::Fresh);
        let (comments, session) = match self.review_attempt(job, strategy, incremental, false).await
        {
            Ok(result) => result,
            Err(error) => {
                job.check(ctx)?;
                if fresh && !self.provider.acp() {
                    return Err(error);
                }
                let _ = ctx
                    .store
                    .review_phase(&[&job.lease], "Retrying fresh session");
                self.review_attempt(
                    job,
                    SessionStrategy::Fresh,
                    job.resume.is_none() && incremental,
                    self.provider.acp(),
                )
                .await?
            }
        };
        reconcile::save(ctx, job, comments, session)
    }
}

fn launch(tasks: &mut JoinSet<Vec<(String, String)>>, batch: Arc<Batch>, jobs: Vec<Job>) {
    tasks.spawn(async move {
        let fork = if jobs.len() > 1 {
            batch.warmup(&jobs).await.ok().flatten()
        } else {
            None
        };
        let mut reviewers = JoinSet::new();
        for job in jobs {
            let fork = fork.clone();
            let batch = batch.clone();
            reviewers.spawn(async move {
                batch.review(&job, fork).await.err().map(|error| {
                    let _ = batch.ctx.store.fail_review(&job.lease, &error.to_string());
                    (job.reviewer.display_name.clone(), error.to_string())
                })
            });
        }
        let mut errors = Vec::new();
        while let Some(result) = reviewers.join_next().await {
            match result {
                Ok(Some(error)) => errors.push(error),
                Ok(None) => {}
                Err(error) => errors.push(("Review".into(), error.to_string())),
            }
        }
        errors
    });
}

pub async fn run(ctx: &Context, reviewers: Vec<Reviewer>, force: bool) -> Result<Vec<String>> {
    let started_at = now();
    let id = format!(
        "{}-{}",
        chrono::DateTime::from_timestamp_millis(started_at as i64)
            .unwrap()
            .format("%Y%m%d-%H%M%S"),
        Uuid::new_v4().simple()
    );
    let jobs = reserve(ctx, reviewers, force, &id, started_at)?;
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let reservations: Vec<_> = jobs.iter().map(|job| job.lease.clone()).collect();
    let has_paths = jobs
        .iter()
        .any(|job| !should_skip_reviewer(ctx, job.name(), &job.exclude));
    let provider = Provider::new(&ctx.target.repo, &ctx.agent, has_paths).await;
    let batch = Arc::new(Batch {
        ctx: ctx.clone(),
        id,
        started_at,
        provider,
    });
    let mut groups = BTreeMap::<Vec<String>, Vec<Job>>::new();
    let mut tasks = JoinSet::new();
    for mut job in jobs {
        prepare(ctx, &mut job);
        if batch.provider.can_fork()
            && job.resume.is_none()
            && job.reviewer.sections_error.is_none()
            && !should_skip_reviewer(ctx, job.name(), &job.exclude)
        {
            let mut exclude = job.exclude.clone();
            exclude.sort();
            groups.entry(exclude).or_default().push(job);
        } else {
            launch(&mut tasks, batch.clone(), vec![job]);
        }
    }
    for (_, group) in groups {
        launch(&mut tasks, batch.clone(), group);
    }
    let mut errors = BTreeMap::<String, Vec<String>>::new();
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(failures) => {
                for (name, error) in failures {
                    errors.entry(error).or_default().push(name);
                }
            }
            Err(error) => errors
                .entry(error.to_string())
                .or_default()
                .push("Review".into()),
        }
    }
    ctx.store.finalize_review_jobs(&reservations)?;
    Ok(errors
        .into_iter()
        .map(|(error, mut names)| {
            names.sort();
            format!("{}: {error}", names.join(", "))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_requires_unique_ids_and_exact_nonempty_review_sections() {
        let labels = ["First Change".to_owned(), "When / Impact".to_owned()];
        let expected = json!(["first_change", "when_impact"]);
        let schema = schema::review(Some(&labels));
        assert_eq!(
            schema["properties"]["comments"]["items"]["properties"]["sections"]["required"],
            expected
        );
        let mut comment = json!({
            "id":"abcdef12","file":"x.rs","line":2,"title":"Bad value",
            "kind":"bug","severity":"major","suggestion":null,
            "sections":{"first_change":"Reading it","when_impact":"In the loop"}
        });
        assert!(schema::validate(json!({"comments":[comment]}), Some(&labels)).is_ok());
        assert!(schema::validate(json!({"comments":[comment,comment]}), Some(&labels)).is_err());
        comment["sections"]["extra"] = json!("Extra");
        assert!(schema::validate(json!({"comments":[comment]}), Some(&labels)).is_err());
        comment["sections"].as_object_mut().unwrap().remove("extra");
        comment["sections"]["first_change"] = json!(" ");
        assert!(schema::validate(json!({"comments":[comment]}), Some(&labels)).is_err());
    }
}
