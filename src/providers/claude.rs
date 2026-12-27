use super::{Invocation, Request, SessionStrategy, append};
use anyhow::{Result, anyhow};
use serde_json::Value;

pub(super) fn command(req: &Request, model: Vec<String>) -> Invocation {
    let schema = req.schema.to_string();
    let parent = req.strategy.parent();
    let mut args = Vec::new();
    append(&mut args, &["-p"]);
    if !req.editing {
        append(&mut args, &["--safe-mode"]);
    }
    append(
        &mut args,
        &[
            "--disable-slash-commands",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--permission-mode",
            if req.editing {
                "acceptEdits"
            } else {
                "dontAsk"
            },
            "--output-format",
            "json",
            "--json-schema",
            &schema,
        ],
    );
    if !req.editing {
        append(
            &mut args,
            &[
                "--tools",
                "Read,Grep,Glob,Bash",
                "--allowedTools",
                "Read,Grep,Glob,Bash(bb diff:*)",
            ],
        );
    }
    if let Some(parent) = parent {
        append(&mut args, &["--resume", parent]);
    }
    if matches!(req.strategy, SessionStrategy::Fork(_)) {
        args.push("--fork-session".into());
    }
    args.extend(model);

    Invocation {
        args,
        input: req.prompt.clone(),
        schema_dir: None,
    }
}

pub(super) fn error(out: &str) -> Option<String> {
    serde_json::from_str::<Value>(out)
        .ok()
        .and_then(|row| {
            row["result"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    row["errors"].as_array().map(|errors| {
                        errors
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                })
        })
        .filter(|s| !s.is_empty())
}
pub(super) fn result(out: &str) -> Result<Value> {
    serde_json::from_str::<Value>(out)?
        .get("structured_output")
        .cloned()
        .ok_or_else(|| anyhow!("Claude did not return structured_output"))
}

pub(super) fn report(rows: &[Value]) -> Value {
    let mut report = serde_json::json!({});
    let last = rows.last().unwrap_or(&Value::Null);
    let usage = &last["usage"];
    let id = [&last["session_id"], &last["conversation_id"]]
        .into_iter()
        .chain(rows.iter().map(|row| &row["conversation_id"]))
        .find(|id| !id.is_null());
    for (field, value) in [
        ("sessionId", id.unwrap_or(&Value::Null)),
        (
            "cached",
            usage
                .get("cache_read_input_tokens")
                .filter(|v| !v.is_null())
                .unwrap_or(&usage["cached_input_tokens"]),
        ),
        ("output", &usage["output_tokens"]),
        ("cost", &last["total_cost_usd"]),
    ] {
        if !value.is_null() {
            report[field] = value.clone();
        }
    }
    if !usage.is_null() {
        report["input"] = serde_json::json!(
            [
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens"
            ]
            .iter()
            .map(|key| usage[key].as_u64().unwrap_or(0))
            .sum::<u64>()
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    fn request(editing: bool, strategy: SessionStrategy) -> Request {
        Request {
            prompt: "Review this".into(),
            schema: json!({"type": "object"}),
            editing,
            strategy,
            patch_dir: None,
            force_cli: false,
            cancel: CancellationToken::new(),
        }
    }

    #[test]
    fn command_sets_read_only_security_flags_when_not_editing() {
        let inv = command(
            &request(false, SessionStrategy::Fresh),
            vec!["--model".into(), "opus".into()],
        );
        assert_eq!(inv.input, "Review this");
        assert!(inv.schema_dir.is_none());
        assert_eq!(
            inv.args,
            vec![
                "-p",
                "--safe-mode",
                "--disable-slash-commands",
                "--strict-mcp-config",
                "--mcp-config",
                "{\"mcpServers\":{}}",
                "--permission-mode",
                "dontAsk",
                "--output-format",
                "json",
                "--json-schema",
                "{\"type\":\"object\"}",
                "--tools",
                "Read,Grep,Glob,Bash",
                "--allowedTools",
                "Read,Grep,Glob,Bash(bb diff:*)",
                "--model",
                "opus",
            ]
        );
    }

    #[test]
    fn command_enables_accept_edits_and_omits_read_only_flags_when_editing() {
        let inv = command(&request(true, SessionStrategy::Fresh), vec![]);
        assert!(
            inv.args
                .windows(2)
                .any(|w| w == ["--permission-mode", "acceptEdits"])
        );
        assert!(!inv.args.iter().any(|a| a == "--safe-mode"));
        assert!(!inv.args.iter().any(|a| a == "--tools"));
        assert!(!inv.args.iter().any(|a| a == "--allowedTools"));
    }

    #[test]
    fn command_handles_fresh_resume_and_fork_strategies() {
        let fresh = command(&request(false, SessionStrategy::Fresh), vec![]);
        assert!(!fresh.args.iter().any(|a| a == "--resume"));
        assert!(!fresh.args.iter().any(|a| a == "--fork-session"));

        let resume = command(
            &request(false, SessionStrategy::Resume("s1".into())),
            vec![],
        );
        assert!(resume.args.windows(2).any(|w| w == ["--resume", "s1"]));
        assert!(!resume.args.iter().any(|a| a == "--fork-session"));

        let fork = command(&request(false, SessionStrategy::Fork("s2".into())), vec![]);
        assert!(fork.args.windows(2).any(|w| w == ["--resume", "s2"]));
        assert!(fork.args.iter().any(|a| a == "--fork-session"));
    }

    #[test]
    fn error_extracts_result_or_joined_errors_array() {
        assert_eq!(
            error(r#"{"result":"quota exceeded","errors":["ignored"]}"#),
            Some("quota exceeded".into())
        );
        assert_eq!(
            error(r#"{"result":"","errors":["first","second"]}"#),
            Some("first second".into())
        );
        assert_eq!(error(r#"{"result":"","errors":[]}"#), None);
        assert_eq!(error("not json"), None);
    }

    #[test]
    fn result_extracts_structured_output_or_errors() {
        assert_eq!(
            result(r#"{"structured_output":{"comments":[]}}"#).unwrap(),
            json!({"comments": []})
        );
        assert_eq!(
            result(r#"{"result":"ok"}"#).unwrap_err().to_string(),
            "Claude did not return structured_output"
        );
        assert!(result("not json").is_err());
    }
}
