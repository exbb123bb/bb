mod report;
mod selection;

pub use selection::queued;

use crate::{
    domain::Choose,
    domain::{Context, now},
    findings::untracked,
    providers::{Provider, Request, SessionStrategy, session_args},
    store::{Store, claims, findings},
};
use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time,
};
use tokio_util::sync::CancellationToken;

const LEASE: u64 = 240_000;

struct Lease {
    id: String,
    items: Vec<Value>,
}

fn reserve(ctx: &Context, choice: &Choose, launch: Option<&str>) -> Result<Option<Lease>> {
    let unavailable = untracked(&ctx.store, &ctx.target.repo)?;
    ctx.store.write(|conn, comparison| {
        claims::require_available(conn, comparison)?;
        let mut candidates = findings(conn, comparison)?;
        for item in &mut candidates {
            item.annotate(&ctx.hash, &unavailable);
        }
        let candidates: Vec<Value> = candidates
            .into_iter()
            .map(serde_json::to_value)
            .collect::<serde_json::Result<_>>()?;
        if let Some(token) = launch {
            crate::store::launches::started(conn, token, &ctx.target.scope(), "fix")?;
            selection::verify_queue(&candidates, &choice.selection.ids)?;
        }
        let items = selection::select(candidates, choice)?;
        if items.is_empty() {
            return Ok(None);
        }
        let id = uuid::Uuid::new_v4().to_string();
        claims::insert(conn, comparison, &id, now() + LEASE, &items)?;
        Ok(Some(Lease { id, items }))
    })
}

fn prompt(ctx: &Context, job: &Lease, headless: bool) -> String {
    report::prompt_text(ctx.target.mode, &job.items, headless)
}

pub fn claim(ctx: &Context, choice: &Choose) -> Result<Value> {
    let Some(job) = reserve(ctx, choice, None)? else {
        return Ok(json!({"id": null, "items": []}));
    };
    Ok(json!({"id": job.id, "items": job.items, "prompt": prompt(ctx, &job, false)}))
}

pub fn finish(store: &Store, id: &str, sent: bool) -> Result<Value> {
    claims::complete(store, id, sent.then_some("fixing"), &HashSet::new())?;
    Ok(json!({"id": id, "status": if sent { "sent" } else { "cancelled" }}))
}

async fn execute(
    ctx: &Context,
    job: &Lease,
    headless: bool,
    cancel: CancellationToken,
) -> Result<Value> {
    let text = prompt(ctx, job, headless);
    if !headless {
        let args = session_args(&ctx.agent, &text)?;
        let mut child = tokio::process::Command::new(&args[0])
            .args(&args[1..])
            .current_dir(&ctx.target.repo)
            .env_remove("CLAUDECODE")
            .kill_on_drop(true)
            .spawn()?;
        let status = tokio::select! {
            result = child.wait() => result?,
            _ = cancel.cancelled() => {
                child.kill().await?;
                bail!("Fix cancelled")
            }
        };
        ensure!(
            status.success(),
            "{} exit {}",
            ctx.agent.runner,
            status
                .code()
                .map_or_else(|| status.to_string(), |c| c.to_string())
        );
        return Ok(Value::Null);
    }
    Provider::new(&ctx.target.repo, &ctx.agent, false)
        .await
        .generate(
            Request {
                prompt: text,
                schema: report::schema(),
                editing: true,
                strategy: SessionStrategy::Fresh,
                patch_dir: None,
                force_cli: true,
                cancel,
            },
            &mut Value::Null,
        )
        .await
}

async fn supervise(ctx: &Context, job: &Lease, headless: bool, timeout: Duration) -> Result<Value> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let cancel = CancellationToken::new();
    let task = execute(ctx, job, headless, cancel.clone());
    tokio::pin!(task);
    let deadline = time::sleep(timeout);
    tokio::pin!(deadline);
    let mut renewal = time::interval(Duration::from_secs(30));
    renewal.tick().await;
    let failure = loop {
        tokio::select! {
            result = &mut task => return result,
            _ = term.recv() => break anyhow!("Fix cancelled"),
            _ = interrupt.recv() => break anyhow!("Fix cancelled"),
            _ = &mut deadline, if headless => break anyhow!("{} timed out", ctx.agent.runner),
            _ = renewal.tick() => {
                if let Err(err) = claims::renew(&ctx.store, &job.id, LEASE) {
                    break err
                }
            }
        }
    };
    cancel.cancel();
    let _ = task.await;
    Err(failure)
}

pub async fn run(
    ctx: &Context,
    choice: &Choose,
    headless: bool,
    seconds: u64,
    launch: Option<&str>,
) -> Result<(Value, bool)> {
    let Some(job) = reserve(ctx, choice, launch)? else {
        return Ok((json!({"outcomes": [], "tests": ""}), true));
    };
    let id = &job.id;
    let timeout = Duration::from_secs(seconds);
    let result = supervise(ctx, &job, headless, timeout)
        .await
        .and_then(|value| {
            let done = if headless {
                report::validate(&value, &job.items)?
            } else {
                HashSet::new()
            };
            claims::complete(&ctx.store, id, Some("queued"), &done)?;
            Ok((value, !headless || done.len() == job.items.len()))
        });
    if result.is_err() {
        let _ = claims::complete(
            &ctx.store,
            id,
            headless.then_some("queued"),
            &HashSet::new(),
        );
    }
    result
}
