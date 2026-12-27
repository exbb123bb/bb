mod acp;
mod agy;
mod claude;
mod codex;
mod error;
pub(crate) mod models;
mod process;
mod stdio_rpc;
pub(crate) mod usage;

use crate::domain::{Agent, Runner};
use anyhow::{Result, bail};
use nix::sys::signal::Signal;
use serde_json::Value;
use std::os::unix::process::ExitStatusExt;
use tokio_util::sync::CancellationToken;

struct Invocation {
    args: Vec<String>,
    input: String,
    // Keep the schema file alive until the provider process exits.
    schema_dir: Option<tempfile::TempDir>,
}

pub struct Request {
    pub prompt: String,
    pub schema: Value,
    pub editing: bool,
    pub strategy: SessionStrategy,
    pub patch_dir: Option<String>,
    pub force_cli: bool,
    pub cancel: CancellationToken,
}

pub enum SessionStrategy {
    Fresh,
    Fork(String),
    Resume(String),
}

impl SessionStrategy {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Fork(_) => "fork",
            Self::Resume(_) => "resume",
        }
    }

    fn parent(&self) -> Option<&str> {
        match self {
            Self::Fresh => None,
            Self::Fork(id) | Self::Resume(id) => Some(id),
        }
    }
}

#[derive(Clone)]
pub struct Provider {
    repo: String,
    runner: String,
    model: String,
    effort: String,
    review: bool,
    can_fork: bool,
    acp: Option<acp::Client>,
}

fn append(args: &mut Vec<String>, items: &[&str]) {
    args.extend(items.iter().map(|item| (*item).to_owned()));
}

pub fn model_args(agent: &Agent) -> Result<Vec<String>> {
    options(&agent.runner, &agent.model, &agent.effort)
}

pub fn efforts(runner: &str) -> &'static [&'static str] {
    match Runner::parse(runner) {
        Some(Runner::Claude) => &["low", "medium", "high", "xhigh", "max"],
        Some(Runner::Agy) => &["none", "low", "medium", "high", "xhigh", "max"],
        Some(Runner::Codex) => &[
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ],
        None => &[],
    }
}

fn options(runner: &str, model: &str, effort: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    if !model.is_empty() {
        append(&mut args, &["--model", model]);
    }
    if effort.is_empty() {
        return Ok(args);
    }
    if !efforts(runner).contains(&effort) {
        bail!("Invalid effort for {runner}: {effort}");
    }
    if Runner::parse(runner) == Some(Runner::Codex) {
        append(
            &mut args,
            &["-c", &format!("model_reasoning_effort=\"{effort}\"")],
        );
    } else {
        append(&mut args, &["--effort", effort]);
    }
    Ok(args)
}

pub fn session_args(agent: &Agent, prompt: &str) -> Result<Vec<String>> {
    let mut args = vec![agent.runner.clone()];
    args.extend(model_args(agent)?);
    let prompt_flag = if Runner::parse(&agent.runner) == Some(Runner::Agy) {
        "-i"
    } else {
        "--"
    };
    append(&mut args, &[prompt_flag, prompt]);
    Ok(args)
}

impl Provider {
    pub async fn new(repo: &str, agent: &Agent, review: bool) -> Self {
        let runner_kind = Runner::parse(&agent.runner);
        let acp = if review && runner_kind == Some(Runner::Agy) {
            acp::Client::new(repo).await.ok()
        } else {
            None
        };
        let probe: Option<(&[&str], &str)> = match runner_kind {
            Some(Runner::Codex) => Some((&["exec", "fork", "--help"], "--output-schema")),
            Some(Runner::Claude) => Some((&["--help"], "--fork-session")),
            _ => None,
        };
        let can_fork = if let Some((args, flag)) = probe.filter(|_| review) {
            process::supports(&agent.runner, repo, args, flag).await
        } else {
            acp.is_some()
        };
        Self {
            repo: repo.into(),
            runner: agent.runner.clone(),
            model: agent.model.clone(),
            effort: agent.effort.clone(),
            review,
            can_fork,
            acp,
        }
    }

    pub fn can_fork(&self) -> bool {
        self.can_fork
    }

    pub fn acp(&self) -> bool {
        self.acp.is_some()
    }

    pub fn needs_patch_dir(&self) -> bool {
        Runner::parse(&self.runner) == Some(Runner::Agy)
    }

