use super::{Invocation, Request, SessionStrategy, append};
use anyhow::{Result, bail};
use serde_json::{Value, json};
pub(super) fn command(req: &Request, model: Vec<String>) -> Invocation {
    let schema = req.schema.to_string();
    let mut args = Vec::new();
    append(&mut args, &["-p", ""]);
    if let SessionStrategy::Resume(resume) = &req.strategy {
        append(&mut args, &["--conversation", resume]);
    }
    if let Some(dir) = &req.patch_dir {
        append(&mut args, &["--add-dir", dir]);
    }
    append(
        &mut args,
        &[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--json-schema",
            &schema,
        ],
    );
    if req.editing {
        append(&mut args, &["--mode", "accept-edits"]);
    } else {
        append(
            &mut args,
            &[
                "--settings",
                "{\"permissions\":{\"deny\":[\"write_file\",\"edit_file\",\"command\"]}}",
            ],
        );
    }
    args.extend(model);
    let input = format!(
        "{}\n",
        json!({"event": "user", "message": {"content": req.prompt}})
    );

    Invocation {
        args,
        input,
        schema_dir: None,
    }
}
pub(super) fn result(rows: &[Value]) -> Result<Value> {
    let result = last(rows);
    if result["status"] != "SUCCESS" {
        bail!(
            "{}",
            result["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("AGY failed")
        );
    }
    if !result["structured_output"].is_null() {
        return Ok(result["structured_output"].clone());
    }
    Ok(serde_json::from_str(
        result["response"].as_str().unwrap_or(""),
    )?)
}
pub(super) fn last(rows: &[Value]) -> &Value {
    rows.iter()
        .rev()
        .find(|row| row["event"] == "result")
        .map(|row| &row["result"])
        .unwrap_or(&Value::Null)
}

pub(super) fn report(rows: &[Value]) -> Value {
    let mut report = json!({});
    let last = last(rows);
    let usage = &last["usage"];
    let id = [&last["session_id"], &last["conversation_id"]]
        .into_iter()
        .chain(rows.iter().map(|row| &row["conversation_id"]))
        .find(|id| !id.is_null());
    for (field, value) in [
        ("sessionId", id.unwrap_or(&Value::Null)),
        ("input", &usage["input_tokens"]),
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
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    fn request(editing: bool, strategy: SessionStrategy, patch_dir: Option<&str>) -> Request {
        Request {
            prompt: "Line 1\n\"quoted\"".into(),
            schema: json!({"type": "object"}),
            editing,
            strategy,
            patch_dir: patch_dir.map(str::to_owned),
            force_cli: false,
            cancel: CancellationToken::new(),
        }
    }

    #[test]
    fn command_configures_read_only_deny_list_resume_add_dir_and_jsonl_stdin() {
        let inv = command(
            &request(
                false,
                SessionStrategy::Resume("conv-1".into()),
                Some("/tmp/patches"),
            ),
            vec!["--model".into(), "gemini".into()],
        );
        assert_eq!(
            inv.args,
            vec![
                "-p",
                "",
                "--conversation",
                "conv-1",
                "--add-dir",
                "/tmp/patches",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--json-schema",
                "{\"type\":\"object\"}",
                "--settings",
                "{\"permissions\":{\"deny\":[\"write_file\",\"edit_file\",\"command\"]}}",
                "--model",
                "gemini",
            ]
        );
        assert!(inv.input.ends_with('\n'));
        let parsed: Value = serde_json::from_str(inv.input.trim_end()).unwrap();
        assert_eq!(parsed["event"], "user");
        assert_eq!(parsed["message"]["content"], "Line 1\n\"quoted\"");
    }

    #[test]
    fn command_uses_accept_edits_when_editing() {
        let inv = command(&request(true, SessionStrategy::Fresh, None), vec![]);
        assert!(inv.args.windows(2).any(|w| w == ["--mode", "accept-edits"]));
        assert!(!inv.args.iter().any(|a| a == "--settings"));
        assert!(!inv.args.iter().any(|a| a == "--conversation"));
        assert!(!inv.args.iter().any(|a| a == "--add-dir"));
    }

    #[test]
    fn result_and_last_handle_success_structured_output_fallback_and_errors() {
        let rows = vec![
            json!({"event": "result", "result": {"status": "ERROR", "error": "old"}}),
            json!({"event": "other"}),
            json!({"event": "result", "result": {"status": "SUCCESS", "structured_output": {"ok": 1}}}),
        ];
        assert_eq!(result(&rows).unwrap(), json!({"ok": 1}));

        let from_response = vec![json!({
            "event": "result",
            "result": {"status": "SUCCESS", "response": "{\"comments\":[]}"}
        })];
        assert_eq!(result(&from_response).unwrap(), json!({"comments": []}));

        let bad_response = vec![json!({
            "event": "result",
            "result": {"status": "SUCCESS", "response": "not json"}
        })];
        assert!(result(&bad_response).is_err());

        let with_err = vec![json!({
            "event": "result",
            "result": {"status": "FAILED", "error": "rate limited"}
        })];
        assert_eq!(result(&with_err).unwrap_err().to_string(), "rate limited");

        let empty_err = vec![json!({
            "event": "result",
            "result": {"status": "FAILED", "error": ""}
        })];
        assert_eq!(result(&empty_err).unwrap_err().to_string(), "AGY failed");

        assert_eq!(result(&[]).unwrap_err().to_string(), "AGY failed");
    }
}
