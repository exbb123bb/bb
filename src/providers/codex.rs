use super::{Invocation, Request, append};
use anyhow::{Context, Result};
use serde_json::{Value, json};
pub(super) async fn command(req: &Request, model: Vec<String>, review: bool) -> Result<Invocation> {
    let schema = req.schema.to_string();
    let sandbox = if req.editing {
        "workspace-write"
    } else {
        "read-only"
    };
    let parent = req.strategy.parent();
    let mut args = Vec::new();
    let dir = tempfile::Builder::new().prefix("bb-review-").tempdir()?;
    let path = dir.path().join("schema.json");
    std::fs::write(&path, &schema)?;
    if !req.editing && review {
        append(&mut args, &["-a", "never"]);
    }
    if parent.is_some() {
        append(&mut args, &["-c", "sandbox_mode=\"read-only\""]);
    }
    append(&mut args, &["exec"]);
    if parent.is_some() {
        append(&mut args, &[req.strategy.kind()]);
    }
    if review {
        append(&mut args, &["--json"]);
    }
    if parent.is_none() {
        append(&mut args, &["--sandbox", sandbox]);
    }
    append(
        &mut args,
        &[
            "--output-schema",
            path.to_str().context("Invalid schema path")?,
        ],
    );
    args.extend(model);
    if let Some(parent) = parent {
        args.push(parent.into());
    }
    args.push("-".into());

    Ok(Invocation {
        args,
        input: req.prompt.clone(),
        schema_dir: Some(dir),
    })
}
pub(super) fn error(rows: &[Value]) -> Option<String> {
    rows.iter()
        .rev()
        .find(|row| row["type"] == "error")
        .and_then(|row| row["message"].as_str())
        .or_else(|| {
            rows.iter()
                .rev()
                .find(|row| row["type"] == "turn.failed")
                .and_then(|row| row["error"]["message"].as_str())
        })
        .map(str::to_owned)
}
pub(super) fn result(out: &str, rows: &[Value], review: bool) -> Result<Value> {
    let text = review
        .then(|| {
            rows.iter()
                .rev()
                .find(|row| row["item"]["type"] == "agent_message")
                .and_then(|row| row["item"]["text"].as_str())
        })
        .flatten()
        .unwrap_or(out);
    Ok(serde_json::from_str(text)?)
}
pub(super) fn report(rows: &[Value]) -> Value {
    let mut report = json!({});
    if let Some(id) = rows
        .iter()
        .find(|row| row["type"] == "thread.started")
        .and_then(|row| row.get("thread_id"))
    {
        report["sessionId"] = id.clone();
    }
    let usage: Vec<_> = rows
        .iter()
        .filter(|row| row["type"] == "turn.completed" && !row["usage"].is_null())
        .collect();
    if !usage.is_empty() {
        for (field, key) in [
            ("input", "input_tokens"),
            ("cached", "cached_input_tokens"),
            ("output", "output_tokens"),
        ] {
            report[field] = json!(
                usage
                    .iter()
                    .map(|row| row["usage"][key].as_u64().unwrap_or(0))
                    .sum::<u64>()
            );
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::SessionStrategy;
    use tokio_util::sync::CancellationToken;

    fn request(editing: bool, strategy: SessionStrategy) -> Request {
        Request {
            prompt: "Check code".into(),
            schema: json!({"type": "object", "required": ["comments"]}),
            editing,
            strategy,
            patch_dir: None,
            force_cli: false,
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn command_builds_flags_and_manages_schema_file_lifecycle() {
        // Fresh read-only review
        let inv = command(
            &request(false, SessionStrategy::Fresh),
            vec!["--model".into(), "o3".into()],
            true,
        )
        .await
        .unwrap();
        let schema_path = inv.schema_dir.as_ref().unwrap().path().join("schema.json");
        assert_eq!(
            std::fs::read_to_string(&schema_path).unwrap(),
            "{\"type\":\"object\",\"required\":[\"comments\"]}"
        );
        assert_eq!(
            inv.args,
            vec![
                "-a",
                "never",
                "exec",
                "--json",
                "--sandbox",
                "read-only",
                "--output-schema",
                schema_path.to_str().unwrap(),
                "--model",
                "o3",
                "-",
            ]
        );
        assert_eq!(inv.input, "Check code");
        drop(inv);
        assert!(!schema_path.exists());

        // Editing non-review (headless fix)
        let fix_inv = command(&request(true, SessionStrategy::Fresh), vec![], false)
            .await
            .unwrap();
        assert!(!fix_inv.args.iter().any(|a| a == "-a"));
        assert!(!fix_inv.args.iter().any(|a| a == "--json"));
        assert!(
            fix_inv
                .args
                .windows(2)
                .any(|w| w == ["--sandbox", "workspace-write"])
        );

        // Fork review
        let fork_inv = command(
            &request(false, SessionStrategy::Fork("thread-1".into())),
            vec![],
            true,
        )
        .await
        .unwrap();
        assert!(
            fork_inv
                .args
                .windows(2)
                .any(|w| w == ["-c", "sandbox_mode=\"read-only\""])
        );
        assert!(fork_inv.args.windows(2).any(|w| w == ["exec", "fork"]));
        assert!(!fork_inv.args.iter().any(|a| a == "--sandbox"));
        assert_eq!(
            &fork_inv.args[fork_inv.args.len() - 2..],
            &["thread-1", "-"]
        );

        // Resume review
        let resume_inv = command(
            &request(false, SessionStrategy::Resume("thread-2".into())),
            vec![],
            true,
        )
        .await
        .unwrap();
        assert!(resume_inv.args.windows(2).any(|w| w == ["exec", "resume"]));
        assert_eq!(
            &resume_inv.args[resume_inv.args.len() - 2..],
            &["thread-2", "-"]
        );
    }

    #[test]
    fn error_prefers_last_error_event_then_turn_failed() {
        let rows = vec![
            json!({"type": "turn.failed", "error": {"message": "turn boom"}}),
            json!({"type": "error", "message": "first error"}),
            json!({"type": "error", "message": "last error"}),
        ];
        assert_eq!(error(&rows), Some("last error".into()));

        let turn_only = vec![
            json!({"type": "turn.failed", "error": {"message": "first fail"}}),
            json!({"type": "turn.failed", "error": {"message": "second fail"}}),
        ];
        assert_eq!(error(&turn_only), Some("second fail".into()));

        assert_eq!(error(&[json!({"type": "thread.started"})]), None);
    }

    #[test]
    fn result_picks_last_agent_message_or_falls_back_to_raw_output() {
        let rows = vec![
            json!({"item": {"type": "agent_message", "text": "{\"step\":1}"}}),
            json!({"item": {"type": "reasoning", "text": "thinking"}}),
            json!({"item": {"type": "agent_message", "text": "{\"step\":2}"}}),
        ];
        assert_eq!(result("raw", &rows, true).unwrap(), json!({"step": 2}));
        assert_eq!(
            result("{\"raw\":true}", &rows, false).unwrap(),
            json!({"raw": true})
        );
        assert_eq!(
            result("{\"fallback\":true}", &[], true).unwrap(),
            json!({"fallback": true})
        );
        assert!(result("not json", &[], true).is_err());
    }

    #[test]
    fn report_handles_empty_rows_null_usage_and_multi_turn_sums() {
        assert_eq!(report(&[]), json!({}));

        assert_eq!(
            report(&[json!({"type": "thread.started", "thread_id": "t1"})]),
            json!({"sessionId": "t1"})
        );

        assert_eq!(
            report(&[
                json!({"type": "thread.started", "thread_id": "t2"}),
                json!({"type": "turn.completed", "usage": null}),
            ]),
            json!({"sessionId": "t2"})
        );

        assert_eq!(
            report(&[
                json!({"type": "thread.started", "thread_id": "t3"}),
                json!({"type": "turn.completed", "usage": {"input_tokens": 10, "cached_input_tokens": 3, "output_tokens": 2}}),
                json!({"type": "turn.completed", "usage": {"input_tokens": 5, "output_tokens": 8}}),
            ]),
            json!({"sessionId": "t3", "input": 15, "cached": 3, "output": 10})
        );
    }
}