    pub async fn generate(&self, req: Request, usage: &mut Value) -> Result<Value> {
        if req.cancel.is_cancelled() {
            bail!("Cancelled");
        }
        let model = options(&self.runner, &self.model, &self.effort)?;
        if let Some(acp) = self.acp.as_ref().filter(|_| !req.force_cli && !req.editing) {
            return acp.generate(&self.model, &self.effort, req, usage).await;
        }

        let runner =
            Runner::parse(&self.runner).ok_or_else(|| anyhow::anyhow!("Unknown runner"))?;
        let Invocation {
            args,
            input,
            schema_dir,
        } = match runner {
            Runner::Claude => claude::command(&req, model),
            Runner::Codex => codex::command(&req, model, self.review).await?,
            Runner::Agy => agy::command(&req, model),
        };
        let process::Output {
            status,
            out,
            err: tail,
        } = process::run(&self.runner, &self.repo, args, input, &req.cancel).await?;
        drop(schema_dir);
        let out = String::from_utf8_lossy(&out);
        let rows: Vec<Value> = out
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        *usage = report(runner, &rows);
        if req.cancel.is_cancelled() {
            bail!("Cancelled");
        }
        let status = status?;
        if !status.success() {
            let detail = match runner {
                Runner::Claude => claude::error(&out).unwrap_or(tail),
                Runner::Codex if self.review => codex::error(&rows).unwrap_or(tail),
                _ => tail,
            };
            let detail = error::failure_detail(&detail);
            let exit = status
                .signal()
                .and_then(|signal| Signal::try_from(signal).ok())
                .map(|signal| signal.to_string())
                .unwrap_or_else(|| format!("exit {}", status.code().unwrap_or_default()));
            let detail = if detail.is_empty() {
                detail
            } else {
                format!(": {detail}")
            };
            bail!("{} {exit}{detail}", self.runner);
        }
        match runner {
            Runner::Claude => claude::result(&out),
            Runner::Codex => codex::result(&out, &rows, self.review),
            Runner::Agy => agy::result(&rows),
        }
    }
}

fn report(runner: Runner, rows: &[Value]) -> Value {
    match runner {
        Runner::Codex => codex::report(rows),
        Runner::Claude => claude::report(rows),
        Runner::Agy => agy::report(rows),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_codex_turns_and_claude_cache_tokens() {
        assert_eq!(
            report(
                Runner::Codex,
                &[
                    json!({"type": "thread.started", "thread_id": "t"}),
                    json!({"type": "turn.completed", "usage": {"input_tokens": 20, "cached_input_tokens": 5}}),
                    json!({"type": "turn.completed", "usage": {"input_tokens": 10, "output_tokens": 4}}),
                ]
            ),
            json!({"sessionId":"t","input":30,"cached":5,"output":4})
        );
        assert_eq!(
            report(
                Runner::Claude,
                &[
                    json!({"usage":{"input_tokens":12,"cache_creation_input_tokens":3,"cache_read_input_tokens":5}})
                ]
            ),
            json!({"input":20,"cached":5})
        );
    }

    #[test]
    fn model_and_session_args_validate_efforts_and_runner_flags() {
        assert!(efforts("unknown").is_empty());

        let claude = Agent {
            runner: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
        };
        assert_eq!(
            model_args(&claude).unwrap(),
            vec!["--model", "opus", "--effort", "high"]
        );
        assert_eq!(
            session_args(&claude, "fix it").unwrap(),
            vec![
                "claude", "--model", "opus", "--effort", "high", "--", "fix it"
            ]
        );

        let agy = Agent {
            runner: "agy".into(),
            model: String::new(),
            effort: "none".into(),
        };
        assert_eq!(
            session_args(&agy, "fix it").unwrap(),
            vec!["agy", "--effort", "none", "-i", "fix it"]
        );

        let codex = Agent {
            runner: "codex".into(),
            model: "o3".into(),
            effort: "ultra".into(),
        };
        assert_eq!(
            session_args(&codex, "fix it").unwrap(),
            vec![
                "codex",
                "--model",
                "o3",
                "-c",
                "model_reasoning_effort=\"ultra\"",
                "--",
                "fix it",
            ]
        );

        assert_eq!(
            options("claude", "", "none").unwrap_err().to_string(),
            "Invalid effort for claude: none"
        );
        assert_eq!(
            options("agy", "", "ultra").unwrap_err().to_string(),
            "Invalid effort for agy: ultra"
        );
        assert_eq!(
            options("unknown", "m", "high").unwrap_err().to_string(),
            "Invalid effort for unknown: high"
        );
        assert_eq!(options("unknown", "", "").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn report_handles_agy_conversation_id_and_claude_cost_and_null_usage() {
        assert_eq!(
            report(
                Runner::Agy,
                &[
                    json!({"event": "init", "conversation_id": "conv-1"}),
                    json!({
                        "event": "result",
                        "result": {
                            "usage": {
                                "input_tokens": 100,
                                "cached_input_tokens": 40,
                                "output_tokens": 12
                            }
                        }
                    }),
                ]
            ),
            json!({"sessionId": "conv-1", "input": 100, "cached": 40, "output": 12})
        );

        assert_eq!(
            report(
                Runner::Claude,
                &[json!({"session_id": "s-1", "total_cost_usd": 0.42, "usage": null})]
            ),
            json!({"sessionId": "s-1", "cost": 0.42})
        );
    }
}
